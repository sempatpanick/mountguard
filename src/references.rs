//! Inspect process references without reading files, command lines or link targets.
use crate::mountinfo::Entry;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, ffi::CString, fs, io, path::Path};

#[derive(Serialize, Deserialize, Debug)]
pub struct Reference {
    pid: u32,
    kind: String,
    device: String,
    mount_id: u64,
    pub detached: bool,
}

pub const SAMPLE_LIMIT: usize = 256;

#[derive(Default, Serialize, Deserialize)]
pub struct Scan {
    pub items: Vec<Reference>,
    pub total: usize,
    pub detached_total: usize,
    pub permission_denied: usize,
    pub incomplete: usize,
    pub other_namespaces: usize,
    pub truncated: bool,
}

impl Scan {
    // Count the entire scan. Keep detached entries at the front of the
    // bounded sample, displacing ordinary entries even late in the scan.
    fn record(&mut self, r: Reference) {
        self.total += 1;
        let index = self.detached_total;
        self.detached_total += usize::from(r.detached);
        if self.items.len() < SAMPLE_LIMIT {
            let end = self.items.len();
            let detached = r.detached;
            self.items.push(r);
            if detached {
                self.items.swap(index, end);
            }
        } else {
            self.truncated = true;
            if r.detached && index < SAMPLE_LIMIT {
                self.items[index] = r;
            }
        }
    }

    pub fn require_release(&self) -> Result<(), &'static str> {
        if self.permission_denied > 0 {
            Err("process inspection denied, check procfs permissions or inspector")
        } else if self.incomplete > 0 {
            Err("incomplete process scan, inspect manually")
        } else if self.detached_total > 0 {
            Err("detached disk references remain, inspect before recovery")
        } else if self.total > 0 {
            Err("waiting for old disk references to close")
        } else {
            Ok(())
        }
    }

    pub fn print(&self) {
        println!(
            "Process scan: {} references ({} detached, {} shown), {} incomplete ({} permission denied), {} in other namespaces",
            self.total,
            self.detached_total,
            self.items.len(),
            self.incomplete,
            self.permission_denied,
            self.other_namespaces
        );
        for r in &self.items {
            println!(
                "pid={} {} device={} mount={} detached={}",
                r.pid, r.kind, r.device, r.mount_id, r.detached
            )
        }
    }
}

fn identity(path: &Path) -> io::Result<Option<(String, u64)>> {
    let path = CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: the kernel receives a live NUL-terminated proc path and a
    // writable statx buffer. Use the syscall on both glibc and musl.
    let mut meta: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::AT_STATX_DONT_SYNC | libc::AT_NO_AUTOMOUNT,
            libc::STATX_MNT_ID,
            &mut meta,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if meta.stx_mask & libc::STATX_MNT_ID == 0 {
        return Err(io::Error::other("kernel lacks mount IDs"));
    }
    if meta.stx_dev_major == 0 {
        return Ok(None);
    }
    Ok(Some((
        format!("{}:{}", meta.stx_dev_major, meta.stx_dev_minor),
        meta.stx_mnt_id,
    )))
}

fn transient(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

pub fn scan<'a>(entries: &[Entry], devices: impl Iterator<Item = &'a str>) -> io::Result<Scan> {
    let devices: HashSet<_> = devices.collect();
    let visible: HashSet<_> = entries.iter().map(|e| (e.id, e.device.as_str())).collect();
    let own = fs::read_link("/proc/self/ns/mnt")?;
    let mut out = Scan::default();
    for proc in fs::read_dir("/proc")? {
        let proc = proc?;
        let Ok(pid) = proc.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let base = proc.path();
        let mut inspect = || -> io::Result<()> {
            if fs::read_link(base.join("ns/mnt"))? != own {
                out.other_namespaces += 1;
                return Ok(());
            }
            let mut visit = |kind: &str, path: &Path| -> io::Result<()> {
                let (device, mount_id) = match identity(path) {
                    Ok(Some(pair)) => pair,
                    Ok(None) => return Ok(()),
                    Err(e) if transient(&e) => return Ok(()),
                    Err(e) => return Err(e),
                };
                let detached = !visible.contains(&(mount_id, device.as_str()));
                if detached || devices.contains(device.as_str()) {
                    out.record(Reference {
                        pid,
                        kind: kind.into(),
                        device,
                        mount_id,
                        detached,
                    });
                }
                Ok(())
            };
            for kind in ["cwd", "root", "exe"] {
                visit(kind, &base.join(kind))?;
            }
            for fd in fs::read_dir(base.join("fd"))? {
                visit("fd", &fd?.path())?
            }
            Ok(())
        };
        if let Err(e) = inspect()
            && !transient(&e)
        {
            out.incomplete += 1;
            if e.kind() == io::ErrorKind::PermissionDenied {
                out.permission_denied += 1;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detached_references_displace_ordinary_samples_without_losing_counts() {
        let mut scan = Scan::default();
        assert!(scan.require_release().is_ok());
        for pid in 1..=800 {
            scan.record(Reference {
                pid,
                kind: "fd".into(),
                device: "8:1".into(),
                mount_id: 23,
                detached: pid > 500,
            });
            if pid == 500 {
                assert!(scan.truncated);
                assert_eq!(scan.detached_total, 0);
                assert!(scan.require_release().is_err());
            }
            if pid == 502 {
                assert_eq!(scan.items[1].pid, 502);
                assert_eq!(scan.detached_total, 2);
            }
        }
        assert_eq!(scan.total, 800);
        assert_eq!(scan.detached_total, 300);
        assert_eq!(scan.items.len(), SAMPLE_LIMIT);
        assert!(scan.items.iter().all(|r| r.detached));
        assert!(scan.require_release().is_err());
    }

    #[test]
    fn partial_visibility_never_qualifies_as_release() {
        for denied in [0, 1] {
            let scan = Scan {
                incomplete: 1,
                permission_denied: denied,
                ..Default::default()
            };
            assert!(scan.require_release().is_err());
        }
    }

    #[test]
    fn running_process_reference_is_inspectable() {
        // A tmpfs or overlay root has a synthetic major and is filtered.
        let result = identity(Path::new("/proc/self/cwd"));
        assert!(result.is_ok(), "{result:?}");
        assert!(transient(
            &identity(Path::new("/proc/self/fd/not-a-number")).unwrap_err()
        ));
    }
}
