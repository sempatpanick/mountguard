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

Linux tests read the current process's mount table. Windows tests cover parsing, decisions, offline commands and the unsupported-platform response. Tests use synthetic device lookups for failure scenarios. No test requires root or a physical drive.

For a change to diagnostics, include the expected state, exit code and JSON fields. Cover missing evidence and an ordinary successful lookup. Preserve read-only behavior. Keep experiments with disconnection or damaged filesystems on disposable test systems.

## Pull requests

Describe the failure or use case, how the change addresses it, and which platforms you tested. Update examples and documentation when the CLI changes. Commit `Cargo.lock` with dependency updates.

## Release checklist

1. Update the package version, lockfile and changelog. Run all local checks.
2. Test the archives on both target architectures and review the checksums.
3. The release workflow runs on a version tag or manual dispatch. It builds Linux musl archives as workflow artifacts with read-only repository permissions. Publication is a separate maintainer action.
