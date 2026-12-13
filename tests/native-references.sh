#!/bin/bash
# Check the actual binary's statx results against a separate kernel view.
# Keep the process list small so the held directory is always in the sample.
set -euo pipefail
mg=$(realpath "$1")
test "$(id -u)" = 0
exec unshare --mount --propagation private --pid --fork --mount-proc bash -seu -- "$mg" <<'TEST'
set -o pipefail
mg=$1
cd /
read -r mount_id device < <(findmnt -n -o ID,MAJ:MIN --mountpoint /)
test "${device%:*}" != 0
setpriv --reuid=65534 --regid=65534 --clear-groups /usr/bin/sleep 30 &
child=$!
trap 'kill "$child" 2>/dev/null || true' EXIT
for _ in {1..50}; do
    if grep -q '^Uid:[[:space:]]*65534' "/proc/$child/status"; then break; fi
    sleep 0.1
done
grep -q '^Uid:[[:space:]]*65534' "/proc/$child/status"
request=$(jq -nc --arg version "$("$mg" --version | cut -d' ' -f2)" \
    --arg device "$device" --argjson mount "$(stat -Lc %i /proc/self/ns/mnt)" \
    --argjson pid "$(stat -Lc %i /proc/self/ns/pid)" \
    '{version:$version,devices:[$device],mount_ns:$mount,pid_ns:$pid}')
scan() {
    setpriv --bounding-set="-all,+dac_read_search,+$1" --no-new-privs \
        "$mg" inspect-references <<<"$request"
}
scan sys_admin | jq -e '.Ok.permission_denied > 0'
scan sys_ptrace | jq -e --argjson child "$child" --argjson mount "$mount_id" --arg dev "$device" '
    .Ok.incomplete == 0 and any(.Ok.items[];
        .pid == $child and .kind == "cwd" and .device == $dev and
        .mount_id == $mount and .detached == false)'
echo "Verified cross-user working directory on $(uname -m) device $device mount $mount_id"
TEST
