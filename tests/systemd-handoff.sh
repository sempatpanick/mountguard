#!/bin/bash
# Requires a disposable systemd VM. The manager must see the loop mount.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
mg=$(realpath "$1")
drain=$(realpath packaging/systemd/90-mountguard-drain.conf)
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
dir=$(mktemp -d /run/mgtest.XXXXXXXX)
cd "$dir"
mkdir data
mkdir -m 700 state
uuid=$(cat /proc/sys/kernel/random/uuid)
group="archive-$uuid.target"
worker="archive-$uuid.service"
pin="fixture-$uuid.target"
units=/run/systemd/system
unit=$(systemd-escape --path --suffix=mount "$dir/data")
for name in "$group" "$worker" "$pin"; do test ! -e "$units/$name"; done
test ! -e "$units/$worker.d"
loop=
watcher=
cleanup() {
    if test -n "$watcher"; then
        kill "$watcher" 2>/dev/null || true
        wait "$watcher" 2>/dev/null || true
    fi
    systemctl stop "$pin" "$group" "$worker" || true
    rm -f "$units/$worker.d/90-mountguard-drain.conf"
    rmdir "$units/$worker.d" || true
    rm -f "$units/$group" "$units/$worker" "$units/$pin"
    systemctl daemon-reload
    if mountpoint -q data; then umount data; fi
    if test -n "$loop"; then losetup -d "$loop"; fi
    rm -f image
}
trap cleanup EXIT
trap 'cat log snapshot 2>/dev/null || true; systemctl show "$group" -p Id -p After -p BindsTo -p Wants -p ConsistsOf -p ActiveState -p ActiveEnterTimestampMonotonic || true' ERR
truncate -s 64M image
mkfs.ext4 -q -U "$uuid" image
loop=$(losetup --find --show "$dir/image")
udevadm settle --timeout=10
test "/dev/disk/by-uuid/$uuid" -ef "$loop"
mount -o nodev,nosuid,noexec "$loop" data
printf '[Unit]\nDescription=Local storage workload group\nWants=%s\nBindsTo=%s\nAfter=%s\n' "$worker" "$unit" "$unit" >"$units/$group"
cat >worker.sh <<'WORKER'
#!/bin/bash
set -eu
cd "$(dirname "$0")"
(
    trap 'touch drained; exit 0' TERM
    touch child-ready
    while :; do sleep 1; done
) &
wait
WORKER
printf '[Unit]\nDescription=Disposable worker\nPartOf=%s\n[Service]\nExecStart=/bin/bash %s/worker.sh\nKillMode=process\n' "$group" "$dir" >"$units/$worker"
mkdir "$units/$worker.d"
cp "$drain" "$units/$worker.d/"
# Keep the inactive target loaded so the manager retains activation evidence.
printf '[Unit]\nDescription=Hold fixture references\nWants=%s\n' "$group" >"$units/$pin"
systemctl daemon-reload
systemctl start "$pin"
systemctl is-active "$worker"
test "$(systemctl show "$worker" -p KillMode --value)" = control-group
test "$(systemctl show "$worker" -p SendSIGKILL --value)" = no
cat >policy <<CONFIG
[[mounts]]
name = "archive"
path = "$dir/data"
uuid = "$uuid"
filesystem = "ext4"

[[services]]
backend = "systemd"
name = "$group"
members = ["$worker"]
mounts = ["archive"]
custom_target = true
manage = true
verify = true
resume_after_loss = true
CONFIG
wait_for() {
    for _ in {1..100}; do
        if grep -q "$1" log; then return; fi
        sleep 0.1
    done
    return 1
}
"$mg" -c policy watch --manage-services --interval 1 --state-dir "$dir/state" >snapshot 2>log &
watcher=$!
wait_for 'health verified'
test -f child-ready
systemctl stop "$unit"
test -f drained
echo 'Dedicated worker child acknowledged graceful shutdown'
test "$(systemctl show "$worker" -p ActiveState --value)" = inactive
wait_for 'observed systemd stop'
kill "$watcher"
wait "$watcher" || test "$?" = 143
watcher=
mount -o nodev,nosuid,noexec "$loop" data
"$mg" -c policy watch --manage-services --count 1 --state-dir "$dir/state"
systemctl is-active "$group"
systemctl is-active "$worker"
"$mg" -c policy health --json | grep -q '"ok":true'
# Standalone stop during a healthy poll must revoke the prior witness,
# even if the disk disappears later in the same controller lifetime.
: >log
"$mg" -c policy watch --manage-services --interval 1 --state-dir "$dir/state" >snapshot 2>log &
watcher=$!
wait_for 'health verified'
systemctl stop "$group"
wait_for 'waiting for verified systemd state'
systemctl stop "$unit"
sleep 2
mount -o nodev,nosuid,noexec "$loop" data
wait_for 'health check failed'
if grep -q 'observed systemd stop' log; then exit 1; fi
kill "$watcher"
wait "$watcher" || test "$?" = 143
watcher=
# It must also stay down on a new controller start.
rc=0
"$mg" -c policy watch --manage-services --count 1 --state-dir "$dir/state" || rc=$?
test "$rc" = 1
test "$(systemctl show "$worker" -p ActiveState --value)" = inactive
echo 'Live systemd loss handoff and intentional stop checks passed'
