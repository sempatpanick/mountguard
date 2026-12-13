use serde_json::{Value, json};
use std::process::{Command, Output};

const SAMPLE: &str = "examples/mountguard.toml";

fn run(args: &[&str], code: i32) -> Output {
    let result = Command::new(env!("CARGO_BIN_EXE_mountguard"))
        .env_remove("MOUNTGUARD_DISCORD_WEBHOOK_FILE")
        .args(args)
        .output()
        .expect("launch binary");
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    result
}

#[test]
fn init_prints_the_documented_example() {
    assert_eq!(
        run(&["init"], 0).stdout,
        include_bytes!("../examples/mountguard.toml")
    );
}

#[test]
fn config_validation_is_portable() {
    let output = run(&["config", "validate", "-c", SAMPLE, "--json"], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"valid":true,"mounts":1})
    );
}

#[test]
fn watch_rejects_zero_interval_or_count() {
    for flag in ["--interval", "--count"] {
        let output = run(&["watch", flag, "0", "-c", SAMPLE], 2);
        assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn watch_emits_one_json_line_for_two_identical_checks() {
    let output = run(
        &[
            "watch",
            "--count",
            "2",
            "--interval",
            "1",
            "--json",
            "-c",
            "tests/fixtures/missing.toml",
        ],
        1,
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["mounts"][0]["state"], "missing");
}

#[test]
fn configuration_errors_are_distinct_from_mount_issues() {
    let output = run(&["--json", "-c", "tests/fixtures/invalid.toml", "check"], 2);
    let error = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert!(error["error"].as_str().unwrap().contains("filesystem"));
    let output = run(&["status", "-c", "tests/fixtures/does-not-exist.toml"], 2);
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("does-not-exist.toml"));
}

#[cfg(target_os = "linux")]
#[test]
fn live_check_reports_missing_without_touching_the_directory() {
    let args = ["-c", "tests/fixtures/missing.toml"];
    for command in ["status", "check", "doctor"] {
        let output = run(&[args[0], args[1], command, "--json"], 1);
        let report = serde_json::from_slice::<Value>(&output.stdout).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["mounts"][0]["state"], "missing");
        assert!(report["mounts"][0]["device"].is_null());
    }
    let output = run(&["doctor", args[0], args[1]], 1);
    assert!(String::from_utf8_lossy(&output.stdout).contains("expected  ext4"));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unsupported_platform_never_reports_a_match() {
    let output = run(&["status", "-c", SAMPLE], 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("require Linux"));
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_webhook_keeps_watching_and_writes_private_history() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("mountguard-cli-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let secret = dir.join("webhook");
    fs::write(&secret, "https://example.invalid/private-token").unwrap();
    let output = run(
        &[
            "watch",
            "--count",
            "1",
            "--json",
            "-c",
            "tests/fixtures/missing.toml",
            "--history-dir",
            dir.to_str().unwrap(),
            "--discord-webhook-file",
            secret.to_str().unwrap(),
        ],
        1,
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Discord disabled") && !stderr.contains("private-token"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    let log = dir.join("events.jsonl");
    assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o077, 0);
    let history = fs::read_to_string(&log).unwrap();
    assert!(!history.contains("private-token"));
    let events: Vec<Value> = history
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "started");
    assert_eq!(events[1]["state"], "missing");
    fs::remove_file(log).unwrap();
    fs::remove_file(secret).unwrap();
    fs::remove_dir(dir).unwrap();
}
