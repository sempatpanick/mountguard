use crate::{
    diagnostics::State,
    events::{Event, Kind},
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{SyncSender, sync_channel},
    thread::{self, JoinHandle},
};

pub struct Discord {
    queue: Option<SyncSender<String>>,
    worker: Option<JoinHandle<()>>,
}

impl Discord {
    pub fn start(path: &Path) -> Result<Self, &'static str> {
        let file = fs::read_to_string(path).map_err(|_| "cannot read webhook file")?;
        let url = webhook(file.trim())?.to_owned();
        let (queue, receiver) = sync_channel::<String>(64);
        let worker = thread::Builder::new()
            .name("discord".into())
            .spawn(move || {
                for message in receiver {
                    if let Err(error) = send(&url, &message) {
                        eprintln!("mountguard: Discord delivery failed: {error}");
                    }
                }
            })
            .map_err(|_| "cannot start delivery worker")?;
        Ok(Self {
            queue: Some(queue),
            worker: Some(worker),
        })
    }

    pub fn notify(&self, event: &Event<'_>) {
        if let Some(message) = payload(event)
            && let Some(queue) = &self.queue
            && queue.try_send(message).is_err()
        {
            eprintln!("mountguard: Discord queue unavailable or full, alert dropped");
        }
    }
}

impl Drop for Discord {
    fn drop(&mut self) {
        // Drain queued alerts when a bounded watch completes normally.
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn webhook(url: &str) -> Result<&str, &'static str> {
    const ERROR: &str = "expected a Discord HTTPS webhook for a text channel";
    let (id, token) = url
        .strip_prefix("https://discord.com/api/webhooks/")
        .and_then(|s| s.split_once('/'))
        .ok_or(ERROR)?;
    if id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || matches!(token, "." | "..")
    {
        return Err(ERROR);
    }
    Ok(url)
}

fn payload(event: &Event<'_>) -> Option<String> {
    const RED: u32 = 0xe74c3c;
    const AMBER: u32 = 0xf39c12;
    const GREEN: u32 = 0x2ecc71;
    const BLUE: u32 = 0x3498db;

    let (title, color, mut description) = match &event.kind {
        Kind::Started => (
            "Monitoring started",
            BLUE,
            "Watching for mount changes.".into(),
        ),
        Kind::InspectionFailed => (
            "Inspection failed",
            AMBER,
            "Mount status is unavailable. Checks will continue.".into(),
        ),
        Kind::InspectionResumed => (
            "Inspection resumed",
            BLUE,
            "Mount metadata is available again.".into(),
        ),
        #[cfg(target_os = "linux")]
        Kind::Recovery {
            name,
            path,
            action,
            attempt,
            limit,
            retry_seconds,
        } => {
            let mut body = format!(
                "**{}** · `{}`\n{action} ({attempt}/{limit})",
                label(name),
                label(path)
            );
            if let Some(delay) = retry_seconds {
                body.push_str(&format!(
                    "\nNext attempt in at least {delay}s if still missing."
                ));
            }
            (
                "Storage recovery",
                if action.contains("exhausted") || action.contains("inspect manually") {
                    RED
                } else {
                    AMBER
                },
                body,
            )
        }
        #[cfg(target_os = "linux")]
        Kind::Service { target, action } => (
            "Service protection",
            if action.contains("failed") { RED } else { BLUE },
            format!("{} · {action}", label(target)),
        ),
        Kind::Mount {
            name,
            path,
            state,
            services,
            downtime_seconds,
        } => {
            let (title, color) = match state {
                State::Matched if downtime_seconds.is_none() => return None,
                State::Matched => ("Mount recovered", GREEN),
                State::Missing => ("Mount missing", RED),
                State::DeviceMissing => ("Block device missing", RED),
                State::IoError => ("Disk read probe failed", RED),
                State::IoTimeout => ("Disk read probe timed out", RED),
                State::WrongFilesystem => ("Filesystem mismatch", RED),
                State::WrongDevice => ("UUID points to a different device", RED),
                State::ReadOnly => ("Filesystem is read-only", AMBER),
                State::Unknown => ("Mount identity unverified", AMBER),
            };
            let mut body = format!("**{}** · `{}`", label(name), label(path));
            if !services.is_empty() {
                body.push_str(&format!("\nDependencies ({})", services.len()));
                for (idx, service) in services.iter().enumerate() {
                    if body.len() + service.len() > 3850 {
                        body.push_str(&format!("\n… and {} more", services.len() - idx));
                        break;
                    }
                    body.push_str(&format!("\n`{}`", label(service)));
                }
            }
            if let Some(seconds) = downtime_seconds {
                body.push_str(&format!(
                    "\nObserved downtime: {}h {}m {}s",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                ));
            }
            (title, color, body)
        }
    };
    description.push_str(&format!("\n<t:{}:F>", event.timestamp));
    Some(
        json!({
            "username": "MountGuard",
            "allowed_mentions": {"parse": []},
            "embeds": [{"title": title, "description": description, "color": color}]
        })
        .to_string(),
    )
}

fn label(value: &str) -> String {
    value
        .chars()
        .take(512)
        .collect::<String>()
        .replace('`', "'")
}

// Both the URL and JSON travel over stdin. Never log curl diagnostics or the
// response body, which can include sensitive data. Do not follow redirects.
fn request(url: &str, message: &str) -> String {
    let escaped = message.replace('\\', "\\\\").replace('"', "\\\"");
    format!("url = \"{url}?wait=true\"\ndata-raw = \"{escaped}\"\n")
}

fn send(url: &str, message: &str) -> Result<(), String> {
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--connect-timeout",
            "4",
            "--max-time",
            "8",
            "--retry",
            "2",
            "--retry-max-time",
            "20",
            "--retry-connrefused",
            "--header",
            "Content-Type: application/json",
            "--write-out",
            "%{stderr}%{http_code}",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        // Let curl stream the response to a discarded stdout. A named
        // /dev/null output can fail when curl truncates it before a retry.
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "cannot start /usr/bin/curl")?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(request(url, message).as_bytes());
    let output = child.wait_with_output().map_err(|_| "curl failed")?;
    if written.is_err() || !output.status.success() {
        return Err("transport error, check DNS, connectivity and TLS".into());
    }
    let status = std::str::from_utf8(&output.stderr)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_other_hosts_and_config_injection_without_echoing_secrets() {
        let url = "https://discord.com/api/webhooks/123/fake_A-1";
        assert_eq!(webhook(url), Ok(url));
        for bad in [
            url.replace("https:", "http:"),
            url.replace(".com", ".com.example"),
            url.replace("123", ""),
            url.replace("123", "abc"),
            format!("{url}\nurl = \"https://example.org\""),
            format!("{url}?wait=false"),
            format!("{url}/nested"),
            url.replace("fake_A-1", ""),
        ] {
            assert!(!webhook(&bad).unwrap_err().contains("fake"));
        }
        let body = json!({"field": "quotes \" and \\\nnewlines"}).to_string();
        let config = request(url, &body);
        assert_eq!(config.lines().count(), 2);
        assert!(config.contains("?wait=true"));
        let quoted = config
            .lines()
            .nth(1)
            .unwrap()
            .strip_prefix("data-raw = ")
            .unwrap();
        assert_eq!(serde_json::from_str::<String>(quoted).unwrap(), body);
    }

    #[test]
    fn initial_health_is_quiet_and_recovery_has_duration() {
        let render = |state, downtime_seconds| {
            payload(&Event {
                timestamp: 1234567890,
                kind: Kind::Mount {
                    name: "ssd",
                    path: "/srv",
                    state,
                    services: vec!["docker:example".into()],
                    downtime_seconds,
                },
            })
        };
        assert_eq!(render(State::Matched, None), None);
        for state in [
            State::Missing,
            State::WrongFilesystem,
            State::WrongDevice,
            State::ReadOnly,
            State::DeviceMissing,
            State::IoError,
            State::IoTimeout,
            State::Unknown,
        ] {
            let message = render(state, None).unwrap();
            let data: serde_json::Value = serde_json::from_str(&message).unwrap();
            assert_eq!(data["allowed_mentions"]["parse"], json!([]));
            assert!(message.contains("/srv") && message.contains("<t:1234567890:F>"));
            assert!(message.contains("docker:example"));
            assert!(!message.contains("recovered"));
        }
        let message = render(State::Matched, Some(3662)).unwrap();
        assert!(message.contains("recovered") && message.contains("1h 1m 2s"));
    }
}
