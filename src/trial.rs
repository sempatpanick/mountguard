//! Generate only prevalidated mask names. Neither command installs or runs a generator.
use crate::config::Config;
use std::fmt::Write;

const ENTRY: &str = "/run/systemd/system-generators/mountguard-trial";
const BACKING: &str = "/var/lib/mountguard-trial/generator";

pub fn script(config: &Config) -> String {
    let mut out = format!(
        r#"#!/bin/sh
set -eu
# One boot only. On noexec /run use a runtime link to {BACKING}.
# This script must never be registered as a persistent generator.
test "$0" = {ENTRY}
test -n "$2"
"#
    );
    for unit in &config.conflict_units {
        writeln!(out, r#"/usr/bin/ln -s /dev/null "$2/{unit}""#).unwrap();
    }
    out
}

#[cfg(target_os = "linux")]
pub use linux::check;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        ffi::CString,
        fs, io,
        mem::MaybeUninit,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
        path::Path,
    };

    #[derive(serde::Serialize)]
    pub struct Plan {
        runtime_noexec: bool,
        entry: &'static str,
        executable: &'static str,
        staged: bool,
        registered: bool,
    }

    impl Plan {
        pub fn description(&self) -> String {
            let mode = if self.entry == self.executable {
                "direct executable".to_owned()
            } else {
                format!("runtime link to {}", self.executable)
            };
            format!(
                "{}: {mode}, runtime_noexec={}, staged={}, registered={}, verify effective masks separately",
                self.entry, self.runtime_noexec, self.staged, self.registered
            )
        }
    }

    fn flags(path: &Path) -> Result<libc::c_ulong, String> {
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let mut st = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the string is NUL-terminated and statvfs initializes st on success.
        if unsafe { libc::statvfs(name.as_ptr(), st.as_mut_ptr()) } != 0 {
            return Err(format!(
                "{}: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        // SAFETY: statvfs succeeded above.
        Ok(unsafe { st.assume_init() }.f_flag)
    }

    fn metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
        match fs::symlink_metadata(path) {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    // Check every existing path component, including the nearest ancestor
    // when the generator directory has not been created yet.
    fn parent_flags(path: &Path) -> Result<libc::c_ulong, String> {
        let mut parent = Path::new("/");
        let dirs: Vec<_> = path.ancestors().skip(1).collect();
        for dir in dirs.into_iter().rev() {
            let Some(m) = metadata(dir)? else { break };
            if !m.is_dir() || m.uid() != 0 || m.mode() & 0o022 != 0 {
                return Err(format!("untrusted generator directory {}", dir.display()));
            }
            parent = dir;
        }
        flags(parent)
    }

    fn verified_file(path: &Path, expected: &str) -> Result<bool, String> {
        let Some(m) = metadata(path)? else {
            return Ok(false);
        };
        if !m.is_file()
            || m.uid() != 0
            || m.nlink() != 1
            || m.mode() & 0o7022 != 0
            || m.mode() & 0o100 == 0
            || m.len() != expected.len() as u64
            || flags(path)? & libc::ST_NOEXEC != 0
            || fs::read(path).map_err(|e| e.to_string())? != expected.as_bytes()
        {
            return Err(format!(
                "{} is unsafe, non-executable or differs from this policy and version",
                path.display()
            ));
        }
        Ok(true)
    }

    fn choose(noexec: bool, link: Option<&Path>, registered: bool) -> Result<&'static str, String> {
        if let Some(dest) = link {
            if dest != Path::new(BACKING) {
                return Err(format!("unexpected generator link, require {BACKING}"));
            }
            return Ok(BACKING);
        }
        if noexec && registered {
            return Err(format!(
                "direct generator on noexec filesystem, use a runtime link to {BACKING}"
            ));
        }
        Ok(if noexec { BACKING } else { ENTRY })
    }

    pub fn check(config: &Config) -> Result<Plan, String> {
        for dir in ["/etc", "/usr/local/lib", "/usr/lib"] {
            let file = Path::new(dir).join("systemd/system-generators/mountguard-trial");
            if metadata(&file)?.is_some() {
                return Err(format!(
                    "persistent generator collision at {}",
                    file.display()
                ));
            }
        }
        let entry = Path::new(ENTRY);
        let runtime = parent_flags(entry)?;
        if runtime & libc::ST_RDONLY != 0 {
            return Err("read-only runtime generator directory".into());
        }
        let runtime_noexec = runtime & libc::ST_NOEXEC != 0;
        let meta = metadata(entry)?;
        let registered = meta.is_some();
        let link = if let Some(m) = meta
            && m.is_symlink()
        {
            if m.uid() != 0 {
                return Err("generator link must belong to root".into());
            }
            Some(fs::read_link(entry).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let executable = choose(runtime_noexec, link.as_deref(), registered)?;
        let path = Path::new(executable);
        if config
            .mounts
            .iter()
            .any(|m| m.path != "/" && (path.starts_with(&m.path) || entry.starts_with(&m.path)))
        {
            return Err("keep generator paths outside monitored storage".into());
        }
        let parent = parent_flags(path)?;
        if parent & libc::ST_NOEXEC != 0 {
            return Err(format!("noexec prevents running {executable}"));
        }
        let staged = verified_file(path, &script(config))?;
        if !staged && (registered || parent & libc::ST_RDONLY != 0) {
            return Err(format!(
                "missing generator at {executable}, broken link or read-only storage"
            ));
        }
        for tool in ["/bin/sh", "/usr/bin/ln"] {
            let file = Path::new(tool);
            let m = fs::metadata(file).map_err(|e| format!("{tool}: {e}"))?;
            if !m.is_file()
                || m.uid() != 0
                || m.mode() & 0o022 != 0
                || m.mode() & 0o111 == 0
                || flags(file)? & libc::ST_NOEXEC != 0
            {
                return Err(format!(
                    "untrusted or unavailable generator dependency {tool}"
                ));
            }
        }
        Ok(Plan {
            runtime_noexec,
            entry: ENTRY,
            executable,
            staged,
            registered,
        })
    }

    #[test]
    fn noexec_requires_a_known_link_and_never_accepts_a_direct_script() {
        assert_eq!(choose(false, None, false).unwrap(), ENTRY);
        assert_eq!(choose(true, None, false).unwrap(), BACKING);
        assert_eq!(
            choose(true, Some(Path::new(BACKING)), true).unwrap(),
            BACKING
        );
        assert!(choose(true, None, true).is_err());
        assert!(choose(false, Some(Path::new("/tmp/other")), true).is_err());
    }
}
