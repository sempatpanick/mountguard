# Docker drain after storage loss

The recovery watcher normally waits for old mounts, processes and systemd groups to release storage. Linux supports two explicit ways to terminate verified leftovers. The manual `drain` command handles one previously recorded container at a time. An optional watcher mode handles a configured list without operator intervention. The default watcher, the `orphans` report and the socket inspector cannot signal workloads.

**Risk of data loss.** Terminating a PID namespace init also ends the processes in that namespace. An application can lose in-flight writes even on SIGTERM. Prefer the runtime's ordinary shutdown while available. Test with a verified independent backup and console access on disposable hardware before enabling this policy.

## Supported layout

- Root on the systemd host, unified cgroup v2, procfs with complete host visibility, pidfd support and Docker live restore disabled. Use trusted host tools, runtime binaries and a root-controlled config.
- The local Docker engine must own a running full ID. Its init must be PID 1 in a private namespace, in `/system.slice/docker-<id>.scope`, with the monitored device visible in its mount table. A bind mount or volume can provide this evidence. A shared Docker data root or image overlay alone is insufficient.
- The init's parent must run a root-owned `containerd-shim-runc-v2` executable in `/system.slice/containerd.service` for the same ID and `moby` namespace. Group and world write permissions on the executable are refused. Shared PID namespaces, alternate managers, other cgroup paths and unverified processes require manual review.
- A [resumable systemd group](migration.md) must include Docker, its socket and containerd. Retain the target's activation timestamps through shutdown. Run other managers and competing jobs outside the intervention window. List any competing recovery units in `conflict_units` and verify their masks before applying.

## Leftover Docker overlays

When Docker stops during a disconnect, an overlay can keep the parent mount busy. For a dedicated systemd group using the policy below, enable a direct read marker with [`io_timeout_secs`](configuration.md#disk-io-health) on the volume. Add `cleanup_overlays = true` under `[mounts.recovery]` and add `--cleanup-overlays` to the live `watch --recover --manage-services --state-dir DIR` command. Keep the state on independent storage. Set `escalate_after_secs` to at least 60. Keep the normal drain settings if process cleanup is also needed. Overlay cleanup alone sends no signals.

The watcher needs a healthy observation in this process, a verified systemd stop, at least 15 seconds since the incident began, the old block device absent from sysfs and an unmounted replacement with the configured UUID and filesystem on a different device number. It accepts only direct children at `<mount>/docker/rootfs/overlayfs/<full-container-id>` in `drain_containers`. All layers must use the local containerd overlay snapshot layout. Other children, aliases, live tasks, open references and incomplete scans block cleanup. Docker's legacy overlay2 layout is unsupported.

Ordinary unmounts can propagate to shared peers. Review that propagation before opting in. The watcher rechecks the remaining tree before each unmount, requires release in other namespaces afterward and pauses if cleanup fails partway through. It never changes propagation or uses lazy or forced unmounts. Normal recovery checks and the direct read must pass before workloads resume. Recovery cannot restore lost writes or correct unstable hardware.

Failed services block release by default. An optional `allow_loss_failures` on the group accepts SIGBUS for explicitly listed member services. It also accepts exit status 1 or 2 for `docker.service` and `containerd.service` when each affected unit is explicitly listed. These statuses alone cannot establish the cause. Each failure must be from the retained activation or later. The daemon must have no main PID, control PID or job before a persisted drain. Its cgroup must also be empty before remount or restart. No failed flag is reset. If a requested start fails and fresh inspection shows another disk loss, the watcher can carry the prior activation through one more verified stop before requiring healthy group evidence again.

For an allowlisted `docker.service`, a systemd stop timeout ending in SIGKILL also qualifies if the daemon left the active state during the observed group activation and exited at or after that stop. An unrelated SIGKILL or a live cgroup still blocks release.

An application may report a generic exit status 1 after a storage error. If you have reviewed that behavior, list its service in **both** `allow_loss_failures` and `allow_loss_exit_one`. For example, a group with an existing `worker.service` member can use these settings in its `[[services]]` table.

```toml
allow_loss_failures = ["docker.service", "containerd.service", "worker.service"]
allow_loss_exit_one = ["worker.service"]
```

This exception applies only to a failed, fully released service with a normal exit code of 1 at or after the retained group activation. An unrelated application failure can have the same status. The option defaults to empty, excludes Docker and containerd, and changes the checkpoint policy. Review existing state before enabling it.

For an incident that predates the running watcher, independently verify the old mount ID and major/minor in host mountinfo, the returned UUID and the retained target activation. Preview with `mountguard -c FILE release-overlays --mount NAME --mount-id ID --device MAJOR:MINOR --activation MICROSECONDS`. Use the target's `ActiveEnterTimestampMonotonic` value. Only after review, stop the competing recovery watcher and repeat with `--apply`. This command takes the recovery lock and releases the verified tree only. It leaves checkpoints, mounting and service startup to the operator. Keep the old state for review when changing policy.

## Prepare on healthy storage

Obtain the full lowercase ID from the local Docker inventory. Review the container's role and storage dependency individually. Use a unique ID per entry. A recreated container needs a policy review and a new record. In a reviewed configuration like [the migration example](../examples/migration.toml), adapt these two tables to your existing volume and group. The example ID is a placeholder.

```toml
[mounts.recovery]
enabled = true
wait_for_release = true
check_namespaces = true
check_orphans = true
escalate_after_secs = 180
drain_containers = ["0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"]

[[services]]
backend = "systemd"
name = "archive-stack.target"
members = ["docker.socket", "docker.service", "containerd.service"]
mounts = ["archive"]
custom_target = true
manage = true
verify = true
resume_after_loss = true
```

Include every real member, companion and dependency. An allowlist changes the policy used for checkpoint validation. Review existing state before rollout. A service-control watcher using this option also takes the root recovery lock.

## Unattended recovery

1. In the recovery table above, add `auto_drain = "term"` for SIGTERM only. Only one volume may opt in. Include all containers that might survive shutdown. Every listed container must be running when arming. Set `escalate_after_secs` to at least 60 and allow enough time for systemd shutdown, cleanup and storage return. This is the deadline to pause recovery.
2. Run `mountguard -c "$cfg" audit` on the healthy host as root. Check the full list together and review other findings, especially competing controllers. The audit drops its process handles immediately. It cannot authorize later cleanup.
3. On a disposable replica, use the [optional recovery service drop-in](../packaging/systemd/85-mountguard-auto-drain.conf) in place of the manage-only drop-in. It adds process inspection and signal privileges to the recovery service. Keep these privileges away from the inspector and normal monitor. Use a private state directory on independent storage. The equivalent watcher invocation is shown below.

```sh
mountguard -c "$cfg" watch --recover --manage-services --auto-drain term \
  --state-dir /var/lib/mountguard-recovery
```

4. Look for `automatic drain armed` after startup and after each recovery. The watcher checks the whole list while healthy and holds pidfds for each init and shim. A watcher restart during an outage loses this authority unless you enabled the persistent option below. A changed ID requires a policy update. A conflicting mode fails startup.
5. Test device removal and early return, a deliberate service stop, and a surviving task. Inspect the systemd journal, recovered volume identity, application data and health. An unlisted residual container, ambiguous identity, missing activation evidence or unconfirmed device loss prevents automatic signaling. No storage is forcibly detached. An expired incident stays paused across watcher restarts.

For workloads approved for forced termination, change **both** settings to `force`. After confirmed device loss and runtime shutdown, the watcher sends SIGTERM to each verified init before considering its shim. It waits at least ten seconds per process and rechecks identity and loss before SIGKILL. Each signal is issued at most once per process. Only after the group stops and existing storage release checks pass can normal remount and verified restart proceed. The device must return before the deadline for unattended recovery.

To revoke authority, stop the recovery watcher in a healthy maintenance window, remove the optional drop-in and configuration settings, reload systemd and review checkpoint compatibility before restarting. Do not run two controllers together.

## Restart during a storage outage

Use the [persistent example](../examples/persistent-drain.toml) for one dedicated Docker volume. Prepare the direct read marker and verify all configured containers on healthy storage. Review the full policy with `config validate` and `audit`. A policy change requires review of the [existing checkpoints](advanced-recovery.md#checkpoint-state-and-pause-for-review). Upgrade the controller and optional inspector together.

1. Add `persist_drain = true` to the volume's recovery table. Keep `cleanup_overlays`, orphan checks, namespace checks and the matching automatic drain mode enabled. The example permits SIGTERM only. Review the specific runtime exit codes before opting into `allow_loss_failures`.
2. Use [86-mountguard-persist-drain.conf](../packaging/systemd/86-mountguard-persist-drain.conf) in `/etc/systemd/system/mountguard-recovery.service.d/` in place of the 80 or 85 drop-in. Inspect `systemctl cat mountguard-recovery.service` and the config path. The packaged service validates configuration at startup. Keep the healthy-host audit as a separate preflight. A custom startup gate requiring a mounted disk or running Docker will block degraded startup.
3. After review, run `systemctl daemon-reload` and enable the recovery service independently of the workload target with `systemctl enable --now mountguard-recovery.service`. Restart an already running watcher in a healthy maintenance window to load changes. The drop-in retries unexpected failures after ten seconds, with four starts allowed in two minutes. A manual stop stays stopped.
4. Confirm `automatic drain armed` in the journal. The private state directory must stay available during loss. A watcher can start without a disk, but a fresh installation or a new boot cannot claim existing tasks or infer permission to restart an inactive group. Keep the normal boot policy for first activation.

After a same-boot restart, the watcher checks the saved mount, device loss, group bindings, daemon invocation times, process start times, cgroups, namespaces and shim executable. It opens fresh pidfds. The full remaining inventory must pass before signals. A recorded SIGTERM receives a fresh grace period after restart. A crash between reserving and confirming a signal leaves an uncertain outcome for operator review.

Before requesting a managed restart, the watcher saves the verified replacement mount and start time. If the disk disappears again before startup finishes, both daemons must have started within that transaction. The watcher has 180 seconds to validate the interrupted start. It can recognize new processes only for previously enrolled IDs with the same trusted shim executable and exact runtime layout. A surviving init must have the recorded device mounted and belong to a private PID namespace. An empty scope may leave just its verified shim. An ordinary startup error alone cannot authorize cleanup. Once the group and full container inventory are healthy, the watcher records the new identities automatically.

## Follow workload changes

Use `follow_workloads = true` in `[mounts.recovery]` only when the entire local Docker engine belongs to the dedicated recovery group. This opt-in requires persistent drain, a Docker root at `<mount>/docker`, and the usual watcher flags. Keep a valid starting list of IDs and members. Enabling it changes the checkpoint policy. Review existing state and resolve any pending incidents before switching.

**This authorizes automatic drain for all running containers that pass verification, including new containers.** Anyone who can change this Docker engine or the systemd target can affect the next inventory. Keep fixed membership on shared hosts. The manual drain command still uses the configured IDs.

On healthy polls the watcher compares full local Docker IDs and the target's service membership. A service must appear in both the start dependencies and the stop group. Changes to sockets or mounts, removal of Docker or containerd, empty inventories and conflicting units are refused. New services receive no failure exceptions. All members must be active to arm. A service restart can temporarily disarm cleanup.

After a change the watcher verifies the complete group, direct device mounts, private PID namespaces, shims and live process handles again. It records verified members and container identities together in `automatic-drain.json`. The TOML stays unchanged. During loss the controller uses the last verified inventory, including after a same-boot restart. It never learns new tasks or changes the stop group during an outage. A loss during deployment can still require manual recovery.

If Docker or systemd changes during a poll, the watcher drops its live handles. When enrollment fails it rechecks the disk before clearing the last verified inventory. A failed or ambiguous read preserves that checkpoint. After confirmed loss, the same checks used for a watcher restart apply, including the saved membership, daemon invocations and every remaining process identity. Unknown tasks still block cleanup.

Run `mountguard -c "$cfg" audit` on healthy storage to test enrollment. Check the recovery journal for `automatic drain armed` after deployment. If enrollment fails, inspect the service links, Docker root, membership and the reported verification error.

## Waiting for SSD power to return

The default incident deadline includes time spent without a device. For a dedicated volume with `persist_drain = true`, set `wait_for_reconnect = true` in `[mounts.recovery]` to allow a long outage. Use the same watcher flags as for persistent drain. This changes the checkpoint policy. Upgrade only with reviewed state and a healthy baseline.

The watcher must observe the old device and UUID link absent, finish the drain and record the previously active group's stop before the original deadline and before spending a mount attempt. It then saves the wait in `recovery.json`. While waiting it issues no more signals or mount commands. A same-boot restart can resume the wait. A fresh controller with unknown prior storage cannot claim this authority.

The first observed return of the UUID device opens one new `escalate_after_secs` window for filesystem checks, overlay release and remounting. The signal deadline stays tied to the original loss. A second disappearance before a verified match cannot renew the window. Existing identity checks, pauses, retry limits and the disconnect breaker still apply. If the SSD returns before shutdown completes, the original deadline applies.

## Repeated disconnects

For `watch --auto-drain`, a verified attachment followed by a missing mount or missing block device counts as one loss. Repeated missing samples and failed read probes add no further losses. Three distinct losses in a rolling ten-minute window open the circuit breaker. It persists in `disconnects.json` in the state directory across successful short remounts and controller restarts. Keep that directory on persistent storage to retain it across reboots.

By default the watcher continues observing and can finish authorized process cleanup. It blocks automated mount operations and managed starts for the affected volume. A healthy sample or restart cannot clear the latch. Stop the watcher, stabilize the connection, check filesystem and application consistency, and review the incident and signal logs. To reset the breaker, archive only `disconnects.json` outside the state directory while stopped. Other pauses and retry limits remain in effect. Revalidate the policy before restarting the watcher.

### Continuous remount retries

For a dedicated host where repeated automatic remounts are acceptable, enable `retry_until_success = true` alongside `wait_for_reconnect = true` in the [persistent drain policy](../examples/persistent-drain.toml). Review existing checkpoints before changing policy. Repeated disconnects can indicate failing hardware. A retry may replay a filesystem journal and resume writes.

- After `max_attempts`, the counter stays capped and the watcher retries every `max_delay_secs` (60 by default). Failed prerequisites consume no attempts.
- Three losses impose the same delay before releasing the oldest loss. A controller restart begins a full delay again. The cooldown uses a monotonic clock.
- A deadline or pause still stops signals and stale unmounts. Once the host releases the mount completely, the watcher can retry a missing mount after all normal identity, release, namespace and orphan checks pass.
- The watcher still needs a verified stop to resume services. Use a separate boot policy for the first activation. The [dedicated /srv example](../examples/srv-recovery/) also retries failed workload starts after storage verification.

## Manual recovery

Set `id` to one reviewed full ID. Set `cfg` to the approved file. The example uses a separate private directory outside the monitored filesystem. Run the checks in a root shell.

```sh
install -d -m 0700 /run/mountguard-drain
mountguard -c "$cfg" config validate
mountguard -c "$cfg" drain --container "$id" --check
mountguard -c "$cfg" drain --container "$id" --state-dir /run/mountguard-drain --record
```

`--check` reads live evidence without creating a record. `--record` saves or replaces the selected ID's evidence under the exclusive controller lock. Run it before starting the controller. Repeat for each approved ID. Re-record after a reboot, changed policy, workload restart or runtime restart. Never construct a record from incident-time guesses. Old or missing evidence can prevent intervention.

## During an incident

1. Confirm physical storage loss. Stop the controller and verify it has exited. Keep automatic retries and independent owners suspended. Inspect the mount, pending jobs, runtime state, orphan report and application requirements from a console. Do not unmount healthy storage to satisfy a guard.
2. Preview an approved ID. Confirm that the group, socket and both runtimes are inactive with no pending jobs. The recorded device number must be absent from sysfs. A reused device number, wrong mount, changed activation or ambiguous process evidence blocks the action.
3. Only after review, request SIGTERM. Each signal is preceded by another ownership, storage, unit and identity check. The kernel receives the signal via a process descriptor. No process-name matching or raw PID signaling fallback is available.

```sh
mountguard orphans --json
mountguard -c "$cfg" drain --container "$id" --state-dir /run/mountguard-drain
mountguard -c "$cfg" drain --container "$id" --state-dir /run/mountguard-drain --apply
```

The init is handled first. A surviving verified shim becomes eligible only after the container scope has emptied and the original init is gone. A process that remains after ten seconds stops a normal request. **Only as a last resort**, a new invocation with both `--apply --force` permits SIGKILL after a fresh SIGTERM, ten-second wait and revalidation for that process. An uninterruptible task can still remain. Errors can follow a partial operation. Reinspect before any further action. Process descriptors prevent signaling a replacement PID after opening the descriptor. The systemd, procfs and device checks happen at separate instants. Keep concurrent jobs and administrative changes out of the window.

4. Check `orphans`, systemd jobs, cgroups, namespace references, aliases and mount identity again. A successful drain covers the selected ID only. It never unmounts, remounts, starts workloads, clears a paused incident or authorizes a restart. Use your reviewed recovery or rollback procedure. Check application consistency and health before reopening writes.

## Disposable acceptance test

Use a separate test system and disposable storage. Verify the healthy check and record, then confirm refusal on healthy storage, a changed identity and a competing controller. Exercise delayed USB return with Docker-managed data and bind mounts. Test both ordinary shutdown and an interrupted runtime shutdown that leaves real scopes and shims. Confirm preview leaves every process intact. Demonstrate that a stubborn namespace init survives a TERM-only request and that a separately authorized escalation affects only the recorded workload. Confirm unrelated containers stay untouched. Verify every old reference before controlled remount, then check application data, journal persistence and independent rollback. Keep the controller paused if any step is inconclusive.
