//! Docker identity checks shared by manual and opt-in automatic cleanup.
pub mod automatic;
mod journal;
use crate::{
    config::{Backend, Config, DOCKER_UNITS, Mount, Service},
    diagnostics::State,
    discovery, handoff, mountinfo, orphans, ownership, protection, recovery,
    state::Store,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(clap::Args)]
pub struct Options {
    /// Full Docker ID explicitly listed in drain_containers
    #[arg(long)]
    container: String,
    /// Private, root-owned checkpoint directory outside monitored storage
    #[arg(long, required_unless_present = "check")]
    state_dir: Option<PathBuf>,
    /// Check healthy identity evidence without writing a record
    #[arg(long, conflicts_with_all = ["apply", "record", "state_dir"])]
    check: bool,
    /// Save identity while the mount and workload are healthy
    #[arg(long, conflicts_with = "apply")]
    record: bool,
    /// Request termination after verified device loss and runtime shutdown
    #[arg(long)]
    apply: bool,
    /// Permit SIGKILL after SIGTERM and a ten-second wait per process
    #[arg(long, requires = "apply")]
    force: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Process {
    pid: i32,
    start: u64,
    namespace: u64,
    cgroup: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    boot: String,
    id: String,
    device: String,
    activations: Vec<u64>,
    init: Option<Process>,
    shim: Process,
    executable: (u64, u64),
}

fn read(path: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("cannot inspect {path}: {e}"))
}

fn inode(path: &str) -> Result<u64, String> {
    fs::metadata(path)
        .map(|m| m.ino())
        .map_err(|e| format!("{path}: {e}"))
}

pub(crate) fn host() -> Result<(), String> {
    // SAFETY: geteuid has no arguments or preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("drain requires host root".into());
    }
    for ns in ["mnt", "pid", "cgroup", "user"] {
        if inode(&format!("/proc/self/ns/{ns}"))? != inode(&format!("/proc/1/ns/{ns}"))? {
            return Err("drain requires the host namespaces".into());
        }
    }
    Ok(())
}

// Fields after the final ')' start at field 3. comm can contain spaces and ')'.
fn stat_fields(stat: &str) -> Option<(i32, u64)> {
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some((parent, start))
}

fn process(pid: i32) -> Result<(Process, i32), String> {
    if pid <= 1 {
        return Err("invalid process identity".into());
    }
    let root = format!("/proc/{pid}");
    let (parent, start) =
        stat_fields(&read(&format!("{root}/stat"))?).ok_or("invalid process stat")?;
    let cgroup = read(&format!("{root}/cgroup"))?;
    let namespace = inode(&format!("{root}/ns/pid"))?;
    Ok((
        Process {
            pid,
            start,
            namespace,
            cgroup,
        },
        parent,
    ))
}

fn same_scope(cgroup: &str, scope: &str) -> bool {
    let path = cgroup.trim_end();
    path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|tail| tail.starts_with('/'))
}

// Exiting namespace PID 1 also kills processes that joined its namespace
// from a different container. Refuse those layouts even with --force.
fn private_scope(namespace: u64, scope: &str) -> io::Result<()> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let root = entry.path();
        let inspect = || -> io::Result<bool> {
            Ok(fs::metadata(root.join("ns/pid"))?.ino() != namespace
                || same_scope(&fs::read_to_string(root.join("cgroup"))?, scope))
        };
        match inspect() {
            Ok(true) => {}
            Ok(false) => {
                return Err(io::Error::other(
                    "PID namespace shared outside the recorded scope",
                ));
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => {
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn verify_init(init: &Process, id: &str, device: &str) -> Result<(), String> {
    let root = format!("/proc/{}", init.pid);
    let status = read(&format!("{root}/status"))?;
    let pids = status
        .lines()
        .find_map(|s| s.strip_prefix("NSpid:"))
        .ok_or("missing PID namespace")?;
    if init.cgroup.trim_end() != format!("0::/system.slice/docker-{id}.scope")
        || init.namespace == inode("/proc/1/ns/pid")?
        || pids.split_whitespace().collect::<Vec<_>>() != [init.pid.to_string(), "1".into()]
    {
        return Err("expected the private PID namespace init in the exact Docker scope".into());
    }
    private_scope(init.namespace, init.cgroup.trim_end())
        .map_err(|e| format!("cannot verify private PID namespace: {e}"))?;
    let table = fs::read(format!("{root}/mountinfo")).map_err(|e| e.to_string())?;
    if !mountinfo::parse(&table)?.iter().any(|m| m.device == device) {
        return Err("container has no direct mount on the recorded device".into());
    }
    Ok(())
}

fn verify_shim(shim: &Process, id: &str) -> Result<(u64, u64), String> {
    let root = format!("/proc/{}", shim.pid);
    let exe = fs::metadata(format!("{root}/exe")).map_err(|e| e.to_string())?;
    let path = fs::read_link(format!("{root}/exe")).map_err(|e| e.to_string())?;
    let args = fs::read(format!("{root}/cmdline")).map_err(|e| e.to_string())?;
    if exe.uid() != 0
        || exe.mode() & 0o022 != 0
        || path.file_name() != Some("containerd-shim-runc-v2".as_ref())
        || shim.cgroup.trim_end() != "0::/system.slice/containerd.service"
        || shim.namespace != inode("/proc/1/ns/pid")?
        || orphans::shim(&args) != Some(id)
    {
        return Err("unverified containerd shim".into());
    }
    Ok((exe.dev(), exe.ino()))
}

fn activation(unit: &str, output: &str, running: bool) -> Result<u64, String> {
    let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    let is = |k: &str, v: &str| fields.get(k) == Some(&v);
    let stamp = fields
        .get("ActiveEnterTimestampMonotonic")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_default();
    if !is("Id", unit)
        || !is("LoadState", "loaded")
        || !is("Job", "")
        || stamp == 0
        || !is("ActiveState", if running { "active" } else { "inactive" })
        || (!running
            && (!is("SubState", "dead")
                || (unit.ends_with(".service") && !(is("MainPID", "0") && is("ControlPID", "0")))))
    {
        return Err(format!("unverified {unit} state or pending job"));
    }
    Ok(stamp)
}

fn units(group: &Service, running: bool, persistent: bool, stamp: u64) -> Result<Vec<u64>, String> {
    const FIELDS: &str = "--property=Id,LoadState,ActiveState,SubState,MainPID,ControlPID,Job,ActiveEnterTimestampMonotonic,ActiveExitTimestampMonotonic,ExecMainStartTimestampMonotonic,ExecMainExitTimestampMonotonic,Result,ExecMainCode,ExecMainStatus";
    DOCKER_UNITS
        .into_iter()
        .chain([group.name.as_str()])
        .map(|unit| {
            let output = discovery::run(Backend::Systemd, &["show", "--all", FIELDS, "--", unit])?;
            let active = activation(unit, &output, running);
            if !persistent || !unit.ends_with(".service") {
                return active;
            }
            // Failed daemons may leave shims behind. Full cgroup release is
            // still mandatory after draining and before a remount or start.
            let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
            if let Err(error) = active
                && (running
                    || !group.allow_loss_failures.iter().any(|u| u == unit)
                    || fields.get("Id") != Some(&unit)
                    || fields.get("LoadState") != Some(&"loaded")
                    || fields.get("Job") != Some(&"")
                    || fields.get("MainPID") != Some(&"0")
                    || fields.get("ControlPID") != Some(&"0")
                    || !protection::loss_exit(unit, &fields, stamp))
            {
                return Err(error);
            }
            // ActiveEnter can still refer to the previous successful start.
            fields
                .get("ExecMainStartTimestampMonotonic")
                .and_then(|v| v.parse().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| format!("missing {unit} invocation timestamp"))
        })
        .collect()
}

fn record(config: &Config, mount: &Mount, group: &Service, id: &str) -> Result<Witness, String> {
    record_batch(config, mount, group, &[id.to_owned()])?
        .pop()
        .ok_or("missing container".into())
}

fn record_batch(
    config: &Config,
    mount: &Mount,
    group: &Service,
    ids: &[String],
) -> Result<Vec<Witness>, String> {
    let healthy = || {
        let reports = crate::snapshot(config)?;
        if reports
            .iter()
            .any(|r| group.mounts.iter().any(|m| m == r.name) && r.state != State::Matched)
        {
            return Err("group storage is not healthy".to_string());
        }
        reports
            .into_iter()
            .find(|r| r.name == mount.name)
            .and_then(|r| r.device)
            .ok_or("missing device".into())
    };
    let device = healthy()?;
    let activations = units(group, true, mount.recovery.persist_drain, 0)?;
    protection::group_state(group, true)?;
    if discovery::run(
        Backend::Docker,
        &["info", "--format", "{{.LiveRestoreEnabled}}"],
    )?
    .trim()
        != "false"
    {
        return Err("drain requires Docker live restore to be off".into());
    }
    let inspect = || {
        let mut args = vec![
            "inspect",
            "--type",
            "container",
            "--format",
            "{{.Id}} {{.State.Status}} {{.State.Pid}}",
            "--",
        ];
        args.extend(ids.iter().map(String::as_str));
        discovery::run(Backend::Docker, &args)
    };
    let rows = inspect()?;
    if rows.lines().count() != ids.len() {
        return Err("incomplete Docker inventory".into());
    }
    let mut witnesses = Vec::with_capacity(ids.len());
    for (row, id) in rows.lines().zip(ids) {
        witnesses.push(identity(row, id, &device, &activations)?);
    }
    if inspect()? != rows
        || units(group, true, mount.recovery.persist_drain, 0)? != activations
        || healthy()? != device
    {
        return Err("workload changed during recording".into());
    }
    Ok(witnesses)
}

fn identity(row: &str, id: &str, device: &str, activations: &[u64]) -> Result<Witness, String> {
    let parts: Vec<_> = row.split_whitespace().collect();
    if parts.len() != 3 || parts[0] != id || parts[1] != "running" {
        return Err("expected the exact running Docker ID".into());
    }
    let pid = parts[2].parse().map_err(|_| "invalid Docker init PID")?;
    let (init, parent) = process(pid)?;
    verify_init(&init, id, device)?;
    let (shim, _) = process(parent)?;
    let executable = verify_shim(&shim, id)?;
    pin(init.pid)?;
    pin(shim.pid)?;
    Ok(Witness {
        boot: read("/proc/sys/kernel/random/boot_id")?,
        id: id.into(),
        device: device.to_owned(),
        activations: activations.to_vec(),
        init: Some(init),
        shim,
        executable,
    })
}

struct Incident<'a> {
    config: &'a Config,
    mount: &'a Mount,
    group: &'a Service,
    saved: &'a Witness,
}

impl Incident<'_> {
    fn guard(&self, expected_mount_id: Option<u64>) -> Result<(), String> {
        ownership::check(self.config)?;
        handoff::binding(self.config, self.group)?;
        protection::membership(self.group)?;
        let w = self.saved;
        if w.boot != read("/proc/sys/kernel/random/boot_id")?
            || units(
                self.group,
                false,
                self.mount.recovery.persist_drain,
                *w.activations.last().ok_or("missing activation")?,
            )? != w.activations
        {
            return Err("boot or workload activation changed".into());
        }
        let reports = crate::snapshot(self.config)?;
        if reports.iter().any(|r| {
            r.name != self.mount.name
                && self.group.mounts.iter().any(|m| m == r.name)
                && r.state != State::Matched
        }) {
            return Err("another group mount is unhealthy".into());
        }
        let r = reports
            .iter()
            .find(|r| r.name == self.mount.name)
            .ok_or("unknown mount")?;
        let blocks = Path::new("/sys/dev/block");
        if !(r.state == State::Missing
            || (r.state == State::DeviceMissing
                && r.device.as_ref() == Some(&w.device)
                && expected_mount_id.is_none_or(|id| r.mount_id == Some(id))))
            || !blocks.is_dir()
            || blocks
                .join(&w.device)
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            return Err("recorded device loss is not confirmed".into());
        }
        Ok(())
    }

    // Always drain the private namespace init first. Its exit lets the kernel
    // reap the other namespace members and lets the shim exit on its own.
    fn next(&self) -> Result<Option<&Process>, String> {
        let mut tasks = orphans::tasks().map_err(|e| e.to_string())?;
        self.validate(tasks.remove(&self.saved.id).unwrap_or_default())
    }

    fn validate(&self, f: orphans::Finding) -> Result<Option<&Process>, String> {
        let w = self.saved;
        // Absence in a procfs inventory alone is insufficient. The recorded
        // task may have moved or become invisible to the classifier.
        let present = |pid| {
            Path::new(&format!("/proc/{pid}"))
                .try_exists()
                .map_err(|e| e.to_string())
        };
        if f.scope_tasks == 0
            && let Some(init) = &w.init
            && present(init.pid)?
        {
            return Err("recorded init PID still exists outside the expected scope".into());
        }
        if f.scope_tasks == 0 && f.shim_pids.is_empty() && !present(w.shim.pid)? {
            return Ok(None);
        }
        if f.shim_pids != [w.shim.pid as u32]
            || process(w.shim.pid)?.0 != w.shim
            || verify_shim(&w.shim, &w.id)? != w.executable
        {
            return Err("missing, changed or ambiguous shim".into());
        }
        if f.scope_tasks == 0 {
            return Ok(Some(&w.shim));
        }
        let recorded = w
            .init
            .as_ref()
            .ok_or("new init in a previously empty scope")?;
        let (init, parent) = process(recorded.pid)?;
        if &init != recorded || parent != w.shim.pid {
            return Err("container init identity changed".into());
        }
        verify_init(&init, &w.id, &w.device)?;
        Ok(Some(recorded))
    }
}

fn pin(pid: i32) -> Result<OwnedFd, String> {
    // SAFETY: pidfd_open takes a positive PID and zero flags and returns a new fd.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd < 0 {
        return Err(format!("pidfd_open: {}", io::Error::last_os_error()));
    }
    // SAFETY: successful pidfd_open hands the caller exclusive ownership.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn send(fd: &OwnedFd, signal: i32) -> Result<(), String> {
    // SAFETY: fd stays open. A null siginfo and zero flags request a normal signal.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    if rc != 0 {
        return Err(format!("pidfd_send_signal: {}", io::Error::last_os_error()));
    }
    Ok(())
}

fn wait(fd: &OwnedFd) -> Result<bool, String> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll has one writable entry backed by an open pidfd.
    match unsafe { libc::poll(&mut event, 1, 10_000) } {
        0 => Ok(false),
        1 if event.revents & libc::POLLIN != 0 => Ok(true),
        _ => Err("cannot verify process exit".into()),
    }
}

fn terminate(incident: &Incident<'_>, target: &Process, force: bool) -> Result<(), String> {
    let fd = pin(target.pid)?;
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        if signal == libc::SIGKILL && !force {
            break;
        }
        incident.guard(None)?;
        if incident.next()? != Some(target) {
            return Err("task changed before signal, inspect again".into());
        }
        eprintln!(
            "mountguard: requesting signal {signal} for recorded PID {}",
            target.pid
        );
        send(&fd, signal)?;
        if wait(&fd)? {
            return Ok(());
        }
    }
    Err("task did not exit, inspect manually".into())
}

pub fn run(config: &Config, options: &Options, json: bool) -> Result<u8, String> {
    let id = &options.container;
    let mount = config
        .mounts
        .iter()
        .find(|m| m.recovery.drain_containers.contains(id))
        .ok_or("container is not allowlisted")?;
    let group = config
        .drain_group(&mount.name)
        .ok_or("missing Docker group")?;
    host()?;
    handoff::binding(config, group)?;
    if options.check {
        record(config, mount, group, id)?;
        return Ok(output(id, "eligible for recording", json));
    }
    let _lock = if options.apply || options.record {
        Some(recovery::lock()?)
    } else {
        None
    };
    let store = Store::open(
        options
            .state_dir
            .as_deref()
            .ok_or("missing state directory")?,
        config,
        &serde_json::to_string(config).map_err(|e| e.to_string())?,
    )?;
    let file = format!("drain-{id}.json");
    let action = if options.record {
        let w = record(config, mount, group, id)?;
        store.save(&file, &w)?;
        "recorded"
    } else {
        let w: Witness = store
            .load::<Option<Witness>>(&file)?
            .ok_or("no healthy identity recorded")?;
        if w.id != *id || w.init.is_none() {
            return Err("wrong identity record".into());
        }
        let incident = Incident {
            config,
            mount,
            group,
            saved: &w,
        };
        incident.guard(None)?;
        if let Some(task) = incident.next()? {
            if !options.apply {
                if Some(task) == w.init.as_ref() {
                    "would drain container init first"
                } else {
                    "would drain remaining shim"
                }
            } else {
                terminate(&incident, task, options.force)?;
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(2) {
                    if incident.next().is_ok_and(|next| next.is_none()) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                if Some(task) == w.init.as_ref() && incident.next()? == Some(&w.shim) {
                    terminate(&incident, &w.shim, options.force)?;
                }
                incident.guard(None)?;
                if incident.next()?.is_some() {
                    return Err("tasks remain, inspect manually".into());
                }
                "drained"
            }
        } else {
            "already absent"
        }
    };
    Ok(output(id, action, json))
}

fn output(id: &str, action: &str, json: bool) -> u8 {
    if json {
        println!("{}", serde_json::json!({"container":id,"action":action}));
    } else {
        println!("{id}  {action}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cli_requires_separate_authorization() {
        let parse = |args: &[&str]| {
            crate::Cli::try_parse_from(
                ["mountguard", "drain", "--container", "id"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert!(parse(&["--check"]).is_ok());
        assert!(parse(&[]).is_err());
        for bad in [
            vec!["--force"],
            vec!["--record", "--apply"],
            vec!["--check", "--apply"],
        ] {
            let mut args = vec!["--state-dir", "/run/test"];
            args.extend(bad);
            assert!(parse(&args).is_err());
        }
        let crate::Command::Drain(options) = parse(&["--state-dir", "/run/test"]).unwrap().command
        else {
            panic!()
        };
        assert!(!options.record && !options.apply && !options.force);
    }

    #[test]
    fn reject_other_scopes_even_for_shared_namespace_members() {
        let scope = "0::/system.slice/docker-id.scope";
        assert!(same_scope(&format!("{scope}\n"), scope));
        assert!(same_scope(&format!("{scope}/child"), scope));
        assert!(!same_scope(&format!("{scope}-other"), scope));
        assert!(!same_scope("0::/system.slice/docker-peer.scope", scope));
    }

    #[test]
    fn proc_stat_handles_spaces_and_parentheses() {
        let stat = format!("42 (x ) y) S 23 {} 456 99", "0 ".repeat(17));
        assert_eq!(stat_fields(&stat), Some((23, 456)));
        assert_eq!(stat_fields("1 (broken) S 2"), None);
    }

    #[test]
    fn service_must_be_quiescent_with_retained_activation() {
        let ok = "Id=docker.service\nLoadState=loaded\nActiveState=inactive\nSubState=dead\nJob=\nMainPID=0\nControlPID=0\nActiveEnterTimestampMonotonic=98";
        assert_eq!(activation("docker.service", ok, false), Ok(98));
        for bad in [
            "inactive",
            "dead",
            "Job=",
            "MainPID=0",
            "ControlPID=0",
            "98",
            "loaded",
            "docker.service",
        ] {
            assert!(activation("docker.service", &ok.replace(bad, "uncertain"), false).is_err());
        }
        assert!(activation("docker.service", &ok.replace("98", "0"), false).is_err());
    }

    #[test]
    fn pidfd_targets_only_the_disposable_child() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let fd = pin(child.id() as i32).unwrap();
        send(&fd, libc::SIGTERM).unwrap();
        assert!(wait(&fd).unwrap());
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(send(&fd, libc::SIGTERM).is_err());
    }
}
