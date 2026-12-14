#!/bin/bash
# Run only on a disposable systemd runner with no installed controller.
set -euo pipefail
test "$(id -u)" = 0
test "$2" = --disposable-vm
mg=$(realpath "$1")
dir=$(mktemp -d /run/mgdegraded.XXXXXXXX)
uuid=$(cat /proc/sys/kernel/random/uuid)
unit="mgdegraded-$uuid.service"
file=/run/systemd/system/$unit
test ! -e "$file"
mkdir "$file.d"
cleanup() {
    systemctl stop "$unit" || true
    rm -f "$file" "$file.d/86-mountguard-persist-drain.conf"
    rmdir "$file.d"
    systemctl daemon-reload
    rm -f "$dir/policy" "$dir/state/"*.json "$dir/state/events.jsonl"
    rmdir "$dir/state" "$dir/data" "$dir"
}
trap cleanup EXIT
mkdir -m700 "$dir/data" "$dir/state"
sed -e "s|/srv|$dir/data|" -e "s|12345678-abcd-4321-9876-abcdef123456|$uuid|" \
    -e "s|mountguard-containers.target|mountguard-$uuid.target|" \
    examples/persistent-drain.toml >"$dir/policy"
# Substitute only fixture paths. Keep the packaged validation, privileges,
# recovery flags and restart policy. No disk or workload ever exists here.
adapt() {
    sed -e "s|/usr/local/bin/mountguard|$mg -c $dir/policy|g" \
        -e "s|/var/lib/mountguard-recovery|$dir/state|g" \
        -e '/^StateDirectory/d' "$1"
}
adapt packaging/systemd/mountguard-recovery.service >"$file"
adapt packaging/systemd/86-mountguard-persist-drain.conf >"$file.d/86-mountguard-persist-drain.conf"
systemctl daemon-reload
systemd-analyze verify "$file"
systemctl start "$unit"
wait_ready() {
    for _ in {1..100}; do
        if systemctl is-active --quiet "$unit" && test -s "$dir/state/recovery.json"; then return; fi
        sleep 0.25
    done
    journalctl --no-pager -u "$unit"
    return 1
}
wait_ready
first=$(systemctl show "$unit" -p InvocationID --value)
systemctl kill --signal=SIGKILL "$unit"
for _ in {1..100}; do
    if test "$(systemctl show "$unit" -p NRestarts --value)" = 1; then break; fi
    sleep 0.25
done
wait_ready
test "$(systemctl show "$unit" -p NRestarts --value)" = 1
test "$(systemctl show "$unit" -p InvocationID --value)" != "$first"
test ! -e "$dir/state/automatic-drain.json"
test ! -e "$dir/state/services.json"
if mountpoint -q "$dir/data"; then exit 1; fi
if grep -qE 'sent SIG|mount command|automatic drain armed' "$dir/state/events.jsonl"; then exit 1; fi
echo "Degraded startup and automatic controller restart passed without adopting unknown tasks"
