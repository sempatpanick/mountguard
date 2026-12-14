# Contributing

Start by reproducing a mount state with a small fixture in `tests/fixtures`. Use synthetic device identifiers and keep unrelated mount entries out of reports.

## Local checks

Install stable Rust with rustfmt and Clippy. Run these commands from the repository root.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Linux tests read the current process's mount table. Windows tests cover parsing, decisions, offline commands and the unsupported-platform response. Cargo tests use synthetic device lookups for failure scenarios and require neither root nor a physical drive.

For the separate privileged integration test, use a disposable Linux runner with loop devices, util-linux, e2fsprogs and xfsprogs. Run `sudo bash tests/recovery-loop.sh target/release/mountguard ext4`, then repeat with `xfs`. The script uses a private mount namespace, formats a fresh regular file and attaches it to a temporary loop device. The standard Cargo test suite remains unprivileged.

Run the systemd tests only on a disposable VM with systemd and jq. The group and handoff tests exercise real units. `sudo bash tests/systemd-inspector.sh target/release/mountguard --disposable-vm` uses temporary system units, a root-only socket and the packaged recovery capabilities. See the CI workflow for the complete sequence.

For a change to diagnostics, include the expected state, exit code and JSON fields. Cover missing evidence and an ordinary successful lookup. Preserve read-only behavior. Keep experiments with disconnection or damaged filesystems on disposable test systems.

## Recovery and stability tests

Use a disposable Linux VM with root access, loop devices, ext4 and XFS tools, util-linux, GNU coreutils and device-mapper. Run from the repository root after building the release binary.

```sh
mg=target/release/mountguard
sudo sh tests/io-loop.sh "$mg" ext4 --stall
for fs in ext4 xfs; do
    sudo env MOUNTGUARD_TEST_CYCLES=60 sh tests/io-loop.sh "$mg" "$fs" --cycles
done
rustc --edition 2024 tests/fixtures/shim.rs -o target/test-shim
sudo sh tests/drain-loop.sh "$mg" target/test-shim
sudo bash tests/systemd-degraded.sh "$mg" --disposable-vm
sudo bash tests/systemd-trial.sh "$mg" --disposable-vm --docker
```

The stall test suspends a temporary device-mapper target, checks the timeout and outstanding worker count, then resumes I/O. The cycle test unmounts an image and withdraws its UUID link inside a private namespace. It restarts the watcher during one outage, verifies the payload and marker after each remount and checks memory, children, descriptors and duplicate actions. CI runs six cycles per filesystem. Manual CI runs accept 4–500 cycles. For longer local runs increase `MOUNTGUARD_TEST_CYCLES`.

The interrupted runtime test uses a private PID namespace, real pidfds and fixture responses for Docker, systemd and cgroups. It rejects changed identities and unlisted tasks, restarts the watcher during the grace period and verifies that an unrelated process survives. The persistent case enrolls 49 IDs, interrupts a managed start with one surviving init and 48 shim-only processes, verifies rearming, then checks that a third loss blocks remount across restarts.

The degraded systemd test starts the packaged controller with the persistent drop-in, a missing disk and no saved identities. It checks automatic restart without granting cleanup authority. The separate systemd trial requires a running Docker engine and jq. It stops and restarts a real container around the remount and compares file hashes from inside the container.

### USB hardware acceptance

Only use a disposable USB disk on an isolated test host. Unexpected removal can lose data. Set up one non-root mount, its marker, any application checks and a separate reviewed recovery controller. Keep the executable and config on independent storage. With jq and Bash installed, run the observer in another terminal.

```sh
bash tests/usb-acceptance.sh --disposable-host target/release/mountguard test.toml 3 180
```

The observer never performs recovery. Disconnect the test disk when prompted, then reconnect it after confirmed loss. The test requires the old device and UUID link to disappear, the same identity to return and two consecutive successful read and health checks. The last arguments set cycles and the per-phase time limit in seconds. Record the host, USB bridge, kernel and recovery times. Check application data and logs separately. A simulated outage does not establish hardware acceptance.

## Pull requests

Describe the failure or use case, how the change addresses it, and which platforms you tested. Update examples and documentation when the CLI changes. Commit `Cargo.lock` with dependency updates.

## Release checklist

1. Update the package version, lockfile and changelog. Run all local checks.
2. Test the archives on both target architectures and review the checksums.
3. The release workflow runs on a version tag or manual dispatch. It builds Linux musl archives as workflow artifacts with read-only repository permissions. Publication is a separate maintainer action.
