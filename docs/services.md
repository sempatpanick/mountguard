# Docker and systemd dependencies

MountGuard can report which workloads depend on a failing filesystem. Discovery, observation and service control are independent. The stock watcher needs no Docker access.

## Find dependencies

Run discovery on the host with the same config as the watcher. Select a single backend if the other is unavailable.

```sh
sudo mountguard discover --docker
mountguard discover --systemd
sudo mountguard discover --json
```

- Docker discovery checks running containers' host-side mount sources and the daemon data directory. A mount containing that directory affects every running container on that daemon.
- Systemd discovery checks loaded system services, including inactive ones. It uses working and root directories, mount path requirements and direct dependencies on mount units. It cannot infer all files opened by a service or paths in arbitrary command arguments. Whitespace in systemd path lists can prevent a match.
- Path comparisons include the mount itself and descendants on component boundaries. They do not resolve symlinks. Nested mounts can both receive the same label. A dependency indicates possible impact.

The command uses `/usr/bin/timeout`, `/usr/bin/docker` with `/var/run/docker.sock`, and `/usr/bin/systemctl` for the local system manager. A failed backend query returns exit 2.

## Optional inventory timer

The timer is for hosts running both Docker and systemd with the [packaged watcher](systemd.md). Keep the cache on the root disk. A separate root job makes read-only queries every five minutes while Docker is active. It publishes a completed inventory by renaming a temporary file. The watcher retains its unprivileged account. Avoid granting it [Docker group membership](https://docs.docker.com/engine/install/linux-postinstall/).

After upgrading the binary, run these commands from the release directory.

```sh
sudo install -m 0644 packaging/systemd/mountguard-discover.service packaging/systemd/mountguard-discover.timer /etc/systemd/system/
sudo install -d -m 0755 /etc/systemd/system/mountguard.service.d
sudo install -m 0644 packaging/systemd/60-mountguard-inventory.conf /etc/systemd/system/mountguard.service.d/
sudo systemctl daemon-reload
sudo systemctl start mountguard-discover.service
sudo systemctl enable --now mountguard-discover.timer
sudo systemctl restart mountguard.service
sudo systemctl status mountguard-discover.timer
sudo journalctl -u mountguard-discover.service -n 10
```

For a foreground watcher, pass `watch --inventory FILE` or set `MOUNTGUARD_INVENTORY` to a trusted `discover --json` file. The timer writes `/var/cache/mountguard-discovery/inventory.json`. Check its modification time for freshness. The watcher reloads it on each check. If the file is missing or malformed, the watcher warns and retains the last inventory it loaded, if any.

Reports and history include a `services` array when dependencies are known. Discord alerts show a count and names, with long lists shortened. Use a channel authorized to see workload names. Inventory changes update watch output without repeating a mount alert. Discovery never authorizes service control.

To stop using the inventory, disable and stop `mountguard-discover.timer`, remove only `60-mountguard-inventory.conf` from the watcher drop-in directory, reload systemd and restart the watcher. The cache remains on disk.

## Explicit dependencies and dry runs

See [the two-mount example](../examples/services.toml). Each `[[services]]` entry names one exact target and all its required mount names. Use a Docker container name or a systemd unit including its `.service` suffix. Dedicated [workload groups](advanced-recovery.md) can also use a `mountguard-*.target` with explicit members. For an existing local target, see [systemd handoff](migration.md). Wildcards and duplicate targets are rejected. The default `manage = false` adds labels only.

To preview a policy, set `manage = true` for the intended targets in a private test config. Use synthetic missing paths to simulate an outage without detaching storage.

```sh
mountguard -c test.toml config validate
mountguard -c test.toml watch --dry-run --count 1
```

Previews appear on stderr and in configured history or Discord output. Dry runs never contact service managers. Exit codes describe storage health. A missing test path returns 1.

## Opt-in control

Keep the packaged watcher in observation mode. For a separate control process, run `mountguard -c reviewed.toml watch --manage-services` with permission to manage the configured targets. Both the flag and `manage = true` on each target are required. Only explicit mount dependencies constrain control. Include every mount needed for startup in a trusted config. Exclude the monitor, its dependencies, storage recovery units and critical host infrastructure. Avoid competing restart policies.

The following steps describe the default policy. With [resume_after_loss](migration.md), systemd owns the stop instead.

1. A missing mount or device, wrong filesystem or device, or read-only state triggers one stop attempt per incident. An inspection gap or unknown state alone triggers no action.
2. MountGuard checks the exact target, rechecks mount metadata and requests a stop only if the target is running. It verifies the stopped state and remembers the Docker ID or systemd unit in memory.
3. Once every listed mount matches, MountGuard checks the target identity and storage again before starting a previously stopped target. Existing inactive services, replaced containers and unconfirmed stops are never automatically started.
4. Review action failures manually. By default a monitor restart loses stop ownership. The optional `--state-dir` preserves confirmed stops across a controller restart within the same boot. Service control alone cannot enable [mount recovery](recovery.md).

Actions run serially and can delay inspections in the control process. MountGuard waits up to 120 seconds for `systemctl start` when resuming a group with `resume_after_loss = true`. Other service commands retain the 30-second limit. If the client times out, the manager may continue a pending job. Check its state before intervening. MountGuard does not retry an ordinary failed start.

Docker stops use [an unlimited daemon grace period](https://docs.docker.com/reference/cli/docker/container/stop/). Systemd applies each unit's stop policy and can affect dependent units. Metadata checks cannot guarantee working I/O or prevent a state change after verification.
