//! Inspect process references without reading files, command lines or link targets.
use crate::mountinfo::Entry;
use serde::Serialize;
use std::{collections::HashSet, ffi::CString, fs, io, path::Path};

#[derive(Serialize, Debug)]
pub struct Reference {
    pid: u32,
    kind: &'static str,
    device: String,
    mount_id: u64,
    pub detached: bool,
}

#[derive(Default, Serialize)]
pub struct Scan {
    pub items: Vec<Reference>,
    pub incomplete: usize,
    pub other_namespaces: usize,
    pub truncated: bool,
}

impl Scan {
    pub fn print(&self) {
        println!(
            "Process scan: {} incomplete, {} in other namespaces",
            self.incomplete, self.other_namespaces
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
            let mut visit = |kind, path: &Path| -> io::Result<()> {
                let (device, mount_id) = match identity(path) {
                    Ok(Some(pair)) => pair,
                    Ok(None) => return Ok(()),
                    Err(e) if transient(&e) => return Ok(()),
                    Err(e) => return Err(e),
                };
                let detached = !visible.contains(&(mount_id, device.as_str()));
                if detached || devices.contains(device.as_str()) {
                    if out.items.len() < 256 {
                        out.items.push(Reference {
                            pid,
                            kind,
                            device,
                            mount_id,
                            detached,
                        });
                    } else {
                        out.truncated = true
                    }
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
            out.incomplete += 1
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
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
