# Reporting a security issue

Report vulnerabilities privately to the repository maintainer. If GitHub private vulnerability reporting is available, use **Security → Report a vulnerability**. Otherwise request a private contact channel without posting exploit details.

Include the version, operating system, mount namespace, minimal reproduction and expected behavior. Redact hostnames, real UUIDs, internal paths and unrelated mount records.

Run MountGuard with the least privileges needed to read metadata. Protect configuration files from untrusted writers. Treat output as potentially sensitive. MountGuard assumes trusted kernel and device metadata and cannot authorize storage access or guarantee data integrity.

Keep Docker socket access out of the observation service. Protect the separate discovery job, executable, configuration and inventory directory from untrusted writes. A control process can change the state of explicitly managed workloads. Review its configuration and service manager permissions before use. Keep webhook URLs private and redact service names when sharing logs.

Recovery is a privileged operation. Use only trusted local devices with unique UUIDs and a trusted configuration, fstab, executable and target hierarchy. A cloned filesystem can carry the same UUID. Metadata checks cannot authenticate storage. Never run competing recovery managers for the same mount. See [recovery limitations](docs/recovery.md) before enabling writes.

Keep controller state in a protected root-owned directory on independent storage. Treat checkpoint files as sensitive authorization data. Review group dependencies and all management flags before starting a controller. Only use stale cleanup where the host mount namespace, procfs and sysfs are trusted and no other process manages that mount. A normal unmount can affect workloads. See [advanced recovery](docs/advanced-recovery.md).
