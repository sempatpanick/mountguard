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
setup "$uuid"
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
echo "Disposable $filesystem recovery checks passed"
TEST
