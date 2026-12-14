#!/bin/bash
# Only on a disposable VM. The manager must see mounts under the test pool.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
mg=$(realpath "$1")
retain=$(realpath packaging/systemd/mountguard-retain@.service)
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
dir=$(mktemp -d /run/mgtrial.XXXXXXXX)
cd "$dir"
uuid=$(cat /proc/sys/kernel/random/uuid)
group="stack-$uuid.target"
worker="stack-$uuid.service"
pin="mountguard-retain@$group.service"
companion="sync-$uuid.service"
mirror=$(systemd-escape --path --suffix=mount "$dir/mirror")
legacy="legacy-$uuid.service"
units=/run/systemd/system
original=/etc/systemd/system/$legacy
generator=/run/systemd/system-generators/mountguard-trial
backing=/var/lib/mountguard-trial/generator
for f in "$generator" "$backing" "$original" "$units/$worker" "$units/$pin" "$units/$group" "$units/$mirror" "$units/$companion"; do
    test ! -e "$f" && test ! -L "$f" || exit 1
done
loop=
watcher=
holder=
container=
image_id=
release_container() {
    timeout 20 docker stop --timeout -1 "$container"
    docker rm "$container"
    container=
}
cleanup() {
    if test -n "$container"; then release_container || true; fi
    if test -n "$image_id"; then docker image rm "$image_id" || true; fi
    if test -n "$holder"; then kill "$holder" 2>/dev/null || true; fi
    if test -n "$watcher"; then
        kill "$watcher" 2>/dev/null || true
        wait "$watcher" 2>/dev/null || true
    fi
    systemctl stop "$pin" "$group" "$worker" "$companion" "$mirror" || true
    rm -f "$units/$companion" "$units/$mirror"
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
printf '%4096s' ' ' | tr ' ' M >pool/data/.mountguard-probe
sha256sum pool/data/proof pool/data/.mountguard-probe >checks
unit=$(systemd-escape --path --suffix=mount "$dir/pool/data")
printf 'UUID=%s %s ext4 defaults,nodev,nosuid,noexec 0 0\n' "$uuid" "$dir/pool/data" >fstab
printf '[Unit]\nWants=%s %s\nBindsTo=%s\nAfter=%s\n' "$worker" "$mirror" "$unit" "$unit" >"$units/$group"
mkdir mirror
printf '[Unit]\nPartOf=%s\nRequires=%s\nAfter=%s\n[Mount]\nWhat=%s/pool/data\nWhere=%s/mirror\nOptions=bind\n' "$group" "$unit" "$unit" "$dir" "$dir" >"$units/$mirror"
printf '[Unit]\nRequires=%s\nAfter=%s\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/bin/touch %s/mirror/resumed\n' "$mirror" "$mirror" "$dir" >"$units/$companion"
# Leave the disk mounted across several polls after the target stops.
printf '[Unit]\nPartOf=%s\nAfter=%s\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/bin/true\nExecStop=/usr/bin/sleep 4\nExecStop=/usr/bin/false\n' "$group" "$unit" >"$units/$worker"
cp "$retain" "$units/$pin"
printf '[Service]\nType=oneshot\nExecStart=/usr/bin/touch %s/restored\n' "$dir" >"$original"
sha256sum "$original" >>checks
cat >policy <<CONFIG
conflict_units = ["$legacy"]
[[mounts]]
name = "volume"
path = "$dir/pool/data"
uuid = "$uuid"
filesystem = "ext4"
io_timeout_secs = 3
[mounts.recovery]
enabled = true
wait_for_release = true
check_namespaces = true
escalate_after_secs = 90
[[services]]
backend = "systemd"
name = "$group"
members = ["$worker", "$mirror"]
resume_services = ["$companion"]
mounts = ["volume"]
custom_target = true
manage = true
verify = true
resume_after_loss = true
allow_failed_stops = ["$worker"]
CONFIG
systemctl daemon-reload
systemctl start "$pin"
test "$(systemctl show "$group" -p ActiveState --value)" = inactive
systemctl start "$group"
if "$mg" -c policy health; then exit 1; fi
systemctl start "$companion"
test -f pool/data/resumed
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
systemctl start "$group" "$companion"
rm pool/data/resumed
# A private namespace keeps the old volume mounted without holding an open file.
unshare --mount --propagation private sh -ec 'touch holding; exec sleep 120' &
holder=$!
for i in {1..50}; do test ! -f holding || break; sleep 0.1; done
test -f holding
if test "${3:-}" = --docker; then
    # Use local binaries and their loaders. The only bind source is the
    # disposable ext4 volume.
    mkdir rootfs
    mapfile -t libs < <(ldd /usr/bin/sleep /usr/bin/sha256sum | awk '/=> \// {print $3} $1 ~ /^\/.*[^:]$/ {print $1}' | sort -u)
    cp -L --parents /usr/bin/sleep /usr/bin/sha256sum "${libs[@]}" rootfs
    image_id=$(tar -C rootfs -cf - . | docker import -)
    container=$(docker run -d --init --network none --read-only \
        --mount "type=bind,src=$dir/pool/data,dst=/data,readonly" \
        --workdir /data "$image_id" /usr/bin/sleep 120)
    test "$(docker inspect -f '{{.State.Running}}' "$container")" = true
    docker exec "$container" /usr/bin/sha256sum /data/proof /data/.mountguard-probe >before
    sed -i '/^check_namespaces/a check_orphans = true' policy
    "$mg" -c policy orphans --json | jq -e '.suspected_orphans == []'
fi
start_watch policy state
systemctl stop "$unit"
wait_for 'observed systemd stop'
wait_for 'waiting for old disk mounts or references in other namespaces'
test "$(systemctl show "$companion" -p ActiveState --value)" = inactive
if mountpoint -q pool/data; then exit 1; fi
kill "$holder"
wait "$holder" || test "$?" = 143
holder=
if test -n "$container"; then
    # The private sleep above has now exited. Prove Docker by itself
    # holds the old device, then let the container exit gracefully.
    sleep 2
    test "$(docker inspect -f '{{.State.Running}}' "$container")" = true
    if mountpoint -q pool/data; then exit 1; fi
    dev=$(lsblk -dn -o MAJ:MIN "$loop" | xargs)
    pid=$(docker inspect -f '{{.State.Pid}}' "$container")
    grep -q " $dev " "/proc/$pid/mountinfo"
    jq -nc --arg version "$("$mg" --version | cut -d' ' -f2)" \
        --arg device "$dev" --argjson mount "$(stat -Lc %i /proc/self/ns/mnt)" \
        --argjson pid "$(stat -Lc %i /proc/self/ns/pid)" \
        '{version:$version,devices:[$device],mount_ns:$mount,pid_ns:$pid,check_namespaces:true}' \
        | "$mg" inspect-references | jq -e '.Ok.peer_mount_processes > 0 and .Ok.peer_references > 0'
    timeout 20 docker stop --timeout -1 "$container"
    echo 'Docker held the private bind until graceful stop'
fi
wait_for 'mount command completed'
wait_for 'target: started'
test -f pool/data/resumed
systemctl is-active "$companion"
echo 'Private namespace release, ordering-only retention and companion resume passed'
"$mg" -c policy health
sha256sum -c checks
stop_watch
if test -n "$container"; then
    # Host-managed container startup is independent of the resumed systemd group.
    docker start "$container"
    docker exec "$container" /usr/bin/sha256sum /data/proof /data/.mountguard-probe >after
    cmp before after
    release_container
fi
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
