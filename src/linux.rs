use crate::diagnostics::Identity;
use std::{
    ffi::CStr,
    fs::{self, File},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub fn table() -> Result<Vec<u8>, String> {
    fs::read("/proc/self/mountinfo").map_err(|e| format!("cannot read /proc/self/mountinfo: {e}"))
}

// Events are wake-ups only. Never use the event payload to decide mount health.
// Re-arm before each snapshot so a replaced udev directory is picked up too.
pub struct Changes {
    mounts: Option<File>,
    devices: Option<OwnedFd>,
}

impl Changes {
    pub fn new() -> Self {
        Self {
            mounts: File::open("/proc/self/mountinfo").ok(),
            devices: watch_links(c"/dev/disk/by-uuid"),
        }
    }

    pub fn wait(&mut self, interval: Duration) {
        let start = Instant::now();
        let mut fds = [
            libc::pollfd {
                fd: self.mounts.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLPRI,
                revents: 0,
            },
            libc::pollfd {
                fd: self.devices.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // Negative descriptors are ignored by poll. An unavailable event source
        // leaves the timer and the other source working independently.
        loop {
            let remaining = interval.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            let millis = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            // SAFETY: fds is writable for exactly two records, and self owns
            // both descriptors for the entire call.
            let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis) };
            if result > 0 {
                // Coalesce bursts while udev updates links and mounts settle.
                thread::sleep(
                    Duration::from_millis(200).min(interval.saturating_sub(start.elapsed())),
                );
                break;
            }
            if result < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                thread::sleep(interval.saturating_sub(start.elapsed()));
                break;
            }
        }
        // Closing the old descriptors discards queued duplicate notifications.
        self.devices = None;
        *self = Self::new();
    }
}

fn watch_links(path: &CStr) -> Option<OwnedFd> {
    // SAFETY: a successful call returns a newly owned descriptor.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is valid and has no other owner.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mask = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_ONLYDIR;
    // SAFETY: path is NUL-terminated and remains valid during the call.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), mask) };
    (wd >= 0).then_some(fd)
}

// Compare device numbers instead of trusting mount source strings such as
// /dev/root. Only inspect metadata in sysfs and udev, never the data mount.
pub fn identify(device: &str, uuid: &str) -> Result<Identity, String> {
    let blocks = Path::new("/sys/dev/block");
    fs::metadata(blocks).map_err(|e| format!("cannot inspect {}: {e}", blocks.display()))?;
    if !blocks
        .join(device)
        .try_exists()
        .map_err(|e| format!("cannot inspect {device}: {e}"))?
    {
        return Ok(Identity::Absent);
    }
    let path = Path::new("/dev/disk/by-uuid").join(uuid);
    let meta = fs::metadata(&path).map_err(|e| format!("cannot verify {}: {e}", path.display()))?;
    if !meta.file_type().is_block_device() {
        return Err(format!("{} is not a block device", path.display()));
    }
    let id = meta.rdev();
    let expected = format!("{}:{}", libc::major(id), libc::minor(id));
    Ok(if expected == device {
        Identity::Verified
    } else {
        Identity::Different(expected)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_link_event_wakes_before_the_polling_deadline() {
        let path = std::env::temp_dir().join(format!("mountguard-links-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        let mut changes = Changes {
            mounts: None,
            devices: Some(watch_links(&name).unwrap()),
        };
        let link = path.join("uuid");
        std::os::unix::fs::symlink("test-device", &link).unwrap();
        let start = Instant::now();
        changes.wait(Duration::from_secs(5));
        let elapsed = start.elapsed();
        fs::remove_file(link).unwrap();
        fs::remove_dir(path).unwrap();
        assert!(elapsed < Duration::from_secs(4));
    }

    #[test]
    fn unavailable_event_sources_still_wait_for_the_timer() {
        let mut changes = Changes {
            mounts: None,
            devices: None,
        };
        let start = Instant::now();
        changes.wait(Duration::from_millis(25));
        assert!(start.elapsed() >= Duration::from_millis(25));
    }

    #[test]
    fn reads_real_mount_table() {
        let table = super::table().unwrap();
        let entries = crate::mountinfo::parse(&table).unwrap();
        // A stacked root may be ambiguous, but the table must contain records.
        assert!(!entries.is_empty());
    }
}
