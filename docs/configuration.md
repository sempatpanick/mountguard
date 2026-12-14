# Configuration and results

The default path is `/etc/mountguard/config.toml`. Each `[[mounts]]` entry requires all four fields. The parser rejects unknown keys. Optional [service dependencies](services.md) use separate `[[services]]` entries.

```toml
[[mounts]]
name = "external-ssd"
path = "/srv"
uuid = "12345678-abcd-4321-9876-abcdef123456"
filesystem = "ext4"

[[mounts]]
name = "backup"
path = "/media/Backup Disk"
uuid = "fedcba98-4321-4000-8000-0123456789ab"
filesystem = "xfs"
```

Use these example UUIDs only for offline validation.

- `name` must be unique and contain only ASCII letters, digits, dots, underscores or hyphens.
- `path` must be a unique, absolute Linux mount point as shown in the mount table. Use its real location. Symlinks are never expanded. Spaces and `/` are accepted. Control characters, duplicate separators, dot components and trailing separators below root are rejected.
- `uuid` must have 8-4-4-4-12 hexadecimal digits. MountGuard converts it to lowercase for lookup under `/dev/disk/by-uuid`. The same filesystem can be checked at multiple paths.
- `filesystem` must be `ext4` or `xfs`. Each check expects the filesystem root and read-write flags.
- `io_timeout_secs` is optional. An integer from 1 through 30 enables a direct read on this volume. Omit the field for metadata-only checks.

An optional [recovery policy](recovery.md) belongs in `[mounts.recovery]` directly after its `[[mounts]]` entry. An enabled policy requires a unique UUID and a non-root target. Configuration validation reports the number of enabled policies as `recoverable` when nonzero. It does not check devices, directories or fstab. See [advanced recovery](advanced-recovery.md) for stale cleanup, orphan checks, deadlines, persistent state, groups and application probes.

## Disk I/O health

Start with the probe omitted. Independently confirm the disk UUID, mount point and filesystem. In a maintenance window, check the metadata and create a file containing exactly 4096 uppercase ASCII M bytes on that volume. This example assumes a trusted, root-controlled `/srv`. Stop if the check fails, the disk is unstable or the file already exists.

```bash
set -eo pipefail
mountguard -c config.toml check
findmnt --mountpoint /srv -o TARGET,SOURCE,FSTYPE,UUID
printf '%4096s' ' ' | tr ' ' M | sudo dd of=/srv/.mountguard-probe oflag=excl conv=fsync
sudo chmod 0444 /srv/.mountguard-probe
```

Add `io_timeout_secs = 3` under the relevant `[[mounts]]` before its recovery table. Validate the file and run `mountguard -c config.toml health --json` with the same credentials as the watcher. That user needs directory traversal and marker read access. Review [saved recovery state](advanced-recovery.md#checkpoint-state-and-pause-for-review) before changing the policy. Restart the watcher to load it.

Each matching read-write mount gets a separate worker. Workers request Linux `O_DIRECT` and compare the entire block. MountGuard never creates or rewrites the marker. Normal access-time updates depend on mount options. A sleeping drive may wake up. Choose the interval and deadline with that latency in mind. Linux, virtual disks and controller caches can still affect the read. This test cannot establish write durability, detect all media failures or guarantee the next operation will succeed.

The timeout covers each probe, including file lookup. Scans run probes concurrently and recheck mount metadata before accepting the results. A worker blocked in kernel I/O can survive a kill request. While it remains, the same watcher reports a timeout and skips new probes for that volume. Separate invocations and watcher restarts do not share that limit. Keep the executable, controller state and logs on independent storage.

`health` includes a `mounts` array for configured probes and the existing `services` array. With probes enabled, `config validate --json` adds an `io_probes` count. Watch history and Discord use the same failure and recovery transitions as other mount states. Both failure states block managed starts and successful health checks. Neither authorizes recovery actions on its own. A subsequent verified read clears the incident.

## Host-wide settings

Put these optional keys before the first TOML table. Both are off by default.

| Key | Default | Effect |
| --- | --- | --- |
| `use_inspector` | `false` | Use the [systemd inspector](migration.md#inspect-across-users) for audit and live `wait_for_release` scans. |
| `conflict_units` | `[]` | Require each listed [competing unit](migration.md#guard-recovery-ownership) to be masked and inactive for control. Use unique, exact service, path or timer names. |

Changing either setting changes the [checkpoint policy](advanced-recovery.md#checkpoint-state-and-pause-for-review). Review any saved incidents before a change. Omitted settings preserve the v0.7 policy representation.

## Systemd group release

In a managed, verified systemd target with `resume_after_loss = true`, the optional `allow_failed_stops` list defaults to empty. Each entry must name a unique `.service` member of that target. The [release checks](migration.md#failed-cleanup) still apply. Socket and mount failures always block release. Enabling an exception changes the saved policy. Omitting it preserves the v0.8 checkpoint representation.

## JSON

Example from `mountguard check -c config.toml --json` with one missing volume (exit 1).

```json
{
  "ok": false,
  "mounts": [
    {
      "name": "external-ssd",
      "path": "/srv",
      "expected_uuid": "12345678-abcd-4321-9876-abcdef123456",
      "expected_filesystem": "ext4",
      "filesystem": null,
      "device": null,
      "read_only": null,
      "state": "missing",
      "detail": "no mount at this exact path"
    }
  ]
}
```

Reports preserve configuration order. Branch on `state` and the exit code. The human-readable `detail` can change. A null observed field means that information was unavailable. A primary identity error takes priority over a simultaneous read-only condition. The `read_only` field captures the latter when known.

| State | Interpretation | First investigation |
| --- | --- | --- |
| `matched` | Type and device match, flags indicate read-write and any enabled read succeeded | Investigate application errors or other regions of the disk |
| `io_error` | Marker validation, worker execution or direct read failed | Check marker location, size, contents, permissions, direct I/O support and kernel logs |
| `io_timeout` | The probe exceeded its deadline | Check storage latency, outstanding tasks and kernel logs before intervening |
| `missing` | No exact mount | Compare the path and namespace with `findmnt --mountpoint /srv` |
| `wrong_filesystem` | Different filesystem at this path | Check the intended filesystem and mount configuration |
| `wrong_device` | The UUID link identifies a different device | Compare device numbers with `lsblk -o NAME,MAJ:MIN,UUID` |
| `read_only` | Identity matches, at least one read-only flag is set | Check mount options and kernel logs |
| `device_missing` | The mounted device number is absent from sysfs | Check device visibility, kernel logs and disconnect history |
| `unknown` | Identity or mount visibility cannot be established | Review the detail, namespace, permissions and UUID link |

With `--json`, configuration and runtime errors produce an `error` string on stdout and exit 2. Argument parsing errors use standard CLI diagnostics on stderr. Never treat empty stdout alone as success.

## Watch events

For foreground monitoring, pass either or both options to `watch`. The packaged service configures history automatically.

- `--history-dir DIR` appends one JSON object per line to `events.jsonl` in an existing private directory. Use one writer per directory. Keep it on the root disk, outside the volume being monitored. Before a write would exceed 1 MiB, the current file replaces `events.jsonl.1`. The next entry starts a new file.
- `--discord-webhook-file FILE` or `MOUNTGUARD_DISCORD_WEBHOOK_FILE` selects a private file containing only a text channel webhook URL of the form `https://discord.com/api/webhooks/ID/TOKEN`. Supply a file path, never the URL itself, on the command line. Restart the watcher after replacing the file. Use [the helper](systemd.md#discord-alerts) for systemd.

History starts with `started` and the initial state of each mount. Later entries record mount state changes, `inspection_failed` and `inspection_resumed`. Timestamps use Unix seconds. For example, a device can return after 45 seconds.

```jsonl
{"timestamp":1797100000,"event":"mount","name":"external-ssd","path":"/srv","state":"device_missing"}
{"timestamp":1797100045,"event":"mount","name":"external-ssd","path":"/srv","state":"matched","downtime_seconds":45}
```

Downtime measures elapsed time from the first observed non-matching state to a verified match. It includes inspection gaps and time spent in other non-matching states. Restarting the watcher resets timing and duplicate suppression. Inspection resumption alone never means a mount recovered.

Discord receives startup and inspection events, initial problems, subsequent state changes and recoveries. Healthy initial mounts stay quiet. Messages include mount names, paths and any dependency labels. Service actions, recovery attempts and previews also produce events. No filesystem UUIDs or raw diagnostics are included. Use a channel whose members may see these details.

Delivery requires `/usr/bin/curl` with HTTPS support and system CA certificates. The worker requests [Discord confirmation](https://docs.discord.com/developers/resources/webhook#execute-webhook) and allows up to two retries for transient failures. A timeout after delivery can result in duplicates. Up to 64 messages can wait in memory. A full queue drops new alerts. Bounded watches drain the queue on normal exit. Shutdown may lose pending alerts. History is independent of delivery and never replayed. History errors, invalid webhooks and delivery errors go to stderr without changing diagnostic exit codes or the JSON snapshot format.
