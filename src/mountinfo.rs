use std::str;

#[derive(Debug)]
pub struct Entry {
    pub id: u64,
    #[cfg(target_os = "linux")]
    pub shared: bool,
    #[cfg(target_os = "linux")]
    pub overlay_options: Option<Vec<u8>>,
    pub parent: u64,
    pub path: Vec<u8>,
    pub device: String,
    pub filesystem: String,
    pub full_root: bool,
    pub read_only: bool,
}

#[cfg(target_os = "linux")]
pub fn occupied(entries: &[Entry], path: &str, device: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    entries.iter().any(|entry| {
        entry.device == device
            || std::path::Path::new(std::ffi::OsStr::from_bytes(&entry.path)).starts_with(path)
    })
}

#[cfg(target_os = "linux")]
pub fn isolated(entries: &[Entry], target: &Entry) -> bool {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
    let path = Path::new(OsStr::from_bytes(&target.path));
    !target.shared
        && entries.iter().any(|e| e.id == target.parent && !e.shared)
        && !entries.iter().any(|e| {
            e.id != target.id
                && (e.device == target.device
                    || Path::new(OsStr::from_bytes(&e.path)).starts_with(path))
        })
}

// Paths in mountinfo are byte strings. Never turn invalid UTF-8 into a match
// for a configured U+FFFD, or decode a literal backslash twice.
fn decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = input.iter().copied();
    let mut result = Vec::with_capacity(input.len());
    while let Some(byte) = bytes.next() {
        result.push(if byte == b'\\' {
            match [bytes.next()?, bytes.next()?, bytes.next()?] {
                [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7'] => {
                    (a - b'0') * 64 + (b - b'0') * 8 + (c - b'0')
                }
                _ => return None,
            }
        } else {
            byte
        });
    }
    Some(result)
}

fn read_only(options: &[u8]) -> Option<bool> {
    match options.split(|&b| b == b',').next()? {
        b"ro" => Some(true),
        b"rw" => Some(false),
        _ => None,
    }
}

fn parse_line(line: &[u8]) -> Option<Entry> {
    let mut fields = line.split(|&b| b == b' ');
    let id = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    let parent = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    let device = str::from_utf8(fields.next()?).ok()?;
    let (major, minor) = device.split_once(':')?;
    let device = format!(
        "{}:{}",
        major.parse::<u32>().ok()?,
        minor.parse::<u32>().ok()?
    );
    let root = fields.next()?;
    let path = decode(fields.next()?)?;
    if root.is_empty() || !path.starts_with(b"/") {
        return None;
    }
    let mount_ro = read_only(fields.next()?)?;
    // Optional fields, including propagation tags, precede the separator.
    #[cfg(target_os = "linux")]
    let mut shared = false;
    loop {
        let tag = fields.next()?;
        if tag == b"-" {
            break;
        }
        #[cfg(target_os = "linux")]
        if tag.starts_with(b"shared:") {
            shared = true;
        }
    }
    let filesystem = str::from_utf8(fields.next()?).ok()?.to_owned();
    // Docker's nsfs mounts can have symbolic roots like net:[4026531840].
    // Keep their mount points in the tree without treating them as full roots.
    if !root.starts_with(b"/") && filesystem != "nsfs" {
        return None;
    }
    let _source = fields.next()?;
    let options = fields.next()?;
    let super_ro = read_only(options)?;
    Some(Entry {
        id,
        #[cfg(target_os = "linux")]
        shared,
        #[cfg(target_os = "linux")]
        overlay_options: (filesystem == "overlay" && _source == b"overlay")
            .then(|| options.to_vec()),
        parent,
        path,
        device,
        filesystem,
        full_root: root == b"/",
        read_only: mount_ro || super_ro,
    })
}

pub fn parse(data: &[u8]) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (i, line) in data.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        entries
            .push(parse_line(line).ok_or_else(|| format!("invalid mountinfo at line {}", i + 1))?);
    }
    if entries.is_empty() {
        return Err("empty mount table".into());
    }
    Ok(entries)
}

// A mount can remain in the table after an ancestor is overmounted.
// Require one unambiguous chain from the namespace root to the target.
pub fn lookup<'a>(entries: &'a [Entry], path: &str) -> Result<Option<&'a Entry>, &'static str> {
    let mut parent = None;
    let mut prefixes = vec!["/"];
    if path != "/" {
        prefixes.extend(path.match_indices('/').skip(1).map(|(i, _)| &path[..i]));
        prefixes.push(path);
    }
    for prefix in prefixes {
        let mut matches = entries.iter().filter(|e| e.path == prefix.as_bytes());
        let Some(entry) = matches.next() else {
            if prefix == "/" {
                return Err("namespace root unavailable");
            }
            if prefix == path {
                return Ok(None);
            }
            continue;
        };
        if matches.next().is_some() || parent.is_some_and(|id| entry.parent != id) {
            return Err("stacked or hidden mount");
        }
        if prefix == path {
            return Ok(Some(entry));
        }
        parent = Some(entry.id);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/mountinfo");

    #[test]
    fn decodes_paths_once_and_checks_both_option_sets() {
        let data = parse(SAMPLE).unwrap();
        for path in ["/media/My Disk", r"/back\040up"] {
            assert!(lookup(&data, path).unwrap().unwrap().read_only);
        }
        assert_eq!(decode(br"\377"), Some(vec![255]));
        assert!(lookup(&data, "/sr").unwrap().is_none());
        assert!(lookup(&data, "/srv/log").unwrap().is_none());
    }

    #[test]
    fn refuses_stacked_or_hidden_mounts() {
        let mut data = parse(SAMPLE).unwrap();
        data.push(parse_line(b"20 1 8:9 / /srv/data rw - ext4 none rw").unwrap());
        assert!(lookup(&data, "/srv/data").is_err());
        data.push(parse_line(b"22 2 8:3 / /srv rw - ext4 none rw").unwrap());
        assert!(lookup(&data, "/srv").is_err());
    }

    #[test]
    fn namespace_mounts_do_not_invalidate_unrelated_storage() {
        let mut table = SAMPLE.to_vec();
        table.extend_from_slice(
            b"\n6 1 0:4 net:[12345] /run/docker/netns/default rw shared:10 - nsfs nsfs rw\n",
        );
        let entries = parse(&table).unwrap();
        let namespace = lookup(&entries, "/run/docker/netns/default")
            .unwrap()
            .unwrap();
        assert_eq!(namespace.filesystem, "nsfs");
        assert!(!namespace.full_root);
        assert_eq!(lookup(&entries, "/srv").unwrap().unwrap().device, "8:2");
        assert!(parse(b"1 2 8:0 invalid / rw - ext4 none rw").is_err());
        assert!(parse(b"1 2 0:4 net:[1] relative rw - nsfs nsfs rw").is_err());
    }

    #[test]
    fn broken_input_is_a_diagnostic_error() {
        assert!(parse(b"").is_err());
        assert!(parse(b"1 2 8:0 / / rw ext4 none rw").is_err());
        assert!(parse(b"1 2 8:0 / / rw - ext4 none bad").is_err());
    }
}
