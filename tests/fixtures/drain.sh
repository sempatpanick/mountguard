# Sourced inside tests/io-loop.sh. Simulate systemd, cgroup metadata and
# Docker RPCs, retaining real pidfds, namespace IDs, procfs and storage.
test "$$" = 1
: "${mg:?}" "${dir:?}" "${marker:?}" "${uuid:?}"
test -f "$marker"
mkdir -m700 upper work state recorded empty
mount -t overlay overlay -o "lowerdir=/usr/bin,upperdir=$dir/upper,workdir=$dir/work" /usr/bin
id=$(printf '%064d' 1)
peer_id=$(printf '%064d' 2)
cp "$MG_TEST_SHIM" containerd-shim-runc-v2
chmod 700 containerd-shim-runc-v2
./containerd-shim-runc-v2 -namespace moby -id "$id" &
shim=$!
sleep 120 &
peer=$!
for _ in $(seq 1 50); do test ! -s init.pid || break; sleep 0.1; done
init=$(cat init.pid)
printf '0::/system.slice/docker-%s.scope\n' "$id" >scope
printf '0::/system.slice/docker-%s.scope\n' "$peer_id" >other
echo '0::/system.slice/containerd.service' >runtime
mount --bind scope "/proc/$init/cgroup"
mount --bind runtime "/proc/$shim/cgroup"
mount --bind other "/proc/$peer/cgroup"
echo active >status
echo 42 >activation
echo "$id running $init" >identity
echo "$dir/data" | tr / - | cut -c2- >unit
# Remove any existing symlinks in the private overlay before writing mocks.
rm -f /usr/bin/docker /usr/bin/systemctl
cat >/usr/bin/docker <<'DOCKER'
#!/bin/sh
case "$*" in
    *LiveRestoreEnabled*) echo false ;;
    *' inspect '*) cat identity ;;
    *) exit 3 ;;
esac
DOCKER
cat >/usr/bin/systemctl <<'SYSTEMD'
#!/bin/sh
set -eu
for unit do :; done
case "$*" in
    *BindsTo,After*)
        echo "BindsTo=$(cat unit).mount"
        echo "After=$(cat unit).mount" ;;
    *Wants,Requires,ConsistsOf*)
        echo 'Wants=docker.service containerd.service docker.socket'
        echo 'ConsistsOf=docker.service containerd.service docker.socket' ;;
    *' show '*)
        echo "Id=$unit"
        echo "ActiveState=$(cat status)"
        echo "ActiveEnterTimestampMonotonic=$(cat activation)"
        echo LoadState=loaded
        echo SubState=dead
        echo Job=
        echo MainPID=0
        echo ControlPID=0
        if test -d "/proc/$(cat init.pid)" && test "$unit" = containerd.service; then
            echo ControlGroup=/system.slice/containerd.service
        else
            echo ControlGroup=
        fi ;;
    *' start -- mountguard-stack.target')
        test ! -d "/proc/$(cat init.pid)"
        cmp proof data/.mountguard-probe
        if test -f interrupt-start; then
            # Lose the replacement mount before the target reaches active.
            mv interrupt-start interrupted
            umount "$PWD/data"
            exit 1
        fi
        echo started >>actions
        echo active >status ;;
    *) exit 4 ;;
esac
SYSTEMD
chmod 755 /usr/bin/docker /usr/bin/systemctl
printf 'UUID=%s %s/data ext4 defaults,nodev,nosuid,noatime 0 0\n' "$uuid" "$dir" >fstab
mount --bind fstab /etc/fstab
cp metadata policy
cat >>policy <<CONFIG
io_timeout_secs=2
[mounts.recovery]
enabled=true
wait_for_release=true
check_namespaces=true
check_orphans=true
escalate_after_secs=90
drain_containers=["$id"]
auto_drain="force"
[[services]]
backend="systemd"
name="mountguard-stack.target"
members=["docker.service","docker.socket","containerd.service"]
mounts=["test"]
manage=true
verify=true
resume_after_loss=true
CONFIG
overlay_flag=
if test -n "${spare:-}"; then
    sed -i '/^enabled=true/a cleanup_overlays=true' policy
    overlay_flag=--cleanup-overlays
    touch interrupt-start
    layers="$dir/data/containerd/io.containerd.snapshotter.v1.overlayfs/snapshots"
    rootfs="$dir/data/docker/rootfs/overlayfs/$id"
    mkdir -p "$layers/1/fs" "$layers/2/fs" "$layers/2/work" "$rootfs"
    mount -t overlay overlay -o "lowerdir=$layers/1/fs,upperdir=$layers/2/fs,workdir=$layers/2/work" "$rootfs"
    old=$(awk -v p="$dir/data" '$5==p {print $3}' /proc/self/mountinfo)
    mid=$(awk -v p="$dir/data" '$5==p {print $1}' /proc/self/mountinfo)
    mkdir "empty/$((0x$spare_major)):$((0x$spare_minor))"
fi
drain() {
    "$mg" -c policy drain --container "$id" --state-dir "$dir/recorded" "$@"
}
"$mg" -c policy drain --container "$id" --check
drain --record
if drain --apply; then exit 1; fi
kill -0 "$init"
wait_log() {
    for _ in $(seq 1 250); do
        if grep -q "$1" journal; then return; fi
        kill -0 "$watcher" || break
        sleep 0.1
    done
    cat journal reports
    return 1
}
"$mg" -c policy watch --recover --manage-services --auto-drain force $overlay_flag \
    --interval 1 --state-dir "$dir/state" --json >reports 2>journal &
watcher=$!
wait_log 'automatic drain armed'
if drain --record; then exit 1; fi
# With the runtime down, a changed activation must still prevent action.
mount --bind empty /sys/dev/block
echo 43 >activation
echo inactive >status
if drain; then exit 1; fi
echo 42 >activation
drain | grep -q 'would drain container init first'
kill -0 "$init"
wait_log 'unlisted Docker tasks remain'
kill -0 "$peer"
umount "/proc/$peer/cgroup"
wait_log 'automatic drain sent SIGTERM'
sleep 2
kill -0 "$init"
test ! -f actions
wait_log 'automatic drain sent SIGKILL'
wait "$shim"
test ! -d "/proc/$init"
kill -0 "$peer"
test "$(grep -c 'sent SIGTERM' journal)" = 1
test "$(grep -c 'sent SIGKILL' journal)" = 1
wait_log 'observed systemd stop'
# Host release and late disk return. The workload must only resume once,
# after the marker has been read back on the remounted filesystem.
if test -n "${spare:-}"; then
    preview() {
        "$mg" -c policy release-overlays --mount test --mount-id "$mid" --device "$old" --activation "$1"
    }
    sleep 90 8<"$rootfs" &
    holder=$!
    for _ in $(seq 1 20); do test ! -d "/proc/$holder/fd/8" || break; sleep 0.1; done
    test -d "/proc/$holder/fd/8"
    ln -sf "$spare" "/dev/disk/by-uuid/$uuid"
    if preview 42 2>busy; then exit 1; fi
    grep -q 'waiting for old disk references to close' busy
    mountpoint -q "$rootfs"
    kill "$holder"
    wait "$holder" || test "$?" = 143
    if preview 43 2>wrong; then exit 1; fi
    grep -q 'activation changed' wrong
    preview 42 >planned
    grep -q 'would release' planned
    mountpoint -q "$rootfs"
    wait_log 'released stale Docker overlays and parent'
    wait_log 'storage lost during start, awaiting verified stop'
else
    umount data
    umount /sys/dev/block
fi
wait_log 'target: started'
kill "$watcher"
wait "$watcher" || test "$?" = 143
watcher=
test "$(cat actions)" = started
if test -n "${spare:-}"; then
    test -f interrupted
    test "$(grep -c 'observed systemd stop' journal)" = 2
    test ! -e "$rootfs"
    "$mg" -c policy check
    echo 'Guarded Docker overlay cleanup, interrupted startup and reconnect passed'
fi
kill -0 "$peer"
kill "$peer"
wait "$peer" || test "$?" = 143
echo 'Interrupted runtime, guarded escalation and remount passed'
