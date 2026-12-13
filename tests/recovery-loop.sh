#!/bin/bash
# Requires a disposable Linux test host, root, util-linux and mkfs.ext4 or mkfs.xfs.
# Only format a fresh regular image file, before allocating its loop device.
set -euo pipefail
binary=$(realpath "$1")
test -x "$binary"
test "$(id -u)" = 0
exec unshare --mount --propagation private bash -seu -- "$binary" "${2:-ext4}" <<'TEST'
set -o pipefail
mg=$1
filesystem=$2
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
mount -t tmpfs -o mode=0755 tmpfs /run
mount -t tmpfs -o mode=0755 tmpfs /media
dir=$(mktemp -d /media/mountguard.XXXXXXXX)
cd "$dir"
mkdir data history
target="$dir/data"
uuid=$(cat /proc/sys/kernel/random/uuid)
other=$(cat /proc/sys/kernel/random/uuid)
truncate -s 512M test.img
test -f test.img
case "$filesystem" in
    ext4) mkfs.ext4 -q -U "$uuid" test.img ;;
    xfs) mkfs.xfs -q -m uuid="$uuid" test.img ;;
    *) exit 2 ;;
esac
loop=$(losetup --find --show "$dir/test.img")
cleanup() {
    if mountpoint -q "$target"; then umount "$target"; fi
    losetup -d "$loop"
}
trap cleanup EXIT
# Use a private device directory so no host UUID links are changed.
major=$(stat -c %t "$loop")
minor=$(stat -c %T "$loop")
mount -t tmpfs -o mode=0755 tmpfs /dev
mknod -m 666 /dev/null c 1 3
mknod "$loop" b "$((16#$major))" "$((16#$minor))"
mkdir -p /dev/disk/by-uuid
touch fstab
mount --bind "$dir/fstab" /etc/fstab
setup() {
    printf 'UUID=%s %s %s defaults,nodev,nosuid,noatime 0 0\n' "$1" "$target" "$filesystem" > fstab
    printf '[[mounts]]\nname="test"\npath="%s"\nuuid="%s"\nfilesystem="%s"\n' "$target" "$1" "$filesystem" > config
    printf '[mounts.recovery]\nenabled=true\nmax_attempts=2\ninitial_delay_secs=1\nmax_delay_secs=2\n' >> config
}
expect_missing() {
    rc=0
    "$mg" -c config watch --json "$@" >report 2>log || rc=$?
    cat log
    test "$rc" = 1
    grep -q '"state":"missing"' report
    ! mountpoint -q "$target" || exit 1
}
setup "$other"
expect_missing --recover --count 1
grep -q 'waiting for expected UUID' log
ln -s "$loop" "/dev/disk/by-uuid/$other"
# The link and fstab agree, but the actual filesystem has a different UUID.
expect_missing --recover --interval 1 --count 4 --history-dir history
test "$(grep -c 'mount refused' log)" = 2
test "$(grep -c 'exhausted' log)" = 1
grep -q '"retry_seconds":1' history/events.jsonl
# An exhausted budget and a manual escalation survive a process restart.
mkdir -m 700 state pause
expect_missing --recover --state-dir "$dir/state" --interval 1 --count 4
grep -q exhausted log
expect_missing --recover --state-dir "$dir/state" --count 1
grep -q exhausted log
if grep -q 'mount refused' log; then exit 1; fi
echo 'escalate_after_secs=1' >> config
unlink "/dev/disk/by-uuid/$other"
expect_missing --recover --state-dir "$dir/pause" --interval 1 --count 3
grep -q 'recovery paused' log
ln -s "$loop" "/dev/disk/by-uuid/$other"
expect_missing --recover --state-dir "$dir/pause" --count 1
grep -q 'recovery paused' log
setup "$uuid"
rc=0
"$mg" -c config watch --recover --state-dir "$dir/state" --count 1 >out 2>&1 || rc=$?
test "$rc" = 2
grep -q 'policy or version changed' out
ln -s "$loop" "/dev/disk/by-uuid/$uuid"
expect_missing --count 1
test ! -s log
expect_missing --dry-run --count 1
grep -q 'would probe' log
touch data/occupied
expect_missing --recover --count 1
grep -q 'not empty' log
unlink data/occupied
# A returning UUID link should recover without restarting the watcher.
unlink "/dev/disk/by-uuid/$uuid"
"$mg" -c config watch --recover --interval 5 --count 2 --json --history-dir history >report 2>log &
watcher=$!
for _ in {1..40}; do
    if grep -q 'waiting for expected UUID' log; then break; fi
    sleep 0.1
done
grep -q 'waiting for expected UUID' log
rc=0
"$mg" -c config watch --recover --count 1 >second 2>&1 || rc=$?
test "$rc" = 2
grep -q 'exclusive recovery lock' second
ln -s "$loop" "/dev/disk/by-uuid/$uuid"
wait "$watcher"
cat log
grep -q '"state":"matched"' report
grep -q '"downtime_seconds":' history/events.jsonl
mountpoint -q "$target"
findmnt --mountpoint "$target" -o SOURCE,FSTYPE,OPTIONS
findmnt -n --mountpoint "$target" -o OPTIONS | grep -qw nodev
"$mg" -c config watch --recover --count 1 --json >report 2>log
test ! -s log
test "$(grep -c 'mount command completed' history/events.jsonl)" = 1
# Recreate a shared parent, shared filesystem, journal bind and overlay
# inside a disposable mount namespace. The controller must wait for release.
(
    mkdir "$target/logs" "$target/merged" journal lower upper work held
    mount --make-shared /media
    mount --make-shared "$target"
    mount --bind "$target/logs" journal
    mount -t overlay overlay -o "lowerdir=$dir/lower,upperdir=$dir/upper,workdir=$dir/work" "$target/merged"
    cp config migration
    printf 'wait_for_release=true\nescalate_after_secs=60\n' >> migration
    "$mg" -c migration audit --json >audit
    grep -q 'shared=true parent_shared=true aliases=1 submounts=1' audit
    test ! -e recovery.json
    # Ordinary descriptors can fill the sample without blocking audit.
    (
        for _ in {1..300}; do exec {fd}<"$target"; done
        "$mg" -c migration audit --json >busy
        grep -q '"truncated":true' busy
        grep -q '"detached_total":0' busy
        grep -q '"result":"review"' busy
    )
    # Only detach this disposable private alias, with a held cwd and fd.
    mount --bind "$target/logs" held
    mount --make-private held
    (
        cd held
        exec 7<.
        umount -l "$dir/held"
        rc=0
        "$mg" -c "$dir/migration" audit --json >"$dir/refs" || rc=$?
        test "$rc" = 1
        grep -q '"detached":true' "$dir/refs"
        grep -q '"kind":"cwd"' "$dir/refs"
        grep -q '"kind":"fd"' "$dir/refs"
    )
    # Explicit inspector selection never falls back, even as full root.
    { echo 'use_inspector=true'; cat migration; } >restricted
    umount "$target/merged"
    umount journal
    umount "$target"
    rc=0
    "$mg" -c restricted watch --recover --count 1 >out 2>log || rc=$?
    test "$rc" = 1
    grep -q 'inspector unavailable' log
    if mountpoint -q "$target"; then exit 1; fi
    "$mg" -c migration watch --recover --count 1
    mount --make-shared "$target"
    mount --bind "$target/logs" journal
    mount -t overlay overlay -o "lowerdir=$dir/lower,upperdir=$dir/upper,workdir=$dir/work" "$target/merged"
    mkdir simulated-loss
    "$mg" -c migration watch --recover --interval 2 --count 6 --json >snapshot 2>changes &
    watcher=$!
    wait_for() {
        for _ in {1..70}; do
            if grep -q "$1" "$2"; then return; fi
            sleep 0.1
        done
        cat changes snapshot
        exit 1
    }
    wait_for '"state":"matched"' snapshot
    sleep 0.3
    mount --bind "$dir/simulated-loss" /sys/dev/block
    wait_for 'waiting for host to release' changes
    mountpoint -q "$target"
    mountpoint -q journal
    mountpoint -q "$target/merged"
    findmnt -n -o PROPAGATION --mountpoint /media | grep -qw shared
    # The test harness represents host-managed teardown and a returning disk.
    umount "$target/merged"
    umount journal
    umount "$target"
    umount /sys/dev/block
    wait_for 'mount command completed' changes
    wait "$watcher"
    test "$(grep -c '"state":"matched"' snapshot)" -ge 2
    findmnt -n -o PROPAGATION --mountpoint /media | grep -qw shared
    mount --make-private "$target"
    mount --make-private /media
    echo "Shared release and detached directory checks passed"
)
# Hide sysfs entries inside this private namespace only, without removing a
# real device. A live watcher must have witnessed the mount before cleanup.
echo 'cleanup_stale=true' >> config
mkdir empty
simulate_loss() {
    "$mg" -c config watch --recover --cleanup-stale --interval 5 --count 2 --json >report 2>log &
    watcher=$!
    for _ in {1..50}; do
        if grep -q '"state":"matched"' report; then break; fi
        sleep 0.1
    done
    grep -q '"state":"matched"' report
    sleep 0.3
    mount --bind "$dir/empty" /sys/dev/block
    rc=0
    wait "$watcher" || rc=$?
    cat log
    test "$rc" = 1
    grep -q 'device_missing' report
}
exec 8<"$target"
simulate_loss
grep -q 'failed or busy' log
mountpoint -q "$target"
exec 8<&-
rc=0
"$mg" -c config watch --recover --cleanup-stale --count 1 >out 2>log || rc=$?
test "$rc" = 1
grep -q 'no prior verified' log
mountpoint -q "$target"
umount /sys/dev/block
simulate_loss
grep -q 'normal stale unmount completed' log
grep -q '"state":"missing"' report
if mountpoint -q "$target"; then exit 1; fi
umount /sys/dev/block
"$mg" -c config watch --recover --count 1 --json >report
grep -q '"state":"matched"' report
# Run management tests with private command stubs. Neither real systemctl nor
# Docker is reachable at the absolute executable paths inside the test.
mkdir -m 700 tools service-state
cp /bin/bash tools/bash
cp /usr/bin/timeout tools/timeout
cat >tools/systemctl <<'MOCK'
#!/usr/bin/bash
set -eu
unit="${!#}"
case "$*" in
    *Wants,Requires,ConsistsOf*)
        echo 'Wants=app.service app.socket'
        echo 'Requires='
        echo 'ConsistsOf=app.service app.socket' ;;
    *Id,LoadState,ActiveState*)
        echo "Id=$unit"
        echo 'LoadState=loaded'
        echo "ActiveState=$(<unit-state)" ;;
    *' stop -- mountguard-test.target')
        echo stop >> actions
        echo inactive > unit-state ;;
    *' start -- mountguard-test.target')
        echo start >> actions
        echo active > unit-state ;;
    *) exit 3 ;;
esac
MOCK
cat >tools/docker <<'MOCK'
#!/usr/bin/bash
set -eu
case "$*" in
    *State.Health*) echo "$(<docker-health)" ;;
    *State.Status*) printf '%064d /test running\n' 1 ;;
    *) exit 4 ;;
esac
MOCK
chmod 755 tools/*
cat >> config <<'CONFIG'
[[services]]
backend = "systemd"
name = "mountguard-test.target"
members = ["app.service", "app.socket"]
mounts = ["test"]
manage = true
verify = true
[[services]]
backend = "docker"
name = "test"
mounts = ["test"]
verify = true
CONFIG
mock_watch() {
    unshare --mount --propagation private bash -seu -- "$mg" "$dir" "$1" <<'MOCK_WATCH'
if test "$3" = absent; then mount --bind "$2/empty" /sys/dev/block; fi
mount --bind "$2/tools" /usr/bin
test /usr/bin/systemctl -ef "$2/tools/systemctl"
test /usr/bin/docker -ef "$2/tools/docker"
exec "$1" -c config watch --manage-services --count 1 --state-dir "$2/service-state" --history-dir history
MOCK_WATCH
}
echo active > unit-state
echo unhealthy > docker-health
# A fresh process must resume a confirmed stop only once, and must still
# fail its application check even when the storage is already healthy.
rc=0
mock_watch absent || rc=$?
test "$rc" = 1
test "$(cat unit-state)" = inactive
rc=0
mock_watch present || rc=$?
test "$rc" = 1
test "$(cat unit-state)" = active
grep -q 'health check failed' history/events.jsonl
echo healthy > docker-health
mock_watch present
test "$(cat actions)" = "$(printf 'stop\nstart')"
grep -q '"target":"docker:test","action":"health verified"' history/events.jsonl
echo "Isolated workload recovery checks passed"
echo "Disposable $filesystem recovery checks passed"
TEST
