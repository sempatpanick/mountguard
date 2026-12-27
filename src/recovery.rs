use crate::{
    config::{Config, Mount, Recovery},
    diagnostics::{Identity, Report, State},
    events::{Kind, Monitor},
    linux, mountinfo, stale,
    state::Store,
    watch::{Phase, Sample, Schedule},
};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub fn lock() -> Result<File, String> {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("live recovery requires root in the host mount namespace".into());
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open("/run/mountguard-recovery.lock")
        .map_err(|e| format!("cannot open recovery lock: {e}"))?;
    file.try_lock()
        .map_err(|e| format!("cannot acquire exclusive recovery lock: {e}"))?;
    Ok(file)
}

#[derive(Default)]
pub struct Controller {
    incidents: HashMap<String, Incident>,
    last_devices: HashMap<String, String>,
    witnesses: HashMap<String, stale::Witness>,
    store: Option<Store>,
    saved: HashMap<String, Saved>,
    cleanup: bool,
    automatic: Option<crate::drain::automatic::Automatic>,
    breaker: Option<(String, crate::breaker::Breaker)>,
    breaker_announced: bool,
    restore_error: Option<String>,
}

#[derive(Default)]
struct Incident {
    attempts: u32,
    next: Option<Instant>,
    blocked: Option<&'static str>,
}

enum Outcome {
    Blocked(&'static str),
    Attempted(&'static str),
}

fn retry_delay(policy: &Recovery, attempts: u32) -> Option<u64> {
    if attempts == 0 {
        None
    } else if attempts >= policy.max_attempts {
        policy.retry_until_success.then_some(policy.max_delay_secs)
    } else {
        Some((policy.initial_delay_secs << (attempts - 1)).min(policy.max_delay_secs))
    }
}

impl Incident {
    fn step(
        &mut self,
        policy: &Recovery,
        now: Instant,
        schedule: &mut Schedule,
        attempt: impl FnOnce() -> Outcome,
    ) -> Option<(&'static str, Option<u64>)> {
        if self.attempts >= policy.max_attempts && !policy.retry_until_success {
            return None;
        }
        if let Some(deadline) = self.next
            && deadline > now
        {
            sooner(schedule, deadline - now);
            return None;
        }
        match attempt() {
            Outcome::Blocked(reason) => {
                if self.blocked.replace(reason) == Some(reason) {
                    return None;
                }
                Some((reason, None))
            }
            Outcome::Attempted(result) => {
                self.attempts = (self.attempts + 1).min(policy.max_attempts);
                self.blocked = None;
                schedule.verify = true;
                let Some(seconds) = retry_delay(policy, self.attempts) else {
                    self.next = None;
                    return Some((result, None));
                };
                let delay = Duration::from_secs(seconds);
                self.next = Some(Instant::now() + delay);
                sooner(schedule, delay);
                Some((result, Some(seconds)))
            }
        }
    }
}

fn sooner(schedule: &mut Schedule, delay: Duration) {
    schedule.retry_after = Some(schedule.retry_after.map_or(delay, |d| d.min(delay)));
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    attempts: u32,
    since: u64,
    paused: bool,
    #[serde(default)]
    previous_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reconnect: Option<Reconnect>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reconnect {
    Waiting,
    Returned(u64),
}

impl Saved {
    // Only a completely unmounted target can outlive the teardown deadline.
    // This never renews permission to signal a process or detach a mount.
    fn mount_only(&self, policy: &Recovery, state: State, now: u64) -> bool {
        policy.retry_until_success
            && state == State::Missing
            && (self.paused || self.mount_deadline(policy).is_some_and(|end| now >= end))
    }

    // A return can grant one new window for filesystem work only. Never
    // change 'since': the signal deadline and teardown age depend on it.
    fn mount_deadline(&self, policy: &Recovery) -> Option<u64> {
        let start = match self.reconnect {
            None => self.since,
            Some(Reconnect::Waiting) => return None,
            Some(Reconnect::Returned(at)) => at,
        };
        policy.escalate_after_secs.map(|s| start.saturating_add(s))
    }

    fn can_wait(&self, policy: &Recovery, now: u64) -> bool {
        policy.wait_for_reconnect
            && self.reconnect.is_none()
            && !self.paused
            && self.attempts == 0
            && self.previous_device.is_some()
            && self.mount_deadline(policy).is_some_and(|end| now < end)
    }
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Controller {
    pub fn enable_drain(
        &mut self,
        config: &mut Config,
        mode: crate::config::DrainMode,
    ) -> Result<(), String> {
        let mut auto = crate::drain::automatic::Automatic::new(config, mode)?;
        let store = self
            .store
            .as_ref()
            .ok_or("automatic drain requires checkpoint storage")?;
        auto.enable_checkpoint(config, store)?;
        let mount = config
            .mounts
            .iter()
            .find(|m| m.recovery.auto_drain == Some(mode))
            .ok_or("unknown auto-drain mount")?;
        self.breaker = Some((mount.name.clone(), crate::breaker::Breaker::load(store)?));
        self.automatic = Some(auto);
        Ok(())
    }

    pub fn refresh_workloads(
        &mut self,
        base: &Config,
        live: &mut Config,
        reports: &[Report<'_>],
        services: &crate::protection::Controller,
    ) -> Result<(), String> {
        if let Some(auto) = &mut self.automatic {
            auto.refresh(base, live, reports, services)?;
        }
        Ok(())
    }

    pub fn blocked(&self, name: &str) -> bool {
        self.breaker
            .as_ref()
            .is_some_and(|(n, b)| n == name && b.open())
    }

    pub fn starting(
        &mut self,
        group: &crate::config::Service,
        stamp: u64,
        reports: &[Report<'_>],
    ) -> Result<(), String> {
        if let Some(auto) = &mut self.automatic {
            auto.starting(group, stamp, reports)?;
        }
        Ok(())
    }

    pub fn before_services(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        services: &mut crate::protection::Controller,
        events: &Monitor<'_>,
    ) -> Result<(), String> {
        let Some((name, breaker)) = &mut self.breaker else {
            return Ok(());
        };
        let (mount, r) = config
            .mounts
            .iter()
            .zip(reports)
            .find(|(m, _)| m.name == *name)
            .ok_or("missing auto-drain report")?;
        let store = self.store.as_ref().ok_or("missing checkpoint storage")?;
        let delay = mount
            .recovery
            .retry_until_success
            .then_some(mount.recovery.max_delay_secs);
        breaker.observe(store, r.state, delay.map(Duration::from_secs))?;
        if breaker.open() && !self.breaker_announced {
            announce(
                events,
                mount,
                0,
                if delay.is_some() {
                    "repeated disconnects, cooling down before retry"
                } else {
                    "disconnect circuit breaker open, remount and workload starts paused for review"
                },
                delay,
            );
            self.breaker_announced = true;
        } else if !breaker.open() && self.breaker_announced {
            announce(
                events,
                mount,
                0,
                "disconnect cooldown complete, rechecking storage",
                None,
            );
            self.breaker_announced = false;
        }
        if let Some(auto) = &mut self.automatic {
            auto.check_delivery()?;
            match auto.restore(config, reports, services, events) {
                Ok(Some(prior)) => {
                    self.restore_error = None;
                    self.last_devices.insert(name.clone(), prior.device.clone());
                    if let Some(incident) = self.saved.get_mut(name)
                        && incident.previous_device.is_none()
                    {
                        incident.previous_device = Some(prior.device.clone());
                        store.save("recovery.json", &self.saved)?;
                    }
                    self.witnesses.insert(name.clone(), prior);
                }
                Ok(None) => {}
                Err(reason) => {
                    if self.restore_error.as_ref() != Some(&reason) {
                        eprintln!("mountguard: {name}: drain restore deferred ({reason})");
                        self.restore_error = Some(reason);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn new(config: &Config, store: Option<Store>, cleanup: bool) -> Result<Self, String> {
        let mut ctl = Self {
            store,
            cleanup,
            ..Self::default()
        };
        if let Some(store) = &ctl.store {
            ctl.saved = store.load("recovery.json")?;
            for (name, s) in &ctl.saved {
                let m = config
                    .mounts
                    .iter()
                    .find(|m| m.name == *name && m.recovery.enabled)
                    .ok_or("unknown mount in recovery state")?;
                let p = &m.recovery;
                if s.attempts > p.max_attempts || s.since == 0 {
                    return Err("invalid recovery counters".into());
                }
                if s.reconnect.is_some()
                    && (!p.wait_for_reconnect
                        || s.previous_device.is_none()
                        || matches!(s.reconnect, Some(Reconnect::Waiting) if s.attempts != 0)
                        || matches!(s.reconnect, Some(Reconnect::Returned(0))))
                {
                    return Err("invalid reconnect checkpoint".into());
                }
                // A restart can extend a delay but must never shorten it.
                let next = retry_delay(p, s.attempts)
                    .map(|delay| Instant::now() + Duration::from_secs(delay));
                ctl.incidents.insert(
                    name.clone(),
                    Incident {
                        attempts: s.attempts,
                        next,
                        blocked: None,
                    },
                );
            }
        }
        Ok(ctl)
    }

    fn checkpoint(&self) -> Result<(), String> {
        if let Some(store) = &self.store {
            store.save("recovery.json", &self.saved)?
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        config: &Config,
        sample: &Sample<'_>,
        phase: Phase,
        dry: bool,
        events: &Monitor<'_>,
        services: &crate::protection::Controller,
    ) -> Result<Schedule, String> {
        let mut schedule = Schedule::default();
        let Ok(reports) = sample else {
            if let Some(auto) = &mut self.automatic {
                auto.clear();
            }
            return Ok(schedule);
        };
        self.verified(config, reports, events)?;
        if !dry && let Some(auto) = &mut self.automatic {
            auto.observe(config, reports, services, events)?;
            if auto.rearming() {
                sooner(&mut schedule, Duration::from_secs(2));
            }
        }
        if matches!(phase, Phase::Verify) {
            return Ok(schedule);
        }
        for (mount, report) in config.mounts.iter().zip(reports) {
            let policy = &mount.recovery;
            // Probe failures are not proof of loss. Preserve any open incident
            // without starting a new recovery timer or consuming a retry.
            if !policy.enabled
                || matches!(
                    report.state,
                    State::Matched | State::IoError | State::IoTimeout
                )
            {
                continue;
            }
            let name = &mount.name;
            let breaker_open = self.blocked(name);
            if !self.saved.contains_key(name) {
                self.saved.insert(
                    name.clone(),
                    Saved {
                        since: now_secs(),
                        previous_device: self
                            .last_devices
                            .get(name)
                            .cloned()
                            .or_else(|| report.device.clone()),
                        ..Default::default()
                    },
                );
                self.checkpoint()?;
            }
            let saved = self.saved.get_mut(name).unwrap();
            let incident = self.incidents.entry(name.clone()).or_default();
            let lost = matches!(report.state, State::Missing | State::DeviceMissing);
            let stopped = || {
                config
                    .drain_group(name)
                    .is_some_and(|g| services.stop_recorded(g))
            };
            if matches!(saved.reconnect, Some(Reconnect::Waiting)) && !saved.paused {
                if !lost || !stopped() {
                    saved.paused = true;
                } else if device(mount).is_err() {
                    continue;
                } else {
                    saved.reconnect = Some(Reconnect::Returned(now_secs()));
                    self.checkpoint()?;
                    announce(
                        events,
                        mount,
                        0,
                        "UUID device returned, rechecking storage",
                        None,
                    );
                    sooner(&mut schedule, Duration::from_secs(1));
                    continue;
                }
            }
            let mount_only = saved.mount_only(policy, report.state, now_secs());
            if !mount_only
                && (saved.paused
                    || saved
                        .mount_deadline(policy)
                        .is_some_and(|end| now_secs() >= end))
            {
                let action = if policy.retry_until_success {
                    "teardown paused, waiting for host release before retry"
                } else {
                    "recovery paused, inspect manually"
                };
                if incident.blocked.replace(action) != Some(action) {
                    saved.paused = true;
                    announce(events, mount, incident.attempts, action, None);
                    self.checkpoint()?;
                }
                continue;
            }
            if incident.attempts >= policy.max_attempts && !policy.retry_until_success {
                continue;
            }
            if !dry
                && lost
                && !mount_only
                && let Some(auto) = &mut self.automatic
                && let Some(limit) = policy.escalate_after_secs
                && auto.waiting(
                    config,
                    mount,
                    services,
                    saved.previous_device.as_deref(),
                    saved.since.saturating_add(limit),
                    events,
                )
            {
                sooner(&mut schedule, Duration::from_secs(1));
                continue;
            }
            // Allow verified orphans to exit, but never start another mount cycle.
            if breaker_open {
                continue;
            }
            // Enter only after the drain inventory is empty and systemd
            // has released the previously active group in this boot.
            if !dry
                && lost
                && saved.can_wait(policy, now_secs())
                && stopped()
                && saved.previous_device.as_deref().is_some_and(|old| {
                    matches!(linux::identify(old, &mount.uuid), Ok(Identity::Absent))
                })
                && matches!(
                    Path::new("/dev/disk/by-uuid")
                        .join(&mount.uuid)
                        .try_exists(),
                    Ok(false)
                )
            {
                saved.reconnect = Some(Reconnect::Waiting);
                self.checkpoint()?;
                announce(
                    events,
                    mount,
                    0,
                    "workloads stopped, waiting for SSD reconnect",
                    None,
                );
                continue;
            }
            if policy.wait_for_release && report.state == State::DeviceMissing {
                if policy.cleanup_overlays && !dry {
                    let prepared = (|| {
                        let prior = self
                            .witnesses
                            .get(name)
                            .ok_or("no healthy overlay mount witness")?;
                        let group = config.drain_group(name).ok_or("missing Docker group")?;
                        let stamp = services
                            .witnessed(group, name)
                            .filter(|_| services.stop_recorded(group))
                            .ok_or("waiting for verified Docker group stop")?;
                        if now_secs().saturating_sub(saved.since) < 15 {
                            return Err("waiting for Docker mounts to settle");
                        }
                        let deadline = saved.mount_deadline(policy);
                        crate::overlay::Plan::prepare(config, mount, prior, stamp, deadline)
                    })();
                    let plan = match prepared {
                        Ok(plan) => plan,
                        Err(reason) => {
                            if incident.blocked.replace(reason) != Some(reason) {
                                announce(events, mount, incident.attempts, reason, None);
                            }
                            sooner(&mut schedule, Duration::from_secs(3));
                            continue;
                        }
                    };
                    // A crash or partial cleanup must not authorize another unmount.
                    saved.paused = true;
                    let attempts = incident.attempts;
                    self.checkpoint()?;
                    let action = match plan.release() {
                        Ok(()) => {
                            self.saved.get_mut(name).unwrap().paused = false;
                            self.checkpoint()?;
                            schedule.verify = true;
                            sooner(&mut schedule, Duration::from_secs(1));
                            "released stale Docker overlays and parent"
                        }
                        Err(reason) => reason,
                    };
                    self.witnesses.remove(name);
                    announce(events, mount, attempts, action, None);
                    continue;
                }
                let action = "waiting for host to release stale mount, propagation unchanged";
                if incident.blocked.replace(action) != Some(action) {
                    announce(events, mount, incident.attempts, action, None)
                }
                continue;
            }
            if report.state == State::DeviceMissing && policy.cleanup_stale {
                let result = if !self.cleanup && !dry {
                    Err("stale cleanup requires --cleanup-stale, inspect manually")
                } else {
                    check_orphans(policy, dry).and_then(|_| {
                        let fstab =
                            fs::read_to_string("/etc/fstab").map_err(|_| "cannot inspect fstab")?;
                        options(&fstab, mount)?;
                        if !dry {
                            crate::ownership::check(config)
                                .map_err(|_| "cannot verify recovery ownership before cleanup")?;
                        }
                        stale::cleanup(mount, self.witnesses.get(name), dry)
                    })
                };
                let action = match result {
                    Ok(action) => {
                        schedule.verify = !dry;
                        action
                    }
                    Err(reason) => reason,
                };
                if incident.blocked.replace(action) != Some(action) {
                    announce(events, mount, incident.attempts, action, None)
                }
                // Never keep trying to detach a busy or ambiguous filesystem.
                if !dry {
                    self.witnesses.remove(name);
                    if result.is_err() {
                        saved.paused = true;
                        self.checkpoint()?;
                    }
                }
                continue;
            }
            if report.state != State::Missing {
                let action = "unverified or occupied mount, inspect manually";
                if incident.blocked.replace(action) != Some(action) {
                    announce(events, mount, incident.attempts, action, None)
                }
                continue;
            }
            self.witnesses.remove(name);
            let previous_device = saved.previous_device.clone();
            let mut write_error = None;
            let result = incident.step(policy, Instant::now(), &mut schedule, || {
                recover(
                    config,
                    mount,
                    reports,
                    dry,
                    previous_device.as_deref(),
                    || {
                        // Reserve before probing. A crash cannot restore a spent attempt.
                        let record = self.saved.get_mut(name).unwrap();
                        if matches!(record.reconnect, Some(Reconnect::Waiting)) {
                            // A reboot lost the old stop handoff. An expired
                            // wait must not coexist with a spent attempt.
                            record.reconnect = None;
                        }
                        record.attempts = (record.attempts + 1).min(policy.max_attempts);
                        if let Some(store) = &self.store
                            && let Err(e) = store.save("recovery.json", &self.saved)
                        {
                            write_error = Some(e);
                            return Err("cannot save recovery state, inspect manually");
                        }
                        Ok(())
                    },
                )
                .unwrap_or_else(Outcome::Blocked)
            });
            if let Some(error) = write_error {
                return Err(error);
            }
            if let Some((action, delay)) = result {
                announce(events, mount, incident.attempts, action, delay);
            }
        }
        Ok(schedule)
    }

    fn verified(
        &mut self,
        config: &Config,
        reports: &[Report<'_>],
        events: &Monitor<'_>,
    ) -> Result<(), String> {
        let mut changed = false;
        for (mount, report) in config.mounts.iter().zip(reports) {
            if report.state == State::Matched {
                if mount.recovery.wait_for_release
                    && let Some(device) = &report.device
                {
                    self.last_devices.insert(mount.name.clone(), device.clone());
                }
                self.incidents.remove(&mount.name);
                changed |= self.saved.remove(&mount.name).is_some();
                if mount.recovery.cleanup_overlays
                    && let (Some(id), Some(device)) = (report.mount_id, &report.device)
                {
                    self.witnesses.insert(
                        mount.name.clone(),
                        stale::Witness {
                            id,
                            device: device.clone(),
                        },
                    );
                }
                if mount.recovery.enabled && mount.recovery.cleanup_stale {
                    self.witnesses.remove(&mount.name);
                    if let Some(w) = stale::witness(mount) {
                        self.witnesses.insert(mount.name.clone(), w);
                    }
                }
            } else if let Some(state) = self.incidents.get_mut(&mount.name)
                && state.attempts == mount.recovery.max_attempts
                && !mount.recovery.retry_until_success
                && state.blocked.is_none()
            {
                let action = "retry budget exhausted, inspect manually";
                state.blocked = Some(action);
                announce(events, mount, state.attempts, action, None);
            }
        }
        if changed {
            self.checkpoint()?
        }
        Ok(())
    }
}

fn check_orphans(policy: &Recovery, dry: bool) -> Result<(), &'static str> {
    if !dry
        && policy.check_orphans
        && !crate::orphans::scan()
            .map_err(|_| "runtime inspection failed")?
            .is_empty()
    {
        return Err("suspected Docker or containerd orphans, inspect manually");
    }
    Ok(())
}

fn announce(
    events: &Monitor<'_>,
    mount: &Mount,
    attempt: u32,
    action: &str,
    retry_seconds: Option<u64>,
) {
    let limit = mount.recovery.max_attempts;
    eprintln!("mountguard: {}: {action} ({attempt}/{limit})", mount.name);
    events.record(Kind::Recovery {
        name: &mount.name,
        path: &mount.path,
        action,
        attempt,
        limit,
        retry_seconds,
    });
}

// Accept only a unique local UUID row and ordinary mount flags. Do not
// delegate fstab lookup, device selection or helper execution to mount.
pub fn options<'a>(fstab: &'a str, mount: &Mount) -> Result<&'a str, &'static str> {
    let mut found = None;
    for line in fstab
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut fields = line.split_ascii_whitespace();
        let source = fields.next().unwrap_or_default();
        let path = fields
            .next()
            .unwrap_or_default()
            .replace(r"\040", " ")
            .replace(r"\134", r"\");
        let id = source
            .strip_prefix("UUID=")
            .is_some_and(|u| u.eq_ignore_ascii_case(&mount.uuid));
        let target = Path::new(&path) == Path::new(&mount.path);
        if !id && !target {
            continue;
        }
        if !id || path != mount.path || fields.next() != Some(&mount.filesystem) || found.is_some()
        {
            return Err("conflicting or duplicate fstab entry");
        }
        let flags = fields.next().ok_or("missing fstab mount options")?;
        for flag in flags.split(',') {
            if !matches!(
                flag,
                "defaults"
                    | "rw"
                    | "nofail"
                    | "auto"
                    | "noatime"
                    | "nodiratime"
                    | "relatime"
                    | "strictatime"
                    | "lazytime"
                    | "nosuid"
                    | "nodev"
                    | "noexec"
                    | "sync"
                    | "dirsync"
                    | "discard"
                    | "errors=remount-ro"
                    | "x-systemd.device-bound"
                    | "x-systemd.rw-only"
            ) && !flag
                .strip_prefix("x-systemd.device-timeout=")
                .is_some_and(|value| {
                    !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'.')
                })
            {
                return Err("unsupported or unsafe fstab option");
            }
        }
        found = Some(flags);
    }
    found.ok_or("no matching UUID entry in /etc/fstab")
}

pub(crate) fn device(mount: &Mount) -> Result<(PathBuf, String), &'static str> {
    let link = Path::new("/dev/disk/by-uuid").join(&mount.uuid);
    let source = fs::canonicalize(&link).map_err(|_| "waiting for expected UUID device")?;
    let meta = fs::metadata(&source).map_err(|_| "device unavailable")?;
    if !source.starts_with("/dev") || !meta.file_type().is_block_device() {
        return Err("expected a local block device");
    }
    let dev = meta.rdev();
    let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
    if !matches!(
        linux::identify(&number, &mount.uuid),
        Ok(Identity::Verified)
    ) {
        return Err("device identity unavailable");
    }
    Ok((source, number))
}

fn safe_target(mount: &Mount, number: &str, reports: &[Report<'_>]) -> Result<(), &'static str> {
    let path = Path::new(&mount.path);
    if reports
        .iter()
        .any(|r| r.path != mount.path && path.starts_with(r.path) && r.state != State::Matched)
    {
        return Err("parent mount is not verified");
    }
    let table = linux::table().map_err(|_| "mount table unavailable")?;
    let entries = mountinfo::parse(&table).map_err(|_| "invalid mount table")?;
    if !matches!(mountinfo::lookup(&entries, &mount.path), Ok(None))
        || mountinfo::occupied(&entries, &mount.path, number)
    {
        return Err("device in use or target occupied");
    }
    let ancestors: Vec<_> = path.ancestors().collect();
    for parent in ancestors.into_iter().rev() {
        let meta = fs::symlink_metadata(parent).map_err(|_| "target directory unavailable")?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err("target and ancestors must be protected root-owned directories");
        }
    }
    if fs::read_dir(path)
        .map_err(|_| "cannot inspect target directory")?
        .next()
        .is_some()
    {
        return Err("target directory is not empty");
    }
    if linux::table().as_ref() != Ok(&table) {
        return Err("mount table changed before recovery");
    }
    Ok(())
}

fn tool(program: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .args(["--kill-after=2", "30", program]);
    cmd
}

fn signature(data: &[u8], mount: &Mount) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let fields = text.lines().filter_map(|line| line.split_once('='));
    let mut uuid = None;
    let mut filesystem = None;
    for (key, value) in fields {
        match key {
            "UUID" if uuid.is_none() => uuid = Some(value),
            "TYPE" if filesystem.is_none() => filesystem = Some(value),
            "UUID" | "TYPE" => return false,
            _ => {}
        }
    }
    uuid == Some(&mount.uuid) && filesystem == Some(&mount.filesystem)
}

pub(crate) fn probe(source: &Path, mount: &Mount) -> bool {
    tool("/usr/sbin/blkid")
        .args(["-p", "-o", "export", "-s", "UUID", "-s", "TYPE"])
        .arg(source)
        .output()
        .is_ok_and(|out| out.status.success() && signature(&out.stdout, mount))
}

// Host-owned release leaves propagation untouched. Never mount over old
// references even if the returning device has a different major:minor.
fn released(
    config: &Config,
    mount: &Mount,
    old: Option<&str>,
    dry: bool,
) -> Result<(), &'static str> {
    let table = linux::table().map_err(|_| "mount table unavailable")?;
    let entries = mountinfo::parse(&table).map_err(|_| "invalid mount table")?;
    if mount.recovery.check_namespaces && old.is_none() {
        return Err("previous device unknown, cannot verify other namespaces");
    }
    if let Some(device) = old
        && mountinfo::occupied(&entries, &mount.path, device)
    {
        return Err("previous device or submount still present");
    }
    if dry {
        return Ok(());
    }
    for group in config
        .services
        .iter()
        .filter(|s| s.resume_after_loss && s.mounts.contains(&mount.name))
    {
        crate::handoff::inactive(config, group).map_err(|_| "waiting for systemd group release")?;
    }
    let refs = crate::inspector::scan(
        config.use_inspector,
        &entries,
        old.into_iter(),
        mount.recovery.check_namespaces,
    )
    .map_err(|_| {
        if config.use_inspector {
            "inspector unavailable or scan failed, check socket and journal"
        } else {
            "process reference scan failed"
        }
    })?;
    refs.require_release()?;
    if linux::table().as_ref() != Ok(&table) {
        return Err("mount table changed during release checks");
    }
    Ok(())
}

fn recover(
    config: &Config,
    mount: &Mount,
    reports: &[Report<'_>],
    dry: bool,
    previous_device: Option<&str>,
    reserve: impl FnOnce() -> Result<(), &'static str>,
) -> Result<Outcome, &'static str> {
    if mount.recovery.wait_for_release {
        released(config, mount, previous_device, dry)?;
    }
    let (source, number) = device(mount)?;
    let fstab = fs::read_to_string("/etc/fstab").map_err(|_| "cannot read /etc/fstab")?;
    let flags = options(&fstab, mount)?;
    safe_target(mount, &number, reports)?;
    if dry {
        return Ok(Outcome::Blocked(
            "would probe UUID and filesystem before mounting",
        ));
    }
    check_orphans(&mount.recovery, dry)?;
    reserve()?;
    if !probe(&source, mount) {
        return Ok(Outcome::Attempted(
            "filesystem probe failed or identity mismatch, mount refused",
        ));
    }
    // From the first probe onward, even a failed recheck consumes a try.
    let Ok(fresh) = crate::snapshot(config) else {
        return Ok(Outcome::Attempted("inspection failed before mount"));
    };
    if mount.recovery.wait_for_release && released(config, mount, previous_device, false).is_err() {
        return Ok(Outcome::Attempted("host release changed, mount refused"));
    }
    if let Err(reason) = check_orphans(&mount.recovery, false) {
        return Ok(Outcome::Attempted(reason));
    }
    if crate::ownership::check(config).is_err() {
        return Ok(Outcome::Attempted(
            "cannot verify recovery ownership, mount refused",
        ));
    }
    if !device(mount).is_ok_and(|(path, id)| path == source && id == number)
        || fs::read_to_string("/etc/fstab").as_ref().ok() != Some(&fstab)
    {
        return Ok(Outcome::Attempted("device or fstab changed before mount"));
    }
    if let Err(reason) = safe_target(mount, &number, &fresh) {
        return Ok(Outcome::Attempted(reason));
    }
    let result = tool("/usr/bin/mount")
        .args([
            "--internal-only",
            "--read-write",
            "--types",
            &mount.filesystem,
            "--options",
            flags,
            "--source",
        ])
        .arg(source)
        .arg("--target")
        .arg(&mount.path)
        .output();
    Ok(Outcome::Attempted(
        if result.is_ok_and(|out| out.status.success()) {
            "mount command completed, verifying"
        } else {
            "mount command failed, verifying"
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Config {
        Config::parse(include_str!("../examples/recovery.toml")).unwrap()
    }

    #[test]
    fn only_one_reconnect_window_and_no_extension_for_signals() {
        let mut policy = Recovery {
            escalate_after_secs: Some(600),
            ..Recovery::default()
        };
        let mut saved = Saved {
            since: 100,
            previous_device: Some("8:1".into()),
            ..Saved::default()
        };
        assert!(!saved.can_wait(&policy, 110));
        policy.wait_for_reconnect = true;
        assert!(saved.can_wait(&policy, 699));
        assert!(!saved.can_wait(&policy, 700));
        saved.attempts = 1;
        assert!(!saved.can_wait(&policy, 110));
        saved.attempts = 0;
        saved.paused = true;
        assert!(!saved.can_wait(&policy, 110));
        saved.paused = false;
        saved.reconnect = Some(Reconnect::Waiting);
        let restart =
            |s: &Saved| serde_json::from_slice::<Saved>(&serde_json::to_vec(s).unwrap()).unwrap();
        saved = restart(&saved);
        assert_eq!(saved.mount_deadline(&policy), None);
        saved.reconnect = Some(Reconnect::Returned(2000));
        saved = restart(&saved);
        assert_eq!(saved.mount_deadline(&policy), Some(2600));
        assert_eq!(saved.since, 100);
        assert!(!saved.can_wait(&policy, 2001));
    }

    #[test]
    fn continuous_retry_caps_backoff_and_rechecks_even_after_restart() {
        let policy = Recovery {
            retry_until_success: true,
            max_attempts: 3,
            initial_delay_secs: 5,
            max_delay_secs: 60,
            ..Default::default()
        };
        let mut state = Incident::default();
        let mut now = Instant::now();
        for seconds in [5, 10, 60, 60, 60, 60] {
            let mut schedule = Schedule::default();
            assert_eq!(
                state.step(&policy, now, &mut schedule, || Outcome::Attempted("failed")),
                Some(("failed", Some(seconds)))
            );
            assert!(schedule.verify);
            assert_eq!(retry_delay(&policy, state.attempts), Some(seconds));
            assert!(state.attempts <= 3);
            now = state.next.unwrap();
            assert_eq!(
                state.step(
                    &policy,
                    now - Duration::from_secs(1),
                    &mut schedule,
                    || panic!()
                ),
                None
            );
        }
        assert_eq!(
            state.step(&policy, now, &mut Schedule::default(), || Outcome::Blocked(
                "unsafe"
            )),
            Some(("unsafe", None))
        );
    }

    #[test]
    fn expired_or_paused_incidents_can_only_retry_a_missing_mount() {
        let mut policy = Recovery {
            retry_until_success: true,
            escalate_after_secs: Some(600),
            ..Default::default()
        };
        let mut record = Saved {
            since: 100,
            ..Default::default()
        };
        assert!(!record.mount_only(&policy, State::Missing, 699));
        assert!(record.mount_only(&policy, State::Missing, 700));
        record.paused = true;
        assert!(record.mount_only(&policy, State::Missing, 110));
        for state in [
            State::DeviceMissing,
            State::WrongDevice,
            State::ReadOnly,
            State::Unknown,
        ] {
            assert!(!record.mount_only(&policy, state, 800));
        }
        policy.retry_until_success = false;
        assert!(!record.mount_only(&policy, State::Missing, 800));
    }

    #[test]
    fn bounded_exponential_delays_survive_wakeups_and_blocked_checks() {
        let policy = Recovery {
            enabled: true,
            max_attempts: 5,
            initial_delay_secs: 2,
            max_delay_secs: 7,
            ..Recovery::default()
        };
        let mut state = Incident::default();
        let mut now = Instant::now();
        for delay in [Some(2), Some(4), Some(7), Some(7), None] {
            let mut schedule = Schedule::default();
            let mut step =
                || state.step(&policy, now, &mut schedule, || Outcome::Blocked("absent"));
            assert_eq!(step(), Some(("absent", None)));
            assert_eq!(step(), None);
            assert!(!schedule.verify);
            assert_eq!(
                state.step(&policy, now, &mut schedule, || Outcome::Attempted("failed")),
                Some(("failed", delay))
            );
            assert!(schedule.verify);
            assert_eq!(schedule.retry_after, delay.map(Duration::from_secs));
            if let Some(deadline) = state.next {
                now = deadline;
                let mut pending = Schedule::default();
                assert_eq!(
                    state.step(
                        &policy,
                        now - Duration::from_secs(1),
                        &mut pending,
                        || panic!()
                    ),
                    None
                );
                assert_eq!(pending.retry_after, Some(Duration::from_secs(1)));
            }
        }
        assert_eq!(state.attempts, 5);
        assert_eq!(
            state.step(
                &policy,
                now + Duration::from_secs(3600),
                &mut Schedule::default(),
                || panic!()
            ),
            None
        );
    }

    #[test]
    fn only_verified_matches_reset_the_corresponding_budget() {
        let cfg = example();
        let mut ctl = Controller::default();
        let monitor = Monitor::new(None, None);
        for name in ["archive", "other"] {
            ctl.incidents.insert(
                name.into(),
                Incident {
                    attempts: 3,
                    ..Incident::default()
                },
            );
        }
        let entries = mountinfo::parse(b"1 0 0:1 / / rw - tmpfs tmpfs rw\n").unwrap();
        let mut report =
            crate::diagnostics::inspect(&cfg.mounts[0], &entries, |_, _| unreachable!());
        ctl.update(
            &cfg,
            &Err("unstable".into()),
            Phase::Inspect,
            false,
            &monitor,
            &crate::protection::Controller::default(),
        )
        .unwrap();
        for state in [
            State::Missing,
            State::ReadOnly,
            State::WrongDevice,
            State::DeviceMissing,
            State::WrongFilesystem,
            State::Unknown,
            State::IoError,
            State::IoTimeout,
        ] {
            report.state = state;
            ctl.verified(&cfg, std::slice::from_ref(&report), &monitor)
                .unwrap();
            assert_eq!(ctl.incidents["archive"].attempts, 3);
        }
        report.state = State::Matched;
        ctl.verified(&cfg, &[report], &monitor).unwrap();
        assert!(!ctl.incidents.contains_key("archive"));
        assert_eq!(ctl.incidents["other"].attempts, 3);
    }

    #[test]
    fn fstab_requires_one_matching_uuid_path_type_and_safe_flags() {
        let mut cfg = example();
        let m = &mut cfg.mounts[0];
        m.path = "/mnt/My Disk".into();
        let good = format!(
            "UUID={} /mnt/My\\040Disk ext4 defaults,nodev,noatime 0 0\n",
            m.uuid
        );
        assert_eq!(options(&good, m), Ok("defaults,nodev,noatime"));
        for invalid in [
            String::new(),
            good.repeat(2),
            good.replace("ext4", "xfs"),
            good.replace("UUID=", "PARTUUID="),
            good.replace("My", "Other"),
            good.replace("defaults", "ro"),
            good.replace("nodev", "bind"),
            good.replace("defaults", "remount"),
            good.replace("defaults", "noauto"),
            good.replace("nodev", "x-systemd.automount"),
            format!("{good}/dev/other /mnt/My\\040Disk ext4 defaults 0 0"),
        ] {
            assert!(options(&invalid, m).is_err(), "{invalid}");
        }
    }

    #[test]
    fn probe_requires_complete_unambiguous_identity() {
        let cfg = example();
        let m = &cfg.mounts[0];
        let good = format!("DEVNAME=/dev/test\nUUID={}\nTYPE=ext4\n", m.uuid);
        assert!(signature(good.as_bytes(), m));
        for invalid in [
            good.replace("ext4", "xfs"),
            good.replace("UUID", "PARTUUID"),
            good.repeat(2),
            good.replace("abcd", "ffff"),
            String::new(),
        ] {
            assert!(!signature(invalid.as_bytes(), m));
        }
    }

    #[test]
    fn rejects_hidden_submounts_and_devices_already_used_elsewhere() {
        let entries = mountinfo::parse(
            b"1 0 0:1 / / rw - tmpfs tmpfs rw\n2 1 8:4 / /data/files rw - ext4 /dev/test rw\n",
        )
        .unwrap();
        assert!(mountinfo::occupied(&entries, "/data", "8:5"));
        assert!(mountinfo::occupied(&entries, "/other", "8:4"));
        assert!(!mountinfo::occupied(&entries, "/dat", "8:5"));
    }
}
