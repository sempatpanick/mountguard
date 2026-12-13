# Reporting a security issue

Report vulnerabilities privately to the repository maintainer. If GitHub private vulnerability reporting is available, use **Security → Report a vulnerability**. Otherwise request a private contact channel without posting exploit details.

Include the version, operating system, mount namespace, minimal reproduction and expected behavior. Redact hostnames, real UUIDs, internal paths and unrelated mount records.

Run MountGuard with the least privileges needed to read metadata. Protect configuration files from untrusted writers. Treat output as potentially sensitive. MountGuard assumes trusted kernel and device metadata and cannot authorize storage access or guarantee data integrity.
