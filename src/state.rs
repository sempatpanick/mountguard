//! Crash-safe checkpoints. Only a privileged, exclusively locked controller writes.
use crate::config::Config;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    policy: String,
}

impl Store {
    pub fn open(dir: &Path, config: &Config, policy: &str) -> Result<Self, String> {
        if !dir.is_absolute()
            || dir == Path::new("/")
            || fs::canonicalize(dir).as_deref().ok() != Some(dir)
            || config
                .mounts
                .iter()
                .any(|m| m.path != "/" && dir.starts_with(&m.path))
        {
            return Err(
                "state directory must be an independent absolute directory without symlinks".into(),
            );
        }
        for p in dir.ancestors() {
            let m = fs::symlink_metadata(p).map_err(|e| e.to_string())?;
            if !m.is_dir() || m.uid() != 0 || m.mode() & (if p == dir { 0o077 } else { 0o022 }) != 0
            {
                return Err(
                    "use a private root-owned state directory under protected ancestors".into(),
                );
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            policy: policy.to_owned(),
        })
    }

    pub fn load<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T, String> {
        let path = self.dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e.to_string()),
            Ok(m) => m,
        };
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return Err(format!("unsafe state file {name}"));
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let (version, policy, data): (u32, String, T) = serde_json::from_slice(&bytes)
            .map_err(|_| format!("invalid {name}, inspect manually"))?;
        if version != 1 || policy != self.policy {
            return Err(format!(
                "policy or version changed for {name}, review saved state before restarting"
            ));
        }
        Ok(data)
    }

    pub fn save<T: Serialize>(&self, name: &str, data: &T) -> Result<(), String> {
        self.commit(name, data)
            .map_err(|e| format!("cannot checkpoint {name}: {e}"))
    }

    fn commit<T: Serialize>(&self, name: &str, data: &T) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{name}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        serde_json::to_writer(&mut file, &(1, &self.policy, data))?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(tmp, self.dir.join(name))?;
        File::open(&self.dir)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkpoints_reject_corruption_policy_changes_and_incomplete_writes() {
        let dir = std::env::temp_dir().join(format!("mountguard-state-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut store = Store {
            dir: dir.clone(),
            policy: "first".into(),
        };
        store.save("test", &42u32).unwrap();
        let bytes = fs::read(dir.join("test")).unwrap();
        let (_, _, n): (u32, String, u32) = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(n, 42);
        // Non-root tests must also refuse a user-owned checkpoint.
        if fs::metadata(&dir).unwrap().uid() == 0 {
            assert_eq!(store.load::<u32>("test").unwrap(), 42);
        }
        store.policy = "other".into();
        assert!(store.load::<u32>("test").is_err());
        fs::write(dir.join(".test.tmp"), "").unwrap();
        assert!(store.save("test", &43u32).is_err());
        assert_eq!(fs::read(dir.join("test")).unwrap(), bytes);
        fs::write(dir.join("test"), "{").unwrap();
        assert!(store.load::<u32>("test").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
