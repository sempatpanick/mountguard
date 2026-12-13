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
            "--property=Id,LoadState,ActiveState,ActiveEnterTimestampMonotonic",
            "--",
            &target.name,
        ],
    )?;
    let props: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    let state = if running { "active" } else { "inactive" };
    if props.get("Id") != Some(&target.name.as_str())
        || props.get("LoadState") != Some(&"loaded")
        || props.get("ActiveState") != Some(&state)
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
    group_state(target, false)?;
    activation(target, false)
}

#[derive(Default)]
pub struct Evidence(HashMap<String, u64>);

impl Evidence {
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
        match storage(target, reports) {
            Storage::Present => {
                self.0.remove(&key);
                binding(config, target)?;
                let before = activation(target, true)?;
                group_state(target, true)?;
                if activation(target, true)? == before
                    && storage(target, &crate::snapshot(config)?) == Storage::Present
                {
                    self.0.insert(key, before);
                }
            }
            Storage::Lost => {
                if let Some(&before) = self.0.get(&key) {
                    // Allow asynchronous member stops to settle on later polls.
                    let after = inactive(config, target)?;
                    self.0.remove(&key);
                    if before == after
                        && storage(target, &crate::snapshot(config)?) == Storage::Lost
                    {
                        return Ok(Some(before));
                    }
                    return Err("group activation or storage changed during handoff".into());
                }
            }
            Storage::Unsafe => {
                self.0.remove(&key);
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(
            Evidence::default()
                .observe(&cfg, target, std::slice::from_ref(&report))
                .unwrap()
                .is_none()
        );
        for state in [
            State::Unknown,
            State::WrongDevice,
            State::WrongFilesystem,
            State::ReadOnly,
        ] {
            report.state = state;
            assert_eq!(
                storage(target, std::slice::from_ref(&report)),
                Storage::Unsafe
            );
        }
    }
}
