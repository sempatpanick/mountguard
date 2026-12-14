#!/bin/bash
# Observe only. A separate controller owns the mount on the disposable host.
set -euo pipefail
test "$1" = --disposable-host
mg=$(realpath "$2")
cfg=$(realpath "$3")
cycles=${4:-3}
limit=${5:-180}
[[ "$cycles" =~ ^[1-9][0-9]*$ && "$limit" =~ ^[1-9][0-9]*$ ]]
"$mg" -c "$cfg" config validate --json | jq -e '.mounts == 1 and .io_probes == 1' >/dev/null
sample() {
    local rc=0
    report=$("$mg" -c "$cfg" status --json) || rc=$?
    if (( rc > 1 )); then echo "$report" >&2; return 1; fi
    state=$(jq -er '.mounts[0].state' <<<"$report")
}
sample
jq -e '.ok and .mounts[0].path != "/"' <<<"$report" >/dev/null
uuid=$(jq -er '.mounts[0].expected_uuid' <<<"$report")
path=$(jq -er '.mounts[0].path' <<<"$report")
"$mg" -c "$cfg" health
for ((i=1; i<=cycles; i++)); do
    device=$(jq -er '.mounts[0].device' <<<"$report")
    echo "Cycle $i/$cycles. Waiting for loss of disposable volume $uuid at $path ($device)."
    deadline=$((SECONDS + limit))
    while :; do
        (( SECONDS < deadline )) || { echo "No confirmed disconnect" >&2; exit 1; }
        sample
        if [[ "$state" = missing || "$state" = device_missing ]] &&
            [[ ! -e /sys/dev/block/$device && ! -e /dev/disk/by-uuid/$uuid ]]; then break; fi
        sleep 1
    done
    echo "Loss confirmed. Waiting for the disk and verified workload recovery."
    start=$SECONDS
    ready=0
    while (( ready < 2 )); do
        (( SECONDS - start < limit )) || { echo "$report" >&2; exit 1; }
        sleep 1
        sample
        jq -e --arg uuid "$uuid" --arg path "$path" \
            '.mounts[0] | .expected_uuid == $uuid and .path == $path' <<<"$report" >/dev/null
        if [[ "$state" = matched ]] && "$mg" -c "$cfg" health; then
            ready=$((ready + 1))
        else
            ready=0
        fi
    done
    echo "Cycle $i passed in $((SECONDS - start))s after loss"
done
