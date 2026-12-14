# How a check works

MountGuard performs one inspection per diagnostic command or repeats it in the foreground with `watch`. Mount checks require no daemon or Docker socket. Only `watch` can write optional event history, send Discord alerts or perform explicitly enabled service or storage actions.

1. `config.rs` validates the entire file before the first diagnostic read. It treats Linux paths as strings so offline validation also works on Windows.
2. `linux.rs` reads `/proc/self/mountinfo` in the current mount namespace. `mountinfo.rs` parses the mount and parent IDs, device numbers, root, mount point, filesystem type and both sets of options. Decoding path escapes as bytes avoids lossy string comparisons.
3. The lookup walks the target's prefixes from `/`. An ancestor alone cannot satisfy a check. Multiple entries at one prefix or a broken parent chain are ambiguous. A subdirectory bind mount also yields `unknown`.
4. `diagnostics.rs` checks the filesystem type and calls a device lookup supplied by the host. The Linux implementation looks for `/sys/dev/block/MAJOR:MINOR` and follows the expected UUID link to a block device. It compares the device node's `st_rdev` with the mounted device number. Display names like `/dev/sda1` can change.
5. Once identity matches, either a read-only mount flag or a read-only superblock flag causes `read_only`. Only positive evidence for every configured mount permits exit 0.
6. For configured [disk probes](configuration.md#disk-io-health), `io_probe.rs` runs the same executable in a child process. The worker pins a regular file with `O_PATH`, checks its mount ID against mountinfo and reopens the descriptor for one aligned direct read. The controller limits each worker by elapsed time. It rechecks identities after probing.
7. The CLI reads the mount table again. A change anywhere in the table invalidates the snapshot. One-shot commands return exit 2. A busy namespace may require a retry.

`watch` retains the previous inspection result in memory. It compares complete reports, including device numbers and flags, so a device change is visible even if the state still matches. Snapshot errors are events and polling continues. Configuration errors stop the process before polling begins.

Before inspecting, the monitor opens a separate descriptor for mount table notifications and registers an inotify watch on `/dev/disk/by-uuid`. Linux mount changes and udev link changes wake the monitor early. A delay of up to 200 ms combines bursts before the next inspection. The monitor discards queued events, reopens the watches and checks current metadata. Events never determine identity. The interval timer covers lost events and unavailable watches, including a missing UUID directory.

`events.rs` tracks each mount by its unique configuration name. A changed device number still appears in stdout, but only state transitions create history entries and alerts. A failed inspection opens a separate gap and preserves each mount's last known state. An incident ends only on a verified match. Durations use a monotonic clock within the current process.

`discord.rs` queues messages for a single worker, preserving order without making inspection wait on HTTPS. The worker passes a validated Discord URL and JSON to curl over stdin. It discards the response body and reports only transport failures or numeric HTTP status. [Delivery limits](configuration.md#watch-events) apply.

## Service dependencies

`discovery.rs` queries the selected local backends only on `discover`. The optional timer publishes a JSON inventory separately from the watcher so Docker outages cannot block observation. The watcher combines discovered labels by mount path with configured service targets by mount name. A change to the labels refreshes stdout. Mount notifications use the current labels when the mount changes state.

`protection.rs` handles the [explicit control policy](services.md#opt-in-control) independently of the inventory. Each service has one incident across all its required mounts. A fresh inspection gates each stop and start. Optional checkpoints preserve confirmed stops within the same boot. The [handoff policy](migration.md) can also record a systemd stop during a verified storage loss. An inspection error cannot clear ownership or trigger recovery.

## Recovery scheduling

The [recovery controller](recovery.md) runs after change reporting and optional service protection on every regular inspection, including duplicates. A monotonic deadline for each mount can shorten the next polling interval. Early device events cannot bypass the deadline. A probe or mount attempt triggers another inspection before waiting or returning an exit code. This verification can emit state changes and resume eligible services. It never launches another attempt.

## Limits

MountGuard trusts the kernel view and the local udev database. Cloned UUIDs, stale links and reused device numbers can make those sources misleading. A whole-filesystem bind mount can resemble a direct mount. Containers may hide devices or expose a different namespace.

Metadata alone can look healthy while I/O hangs. An optional marker read samples one block. Even two matching snapshots cannot prevent a change between a check and the next operation. Keep existing service dependencies and storage safeguards in place.

## References

- [Linux mountinfo fields and mount stacking](https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html)
- [Kernel sysfs device-number links](https://docs.kernel.org/filesystems/sysfs.html)
- [Linux device-number helpers](https://man7.org/linux/man-pages/man3/major.3.html)
