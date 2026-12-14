use crate::{
    config::{Backend, Config},
    diagnostics::Report,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

// This data can annotate alerts, but is never an input to service control.
#[derive(Default, Deserialize, Serialize)]
pub struct Inventory {
    pub mounts: BTreeMap<String, BTreeSet<String>>,
}

impl Inventory {
    fn add(&mut self, source: &str, target: &str) {
        if !source.starts_with('/') {
            return;
        }
        for (path, services) in &mut self.mounts {
            if Path::new(source).starts_with(path) {
                services.insert(target.into());
            }
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_slice(&data).map_err(|_| "invalid service inventory".into())
    }

    pub fn annotate(&self, config: &Config, reports: &mut [Report<'_>]) {
        for report in reports {
            let mut targets = self.mounts.get(report.path).cloned().unwrap_or_default();
            for service in &config.services {
                if service.mounts.iter().any(|m| m == report.name) {
                    targets.insert(service.label());
                }
            }
            report.services = targets.into_iter().collect();
        }
    }
}

pub fn run(backend: Backend, args: &[&str]) -> Result<String, String> {
    run_with_timeout(backend, args, 30)
}

pub fn resume_systemd_group(target: &str, services: &[String]) -> Result<(), String> {
    let mut args = vec!["start", "--", target];
    args.extend(services.iter().map(String::as_str));
    // Restoring a full Docker inventory can take over a minute. Leave time
    // to check for another loss within the 180s interrupted-start window.
    run_with_timeout(Backend::Systemd, &args, 120).map(|_| ())
}

// Use only the local daemon and system manager. Never inherit a Docker
// context, remote system bus address, pager or user-supplied command line.
fn run_with_timeout(backend: Backend, args: &[&str], seconds: u64) -> Result<String, String> {
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg("--kill-after=2")
        .arg(seconds.to_string());
    let tool = match backend {
        Backend::Docker => {
            cmd.args(["/usr/bin/docker", "--host", "unix:///var/run/docker.sock"]);
            "docker"
        }
        Backend::Systemd => {
            cmd.args([
                "/usr/bin/systemctl",
                "--system",
                "--no-pager",
                "--no-ask-password",
            ]);
            "systemctl"
        }
    };
    let out = cmd
        .args(args)
        .output()
        .map_err(|_| "cannot execute /usr/bin/timeout")?;
    if out.status.code() == Some(124) {
        return Err(format!("{tool} {} timed out after {seconds}s", args[0]));
    }
    if !out.status.success() {
        return Err(format!("{tool} {} failed ({})", args[0], out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| format!("invalid {tool} output"))
}

pub fn discover(config: &Config, docker: bool, systemd: bool) -> Result<Inventory, String> {
    let mut inventory = Inventory {
        mounts: config
            .mounts
            .iter()
            .map(|m| (m.path.clone(), BTreeSet::new()))
            .collect(),
    };
    if docker {
        let root = run(Backend::Docker, &["info", "--format", "{{.DockerRootDir}}"])?;
        let ids = run(Backend::Docker, &["ps", "--quiet", "--no-trunc"])?;
        let ids: Vec<_> = ids.split_whitespace().collect();
        for batch in ids.chunks(64) {
            let mut args = vec![
                "inspect",
                "--type",
                "container",
                "--format",
                "{{.Name}}\t{{json .Mounts}}",
                "--",
            ];
            args.extend_from_slice(batch);
            containers(&mut inventory, root.trim(), &run(Backend::Docker, &args)?)?;
        }
    }
    if systemd {
        let units = run(
            Backend::Systemd,
            &[
                "show",
                "--all",
                "--property=Id,WorkingDirectory,RootDirectory,RequiresMountsFor,WantsMountsFor,Requires,BindsTo,Wants",
                "--",
                "*.service",
            ],
        )?;
        services(&mut inventory, &units);
    }
    Ok(inventory)
}

fn containers(inv: &mut Inventory, root: &str, records: &str) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Mount {
        #[serde(rename = "Source", default)]
        source: String,
    }
    for line in records.lines() {
        let (name, json) = line.split_once('\t').ok_or("invalid container record")?;
        let label = format!("docker:{}", name.trim_start_matches('/'));
        inv.add(root, &label);
        let mounts: Option<Vec<Mount>> =
            serde_json::from_str(json).map_err(|_| "invalid Docker mounts")?;
        for mount in mounts.unwrap_or_default() {
            inv.add(&mount.source, &label);
        }
    }
    Ok(())
}

// A slash separates path components in a filename, a dash separates
// components in a mount unit. Literal dashes are escaped as \x2d.
pub fn mount_path(unit: &str) -> Option<String> {
    let stem = unit.trim_matches('"').strip_suffix(".mount")?;
    if stem == "-" {
        return Some("/".into());
    }
    let mut path = vec![b'/'];
    let unquoted = stem.replace(r"\\", r"\");
    let mut bytes = unquoted.bytes();
    while let Some(b) = bytes.next() {
        path.push(match b {
            b'-' => b'/',
            b'\\' if bytes.next()? == b'x' => {
                let hi = (bytes.next()? as char).to_digit(16)?;
                let lo = (bytes.next()? as char).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            _ => b,
        });
    }
    String::from_utf8(path).ok()
}

fn services(inv: &mut Inventory, data: &str) {
    for unit in data.split("\n\n") {
        let Some(id) = unit.lines().find_map(|l| l.strip_prefix("Id=")) else {
            continue;
        };
        if id == "mountguard.service" || id == "mountguard-discover.service" {
            continue;
        }
        let target = format!("systemd:{id}");
        for (key, value) in unit.lines().filter_map(|l| l.split_once('=')) {
            match key {
                "WorkingDirectory" | "RootDirectory" => inv.add(value, &target),
                "RequiresMountsFor" | "WantsMountsFor" => {
                    for path in value.split_whitespace() {
                        inv.add(path, &target);
                    }
                }
                "Requires" | "BindsTo" | "Wants" => {
                    for dep in value.split_whitespace().filter_map(mount_path) {
                        inv.add(&dep, &target);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_by_component_including_nested_mounts_and_docker_root() {
        let mut inv = Inventory::default();
        for path in ["/data", "/data/db", "/back-up", "/other"] {
            inv.mounts.insert(path.into(), BTreeSet::new());
        }
        containers(
            &mut inv,
            "/back-up/docker",
            "/db\t[{\"Source\":\"/data/db/pg\"},{\"Source\":\"/other2\"}]\n/web\tnull",
        )
        .unwrap();
        services(
            &mut inv,
            "Id=worker.service\nWorkingDirectory=/data/db\nRequires=data.mount\n\nId=api.service\nBindsTo=foo.device back\\x2dup.mount\n\nId=cron.service\nRequiresMountsFor=/data2/cache /other/foo",
        );
        assert_eq!(inv.mounts["/data"].len(), 2);
        assert_eq!(inv.mounts["/data"], inv.mounts["/data/db"]);
        assert_eq!(inv.mounts["/back-up"].len(), 3);
        assert!(inv.mounts["/back-up"].contains("systemd:api.service"));
        assert_eq!(
            inv.mounts["/other"],
            BTreeSet::from(["systemd:cron.service".into()])
        );
        assert!(containers(&mut inv, "/var", "/x\tbad").is_err());
    }
}
