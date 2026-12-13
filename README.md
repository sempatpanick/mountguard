# MountGuard

Check whether a Linux mount points to the storage you expect.

An empty `/srv` directory can still exist after a USB SSD disappears. A script that checks only for the directory can then write backups to the root filesystem. MountGuard checks for an exact mount and compares the filesystem type, UUID mapping, block device and read-only flags.

```text
$ mountguard -c config.toml doctor
external-ssd  /srv  Missing  no mount at this exact path
  expected  ext4  UUID=12345678-abcd-4321-9876-abcdef123456
  observed  -  device=-  mode=-
```

**v0.1.0 is a read-only, one-shot diagnostic tool for local ext4 and XFS volumes.** It never remounts storage, repairs a filesystem, or restarts a service. A match describes the metadata at inspection time. The disk can still be unresponsive or disconnect after the check.

## Try it

Build from source with stable Rust on Linux.

```sh
cargo build --locked --release
./target/release/mountguard --version
./target/release/mountguard -c examples/mountguard.toml config validate
```

Run the binary in the same mount namespace as the workload. If you downloaded a Linux archive, use `./mountguard` from its extracted directory. The examples below assume `mountguard` is on your PATH.

1. Run `lsblk -f` and identify the expected disk independently. Use its filesystem UUID, not its partition UUID.
2. Copy `examples/mountguard.toml` to a new `config.toml`. Edit the name, path, UUID and filesystem.
3. Validate the file, then compare it with the running system.

```sh
mountguard config validate -c config.toml
mountguard doctor -c config.toml
mountguard status -c config.toml --json
```

Configuration validation works on Windows too. Live diagnostics require Linux with procfs, sysfs and udev device links. An unprivileged account with read access to this metadata is sufficient.

## Commands

| Command | Result |
| --- | --- |
| `init` | Print an example TOML file to stdout |
| `config validate` | Check syntax and constraints offline |
| `status` | List all configured mounts |
| `check` | Print only issues in text mode |
| `doctor` | Show expected identity and observed flags and device number |

Use `-c FILE` or `--config FILE` to override `/etc/mountguard/config.toml`. Add `--json` to any command except `init`. All three diagnostic commands return the same JSON schema.

| Exit | Meaning |
| --- | --- |
| 0 | Command succeeded. For diagnostics, every mount matched. |
| 1 | At least one mount failed a check or could not be verified. |
| 2 | Invalid arguments, bad configuration, unsupported system or unreliable mount table. |

## Development

See the [configuration reference](docs/configuration.md), [architecture](docs/architecture.md), [contributing guide](CONTRIBUTING.md) and [security policy](SECURITY.md).

The next milestone is a monitor that records state changes. Automated recovery is outside the scope of v0.1.0.

[MIT license](LICENSE)
