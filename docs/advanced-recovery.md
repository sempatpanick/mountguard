# Recovery across storage and workload failures

Start with the [mount prerequisites](recovery.md). Keep a restorable backup and a single recovery owner per filesystem. Try the [example policy](../examples/workloads.toml) on disposable storage before enabling live actions. Replace all sample identities with your own. No feature depends on a particular directory, board or USB bridge.

## Inspect first

```sh
mountguard -c examples/workloads.toml config validate
mountguard -c examples/workloads.toml watch --dry-run --count 1
sudo mountguard orphans --json
mountguard -c examples/workloads.toml health --json
```

The dry run skips raw probes, the runtime scan, service calls and checkpoint writes. It can still send configured notifications. The example UUID is synthetic, so a missing mount or failed health check is expected. A one-shot dry run has no earlier verified identity for stale cleanup.

### Suspected Docker or containerd orphans

`orphans` needs no config. It scans visible host processes for Docker scope or cgroup IDs and containerd shims in the moby namespace. It compares them with the local systemd daemon states and, when Docker is active, the running container inventory. Exit 0 means no candidates, 1 means review the reported IDs and 2 means inspection failed. It never sends signals. Recheck after startup or shutdown settles.

With `check_orphans = true` under `[mounts.recovery]`, candidates anywhere on the host or inspection failures block the corresponding mount or cleanup operation. Use this on a host with system-wide Docker and containerd. Live restore, alternative managers and task churn can produce false positives. Restricted procfs, other cgroup layouts and PID namespaces may hide tasks. This is a host-wide precaution. It cannot identify every process using a particular disk.

If an ownerless task survives a storage incident, keep recovery paused unless you have already authorized [unattended Docker drain](docker-drain.md#unattended-recovery). Manual and unattended drain require full Docker IDs and healthy identity evidence collected before the incident. The orphan scan alone grants no authority.

## Recover a workload group

Use a dedicated systemd target named `mountguard-*.target`. For an existing local group, review the [custom target policy](migration.md#reuse-an-existing-systemd-group). For example, a local `mountguard-archive.target` could contain the following unit section.

```ini
[Unit]
Description=Archive API workloads
Wants=archive-api.service archive-api.socket
```

Add `PartOf=mountguard-archive.target` under `[Unit]` for both members. Review [systemd dependency behavior](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html) including indirect effects. Arrange startup order and storage prerequisites in systemd. Start the group through your normal deployment process. MountGuard never installs these units.

The exact `members` list must equal both the union of Wants and Requires and the ConsistsOf list. Members can be services, sockets and mount units. Stopping a group can unmount its member mount units through systemd. Only include reviewed auxiliary mounts. Exclude the monitored mount itself, critical infrastructure and anything managed independently. Do not list a member in overlapping groups or manage it individually.

Service control requires `manage = true` and `--manage-services`. MountGuard checks the group and all members before and after each operation. It stops a fully active group on a known storage failure and resumes a confirmed stop after all required mounts match. The default behavior leaves a group stopped by systemd alone. The separate [resume_after_loss policy](migration.md#resume-a-group-stopped-during-storage-loss) can authorize a verified handoff. Partial groups, failed actions, unexpected members and changed identities require review. Discovery never grants control.

### Verify the application

Set `verify = true` on selected services, even when `manage` is false. Run `mountguard health` for a fresh check. Docker requires a running container and a [healthy Docker health check](https://docs.docker.com/reference/dockerfile/#healthcheck). Systemd requires active units and verified group membership. An optional `tcp_port` also requires a connection to 127.0.0.1 within two seconds. This tests the listener only. A successful connection cannot establish data integrity.

A live recovery or management watcher checks selected applications on startup and after a storage failure. Failed checks repeat at subsequent inspections without another start request. Changes produce service events for history and configured Discord delivery. A bounded watch exits 1 while verification fails. Its normal JSON snapshots still describe storage, so use `health --json` for application results. The ordinary observer never contacts these backends. Ensure the controller has the required local permissions. The packaged recovery unit allows Unix sockets only, so a TCP probe needs an appropriately configured separate controller.

## Checkpoint state and pause for review

The optional recovery unit uses `/var/lib/mountguard-recovery`. To run a combined controller in the foreground, first stop any competing recovery manager and review each enabled policy. The following command can mount storage and stop or start workloads.

```sh
sudo install -d -m 0700 /var/lib/mountguard-recovery
sudo mountguard watch --recover --manage-services --state-dir /var/lib/mountguard-recovery
```

Use a private root-owned directory on independent storage with protected ancestors. Recovery and persistent controllers take the same exclusive lock. Without `--state-dir`, counters and stop records live in memory. With it, MountGuard writes and synchronizes a temporary file, renames it and synchronizes the directory. Checkpoints include the parsed policy. Keep them private.

- `recovery.json` saves the incident start, spent attempts and manual pauses. The controller reserves each attempt before probing. A restart waits the full remaining backoff step again. Mount retries never clear merely because the controller rebooted. A verified match clears that mount's incident.
- `services.json` records confirmed stops. Only the same boot, policy and workload identity can resume them. Ownership is consumed before requesting a start. A crash between an operation and its verification may require manual intervention. After a reboot follow the host's startup policy.
- `automatic-drain.json` stores same-boot Docker identity evidence and signal progress only with `persist_drain = true`. A failed or uncertain delivery requires manual review. `disconnects.json` stores the [disconnect circuit breaker](docker-drain.md#repeated-disconnects) for automatic drain independently of ordinary mount retries.
- Optional `escalate_after_secs` (1–604800) pauses further mount actions on the first inspection after the deadline. It uses the host wall clock and includes time waiting for a missing device by default. Persistent Docker recovery can [wait for reconnect after shutdown](docker-drain.md#waiting-for-ssd-power-to-return) and [continue retrying a fully released mount](docker-drain.md#continuous-remount-retries) after the deadline. Omitting the deadline leaves only the attempt limit and safety checks. A failed application check raises a separate service event.

If a checkpoint is malformed, the policy changes or a write fails, stop and review the state. Confirm storage identity, outstanding stopped units and application health before resetting anything. Keep the controller stopped while archiving obsolete checkpoints or incomplete temporary files in a separate protected directory. Starting with empty state resets retry budgets and discards permission to resume old stops.

## Optional stale cleanup

Stale cleanup is disabled in the packaged units. Only add `--cleanup-stale` to a live `watch --recover` command after enabling `cleanup_stale = true` on an individual recovery policy. Use a trusted host namespace with accurate sysfs and udev metadata.

1. The same process must previously have verified this mount read-write. The current device must have disappeared from sysfs. A fresh process never inherits unmount authority.
2. The mount ID, device number, filesystem, full root and fstab entry must agree. Stacked mounts, aliases, descendants, shared propagation on the mount or its immediate parent, read-only mounts and unsafe ancestors block cleanup.
3. MountGuard requests one [normal unmount](https://man7.org/linux/man-pages/man2/umount.2.html) without following a final symlink. It never uses lazy or forced unmount, signals leftover processes or runs filesystem repair. A refusal or busy mount pauses the incident for manual review. A successful unmount triggers fresh inspection. A later poll may use the ordinary missing-mount recovery checks.

The kernel may block on I/O. Checks and the unmount are separate operations. Mount IDs can be reused, other namespaces can retain references, and another actor can change the mount between checks. Keep this feature disabled on hosts where those risks are unacceptable.
