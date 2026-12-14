use serde_json::{Value, json};
use std::process::{Command, Output};

const SAMPLE: &str = "examples/mountguard.toml";

#[cfg(target_os = "linux")]
#[test]
fn automatic_drain_requires_all_live_controls() {
    for missing in ["--recover", "--manage-services", "--state-dir"] {
        let mut args = vec!["watch", "--auto-drain", "term"];
        for flag in ["--recover", "--manage-services", "--state-dir"] {
            if flag != missing {
                args.push(flag);
                if flag == "--state-dir" {
                    args.push("/nonexistent");
                }
            }
        }
        let output = run(&args, 2);
        assert!(String::from_utf8_lossy(&output.stderr).contains(missing));
    }
    run(&["watch", "--auto-drain", "force", "--dry-run"], 2);
}

#[cfg(target_os = "linux")]
#[test]
fn manual_drain_has_no_implicit_authority() {
    let id = "f".repeat(64);
    let args = ["-c", SAMPLE, "drain", "--container", &id, "--json"];
    let output = run(&[&args[..], &["--check"]].concat(), 2);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"], "container is not allowlisted");
    run(
        &[&args[..], &["--force", "--state-dir", "/nonexistent"]].concat(),
        2,
    );
    run(&[&args[..], &["--apply", "--check"]].concat(), 2);
}

fn run(args: &[&str], code: i32) -> Output {
    let result = Command::new(env!("CARGO_BIN_EXE_mountguard"))
        .env_remove("MOUNTGUARD_DISCORD_WEBHOOK_FILE")
        .env_remove("MOUNTGUARD_INVENTORY")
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
fn trial_generator_requires_an_explicit_nonempty_list() {
    run(&["trial-generator", "-c", SAMPLE], 2);
    let path = std::env::temp_dir().join(format!("mg-trial-{}.toml", std::process::id()));
    let args = ["trial-generator", "-c", path.to_str().unwrap()];
    let policy = |units: &str| {
        format!(
            "conflict_units = [{units}]\n{}",
            include_str!("fixtures/missing.toml")
        )
    };
    let mut file = std::fs::File::create_new(&path).unwrap();
    use std::io::Write;
    file.write_all(policy("'old.timer','old.service'").as_bytes())
        .unwrap();
    drop(file);
    let output = String::from_utf8(run(&args, 0).stdout).unwrap();
    assert!(output.starts_with("#!/bin/sh\n"));
    assert!(output.contains("/run/systemd/system-generators/mountguard-trial"));
    assert_eq!(output.matches("ln -s /dev/null").count(), 2);
    for unit in ["old.timer", "old.service"] {
        assert!(output.contains(&format!("\"$2/{unit}\"")));
    }
    run(&[args[0], args[1], args[2], "--json"], 2);
    std::fs::write(&path, policy("'$(cmd).service'")).unwrap();
    assert!(run(&args, 2).stdout.is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn migration_policy_and_audit_arguments() {
    let policy = "examples/migration.toml";
    let out = run(&["config", "validate", "-c", policy, "--json"], 0);
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["managed"], 1);
    run(&["audit", "--recover", "-c", policy], 2);
    #[cfg(target_os = "linux")]
    {
        run(&["audit", "-c", policy, "--conflict-unit", "*.timer"], 2);
        let out = run(&["audit", "-c", "tests/fixtures/missing.toml", "--json"], 1);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["result"], "blocked");
        assert_eq!(report["mounts"][0]["state"], "missing");
        let refs = &report["references"];
        assert!(refs["items"].is_array());
        for field in ["total", "detached_total", "permission_denied", "incomplete"] {
            assert!(refs[field].is_u64());
        }
    }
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

#[test]
fn service_management_requires_explicit_configuration_and_flags() {
    let sample = "examples/services.toml";
    let output = run(&["config", "validate", "-c", sample, "--json"], 0);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["managed"], 0);
    assert_eq!(result["services"], 2);
    run(
        &[
            "watch",
            "-c",
            sample,
            "--dry-run",
            "--manage-services",
            "--count",
            "1",
        ],
        2,
    );
    #[cfg(target_os = "linux")]
    run(
        &["watch", "-c", sample, "--manage-services", "--count", "1"],
        2,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn inventory_only_adds_labels_and_dry_run_only_previews_explicit_targets() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("mountguard-plan-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = dir.join("mounts.toml");
    let inventory = dir.join("dependencies.json");
    let input = format!(
        "{}\n{}",
        include_str!("fixtures/missing.toml"),
        r#"
[[services]]
backend = "docker"
name = "example"
mounts = ["absent"]
manage = true
"#
    );
    fs::write(&config, input).unwrap();
    fs::write(
        &inventory,
        r#"{"mounts":{"/mountguard-test-2a3742c1/missing":["docker:other","docker:example"]}}"#,
    )
    .unwrap();
    let mut args = vec![
        "watch",
        "-c",
        config.to_str().unwrap(),
        "--inventory",
        inventory.to_str().unwrap(),
        "--count",
        "1",
        "--json",
    ];
    let observation = run(&args, 1);
    assert!(observation.stderr.is_empty());
    let snapshot: Value = serde_json::from_slice(&observation.stdout).unwrap();
    assert_eq!(
        snapshot["mounts"][0]["services"],
        json!(["docker:example", "docker:other"])
    );
    args.push("--dry-run");
    let preview = run(&args, 1);
    assert_eq!(preview.stdout, observation.stdout);
    let message = String::from_utf8(preview.stderr).unwrap();
    assert!(message.contains("docker:example: would stop") && !message.contains("docker:other"));
    fs::remove_file(&inventory).unwrap();
    let degraded = run(&args, 1);
    assert!(String::from_utf8_lossy(&degraded.stderr).contains("keeping previous inventory"));
    fs::remove_file(config).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn recovery_needs_a_policy_and_an_explicit_live_flag() {
    let sample = "examples/recovery.toml";
    let validation = run(&["-c", sample, "config", "validate", "--json"], 0);
    let data: Value = serde_json::from_slice(&validation.stdout).unwrap();
    assert_eq!(data["recoverable"], 1);
    let both = run(
        &[
            "-c",
            sample,
            "watch",
            "--dry-run",
            "--recover",
            "--count",
            "1",
        ],
        2,
    );
    assert!(String::from_utf8_lossy(&both.stderr).contains("--dry-run"));
    #[cfg(target_os = "linux")]
    {
        let disabled = run(&["-c", SAMPLE, "watch", "--recover", "--count", "1"], 2);
        assert!(
            String::from_utf8_lossy(&disabled.stderr).contains("enabled mount recovery policy")
        );
    }
}

#[test]
fn advanced_recovery_is_opt_in_and_dedicated_to_known_groups() {
    let sample = "examples/workloads.toml";
    let args = ["config", "validate", "-c", sample, "--json"];
    let data: Value = serde_json::from_slice(&run(&args, 0).stdout).unwrap();
    assert_eq!(data["managed"], 1);
    for bad in ["--cleanup-stale", "--state-dir=/tmp/state"] {
        run(
            &["watch", "-c", sample, "--dry-run", bad, "--count", "1"],
            2,
        );
    }
    #[cfg(target_os = "linux")]
    {
        run(
            &[
                "watch",
                "-c",
                "examples/recovery.toml",
                "--recover",
                "--cleanup-stale",
                "--count",
                "1",
            ],
            2,
        );
        let health = run(&["health", "-c", sample, "--json"], 1);
        let doc: Value = serde_json::from_slice(&health.stdout).unwrap();
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["services"].as_array().unwrap().len(), 2);
    }
}
