# Configuration and results

The default path is `/etc/mountguard/config.toml`. Each `[[mounts]]` entry requires all four fields. The parser rejects unknown keys, including settings for recovery and services.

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
| `matched` | Type and device match, flags indicate read-write | Investigate I/O separately if applications still fail |
| `missing` | No exact mount | Compare the path and namespace with `findmnt --mountpoint /srv` |
| `wrong_filesystem` | Different filesystem at this path | Check the intended filesystem and mount configuration |
| `wrong_device` | The UUID link identifies a different device | Compare device numbers with `lsblk -o NAME,MAJ:MIN,UUID` |
| `read_only` | Identity matches, at least one read-only flag is set | Check mount options and kernel logs |
| `device_missing` | The mounted device number is absent from sysfs | Check device visibility, kernel logs and disconnect history |
| `unknown` | Identity or mount visibility cannot be established | Review the detail, namespace, permissions and UUID link |

With `--json`, configuration and runtime errors produce an `error` string on stdout and exit 2. Argument parsing errors use standard CLI diagnostics on stderr. Never treat empty stdout alone as success.
