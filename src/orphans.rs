//! Evidence only. Never signal tasks or use a process name as proof of ownership.
use crate::{config::Backend, discovery::run};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
};

#[derive(Default, Debug, Serialize)]
pub struct Finding {
    id: String,
    pub(crate) scope_tasks: usize,
    #[serde(skip)]
    pub(crate) scope_pids: Vec<i32>,
    pub(crate) shim_pids: Vec<u32>,
    reason: &'static str,
}

fn id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn scope(cgroup: &str) -> Option<&str> {
    cgroup.lines().find_map(|line| {
        let path = line.splitn(3, ':').nth(2)?;
        path.split('/')
            .find_map(|part| {
                part.strip_prefix("docker-")?
                    .strip_suffix(".scope")
                    .filter(|s| id(s))
            })
            .or_else(|| {
                path.strip_prefix("/docker/")?
                    .split('/')
                    .next()
                    .filter(|s| id(s))
            })
    })
}

pub(crate) fn shim(args: &[u8]) -> Option<&str> {
    let mut args = args.split(|b| *b == 0);
    let program = std::str::from_utf8(args.next()?).ok()?.rsplit('/').next()?;
    if !program.starts_with("containerd-shim") {
        return None;
    }
    let mut moby = false;
    let mut container = None;
    while let Some(arg) = args.next() {
        match arg {
            b"-namespace" | b"--namespace" => moby = args.next()? == b"moby",
            b"-id" | b"--id" => {
                container = std::str::from_utf8(args.next()?).ok().filter(|s| id(s))
            }
            _ => {}
        }
    }
    container.filter(|_| moby)
}

pub(crate) fn tasks() -> io::Result<BTreeMap<String, Finding>> {
    let mut result = BTreeMap::<String, Finding>::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let p = entry.path();
        let read = || -> io::Result<_> {
            let cgroup = fs::read_to_string(p.join("cgroup"))?;
            let cmd = if fs::read(p.join("comm"))?.starts_with(b"containerd-shim") {
                fs::read(p.join("cmdline"))?
            } else {
                Vec::new()
            };
            Ok((cgroup, cmd))
        };
        let (cgroup, cmd) = match read() {
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            other => other?,
        };
        if let Some(key) = scope(&cgroup) {
            let finding = result.entry(key.into()).or_default();
            finding.scope_tasks += 1;
            finding.scope_pids.push(pid as i32);
        }
        if let Some(key) = shim(&cmd) {
            result.entry(key.into()).or_default().shim_pids.push(pid)
        }
    }
    Ok(result)
}

fn active(unit: &str) -> Result<bool, String> {
    let value = run(
        Backend::Systemd,
        &["show", "--property=ActiveState", "--value", "--", unit],
    )?;
    match value.trim() {
        "active" => Ok(true),
        "inactive" | "failed" => Ok(false),
        _ => Err(format!("{unit} state is uncertain")),
    }
}

fn compare(
    tasks: BTreeMap<String, Finding>,
    running: &BTreeSet<&str>,
    docker: bool,
    containerd: bool,
) -> Vec<Finding> {
    tasks
        .into_iter()
        .filter_map(|(id, mut f)| {
            f.reason = if !docker {
                "Docker is inactive"
            } else if !running.contains(id.as_str()) {
                "absent from running Docker inventory"
            } else if !containerd && !f.shim_pids.is_empty() {
                "containerd is inactive"
            } else {
                return None;
            };
            f.id = id;
            Some(f)
        })
        .collect()
}

pub fn scan() -> Result<Vec<Finding>, String> {
    let tasks = tasks().map_err(|e| format!("cannot inspect runtime tasks: {e}"))?;
    if tasks.is_empty() {
        return Ok(vec![]);
    }
    let docker = active("docker.service")?;
    let containerd = active("containerd.service")?;
    let output = if docker {
        run(Backend::Docker, &["ps", "--quiet", "--no-trunc"])?
    } else {
        String::new()
    };
    let running = output.lines().collect::<BTreeSet<_>>();
    if !running.iter().all(|s| id(s)) {
        return Err("invalid Docker inventory".into());
    }
    Ok(compare(tasks, &running, docker, containerd))
}

pub fn report(json: bool) -> Result<u8, String> {
    let findings = scan()?;
    if json {
        println!("{}", serde_json::json!({"suspected_orphans":findings}));
    } else {
        println!("{} suspected orphaned containers", findings.len());
        for f in &findings {
            println!(
                "{}  {}  scope tasks={}  shim PIDs={:?}",
                f.id, f.reason, f.scope_tasks, f.shim_pids
            );
        }
    }
    Ok(u8::from(!findings.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognizes_only_exact_docker_ids_and_moby_shims() {
        let key = "d".repeat(64);
        let line = format!("0::/system.slice/docker-{key}.scope/sub");
        assert_eq!(scope(&line), Some(key.as_str()));
        assert_eq!(scope("0::/docker/short"), None);
        assert_eq!(scope(&format!("1:x:/docker/{key}")), Some(key.as_str()));
        let args = format!("/usr/bin/containerd-shim-runc-v2\0-namespace\0moby\0-id\0{key}\0");
        assert_eq!(shim(args.as_bytes()), Some(key.as_str()));
        assert!(shim(args.replace("moby", "k8s.io").as_bytes()).is_none());
    }
    #[test]
    fn absent_container_or_inactive_runtime_is_evidence_only() {
        let tasks = || {
            BTreeMap::from([(
                "id".into(),
                Finding {
                    shim_pids: vec![7],
                    ..Default::default()
                },
            )])
        };
        let running = BTreeSet::from(["id"]);
        assert!(compare(tasks(), &running, true, true).is_empty());
        assert_eq!(compare(tasks(), &running, true, false).len(), 1);
        assert_eq!(compare(tasks(), &running, false, true).len(), 1);
        assert_eq!(compare(tasks(), &BTreeSet::new(), true, true).len(), 1);
    }
}
