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
sleep 240 &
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
echo 40 >invocation
echo "$id running $init" >identity
echo "$dir/data" | tr / - | cut -c2- >unit
# Remove any existing symlinks in the private overlay before writing mocks.
rm -f /usr/bin/docker /usr/bin/systemctl
cat >/usr/bin/docker <<'DOCKER'
#!/bin/sh
case "$*" in
    *LiveRestoreEnabled*) echo false ;;
    *' inspect '*)
        cat identity
        if test "$#" -gt 10 && test -f extra.rows; then cat extra.rows; fi ;;
    *) exit 3 ;;
esac
DOCKER
cat >/usr/bin/systemctl <<'SYSTEMD'
#!/bin/sh
set -eu
for unit do :; done
case "$*" in
    *BindsTo,After*)
        # The outer poll already matched. Lose the read marker during the
        # service check, before the watcher can refresh its process handles.
        if test -f race-poll; then
            mv data/.mountguard-probe raced-probe
            rm race-poll
        fi
        echo "BindsTo=$(cat unit).mount"
        echo "After=$(cat unit).mount" ;;
    *Wants,Requires,ConsistsOf*)
        members='docker.service containerd.service docker.socket'
        if test -f app-member; then members="$members worker.service"; fi
        echo "Wants=$members"
        echo "ConsistsOf=$members" ;;
    *' show '*)
        echo "Id=$unit"
        if test "$unit" = worker.service && test "$(cat status)" = inactive; then
            echo ActiveState=failed
            echo SubState=failed
            echo Result=exit-code
            echo ExecMainCode=1
            echo ExecMainStatus=1
            echo ExecMainExitTimestampMonotonic=50
        elif test -f crashed && { test "$unit" = docker.service || test "$unit" = containerd.service; }; then
            echo ActiveState=failed
            echo SubState=failed
            echo Result=exit-code
            echo ExecMainCode=1
            echo ExecMainStatus=2
            echo "ExecMainExitTimestampMonotonic=$(cat invocation)"
        else
            echo "ActiveState=$(cat status)"
            echo SubState=dead
        fi
        echo "ExecMainStartTimestampMonotonic=$(cat invocation)"
        echo "ActiveEnterTimestampMonotonic=$(cat activation)"
        echo LoadState=loaded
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
            # Lose the disk with a new shim and init before target activation.
            ./containerd-shim-runc-v2 --timestamp >invocation
            mv interrupt-start interrupted
            for _ in $(seq 1 200); do test ! -f crashed || break; sleep 0.1; done
            exit 1
        fi
        if test -f crashed; then rm crashed; fi
        if test -f slow-start; then sleep 62; fi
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
# All processes below live inside the fixture's PID namespace. The extra
# containers have an init when healthy and only a shim after startup fails.
extra_cohort() {
    : >extra.rows
    : >extra.pids
    for num in $(seq 3 50); do
        extra_id=$(printf '%064d' "$num")
        sub="$dir/mock$num"
        mkdir -p "$sub"
        rm -f "$sub/init.pid"
        if test "$1" = healthy; then
            (cd "$sub" && exec "$dir/containerd-shim-runc-v2" -namespace moby -id "$extra_id") &
        else
            ./containerd-shim-runc-v2 -namespace moby -id "$extra_id" --shim-only &
        fi
        child=$!
        mount --bind runtime "/proc/$child/cgroup"
        if test "$1" = healthy; then
            for _ in $(seq 1 100); do test ! -s "$sub/init.pid" || break; sleep 0.02; done
            child_init=$(cat "$sub/init.pid")
            printf '0::/system.slice/docker-%s.scope\n' "$extra_id" >"$sub/scope"
            mount --bind "$sub/scope" "/proc/$child_init/cgroup"
            echo "$extra_id running $child_init" >>extra.rows
        fi
        echo "$child" >>extra.pids
    done
}
exit_healthy_extras() {
    while read -r _ _ pid; do
        test "$pid" -gt 1
        kill -9 "$pid"
    done <extra.rows
    while read -r pid; do wait "$pid"; done <extra.pids
}
if test -n "${spare:-}"; then
    sed -i '/^enabled=true/a cleanup_overlays=true' policy
    sed -i '/^enabled=true/a persist_drain=true' policy
    sed -i '/^enabled=true/a wait_for_reconnect=true' policy
    touch app-member
    sed -i '/^members=/s/\]$/,"worker.service"]/' policy
    sed -i '/^manage=true/a allow_loss_failures=["docker.service","containerd.service","worker.service"]' policy
    sed -i '/^manage=true/a allow_loss_exit_one=["worker.service"]' policy
    overlay_flag=--cleanup-overlays
    extra_cohort healthy
    extras=$(awk '{printf ",\"%s\"", $1}' extra.rows)
    sed -i "/^drain_containers=/s/\\]$/$extras]/" policy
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
    for _ in $(seq 1 "${2:-500}"); do
        if grep -q "$1" journal; then return; fi
        kill -0 "$watcher" || break
        sleep 0.1
    done
    cat journal reports
    return 1
}
start_watcher() {
    "$mg" -c policy watch --recover --manage-services --auto-drain force $overlay_flag \
        --interval 1 --state-dir "$dir/state" --json >>reports 2>>journal &
    watcher=$!
}
stop_watcher() {
    kill "$watcher"
    wait "$watcher" || test "$?" = 143
    watcher=
}
start_watcher
wait_log 'automatic drain armed'
if drain --record; then exit 1; fi
if test -n "${spare:-}"; then
    test -s state/automatic-drain.json
    stop_watcher
    # Replay an interrupted poll using an independent copy of the same-boot
    # checkpoint. The next confirmed loss must still be able to restore it.
    mkdir -m700 race
    cp -p state/automatic-drain.json race/
    touch race-poll
    "$mg" -c policy watch --recover --manage-services --auto-drain force --cleanup-overlays \
        --state-dir "$dir/race" --count 1 >race/report 2>race/log
    grep -q 'drain evidence retained pending storage verification' race/log
    cmp state/automatic-drain.json race/automatic-drain.json
    mv raced-probe "$marker"
    kill -0 "$init"
    exit_healthy_extras
fi
# With the runtime down, a changed activation must still prevent action.
mount --bind empty /sys/dev/block
if test -n "${spare:-}"; then
    unlink "/dev/disk/by-uuid/$uuid"
fi
echo inactive >status
if test -n "${spare:-}"; then
    # A different boot or a reused PID cannot authorize a signal. Isolate
    # these probes from the genuine state used for the remaining scenario.
    for bad in boot pid; do
        mkdir -m700 "$bad"
        case "$bad" in
            boot) sed 's/"boot":"[^"]*"/"boot":"other"/g' state/automatic-drain.json ;;
            pid) sed 's/"start":[0-9]*/"start":0/' state/automatic-drain.json ;;
        esac >"$bad/automatic-drain.json"
        chmod 600 "$bad/automatic-drain.json"
        rc=0
        "$mg" -c policy watch --recover --manage-services --auto-drain force --cleanup-overlays \
            --state-dir "$dir/$bad" --count 1 >"$bad/report" 2>"$bad/log" || rc=$?
        test "$rc" = 1 || { cat "$bad/log"; exit 1; }
        if grep -Eq 'sent SIG|restored same-boot' "$bad/log"; then exit 1; fi
        kill -0 "$init"
    done
    grep -q 'saved process changed or PID reused' pid/log
fi
echo 43 >activation
if drain; then exit 1; fi
if test -n "${spare:-}"; then
    start_watcher
    wait_log 'group activation changed since recording'
    kill -0 "$init"
fi
echo 42 >activation
drain | grep -q 'would drain container init first'
kill -0 "$init"
wait_log 'unlisted Docker tasks remain'
kill -0 "$peer"
umount "/proc/$peer/cgroup"
wait_log 'automatic drain sent SIGTERM'
if test -n "${spare:-}"; then
    stop_watcher
    start_watcher
fi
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
    # Model a power outage much longer than the original drain window.
    # Age only the isolated test checkpoint, never the system clock.
    wait_log 'workloads stopped, waiting for SSD reconnect'
    stop_watcher
    sed -i 's/"since":[0-9]*/"since":1/' state/recovery.json
    grep -q '"since":1,' state/recovery.json
    start_watcher
    sleep 2
    kill -0 "$watcher"
    test ! -e actions
    if grep -q 'recovery paused' journal; then exit 1; fi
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
    grep -q 'UUID device returned, rechecking storage' journal
    for _ in $(seq 1 200); do test ! -f interrupted || break; sleep 0.1; done
    test -f interrupted
    mkdir lost-again
    rm init.pid
    ./containerd-shim-runc-v2 -namespace moby -id "$id" &
    shim=$!
    for _ in $(seq 1 50); do test ! -s init.pid || break; sleep 0.1; done
    init=$(cat init.pid)
    mount --bind scope "/proc/$init/cgroup"
    mount --bind runtime "/proc/$shim/cgroup"
    extra_cohort interrupted
    mount --bind lost-again /sys/dev/block
    touch crashed
    wait_log 'storage lost during start, awaiting verified stop'
    wait_log "PID $init: automatic drain sent SIGKILL"
    wait "$shim"
    test ! -d "/proc/$init"
    while read -r pid; do wait "$pid" || test "$?" = 143; done <extra.pids
    test "$(grep -c 'sent SIGTERM' journal)" = 50
    test "$(grep -c 'sent SIGKILL' journal)" = 2
    umount data
    umount /sys/dev/block
else
    # A large workload group can take over a minute to activate.
    touch slow-start
    umount data
    umount /sys/dev/block
fi
wait_log 'target: started' 900
test "$(cat actions)" = started
if test -f slow-start; then
    if grep -Eq 'action failed|systemctl start timed out' journal; then exit 1; fi
    echo 'Slow systemd recovery start completed once after 62 seconds'
fi
if test -n "${spare:-}"; then
    test -f interrupted
    test "$(grep -c 'observed systemd stop' journal)" = 2
    test ! -e "$rootfs"
    "$mg" -c policy check
    echo 'Guarded cleanup of 49 Docker IDs after interrupted startup passed'
    # Capture a fresh generation. A third loss must latch across restarts.
    rm init.pid
    ./containerd-shim-runc-v2 -namespace moby -id "$id" &
    shim=$!
    for _ in $(seq 1 50); do test ! -s init.pid || break; sleep 0.1; done
    init=$(cat init.pid)
    mount --bind scope "/proc/$init/cgroup"
    mount --bind runtime "/proc/$shim/cgroup"
    extra_cohort healthy
    echo "$id running $init" >identity
    for _ in $(seq 1 250); do
        test "$(grep -c 'automatic drain armed' journal)" -lt 2 || break
        sleep 0.1
    done
    test "$(grep -c 'automatic drain armed' journal)" = 2 || { tail -20 journal; exit 1; }
    stop_watcher
    exit_healthy_extras
    kill -9 "$init"
    wait "$shim"
    echo inactive >status
    umount data
    mount --bind lost-again /sys/dev/block
    mkdir "lost-again/$old"
    ln -sf "$loop" "/dev/disk/by-uuid/$uuid"
    start_watcher
    wait_log 'disconnect circuit breaker open'
    sleep 2
    stop_watcher
    start_watcher
    sleep 3
    kill -0 "$watcher"
    test "$(grep -c 'disconnect circuit breaker open' journal)" = 2
    test "$(cat actions)" = started
    if mountpoint -q data; then exit 1; fi
    echo 'Automatic rearming and persistent disconnect circuit breaker passed'
fi
stop_watcher
if test -n "${spare:-}"; then
    # The breaker deliberately leaves data unmounted. Restore the test
    # volume after the watcher exits for io-loop's final marker comparison.
    mount -o noatime,nodev,nosuid "$loop" data
fi
kill -0 "$peer"
kill "$peer"
wait "$peer" || test "$?" = 143
echo 'Interrupted runtime, guarded escalation and remount passed'
