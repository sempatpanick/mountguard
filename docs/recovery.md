# Recovering a missing filesystem

Recovery is off by default. Use it for a trusted local ext4 or XFS disk that may disappear and later return to an **empty, unmounted directory**. A stale mount whose device has vanished still occupies its path. Ordinary recovery leaves it alone. [Optional stale cleanup](advanced-recovery.md) requires a separate flag and policy. Read-only, wrong, hidden and ambiguous mounts are always refused. MountGuard never forces a remount, formats a disk, runs fsck or resets a USB controller.

A read-write mount can replay a journal and change disk contents. Back up important data and investigate unreliable hardware. Keep one recovery manager per target. Leave this feature disabled where another service already manages reconnection.

## Prepare the host

1. Identify the filesystem UUID and type independently using `lsblk -f`. Verify that the filesystem UUID is unique, including across cloned disks. A UUID is not authentication.
2. Review the existing [fstab entry](https://man7.org/linux/man-pages/man5/fstab.5.html). Recovery requires one exact `UUID=...` entry with the configured path and type. Use `\040` for spaces in fstab and literal spaces in TOML. MountGuard never edits fstab.
3. The target and all its ancestors must be real, root-owned directories without group or other write access. The target must already exist. The root filesystem cannot be a recovery target. Declare any parent volumes in the same config so that recovery can check them first.
4. Use the host mount namespace with procfs, sysfs, udev UUID links, GNU `/usr/bin/timeout`, util-linux `/usr/sbin/blkid` and `/usr/bin/mount`. Keep the binary, config, lock and logs independent of the target. Protect configuration files from untrusted writers.

The supported fstab flags are `defaults`, `rw`, `auto`, `nofail`, `noatime`, `nodiratime`, `relatime`, `strictatime`, `lazytime`, `nosuid`, `nodev`, `noexec`, `sync`, `dirsync`, `discard`, `errors=remount-ro`, `x-systemd.device-bound`, `x-systemd.rw-only` and `x-systemd.device-timeout=...`. Other options, including `ro`, `noauto`, bind mounts and automounts, block recovery. Preserve your existing storage policy if its options are unsupported.

## Configure and preview

Start from [the sample](../examples/recovery.toml) or append this section to the relevant `[[mounts]]` entry. An omitted section or omitted `enabled` leaves that mount disabled.

```toml
[mounts.recovery]
enabled = true
max_attempts = 3
initial_delay_secs = 5
max_delay_secs = 60
```

```sh
mountguard config validate
mountguard watch --dry-run --count 1
```

The preview checks metadata, fstab and directory conditions without probing raw devices, mounting storage or controlling services. It reports a plan or a reason for refusing a missing mount on stderr. A healthy mount needs no action. Exit 1 means a mount did not match. Config validation works offline and cannot establish readiness. Dry runs may still produce history and Discord events if those outputs are configured.

## Run a dedicated recovery process

Use either the foreground command or the separate systemd unit. The standard unprivileged watcher can continue observing and sending alerts. Its command line and permissions do not change.

```sh
sudo mountguard watch --recover
```

For automatic startup, after reviewing the config and installing the binary, run these commands from the release directory. The recovery unit starts immediately and can change host mounts.

```sh
sudo install -m 0644 packaging/systemd/mountguard-recovery.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now mountguard-recovery.service
sudo journalctl -u mountguard-recovery.service -n 30
```

To stop future attempts, run `sudo systemctl disable --now mountguard-recovery.service`. This leaves mounted filesystems in place. The recovery unit writes its own history under `/var/lib/mountguard-recovery`. The normal watcher's Discord integration reports mount transitions. To send detailed attempt events directly, configure a webhook file on the recovery process as described in [watch events](configuration.md#watch-events). Avoid duplicate notifications by configuring a single sender.

## How a decision works

- Only `watch --recover` with an enabled policy and an exclusive `/run/mountguard-recovery.lock` can perform a mount. Service management is a [separate opt-in](services.md). No discovery label enables recovery.
- A missing UUID link waits for the device without spending attempts. Recovery refuses an occupied device, any mount at or below the target, a nonempty directory, a nonmatching configured ancestor or an unstable mount table.
- The first eligible attempt starts immediately. MountGuard [probes the device directly](https://man7.org/linux/man-pages/man8/blkid.8.html) and requires the exact UUID and type. It rechecks the device, fstab and target before asking the local mount tool to mount read-write with the approved flags. External filesystem helpers are disabled.
- The watcher inspects again after the attempt, even on the last counted poll. Only verified identity, filesystem and read-write flags produce a match. A successful command alone never reports recovery. The extra verification does not consume another `--count` iteration.
- Each probe consumes one attempt. Configure 1–10 attempts and delays from 1 to 3600 seconds with the initial delay no greater than the maximum. With the example policy, a failed attempt waits at least 5 seconds, then 10 seconds after the second. The delay doubles up to the cap. Repeated events and inspection gaps do not reset the budget.
- Exhaustion requires manual investigation. A verified match clears the incident. The packaged recovery service persists budgets under /var/lib/mountguard-recovery. Foreground commands use memory unless you specify `--state-dir`. Review [checkpoint and escalation behavior](advanced-recovery.md) before changing a live policy.

The checks are sequential. Each external command has a 30-second timeout and a two-second termination grace period. A kernel I/O stall can outlast that timeout. Other processes can change disk or mount state between checks. MountGuard cannot guarantee I/O health, coordinate unrelated recovery tools or detect every storage race.
