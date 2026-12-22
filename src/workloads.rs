//! Opt-in enrollment on a dedicated Docker host. Only the healthy path
//! consults Docker. During loss the last verified cohort remains frozen.
use crate::{
    config::{Backend, Config, Mount, Service},
    diagnostics::{Report, State},
    discovery, handoff, protection,
};

pub fn tracked(config: &Config) -> Option<(&Mount, &Service)> {
    let mount = config.mounts.iter().find(|m| m.recovery.follow_workloads)?;
    Some((mount, config.drain_group(&mount.name)?))
}

pub fn resolve(base: &Config, ids: Vec<String>, members: Vec<String>) -> Result<Config, String> {
    let (mount, group) = tracked(base).ok_or("workload tracking disabled")?;
    // Do not learn new mount or socket dependencies. Docker and containerd
    // remain mandatory through normal config validation.
    if group.members.iter().chain(&members).any(|unit| {
        !unit.ends_with(".service") && group.members.contains(unit) != members.contains(unit)
    }) {
        return Err("mount or socket membership changed".into());
    }
    let mut candidate = base.clone();
    let policy = &mut candidate
        .mounts
        .iter_mut()
        .find(|m| m.name == mount.name)
        .unwrap()
        .recovery;
    policy.drain_containers = ids;
    let target = candidate
        .services
        .iter_mut()
        .find(|s| s.backend == Backend::Systemd && s.name == group.name)
        .unwrap();
    target.members = members;
    target
        .allow_loss_failures
        .retain(|name| target.members.contains(name));
    target
        .allow_loss_exit_one
        .retain(|name| target.members.contains(name));
    target
        .allow_failed_stops
        .retain(|name| target.members.contains(name));
    candidate.validate()
}

pub fn running() -> Result<Vec<String>, String> {
    let out = discovery::run(Backend::Docker, &["ps", "--quiet", "--no-trunc"])?;
    let mut ids: Vec<_> = out.lines().map(String::from).collect();
    ids.sort();
    Ok(ids)
}

pub fn discover(base: &Config, reports: &[Report<'_>]) -> Result<Config, String> {
    let (mount, group) = tracked(base).ok_or("workload tracking disabled")?;
    if !reports
        .iter()
        .any(|r| r.name == mount.name && r.state == State::Matched)
    {
        return Err("workload enrollment needs healthy storage".into());
    }
    handoff::binding(base, group)?;
    let members = protection::current_members(group)?;
    // Avoid activating a stopped engine through docker.socket.
    let state = discovery::run(
        Backend::Systemd,
        &[
            "show",
            "--property=ActiveState",
            "--value",
            "--",
            "docker.service",
        ],
    )?;
    if state.trim() != "active" {
        return Err("Docker is not active".into());
    }
    let root = discovery::run(Backend::Docker, &["info", "--format", "{{.DockerRootDir}}"])?;
    if std::path::Path::new(root.trim()) != std::path::Path::new(&mount.path).join("docker") {
        return Err("follow_workloads requires a dedicated Docker root at <mount>/docker".into());
    }
    resolve(base, running()?, members)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Config {
        let mut base = Config::parse(include_str!("../examples/persistent-drain.toml")).unwrap();
        base.mounts[0].recovery.follow_workloads = true;
        base.services[0].members.push("old.service".into());
        base.services[0]
            .allow_loss_failures
            .push("old.service".into());
        base.services[0]
            .allow_loss_exit_one
            .push("old.service".into());
        base.validate().unwrap()
    }

    #[test]
    fn replacements_and_new_services_do_not_edit_policy_or_inherit_exceptions() {
        let base = policy();
        let mut members = base.services[0].members.clone();
        members.pop();
        members.push("new.service".into());
        let ids = vec!["ab".repeat(32), "cd".repeat(32)];
        let effective = resolve(&base, ids.clone(), members.clone()).unwrap();
        assert_eq!(effective.mounts[0].recovery.drain_containers, ids);
        assert_eq!(effective.services[0].members, members);
        assert!(effective.services[0].allow_loss_failures.is_empty());
        assert!(effective.services[0].allow_loss_exit_one.is_empty());
        assert_eq!(base.services[0].allow_loss_failures, ["old.service"]);
        assert_eq!(base.mounts[0].recovery.drain_containers.len(), 1);
    }

    #[test]
    fn reject_invalid_cohorts_and_changes_outside_the_dedicated_target() {
        let base = policy();
        let members = base.services[0].members.clone();
        let id = "ab".repeat(32);
        for ids in [vec![], vec!["short".into()], vec![id.clone(), id.clone()]] {
            assert!(resolve(&base, ids, members.clone()).is_err());
        }
        for unit in [
            "foreign.socket",
            "other.mount",
            "mountguard-recovery.service",
            "a/b.service",
        ] {
            let mut changed = members.clone();
            changed.push(unit.into());
            assert!(resolve(&base, vec![id.clone()], changed).is_err());
        }
        for unit in crate::config::DOCKER_UNITS {
            let mut changed = members.clone();
            changed.retain(|s| s != unit);
            assert!(resolve(&base, vec![id.clone()], changed).is_err());
        }
        assert!(discover(&base, &[]).is_err());
        let mut fixed = base.clone();
        fixed.mounts[0].recovery.follow_workloads = false;
        assert!(resolve(&fixed, vec![id], members).is_err());
    }
}
