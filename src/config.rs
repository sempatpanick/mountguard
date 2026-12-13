use serde::Deserialize;
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub mounts: Vec<Mount>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub name: String,
    pub path: String,
    pub uuid: String,
    pub filesystem: String,
}

impl Config {
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut config: Self =
            toml::from_str(input).map_err(|error: toml::de::Error| error.to_string())?;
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
            if !names.insert(name.as_str()) {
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
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = include_str!("../examples/mountguard.toml");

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
