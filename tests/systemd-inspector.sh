#!/bin/bash
# Test the real socket service and recovery capability boundary in a throwaway VM.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
mg=$(realpath "$1")
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
units=/run/systemd/system
socket=mountguard-inspector.socket
service=mountguard-inspector@.service
dir=$(mktemp -d /run/mgcheck.XXXXXXXX)
legacy="legacy-$(cat /proc/sys/kernel/random/uuid).service"
for name in "$socket" "$service" "$legacy"; do
    test ! -e "$units/$name"
    test ! -L "$units/$name"
    # A service template needs an instance when querying the manager.
    probe=${name/@.service/@preflight.service}
    test "$(systemctl show -p LoadState --value "$probe")" = not-found
done
test ! -e /run/mountguard-inspector.sock
cleanup() {
    systemctl stop "$socket" || true
    rm -f "$units/$socket" "$units/$service" "$units/$legacy"
    systemctl daemon-reload
}
trap cleanup EXIT
trap 'cat "$dir/report" "$dir/watch" 2>/dev/null || true; journalctl -u "mountguard-inspector*" --no-pager -n 30' ERR
cp "packaging/systemd/$socket" "$units/$socket"
sed "s|/usr/local/bin/mountguard|$mg|" "packaging/systemd/$service" >"$units/$service"
printf '[Service]\nExecStart=/usr/bin/true\n' >"$units/$legacy"
systemctl daemon-reload
systemctl start "$socket"
test "$(stat -c '%a:%u' /run/mountguard-inspector.sock)" = 600:0
# A different release in the same namespaces must get a version-specific
# failure before any scan. Use the actual socket and sandboxed helper.
python3 - "$("$mg" --version | cut -d' ' -f2)" <<'PY'
import json, os, socket, sys
req = dict(version="0.0.0", devices=[], mount_ns=os.stat("/proc/self/ns/mnt").st_ino,
           pid_ns=os.stat("/proc/self/ns/pid").st_ino)
with socket.socket(socket.AF_UNIX) as sock:
    sock.settimeout(20)
    sock.connect("/run/mountguard-inspector.sock")
    sock.sendall(json.dumps(req).encode())
    sock.shutdown(socket.SHUT_WR)
    error = json.load(sock.makefile())["Err"]
    assert "version mismatch" in error and sys.argv[1] in error, error
    print(error)
PY
printf 'conflict_units = ["%s"]\n' "$legacy" >"$dir/direct"
cat tests/fixtures/missing.toml >>"$dir/direct"
{ echo 'use_inspector = true'; cat "$dir/direct"; } >"$dir/helper"
# Missing mount always blocks the audit. Inspect the independent process
# and ownership findings under the packaged controller's capability set.
audit() {
    local rc=0
    setpriv --bounding-set=-all,+sys_admin,+dac_read_search --no-new-privs \
        "$mg" -c "$dir/$1" audit --json >"$dir/report" || rc=$?
    test "$rc" = "$2"
}
printf '[mounts.recovery]\nenabled = true\nwait_for_release = true\ncheck_namespaces = true\nescalate_after_secs = 60\n' >>"$dir/helper"
rc=0
"$mg" -c "$dir/helper" watch --recover --count 1 >"$dir/report" 2>&1 || rc=$?
test "$rc" = 2
grep -q 'refusing control' "$dir/report"
audit direct 1
jq -e '.references.permission_denied > 0' "$dir/report"
audit helper 1
jq -e '.references.namespaces_checked and .references.incomplete == 0 and any(.findings[]; .detail | contains("must be masked"))' "$dir/report"
rm "$units/$legacy"
ln -s /dev/null "$units/$legacy"
systemctl daemon-reload
audit helper 1
jq -e '.references.incomplete == 0 and any(.findings[]; .detail | contains("masked and inactive, checked"))' "$dir/report"
# A missing volume at startup provides no device for peer checks.
rc=0
setpriv --bounding-set=-all,+sys_admin,+dac_read_search --no-new-privs \
    "$mg" -c "$dir/helper" watch --recover --count 1 >"$dir/watch" 2>&1 || rc=$?
test "$rc" = 1
grep -q 'previous device unknown, cannot verify other namespaces' "$dir/watch"
# An authorized controller using the default scan can proceed when clear.
sed '/^check_namespaces/d' "$dir/helper" >"$dir/default-scan"
# A busy host may already have detached references and must then refuse.
rc=0
setpriv --bounding-set=-all,+sys_admin,+dac_read_search --no-new-privs \
    "$mg" -c "$dir/default-scan" watch --recover --count 1 >"$dir/watch" 2>&1 || rc=$?
test "$rc" = 1
if jq -e '.references.detached_total == 0' "$dir/report"; then
    grep -q 'waiting for expected UUID device' "$dir/watch"
else
    grep -q 'detached disk references remain' "$dir/watch"
fi
# Never use a report from the wrong namespace or fall back to a partial scan.
rc=0
unshare -m --propagation private "$mg" -c "$dir/helper" audit --json >"$dir/report" || rc=$?
test "$rc" = 2
grep -q 'namespace mismatch' "$dir/report"
jq -e '.references == null and .result == "blocked" and any(.findings[]; .subject == "trial-generator")' "$dir/report"
systemctl stop "$socket"
audit helper 2
grep -q 'systemd inspector reference scan' "$dir/report"
jq -e '.references == null and any(.findings[]; .subject == "processes" and .level == "blocker")' "$dir/report"
echo 'Isolated systemd inspector and recovery ownership checks passed'
