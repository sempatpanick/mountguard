# Dedicated /srv startup retries

This systemd example is for a host that should always run its configured Docker group. The timer will also restart a deliberately stopped group. Stop the timer and any active reconciliation before maintenance.

The example expects Python 3.11+, the system Docker daemon, a single UUID-backed `/srv` in fstab, `srv-workloads.target` and a single MountGuard group with explicit members and companion services. Every workload must already be bound to the device and mount and ordered after a storage verification unit. Configure `conflict_units`, persistent drain, workload tracking, reconnect waiting and continuous retries in `/etc/mountguard/recovery.toml`. Run the recovery watcher with its own independent state under `/var/lib/mountguard-recovery`.

Install `reconcile.py` and the matching executable named `mountguard` in `/usr/local/lib/mountguard/srv-recovery/` as root-owned executable files. Install both units in `/etc/systemd/system/`. Retire any previous boot script before enabling `mountguard-boot.timer`. The timer runs after boot and 45 seconds after each completed check.

The first activation can request the fstab mount when there is no previous device or group activation. The watcher owns live remounts. The timer waits for MountGuard to verify storage and finish pending recovery before starting the group. After a Docker daemon change, it checks previously recorded full IDs for containers left exited with code 255 and a restart policy of `always` or `unless-stopped`. It retries one such container per pass. It records changes to the verified inventory in `last-healthy-containers.json` independently of the watcher's signal and stop records.

Check `journalctl -u mountguard-boot -u mountguard-recovery`, the current mount and Docker health after an outage. Storage identity failures, busy mounts and unsafe teardown still require investigation.
