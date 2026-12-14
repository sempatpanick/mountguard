//! Read-only migration preflight. Never run the controller or raw device tools.
use crate::{
    config::{Backend, Config, valid_conflict_unit},
    diagnostics::State,
    discovery, handoff, inspector, linux, mountinfo, ownership, protection, recovery,
};
use serde::Serialize;
use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt, path::Path};

#[derive(Serialize)]
struct Finding {
    level: &'static str,
    subject: String,
    detail: String,
}

pub fn run(config: &Config, conflicts: &[String], json: bool) -> Result<u8, String> {
    if conflicts.iter().any(|u| !valid_conflict_unit(u)) {
        return Err("provide exact service, path or timer unit names".into());
    }
    let raw = linux::table()?;
    let entries = mountinfo::parse(&raw)?;
    let reports = crate::snapshot(config)?;
    let fstab = fs::read_to_string("/etc/fstab");
    let mut findings = Vec::new();
    let mut add = |level, subject: &str, detail: &str| {
        findings.push(Finding {
            level,
            subject: subject.into(),
            detail: detail.into(),
        })
    };
    for (m, r) in config.mounts.iter().zip(&reports) {
        let policy = &m.recovery;
        if policy.auto_drain.is_some() {
            match crate::drain::automatic::preflight(config, m) {
                Ok(()) => add(
                    "review",
                    &m.name,
                    "automatic drain identities verified together, no signal authority retained",
                ),
                Err(e) => add(
                    "blocker",
                    &m.name,
                    &format!("cannot verify automatic drain identities ({e})"),
                ),
            }
        }
        if !policy.drain_containers.is_empty() {
            add(
                "review",
                &m.name,
                match policy.auto_drain {
                    Some(crate::config::DrainMode::Force) => {
                        "automatic Docker drain requires watch --auto-drain force, may send SIGKILL after ten seconds, verify all identities and arming"
                    }
                    Some(crate::config::DrainMode::Term) => {
                        "automatic Docker drain requires watch --auto-drain term, verify all identities and arming"
                    }
                    None => {
                        "manual Docker drain enabled, verify each healthy identity with drain --check and record it before a loss"
                    }
                },
            );
        }
        if !policy.enabled {
            add("blocker", &m.name, "no enabled recovery policy")
        }
        if r.state != State::Matched {
            add("blocker", &m.name, &r.detail)
        }
        if let Err(reason) = fstab
            .as_deref()
            .map_err(|_| "cannot inspect fstab")
            .and_then(|text| recovery::options(text, m))
        {
            add("blocker", &m.name, reason)
        }
        let Ok(Some(entry)) = mountinfo::lookup(&entries, &m.path) else {
            continue;
        };
        let parent_shared = entries.iter().any(|e| e.id == entry.parent && e.shared);
        let aliases = entries
            .iter()
            .filter(|e| e.device == entry.device && e.id != entry.id)
            .count();
        let children = entries
            .iter()
            .filter(|e| {
                e.id != entry.id && Path::new(OsStr::from_bytes(&e.path)).starts_with(&m.path)
            })
            .count();
        add(
            "info",
            &m.name,
            &format!(
                "shared={} parent_shared={parent_shared} aliases={aliases} submounts={children}",
                entry.shared
            ),
        );
        if entry.shared || parent_shared {
            if policy.wait_for_release {
                add(
                    "review",
                    &m.name,
                    "shared propagation, verify host release and peer visibility on disposable storage",
                )
            } else {
                add(
                    "blocker",
                    &m.name,
                    "shared propagation requires a host release plan, review wait_for_release",
                )
            }
        }
        if aliases + children > 0 {
            add(
                "review",
                &m.name,
                "verify that every alias and child mount is released before recovery",
            )
        }
        if policy.cleanup_stale && !mountinfo::isolated(&entries, entry) {
            add(
                "blocker",
                &m.name,
                "direct stale cleanup cannot act on the current mount topology",
            )
        }
        if !policy.cleanup_stale && !policy.wait_for_release {
            add(
                "review",
                &m.name,
                "missing-mount recovery alone cannot release stale storage",
            )
        }
    }
    for unit in &config.conflict_units {
        match ownership::masked(unit) {
            Ok(()) => add("info", unit, "masked and inactive, checked during control"),
            Err(reason) => add("blocker", unit, &reason),
        }
    }
    for unit in conflicts
        .iter()
        .filter(|u| !config.conflict_units.contains(u))
    {
        let output = discovery::run(
            Backend::Systemd,
            &[
                "show",
                "--property=ActiveState,UnitFileState,LoadState",
                "--",
                unit,
            ],
        )?;
        if !output.lines().any(|l| l == "ActiveState=inactive")
            || output
                .lines()
                .any(|l| l.starts_with("UnitFileState=enabled"))
        {
            add(
                "blocker",
                unit,
                "competing unit is active, enabled or not safely inactive",
            )
        } else if !output.lines().any(|l| l == "LoadState=loaded") {
            add(
                "review",
                unit,
                "unit not loaded, verify recovery ownership independently",
            )
        } else {
            add(
                "review",
                unit,
                "inactive, check indirect activation by timers and device rules",
            )
        }
    }
    if config.services.iter().any(|s| s.manage) {
        add(
            "review",
            "workloads",
            "service control requires watch --manage-services, omitted by the default recovery unit",
        );
    }
    if conflicts.is_empty() && config.conflict_units.is_empty() {
        add(
            "review",
            "host",
            "check other recovery owners, including udev, timers and existing scripts",
        )
    }
    for s in config.services.iter().filter(|s| s.manage || s.verify) {
        if s.backend == Backend::Docker {
            add(
                "review",
                &s.name,
                "verify Docker health separately, audit does not connect to the Docker socket",
            );
            continue;
        }
        if let Err(err) = protection::audit_group(s) {
            add("blocker", &s.name, &err)
        } else {
            for unit in &s.resume_services {
                add(
                    "info",
                    unit,
                    "verified mount-dependent service in the group resume request",
                );
            }
        }
        if s.resume_after_loss {
            add(
                "review",
                &s.name,
                "verify retention of activation timestamps while inactive",
            );
            for unit in s.members.iter().filter(|u| u.ends_with(".service")) {
                match discovery::run(
                    Backend::Systemd,
                    &["show", "--property=KillMode", "--value", "--", unit],
                ) {
                    Ok(mode) if matches!(mode.trim(), "process" | "none") => add(
                        "review",
                        unit,
                        "service stop may leave child processes, verify graceful shutdown and cgroup release",
                    ),
                    Err(_) => add("review", unit, "cannot inspect service stop behavior"),
                    _ => {}
                }
            }
            for member in &s.allow_failed_stops {
                add(
                    "review",
                    member,
                    "explicit stop failure exception, verify cleanup and application restart safety",
                );
            }
            if let Err(err) = handoff::binding(config, s) {
                add("blocker", &s.name, &err)
            }
        } else if !s.members.is_empty() {
            add(
                "review",
                &s.name,
                "external group stops will not be resumed",
            )
        }
    }
    if !config.conflict_units.is_empty() {
        match crate::trial::check(config) {
            Ok(plan) => add("info", "trial-generator", &plan.description()),
            Err(reason) => add("blocker", "trial-generator", &reason),
        }
    }
    let source = if config.use_inspector {
        "systemd inspector"
    } else {
        "local procfs"
    };
    add("info", "processes", source);
    let refs = match inspector::scan(
        config.use_inspector,
        &entries,
        reports.iter().filter_map(|r| r.device.as_deref()),
        config.mounts.iter().any(|m| m.recovery.check_namespaces),
    ) {
        Ok(refs) => refs,
        Err(e) => {
            let detail = format!("{source} reference scan: {e}");
            add("blocker", "processes", &detail);
            if json {
                println!(
                    "{}",
                    serde_json::json!({"result":"blocked", "error":detail,
                    "findings":findings, "mounts":reports,"references":null})
                );
            } else {
                eprintln!("Migration assessment incomplete");
                for f in findings {
                    eprintln!("{}  {}  {}", f.level, f.subject, f.detail);
                }
            }
            return Ok(2);
        }
    };
    if refs.permission_denied > 0 {
        add(
            "blocker",
            "processes",
            &format!(
                "permission denied for {} processes, check procfs access under the intended service permissions",
                refs.permission_denied
            ),
        );
    }
    if refs.incomplete > refs.permission_denied {
        add(
            "blocker",
            "processes",
            "incomplete process scan, inspect kernel support and process access",
        )
    }
    if refs.truncated {
        add(
            "review",
            "processes",
            &format!(
                "showing {} of {} references, detached references first, totals cover the full scan",
                refs.items.len(),
                refs.total
            ),
        );
    }
    if refs.detached_total > 0 {
        add(
            "blocker",
            "processes",
            "detached or hidden disk references, inspect before migration",
        )
    }
    if refs.total > 0 {
        add(
            "review",
            "processes",
            "review working directories and open files before testing release",
        )
    }
    if refs.namespaces_checked {
        add(
            "review",
            "processes",
            &format!(
                "other namespaces: {} processes with monitored mounts, {} matching references, verify release before remount",
                refs.peer_mount_processes, refs.peer_references
            ),
        );
    } else if refs.other_namespaces > 0 {
        add(
            "review",
            "processes",
            "other mount namespaces excluded from reference scan",
        )
    }
    if raw != linux::table()? {
        return Err("mount table changed during audit, rerun".into());
    }
    let blocked = findings.iter().any(|f| f.level == "blocker");
    let result = if blocked { "blocked" } else { "review" };
    if json {
        println!(
            "{}",
            serde_json::json!({"result":result,"findings":findings,"mounts":reports,"references":refs})
        );
    } else {
        println!("Migration assessment: {result}");
        for f in findings {
            println!("{}  {}  {}", f.level, f.subject, f.detail)
        }
        refs.print();
    }
    Ok(u8::from(blocked))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_globs_options_and_unrelated_units() {
        for u in ["*.timer", "--help", "../watch.service", "reboot.target"] {
            assert!(!valid_conflict_unit(u))
        }
        assert!(valid_conflict_unit("volume-reconcile.timer"));
    }
}
