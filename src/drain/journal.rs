//! Same-boot evidence for one configured Docker group. A saved PID never
//! authorizes a signal. The controller must pin and recheck the live task.
use super::*;
use std::collections::BTreeMap;

const FILE: &str = "automatic-drain.json";
const START_WINDOW_US: u64 = 180_000_000;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    boot: String,
    pub device: String,
    pub mount_id: u64,
    pub stamp: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    members: Option<Vec<String>>,
    executables: BTreeMap<String, (u64, u64)>,
    pub cohort: Vec<Witness>,
    pub signals: HashMap<i32, i32>,
    pending: Option<(i32, i32)>,
    starting: Option<Start>,
    retry: bool,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Start {
    monotonic: u64,
    ticks: u64,
}

fn micros(clock: libc::clockid_t) -> Result<u64, String> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts points to a writable timespec.
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        return Err("clock unavailable".into());
    }
    Ok(ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000)
}

impl Start {
    fn now() -> Result<Self, String> {
        // SAFETY: _SC_CLK_TCK is a valid sysconf key.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz <= 0 {
            return Err("missing kernel tick rate".into());
        }
        Ok(Self {
            monotonic: micros(libc::CLOCK_MONOTONIC)?,
            ticks: micros(libc::CLOCK_BOOTTIME)? * hz as u64 / 1_000_000,
        })
    }

    fn covers(&self, stamps: &[u64], now: u64) -> bool {
        stamps.len() == 4
            && (self.monotonic..=self.monotonic.saturating_add(START_WINDOW_US)).contains(&now)
            && DOCKER_UNITS
                .iter()
                .zip(stamps)
                .all(|(unit, t)| !unit.ends_with(".service") || (self.monotonic..=now).contains(t))
    }
}

pub(super) struct Journal {
    store: Store,
    pub saved: Option<Record>,
}

impl Journal {
    pub fn open(store: Store, config: &mut Config, name: &str) -> Result<Self, String> {
        let boot = read("/proc/sys/kernel/random/boot_id")?;
        let saved = store
            .load::<Option<Record>>(FILE)?
            .filter(|r| r.boot == boot);
        if let Some(r) = &saved {
            r.restore_config(config, name)?;
        }
        Ok(Self { store, saved })
    }

    pub fn commit(&mut self, record: Option<Record>) -> Result<(), String> {
        self.store.save(FILE, &record)?;
        self.saved = record;
        Ok(())
    }

    pub fn arm(
        &mut self,
        mount_id: u64,
        cohort: &[Witness],
        members: Option<Vec<String>>,
    ) -> Result<(), String> {
        let first = cohort.first().ok_or("no drain identities")?;
        self.commit(Some(Record {
            boot: first.boot.clone(),
            device: first.device.clone(),
            mount_id,
            members,
            stamp: *first.activations.last().ok_or("missing activation")?,
            executables: cohort
                .iter()
                .map(|w| (w.id.clone(), w.executable))
                .collect(),
            cohort: cohort.to_vec(),
            signals: HashMap::new(),
            pending: None,
            starting: None,
            retry: false,
        }))
    }

    pub fn starting(
        &mut self,
        stamp: u64,
        report: &crate::diagnostics::Report<'_>,
    ) -> Result<(), String> {
        let mut record = self.saved.clone().ok_or("missing trusted Docker cohort")?;
        if record.stamp != stamp
            || report.state != State::Matched
            || !orphans::tasks().map_err(|e| e.to_string())?.is_empty()
        {
            return Err("group or runtime changed before Docker start".into());
        }
        record.starting = Some(Start::now()?);
        record.device = report.device.clone().ok_or("missing verified device")?;
        record.mount_id = report.mount_id.ok_or("missing verified mount ID")?;
        record.cohort.clear();
        record.signals.clear();
        self.commit(Some(record))
    }

    pub fn reserve(&mut self, pid: i32, signal: i32) -> Result<(), String> {
        let mut next = self.saved.clone().ok_or("missing signal checkpoint")?;
        if next.pending.is_some() {
            return Err("unknown outcome of previous signal, inspect manually".into());
        }
        next.pending = Some((pid, signal));
        self.commit(Some(next))
    }

    pub fn confirm(&mut self) -> Result<(), String> {
        let mut next = self.saved.clone().ok_or("missing signal checkpoint")?;
        let (pid, signal) = next.pending.take().ok_or("no signal reserved")?;
        next.signals.insert(pid, signal);
        self.commit(Some(next))
    }
}

impl Record {
    pub(super) fn restore_config(&self, config: &mut Config, name: &str) -> Result<(), String> {
        let candidate = match &self.members {
            Some(members) => crate::workloads::resolve(
                config,
                self.executables.keys().cloned().collect(),
                members.clone(),
            )?,
            None if crate::workloads::tracked(config).is_some() => {
                return Err("missing verified systemd membership".into());
            }
            None => config.clone(),
        };
        let mount = candidate
            .mounts
            .iter()
            .find(|m| m.name == name)
            .ok_or("unknown drain volume")?;
        self.validate(mount)?;
        *config = candidate;
        Ok(())
    }

    pub fn settled(&self) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("interrupted signal delivery, inspect manually".into());
        }
        Ok(())
    }
    pub fn starting(&self) -> bool {
        self.starting.is_some()
    }

    fn validate(&self, m: &Mount) -> Result<(), String> {
        self.settled()?;
        let ids = &m.recovery.drain_containers;
        let mut seen = std::collections::HashSet::new();
        if self.stamp == 0
            || self.mount_id == 0
            || self.executables.len() != ids.len()
            || !ids.iter().all(|id| self.executables.contains_key(id))
            || !self.device.split_once(':').is_some_and(|(a, b)| {
                a.parse::<u32>().is_ok_and(|v| v > 0) && b.parse::<u32>().is_ok()
            })
            || (self.starting() && (!self.cohort.is_empty() || !self.signals.is_empty()))
            || (!self.starting() && !self.retry && self.cohort.len() != ids.len())
            || self.cohort.iter().any(|w| {
                w.boot != self.boot
                    || w.device != self.device
                    || w.activations.len() != 4
                    || w.activations.last() != Some(&self.stamp)
                    || !seen.insert(&w.id)
                    || self.executables.get(&w.id) != Some(&w.executable)
                    || (!self.retry && w.init.is_none())
            })
            || self.signals.iter().any(|(pid, signal)| {
                !matches!(*signal, libc::SIGTERM | libc::SIGKILL)
                    || !self.cohort.iter().any(|w| {
                        w.shim.pid == *pid || w.init.as_ref().is_some_and(|p| p.pid == *pid)
                    })
            })
        {
            return Err("invalid automatic drain checkpoint".into());
        }
        Ok(())
    }

    // Only a start requested by this controller may introduce new PIDs.
    // Both daemons must have started in that transaction. Validate even
    // shim-only survivors against the previously enrolled executable.
    pub fn interrupted(&mut self, stamps: &[u64]) -> Result<(), String> {
        let start = self.starting.as_ref().ok_or("no start transaction")?;
        if self.retry || !start.covers(stamps, micros(libc::CLOCK_MONOTONIC)?) {
            return Err("unverified or repeated interrupted start".into());
        }
        let inventory = orphans::tasks().map_err(|e| e.to_string())?;
        let mut cohort = Vec::new();
        for (id, f) in inventory {
            let [pid] = f.shim_pids.as_slice() else {
                return Err("expected one surviving shim per ID".into());
            };
            let (shim, _) = process(*pid as i32)?;
            let executable = verify_shim(&shim, &id)?;
            if self.executables.get(&id) != Some(&executable) || shim.start < start.ticks {
                return Err("unlisted or changed startup shim".into());
            }
            let mut init = None;
            for pid in f.scope_pids {
                let (p, parent) = process(pid)?;
                if parent == shim.pid {
                    verify_init(&p, &id, &self.device)?;
                    if p.start < shim.start || init.replace(p).is_some() {
                        return Err("ambiguous startup init".into());
                    }
                }
            }
            if f.scope_tasks > 0 && init.is_none() {
                return Err("unverified startup scope".into());
            }
            cohort.push(Witness {
                boot: self.boot.clone(),
                id,
                device: self.device.clone(),
                activations: stamps.to_vec(),
                init,
                shim,
                executable,
            });
        }
        self.starting = None;
        self.retry = true;
        self.cohort = cohort;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_requires_the_enrolled_cohort_and_its_exact_signal_targets() {
        let mut cfg = Config::parse(include_str!("../../examples/migration.toml")).unwrap();
        let mount = &mut cfg.mounts[0];
        let id = "ab".repeat(32);
        mount.recovery.drain_containers.push(id.clone());
        let process = |pid| Process {
            pid,
            start: 123,
            namespace: 5,
            cgroup: "scope".into(),
        };
        let witness = Witness {
            boot: "boot".into(),
            id: id.clone(),
            device: "8:1".into(),
            activations: vec![111, 102, 100, 200],
            init: Some(process(1001)),
            shim: process(1000),
            executable: (1, 2),
        };
        let record = Record {
            boot: "boot".into(),
            device: "8:1".into(),
            mount_id: 88,
            members: None,
            stamp: 200,
            executables: BTreeMap::from([(id.clone(), (1, 2))]),
            cohort: vec![witness],
            signals: HashMap::from([(1001, libc::SIGTERM)]),
            pending: None,
            starting: None,
            retry: false,
        };
        assert!(record.validate(mount).is_ok());
        for change in 0..9 {
            let mut invalid = record.clone();
            match change {
                0 => invalid.boot = "other".into(),
                1 => invalid.cohort[0].device = "8:2".into(),
                2 => invalid.stamp = 201,
                3 => invalid.cohort[0].executable = (9, 9),
                4 => invalid.cohort[0].id = "cd".repeat(32),
                5 => invalid.cohort.clear(),
                6 => invalid.signals = HashMap::from([(2000, libc::SIGKILL)]),
                7 => invalid.pending = Some((1001, libc::SIGKILL)),
                _ => invalid.signals = HashMap::from([(1001, libc::SIGSTOP)]),
            }
            assert!(invalid.validate(mount).is_err());
        }
        let mut policy =
            Config::parse(include_str!("../../examples/persistent-drain.toml")).unwrap();
        policy.mounts[0].recovery.follow_workloads = true;
        assert!(record.restore_config(&mut policy, "data").is_err());
        let mut tracked = record.clone();
        let mut members = policy.services[0].members.clone();
        members.push("updated.service".to_string());
        tracked.members = Some(members.clone());
        tracked.restore_config(&mut policy, "data").unwrap();
        assert_eq!(policy.services[0].members, members);
        assert_eq!(policy.mounts[0].recovery.drain_containers, [id]);
        tracked.members.as_mut().unwrap().push("new.mount".into());
        assert!(tracked.restore_config(&mut policy, "data").is_err());
        assert_eq!(policy.services[0].members, members);
    }
    #[test]
    fn interrupted_start_requires_two_fresh_daemon_invocations_and_a_bounded_window() {
        let start = Start {
            monotonic: 100,
            ticks: 1,
        };
        assert!(start.covers(&[50, 101, 102, 42], 110));
        for stamps in [[50, 99, 102, 42], [50, 101, 99, 42], [50, 110, 111, 42]] {
            assert!(!start.covers(&stamps, 110));
        }
        assert!(!start.covers(&[50, 101, 102, 42], 101 + START_WINDOW_US));
    }
}
