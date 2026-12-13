use crate::diagnostics::Identity;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

pub fn table() -> Result<Vec<u8>, String> {
    fs::read("/proc/self/mountinfo").map_err(|e| format!("cannot read /proc/self/mountinfo: {e}"))
}

// Compare device numbers instead of trusting mount source strings such as
// /dev/root. Only inspect metadata in sysfs and udev, never the data mount.
pub fn identify(device: &str, uuid: &str) -> Result<Identity, String> {
    let blocks = Path::new("/sys/dev/block");
    fs::metadata(blocks).map_err(|e| format!("cannot inspect {}: {e}", blocks.display()))?;
    if !blocks
        .join(device)
        .try_exists()
        .map_err(|e| format!("cannot inspect {device}: {e}"))?
    {
        return Ok(Identity::Absent);
    }
    let path = Path::new("/dev/disk/by-uuid").join(uuid);
    let meta = fs::metadata(&path).map_err(|e| format!("cannot verify {}: {e}", path.display()))?;
    if !meta.file_type().is_block_device() {
        return Err(format!("{} is not a block device", path.display()));
    }
    let id = meta.rdev();
    let expected = format!("{}:{}", libc::major(id), libc::minor(id));
    Ok(if expected == device {
        Identity::Verified
    } else {
        Identity::Different(expected)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_real_mount_table() {
        let table = super::table().unwrap();
        let entries = crate::mountinfo::parse(&table).unwrap();
        // A stacked root may be ambiguous, but the table must contain records.
        assert!(!entries.is_empty());
    }
}
