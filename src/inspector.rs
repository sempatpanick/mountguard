//! One bounded metadata request per root-only systemd socket connection.
//! Neither side accepts paths, PIDs, commands or a configurable endpoint.
use crate::{
    linux,
    mountinfo::{self, Entry},
    references::{self, Scan},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    time::Duration,
};

const SOCKET: &str = "/run/mountguard-inspector.sock";
const LIMIT: u64 = 65536;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: String,
    mount_ns: u64,
    pid_ns: u64,
    devices: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    check_namespaces: bool,
}

fn request(devices: Vec<String>) -> io::Result<Request> {
    Ok(Request {
        version: env!("CARGO_PKG_VERSION").into(),
        mount_ns: fs::metadata("/proc/self/ns/mnt")?.ino(),
        pid_ns: fs::metadata("/proc/self/ns/pid")?.ino(),
        devices,
        check_namespaces: false,
    })
}

fn read_message(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(io::Error::other("inspector message too large"));
    }
    Ok(data)
}

fn respond(input: &[u8]) -> Result<Scan, String> {
    let req: Request = serde_json::from_slice(input).map_err(|_| "invalid inspector request")?;
    let local = request(Vec::new()).map_err(|e| e.to_string())?;
    if req.version != local.version {
        return Err(format!(
            "inspector version mismatch: helper {}, use the same release for both binaries",
            local.version
        ));
    }
    if req.mount_ns != local.mount_ns || req.pid_ns != local.pid_ns {
        return Err("inspector namespace mismatch: check PID and mount namespaces".into());
    }
    for device in &req.devices {
        if !device
            .split_once(':')
            .is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())
        {
            return Err("invalid inspector device number".into());
        }
    }
    let table = linux::table()?;
    let entries = mountinfo::parse(&table)?;
    let result = references::scan(
        &entries,
        req.devices.iter().map(String::as_str),
        req.check_namespaces,
    )
    .map_err(|e| e.to_string())?;
    if table != linux::table()? {
        return Err("mount table changed during reference scan".into());
    }
    Ok(result)
}

pub fn serve() -> Result<(), String> {
    let bytes = read_message(io::stdin().lock()).map_err(|e| e.to_string())?;
    let result = respond(&bytes);
    serde_json::to_writer(io::stdout().lock(), &result).map_err(|e| e.to_string())
}

pub fn scan<'a>(
    use_inspector: bool,
    entries: &[Entry],
    devices: impl Iterator<Item = &'a str>,
    check_namespaces: bool,
) -> io::Result<Scan> {
    if !use_inspector {
        return references::scan(entries, devices, check_namespaces);
    }
    let dir = fs::symlink_metadata("/run")?;
    let meta = fs::symlink_metadata(SOCKET)?;
    if !dir.is_dir()
        || dir.uid() != 0
        || dir.mode() & 0o022 != 0
        || !meta.file_type().is_socket()
        || meta.uid() != 0
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::other("unsafe inspector socket or parent"));
    }
    let mut query = request(devices.map(str::to_owned).collect())?;
    query.check_namespaces = check_namespaces;
    let payload = serde_json::to_vec(&query)?;
    if payload.len() as u64 > LIMIT {
        return Err(io::Error::other("too many devices for inspector"));
    }
    let mut stream = UnixStream::connect(SOCKET)?;
    let timeout = Some(Duration::from_secs(20));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    stream.write_all(&payload)?;
    stream.shutdown(Shutdown::Write)?;
    let bytes = read_message(stream)?;
    let result: Result<Scan, String> = serde_json::from_slice(&bytes)?;
    let scan = result.map_err(inspector_error)?;
    if scan.namespaces_checked != check_namespaces
        || scan.peer_mount_processes > scan.other_namespaces
        || scan.permission_denied > scan.incomplete
        || scan.detached_total > scan.total
        || scan.items.len() != scan.total.min(references::SAMPLE_LIMIT)
        || scan.truncated != (scan.total > scan.items.len())
        || scan.items.iter().filter(|r| r.detached).count()
            != scan.detached_total.min(scan.items.len())
    {
        return Err(io::Error::other("inconsistent inspector response"));
    }
    Ok(scan)
}

fn inspector_error(error: String) -> io::Error {
    let version = env!("CARGO_PKG_VERSION");
    if error == "inspector version or namespace mismatch" {
        return io::Error::other(format!(
            "older inspector reported version or namespace mismatch, require helper {version} in the same PID and mount namespaces"
        ));
    }
    io::Error::other(format!("controller {version}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_same_version_namespace_and_device_numbers() {
        let mut req = request(vec!["8:1".into()]).unwrap();
        let check = |r: &Request| respond(&serde_json::to_vec(r).unwrap()).map(|_| ());
        req.mount_ns += 1;
        assert!(check(&req).unwrap_err().contains("namespace mismatch"));
        req.mount_ns -= 1;
        req.pid_ns += 1;
        assert!(check(&req).unwrap_err().contains("namespace mismatch"));
        req.pid_ns -= 1;
        req.version.clear();
        let err = check(&req).unwrap_err();
        assert!(err.contains("version mismatch") && err.contains(env!("CARGO_PKG_VERSION")));
        let legacy = inspector_error("inspector version or namespace mismatch".into()).to_string();
        assert!(legacy.contains("older inspector") && legacy.contains(env!("CARGO_PKG_VERSION")));
        req.version = env!("CARGO_PKG_VERSION").into();
        req.devices.push("/dev/anything".into());
        assert!(check(&req).is_err());
        assert!(read_message(io::repeat(0)).is_err());
    }
}
