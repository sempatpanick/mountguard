use crate::{
    config::Mount,
    diagnostics::Identity,
    linux,
    mountinfo::{self, Entry},
};
use std::{ffi::CString, fs, os::unix::fs::MetadataExt, path::Path};

#[derive(Debug, PartialEq)]
pub struct Witness {
    pub(crate) id: u64,
    pub(crate) device: String,
}

// A saved retry counter never authorizes an unmount. Require positive evidence
// collected in this process while this exact mount was still healthy.
pub fn witness(m: &Mount) -> Option<Witness> {
    let table = linux::table().ok()?;
    let entries = mountinfo::parse(&table).ok()?;
    let e = mountinfo::lookup(&entries, &m.path).ok()??;
    if e.read_only
        || !e.full_root
        || e.filesystem != m.filesystem
        || !matches!(linux::identify(&e.device, &m.uuid), Ok(Identity::Verified))
        || linux::table().ok()? != table
    {
        return None;
    }
    Some(Witness {
        id: e.id,
        device: e.device.clone(),
    })
}

fn candidate(m: &Mount, prior: &Witness, entries: &[Entry]) -> Result<(), &'static str> {
    let e = mountinfo::lookup(entries, &m.path)?.ok_or("mount disappeared")?;
    if e.id != prior.id
        || e.device != prior.device
        || e.filesystem != m.filesystem
        || !e.full_root
        || e.read_only
    {
        return Err("stale identity changed or read-only, inspect manually");
    }
    if !mountinfo::isolated(entries, e) {
        return Err("shared mount, alias or submount, inspect manually");
    }
    Ok(())
}

pub fn cleanup(
    m: &Mount,
    prior: Option<&Witness>,
    dry: bool,
) -> Result<&'static str, &'static str> {
    let prior = prior.ok_or("no prior verified mount in this process, inspect manually")?;
    let path = Path::new(&m.path);
    if path == Path::new("/") {
        return Err("root mount refused");
    }
    for p in path.ancestors().skip(1) {
        let meta = fs::symlink_metadata(p).map_err(|_| "cannot inspect mount ancestors")?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err("unsafe mount ancestors");
        }
    }
    let name = CString::new(m.path.as_str()).map_err(|_| "invalid mount path")?;
    let table = linux::table().map_err(|_| "mount table unavailable")?;
    let entries = mountinfo::parse(&table).map_err(|_| "invalid mount table")?;
    candidate(m, prior, &entries)?;
    if !matches!(
        linux::identify(&prior.device, &m.uuid),
        Ok(Identity::Absent)
    ) || linux::table().as_ref() != Ok(&table)
    {
        return Err("device or mount table changed, inspect manually");
    }
    if dry {
        return Ok("would request normal unmount of verified stale mount");
    }
    // SAFETY: name is a NUL-terminated absolute path. Never follow a final
    // symlink, detach lazily, force an unmount or invoke filesystem helpers.
    if unsafe { libc::umount2(name.as_ptr(), libc::UMOUNT_NOFOLLOW) } != 0 {
        return Err("normal unmount failed or busy, inspect manually");
    }
    Ok("normal stale unmount completed, verifying")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_isolated_unchanged_full_mount_is_eligible() {
        let c = crate::config::Config::parse(include_str!("../examples/recovery.toml")).unwrap();
        let m = &c.mounts[0];
        let w = Witness {
            id: 2,
            device: "8:1".into(),
        };
        let table = "1 0 0:1 / / rw - tmpfs tmpfs rw\n2 1 8:1 / /mnt/archive rw - ext4 disk rw\n";
        let check = |s: &str| candidate(m, &w, &mountinfo::parse(s.as_bytes()).unwrap());
        assert!(check(table).is_ok());
        for bad in [
            table.replace("2 1", "3 1"),
            table.replace("8:1", "8:2"),
            table.replace("ext4", "xfs"),
            table.replace("8:1 / ", "8:1 /sub "),
            table.replace("disk rw", "disk ro"),
            table.replace("- ext4", "shared:5 - ext4"),
            table.replace("- tmpfs", "shared:1 - tmpfs"),
            format!("{table}3 2 0:2 / /mnt/archive/nested rw - tmpfs tmpfs rw"),
            format!("{table}3 1 8:1 / /alias rw - ext4 disk rw"),
            format!("{table}3 2 8:2 / /mnt/archive rw - xfs disk rw"),
        ] {
            assert!(check(&bad).is_err(), "{bad}")
        }
        assert!(cleanup(m, None, false).is_err());
    }
}
