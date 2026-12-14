use crate::{
    config::Mount,
    mountinfo::{self, Entry},
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Matched,
    Missing,
    WrongFilesystem,
    WrongDevice,
    ReadOnly,
    DeviceMissing,
    IoError,
    IoTimeout,
    Unknown,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Report<'a> {
    pub name: &'a str,
    pub path: &'a str,
    pub expected_uuid: &'a str,
    pub expected_filesystem: &'a str,
    pub filesystem: Option<String>,
    pub device: Option<String>,
    #[serde(skip)]
    pub mount_id: Option<u64>,
    pub read_only: Option<bool>,
    pub state: State,
    pub detail: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
}

pub enum Identity {
    Verified,
    Different(String),
    Absent,
}

pub fn inspect<'a>(
    mount: &'a Mount,
    entries: &[Entry],
    identify: impl FnOnce(&str, &str) -> Result<Identity, String>,
) -> Report<'a> {
    let mut report = Report {
        name: &mount.name,
        path: &mount.path,
        expected_uuid: &mount.uuid,
        expected_filesystem: &mount.filesystem,
        filesystem: None,
        device: None,
        mount_id: None,
        read_only: None,
        state: State::Unknown,
        detail: String::new(),
        services: Vec::new(),
    };
    let entry = match mountinfo::lookup(entries, &mount.path) {
        Err(reason) => {
            report.detail = reason.into();
            return report;
        }
        Ok(None) => {
            report.state = State::Missing;
            report.detail = "no mount at this exact path".into();
            return report;
        }
        Ok(Some(entry)) => entry,
    };
    report.device = Some(entry.device.clone());
    report.mount_id = Some(entry.id);
    report.filesystem = Some(entry.filesystem.clone());
    report.read_only = Some(entry.read_only);
    (report.state, report.detail) = if entry.filesystem != mount.filesystem {
        (
            State::WrongFilesystem,
            format!("expected {}, found {}", mount.filesystem, entry.filesystem),
        )
    } else if !entry.full_root {
        (
            State::Unknown,
            "mount exposes a subdirectory of the filesystem".into(),
        )
    } else {
        match identify(&entry.device, &mount.uuid) {
            Err(error) => (State::Unknown, error),
            Ok(Identity::Absent) => (
                State::DeviceMissing,
                format!("{} missing from sysfs, possible stale mount", entry.device),
            ),
            Ok(Identity::Different(expected)) => (
                State::WrongDevice,
                format!(
                    "UUID resolves to {expected}, mounted device is {}",
                    entry.device
                ),
            ),
            Ok(Identity::Verified) if entry.read_only => (
                State::ReadOnly,
                "UUID matched, mount or filesystem is read-only".into(),
            ),
            Ok(Identity::Verified) => (
                State::Matched,
                "UUID and filesystem match, flags are read-write".into(),
            ),
        }
    };
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn check(path: &str, identity: Result<Identity, String>) -> State {
        let mut config = Config::parse(include_str!("../examples/mountguard.toml")).unwrap();
        config.mounts[0].path = path.into();
        let entries = mountinfo::parse(include_bytes!("../tests/fixtures/mountinfo")).unwrap();
        inspect(&config.mounts[0], &entries, |device, uuid| {
            assert_eq!(device, "8:2");
            assert_eq!(uuid, "12345678-abcd-4321-9876-abcdef123456");
            identity
        })
        .state
    }

    #[test]
    fn checks_exact_path_and_filesystem_before_identity() {
        assert_eq!(check("/srv/data", Ok(Identity::Verified)), State::Missing);
        assert_eq!(
            check("/media/My Disk", Ok(Identity::Verified)),
            State::WrongFilesystem
        );
        assert_eq!(check("/bind", Ok(Identity::Verified)), State::Unknown);
    }

    #[test]
    fn requires_positive_identity_evidence() {
        assert_eq!(check("/srv", Ok(Identity::Verified)), State::Matched);
        assert_eq!(check("/srv", Ok(Identity::Absent)), State::DeviceMissing);
        assert_eq!(
            check("/srv", Ok(Identity::Different("8:3".into()))),
            State::WrongDevice
        );
        assert_eq!(
            check("/srv", Err("permission denied".into())),
            State::Unknown
        );
    }

    #[test]
    fn verified_read_only_mount_fails_the_check() {
        let mut config = Config::parse(include_str!("../examples/mountguard.toml")).unwrap();
        config.mounts[0].path = "/media/My Disk".into();
        config.mounts[0].filesystem = "xfs".into();
        let entries = mountinfo::parse(include_bytes!("../tests/fixtures/mountinfo")).unwrap();
        let report = inspect(&config.mounts[0], &entries, |_, _| Ok(Identity::Verified));
        assert_eq!(report.state, State::ReadOnly);
        assert_eq!(report.read_only, Some(true));
    }
}
