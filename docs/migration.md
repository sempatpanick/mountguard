# Assess a host before switching recovery managers

Use a copy of the proposed configuration. Keep the current recovery owner in place during the audit. The [migration example](../examples/migration.toml) uses a fictional archive disk and an existing local systemd group. Replace all names, members, paths and UUIDs with reviewed values.

```sh
mountguard -c proposed.toml config validate
sudo mountguard -c proposed.toml audit
sudo mountguard -c proposed.toml audit --conflict-unit volume-reconcile.timer --json
```

## Interpret the result

`audit` reads the mount table, sysfs, udev UUID links, fstab, visible process references and selected systemd properties. It leaves controllers, checkpoints, mounts, workloads and notifications untouched. It never probes raw devices, connects to Docker or opens an application TCP port. Root may be needed for a complete process scan.

| Exit | Meaning |
| --- | --- |
| 0 | Review the remaining findings. No checked blocker was found. |
| 1 | Blocked. Address the findings and run the audit again. |
| 2 | Invalid input or an inspection failure prevented a reliable result. |

JSON includes `result`, `findings`, `mounts` and `references`. Findings distinguish blockers, items for review and topology information. Repeat `--conflict-unit` for known competing services, timers and path units. A static or inactive service can still be invoked by a rule. Review udev, scheduled jobs, scripts, other controllers and recovery locks separately. The audit cannot prove that a cutover is safe or establish the contents of a directory hidden by a mount.

### Working directories and open files

MountGuard uses [Linux statx mount IDs](https://man7.org/linux/man-pages/man2/statx.2.html) and device numbers to check working directories, process roots, executables and open descriptors in its own mount namespace. It records PIDs and reference types without reading file contents or printing command lines. Linux 5.8 or newer with mount ID support is recommended.

- A reference to a configured disk can be routine while applications are running. Plan a graceful stop and verify release.
- A nonzero-major device reference whose mount ID and device pair is absent from the visible mount table is reported as detached. This can be an older disk instance or a hidden mount. Confirm the process identity and preserve unsaved work. Recheck after the owner releases the reference. PIDs can be reused.
- The scan is host-wide within the current namespace. A detached reference elsewhere can block migration. Permission failures block the audit. Other mount namespaces are counted separately. Memory mappings, inaccessible processes, hidden procfs entries, synthetic filesystems and races can leave gaps.

The JSON `references` object includes the following counts.

| Field | Meaning |
| --- | --- |
| `total` | All observed references to the selected devices plus detached references. A process can have many references. |
| `detached_total` | Detached references in the full scan. Any positive count blocks migration. |
| `incomplete` | Processes with inspection errors. Any positive count blocks migration and host-managed release. |
| `permission_denied` | Subset of incomplete inspections due to access denial. |
| `other_namespaces` | Processes outside the scanner's mount namespace. Review separately. |
| `items`, `truncated` | Up to 256 examples, detached first. Truncation limits display only. |

The audit allows routine use of a healthy mount. During recovery, even one observed reference to the old disk or a detached disk prevents release. Compare counts only across scans of similar workloads.

## Inspect across users

Linux applies [access checks](https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html) to other users' process metadata. An unrestricted shell audit can succeed while the controller's own scan fails. To reproduce the packaged recovery capability limits on a disposable Linux host, run the following with a proposed policy. This reproduces the capabilities and no-new-privileges setting only.

```sh
sudo setpriv --bounding-set=-all,+sys_admin,+dac_read_search --no-new-privs \
  /usr/local/bin/mountguard -c proposed.toml audit --json
```

If access is denied, evaluate the optional inspector on the replica. The [socket](../packaging/systemd/mountguard-inspector.socket) accepts root connections. Systemd launches a [short-lived service](../packaging/systemd/mountguard-inspector@.service) for each scan. Only the helper receives `CAP_SYS_PTRACE` alongside `CAP_DAC_READ_SEARCH`. These are sensitive [Linux capabilities](https://man7.org/linux/man-pages/man7/capabilities.7.html). Keep the binary, units and socket under trusted root control. The helper reads procfs metadata, accepts device numbers and checks the version and mount and PID namespaces. It does not invoke external programs. Neither default service gains extra privileges.

With the same verified binary installed at `/usr/local/bin/mountguard`, test the socket on the replica from the release directory.

```sh
sudo install -m 0644 packaging/systemd/mountguard-inspector.socket \
  packaging/systemd/mountguard-inspector@.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl start mountguard-inspector.socket
```

Set `use_inspector = true` before the first table in the proposed TOML and repeat the restricted audit. The helper starts on demand even for an audit. Check for zero incomplete inspections. An unavailable socket, mismatched namespace, malformed response or failed helper prevents a reliable audit (exit 2) and blocks host-managed release. There is no fallback. Inspect the system journal for `mountguard-inspector@*` and check local security policy. Stop the test socket with `sudo systemctl stop mountguard-inspector.socket` when finished.

For an approved deployment using the packaged recovery unit, install [70-mountguard-inspector.conf](../packaging/systemd/70-mountguard-inspector.conf) under `/etc/systemd/system/mountguard-recovery.service.d/` to start the socket with recovery. Keep both services in the same host namespaces. The socket can stay disabled at boot when started as a dependency. Review the merged unit after a daemon reload.

## Guard recovery ownership

`--conflict-unit` adds an audit-only check. For an ongoing guard, declare every relevant systemd owner before the first TOML table.

```toml
conflict_units = ["archive-reconcile.timer", "archive-recover.service"]
```

An exact unit must be **masked and inactive**. An inactive service alone can still be triggered by a device rule. A missing unit, alias, unreadable state or unmasked unit fails this check. Expect blockers during an audit while the current controller is in service. MountGuard never masks or stops a competing unit. Review any missing unit manually before changing the list.

Live recovery and service control check this list each inspection and again before acting. A failed poll check exits with code 2. This guard cannot detect unlisted owners, prevent a later change or stop a script invoked directly. Inventory timers, device rules, cron and boot jobs. Separate readiness checks and device tuning from legacy recovery before retiring any shared script. Preserve workload dependencies and keep one owner for mounting. Document how to stop the new controller and restore the original owner before testing cutover.

## Single-boot trial

For a supervised trial with an existing systemd owner, preserve its persistent unit files, startup links and device rules. First verify that **every** old trigger goes through a declared conflict unit. A direct script invocation bypasses masking. Keep the trial controller, its configuration and any trial-only inspector or reference units volatile. Check that no persistent service starts this controller at boot. Use a system with a fresh `/run` each boot and test its fallback on disposable storage.

1. List the exact competing units in `conflict_units`. Include both the trigger and the service it invokes. Validate the candidate, capture the baseline and inspect every audit finding. Prepare the generator in a trusted private directory on independent storage.

   ```sh
   mountguard -c proposed.toml trial-generator > mountguard-trial
   sh -n mountguard-trial
   cat mountguard-trial
   ```

2. The command prints a script and makes no system changes. Review every name. Require a healthy disk, an independent backup, console access and an approved rollback window. Keep the new controller stopped. Stop the old timer or path trigger, drain outstanding recovery jobs and exclude concurrent changes. Do not disable boot links.
3. Check that the destination is unused, including symlinks. Install the reviewed generator as root, mode 0755, at **exactly** `/run/systemd/system-generators/mountguard-trial` under a trusted directory. Reload the system manager. The [generator](https://man7.org/linux/man-pages/man7/systemd.generator.7.html) emits early masks so they precede definitions under `/etc/systemd/system` in the [unit search path](https://man7.org/linux/man-pages/man5/systemd.unit.5.html). The generator runs again at each daemon reload. Keep it in place throughout the trial. Regenerate it if the reviewed list changes.
4. Verify each exact unit is masked **and** inactive, check pending jobs again and repeat the audit. If there is any unexpected finding or the generator failed, roll back. Start the separate runtime controller only after all checks pass. Confirm the same mount ID, active workloads and application health. Keep the operator present. A device event directed at a masked service can fail during the trial.
5. **Roll back** by stopping the trial controller, confirming its process and jobs have exited, and withdrawing its runtime unit. Check the disk before exposing the original owner. Remove only the reviewed trial generator and reload the manager. Verify original unit paths, hashes and boot links. Restore the previously active triggers, check their next runs and confirm the candidate audit again reports the old owner. If storage is unsafe, keep control suspended and investigate from the console.

After a reboot the runtime generator, masks and runtime controller disappear together. The host's original startup policy decides what runs. This cannot revive a disabled owner, guarantee a late disk will mount or repair a faulty boot policy. A controller crash without reboot leaves the masks in place and requires operator action.

## Shared mounts and host-owned teardown

Use `wait_for_release = true` under `[mounts.recovery]` when the host is responsible for removing the old mount. Set `escalate_after_secs` to a finite deadline and leave `cleanup_stale` off. These settings are mutually exclusive. Check [mount propagation](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html) across all affected namespaces before enabling any mount operation.

1. While a stale mount remains, the controller waits for host teardown. It never changes propagation, isolates the root mount, detaches a busy volume or signals a process. If the host cannot complete teardown, the deadline pauses automatic attempts for operator review.
2. After the path disappears, the controller checks for remaining aliases to the previously observed device, nested mounts, dependent groups that have not stopped, old references and incomplete process scans. A controller that starts with a missing mount may lack the previous device number. Keep the state directory on independent storage.
3. Only after release can [ordinary recovery](recovery.md) probe and mount the returning volume. The release checks run again before mounting. A new mount under a shared parent can propagate to peers. Confirm that this is intended. Direct stale cleanup still refuses shared topology.

Use procfs permissions appropriate to the host. The hardened recovery unit may lack permission to inspect other users' processes. Review those limits in a disposable environment before deployment. Do not grant privileges to the observation service. A dry run skips live group and process checks.

## Reuse an existing systemd group

Declare the exact target name and all its members. Set `custom_target = true` for a local target outside the default `mountguard-*.target` convention. The loaded fragment must match the exact name under `/etc/systemd/system` or `/run/systemd/system`. Vendor fragments, aliases, reserved system targets and membership mismatches are refused. Use dedicated workload groups and review indirect dependencies, including any units the group can unmount.

The normal [group checks](advanced-recovery.md#recover-a-workload-group) still apply. The union of Wants and Requires and the ConsistsOf set must each match the configured members. For storage-bound recovery, the group itself also needs [BindsTo and After](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html) for each configured mount unit. Use `systemd-escape --path --suffix=mount /mnt/archive` to check the unit name for a path.

### Resume a group stopped during storage loss

Enable `resume_after_loss = true` only on a managed, verified systemd group. This selects host-controlled stops. Run the controller with `--manage-services` to authorize starts. The standard observation service and the packaged recovery unit leave service management off. For an approved combined controller, review [80-mountguard-manage.conf](../packaging/systemd/80-mountguard-manage.conf) before adding it to the recovery unit's drop-in directory. It replaces the command and authorizes every explicitly managed workload. Check for conflicting local overrides.

1. While storage matches, MountGuard must observe the target and all members active. It records the systemd activation timestamp in memory. A startup with missing storage cannot establish this evidence.
2. A bound mount can wait for worker shutdown while still present. If the group stops during that interval, a waiting or running stop job for the exact required mount can preserve prior evidence across polls. A standalone group stop observed with storage present and no matching job clears the evidence. A pending job alone never authorizes a start. MountGuard must observe actual absence, the same activation timestamp, exact membership, matching bindings and a fresh storage check. A wrong device, read-only state or inspection gap cannot establish a new handoff.
3. After every required mount matches again, MountGuard rechecks the inactive group and timestamp and consumes permission before requesting one start. A changed activation, partial stop, missing timestamp or failed start requires review. `--state-dir` preserves an already confirmed handoff across a controller restart in the same boot. A manager that unloads inactive units can lose timestamp evidence.

This policy infers a stop from observations. Systemd does not establish the operator's intent through these properties. A manual stop coinciding with disk loss can qualify. Suspend management before intentional maintenance. If the host already starts the group, leave this policy off.

### Failed cleanup

By default a failed member blocks release. Investigate the failed command and make cleanup safe to repeat when possible. For an explicitly reviewed service whose shutdown can report a harmless nonzero exit after its work is complete, a group may set `allow_failed_stops = ["archive-api.service"]`. Keep the list empty if nonzero cleanup could mean lost writes or unfinished work.

Only an exact listed, loaded service in failed state with an exit-code result can qualify. Its main command must have exited normally with status zero. It must have entered active state by the group's activation and left active state at or after that activation. Systemd must report zero main and control PIDs, no control group and no queued job. Missing evidence blocks the exception. The target must still be inactive and every other member must pass its release checks. The exception is limited to release and a previously authorized resume. Health still requires active members. MountGuard never resets failures or overrides systemd rate limits.

Keep host release checks enabled for shared mounts. Inspect the journal, storage references and applications separately. Systemd properties alone cannot establish that cleanup was harmless.

## Before authorizing a cutover

Confirm independent backups and a rollback plan. On a disposable replica test actual service ordering, nested and bind mounts, stale references, late devices, controller restart, application health and intentionally inactive workloads. Check Docker separately with `mountguard orphans` and configured applications with `mountguard health`. Retain startup safeguards and choose one owner for each operation. Never run competing mount controllers on the same volume.
