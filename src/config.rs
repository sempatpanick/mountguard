use serde::Deserialize;
use std::collections::HashSet;

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_inspector: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_units: Vec<String>,
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub services: Vec<Service>,
}

#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Docker,
    Systemd,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub backend: Backend,
    pub name: String,
    pub mounts: Vec<String>,
    #[serde(default)]
    pub manage: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom_target: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_after_loss: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_failed_stops: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_loss_failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_loss_exit_one: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_services: Vec<String>,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub verify: bool,
    #[serde(default)]
    pub tcp_port: Option<u16>,
}

impl Service {
    #[cfg(target_os = "linux")]
    pub fn label(&self) -> String {
        let prefix = match self.backend {
            Backend::Docker => "docker",
            Backend::Systemd => "systemd",
        };
        format!("{prefix}:{}", self.name)
    }
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub name: String,
    pub path: String,
    pub uuid: String,
    pub filesystem: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_timeout_secs: Option<u64>,
    #[serde(default)]
    pub recovery: Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum DrainMode {
    Term,
    Force,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recovery {
    pub enabled: bool,
    pub cleanup_stale: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cleanup_overlays: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_release: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub check_namespaces: bool,
    pub check_orphans: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drain_containers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_drain: Option<DrainMode>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub persist_drain: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub follow_workloads: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_reconnect: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retry_until_success: bool,
    pub escalate_after_secs: Option<u64>,
    pub max_attempts: u32,
    pub initial_delay_secs: u64,
    pub max_delay_secs: u64,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            enabled: false,
            cleanup_stale: false,
            cleanup_overlays: false,
            wait_for_release: false,
            check_namespaces: false,
            check_orphans: false,
            drain_containers: Vec::new(),
            auto_drain: None,
            persist_drain: false,
            follow_workloads: false,
            wait_for_reconnect: false,
            retry_until_success: false,
            escalate_after_secs: None,
            max_attempts: 3,
            initial_delay_secs: 5,
            max_delay_secs: 60,
        }
    }
}

pub fn valid_conflict_unit(name: &str) -> bool {
    name.len() <= 255
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@:".contains(&b))
        && [".timer", ".service", ".path"]
            .iter()
            .any(|s| name.ends_with(s))
}

impl Config {
    pub fn parse(input: &str) -> Result<Self, String> {
        let config: Self =
            toml::from_str(input).map_err(|error: toml::de::Error| error.to_string())?;
        config.validate()
    }

    pub fn validate(mut self) -> Result<Self, String> {
        let config = &mut self;
        if config.mounts.is_empty() {
            return Err("define at least one [[mounts]] entry".into());
        }
        let mut names = HashSet::new();
        let mut paths = HashSet::new();
        for (index, mount) in config.mounts.iter_mut().enumerate() {
            let name = &mount.name;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(format!(
                    "mount #{}: use letters, digits, '.', '_' or '-' in the name",
                    index + 1
                ));
            }
            if !names.insert(name.clone()) {
                return Err(format!("duplicate mount name '{name}'"));
            }
            let path = &mount.path;
            if !path.starts_with('/')
                || path.chars().any(char::is_control)
                || (path != "/"
                    && path[1..]
                        .split('/')
                        .any(|part| matches!(part, "" | "." | "..")))
            {
                return Err(format!(
                    "{name}: expected a normalized absolute Linux path, got {path:?}"
                ));
            }
            if !paths.insert(path.as_str()) {
                return Err(format!("{name}: duplicate mount path {path:?}"));
            }
            if !matches!(mount.filesystem.as_str(), "ext4" | "xfs") {
                return Err(format!("{name}: filesystem must be ext4 or xfs"));
            }
            let uuid = &mut mount.uuid;
            if uuid.len() != 36
                || !uuid.bytes().enumerate().all(|(i, b)| match i {
                    8 | 13 | 18 | 23 => b == b'-',
                    _ => b.is_ascii_hexdigit(),
                })
            {
                return Err(format!(
                    "{name}: expected a filesystem UUID in 8-4-4-4-12 format"
                ));
            }
            uuid.make_ascii_lowercase();
            if let Some(seconds) = mount.io_timeout_secs
                && !(1..=30).contains(&seconds)
            {
                return Err(format!("{name}: io_timeout_secs must be between 1 and 30"));
            }
            let recovery = &mount.recovery;
            if !(1..=10).contains(&recovery.max_attempts)
                || recovery.initial_delay_secs == 0
                || recovery.initial_delay_secs > recovery.max_delay_secs
                || recovery.max_delay_secs > 3600
            {
                return Err(format!(
                    "{name}: require 1–10 attempts and 1 <= initial_delay_secs <= max_delay_secs <= 3600"
                ));
            }
            if recovery
                .escalate_after_secs
                .is_some_and(|secs| !(1..=604800).contains(&secs))
            {
                return Err(format!("{name}: escalate_after_secs must be 1–604800"));
            }
            if recovery.check_namespaces && !recovery.wait_for_release {
                return Err(format!(
                    "{name}: check_namespaces requires wait_for_release"
                ));
            }
            if recovery.wait_for_release
                && (recovery.cleanup_stale || recovery.escalate_after_secs.is_none())
            {
                return Err(format!(
                    "{name}: wait_for_release needs escalate_after_secs and cannot use cleanup_stale"
                ));
            }
            if recovery.enabled && path == "/" {
                return Err(format!("{name}: cannot recover the root filesystem"));
            }
        }
        let mut targets = HashSet::new();
        let mut members = HashSet::new();
        for service in &config.services {
            let name = &service.name;
            let systemd = service.backend == Backend::Systemd;
            let group = systemd && name.ends_with(".target");
            if (service.custom_target || service.resume_after_loss) && !group {
                return Err(format!("{name}: group options require a systemd target"));
            }
            if service.resume_after_loss && !(service.manage && service.verify) {
                return Err(format!(
                    "{name}: resume_after_loss requires manage and verify"
                ));
            }
            for unit in &service.resume_services {
                if !service.resume_after_loss
                    || !service.members.iter().any(|m| m.ends_with(".mount"))
                    || !valid_conflict_unit(unit)
                    || !unit.ends_with(".service")
                    || unit.ends_with("@.service")
                    || matches!(
                        unit.as_str(),
                        "mountguard.service" | "mountguard-recovery.service"
                    )
                    || !members.insert(unit)
                    || config
                        .services
                        .iter()
                        .any(|s| s.backend == Backend::Systemd && s.name == *unit)
                {
                    return Err(format!(
                        "{name}: resume_services needs distinct services, a mount member and resume_after_loss"
                    ));
                }
            }
            let mut exceptions = HashSet::new();
            for member in &service.allow_loss_failures {
                if !member.ends_with(".service")
                    || !service.members.contains(member)
                    || !exceptions.insert(member)
                    || !service.resume_after_loss
                    || !config.mounts.iter().any(|m| {
                        m.recovery.cleanup_overlays
                            && config
                                .drain_group(&m.name)
                                .is_some_and(|g| g.name == service.name)
                    })
                {
                    return Err(format!(
                        "{name}: allow_loss_failures needs a unique service in the overlay recovery group"
                    ));
                }
            }
            let mut exit_one = HashSet::new();
            for member in &service.allow_loss_exit_one {
                if !service.allow_loss_failures.contains(member)
                    || !exit_one.insert(member)
                    || DOCKER_UNITS.contains(&member.as_str())
                {
                    return Err(format!(
                        "{name}: allow_loss_exit_one requires distinct non-runtime services listed in allow_loss_failures"
                    ));
                }
            }
            for member in &service.allow_failed_stops {
                if !service.resume_after_loss
                    || !member.ends_with(".service")
                    || !service.members.contains(member)
                    || !exceptions.insert(member)
                {
                    return Err(format!(
                        "{name}: allow_failed_stops requires unique service members and resume_after_loss"
                    ));
                }
            }
            if group {
                if service.custom_target
                    && (name.starts_with("systemd-")
                        || name.starts_with("runlevel")
                        || matches!(
                            name.as_str(),
                            "shutdown.target"
                                | "poweroff.target"
                                | "reboot.target"
                                | "halt.target"
                                | "rescue.target"
                                | "emergency.target"
                                | "sysinit.target"
                                | "basic.target"
                                | "default.target"
                                | "multi-user.target"
                                | "graphical.target"
                                | "local-fs.target"
                                | "remote-fs.target"
                                | "network.target"
                                | "network-online.target"
                                | "umount.target"
                                | "sockets.target"
                                | "timers.target"
                                | "paths.target"
                                | "swap.target"
                                | "sleep.target"
                                | "suspend.target"
                                | "hibernate.target"
                                | "kexec.target"
                                | "final.target"
                        ))
                {
                    return Err(format!("{name}: reserved system target"));
                }
                if service.members.is_empty()
                    || (!name.starts_with("mountguard-") && !service.custom_target)
                {
                    return Err(format!(
                        "{name}: declare members and use mountguard-*.target or opt in to a custom_target"
                    ));
                }
                for member in &service.members {
                    if !member.starts_with(|c: char| c.is_ascii_alphanumeric())
                        || member.len() > 255
                        || !member
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-@:".contains(&b))
                        || ![".service", ".socket", ".mount"]
                            .iter()
                            .any(|suffix| member.ends_with(suffix))
                        || matches!(
                            member.as_str(),
                            "mountguard.service" | "mountguard-recovery.service"
                        )
                        || !members.insert(member)
                        || config
                            .services
                            .iter()
                            .any(|s| s.backend == Backend::Systemd && s.manage && &s.name == member)
                    {
                        return Err(format!(
                            "{name}: invalid or overlapping group member {member:?}"
                        ));
                    }
                }
            } else if !service.members.is_empty() {
                return Err(format!("{name}: members requires a systemd target"));
            }
            if service.tcp_port.is_some() && (!service.verify || service.tcp_port == Some(0)) {
                return Err(format!(
                    "{name}: tcp_port requires verify = true and a nonzero port"
                ));
            }
            if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
                || name.len() > 255
                || !name.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || b"._-".contains(&b)
                        || (systemd && b"@:".contains(&b))
                })
                || (systemd
                    && !group
                    && (!name.ends_with(".service")
                        || matches!(
                            name.as_str(),
                            "mountguard.service" | "mountguard-recovery.service"
                        )))
                || !targets.insert((service.backend, name))
            {
                return Err(format!("invalid or duplicate service target {name:?}"));
            }
            let mut refs = HashSet::new();
            if service.mounts.is_empty()
                || !service
                    .mounts
                    .iter()
                    .all(|m| names.contains(m.as_str()) && refs.insert(m))
            {
                return Err(format!("{name}: expected unique configured mount names"));
            }
        }
        for mount in config.mounts.iter().filter(|m| m.recovery.enabled) {
            if config
                .mounts
                .iter()
                .any(|m| m.name != mount.name && m.uuid == mount.uuid)
            {
                return Err(format!("{}: recovery requires a unique UUID", mount.name));
            }
        }
        let mut containers = HashSet::new();
        let mut automatic = false;
        for mount in &config.mounts {
            let policy = &mount.recovery;
            if policy.retry_until_success && !policy.wait_for_reconnect {
                return Err(format!(
                    "{}: retry_until_success requires wait_for_reconnect",
                    mount.name
                ));
            }
            if policy.follow_workloads && !policy.persist_drain {
                return Err(format!(
                    "{}: follow_workloads requires persist_drain",
                    mount.name
                ));
            }
            if policy.wait_for_reconnect && !policy.persist_drain {
                return Err(format!(
                    "{}: wait_for_reconnect requires persist_drain",
                    mount.name
                ));
            }
            if policy.persist_drain && (!policy.cleanup_overlays || policy.auto_drain.is_none()) {
                return Err(format!(
                    "{}: persist_drain requires cleanup_overlays and auto_drain",
                    mount.name
                ));
            }
            if policy.cleanup_overlays
                && (policy.drain_containers.is_empty()
                    || policy.escalate_after_secs.is_none_or(|secs| secs < 60)
                    || mount.io_timeout_secs.is_none()
                    || config
                        .services
                        .iter()
                        .filter(|s| s.manage && s.mounts.contains(&mount.name))
                        .count()
                        != 1
                    || config
                        .drain_group(&mount.name)
                        .is_none_or(|g| g.mounts.len() != 1)
                    || !mount
                        .path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)))
            {
                return Err(format!(
                    "{}: cleanup_overlays needs a simple mount path, io_timeout_secs, drain_containers, a dedicated group and at least 60 seconds before pause",
                    mount.name
                ));
            }
            if policy.auto_drain.is_some() {
                if automatic
                    || policy.drain_containers.is_empty()
                    || policy.escalate_after_secs.is_none_or(|s| s < 60)
                {
                    return Err("auto_drain requires one selected volume, explicit drain_containers and at least 60 seconds before pause".into());
                }
                automatic = true;
            }
            for id in &policy.drain_containers {
                if id.len() != 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || !containers.insert(id)
                {
                    return Err("drain_containers needs unique full lowercase Docker IDs".into());
                }
                if !(policy.enabled
                    && policy.check_namespaces
                    && policy.check_orphans
                    && config.drain_group(&mount.name).is_some())
                {
                    return Err(format!(
                        "{}: drain_containers requires recovery, namespace and orphan checks and a resumable Docker group",
                        mount.name
                    ));
                }
            }
        }
        let mut competitors = HashSet::new();
        for unit in &config.conflict_units {
            if !valid_conflict_unit(unit)
                || !competitors.insert(unit)
                || members.contains(unit)
                || targets.contains(&(Backend::Systemd, unit))
                || matches!(
                    unit.as_str(),
                    "mountguard.service" | "mountguard-recovery.service"
                )
            {
                return Err(format!(
                    "invalid, duplicate or overlapping conflict unit {unit:?}"
                ));
            }
        }
        Ok(self)
    }

    pub fn drain_group(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|s| {
            s.resume_after_loss
                && s.mounts.iter().any(|m| m == name)
                && DOCKER_UNITS
                    .iter()
                    .all(|u| s.members.iter().any(|m| m == u))
        })
    }
}

pub const DOCKER_UNITS: [&str; 3] = ["docker.socket", "docker.service", "containerd.service"];

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = include_str!("../examples/mountguard.toml");

    #[test]
    fn io_probe_is_optional_bounded_and_part_of_the_policy() {
        let policy = Config::parse(SAMPLE).unwrap();
        assert!(
            !serde_json::to_string(&policy)
                .unwrap()
                .contains("io_timeout_secs")
        );
        for value in ["0", "-1", "31", "true", "1.5"] {
            assert!(Config::parse(&format!("{SAMPLE}\nio_timeout_secs={value}")).is_err());
        }
        for seconds in [1, 30] {
            let cfg = Config::parse(&format!("{SAMPLE}\nio_timeout_secs={seconds}")).unwrap();
            assert_eq!(cfg.mounts[0].io_timeout_secs, Some(seconds));
            assert!(
                serde_json::to_string(&cfg)
                    .unwrap()
                    .contains("io_timeout_secs")
            );
        }
    }

    #[test]
    fn exit_one_requires_an_explicit_application_loss_exception() {
        let policy = include_str!("../examples/persistent-drain.toml")
            .replace("members = [", "members = ['app.service', 'other.service', ")
            + "\nallow_loss_failures = ['app.service','docker.service']\n";
        let parse = |list: &str| Config::parse(&format!("{policy}allow_loss_exit_one = [{list}]"));
        assert!(parse("'app.service'").is_ok());
        for bad in [
            "'other.service'",
            "'docker.service'",
            "'missing.service'",
            "'app.service','app.service'",
        ] {
            assert!(parse(bad).unwrap_err().contains("allow_loss_exit_one"));
        }
    }

    #[test]
    fn drain_authority_needs_an_exact_id_and_all_guards() {
        let id = "ab".repeat(32);
        let input = include_str!("../examples/migration.toml")
            .replace(
                "# check_namespaces = true",
                &format!(
                    "check_namespaces = true\ncheck_orphans = true\ndrain_containers = ['{id}']"
                ),
            )
            .replace(
                "\"archive-api.service\", \"archive-api.socket\"",
                "\"docker.service\", \"docker.socket\", \"containerd.service\"",
            );
        let parsed = Config::parse(&input).unwrap();
        let overlay = input
            .replace(
                "[mounts.recovery]",
                "io_timeout_secs = 2\n[mounts.recovery]\ncleanup_overlays = true",
            )
            .replace(
                "resume_after_loss = true",
                "resume_after_loss = true\nallow_loss_failures = ['docker.service']",
            );
        assert!(
            Config::parse(&overlay).unwrap().mounts[0]
                .recovery
                .cleanup_overlays
        );
        let persistent = overlay.replace(
            "cleanup_overlays = true",
            "cleanup_overlays = true\npersist_drain = true\nauto_drain = 'term'",
        );
        let reconnect = |s: &str| {
            s.replace(
                "[mounts.recovery]",
                "[mounts.recovery]\nwait_for_reconnect = true",
            )
        };
        assert!(
            Config::parse(&reconnect(&persistent)).unwrap().mounts[0]
                .recovery
                .wait_for_reconnect
        );
        let continuous = persistent.replace(
            "[mounts.recovery]",
            "[mounts.recovery]\nretry_until_success = true",
        );
        assert!(
            Config::parse(&continuous)
                .unwrap_err()
                .contains("wait_for_reconnect")
        );
        assert!(
            Config::parse(&reconnect(&continuous)).unwrap().mounts[0]
                .recovery
                .retry_until_success
        );
        assert!(
            !serde_json::to_string(&Config::parse(&reconnect(&persistent)).unwrap())
                .unwrap()
                .contains("retry_until_success")
        );
        assert!(
            Config::parse(&reconnect(&overlay))
                .unwrap_err()
                .contains("persist_drain")
        );
        assert!(
            !serde_json::to_string(&Config::parse(&persistent).unwrap())
                .unwrap()
                .contains("wait_for_reconnect")
        );
        assert!(
            Config::parse(&persistent).unwrap().mounts[0]
                .recovery
                .persist_drain
        );
        assert!(
            !serde_json::to_string(&parsed)
                .unwrap()
                .contains("persist_drain")
        );
        for bad in [
            persistent.replace("auto_drain = 'term'", ""),
            persistent.replace("cleanup_overlays = true", ""),
            overlay.replace("io_timeout_secs = 2", ""),
            overlay.replace("cleanup_overlays = true", ""),
            overlay.replace("['docker.service']", "['other.service']"),
            overlay.replace("['docker.service']", "['docker.socket']"),
            overlay.replace("check_namespaces = true", "check_namespaces = false"),
            overlay.replace("180", "59"),
            overlay.replace(&id, ""),
        ] {
            assert!(Config::parse(&bad).is_err(), "{bad}");
        }
        assert_eq!(parsed.mounts[0].recovery.auto_drain, None);
        let automatic = input.replace(
            "drain_containers =",
            "auto_drain = 'term'\ndrain_containers =",
        );
        assert_eq!(
            Config::parse(&automatic).unwrap().mounts[0]
                .recovery
                .auto_drain,
            Some(DrainMode::Term)
        );
        assert_eq!(
            Config::parse(&automatic.replace("'term'", "'force'"))
                .unwrap()
                .mounts[0]
                .recovery
                .auto_drain,
            Some(DrainMode::Force)
        );
        for invalid in [
            automatic.replace("auto_drain =", "follow_workloads = true\nauto_drain ="),
            automatic.replace("'term'", "true"),
            automatic.replace(&format!("'{id}'"), ""),
            automatic.replace("escalate_after_secs = 180", "escalate_after_secs = 59"),
            automatic.replace("escalate_after_secs = 180", ""),
            automatic.replace("wait_for_release = true", "wait_for_release = false"),
        ] {
            assert!(Config::parse(&invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parsed.mounts[0].recovery.drain_containers,
            std::slice::from_ref(&id)
        );
        for bad in [
            input.replace(&id, "db"),
            input.replace(&id, &id.to_uppercase()),
            input.replace(&id, &format!("{id}', '{id}")),
            input.replace("enabled = true", "enabled = false"),
            input.replace("check_orphans = true", "check_orphans = false"),
            input.replace("check_namespaces = true", "check_namespaces = false"),
            input.replace("docker.socket", "other.socket"),
            input.replace("resume_after_loss = true", "resume_after_loss = false"),
        ] {
            assert!(Config::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn require_bound_companions_and_host_release_checks() {
        let base = include_str!("../examples/migration.toml");
        let input = base.replace("archive-api.socket", "archive-log.mount");
        let good = format!("{input}\nresume_services = ['sync.service']\n");
        assert!(Config::parse(&good).is_ok());
        for bad in [
            good.replace("archive-log.mount", "archive-api.socket"),
            good.replace("resume_after_loss = true", "resume_after_loss = false"),
            good.replace("sync.service", "archive-api.service"),
            good.replace("sync.service", "mountguard.service"),
            good.replace("sync.service", "sync.timer"),
            good.replace("sync.service", "*.service"),
            good.replace("sync.service", "sync.service','sync.service"),
            format!("conflict_units = ['sync.service']\n{good}"),
            good.replace("wait_for_release = true", "check_namespaces = true"),
        ] {
            assert!(Config::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn optional_host_checks_preserve_old_checkpoint_keys() {
        let previous = serde_json::to_string(&Config::parse(SAMPLE).unwrap()).unwrap();
        assert!(!previous.contains("drain_containers"));
        assert!(!previous.contains("conflict_units"));
        assert!(!previous.contains("use_inspector"));
        assert!(!previous.contains("check_namespaces"));
        assert!(!previous.contains("resume_services"));
        let input = format!("use_inspector=true\nconflict_units=['legacy.timer']\n{SAMPLE}");
        let c = Config::parse(&input).unwrap();
        assert!(c.use_inspector);
        assert_eq!(c.conflict_units, ["legacy.timer"]);
        for bad in [
            "*.timer",
            "legacy.timer','legacy.timer",
            "mountguard.service",
            "--help",
        ] {
            assert!(Config::parse(&input.replace("legacy.timer", bad)).is_err());
        }
    }

    #[test]
    fn recovery_is_explicit_and_bounded() {
        let input = format!("{SAMPLE}\n[mounts.recovery]\n");
        assert!(!Config::parse(&input).unwrap().mounts[0].recovery.enabled);
        let enabled = format!("{input}enabled = true\n");
        assert_eq!(
            Config::parse(&enabled).unwrap().mounts[0]
                .recovery
                .max_attempts,
            3
        );
        for bad in [
            "max_attempts = 0",
            "max_attempts = 11",
            "initial_delay_secs = 0",
            "max_delay_secs = 4",
            "max_delay_secs = 3601",
            "repair = true",
        ] {
            assert!(Config::parse(&format!("{enabled}{bad}")).is_err());
        }
        assert!(Config::parse(&enabled.replace("/srv", "/")).is_err());
        let other = SAMPLE
            .replace("external-ssd", "other")
            .replace("/srv", "/other");
        assert!(Config::parse(&format!("{enabled}{other}")).is_err());
    }

    #[test]
    fn validates_exact_targets_and_mount_references() {
        let entry = r#"
[[services]]
backend = "systemd"
name = "worker@1.service"
mounts = ["external-ssd"]
"#;
        let good = format!("{SAMPLE}{entry}");
        assert!(!Config::parse(&good).unwrap().services[0].manage);
        for invalid in [
            "*.service",
            "--all.service",
            "mountguard.service",
            "a/b.service",
            "worker",
        ] {
            assert!(Config::parse(&good.replace("worker@1.service", invalid)).is_err());
        }
        assert!(Config::parse(&format!("{good}{entry}")).is_err());
        assert!(Config::parse(&good.replace("[\"external-ssd\"]", "[\"other\"]")).is_err());
        assert!(Config::parse(&good.replace("systemd", "docker")).is_err());
    }

    #[test]
    fn advanced_options_are_bounded_and_groups_are_explicit() {
        let sample = include_str!("../examples/workloads.toml");
        let cfg = Config::parse(sample).unwrap();
        assert!(cfg.mounts[0].recovery.check_orphans);
        assert_eq!(cfg.services[0].tcp_port, Some(8080));
        for (from, to) in [
            ("= 300", "= 0"),
            ("= 300", "= 604801"),
            ("= 8080", "= 0"),
            ("verify = true", "verify = false"),
            ("mountguard-archive.target", "shutdown.target"),
            ("archive-api.socket", "archive-api.service"),
            ("archive-api.socket", "bad.target"),
            ("archive-api.socket", "mountguard-recovery.service"),
            ("archive-api.service", "*.service"),
            ("mountguard-archive.target", "regular.service"),
        ] {
            assert!(Config::parse(&sample.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn custom_groups_and_waiting_are_explicit() {
        let policy = include_str!("../examples/migration.toml");
        assert!(Config::parse(policy).unwrap().services[0].resume_after_loss);
        for (from, to) in [
            ("custom_target = true", "custom_target = false"),
            ("archive-stack.target", "multi-user.target"),
            ("archive-stack.target", "shutdown.target"),
            ("archive-stack.target", "worker.service"),
            ("manage = true", "manage = false"),
            ("verify = true", "verify = false"),
            ("escalate_after_secs = 180", ""),
            (
                "wait_for_release = true",
                "wait_for_release = true\ncleanup_stale = true",
            ),
        ] {
            assert!(Config::parse(&policy.replace(from, to)).is_err(), "{from}");
        }
    }

    #[test]
    fn failed_stop_exceptions_are_narrow_and_optional() {
        let base = include_str!("../examples/migration.toml");
        let config = Config::parse(base).unwrap();
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("allow_failed_stops")
        );
        let policy = |list: &str| format!("{base}\nallow_failed_stops = [{list}]");
        let good = policy("'archive-api.service'");
        assert!(Config::parse(&good).is_ok());
        assert!(
            Config::parse(&good.replace("resume_after_loss = true", "resume_after_loss = false"))
                .is_err()
        );
        for list in [
            "'archive-api.socket'",
            "'other.service'",
            "'archive-api.service','archive-api.service'",
        ] {
            assert!(Config::parse(&policy(list)).is_err());
        }
    }

    #[test]
    fn normalizes_uuid_and_accepts_root() {
        let input = SAMPLE.replace("/srv", "/").replace("abcd", "ABCD");
        let config = Config::parse(&input).unwrap();
        assert!(config.mounts[0].uuid.contains("abcd"));
    }
    #[test]
    fn rejects_unsafe_or_ambiguous_inputs() {
        for invalid in ["srv", "/srv/", "//srv", "/a/../srv", "/./srv", ""] {
            assert!(Config::parse(&SAMPLE.replace("/srv", invalid)).is_err());
        }
        for invalid in [
            "mounts = []".into(),
            SAMPLE.replace("ext4", "btrfs"),
            SAMPLE.replace("12345678", "../bad"),
            format!("{SAMPLE}auto_recover = true"),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
    }
    #[test]
    fn enforces_unique_paths_and_names() {
        for (key, change) in [
            ("name", SAMPLE.replace("/srv", "/other")),
            ("path", SAMPLE.replace("external-ssd", "backup")),
        ] {
            assert!(
                Config::parse(&format!("{SAMPLE}{change}"))
                    .unwrap_err()
                    .contains(key)
            );
        }
    }
}
