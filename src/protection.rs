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
            Some(State::Unknown) | None => health = Health::Uncertain,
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

fn change(
    target: &Service,
    stopped_id: Option<&str>,
    recheck: impl FnOnce() -> bool,
) -> Result<Option<String>, String> {
    let current = inspect(target)?;
    let start = stopped_id.is_some();
    if let Some(id) = stopped_id
        && id != current.id
    {
        return Err("service identity changed".into());
    }
    if current.running == start {
        return Ok(None);
    }
    if !recheck() {
        return Err("mount state changed during service check".into());
    }
    let action = if start { "start" } else { "stop" };
    if target.backend == Backend::Docker && !start {
        // Do not ask the daemon to force-kill after a grace period.
        run(
            target.backend,
            &[action, "--timeout", "-1", "--", &current.id],
        )?;
    } else {
        run(target.backend, &[action, "--", &current.id])?;
    }
    let after = inspect(target)?;
    if after.id != current.id || after.running != start {
        return Err("target did not reach requested state".into());
    }
    Ok(Some(current.id))
}

#[derive(Default)]
pub struct Controller {
    // One attempt per incident. Only this process can resume what it stopped.
    attempted: HashSet<String>,
    stopped: HashMap<String, String>,
}

impl Controller {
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
    ) {
        for service in &config.services {
            let result = self.step(service, health(service, reports), dry_run, |id| {
                change(service, id, || {
                    let required = if id.is_some() {
                        Health::Verified
                    } else {
                        Health::Failed
                    };
                    crate::snapshot(config).is_ok_and(|fresh| health(service, &fresh) == required)
                })
            });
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> Service {
        Service {
            name: "worker".into(),
            backend: Backend::Docker,
            mounts: vec!["data".into(), "cache".into()],
            manage: true,
        }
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
