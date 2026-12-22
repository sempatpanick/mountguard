//! Automatic drain requires live pidfds, including after a same-boot restore.
use super::*;
use crate::{
    config::DrainMode,
    diagnostics::Report,
    events::{Kind, Monitor},
};

pub struct Automatic {
    name: String,
    mode: DrainMode,
    batch: Option<Batch>,
    status: Option<&'static str>,
    journal: Option<journal::Journal>,
    enrollment_error: Option<String>,
}

struct Batch {
    witnesses: Vec<Witness>,
    handles: HashMap<i32, OwnedFd>,
    sent: HashMap<i32, Sent>,
}

struct Sent {
    at: Instant,
    signal: i32,
}

// A container may exit after the poll but before Docker or systemd replies.
// Only a second successful read can distinguish healthy churn from a disk
// disappearing mid-poll. An ambiguous inspection never authorizes a signal.
fn confirmed_healthy(name: &str, fresh: &crate::watch::Sample<'_>) -> bool {
    fresh.as_ref().is_ok_and(|reports| {
        reports
            .iter()
            .any(|r| r.name == name && r.state == State::Matched)
    })
}

/// Check the complete healthy cohort without retaining handles or sending signals.
pub fn preflight(config: &Config, mount: &Mount) -> Result<(), String> {
    host()?;
    let group = config
        .drain_group(&mount.name)
        .ok_or("missing Docker group")?;
    let batch = Batch::capture(config, mount, group)?;
    if !batch.alive() {
        return Err("Docker process exited during preflight".into());
    }
    Ok(())
}

fn due(previous: Option<&Sent>, mode: DrainMode, now: Instant) -> Option<i32> {
    match previous {
        None => Some(libc::SIGTERM),
        Some(last)
            if mode == DrainMode::Force
                && last.signal == libc::SIGTERM
                && now.duration_since(last.at) >= Duration::from_secs(10) =>
        {
            Some(libc::SIGKILL)
        }
        _ => None,
    }
}

impl Batch {
    fn capture(config: &Config, mount: &Mount, group: &Service) -> Result<Self, String> {
        let witnesses = record_batch(config, mount, group, &mount.recovery.drain_containers)?;
        let mut handles = HashMap::new();
        for w in &witnesses {
            for p in w.init.iter().chain([&w.shim]) {
                let fd = pin(p.pid)?;
                if process(p.pid)?.0 != *p || handles.insert(p.pid, fd).is_some() {
                    return Err("changed or duplicate drain process".into());
                }
            }
        }
        if mount.recovery.follow_workloads {
            protection::group_state(group, true)?;
            if crate::workloads::running()? != mount.recovery.drain_containers {
                return Err("Docker inventory changed during enrollment".into());
            }
        }
        Ok(Self {
            witnesses,
            handles,
            sent: HashMap::new(),
        })
    }

    fn matches(&self, device: Option<&str>, stamp: Option<u64>) -> bool {
        self.witnesses.first().is_some_and(|w| {
            Some(w.device.as_str()) == device && w.activations.last().copied() == stamp
        })
    }

    fn restore(record: &journal::Record) -> Result<Self, String> {
        let mut handles = HashMap::new();
        for w in &record.cohort {
            for p in w.init.iter().chain([&w.shim]) {
                if !Path::new(&format!("/proc/{}", p.pid))
                    .try_exists()
                    .map_err(|e| e.to_string())?
                {
                    continue;
                }
                let fd = pin(p.pid)?;
                if process(p.pid)?.0 != *p || handles.insert(p.pid, fd).is_some() {
                    return Err("saved process changed or PID reused".into());
                }
            }
        }
        // Restarting can only extend the grace period, never shorten it.
        let sent = record
            .signals
            .iter()
            .map(|(&pid, &signal)| {
                (
                    pid,
                    Sent {
                        signal,
                        at: Instant::now(),
                    },
                )
            })
            .collect();
        Ok(Self {
            witnesses: record.cohort.clone(),
            handles,
            sent,
        })
    }

    fn alive(&self) -> bool {
        self.handles.values().all(|fd| {
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: p is one initialized pollfd and its fd is borrowed above.
            unsafe { libc::poll(&mut p, 1, 0) == 0 }
        })
    }

    // Validate the complete residual inventory before taking any action.
    // A new unlisted Docker scope blocks the whole pass.
    fn step(
        &mut self,
        config: &Config,
        mount: &Mount,
        journal: &mut Option<journal::Journal>,
        mode: DrainMode,
        deadline: u64,
        events: &Monitor<'_>,
    ) -> Result<bool, String> {
        let group = config
            .drain_group(&mount.name)
            .ok_or("missing Docker group")?;
        let mut tasks = orphans::tasks().map_err(|e| e.to_string())?;
        let mut pending = Vec::new();
        for saved in &self.witnesses {
            let incident = Incident {
                config,
                mount,
                group,
                saved,
            };
            if let Some(p) = incident.validate(tasks.remove(&saved.id).unwrap_or_default())? {
                pending.push((saved, p.pid));
            }
        }
        if !tasks.is_empty() {
            return Err("unlisted Docker tasks remain".into());
        }
        if pending.is_empty() {
            return Ok(false);
        }
        for (saved, pid) in pending {
            let Some(signal) = due(self.sent.get(&pid), mode, Instant::now()) else {
                continue;
            };
            let incident = Incident {
                config,
                mount,
                group,
                saved,
            };
            let expected = journal
                .as_ref()
                .and_then(|j| j.saved.as_ref())
                .map(|r| r.mount_id);
            incident.guard(expected)?;
            let mut fresh = orphans::tasks().map_err(|e| e.to_string())?;
            if fresh
                .keys()
                .any(|id| !self.witnesses.iter().any(|w| &w.id == id))
            {
                return Err("unlisted Docker tasks remain".into());
            }
            let target = incident.validate(fresh.remove(&saved.id).unwrap_or_default())?;
            if target.map(|p| p.pid) != Some(pid) || recovery::now_secs() >= deadline {
                return Err("drain target changed or incident expired".into());
            }
            let handle = self
                .handles
                .get(&pid)
                .ok_or("no live handle for saved process")?;
            if let Some(journal) = journal {
                journal.reserve(pid, signal)?;
                // Check again after synchronizing the intent on independent
                // storage. A failed check leaves an uncertain delivery paused.
                incident.guard(expected)?;
                if incident.next()?.map(|p| p.pid) != Some(pid) {
                    return Err("process changed during signal reservation".into());
                }
            }
            if recovery::now_secs() >= deadline {
                return Err("drain deadline reached".into());
            }
            send(handle, signal)?;
            if let Some(journal) = journal {
                journal.confirm()?;
            }
            self.sent.insert(
                pid,
                Sent {
                    at: Instant::now(),
                    signal,
                },
            );
            let action = if signal == libc::SIGTERM {
                "automatic drain sent SIGTERM"
            } else {
                "automatic drain sent SIGKILL"
            };
            let target = format!("{} Docker {} PID {pid}", mount.name, &saved.id[..12]);
            eprintln!("mountguard: {target}: {action}");
            events.record(Kind::Service {
                target: &target,
                action,
            });
        }
        Ok(true)
    }
}

impl Automatic {
    pub fn new(config: &Config, mode: DrainMode) -> Result<Self, String> {
        let mount = config
            .mounts
            .iter()
            .find(|m| m.recovery.auto_drain == Some(mode))
            .ok_or("--auto-drain requires a matching auto_drain policy")?;
        host()?;
        Ok(Self {
            name: mount.name.clone(),
            mode,
            batch: None,
            journal: None,
            enrollment_error: None,
            status: None,
        })
    }

    pub fn clear(&mut self) {
        self.batch = None;
        self.status = None;
    }

    pub fn check_delivery(&self) -> Result<(), String> {
        if let Some(record) = self.journal.as_ref().and_then(|j| j.saved.as_ref()) {
            record.settled()?;
        }
        Ok(())
    }

    pub fn rearming(&self) -> bool {
        self.batch.is_none()
            && self
                .journal
                .as_ref()
                .and_then(|j| j.saved.as_ref())
                .is_some_and(|r| r.starting())
    }

    pub fn enable_checkpoint(&mut self, config: &mut Config, store: &Store) -> Result<(), String> {
        let mount = config
            .mounts
            .iter()
            .find(|m| m.name == self.name)
            .ok_or("unknown auto drain volume")?;
        if mount.recovery.persist_drain {
            self.journal = Some(journal::Journal::open(store.clone(), config, &self.name)?);
        }
        Ok(())
    }

    pub fn refresh(
        &mut self,
        base: &Config,
        live: &mut Config,
        reports: &[Report<'_>],
        services: &protection::Controller,
    ) -> Result<(), String> {
        let Some((mount, group)) = crate::workloads::tracked(base) else {
            return Ok(());
        };
        // Discovery may have proposed a new inventory without completing
        // enrollment. Restore exactly the last committed membership on loss,
        // just as Journal::open does after a same-boot watcher restart.
        if self.batch.is_none()
            && reports.iter().any(|r| {
                r.name == mount.name && matches!(r.state, State::Missing | State::DeviceMissing)
            })
            && let Some(record) = self.journal.as_ref().and_then(|j| j.saved.as_ref())
        {
            let mut verified = base.clone();
            record.restore_config(&mut verified, &mount.name)?;
            *live = verified;
            return Ok(());
        }
        if services.stop_recorded(group)
            || !reports
                .iter()
                .any(|r| r.name == mount.name && r.state == State::Matched)
        {
            return Ok(());
        }
        match crate::workloads::discover(base, reports) {
            Ok(next) => {
                let (old, old_group) = crate::workloads::tracked(live).unwrap();
                let (new, new_group) = crate::workloads::tracked(&next).unwrap();
                if old.recovery.drain_containers != new.recovery.drain_containers
                    || old_group.members != new_group.members
                {
                    eprintln!(
                        "mountguard: {}: checking changed workload inventory ({} containers, {} group members)",
                        self.name,
                        new.recovery.drain_containers.len(),
                        new_group.members.len()
                    );
                    self.clear();
                    *live = next;
                }
                self.enrollment_error = None;
            }
            Err(error) => {
                if self.enrollment_error.as_ref() != Some(&error) {
                    eprintln!(
                        "mountguard: {}: workload enrollment deferred ({error})",
                        self.name
                    );
                }
                self.enrollment_error = Some(error);
                self.batch = None;
            }
        }
        Ok(())
    }

    pub fn starting(
        &mut self,
        service: &Service,
        stamp: u64,
        reports: &[Report<'_>],
    ) -> Result<(), String> {
        if let Some(journal) = &mut self.journal
            && service.mounts.contains(&self.name)
        {
            let report = reports
                .iter()
                .find(|r| r.name == self.name)
                .ok_or("missing restart volume")?;
            journal.starting(stamp, report)?;
            self.clear();
        }
        Ok(())
    }

    pub fn restore(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        services: &mut protection::Controller,
        events: &Monitor<'_>,
    ) -> Result<Option<crate::stale::Witness>, String> {
        let Some(journal) = &mut self.journal else {
            return Ok(None);
        };
        let Some(record) = journal.saved.as_ref() else {
            return Ok(None);
        };
        let group = config
            .drain_group(&self.name)
            .ok_or("missing drain group")?;
        let report = reports
            .iter()
            .find(|r| r.name == self.name)
            .ok_or("missing report")?;
        if !matches!(report.state, State::DeviceMissing | State::Missing) || self.batch.is_some() {
            return Ok(None);
        }
        if report.state == State::DeviceMissing
            && (report.mount_id != Some(record.mount_id)
                || report.device.as_ref() != Some(&record.device))
        {
            return Err("stale mount differs from saved identity".into());
        }
        let mut record = record.clone();
        let blocks = Path::new("/sys/dev/block");
        if !blocks.is_dir()
            || blocks
                .join(&record.device)
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            return Err("recorded device still present or reused".into());
        }
        handoff::binding(config, group)?;
        protection::membership(group)?;
        let stamps = units(group, false, true, record.stamp)?;
        if stamps.last() != Some(&record.stamp)
            || services
                .witnessed(group, &self.name)
                .is_some_and(|s| s != record.stamp)
        {
            return Err("group activation changed since recording".into());
        }
        if record.starting() {
            record.interrupted(&stamps)?;
            if units(group, false, true, record.stamp)? != stamps {
                return Err("activation changed during restoration".into());
            }
            journal.commit(Some(record.clone()))?;
        }
        if record.cohort.iter().any(|w| w.activations != stamps) {
            return Err("runtime activation changed since recording".into());
        }
        let batch = Batch::restore(&record)?;
        if !services.stop_recorded(group)
            && !services.evidence.interrupted(group, record.stamp, reports)
        {
            return Err("cannot verify interrupted handoff".into());
        }
        self.batch = Some(batch);
        self.status("restored same-boot drain evidence", events);
        Ok(Some(crate::stale::Witness {
            id: record.mount_id,
            device: record.device,
        }))
    }

    fn status(&mut self, action: &'static str, events: &Monitor<'_>) {
        if self.status.replace(action) != Some(action) {
            eprintln!("mountguard: {}: {action}", self.name);
            events.record(Kind::Service {
                target: &self.name,
                action,
            });
        }
    }

    pub fn observe(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        services: &protection::Controller,
        events: &Monitor<'_>,
    ) -> Result<(), String> {
        let Some((mount, r)) = config
            .mounts
            .iter()
            .zip(reports)
            .find(|(m, _)| m.name == self.name)
        else {
            self.clear();
            return Ok(());
        };
        let group = config
            .drain_group(&self.name)
            .expect("validated drain group");
        if reports.iter().any(|other| {
            other.name != self.name
                && group.mounts.iter().any(|m| m == other.name)
                && other.state != State::Matched
        }) {
            self.clear();
            return Ok(());
        }
        match r.state {
            State::Missing | State::DeviceMissing => return Ok(()),
            State::Matched => (),
            _ => {
                self.clear();
                return Ok(());
            }
        }
        let stamp = services.witnessed(group, &self.name);
        let current = |batch: &Batch| {
            batch.matches(r.device.as_deref(), stamp) && batch.sent.is_empty() && batch.alive()
        };
        if self.batch.as_ref().is_some_and(current) {
            return Ok(());
        }
        self.batch = None;
        if stamp.is_some() && self.enrollment_error.is_none() {
            match Batch::capture(config, mount, group) {
                Ok(batch) if current(&batch) => {
                    if let Some(journal) = &mut self.journal {
                        journal.arm(
                            r.mount_id.ok_or("missing healthy mount ID")?,
                            &batch.witnesses,
                            mount
                                .recovery
                                .follow_workloads
                                .then(|| group.members.clone()),
                        )?;
                    }
                    self.batch = Some(batch);
                    self.status("automatic drain armed", events);
                    return Ok(());
                }
                Err(e) if self.status != Some("automatic drain disarmed") => {
                    eprintln!("mountguard: drain capture failed ({e})")
                }
                _ => (),
            }
        }
        // Replace an armed checkpoint atomically on success above. On failure
        // drop the live handles, but retain evidence if loss raced inspection.
        // restore() must still verify loss, runtime stamps and process identity.
        if let Some(journal) = &mut self.journal
            && journal
                .saved
                .as_ref()
                .is_some_and(|record| !record.starting())
            && !services.stop_recorded(group)
        {
            if !confirmed_healthy(&self.name, &crate::snapshot(config)) {
                self.status(
                    "drain evidence retained pending storage verification",
                    events,
                );
                return Ok(());
            }
            journal.commit(None)?;
        }
        self.status("automatic drain disarmed", events);
        Ok(())
    }

    pub fn waiting(
        &mut self,
        config: &Config,
        mount: &Mount,
        services: &protection::Controller,
        device: Option<&str>,
        deadline: u64,
        events: &Monitor<'_>,
    ) -> bool {
        if self.name != mount.name {
            return false;
        }
        let Some(batch) = &mut self.batch else {
            return self.journal.as_ref().is_some_and(|j| j.saved.is_some());
        };
        let group = config
            .drain_group(&self.name)
            .expect("validated drain group");
        if !batch.witnesses.is_empty()
            && !batch.matches(device, services.witnessed(group, &self.name))
        {
            self.clear();
            return self.journal.is_some();
        }
        let action = match batch.step(
            config,
            mount,
            &mut self.journal,
            self.mode,
            deadline,
            events,
        ) {
            Ok(false) if services.stop_recorded(group) => return false,
            Ok(false) => "waiting for verified systemd handoff",
            Ok(true) => "waiting for automatic drain to finish",
            Err(e) => {
                let action = "waiting for verified automatic drain prerequisites";
                if self.status != Some(action) {
                    eprintln!("mountguard: drain deferred ({e})");
                }
                action
            }
        };
        self.status(action, events);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_enrollment_needs_a_fresh_healthy_read_to_revoke_evidence() {
        let cfg = Config::parse(include_str!("../../examples/persistent-drain.toml")).unwrap();
        assert!(!confirmed_healthy(
            "data",
            &Err("mount table changed".into())
        ));
        assert!(!confirmed_healthy("data", &Ok(vec![])));
        for state in [
            State::Missing,
            State::DeviceMissing,
            State::IoError,
            State::IoTimeout,
            State::ReadOnly,
            State::WrongDevice,
            State::Matched,
        ] {
            let mut r = crate::diagnostics::inspect(&cfg.mounts[0], &[], |_, _| unreachable!());
            r.state = state;
            let sample = Ok(vec![r]);
            assert_eq!(confirmed_healthy("data", &sample), state == State::Matched);
            assert!(!confirmed_healthy("other", &sample));
        }
    }
    #[test]
    fn absent_or_mismatched_mode_never_arms() {
        let mut cfg = Config::parse(include_str!("../../examples/migration.toml")).unwrap();
        assert!(Automatic::new(&cfg, DrainMode::Term).is_err());
        cfg.mounts[0].recovery.auto_drain = Some(DrainMode::Term);
        assert!(Automatic::new(&cfg, DrainMode::Force).is_err());
    }
    #[test]
    fn grace_is_per_process_and_escalation_is_explicit_and_once() {
        let at = Instant::now();
        for mode in [DrainMode::Term, DrainMode::Force] {
            assert_eq!(due(None, mode, at), Some(libc::SIGTERM));
            let sent = Sent {
                at,
                signal: libc::SIGTERM,
            };
            assert_eq!(
                due(Some(&sent), mode, at + Duration::from_millis(9999)),
                None
            );
            let later = at + Duration::from_secs(10);
            assert_eq!(
                due(Some(&sent), mode, later),
                (mode == DrainMode::Force).then_some(libc::SIGKILL)
            );
            assert_eq!(
                due(
                    Some(&Sent {
                        at,
                        signal: libc::SIGKILL
                    }),
                    mode,
                    later
                ),
                None
            );
        }
    }
}
