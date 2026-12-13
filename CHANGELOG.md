# Changelog

## 0.5.0 — 2026-12-13

- Added opt-in recovery for missing local ext4 and XFS mounts. The default watcher remains observation-only.
- Check the target directory, fstab, device identity and filesystem signature before mounting, then verify the result independently.
- Added per-mount retry budgets, capped exponential backoff, dry runs, history and Discord events.
- Added an optional systemd recovery unit and disposable filesystem integration tests.

## 0.4.0 — 2026-12-13

- Added local Docker and systemd dependency discovery across configured mount paths and an optional systemd inventory timer.
- Included affected workloads in diagnostics, history and Discord alerts. Existing configurations remain observation-only.
- Added dry runs and explicitly authorized service stops and starts with multi-mount checks and per-process tracking.

## 0.3.0 — 2026-12-13

- Added optional Discord alerts for startup, mount failures, inspection gaps and recovery with observed downtime.
- Recorded per-mount state transitions in rotating JSON Lines files. The packaged systemd service keeps history on the host and starts with Discord disabled.
- Added a private webhook setup command for the packaged service. Existing TOML files continue to work.

## 0.2.0 — 2026-12-13

- Added foreground monitoring with `watch`, configurable polling and newline-delimited JSON output.
- Recheck mounts when Linux reports mount table or filesystem UUID link changes.
- Included a systemd service for unprivileged monitoring at boot and logging changes to the journal.

## 0.1.0 — 2026-12-13

- Added one-shot Linux diagnostics for local ext4 and XFS filesystems.
- Added TOML example generation and offline validation.
- Added exact-path, UUID mapping, device presence and read-only checks.
- Added human-readable diagnostics, JSON reports and exit codes for scripts.
- Added Windows and Linux tests and Linux x86-64 and ARM64 archive workflows.
