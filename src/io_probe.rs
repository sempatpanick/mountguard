//! Keep potentially blocking filesystem operations out of the controller.
use crate::{
    config::Config,
    diagnostics::{Report, State},
    mountinfo::{self, Entry},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::CString,
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const INVALID: u8 = 10;
const READ_FAILED: u8 = 11;
const CORRUPT: u8 = 12;

// Pin a regular file before opening for I/O. Reject symlinks, device nodes,
// FIFOs and files from another mount (including a file bind on the same disk).
fn on_mount(file: &File, id: u64) -> bool {
    fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).is_ok_and(|info| {
        info.lines().any(|line| {
            line.strip_prefix("mnt_id:")
                .and_then(|n| n.trim().parse().ok())
                == Some(id)
        })
    })
}

pub fn read_marker(root: &Path, mount_id: u64) -> u8 {
    let Ok(path) = CString::new(
        root.join(".mountguard-probe")
            .as_os_str()
            .as_encoded_bytes(),
    ) else {
        return INVALID;
    };
    // OpenOptions can mask out O_PATH. A plain read open could block on
    // a FIFO or open a device before we have checked its type.
    // SAFETY: path is NUL terminated and these flags do not require a mode.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return INVALID;
    }
    // SAFETY: open returned a new owned descriptor.
    let pin = unsafe { File::from_raw_fd(fd) };
    if !on_mount(&pin, mount_id) || !pin.metadata().is_ok_and(|m| m.is_file() && m.len() == 4096) {
        return INVALID;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(format!("/proc/self/fd/{}", pin.as_raw_fd()))
    else {
        return READ_FAILED;
    };
    #[repr(align(4096))]
    struct Block([u8; 4096]);
    let mut block = Block([0; 4096]);
    match file.read_at(&mut block.0, 0) {
        Ok(4096) if block.0 == [b'M'; 4096] => 0,
        Ok(4096) => CORRUPT,
        _ => READ_FAILED,
    }
}

// All snapshots run on the controller thread, including pre-action rechecks.
// A task stuck in uninterruptible I/O may survive SIGKILL. Never wait on it
// synchronously or start another probe for that mount while it is outstanding.
thread_local! {
    static RETIRING: RefCell<HashMap<String, Child>> = RefCell::default();
}

struct Probe {
    child: Child,
    deadline: Instant,
    index: usize,
}

fn failed(report: &mut Report<'_>, reason: &str) {
    report.state = State::IoError;
    report.detail = reason.into();
}

fn timeout(report: &mut Report<'_>) {
    report.state = State::IoTimeout;
    report.detail = "direct read probe timed out".into();
}

fn finish(
    mut probes: Vec<Probe>,
    reports: &mut [Report<'_>],
    retiring: &mut HashMap<String, Child>,
) {
    while !probes.is_empty() {
        for i in (0..probes.len()).rev() {
            let probe = &mut probes[i];
            let report = &mut reports[probe.index];
            match probe.child.try_wait() {
                Ok(None) if Instant::now() < probe.deadline => continue,
                Ok(Some(_)) if Instant::now() >= probe.deadline => timeout(report),
                Ok(Some(status)) => match status.code() {
                    Some(0) => report.detail.push_str(", direct read verified"),
                    Some(code) if code == i32::from(INVALID) => failed(
                        report,
                        "missing, inaccessible or invalid .mountguard-probe on expected mount",
                    ),
                    Some(code) if code == i32::from(READ_FAILED) => {
                        failed(report, "direct read failed, short or unsupported")
                    }
                    Some(code) if code == i32::from(CORRUPT) => {
                        failed(report, "direct read returned incorrect marker data")
                    }
                    _ => failed(report, "read probe worker failed"),
                },
                result => {
                    if result.is_err() {
                        failed(report, "cannot supervise read probe");
                    } else {
                        timeout(report);
                    }
                    let mut child = probes.swap_remove(i).child;
                    let _ = child.kill();
                    if !matches!(child.try_wait(), Ok(Some(_))) {
                        retiring.insert(report.name.to_owned(), child);
                    }
                    continue;
                }
            }
            probes.swap_remove(i);
        }
        if !probes.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

pub fn check(config: &Config, entries: &[Entry], reports: &mut [Report<'_>]) {
    RETIRING.with_borrow_mut(|retiring| {
        retiring.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
        let mut probes = Vec::new();
        for (index, (mount, report)) in config.mounts.iter().zip(&mut *reports).enumerate() {
            let Some(seconds) = mount.io_timeout_secs else {
                continue;
            };
            if report.state != State::Matched {
                continue;
            }
            if retiring.contains_key(report.name) {
                timeout(report);
                continue;
            }
            let Ok(Some(entry)) = mountinfo::lookup(entries, report.path) else {
                failed(report, "cannot verify probe mount ID");
                continue;
            };
            let deadline = Instant::now() + Duration::from_secs(seconds);
            match Command::new("/proc/self/exe")
                .args(["probe-io", report.path, &entry.id.to_string()])
                .current_dir("/")
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => probes.push(Probe {
                    child,
                    deadline,
                    index,
                }),
                Err(_) => failed(report, "cannot start read probe"),
            }
        }
        finish(probes, reports, retiring);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{Identity, inspect};

    #[test]
    fn slow_worker_cannot_hold_another_mount_or_report_success() {
        let cfg = Config::parse(include_str!("../examples/mountguard.toml")).unwrap();
        let entries = mountinfo::parse(include_bytes!("../tests/fixtures/mountinfo")).unwrap();
        let matched = || inspect(&cfg.mounts[0], &entries, |_, _| Ok(Identity::Verified));
        let mut reports = [matched(), matched()];
        let start = Instant::now();
        let probes = ["20", "0"]
            .into_iter()
            .enumerate()
            .map(|(index, delay)| Probe {
                child: Command::new("/bin/sleep").arg(delay).spawn().unwrap(),
                deadline: start + Duration::from_millis(300),
                index,
            })
            .collect();
        let mut retiring = HashMap::new();
        finish(probes, &mut reports, &mut retiring);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(reports[0].state, State::IoTimeout);
        assert_eq!(reports[1].state, State::Matched);
        assert!(reports[1].detail.contains("direct read verified"));
        for mut child in retiring.into_values() {
            assert!(!child.wait().unwrap().success());
        }
    }
}
