# Run MountGuard at boot

The included service watches the host mount table under an unprivileged account. It stays running when a watched mount disappears. Store the binary and configuration on the root disk so both remain accessible during a storage outage.

## First installation

These commands assume a Linux host with systemd and `useradd`, a verified release archive extracted into the current directory, and a new installation. For a source build, substitute `target/release/mountguard` for `./mountguard`.

Create a local `config.toml` from [the example](../examples/mountguard.toml). Set the filesystem UUID, path and filesystem type from a trusted device inventory or the system's mount configuration. Check the [configuration reference](configuration.md) if the expected disk is missing.

```sh
./mountguard config validate -c config.toml
./mountguard doctor -c config.toml
```

Review the result before enabling the service. On a fresh installation, create the service account and install the files.

```sh
sudo useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin mountguard
sudo install -m 0755 ./mountguard /usr/local/bin/mountguard
sudo install -d -o root -g mountguard -m 0750 /etc/mountguard
sudo install -o root -g mountguard -m 0640 config.toml /etc/mountguard/config.toml
sudo install -m 0644 packaging/systemd/mountguard.service /etc/systemd/system/mountguard.service
sudo systemd-analyze verify /etc/systemd/system/mountguard.service
sudo systemctl daemon-reload
sudo systemctl enable --now mountguard.service
```

## Verify operation

```sh
systemctl is-enabled mountguard.service
systemctl is-active mountguard.service
sudo journalctl -u mountguard.service -n 20 --no-pager
sudo -u mountguard /usr/local/bin/mountguard status
```

An active service means the monitor is running. Check the latest report for the mount state. The journal contains the initial snapshot and changes. Silence is normal when the result stays the same. Default checks run every ten seconds and on mount or device link changes.

After editing the configuration, validate it with `sudo -u mountguard /usr/local/bin/mountguard config validate`, then restart only MountGuard with `sudo systemctl restart mountguard.service`. Keep the service in the host mount namespace with access to procfs, sysfs and udev links. Avoid dependencies on the disk being monitored.

To stop monitoring and disable boot startup, run `sudo systemctl disable --now mountguard.service`. This leaves the configuration and watched filesystems in place.
