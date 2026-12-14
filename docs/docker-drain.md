# Manual Docker drain after storage loss

The recovery watcher waits for old mounts, processes and systemd groups to release storage. If they remain, leave automatic recovery paused. The operator-only Linux command `drain` can request termination of **one previously recorded container** and its orphaned shim. Neither the watcher, the `orphans` report nor the socket inspector can invoke this procedure. There is no automatic escalation.

**Risk of data loss.** Terminating a PID namespace init also ends the processes in that namespace. An application can lose in-flight writes even on SIGTERM. Prefer the runtime's ordinary shutdown while available. Test with a verified independent backup and console access on disposable hardware before enabling this policy.

## Supported layout

- Root on the systemd host, unified cgroup v2, procfs with complete host visibility, pidfd support and Docker live restore disabled. Use trusted host tools, runtime binaries and a root-controlled config.
- The local Docker engine must own a running full ID. Its init must be PID 1 in a private namespace, in `/system.slice/docker-<id>.scope`, with the monitored device visible in its mount table. A bind mount or volume can provide this evidence. A shared Docker data root or image overlay alone is insufficient.
- The init's parent must run a root-owned `containerd-shim-runc-v2` executable in `/system.slice/containerd.service` for the same ID and `moby` namespace. Group and world write permissions on the executable are refused. Shared PID namespaces, alternate managers, other cgroup paths and unverified processes require manual review.
- A [resumable systemd group](migration.md) must include Docker, its socket and containerd. Retain the target's activation timestamps through shutdown. Run other managers and competing jobs outside the intervention window. List any competing recovery units in `conflict_units` and verify their masks before applying.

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
