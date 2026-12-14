#!/bin/sh
# Exercise real direct reads. All filesystem writes go to a new image on tmpfs.
set -eu
test "$(id -u)" = 0
mg=$(realpath "$1")
test -x "$mg"
if test "${3:-}" = --drain; then
    # drain-loop already created the private host view. Keep PID 1 in it.
    test "$$" = 1
    set -- sh -eu -s -- "$mg" ext4 --drain
else
    set -- unshare --mount --propagation private sh -eu -s -- "$mg" "${2:-ext4}" "${3:-}"
fi
exec "$@" <<'TEST'
mg=$1
fs=$2
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
mount -t tmpfs -o mode=0755 tmpfs /media
dir=$(mktemp -d /media/mgio.XXXXXXXX)
cd "$dir"
mkdir data history
uuid=$(cat /proc/sys/kernel/random/uuid)
truncate -s 512M image
case "$fs" in
    ext4) mkfs.ext4 -q -U "$uuid" image ;;
    xfs) mkfs.xfs -q -m uuid="$uuid" image ;;
    *) exit 2 ;;
esac
loop=$(losetup --find --show "$dir/image")
device=$loop
mapping=
watcher=
cleanup() {
    set +e
    if test -n "$mapping"; then dmsetup resume "$mapping" || true; fi
    if test -n "$watcher"; then
        kill "$watcher" 2>/dev/null || true
        wait "$watcher" || true
    fi
    if mountpoint -q data; then umount data; fi
    if test -n "$mapping"; then dmsetup remove "$mapping"; fi
    if test -n "${spare:-}"; then losetup -d "$spare"; fi
    losetup -d "$loop"
}
trap cleanup EXIT
if test "$3" = --stall; then
    dmsetup create "mg-$uuid" --table "0 $(blockdev --getsz "$loop") linear $loop 0"
    mapping="mg-$uuid"
    device="/dev/mapper/$mapping"
    if command -v udevadm >/dev/null; then udevadm settle --timeout=10; fi
    mkdir links
    ln -s "$device" "links/$uuid"
    mount --bind links /dev/disk/by-uuid
fi
mount -o noatime,nodev,nosuid "$device" data
if test -z "$mapping"; then
    major=$(stat -Lc %t "$device")
    minor=$(stat -Lc %T "$device")
    if test "$3" = --drain && test "${MG_OVERLAYS:-}" = yes; then
        # Model a reconnect on a different device number. Both images and
        # their random UUID exist only for this disposable test.
        truncate -s 128M replacement
        mkfs.ext4 -q -U "$uuid" replacement
        spare=$(losetup --find --show "$dir/replacement")
        spare_major=$(stat -Lc %t "$spare")
        spare_minor=$(stat -Lc %T "$spare")
        mkdir returned
        mount "$spare" returned
        printf '%4096s' ' ' | tr ' ' M >returned/.mountguard-probe
        umount returned
    fi
    mount -t tmpfs -o mode=0755 tmpfs /dev
    mknod -m 666 /dev/null c 1 3
    mknod -m 444 /dev/urandom c 1 9
    mknod "$loop" b "$((0x$major))" "$((0x$minor))"
    if test -n "${spare:-}"; then
        mknod "$spare" b "$((0x$spare_major))" "$((0x$spare_minor))"
    fi
    mkdir -p /dev/disk/by-uuid
    ln -s "$loop" "/dev/disk/by-uuid/$uuid"
    mount -t tmpfs -o mode=0755 tmpfs /run
fi
printf '[[mounts]]\nname="test"\npath="%s/data"\nuuid="%s"\nfilesystem="%s"\n' "$dir" "$uuid" "$fs" >metadata
cp metadata config
printf 'io_timeout_secs=1\n[mounts.recovery]\nenabled=true\ncleanup_stale=true\n' >>config
marker=data/.mountguard-probe
printf '%4096s' ' ' | tr ' ' M >proof
expect_error() {
    rc=0
    "$mg" -c config check --json >report || rc=$?
    test "$rc" = 1 && grep -q '"state":"io_error"' report || { cat report; exit 1; }
    mountpoint -q data
}
"$mg" -c metadata check
"$mg" -c config config validate --json | grep -q '"io_probes":1'
rc=0
"$mg" -c config health --json >health || rc=$?
test "$rc" = 1
grep -q '"state":"io_error"' health
expect_error
mkfifo "$marker"
expect_error
rm "$marker"
ln -s "$dir/proof" "$marker"
expect_error
rm "$marker"
echo short >"$marker"
expect_error
cp proof "$marker"
mount --bind proof "$marker"
expect_error
umount "$marker"
"$mg" -c config doctor --json | grep -q 'direct read verified'
"$mg" -c config health --json | grep -q '"ok":true'
printf X >bad
dd if=bad of="$marker" conv=notrunc 2>/dev/null
expect_error
grep -q 'incorrect marker data' report
rc=0
"$mg" -c config watch --recover --cleanup-stale --count 1 --json --history-dir history >report || rc=$?
test "$rc" = 1
grep -q '"state":"io_error"' history/events.jsonl
if grep -q '"event":"recovery"' history/events.jsonl; then exit 1; fi
mountpoint -q data
cp proof "$marker"
"$mg" -c config check
if test -n "$mapping"; then
    # Queue I/O to this disposable mapper only. A D-state worker can outlive
    # its deadline. A second and third inspection must not spawn more workers.
    dmsetup suspend --nolockfs --noflush "$mapping"
    "$mg" -c config watch --interval 1 --json --history-dir history >watchlog &
    watcher=$!
    wait_for() {
        for i in $(seq 1 80); do
            if grep -q "$1" watchlog; then return; fi
            kill -0 "$watcher"
            sleep 0.1
        done
        cat watchlog
        return 1
    }
    wait_for '"state":"io_timeout"'
    sleep 3
    test "$(wc -w <"/proc/$watcher/task/$watcher/children")" -le 1
    test "$(wc -l <watchlog)" = 1
    dmsetup resume "$mapping"
    wait_for '"state":"matched"'
    grep -q '"downtime_seconds":' history/events.jsonl
    kill "$watcher"
    wait "$watcher" || test "$?" = 143
    watcher=
fi
if test "$3" = --cycles; then
    cycles=${MOUNTGUARD_TEST_CYCLES:-6}
    test "$cycles" -ge 4
    mkdir -m700 state transitions
    printf 'UUID=%s %s/data %s defaults,nodev,nosuid,noatime 0 0\n' "$uuid" "$dir" "$fs" >fstab
    mount --bind fstab /etc/fstab
    dd if=/dev/urandom of=data/payload bs=4096 count=16 2>/dev/null
    sha256sum data/payload "$marker" >checks
    wait_count() {
        for attempt in $(seq 1 150); do
            if test "$(grep -c "$1" watchlog || true)" -ge "$2"; then return; fi
            kill -0 "$watcher" || break
            sleep 0.1
        done
        tail watchlog journal
        return 1
    }
    start_watch() {
        "$mg" -c config watch --recover --interval 1 --json --state-dir "$dir/state" \
            --history-dir transitions >>watchlog 2>>journal &
        watcher=$!
    }
    stop_watch() {
        kill "$watcher"
        wait "$watcher" || test "$?" = 143
        watcher=
    }
    fd_count() { ls -1 "/proc/$watcher/fd" | wc -l; }
    rss() { awk '/^VmRSS:/ {print $2}' "/proc/$watcher/status"; }
    start_watch
    wait_count '"state":"matched"' 1
    initial_fds=$(fd_count)
    initial_rss=$(rss)
    missing=0
    for i in $(seq 1 "$cycles"); do
        # Withdraw the UUID link first so no remount can race the outage.
        mv "/dev/disk/by-uuid/$uuid" /dev/withdrawn
        umount data
        missing=$((missing + 1))
        wait_count '"state":"missing"' "$missing"
        if test "$i" = "$((cycles / 2))"; then
            stop_watch
            start_watch
            missing=$((missing + 1))
            wait_count '"state":"missing"' "$missing"
        fi
        if mountpoint -q data; then exit 1; fi
        mv /dev/withdrawn "/dev/disk/by-uuid/$uuid"
        wait_count '"state":"matched"' "$((i + 1))"
        sha256sum -c checks >/dev/null
        test "$(fd_count)" -le "$((initial_fds + 5))"
        test "$(rss)" -le "$((initial_rss + 16384))"
        test "$(wc -w <"/proc/$watcher/task/$watcher/children")" -le 1
    done
    stop_watch
    test "$(grep -c 'mount command completed' journal)" = "$cycles"
    test "$(grep -c '"downtime_seconds":' transitions/events.jsonl)" = "$cycles"
    echo "$cycles remounts passed with a mid-outage restart on $fs"
fi
if test "$3" = --drain; then
    . "$MG_DRAIN_SCRIPT"
fi
cmp proof "$marker"
echo "Direct read checks passed on $fs"
TEST
