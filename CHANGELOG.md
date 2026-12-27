# Changelog

## 1.4.2 — 2026-12-27

- Add opt-in [continuous remount retries](docs/docker-drain.md#continuous-remount-retries) for persistent Docker recovery. With `retry_until_success` enabled, repeated disconnects trigger a cooldown and failed mount attempts continue at the maximum delay. Expired incidents can retry only after the host releases the mount.
- Recognize a systemd stop timeout ending in SIGKILL for an allowlisted `docker.service`. Check the stop and exit timestamps against the observed activation and require full release before remounting.
- Include a [dedicated /srv host example](examples/srv-recovery/) that retries workload startup after verified storage recovery and checks for previously running containers left interrupted by a Docker restart.

## 1.4.1 — 2026-12-22

- Keep the last verified Docker inventory when a disk drops out during enrollment. Replace it only after successful capture, or retire it after a fresh healthy storage check. Revalidate the saved membership and remaining processes before cleanup.
- Add `allow_loss_exit_one` for named application services that exit with status 1 during a storage outage. The default failure policy is unchanged.

## 1.4.0 — 2026-12-22

- Add opt-in `follow_workloads` for dedicated Docker hosts. The watcher can enroll recreated containers and updated systemd service membership on healthy storage, then reuse the verified inventory during a same-boot outage.
- Check the live inventory in `audit` and `health`. Keep fixed membership as the default and reject changes to required Docker units, sockets and mounts.

## 1.3.1 — 2026-12-14

- Wait up to 120 seconds for systemd to restart a workload group after storage loss. This prevents premature failure reports when large Docker installations take more than 30 seconds to start.
- Report the command and elapsed limit on a client timeout. Other service commands keep their 30-second limit.
- Test a 62-second group start on disposable ext4 storage and verify a single successful restart.

## 1.3.0 — 2026-12-14

- Add [`wait_for_reconnect`](docs/docker-drain.md#waiting-for-ssd-power-to-return) for persistent Docker recovery. After verified workload shutdown, the watcher can wait for an absent SSD across same-boot watcher restarts.
- Give filesystem recovery one new deadline when the UUID device returns. Keep the original deadline for signaling processes, the mount attempt limit and the disconnect breaker.
- Test delayed return, overlay release and workload recovery on disposable ext4 storage with 49 container IDs.

## 1.2.0 — 2026-12-14

- Add an optional [persistent Docker recovery policy](docs/docker-drain.md#restart-during-a-storage-outage) and systemd drop-in. The controller can start with missing storage and revalidate same-boot identities before resuming cleanup.
- Track controller-requested starts, verify new shims and private init processes after an interrupted start, and rearm on the next healthy container inventory.
- Pause remounts and managed starts after three distinct losses within ten minutes on an automatic drain volume. The pause survives watcher restarts.
- Exercise a 49-ID interruption, PID reuse, a changed boot, restart during signal escalation, rearming and repeated loss on disposable storage.

## 1.1.0 — 2026-12-14

- Add opt-in cleanup for allowlisted Docker rootfs overlays left on a disconnected volume. Verify the returning disk and systemd handoff before ordinary unmounts, then verify release across namespaces before recovery.
- Check open references to selected OverlayFS devices. Support narrowly scoped failed service states and a second verified handoff if storage disappears during a workload start.

## 1.0.0 — 2026-12-14

- Enable optional Linux disk checks per volume with [`io_timeout_secs`](docs/configuration.md#disk-io-health). A supervised process reads and verifies a 4 KiB marker with direct I/O. Existing configurations continue to check metadata only.
- Report `io_error` and `io_timeout` in diagnostics, watch history and Discord. Block workload starts until the configured read succeeds. A failed probe alone cannot initiate recovery or authorize termination.
- Add ext4 and XFS recovery cycles, a suspended device test, an interrupted runtime fixture, Docker data checks across remounts and a [USB acceptance procedure](CONTRIBUTING.md#recovery-and-stability-tests).

## 0.13.0 — 2026-12-14

- Add opt-in unattended Docker cleanup for one configured volume and a resumable systemd group. The watcher requires matching `auto_drain` and `--auto-drain` settings, full container IDs and persistent recovery state.
- Pin healthy init and shim identities in memory. Check device loss, runtime shutdown, ownership and remaining processes before signaling. Only `force` can escalate after a ten-second grace period per process.
- Check the complete healthy allowlist during `audit`. Preserve manual drain and existing watcher defaults. Read the [risks and rollout procedure](docs/docker-drain.md) before enabling this option.

## 0.12.0 — 2026-12-14

- Add an operator-only Linux `drain` command for explicitly listed Docker containers. Verify healthy scope, mount and shim evidence before recording it in a protected directory.
- Require the same boot, systemd activations, missing device, inactive runtime, exclusive control and matching process identities before signaling through pidfds. Force requires a separate flag and a grace period.
- Keep the watcher and inspector free of direct task signaling. Existing policies retain their serialized checkpoint keys. See [manual drain](docs/docker-drain.md) before enabling this option.

## 0.11.0 — 2026-12-14

- Add opt-in `check_namespaces` to inspect other processes' visible mounts and references before recovering storage. Refuse an unknown previous device with this option. Report private usage separately in audits.
- Add `resume_services` for verified services that depend on a group mount. Include them in the verified restart request only after a witnessed loss and clean release.
- Check inactive service jobs, PIDs and cgroups, repeat orphan checks before mounting and flag service stop policies that may leave children behind.
- Ship optional systemd examples for preserving activation history and gracefully stopping a dedicated worker. Exercise private mounts, a Docker bind, a dependent service and rollback on disposable storage. Use matching controller and inspector builds.

## 0.10.0 — 2026-12-14

- Support supervised handoffs on hosts with a non-executable `/run`. A volatile systemd generator link points to a reviewed executable on separate storage. Removing the link and reloading restores the original definitions.
- Add read-only `trial-generator --check` and include placement checks in audits with configured conflict units. Reject unsafe paths, incompatible mount flags, broken links and scripts that differ from the proposed policy.
- Distinguish inspector version mismatches from namespace mismatches. A failed reference scan retains earlier audit findings, returns exit 2 and reports unavailable counts as JSON `null`.
- Exercise generator placement, rollback, tampering and inspection failures on disposable Linux runners. Upgrade both the controller and inspector together and regenerate any trial script.

## 0.9.0 — 2026-12-14

- Preserve an observed active systemd group through ordered teardown when the exact required mount has a pending stop job. A restart still requires verified loss, release, matching activation and healthy storage.
- Add `allow_failed_stops` for individually reviewed services whose main command exited cleanly and whose failed cleanup left no reported processes, control group or job. The default continues to block failed members.
- Add `trial-generator` to print runtime-only systemd masks for declared conflict units. Supervised trials can leave the previous owner's boot files intact.
- Exercise delayed teardown, failed cleanup, automatic ext4 recovery, workload restoration and rollback on disposable x86-64 and ARM64 runners.

## 0.8.0 — 2026-12-13

- Count all observed process references and put detached references first in the 256-item sample. Sample size alone no longer blocks migration. Incomplete scans and detached references still block it.
- Report permission failures separately. Added an optional per-request systemd inspector so the recovery controller can check other users' process metadata without gaining tracing privileges.
- Added an optional list of competing systemd units that must remain masked and inactive during control. Added separate systemd drop-ins for inspection and workload management.
- Extended disposable filesystem and systemd tests for busy mounts, missing inspection services, namespace mismatches and recovery ownership.

## 0.7.0 — 2026-12-13

- Added a read-only `audit` command with migration blockers, mount topology, competing unit checks and process references.
- Added a bounded wait for host-managed release of shared storage. Direct stale cleanup still refuses shared mounts.
- Added reviewed local systemd targets and opt-in recovery after a group stops during observed storage loss.
- Added disposable tests for shared parents, overlay and bind mounts, detached working directories and systemd-initiated stops.

## 0.6.0 — 2026-12-13

- Added separately authorized normal unmounts for previously verified, isolated stale mounts. Busy or ambiguous targets require manual intervention.
- Added a read-only Docker and containerd orphan scan and an optional recovery check.
- Added dedicated systemd workload groups, application health checks and configurable escalation deadlines.
- Added private checkpoints for retry budgets, manual pauses and confirmed service stops. The optional recovery unit now persists recovery state.
- Expanded isolated ext4 and XFS tests to cover stale devices, busy mounts, controller restarts and simulated workload recovery.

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
