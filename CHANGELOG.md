# Changelog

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
