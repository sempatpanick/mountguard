//! In-memory authority only. A restart during loss cannot recreate process handles.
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
            for p in [&w.init, &w.shim] {
                let fd = pin(p.pid)?;
                if process(p.pid)?.0 != *p || handles.insert(p.pid, fd).is_some() {
                    return Err("changed or duplicate drain process".into());
                }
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
        group: &Service,
        mode: DrainMode,
        deadline: u64,
        events: &Monitor<'_>,
    ) -> Result<bool, String> {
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
            incident.guard()?;
            let mut fresh = orphans::tasks().map_err(|e| e.to_string())?;
            if fresh
                .keys()
                .any(|id| !mount.recovery.drain_containers.contains(id))
            {
                return Err("unlisted Docker tasks remain".into());
            }
            let target = incident.validate(fresh.remove(&saved.id).unwrap_or_default())?;
            if target.map(|p| p.pid) != Some(pid) || recovery::now_secs() >= deadline {
                return Err("drain target changed or incident expired".into());
            }
            send(&self.handles[&pid], signal)?;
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
            status: None,
        })
    }

    pub fn clear(&mut self) {
        self.batch = None;
        self.status = None;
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
    ) {
        let Some((mount, r)) = config
            .mounts
            .iter()
            .zip(reports)
            .find(|(m, _)| m.name == self.name)
        else {
            self.clear();
            return;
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
            return;
        }
        match r.state {
            State::Missing | State::DeviceMissing => return,
            State::Matched => (),
            _ => {
                self.clear();
                return;
            }
        }
        let stamp = services.witnessed(group, &self.name);
        let current = |batch: &Batch| {
            batch.matches(r.device.as_deref(), stamp) && batch.sent.is_empty() && batch.alive()
        };
        if self.batch.as_ref().is_some_and(current) {
            return;
        }
        self.batch = None;
        if stamp.is_some() {
            match Batch::capture(config, mount, group) {
                Ok(batch) if current(&batch) => {
                    self.batch = Some(batch);
                    self.status("automatic drain armed", events);
                    return;
                }
                Err(e) if self.status != Some("automatic drain disarmed") => {
                    eprintln!("mountguard: drain capture failed ({e})")
                }
                _ => (),
            }
        }
        self.status("automatic drain disarmed", events);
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
            return false;
        };
        let group = config
            .drain_group(&self.name)
            .expect("validated drain group");
        if !batch.matches(device, services.witnessed(group, &self.name)) {
            self.clear();
            return false;
        }
        let action = match batch.step(config, mount, group, self.mode, deadline, events) {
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
