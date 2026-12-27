# MountGuard

Monitor Linux storage and automatically recover a disconnected drive and its workloads when it returns.

An empty `/srv` directory can still exist after a USB SSD disappears. A script that checks only for the directory can then write backups to the root filesystem. MountGuard checks for an exact mount and compares the filesystem type, UUID mapping, block device and read-only flags.

```text
$ mountguard -c config.toml doctor
external-ssd  /srv  Missing  no mount at this exact path
  expected  ext4  UUID=12345678-abcd-4321-9876-abcdef123456
  observed  -  device=-  mode=-
```

**MountGuard monitors local ext4 and XFS volumes in observation-only mode by default.** The default check uses metadata. An optional [direct read probe](docs/configuration.md#disk-io-health) can detect a stalled disk even while its mount and UUID still match.

Mount recovery and service control each require explicit configuration and a command-line flag. Stale unmounts require a second opt-in and a previously verified identity. MountGuard never forces an unmount, formats or repairs a filesystem.

## Recover a server after an SSD loses power

For a USB-to-SATA SSD mounted at `/srv`, keep the host's device-bound mount and storage readiness checks. Configure [mount recovery](docs/recovery.md) and [an existing systemd workload group](docs/migration.md#reuse-an-existing-systemd-group). After a witnessed loss and verified shutdown, MountGuard checks the returning filesystem, remounts it and resumes the previously active group. A configured direct read must pass before startup.

For Docker data on that drive, review [persistent recovery and long outages](docs/docker-drain.md#waiting-for-ssd-power-to-return). Keep only one mount recovery controller active. A first boot without an established workload identity still needs a separate boot policy. If the drive keeps disconnecting under load, stabilize the connection and check the filesystem before trying again.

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
| `discover` | List Docker and systemd dependencies for each configured mount |
| `audit` | Check migration readiness, active mount topology and stale process references |
| `trial-generator` | Print a single-boot systemd generator. Use `--check` on Linux to inspect placement without installing it |
| `orphans` | Report suspected Docker and containerd leftovers on the host |
| `drain` | Linux only. [Check, record or manually drain](docs/docker-drain.md) one authorized Docker container after device loss |
| `health` | Check configured disk probes and applications with their required storage |
| `release-overlays` | Preview [guarded Docker overlay cleanup](docs/docker-drain.md#leftover-docker-overlays) on Linux. Applying it requires pinned identities and `--apply` |
| `watch` | Print the first snapshot and subsequent changes |

Use `-c FILE` or `--config FILE` to override `/etc/mountguard/config.toml`. JSON is available for diagnostics and `trial-generator --check`. Omit `--json` when printing TOML or a generator script.

| Exit | Meaning |
| --- | --- |
| 0 | Command succeeded. For diagnostics, every mount matched. |
| 1 | A mount or configured health check failed, the audit found blockers, or the orphan scan found candidates. |
| 2 | Invalid arguments, bad configuration, unsupported system or unreliable mount table. |

## Detect a stalled disk

Prepare a [4 KiB marker](docs/configuration.md#disk-io-health) on each verified volume you want to test, then set `io_timeout_secs = 3` in its `[[mounts]]` table. Run `mountguard -c config.toml health --json` as the watcher account. A timeout or failed read gives exit 1 and blocks workload restart. A probe failure alone cannot authorize an unmount, service stop or container termination. A successful read covers one block and says nothing about writes.

## Watch for changes

```sh
mountguard watch -c config.toml --interval 5 --json
```

This example checks immediately and then every five seconds (default 10). Changes to the mount table or filesystem UUID links trigger earlier checks. The monitor prints the first snapshot, changes and the first result after an inspection error clears. JSON mode writes one document per line. Repeated identical snapshots and errors stay quiet. Short interruptions between checks can go unnoticed.

Stop with Ctrl+C or add `--count 3` to exit after three checks, including unchanged results. The final check determines the exit code. Both options accept positive integers. Restart to load configuration changes.

To start at boot and log changes to the system journal, follow the [systemd installation guide](docs/systemd.md). The service runs under a dedicated unprivileged account and continues monitoring when storage disappears.

## Discord alerts and local history

The packaged service records mount transitions in `/var/lib/mountguard/events.jsonl`. Discord is off by default. After installing the [systemd service and helper](docs/systemd.md#discord-alerts), run the following on the host.

```sh
sudo /usr/local/sbin/mountguard-discord enable
sudo tail -n 20 /var/lib/mountguard/events.jsonl
```

Paste the webhook URL at the hidden prompt. MountGuard sends a startup message, alerts on mount problems and reports observed downtime on recovery. It never tags users or roles. See [delivery and history details](docs/configuration.md#watch-events) for foreground use and limits.

## Docker and systemd

Run `mountguard discover --docker` or `mountguard discover --systemd` on the host with appropriate read access. Omit both flags to query both sources. Discovery covers all configured mount paths. Add explicit dependencies in TOML for workloads with indirect storage use.

The [service guide](docs/services.md) covers the optional inventory timer, Discord impact reports, dry runs and opt-in service protection. The [multi-mount example](examples/services.toml) works without Docker or systemd for offline validation.

## Recover a missing mount

If an expected disk returns while its mount point is empty, MountGuard can verify the disk and mount it again. The [recovery guide](docs/recovery.md) covers prerequisites, refusal conditions and retry limits. Start with a [separate example configuration](examples/recovery.toml) and preview the policy.

```sh
mountguard -c examples/recovery.toml config validate
mountguard -c examples/recovery.toml watch --dry-run --count 1
```

The example uses a synthetic UUID. Exit 1 is expected if the target is missing. The normal systemd watcher never enables recovery.

## Check migration readiness

For machines running containers, [check private mounts](docs/migration.md#check-other-mount-namespaces) before remounting a disk. A [mount-dependent service](docs/migration.md#restore-a-mount-dependent-service) such as a log writer can resume alongside a verified workload group. Both options are off by default.

For a [temporary handoff](docs/migration.md#single-boot-trial), keep the original boot configuration intact. A reviewed generator can mask only the listed competitors for this boot. The [group restart policy](docs/migration.md#resume-a-group-stopped-during-storage-loss) handles ordered systemd stops. Failed members still block release by default.

With `conflict_units` configured, `audit` also checks where the trial generator could run. Use `sudo mountguard -c proposed.toml trial-generator --check --json` to inspect that choice separately. On hosts with `noexec` on `/run`, the runtime entry can link to a protected executable on independent storage. Keep the mount flags unchanged.

Run `sudo mountguard -c proposed.toml audit --json` before changing recovery owners. Exit 1 indicates blockers. Exit 0 still requires review. The [migration guide](docs/migration.md) covers shared mount propagation, detached working directories and existing systemd groups. The [sample configuration](examples/migration.toml) keeps teardown with the host.

On busy hosts, check the full reference counts and permission errors alongside the sample. The optional [process inspector](docs/migration.md#inspect-across-users) runs separately from the recovery controller. Use [conflict checks](docs/migration.md#guard-recovery-ownership) to prevent control while a declared legacy systemd unit can still run.

## Recover workloads

Use [advanced recovery](docs/advanced-recovery.md) to persist retry limits, set a manual intervention deadline, check for Docker leftovers, or manage a dedicated systemd target. The [example policy](examples/workloads.toml) uses a generic archive volume. Confirm the application separately with `mountguard health`.

If Docker leaves processes behind after device loss, [unattended Docker drain](docs/docker-drain.md#unattended-recovery) can terminate explicitly authorized leftovers before remount and restart. It is disabled by default. Both graceful and forced termination can lose writes. Test with disposable storage before granting this authority.

For a watcher that can restart while the disk is missing, see [persistent Docker recovery](docs/docker-drain.md#restart-during-a-storage-outage) and the [example policy](examples/persistent-drain.toml). By default, automatic drain pauses remounts and managed starts after three distinct losses in ten minutes. Dedicated hosts can opt into [continuous remount retries](docs/docker-drain.md#continuous-remount-retries) with a cooldown. Investigate repeated disconnects even when recovery succeeds.

On a dedicated Docker host, [follow workload changes](docs/docker-drain.md#follow-workload-changes) to recheck recreated containers and changes to the systemd target automatically. Fixed membership remains the default.

## Development

See the [configuration reference](docs/configuration.md), [architecture](docs/architecture.md), [contributing guide](CONTRIBUTING.md) and [security policy](SECURITY.md).

[MIT license](LICENSE)
