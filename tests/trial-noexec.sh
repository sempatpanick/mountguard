#!/bin/bash
# Run as root on a disposable Linux runner. Keep all test paths private.
set -euo pipefail
test "$(id -u)" = 0
mg=$(realpath "$1")
cd "$(dirname "$0")/.."
exec unshare --mount --propagation private bash -seu -- "$mg" <<'TEST'
set -o pipefail
mg=$1
unset MOUNTGUARD_INVENTORY MOUNTGUARD_DISCORD_WEBHOOK_FILE
mount -t tmpfs -o mode=0755,nodev,nosuid,noexec tmpfs /run
mount -t tmpfs -o mode=0755,nodev,nosuid tmpfs /var/lib
entry=/run/systemd/system-generators/mountguard-trial
script=/var/lib/mountguard-trial/generator
{ echo 'conflict_units = ["demo.timer","demo.service"]'; cat tests/fixtures/missing.toml; } >/run/policy
check() { "$mg" -c /run/policy trial-generator --check --json; }
reject() {
    local rc=0
    check >/run/result || rc=$?
    test "$rc" = 2
    jq -e '.error' /run/result
}
check | jq -e '.runtime_noexec and (.registered|not) and .executable=="/var/lib/mountguard-trial/generator"'
mkdir -p /run/systemd/system-generators /run/{early,late,normal}
mkdir -m700 /var/lib/mountguard-trial
"$mg" -c /run/policy trial-generator >"$entry"
chmod 755 "$entry"
reject
if "$entry" /run/normal /run/early /run/late; then exit 1; fi
test ! -L /run/early/demo.timer
mv "$entry" "$script"
ln -s /tmp/untrusted "$entry"
reject
unlink "$entry"
ln -s "$script" "$entry"
chmod 777 "$script"
reject
chmod 700 "$script"
echo '# unexpected change' >>"$script"
reject
"$mg" -c /run/policy trial-generator >"$script"
check | jq -e '.runtime_noexec and .staged and .registered'
"$entry" /run/normal /run/early /run/late
for unit in demo.timer demo.service; do
    test "$(readlink "/run/early/$unit")" = /dev/null
done
unlink "$script"
reject
unlink "$entry"
mount -o remount,noexec /var/lib
reject
mount -o remount,exec /run
"$mg" -c /run/policy trial-generator >"$entry"
chmod 755 "$entry"
check | jq -e '(.runtime_noexec|not) and .registered and .staged and .executable==.entry'
echo 'Verified noexec refusal, runtime link, permissions, content, missing executable and direct mode'
TEST
