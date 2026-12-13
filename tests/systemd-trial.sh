#!/bin/bash
# Only on a disposable VM. The manager must see mounts under the test pool.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
mg=$(realpath "$1")
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
dir=$(mktemp -d /run/mgtrial.XXXXXXXX)
cd "$dir"
uuid=$(cat /proc/sys/kernel/random/uuid)
group="stack-$uuid.target"
worker="stack-$uuid.service"
pin="pin-$uuid.target"
legacy="legacy-$uuid.service"
units=/run/systemd/system
original=/etc/systemd/system/$legacy
generator=/run/systemd/system-generators/mountguard-trial
backing=/var/lib/mountguard-trial/generator
for f in "$generator" "$backing" "$original" "$units/$worker" "$units/$pin" "$units/$group"; do
    test ! -e "$f" && test ! -L "$f" || exit 1
done
loop=
watcher=
cleanup() {
    if test -n "$watcher"; then
        kill "$watcher" 2>/dev/null || true
        wait "$watcher" 2>/dev/null || true
    fi
    systemctl stop "$pin" "$group" "$worker" || true
    rm -f "$generator" "$backing" "$original" "$units/$group" "$units/$pin" "$units/$worker"
    systemctl daemon-reload
    if mountpoint -q pool/data; then umount pool/data; fi
    if mountpoint -q pool; then umount pool; fi
    if test -n "$loop"; then losetup -d "$loop"; fi
    rm -f image
}
trap cleanup EXIT
trap 'cat log snapshot 2>/dev/null || true; systemctl show "$worker" --all -p Id -p ActiveState -p Result -p SubState -p ExecMainCode -p ExecMainStatus -p ControlGroup -p MainPID -p ControlPID -p Job -p ActiveEnterTimestampMonotonic -p ActiveExitTimestampMonotonic; systemctl show "$group" -p ActiveState -p ActiveEnterTimestampMonotonic; systemctl show "$legacy" -p LoadState' ERR
mkdir pool
mkdir -m700 state
mount -t tmpfs -o mode=0755,size=4M tmpfs pool
mount --make-shared pool
mkdir pool/data
truncate -s 64M image
mkfs.ext4 -q -U "$uuid" image
loop=$(losetup --find --show "$dir/image")
udevadm settle --timeout=10
test "/dev/disk/by-uuid/$uuid" -ef "$loop"
mount -o nodev,nosuid,noexec "$loop" pool/data
echo "$uuid" >pool/data/proof
sha256sum pool/data/proof >checks
unit=$(systemd-escape --path --suffix=mount "$dir/pool/data")
printf 'UUID=%s %s ext4 defaults,nodev,nosuid,noexec 0 0\n' "$uuid" "$dir/pool/data" >fstab
printf '[Unit]\nWants=%s\nBindsTo=%s\nAfter=%s\n' "$worker" "$unit" "$unit" >"$units/$group"
# Leave the disk mounted across several polls after the target stops.
printf '[Unit]\nPartOf=%s\nAfter=%s\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/bin/true\nExecStop=/usr/bin/sleep 4\nExecStop=/usr/bin/false\n' "$group" "$unit" >"$units/$worker"
printf '[Unit]\nWants=%s\n' "$group" >"$units/$pin"
printf '[Service]\nType=oneshot\nExecStart=/usr/bin/touch %s/restored\n' "$dir" >"$original"
sha256sum "$original" >>checks
cat >policy <<CONFIG
conflict_units = ["$legacy"]
[[mounts]]
name = "volume"
path = "$dir/pool/data"
uuid = "$uuid"
filesystem = "ext4"
[mounts.recovery]
enabled = true
wait_for_release = true
escalate_after_secs = 90
[[services]]
backend = "systemd"
name = "$group"
members = ["$worker"]
mounts = ["volume"]
custom_target = true
manage = true
verify = true
resume_after_loss = true
allow_failed_stops = ["$worker"]
CONFIG
systemctl daemon-reload
systemctl start "$pin"
findmnt -R "$dir/pool"
"$mg" -c policy doctor
"$mg" -c policy health
refused() {
    local rc=0
    "$mg" -c policy watch --manage-services --count 1 >refusal 2>&1 || rc=$?
    test "$rc" = 2
    grep -q 'refusing control' refusal
}
refused
"$mg" -c policy trial-generator --check --json
"$mg" -c policy trial-generator >trial
sh -n trial
mkdir -p /run/systemd/system-generators
mkdir -p -m700 /var/lib/mountguard-trial
install -m700 trial "$backing"
ln -s "$backing" "$generator"
"$mg" -c policy trial-generator --check --json | jq -e '.registered and .staged'
for _ in 1 2; do
    systemctl daemon-reload
    systemctl show "$legacy" -p LoadState -p FragmentPath
    test "$(systemctl show "$legacy" -p LoadState --value)" = masked
done
if systemctl start "$legacy"; then exit 1; fi
test ! -e restored
# Only share the test mount subtree. Never edit the VM's fstab.
start_watch() {
    : >log
    unshare --mount --propagation unchanged bash -eu -c '
    mount --make-private /
    test "$(findmnt -n -o PROPAGATION -T /etc/fstab)" = private
    test "$(findmnt -n -o PROPAGATION -M pool)" = shared
    mount --bind fstab /etc/fstab
    exec "$1" -c "$2" watch --manage-services --recover --interval 1 --state-dir "$PWD/$3"
    ' bash "$mg" "$1" "$2" >snapshot 2>log &
    watcher=$!
    wait_for 'health verified'
}
stop_watch() {
    kill "$watcher"
    wait "$watcher" || test "$?" = 143
    watcher=
}
wait_for() {
    for _ in {1..200}; do
        if grep -q "$1" log; then return; fi
        kill -0 "$watcher"
        sleep 0.1
    done
    return 1
}
# First prove that this exact failure blocks the default policy.
sed '/^allow_failed_stops/d' policy >strict
mkdir -m700 strict-state
start_watch strict strict-state
systemctl stop "$unit"
wait_for 'waiting for systemd group release'
test "$(systemctl show "$worker" -p ActiveState --value)" = failed
if mountpoint -q pool/data || grep -q 'observed systemd stop' log; then exit 1; fi
stop_watch
echo 'Default policy refused a failed worker'
mount -o nodev,nosuid,noexec "$loop" pool/data
systemctl start "$group"
start_watch policy state
systemctl stop "$unit"
wait_for 'observed systemd stop'
wait_for 'mount command completed'
wait_for 'target: started'
"$mg" -c policy health
sha256sum -c checks
stop_watch
# Losing the runtime generator restores the original unit on reload.
rm "$generator"
systemctl daemon-reload
"$mg" -c policy trial-generator --check --json | jq -e '.registered == false'
refused
systemctl start "$legacy"
test -f restored
sha256sum -c checks
cat log
echo 'Ordered stop, failed cleanup, automatic remount, resume and trial rollback passed'
