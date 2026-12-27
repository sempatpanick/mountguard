#!/usr/bin/python3 -I
"""Boot and post-mount retries for a dedicated /srv Docker host."""
import json
from pathlib import Path
import subprocess
import tomllib

CONFIG = Path("/etc/mountguard/recovery.toml")
STATE = Path("/var/lib/mountguard-recovery")
GUARD = [str(Path(__file__).with_name("mountguard")), "-c", str(CONFIG)]
BOOT = Path("/proc/sys/kernel/random/boot_id").read_text()
INVENTORY = STATE / "last-healthy-containers.json"


def run(*args, timeout=25):
    return subprocess.check_output(args, text=True, timeout=timeout).strip()


def properties(unit, keys):
    output = run("systemctl", "show", "--all", "-p", keys, "--", unit)
    return dict(line.split("=", 1) for line in output.splitlines())


def checkpoint(name, default):
    path = STATE / (name + ".json")
    if not path.exists():
        return default
    version, _, data = json.loads(path.read_bytes())
    if version != 1:
        raise ValueError("unknown checkpoint format")
    return data


def permitted(config):
    run("systemctl", "is-active", "--quiet", "mountguard-recovery.service")
    for unit in config["conflict_units"]:
        if properties(unit, "LoadState,ActiveState") != dict(LoadState="masked", ActiveState="inactive"):
            raise RuntimeError("competing recovery owner")
    history = checkpoint("disconnects", {})
    if len(history.get("losses", [])) >= 3:
        raise RuntimeError("waiting for disconnect cooldown")
    boot, stopped = checkpoint("services", [None, {}])
    if boot == BOOT and stopped:
        raise RuntimeError("watcher owns the current restart")


def verified(config):
    permitted(config)
    if checkpoint("recovery", {}):
        raise RuntimeError("waiting for watcher to verify the mount")
    run(*GUARD, "check")
    return run("findmnt", "-rn", "-M", "/srv", "-O", "rw", "-o", "ID")


def interrupted_containers(previous, containers):
    return [
        item["Id"] for item in containers
        if item["Id"] in previous
        and item["State"]["Status"] == "exited"
        and item["State"]["ExitCode"] == 255
        and item["HostConfig"]["RestartPolicy"]["Name"] in ("always", "unless-stopped")
    ]


def reconcile():
    config = tomllib.loads(CONFIG.read_text())
    mount, = config["mounts"]
    group, = config["services"]
    if mount["path"] != "/srv" or group["name"] != "srv-workloads.target":
        raise ValueError("expected the dedicated /srv workload group")
    device = Path("/dev/disk/by-uuid") / mount["uuid"]
    if not device.is_block_device():
        print("Waiting for the configured SSD")
        return

    if not Path("/srv").is_mount():
        # Only the first boot mount with no previous device needs help.
        # During live loss the watcher owns every remount and release check.
        incident = checkpoint("recovery", {}).get(mount["name"], {})
        target = properties(group["name"], "ActiveEnterTimestampMonotonic,ActiveState,Job")
        if incident.get("previous_device") or target != dict(
            ActiveEnterTimestampMonotonic="0", ActiveState="inactive", Job=""
        ):
            return
        permitted(config)
        if properties("srv.mount", "What,Job") != dict(What=str(device), Job=""):
            return
        if Path("/srv").is_symlink() or any(Path("/srv").iterdir()):
            raise RuntimeError("occupied mount point")
        run("systemctl", "start", "srv.mount", timeout=180)
        return

    mount_id = verified(config)
    units = [group["name"], *group["members"], *group["resume_services"]]
    output = run("systemctl", "show", "--all", "-p", "ActiveState,Job", "--", *units)
    states = [dict(line.split("=", 1) for line in block.splitlines()) for block in output.split("\n\n")]
    if len(states) != len(units) or any(s["Job"] for s in states):
        return
    if any(s["ActiveState"] != "active" for s in states):
        if verified(config) != mount_id:
            return
        run("systemctl", "start", "--", *units, timeout=300)
    run(*GUARD, "health")
    daemon = properties("docker.service", "InvocationID")["InvocationID"]
    last = json.loads(INVENTORY.read_bytes()) if INVENTORY.exists() else {}
    if last.get("daemon") != daemon and last.get("ids"):
        # Only restore an interrupted, previously verified container by full ID.
        # A successful one-shot job, deleted container or new ID is never started.
        ids = set(run("docker", "ps", "-aq", "--no-trunc", "--filter", "status=exited").split())
        candidates = sorted(ids.intersection(last["ids"]))
        if candidates:
            items = json.loads(run("docker", "inspect", "--type", "container", *candidates))
            for container in interrupted_containers(last["ids"], items):
                if verified(config) != mount_id:
                    return
                run("docker", "start", container, timeout=120)
                print("Restored interrupted container", container[:12])
                return

    record = checkpoint("automatic-drain", None)
    if not record or record["boot"] != BOOT or str(record["mount_id"]) != mount_id:
        return
    if record["starting"] or record["pending"] or not record["cohort"]:
        return
    ids = sorted(record["executables"])
    current = dict(daemon=daemon, ids=ids)
    if current == last or sorted(run("docker", "ps", "-q", "--no-trunc").split()) != ids:
        return
    temp = INVENTORY.with_suffix(".tmp")
    temp.write_text(json.dumps(current))
    temp.replace(INVENTORY)
    print("Verified workload inventory:", len(ids), "containers")


if __name__ == "__main__":
    reconcile()
