use crate::{diagnostics::State, discord::Discord, watch::Sample};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Kind<'a> {
    Started,
    InspectionFailed,
    InspectionResumed,
    #[cfg(target_os = "linux")]
    Recovery {
        name: &'a str,
        path: &'a str,
        action: &'a str,
        attempt: u32,
        limit: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_seconds: Option<u64>,
    },
    #[cfg(target_os = "linux")]
    Service {
        target: &'a str,
        action: &'a str,
    },
    Mount {
        name: &'a str,
        path: &'a str,
        state: State,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        services: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        downtime_seconds: Option<u64>,
    },
}

#[derive(Serialize)]
pub struct Event<'a> {
    pub timestamp: u64,
    #[serde(flatten)]
    pub kind: Kind<'a>,
}

#[derive(Default)]
pub struct Tracker {
    started: bool,
    inspection_failed: bool,
    // Preserve the start of an incident through changing symptoms and gaps.
    mounts: HashMap<String, (State, Instant)>,
}

impl Tracker {
    fn transitions<'a>(&mut self, sample: &Sample<'a>, now: Instant) -> Vec<Kind<'a>> {
        let mut changes = Vec::new();
        if !self.started {
            self.started = true;
            changes.push(Kind::Started);
        }
        let Ok(reports) = sample else {
            if !self.inspection_failed {
                changes.push(Kind::InspectionFailed);
            }
            self.inspection_failed = true;
            return changes;
        };
        if self.inspection_failed {
            self.inspection_failed = false;
            changes.push(Kind::InspectionResumed);
        }
        for r in reports {
            let previous = self.mounts.get(r.name).copied();
            if previous.is_some_and(|(state, _)| state == r.state) {
                continue;
            }
            let since = match previous {
                Some((state, time)) if state != State::Matched => Some(time),
                _ => None,
            };
            self.mounts
                .insert(r.name.into(), (r.state, since.unwrap_or(now)));
            changes.push(Kind::Mount {
                name: r.name,
                path: r.path,
                state: r.state,
                services: r.services.clone(),
                downtime_seconds: since
                    .filter(|_| r.state == State::Matched)
                    .map(|start| now.duration_since(start).as_secs()),
            });
        }
        changes
    }
}

pub struct Monitor<'a> {
    history: Option<&'a Path>,
    discord: Option<Discord>,
}

impl<'a> Monitor<'a> {
    pub fn new(history: Option<&'a Path>, webhook: Option<&Path>) -> Self {
        let discord = webhook.and_then(|path| match Discord::start(path) {
            Ok(worker) => Some(worker),
            Err(e) => {
                eprintln!("mountguard: Discord disabled: {e}");
                None
            }
        });
        Self { history, discord }
    }

    pub fn observe(&self, tracker: &mut Tracker, sample: &Sample<'_>) {
        if self.history.is_none() && self.discord.is_none() {
            return;
        }
        for kind in tracker.transitions(sample, Instant::now()) {
            self.record(kind);
        }
    }

    pub fn record(&self, kind: Kind<'_>) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let event = Event { timestamp, kind };
        if let Some(dir) = self.history
            && let Err(e) = append(dir, &event)
        {
            eprintln!("mountguard: cannot write event history: {e}");
        }
        if let Some(discord) = &self.discord {
            discord.notify(&event);
        }
    }
}

// One writer per private state directory. Bound usage even on flapping mounts.
const MAX_BYTES: u64 = 1024 * 1024;

fn append(dir: &Path, event: &Event<'_>) -> io::Result<()> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    let path = dir.join("events.jsonl");
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.len() + line.len() as u64 > MAX_BYTES
    {
        fs::rename(&path, dir.join("events.jsonl.1"))?;
    }
    let mut options = OpenOptions::new();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
        .create(true)
        .append(true)
        .open(path)?
        .write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Report;
    use std::time::Duration;

    fn report(name: &'static str, state: State) -> Report<'static> {
        Report {
            name,
            path: "/srv",
            expected_uuid: "private",
            expected_filesystem: "ext4",
            filesystem: None,
            device: None,
            mount_id: None,
            read_only: None,
            state,
            detail: "sensitive".into(),
            services: Vec::new(),
        }
    }

    #[test]
    fn repeated_io_failures_share_one_incident_until_a_verified_read() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let mut sample = Ok(vec![report("disk", State::Matched)]);
        tracker.transitions(&sample, start);
        for i in 0..10_000 {
            let now = start + Duration::from_secs(i * 5);
            for state in [State::IoTimeout, State::IoError, State::Missing] {
                sample.as_mut().unwrap()[0].state = state;
                assert_eq!(tracker.transitions(&sample, now).len(), 1);
                assert!(tracker.transitions(&sample, now).is_empty());
            }
            sample.as_mut().unwrap()[0].state = State::Matched;
            let ended = tracker.transitions(&sample, now + Duration::from_secs(4));
            assert!(matches!(
                ended.as_slice(),
                [Kind::Mount {
                    downtime_seconds: Some(4),
                    ..
                }]
            ));
            assert_eq!(tracker.mounts.len(), 1);
        }
    }

    #[test]
    fn tracks_independent_incidents_across_inspection_gaps() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let sample = Ok(vec![
            report("a", State::DeviceMissing),
            report("b", State::Matched),
        ]);
        let initial = tracker.transitions(&sample, start);
        assert_eq!(initial.len(), 3);
        assert_eq!(initial[0], Kind::Started);
        assert!(tracker.transitions(&sample, start).is_empty());
        assert_eq!(
            tracker.transitions(&Err("failed".into()), start),
            [Kind::InspectionFailed]
        );
        assert!(
            tracker
                .transitions(&Err("different error".into()), start)
                .is_empty()
        );
        let partial = Ok(vec![
            report("a", State::Missing),
            report("b", State::Matched),
        ]);
        let results = tracker.transitions(&partial, start + Duration::from_secs(6));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], Kind::InspectionResumed);
        let recovered = Ok(vec![
            report("a", State::Matched),
            report("b", State::Matched),
        ]);
        assert_eq!(
            tracker.transitions(&recovered, start + Duration::from_secs(32)),
            [Kind::Mount {
                name: "a",
                path: "/srv",
                state: State::Matched,
                services: Vec::new(),
                downtime_seconds: Some(32)
            }]
        );
    }

    #[test]
    fn records_only_transitions_and_rotates_even_if_webhook_is_missing() {
        let dir = std::env::temp_dir().join(format!("mountguard-history-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("events.jsonl");
        fs::File::create(&path).unwrap().set_len(MAX_BYTES).unwrap();
        let monitor = Monitor::new(Some(&dir), Some(&dir.join("missing")));
        let mut tracker = Tracker::default();
        let mut sample = Ok(vec![report("ssd", State::ReadOnly)]);
        monitor.observe(&mut tracker, &sample);
        sample.as_mut().unwrap()[0].detail.push('!');
        monitor.observe(&mut tracker, &sample);
        let log = fs::read_to_string(&path).unwrap();
        assert_eq!(log.lines().count(), 2);
        assert!(!log.contains("sensitive") && !log.contains("private"));
        let record: serde_json::Value = serde_json::from_str(log.lines().nth(1).unwrap()).unwrap();
        assert_eq!(record["state"], "read_only");
        assert!(record["timestamp"].is_u64());
        let rotated = dir.join("events.jsonl.1");
        assert_eq!(fs::metadata(&rotated).unwrap().len(), MAX_BYTES);
        fs::remove_file(path).unwrap();
        fs::remove_file(rotated).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
