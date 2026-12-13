#!/bin/bash
# Opt-in integration test for a disposable systemd VM. No production units.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
binary=$(realpath "$1")
exec unshare --mount --propagation private bash -seu -- "$binary" <<'TEST'
set -o pipefail
mg=$1
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
mount -t tmpfs -o mode=0755 tmpfs /media
dir=$(mktemp -d /media/mg.XXXXXXXX)
cd "$dir"
mkdir data
mkdir -m 700 state
uuid=$(cat /proc/sys/kernel/random/uuid)
group="mountguard-$uuid.target"
worker="mg-$uuid.service"
units=/run/systemd/system
test ! -e "$units/$group"
test ! -e "$units/$worker"
cleanup(){
    systemctl stop "$group" "$worker" || true
    rm -f "$units/$group" "$units/$worker"
    systemctl daemon-reload
    if mountpoint -q data; then umount data; fi
}
trap cleanup EXIT
printf '[Unit]\nDescription=Disposable workload group\nWants=%s\n' "$worker" >"$units/$group"
printf '[Unit]\nDescription=Disposable member\nPartOf=%s\n[Service]\nExecStart=/usr/bin/sleep infinity\n' "$group" >"$units/$worker"
systemctl daemon-reload
systemctl start "$group"
systemctl is-active "$worker"
cat >policy <<CONFIG
[[mounts]]
name = "test"
path = "$dir/data"
uuid = "$uuid"
filesystem = "ext4"

[[services]]
backend = "systemd"
name = "$group"
members = ["$worker"]
mounts = ["test"]
manage = true
verify = true
CONFIG
watch_once(){
    "$mg" -c policy watch --manage-services --state-dir "$dir/state" --count 1
}
rc=0
watch_once || rc=$?
test "$rc" = 1
test "$(systemctl show "$worker" -p ActiveState --value)" = inactive
test -f state/services.json
truncate -s 64M image
mkfs.ext4 -q -U "$uuid" image
mount -o loop,nodev,nosuid,noexec image data
dev=$(findmnt --mountpoint "$dir/data" -nro SOURCE)
test -b "$dev"
# Private UUID links avoid depending on asynchronous udev events.
mount -t tmpfs tmpfs /dev/disk
mkdir /dev/disk/by-uuid
ln -s "$dev" "/dev/disk/by-uuid/$uuid"
watch_once
systemctl is-active "$group"
systemctl is-active "$worker"
"$mg" -c policy health --json | grep -q '"ok":true'
echo 'Live disposable systemd group checks passed'
TEST
