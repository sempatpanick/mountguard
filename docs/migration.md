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
- The scan is host-wide within the current namespace. A detached reference elsewhere can block migration. Permission failures and truncation beyond 256 findings require review. Other mount namespaces are counted separately. Memory mappings, inaccessible processes, hidden procfs entries, synthetic filesystems and races can leave gaps.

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

Enable `resume_after_loss = true` only on a managed, verified systemd group. This selects host-controlled stops. Run the controller with `--manage-services` to authorize starts. The standard observation service and the packaged recovery unit do not enable service management.

1. While storage matches, MountGuard must observe the target and all members active. It records the systemd activation timestamp in memory. A startup with missing storage cannot establish this evidence.
2. During an observed missing mount or missing device, it waits for systemd to stop the whole group. It requires the same activation timestamp, exact membership, matching bindings and a fresh storage check. A wrong device, read-only state or inspection gap cannot establish a new handoff.
3. After every required mount matches again, MountGuard rechecks the inactive group and timestamp and consumes permission before requesting one start. A changed activation, partial stop, missing timestamp or failed start requires review. `--state-dir` preserves an already confirmed handoff across a controller restart in the same boot. A manager that unloads inactive units can lose timestamp evidence.

This policy infers a stop from observations. Systemd does not establish the operator's intent through these properties. A manual stop coinciding with disk loss can qualify. Suspend management before intentional maintenance. If the host already starts the group, leave this policy off.

## Before authorizing a cutover

Confirm independent backups and a rollback plan. On a disposable replica test actual service ordering, nested and bind mounts, stale references, late devices, controller restart, application health and intentionally inactive workloads. Check Docker separately with `mountguard orphans` and configured applications with `mountguard health`. Retain startup safeguards and choose one owner for each operation. Never run competing mount controllers on the same volume.
