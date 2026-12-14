# Assess a host before switching recovery managers

Use a copy of the proposed configuration. Keep the current recovery owner in place during the audit. The [migration example](../examples/migration.toml) uses a fictional archive disk and an existing local systemd group. Replace all names, members, paths and UUIDs with reviewed values.

```sh
mountguard -c proposed.toml config validate
sudo mountguard -c proposed.toml audit
sudo mountguard -c proposed.toml audit --conflict-unit volume-reconcile.timer --json
```

## Interpret the result

`audit` reads the mount table, sysfs, udev UUID links, fstab, visible process references and selected systemd properties. It also runs configured [direct reads](configuration.md#disk-io-health) and queries Docker when validating unattended drain identities. It leaves controllers, checkpoints, mounts, workloads and notifications untouched. It never probes raw devices or opens an application TCP port. Root may be needed for a complete process scan.

| Exit | Meaning |
| --- | --- |
| 0 | Review the remaining findings. No checked blocker was found. |
| 1 | Blocked. Address the findings and run the audit again. |
| 2 | Invalid input or an inspection failure prevented a reliable result. |

JSON includes `result`, `findings`, `mounts` and `references`. Findings distinguish blockers, items for review and topology information. Repeat `--conflict-unit` for known competing services, timers and path units. A static or inactive service can still be invoked by a rule. Review udev, scheduled jobs, scripts, other controllers and recovery locks separately. The audit cannot prove that a cutover is safe or establish the contents of a directory hidden by a mount.

### Working directories and open files

If the reference scan fails, the audit still reports the preceding findings and exits 2. JSON includes `error`, `result: "blocked"` and `references: null`. Treat the scan as unavailable. Never substitute zero counts. Other failures such as unreadable mount tables may return only an error.

MountGuard uses [Linux statx mount IDs](https://man7.org/linux/man-pages/man2/statx.2.html) and device numbers to check working directories, process roots, executables and open descriptors in its own mount namespace. It records PIDs and reference types without reading file contents or printing command lines. Linux 5.8 or newer with mount ID support is recommended.

- A reference to a configured disk can be routine while applications are running. Plan a graceful stop and verify release.
- A nonzero-major device reference whose mount ID and device pair is absent from the visible mount table is reported as detached. This can be an older disk instance or a hidden mount. Confirm the process identity and preserve unsaved work. Recheck after the owner releases the reference. PIDs can be reused.
- The scan is host-wide within the current namespace. A detached reference elsewhere can block migration. Permission failures block the audit. Other mount namespaces are counted separately. Memory mappings, inaccessible processes, hidden procfs entries, synthetic filesystems and races can leave gaps.

The JSON `references` object includes the following counts.

| Field | Meaning |
| --- | --- |
| `total` | Observed references to selected devices plus detached references in the scanner's mount namespace. A process can have many references. |
| `detached_total` | Detached references in the full scan. Any positive count blocks migration. |
| `incomplete` | Processes with inspection errors. Any positive count blocks migration and host-managed release. |
| `permission_denied` | Subset of incomplete inspections due to access denial. |
| `other_namespaces` | Processes outside the scanner's mount namespace. Review separately. |
| `namespaces_checked` | Whether the additional checks below ran. A false value means the two peer counts are unavailable. |
| `peer_mount_processes` | Processes in other mount namespaces whose mount tables expose a selected device. Several processes may share one mount. |
| `peer_references` | Matching open descriptors, executables, roots and working directories in those other namespaces. These are separate from `total` and `items`. |
| `items`, `truncated` | Up to 256 examples, detached first. Truncation limits display only. |

The audit allows routine use of a healthy mount. During recovery, even one observed reference to the old disk or a detached disk prevents release. Compare counts only across scans of similar workloads.

## Check other mount namespaces

A container can keep a bind mount after the host path disappears. Set `check_namespaces = true` alongside `wait_for_release = true` under `[mounts.recovery]` to check for this. The audit includes all monitored devices when any mount requests the check. Recovery applies the option per volume. Expect positive peer counts during normal use.

The scanner reads each process's [mount table](https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html) and compares device numbers. It neither enters the namespace nor opens the application files. It does not classify mount IDs belonging to other namespaces against the host table. This check cannot cover every overlay backing file, memory mapping, hidden mount, inaccessible task or race. Keep the Docker orphan check when applicable.

Either positive peer count blocks host-managed remounting until release. An incomplete scan or unknown previous device also blocks the operation. In particular, a fresh start with the disk already missing can require manual recovery. Preserve same-boot state on independent storage. Test late arrival with the original boot safeguards in place.

## Inspect across users

Use the same MountGuard release for the controller and inspector. Recent helpers distinguish version mismatches from PID or mount namespace mismatches. Older helpers can report a combined error. Check the actual executable named in the inspector template and the controller's `--version`, then compare both namespaces. The controller never falls back to a partial local scan when a requested helper fails.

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

### Check placement first

Declare the exact trigger and service names in `conflict_units`. Check the host before changing any units. These commands inspect the host or print a script. They do not register it or change ownership.

```sh
sudo mountguard -c proposed.toml trial-generator --check --json
sudo mountguard -c proposed.toml audit --json
mountguard -c proposed.toml trial-generator
```

The placement check runs automatically in `audit` when the policy declares conflict units. It checks the nearest existing parent for directories yet to be created. It inspects [filesystem flags](https://man7.org/linux/man-pages/man3/statvfs.3.html), ownership, permissions and dependencies, and compares an existing generator with the exact output for the policy. An incompatible placement is an audit blocker. The standalone check exits 2 on failure. A successful placement check alone cannot prove that the system manager will execute a generator or that the masks took effect.

| Field | Meaning |
| --- | --- |
| `runtime_noexec` | Execution is prohibited at the runtime entry's parent when true. Keep that restriction. |
| `entry` | Only `/run/systemd/system-generators/mountguard-trial` may register the script for this boot. |
| `executable` | Where the reviewed script belongs. If this differs from the entry, use a runtime symbolic link. |
| `staged` | The selected executable exists and matched the reviewed policy. |
| `registered` | The runtime entry exists and passed the file checks. Verify manager state after reloading. |

### Supervised switch and rollback

1. Require console access, a verified independent backup and a healthy workload baseline. Inspect every audit finding. Confirm a fresh volatile `/run` on boot and ordinary systemd generator search paths. Verify there are no alternate callers of the old recovery script. Record startup links and trigger state. Keep the new controller stopped.
2. Save the generated script in a trusted private directory, review every unit and run `sh -n` on it. Never install an older script or overwrite an unknown file or link. Use root-owned, protected paths on storage independent of the monitored volume.
3. For **linked mode**, prepare `/var/lib/mountguard-trial` as root, mode 0700. Install the reviewed script at `/var/lib/mountguard-trial/generator` as root, mode 0700. Its filesystem must allow execution. Run the check again. Expect `staged=true` and `registered=false` on a fresh noexec host. If both locations prohibit execution, stop. Never weaken the host's mount options.
4. In the maintenance window stop the old timer or path trigger, drain jobs, exclude concurrent changes and leave boot links intact. Verify the runtime entry is unused, including dangling symlinks. In linked mode register the script with an absolute symlink from the entry to the executable. In **direct mode** install the reviewed root-owned script at the entry itself, mode 0755. Only use the trusted runtime directory. Never put the script or link in a persistent generator search path.
5. Repeat the placement check, require `staged=true` and `registered=true`, then reload systemd. The [generator](https://man7.org/linux/man-pages/man7/systemd.generator.7.html) emits early masks ahead of local definitions in the [unit search path](https://man7.org/linux/man-pages/man5/systemd.unit.5.html). Verify every competitor is masked and inactive, recheck jobs and perform a restricted audit. Roll back on any failure. Only then start the separate runtime controller. Confirm a single owner, unchanged mount and worker identities and application health. Keep the link and executable intact across daemon reloads.
6. **Roll back** by stopping the controller and checking that all its processes and jobs exited. Withdraw its runtime unit. If storage is unsafe, keep recovery suspended and investigate from the console. Otherwise remove only the verified runtime entry and reload systemd. Confirm the original files, links and unit paths, restore previously active triggers and verify their next runs. Expect the original ownership blockers again. In linked mode remove the matching backing file only after confirming rollback.

After reboot the runtime entry, generated masks and runtime controller disappear together. A backing script outside the generator search path remains inert. The original boot policy must handle startup and late devices. A controller crash without reboot leaves runtime masks in effect and requires operator intervention. For an upgrade, finish the old trial first, review the new policy and regenerate the script.

## Shared mounts and host-owned teardown

Use `wait_for_release = true` under `[mounts.recovery]` when the host is responsible for removing the old mount. Set `escalate_after_secs` to a finite deadline and leave `cleanup_stale` off. These settings are mutually exclusive. Check [mount propagation](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html) across all affected namespaces before enabling any mount operation.

1. While a stale mount remains, the controller waits for host teardown. It never changes propagation, isolates the root mount or detaches a busy volume. Only an explicitly authorized [Docker drain](docker-drain.md) may signal surviving tasks. If the host cannot complete teardown, the deadline pauses automatic attempts for operator review.
2. After the path disappears, the controller checks for remaining aliases to the previously observed device, nested mounts, dependent groups that have not stopped, old references and incomplete process scans. A controller that starts with a missing mount may lack the previous device number. Keep the state directory on independent storage.
3. Only after release can [ordinary recovery](recovery.md) probe and mount the returning volume. The release checks run again before mounting. A new mount under a shared parent can propagate to peers. Confirm that this is intended. Direct stale cleanup still refuses shared topology.

Use procfs permissions appropriate to the host. The hardened recovery unit may lack permission to inspect other users' processes. Review those limits in a disposable environment before deployment. Do not grant privileges to the observation service. A dry run skips live group and process checks.

If Docker leaves rootfs overlays under the lost mount, a separate [overlay cleanup policy](docker-drain.md#leftover-docker-overlays) can handle that specific topology after the device returns. The default is still to wait.

## Reuse an existing systemd group

Declare the exact target name and all its members. Set `custom_target = true` for a local target outside the default `mountguard-*.target` convention. The loaded fragment must match the exact name under `/etc/systemd/system` or `/run/systemd/system`. Vendor fragments, aliases, reserved system targets and membership mismatches are refused. Use dedicated workload groups and review indirect dependencies, including any units the group can unmount.

The normal [group checks](advanced-recovery.md#recover-a-workload-group) still apply. The union of Wants and Requires and the ConsistsOf set must each match the configured members. For storage-bound recovery, the group itself also needs [BindsTo and After](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html) for each configured mount unit. Use `systemd-escape --path --suffix=mount /mnt/archive` to check the unit name for a path.

### Resume a group stopped during storage loss

Enable `resume_after_loss = true` only on a managed, verified systemd group. This selects host-controlled stops. Run the controller with `--manage-services` to authorize starts. The standard observation service and the packaged recovery unit leave service management off. For an approved combined controller, review [80-mountguard-manage.conf](../packaging/systemd/80-mountguard-manage.conf) before adding it to the recovery unit's drop-in directory. It replaces the command and authorizes every explicitly managed workload. Check for conflicting local overrides.

1. While storage matches, MountGuard must observe the target and all members active. A watcher that starts with missing storage can only reuse previously recorded evidence. See [same-boot Docker recovery](docker-drain.md#restart-during-a-storage-outage).
2. A bound mount can wait for worker shutdown while still present. If the group stops during that interval, a waiting or running stop job for the exact required mount can preserve prior evidence across polls. A standalone group stop observed with storage present and no matching job clears the evidence. A pending job alone never authorizes a start. MountGuard must observe actual absence, the same activation timestamp, exact membership, matching bindings and a fresh storage check. A wrong device, read-only state or inspection gap cannot establish a new handoff.
3. After every required mount matches again, MountGuard rechecks the inactive group and timestamp and consumes permission before requesting one start. A changed activation, partial stop, missing timestamp or failed start requires review. `--state-dir` preserves an already confirmed handoff across a controller restart in the same boot. A manager that unloads inactive units can lose timestamp evidence.

This policy infers a stop from observations. Systemd does not establish the operator's intent through these properties. A manual stop coinciding with disk loss can qualify. Suspend management before intentional maintenance. If the host already starts the group, leave this policy off.

### Preserve activation history

Systemd can [unload an inactive target](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#Unit%20Garbage%20Collection) and forget its timestamps. If no independent unit retains it, install the optional [retention template](../packaging/systemd/mountguard-retain@.service) under `/run/systemd/system` for a supervised trial. Reload systemd and start the instance for the exact target, for example `mountguard-retain@archive-stack.target.service`, before starting the controller. The instance uses only `After=%i` to reference the target. It can remain active while the workload is stopped. Confirm the inactive target still has its original nonzero activation timestamp on a replica. Stop and withdraw the instance and template after the trial controller exits.

### Restore a mount-dependent service

A service that requires a bind mount can stop when the mount goes away. Mounting it again does not by itself start that service. For an existing group that includes `archive-log.mount`, an example addition to its `[[services]]` table is

```toml
resume_services = ["archive-sync.service"]
```

Use this only with `resume_after_loss`. The service must be outside the group and have both `Requires=` and `After=` for the same declared mount member. Review its unit and indirect dependencies first. It must accept manual starts and stay active on success. An inactive service at baseline prevents restart evidence. A queued job, failed state, live cgroup or remaining PID during release blocks the handoff. Failed-stop exceptions do not apply to these services.

After verified loss and return, MountGuard includes the named services in the same one-time `systemctl start` invocation as the group. Systemd orders startup according to unit dependencies. Partial success is possible. Check each service and actual application output, especially log persistence. MountGuard does not repeat a consumed start request.

### Graceful worker shutdown

An inactive service may still have child processes. The release checks require no outstanding job, main PID, control PID or reported cgroup for each service member. Review `KillMode=process` and `KillMode=none` on the host. The optional [worker drop-in](../packaging/systemd/90-mountguard-drain.conf) asks systemd to deliver SIGTERM to the service cgroup without a final forced kill. Only test it on a dedicated service after reviewing all its children, timeouts and stop commands. See [systemd.kill](https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html).

Do not apply this example globally or to a shared runtime. Container scopes may live outside the service cgroup. Test the runtime's graceful stop procedure, shim exit, private mount release and data integrity on a replica. If cleanup hangs or fails, leave control paused and investigate. For supported Docker systems, review [manual and unattended drain](docker-drain.md) separately. Only the matching unattended policy and watcher flag grant the watcher permission to signal processes.

### Failed cleanup

By default a failed member blocks release. Investigate the failed command and make cleanup safe to repeat when possible. For an explicitly reviewed service whose shutdown can report a harmless nonzero exit after its work is complete, a group may set `allow_failed_stops = ["archive-api.service"]`. Keep the list empty if nonzero cleanup could mean lost writes or unfinished work.

Only an exact listed, loaded service in failed state with an exit-code result can qualify. Its main command must have exited normally with status zero. It must have entered active state by the group's activation and left active state at or after that activation. Systemd must report zero main and control PIDs, no control group and no queued job. Missing evidence blocks the exception. The target must still be inactive and every other member must pass its release checks. The exception is limited to release and a previously authorized resume. Health still requires active members. MountGuard never resets failures or overrides systemd rate limits.

Keep host release checks enabled for shared mounts. Inspect the journal, storage references and applications separately. Systemd properties alone cannot establish that cleanup was harmless.

## Before authorizing a cutover

Confirm independent backups and a rollback plan. On a disposable replica test actual service ordering, nested and bind mounts, stale references, late devices, controller restart, application health and intentionally inactive workloads. Check Docker separately with `mountguard orphans` and configured applications with `mountguard health`. Retain startup safeguards and choose one owner for each operation. Never run competing mount controllers on the same volume.
