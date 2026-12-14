//! Observe storage-bound groups stopped by systemd. This policy never
//! infers stop ownership from an inactive unit at startup.
use crate::{
    config::{Backend, Config, Service},
    diagnostics::{Report, State},
    discovery::{mount_path, run},
    protection::group_state,
};
use std::collections::HashMap;

pub fn binding(config: &Config, target: &Service) -> Result<(), String> {
    let output = run(
        Backend::Systemd,
        &["show", "--property=BindsTo,After", "--", &target.name],
    )?;
    validate_binding(config, target, &output)
}

fn validate_binding(config: &Config, target: &Service, output: &str) -> Result<(), String> {
    let props: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    for mount in config
        .mounts
        .iter()
        .filter(|m| target.mounts.contains(&m.name))
    {
        for key in ["BindsTo", "After"] {
            if !props.get(key).is_some_and(|list| {
                list.split_whitespace()
                    .filter_map(mount_path)
                    .any(|p| p == mount.path)
            }) {
                return Err(format!(
                    "{} needs {key} for the mount at {}",
                    target.name, mount.path
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Storage {
    Present,
    Lost,
    Unsafe,
}

fn storage(target: &Service, reports: &[Report<'_>]) -> Storage {
    let mut state = Storage::Present;
    for required in &target.mounts {
        match reports.iter().find(|r| r.name == required).map(|r| r.state) {
            Some(State::Matched) => {}
            Some(State::Missing | State::DeviceMissing) => state = Storage::Lost,
            _ => return Storage::Unsafe,
        }
    }
    state
}

fn activation(target: &Service, running: bool) -> Result<u64, String> {
    let output = run(
        Backend::Systemd,
        &[
            "show",
            "--all",
            "--property=Id,LoadState,ActiveState,ActiveEnterTimestampMonotonic,Job",
            "--",
            &target.name,
        ],
    )?;
    let props: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    let state = if running { "active" } else { "inactive" };
    if props.get("Id") != Some(&target.name.as_str())
        || props.get("LoadState") != Some(&"loaded")
        || props.get("ActiveState") != Some(&state)
        || (!running && props.get("Job") != Some(&""))
    {
        return Err(format!("{} is not verified {state}", target.name));
    }
    props
        .get("ActiveEnterTimestampMonotonic")
        .and_then(|v| v.parse().ok())
        // A never-started group can release storage, but a zero timestamp
        // must never authorize a start or establish a running witness.
        .filter(|v| !running || *v > 0)
        .ok_or_else(|| "systemd activation timestamp unavailable".into())
}

pub fn inactive(config: &Config, target: &Service) -> Result<u64, String> {
    binding(config, target)?;
    let stamp = activation(target, false)?;
    crate::protection::released_group(target, stamp)?;
    if activation(target, false)? != stamp {
        return Err("group activation changed during release".into());
    }
    Ok(stamp)
}

struct Witness {
    stamp: u64,
    stopping: Option<String>,
}

impl Witness {
    fn covers(&self, reports: &[Report<'_>]) -> bool {
        self.stopping.as_ref().is_none_or(|name| {
            reports
                .iter()
                .any(|r| r.name == name && matches!(r.state, State::Missing | State::DeviceMissing))
        })
    }
}

// A mount stop can be queued behind the units it is about to release.
// An ordinary service stop, another volume or a start job is insufficient.
fn stopping_mount(config: &Config, target: &Service, jobs: &str) -> Option<String> {
    jobs.lines().find_map(|line| {
        let mut cols = line.split_whitespace();
        cols.next()?.parse::<u32>().ok()?;
        let path = mount_path(cols.next()?)?;
        if cols.next()? != "stop" || !matches!(cols.next()?, "waiting" | "running") {
            return None;
        }
        config
            .mounts
            .iter()
            .find(|m| m.path == path && target.mounts.contains(&m.name))
            .map(|m| m.name.clone())
    })
}

fn active_group(target: &Service) -> Result<u64, String> {
    let stamp = activation(target, true)?;
    group_state(target, true)?;
    if activation(target, true)? != stamp {
        return Err("group activation changed during inspection".into());
    }
    Ok(stamp)
}

#[derive(Default)]
pub struct Evidence(HashMap<String, Witness>);

impl Evidence {
    // A start that lost its disk before reaching active can still refer to
    // the previous activation. Only carry it into a freshly observed loss.
    pub fn interrupted(&mut self, target: &Service, stamp: u64, reports: &[Report<'_>]) -> bool {
        let [name] = target.mounts.as_slice() else {
            return false;
        };
        if stamp == 0 || storage(target, reports) != Storage::Lost {
            return false;
        }
        self.0.insert(
            target.label(),
            Witness {
                stamp,
                stopping: Some(name.clone()),
            },
        );
        true
    }

    pub fn witnessed(&self, target: &Service, mount: &str) -> Option<u64> {
        let prior = self.0.get(&target.label())?;
        prior
            .stopping
            .as_ref()
            .is_none_or(|m| m == mount)
            .then_some(prior.stamp)
    }

    pub fn clear(&mut self) {
        self.0.clear()
    }

    pub fn observe(
        &mut self,
        config: &Config,
        target: &Service,
        reports: &[Report<'_>],
    ) -> Result<Option<u64>, String> {
        let key = target.label();
        let mut previous = self.0.remove(&key);
        match storage(target, reports) {
            Storage::Present => {
                binding(config, target)?;
                let active = active_group(target);
                // Until loss is independently verified, a pending job can
                // preserve a prior witness but can never authorize a start.
                let mut stopping = None;
                if active.is_err() && previous.is_some() {
                    let jobs = run(
                        Backend::Systemd,
                        &["list-jobs", "--no-legend", "--plain", "--full"],
                    )?;
                    stopping = stopping_mount(config, target, &jobs);
                }
                let fresh = crate::snapshot(config)?;
                match storage(target, &fresh) {
                    Storage::Present => {
                        if let Ok(stamp) = active {
                            self.0.insert(
                                key,
                                Witness {
                                    stamp,
                                    stopping: None,
                                },
                            );
                        } else if let (Some(mut prior), Some(mount)) = (previous, stopping)
                            && prior.stopping.as_ref().is_none_or(|m| *m == mount)
                        {
                            prior.stopping = Some(mount);
                            self.0.insert(key, prior);
                        } else {
                            active?;
                        }
                        return Ok(None);
                    }
                    Storage::Unsafe => return Ok(None),
                    Storage::Lost => {
                        // Loss raced the systemd queries. Only carry forward
                        // evidence established on a previous healthy poll.
                        previous = previous.filter(|p| p.covers(&fresh));
                    }
                }
            }
            Storage::Lost => {
                previous = previous.filter(|p| p.covers(reports));
            }
            Storage::Unsafe => return Ok(None),
        }
        if let Some(prior) = previous {
            let after = match inactive(config, target) {
                Ok(stamp) => stamp,
                Err(error) => {
                    // Allow asynchronous member stops to settle on later polls.
                    self.0.insert(key, prior);
                    return Err(error);
                }
            };
            let fresh = crate::snapshot(config)?;
            if prior.stamp == after
                && storage(target, &fresh) == Storage::Lost
                && prior.covers(&fresh)
            {
                return Ok(Some(after));
            }
            return Err("group activation or storage changed during handoff".into());
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_exact_mount_stop_can_bridge_ordered_teardown() {
        let cfg = Config::parse(include_str!("../examples/migration.toml")).unwrap();
        let parse = |jobs| stopping_mount(&cfg, &cfg.services[0], jobs);
        assert_eq!(
            parse("23 mnt-archive.mount stop waiting").as_deref(),
            Some("archive")
        );
        assert_eq!(
            parse("12 other.mount stop waiting\n24 mnt-archive.mount stop running").as_deref(),
            Some("archive")
        );
        for jobs in [
            "",
            "12 archive-stack.target stop running",
            "12 mnt-archive.mount start waiting",
            "12 other.mount stop waiting",
            "12 mnt-archive.mount stop done",
        ] {
            assert!(parse(jobs).is_none());
        }
    }

    #[test]
    fn require_both_edges_to_the_exact_configured_mount() {
        let cfg = Config::parse(include_str!("../examples/migration.toml")).unwrap();
        let good =
            "After=network.target mnt-archive.mount\nBindsTo=mnt-archive.mount dev-test.device";
        let check = |s: &str| validate_binding(&cfg, &cfg.services[0], s);
        assert!(check(good).is_ok());
        assert!(check(&good.replace("After", "Before")).is_err());
        assert!(check(&good.replace("BindsTo", "Wants")).is_err());
        assert!(check(&good.replace("archive.mount", "archive2.mount")).is_err());
    }

    #[test]
    fn only_absence_can_establish_a_handoff() {
        let cfg = Config::parse(include_str!("../examples/migration.toml")).unwrap();
        let entries = crate::mountinfo::parse(b"1 0 0:1 / / rw - tmpfs tmpfs rw\n").unwrap();
        let mut report =
            crate::diagnostics::inspect(&cfg.mounts[0], &entries, |_, _| unreachable!());
        let target = &cfg.services[0];
        let mut pending = Witness {
            stamp: 42,
            stopping: Some("archive".into()),
        };
        assert!(pending.covers(std::slice::from_ref(&report)));
        let mut retry = Evidence::default();
        assert!(!retry.interrupted(target, 0, std::slice::from_ref(&report)));
        assert!(retry.interrupted(target, 42, std::slice::from_ref(&report)));
        assert_eq!(retry.witnessed(target, "archive"), Some(42));
        assert_eq!(retry.witnessed(target, "other"), None);
        pending.stopping = Some("different".into());
        assert!(!pending.covers(std::slice::from_ref(&report)));
        assert!(
            Evidence::default()
                .observe(&cfg, target, std::slice::from_ref(&report))
                .unwrap()
                .is_none()
        );
        for state in [
            State::Unknown,
            State::IoError,
            State::IoTimeout,
            State::WrongDevice,
            State::WrongFilesystem,
            State::ReadOnly,
        ] {
            report.state = state;
            assert!(!Evidence::default().interrupted(target, 42, std::slice::from_ref(&report)));
            assert_eq!(
                storage(target, std::slice::from_ref(&report)),
                Storage::Unsafe
            );
        }
    }
}
