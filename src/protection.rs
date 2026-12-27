use crate::{
    config::{Backend, Config, Service},
    diagnostics::{Report, State},
    discovery::run,
    events::{Kind, Monitor},
};
use std::collections::{HashMap, HashSet};

#[derive(PartialEq, Debug)]
enum Health {
    Verified,
    Failed,
    Uncertain,
}

fn health(target: &Service, reports: &[Report<'_>]) -> Health {
    let mut health = Health::Verified;
    for name in &target.mounts {
        match reports.iter().find(|r| r.name == name).map(|r| r.state) {
            Some(State::Matched) => {}
            // A probe problem blocks a start but cannot authorize a stop.
            Some(State::Unknown | State::IoError | State::IoTimeout) | None => {
                health = Health::Uncertain
            }
            _ => return Health::Failed,
        }
    }
    health
}

#[derive(Debug, PartialEq)]
struct Instance {
    id: String,
    running: bool,
}

fn inspect(target: &Service) -> Result<Instance, String> {
    let invalid = "unrecognized or ambiguous service state";
    let (id, state) = match target.backend {
        Backend::Docker => {
            let output = run(
                Backend::Docker,
                &[
                    "inspect",
                    "--type",
                    "container",
                    "--format",
                    "{{.Id}} {{.Name}} {{.State.Status}}",
                    "--",
                    &target.name,
                ],
            )?;
            let parts: Vec<_> = output.split_whitespace().collect();
            let [id, name, state] = parts.as_slice() else {
                return Err(invalid.into());
            };
            if name.strip_prefix('/') != Some(&target.name)
                || id.len() != 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid.into());
            }
            (id.to_string(), state.to_string())
        }
        Backend::Systemd => {
            let output = run(
                Backend::Systemd,
                &[
                    "show",
                    "--property=Id,LoadState,ActiveState",
                    "--",
                    &target.name,
                ],
            )?;
            let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
            if fields.get("Id") != Some(&target.name.as_str())
                || fields.get("LoadState") != Some(&"loaded")
            {
                return Err(invalid.into());
            }
            (
                target.name.clone(),
                fields.get("ActiveState").ok_or(invalid)?.to_string(),
            )
        }
    };
    let running = match (target.backend, state.as_str()) {
        (Backend::Docker, "running") | (Backend::Systemd, "active") => true,
        (Backend::Docker, "exited") | (Backend::Systemd, "inactive") => false,
        _ => return Err(invalid.into()),
    };
    Ok(Instance { id, running })
}

pub fn group_state(target: &Service, running: bool) -> Result<(), String> {
    check_members(target, running, None)
}

pub fn released_group(target: &Service, activation: u64) -> Result<(), String> {
    check_members(target, false, Some(activation))
}

fn check_members(target: &Service, running: bool, activation: Option<u64>) -> Result<(), String> {
    if target.members.is_empty() {
        return Ok(());
    }
    membership(target)?;
    for member in &target.members {
        let exception =
            activation.filter(|stamp| *stamp > 0 && target.allow_failed_stops.contains(member));
        let draining = activation.is_some() && member.ends_with(".service");
        let props = if draining {
            "--property=Id,LoadState,ActiveState,SubState,Result,MainPID,ControlPID,ControlGroup,Job,ExecMainCode,ExecMainStatus,ActiveEnterTimestampMonotonic,ActiveExitTimestampMonotonic,ExecMainExitTimestampMonotonic"
        } else {
            "--property=Id,LoadState,ActiveState,Job"
        };
        let output = run(Backend::Systemd, &["show", "--all", props, "--", member])?;
        let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
        let expected = if running { "active" } else { "inactive" };
        if fields.get("Id") != Some(&member.as_str())
            || fields.get("LoadState") != Some(&"loaded")
            || (draining && !drained(&fields))
            || (activation.is_some() && fields.get("Job") != Some(&""))
            || (fields.get("ActiveState") != Some(&expected)
                && !activation.is_some_and(|stamp| {
                    target.allow_loss_failures.contains(member)
                        && (loss_failure(member, &fields, stamp)
                            || (target.allow_loss_exit_one.contains(member)
                                && loss_exit_one(&fields, stamp)))
                })
                && !exception.is_some_and(|stamp| drained_stop_failure(&fields, stamp)))
        {
            return Err(format!("{member} is not verified {expected}"));
        }
    }
    for unit in &target.resume_services {
        let output = run(
            Backend::Systemd,
            &[
                "show",
                "--all",
                "--property=Id,LoadState,ActiveState,Job,Requires,After,RefuseManualStart,MainPID,ControlPID,ControlGroup",
                "--",
                unit,
            ],
        )?;
        if !companion_ready(unit, &target.members, &output, running) {
            return Err(format!(
                "{unit} must match its expected state and require and follow a group mount"
            ));
        }
    }
    Ok(())
}

// A service outside the group may be pulled down by a mount it requires.
// Validate the same edge for stop ordering and for the resume transaction.
fn companion_ready(unit: &str, members: &[String], output: &str, running: bool) -> bool {
    let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    let expected = if running { "active" } else { "inactive" };
    fields.get("Id") == Some(&unit)
        && fields.get("LoadState") == Some(&"loaded")
        && fields.get("ActiveState") == Some(&expected)
        && fields.get("Job") == Some(&"")
        && fields.get("RefuseManualStart") == Some(&"no")
        && (running || drained(&fields))
        && members.iter().any(|m| {
            m.ends_with(".mount")
                && ["Requires", "After"].iter().all(|k| {
                    fields
                        .get(k)
                        .is_some_and(|v| v.split_whitespace().any(|dep| dep == m))
                })
        })
}

fn loss_failure(member: &str, fields: &HashMap<&str, &str>, stamp: u64) -> bool {
    drained(fields) && loss_exit(member, fields, stamp)
}

// Generic exit 1 is ambiguous. Require a second opt-in and a fully released
// member, and never extend the daemon exceptions used before draining.
fn loss_exit_one(fields: &HashMap<&str, &str>, stamp: u64) -> bool {
    drained(fields)
        && failed_since(fields, stamp)
        && fields.get("Result") == Some(&"exit-code")
        && fields.get("ExecMainCode") == Some(&"1")
        && fields.get("ExecMainStatus") == Some(&"1")
}

fn failed_since(fields: &HashMap<&str, &str>, stamp: u64) -> bool {
    let get = |key| fields.get(key).copied();
    stamp > 0
        && get("ActiveState") == Some("failed")
        && get("SubState") == Some("failed")
        && get("ExecMainExitTimestampMonotonic")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|exit| exit >= stamp)
}

pub(crate) fn loss_exit(member: &str, fields: &HashMap<&str, &str>, stamp: u64) -> bool {
    let get = |key| fields.get(key).copied();
    failed_since(fields, stamp)
        && match (get("Result"), get("ExecMainCode"), get("ExecMainStatus")) {
            (Some("signal"), Some("2"), Some("7")) | (Some("core-dump"), Some("3"), Some("7")) => {
                true
            }
            (Some("exit-code"), Some("1"), Some("1" | "2")) => {
                matches!(member, "docker.service" | "containerd.service")
            }
            // After a storage loss dockerd may time out stopping tasks that
            // vanished with containerd. Only accept systemd's final SIGKILL
            // after the observed activation actually began stopping.
            (Some("timeout"), Some("2"), Some("9")) if member == "docker.service" => {
                let timestamp = |k| get(k).and_then(|v| v.parse::<u64>().ok());
                matches!(
                    (timestamp("ActiveExitTimestampMonotonic"), timestamp("ExecMainExitTimestampMonotonic")),
                    (Some(stop), Some(exit)) if stamp <= stop && stop <= exit
                )
            }
            _ => false,
        }
}

fn drained(fields: &HashMap<&str, &str>) -> bool {
    [
        ("MainPID", "0"),
        ("ControlPID", "0"),
        ("ControlGroup", ""),
        ("Job", ""),
    ]
    .iter()
    .all(|(k, v)| fields.get(k) == Some(v))
}

// An explicitly listed service may have exited successfully and then
// failed its stop hook. Never reset failed units or excuse a live cgroup.
fn drained_stop_failure(fields: &HashMap<&str, &str>, stamp: u64) -> bool {
    let timestamp = |key: &str| fields.get(key).and_then(|v| v.parse::<u64>().ok());
    [
        ("ActiveState", "failed"),
        ("SubState", "failed"),
        ("Result", "exit-code"),
        ("ExecMainCode", "1"),
        ("ExecMainStatus", "0"),
    ]
    .iter()
    .all(|(k, v)| fields.get(k) == Some(v))
        && drained(fields)
        && timestamp("ActiveEnterTimestampMonotonic").is_some_and(|t| t > 0 && t <= stamp)
        && timestamp("ActiveExitTimestampMonotonic").is_some_and(|t| t >= stamp)
}

pub(crate) fn membership(target: &Service) -> Result<(), String> {
    group_links(target, &read_links(target)?)
}

fn read_links(target: &Service) -> Result<String, String> {
    run(
        Backend::Systemd,
        &[
            "show",
            if target.custom_target {
                "--property=Wants,Requires,ConsistsOf,FragmentPath"
            } else {
                "--property=Wants,Requires,ConsistsOf"
            },
            "--",
            &target.name,
        ],
    )
}

pub(crate) fn current_members(target: &Service) -> Result<Vec<String>, String> {
    let output = read_links(target)?;
    let mut candidate = target.clone();
    candidate.members = output
        .lines()
        .find_map(|line| line.strip_prefix("ConsistsOf="))
        .ok_or("missing group membership")?
        .split_whitespace()
        .map(String::from)
        .collect();
    candidate.members.sort();
    group_links(&candidate, &output)?;
    Ok(candidate.members)
}

fn group_links(target: &Service, output: &str) -> Result<(), String> {
    let fields: HashMap<_, _> = output.lines().filter_map(|l| l.split_once('=')).collect();
    if target.custom_target {
        let local = ["/etc/systemd/system", "/run/systemd/system"]
            .iter()
            .any(|dir| {
                fields.get("FragmentPath").copied()
                    == Some(format!("{dir}/{}", target.name).as_str())
            });
        if !local {
            return Err(
                "custom target must be an exact local unit in /etc/systemd/system or /run/systemd/system".into(),
            );
        }
    }
    let stops: HashSet<_> = fields
        .get("ConsistsOf")
        .ok_or("missing group membership")?
        .split_whitespace()
        .collect();
    let starts: HashSet<_> = ["Wants", "Requires"]
        .iter()
        .filter_map(|k| fields.get(k))
        .flat_map(|v| v.split_whitespace())
        .collect();
    let expected: HashSet<_> = target.members.iter().map(String::as_str).collect();
    if stops != expected || starts != expected {
        return Err("group membership differs from declared start and stop dependencies".into());
    }
    Ok(())
}

pub fn audit_group(service: &Service) -> Result<(), String> {
    if !inspect(service)?.running {
        return Err("systemd workload is not active".into());
    }
    group_state(service, true)
}

fn ready(service: &Service) -> Result<(), String> {
    let current = inspect(service)?;
    if !current.running {
        return Err("inactive".into());
    }
    match service.backend {
        Backend::Systemd => group_state(service, true)?,
        Backend::Docker => {
            let health = run(
                Backend::Docker,
                &[
                    "inspect",
                    "--type",
                    "container",
                    "--format",
                    "{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}",
                    "--",
                    &current.id,
                ],
            )?;
            if health.trim() != "healthy" {
                return Err("Docker health check missing or unhealthy".into());
            }
        }
    }
    if let Some(port) = service.tcp_port {
        use std::net::{SocketAddr, TcpStream};
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2))
            .map_err(|_| "local TCP probe failed")?;
    }
    Ok(())
}

fn verify(service: &Service, reports: &[Report<'_>]) -> Result<(), String> {
    if health(service, reports) != Health::Verified {
        return Err("required storage not verified".into());
    }
    ready(service)
}

pub fn check(config: &Config, reports: &[Report<'_>], json: bool) -> Result<u8, String> {
    let mut results = Vec::new();
    let mut ok = true;
    let mut disks = Vec::new();
    for (mount, report) in config.mounts.iter().zip(reports) {
        if mount.io_timeout_secs.is_some() {
            ok &= report.state == State::Matched;
            if !json {
                println!("{}  {:?}  {}", report.name, report.state, report.detail);
            }
            disks.push(report);
        }
    }
    for service in config.services.iter().filter(|s| s.verify) {
        let result = verify(service, reports);
        ok &= result.is_ok();
        let detail = result.err().unwrap_or_else(|| "ready".into());
        if !json {
            println!("{}  {detail}", service.label())
        }
        results.push(serde_json::json!({"target":service.label(),"detail":detail}));
    }
    if results.is_empty() && disks.is_empty() {
        return Err("health requires io_timeout_secs or a service with verify = true".into());
    }
    if json {
        let mut output = serde_json::json!({"ok":ok,"services":results});
        if !disks.is_empty() {
            output["mounts"] = serde_json::json!(disks);
        }
        println!("{output}");
    }
    Ok(u8::from(!ok))
}

// Check after startup or an outage. Retry failed probes without issuing
// another start. A health check never conveys authority to control a service.
#[derive(Default)]
pub struct Verifier(HashMap<String, bool>);
impl Verifier {
    pub fn update(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        events: &Monitor<'_>,
    ) -> bool {
        let mut all_ready = true;
        for service in config.services.iter().filter(|s| s.verify) {
            let target = service.label();
            if health(service, reports) != Health::Verified {
                self.0.remove(&target);
                all_ready = false;
                continue;
            }
            if self.0.get(&target) == Some(&true) {
                continue;
            }
            let ok = ready(service).is_ok();
            all_ready &= ok;
            if self.0.insert(target.clone(), ok) == Some(ok) {
                continue;
            }
            let action = if ok {
                "health verified"
            } else {
                "health check failed, inspect manually"
            };
            eprintln!("mountguard: {target}: {action}");
            events.record(Kind::Service {
                target: &target,
                action,
            });
        }
        all_ready
    }
}

fn change(
    config: &Config,
    target: &Service,
    stopped_id: Option<&str>,
    starting: &mut Option<u64>,
    recheck: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<String>, String> {
    let current = inspect(target)?;
    let start = stopped_id.is_some();
    if target.resume_after_loss {
        let stamp = crate::handoff::inactive(config, target)?;
        if stamp == 0 || stopped_id != Some(stamp.to_string().as_str()) {
            return Err("systemd activation changed, inspect manually".into());
        }
    } else if let Some(id) = stopped_id
        && id != current.id
    {
        return Err("service identity changed".into());
    }
    if current.running == start {
        return Ok(None);
    }
    if !target.resume_after_loss {
        group_state(target, current.running)?;
    }
    crate::ownership::check(config)?;
    if !recheck()? {
        return Err("mount state changed during service check".into());
    }
    let action = if start { "start" } else { "stop" };
    if target.backend == Backend::Docker && !start {
        // Do not ask the daemon to force-kill after a grace period.
        run(
            target.backend,
            &[action, "--timeout", "-1", "--", &current.id],
        )?;
    } else if start && target.resume_after_loss {
        *starting = stopped_id.and_then(|id| id.parse().ok());
        crate::discovery::resume_systemd_group(&current.id, &target.resume_services)?;
    } else {
        run(target.backend, &[action, "--", &current.id])?;
    }
    let after = inspect(target)?;
    if after.id != current.id || after.running != start {
        return Err("target did not reach requested state".into());
    }
    group_state(target, start)?;
    Ok(Some(current.id))
}

#[derive(Default)]
pub struct Controller {
    pub evidence: crate::handoff::Evidence,
    interrupted: HashSet<String>,
    pending: HashSet<String>,
    // Only confirmed stops are resumable, optionally across a same-boot restart.
    store: Option<crate::state::Store>,
    boot: String,
    attempted: HashSet<String>,
    stopped: HashMap<String, String>,
}

impl Controller {
    pub fn stop_recorded(&self, group: &Service) -> bool {
        self.stopped.contains_key(&group.label())
    }

    pub fn witnessed(&self, group: &Service, mount: &str) -> Option<u64> {
        self.evidence
            .witnessed(group, mount)
            .or_else(|| self.stopped.get(&group.label())?.parse().ok())
    }

    pub fn new(store: Option<crate::state::Store>) -> Result<Self, String> {
        let mut ctl = Self::default();
        if let Some(store) = store {
            ctl.boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .map_err(|e| e.to_string())?;
            let (boot, stopped): (String, HashMap<String, String>) = store.load("services.json")?;
            if boot == ctl.boot {
                ctl.attempted.extend(stopped.keys().cloned());
                ctl.stopped = stopped;
            } else if !stopped.is_empty() {
                eprintln!("mountguard: previous boot stops require manual review");
                store.save("services.json", &(&ctl.boot, &ctl.stopped))?;
            }
            ctl.store = Some(store);
        }
        Ok(ctl)
    }
    fn step(
        &mut self,
        target: &Service,
        state: Health,
        dry_run: bool,
        operate: impl FnOnce(Option<&str>) -> Result<Option<String>, String>,
    ) -> Result<Option<&'static str>, String> {
        if !target.manage {
            return Ok(None);
        }
        let key = target.label();
        match state {
            Health::Failed if self.attempted.insert(key.clone()) => {
                if dry_run {
                    self.stopped.insert(key, String::new());
                    return Ok(Some("would stop if running"));
                }
                if let Some(id) = operate(None)? {
                    self.stopped.insert(key, id);
                    Ok(Some("stopped"))
                } else {
                    Ok(Some("already inactive"))
                }
            }
            Health::Verified => {
                self.attempted.remove(&key);
                let Some(id) = self.stopped.remove(&key) else {
                    return Ok(None);
                };
                if dry_run {
                    Ok(Some("would start if previously stopped"))
                } else if operate(Some(&id))?.is_some() {
                    Ok(Some("started"))
                } else {
                    Ok(Some("already running"))
                }
            }
            _ => Ok(None),
        }
    }

    pub fn update(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        dry_run: bool,
        events: &Monitor<'_>,
        recovery: &mut crate::recovery::Controller,
    ) -> Result<(), String> {
        for service in &config.services {
            let state = health(service, reports);
            let label = service.label();
            if service.resume_after_loss && !self.stopped.contains_key(&label) {
                if dry_run {
                    if state == Health::Failed && self.pending.insert(label.clone()) {
                        eprintln!(
                            "mountguard: {label}: would wait for a previously active systemd group to stop"
                        );
                    }
                    if state == Health::Verified {
                        self.pending.remove(&label);
                    }
                    continue;
                }
                match self.evidence.observe(config, service, reports) {
                    Ok(Some(stamp)) => {
                        self.stopped.insert(label.clone(), stamp.to_string());
                        if let Some(store) = &self.store {
                            store.save("services.json", &(&self.boot, &self.stopped))?;
                        }
                        self.pending.remove(&label);
                        let action = "observed systemd stop during storage loss";
                        eprintln!("mountguard: {label}: {action}");
                        events.record(Kind::Service {
                            target: &label,
                            action,
                        });
                    }
                    Ok(None) => {
                        if state == Health::Verified
                            && self
                                .evidence
                                .witnessed(service, &service.mounts[0])
                                .is_some()
                        {
                            self.interrupted.remove(&label);
                        }
                        self.pending.remove(&label);
                    }
                    Err(error) => {
                        if self.pending.insert(label.clone()) {
                            eprintln!(
                                "mountguard: {label}: waiting for verified systemd state ({error})"
                            );
                        }
                    }
                }
                continue;
            }
            if service.resume_after_loss && state != Health::Verified {
                continue;
            }
            if state == Health::Verified && service.mounts.iter().any(|m| recovery.blocked(m)) {
                continue;
            }

            if state == Health::Verified
                && self.stopped.contains_key(&service.label())
                && let Some(store) = &self.store
            {
                // Consume ownership before requesting a start, even if it fails.
                let mut remaining = self.stopped.clone();
                remaining.remove(&service.label());
                store.save("services.json", &(&self.boot, remaining))?;
            }
            let mut starting = None;
            let result = self.step(service, state, dry_run, |id| {
                change(config, service, id, &mut starting, || {
                    let required = if id.is_some() {
                        Health::Verified
                    } else {
                        Health::Failed
                    };
                    let fresh = crate::snapshot(config)?;
                    if health(service, &fresh) != required {
                        return Ok(false);
                    }
                    if service.resume_after_loss
                        && let Some(stamp) = id
                    {
                        recovery.starting(
                            service,
                            stamp.parse().map_err(|_| "invalid activation")?,
                            &fresh,
                        )?;
                    }
                    Ok(true)
                })
            });
            // Never retry an ordinary start failure. If the disk vanished
            // inside systemctl start, require another full stop handoff.
            if result.is_err()
                && let Some(stamp) = starting
                && !self.interrupted.contains(&label)
                && config
                    .mounts
                    .iter()
                    .any(|m| m.recovery.cleanup_overlays && service.mounts.contains(&m.name))
                && let Ok(fresh) = crate::snapshot(config)
                && self.evidence.interrupted(service, stamp, &fresh)
            {
                self.interrupted.insert(label.clone());
                let action = "storage lost during start, awaiting verified stop";
                eprintln!("mountguard: {label}: {action}");
                events.record(Kind::Service {
                    target: &label,
                    action,
                });
                continue;
            }
            if matches!(result, Ok(Some("stopped")))
                && let Some(store) = &self.store
            {
                store.save("services.json", &(&self.boot, &self.stopped))?;
            }
            let target = service.label();
            let action = match result {
                Ok(None) => continue,
                Ok(Some(action)) => action,
                Err(error) => {
                    eprintln!("mountguard: {target}: {error}");
                    "action failed, check manually"
                }
            };
            eprintln!("mountguard: {target}: {action}");
            events.record(Kind::Service {
                target: &target,
                action,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_timeout_needs_a_correlated_stop_and_empty_cgroup() {
        let fields = HashMap::from([
            ("MainPID", "0"),
            ("ControlPID", "0"),
            ("ControlGroup", ""),
            ("Job", ""),
            ("SubState", "failed"),
            ("ActiveState", "failed"),
            ("Result", "timeout"),
            ("ExecMainCode", "2"),
            ("ExecMainStatus", "9"),
            ("ActiveExitTimestampMonotonic", "45"),
            ("ExecMainExitTimestampMonotonic", "50"),
        ]);
        assert!(loss_failure("docker.service", &fields, 42));
        assert!(!loss_failure("containerd.service", &fields, 42));
        for (key, value) in [
            ("ActiveExitTimestampMonotonic", "41"),
            ("ActiveExitTimestampMonotonic", "51"),
            ("ExecMainStatus", "7"),
            ("Result", "signal"),
            ("ControlGroup", "/busy"),
            ("Job", "2"),
            ("MainPID", "3"),
        ] {
            let mut bad = fields.clone();
            bad.insert(key, value);
            assert!(!loss_failure("docker.service", &bad, 42));
        }
    }

    #[test]
    fn only_drained_failures_from_the_lost_activation_qualify() {
        let mut fields = HashMap::from([
            ("MainPID", "0"),
            ("ControlPID", "0"),
            ("ControlGroup", ""),
            ("Job", ""),
            ("SubState", "failed"),
            ("ActiveState", "failed"),
            ("Result", "signal"),
            ("ExecMainCode", "2"),
            ("ExecMainStatus", "7"),
            ("ExecMainExitTimestampMonotonic", "50"),
        ]);
        assert!(loss_failure("worker.service", &fields, 42));
        for (key, value) in [
            ("Job", "4"),
            ("ControlGroup", "busy"),
            ("ExecMainStatus", "9"),
            ("ExecMainExitTimestampMonotonic", "41"),
            ("MainPID", "15"),
            ("Result", "timeout"),
        ] {
            let mut bad = fields.clone();
            bad.insert(key, value);
            assert!(!loss_failure("worker.service", &bad, 42));
        }
        fields.extend([
            ("Result", "exit-code"),
            ("ExecMainCode", "1"),
            ("ExecMainStatus", "1"),
        ]);
        assert!(loss_failure("docker.service", &fields, 42));
        fields.insert("ExecMainStatus", "2");
        assert!(loss_failure("containerd.service", &fields, 42));
        assert!(loss_failure("docker.service", &fields, 42));
        assert!(!loss_failure("worker.service", &fields, 42));
        fields.insert("ExecMainStatus", "3");
        assert!(!loss_failure("docker.service", &fields, 42));
        fields.insert("ExecMainStatus", "1");
        assert!(!loss_failure("worker.service", &fields, 42));
        assert!(loss_exit_one(&fields, 42));
        assert!(!loss_exit_one(&fields, 0));
        assert!(!loss_exit_one(&fields, 51));
        for (key, value) in [
            ("Job", "12"),
            ("ControlGroup", "/busy"),
            ("ControlPID", "21"),
            ("MainPID", "1"),
            ("ExecMainStatus", "2"),
            ("ExecMainCode", "2"),
            ("ActiveState", "active"),
            ("Result", "timeout"),
        ] {
            let mut bad = fields.clone();
            bad.insert(key, value);
            assert!(!loss_exit_one(&bad, 42));
        }
        assert!(!loss_failure("docker.service", &fields, 0));
    }

    fn service() -> Service {
        Service {
            name: "worker".into(),
            backend: Backend::Docker,
            mounts: vec!["data".into(), "cache".into()],
            manage: true,
            custom_target: false,
            resume_after_loss: false,
            allow_failed_stops: vec![],
            allow_loss_failures: vec![],
            allow_loss_exit_one: vec![],
            resume_services: vec![],
            members: vec![],
            tcp_port: None,
            verify: false,
        }
    }

    #[test]
    fn companion_must_follow_the_same_required_mount_and_drain() {
        let units = ["store.mount".to_owned(), "other.mount".to_owned()];
        let good = "Id=sync.service\nLoadState=loaded\nJob=\nRefuseManualStart=no\nActiveState=inactive\nRequires=store.mount\nAfter=store.mount\nMainPID=0\nControlPID=0\nControlGroup=";
        let check = |text: &str| companion_ready("sync.service", &units, text, false);
        assert!(check(good));
        for bad in [
            "Job=42",
            "After=other.mount",
            "Requires=store2.mount",
            "Id=alias.service",
            "ControlGroup=/system.slice/worker.service",
            "MainPID=10",
            "ControlPID=91",
            "RefuseManualStart=yes",
            "ActiveState=failed",
        ] {
            let key = bad.split_once('=').unwrap().0;
            let prior = good.lines().find(|l| l.starts_with(key)).unwrap();
            assert!(!check(&good.replace(prior, bad)), "{bad}");
        }
        assert!(companion_ready(
            "sync.service",
            &units,
            &good.replace("inactive", "active"),
            true
        ));
    }

    #[test]
    fn stop_failure_needs_a_clean_main_exit_and_complete_release() {
        let output = "ActiveState=failed\nSubState=failed\nResult=exit-code\nMainPID=0\nControlPID=0\nControlGroup=\nJob=\nExecMainCode=1\nExecMainStatus=0\nActiveEnterTimestampMonotonic=5\nActiveExitTimestampMonotonic=9";
        let good: HashMap<_, _> = output.lines().map(|l| l.split_once('=').unwrap()).collect();
        assert!(drained_stop_failure(&good, 7));
        for key in good.keys() {
            let mut bad = good.clone();
            bad.remove(key);
            assert!(!drained_stop_failure(&bad, 7));
            bad.insert(key, "unexpected");
            assert!(!drained_stop_failure(&bad, 7));
        }
        assert!(!drained_stop_failure(&good, 4));
        assert!(!drained_stop_failure(&good, 10));
    }

    #[test]
    fn group_members_must_have_both_start_and_stop_links() {
        let mut s = service();
        s.members = vec!["api.service".into(), "api.socket".into()];
        let good = "Wants=api.socket\nRequires=api.service\nConsistsOf=api.service api.socket";
        assert!(group_links(&s, good).is_ok());
        for bad in [
            good.replace("Wants=api.socket", "Wants="),
            good.replace("ConsistsOf=", "ConsistsOf=extra.service "),
            good.replace("Requires=", "Other="),
        ] {
            assert!(group_links(&s, &bad).is_err());
        }
    }

    #[test]
    fn custom_target_requires_a_local_exact_fragment() {
        let cfg = Config::parse(include_str!("../examples/migration.toml")).unwrap();
        let s = &cfg.services[0];
        let props = "Wants=archive-api.service archive-api.socket\nConsistsOf=archive-api.service archive-api.socket\nFragmentPath=/etc/systemd/system/archive-stack.target";
        assert!(group_links(s, props).is_ok());
        assert!(group_links(s, &props.replace("/etc/", "/usr/lib/")).is_err());
        assert!(group_links(s, &props.replace("archive-stack.target", "other.target")).is_err());
    }

    #[test]
    fn never_starts_an_unowned_service_or_repeats_a_stop() {
        let mut c = Controller::default();
        let s = service();
        for result in [Ok(None), Err("permission denied".into())] {
            let _ = c.step(&s, Health::Failed, false, |_| result);
            for health in [Health::Failed, Health::Uncertain, Health::Verified] {
                assert_eq!(c.step(&s, health, false, |_| panic!()), Ok(None));
            }
        }
    }

    #[test]
    fn requires_all_dependencies_to_match_and_passes_original_id() {
        let s = service();
        let mut c = Controller::default();
        let config = Config::parse(include_str!("../examples/services.toml")).unwrap();
        let entries = crate::mountinfo::parse(b"1 0 0:1 / / rw - tmpfs tmpfs rw\n").unwrap();
        let mut reports: Vec<_> = config
            .mounts
            .iter()
            .map(|m| crate::diagnostics::inspect(m, &entries, |_, _| unreachable!()))
            .collect();
        assert_eq!(health(&s, &reports), Health::Failed);
        assert_eq!(
            c.step(&s, health(&s, &reports), false, |id| {
                assert_eq!(id, None);
                Ok(Some("original".into()))
            }),
            Ok(Some("stopped"))
        );
        reports[0].state = State::Matched;
        for state in [State::IoError, State::IoTimeout] {
            reports[1].state = state;
            assert_eq!(health(&s, &reports), Health::Uncertain);
            assert_eq!(
                c.step(&s, health(&s, &reports), false, |_| panic!()),
                Ok(None)
            );
        }
        for state in [
            State::Missing,
            State::WrongDevice,
            State::ReadOnly,
            State::Unknown,
        ] {
            reports[1].state = state;
            assert_eq!(
                c.step(&s, health(&s, &reports), false, |_| panic!()),
                Ok(None)
            );
        }
        reports[1].state = State::Matched;
        assert_eq!(
            c.step(&s, health(&s, &reports), false, |id| {
                assert_eq!(id, Some("original"));
                Ok(Some("original".into()))
            }),
            Ok(Some("started"))
        );
        assert_eq!(c.step(&s, Health::Verified, false, |_| panic!()), Ok(None));
    }

    #[test]
    fn dry_run_and_unmanaged_targets_never_call_a_backend() {
        let mut s = service();
        let mut c = Controller::default();
        for state in [Health::Failed, Health::Verified] {
            assert!(c.step(&s, state, true, |_| panic!()).unwrap().is_some());
        }
        s.manage = false;
        assert_eq!(c.step(&s, Health::Failed, false, |_| panic!()), Ok(None));
    }
}
