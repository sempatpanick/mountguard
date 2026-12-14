//! A stopped Docker group may leave its rootfs mounts pinning a lost disk.
//! Never traverse the stale filesystem to discover cleanup candidates.
use crate::{
    config::{Config, Mount},
    diagnostics::Identity,
    drain, handoff, inspector, linux,
    mountinfo::{self, Entry},
    orphans, ownership, recovery,
    stale::Witness,
};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub struct Options {
    #[arg(long)]
    mount: String,
    /// Stale mount ID from host mountinfo
    #[arg(long)]
    mount_id: u64,
    /// Stale major:minor, never the returning device
    #[arg(long)]
    device: String,
    /// Target ActiveEnterTimestampMonotonic from the lost activation
    #[arg(long)]
    activation: u64,
    /// Perform the ordinary unmounts. Default is inspection only.
    #[arg(long)]
    apply: bool,
}

pub fn run(config: &Config, args: &Options, json: bool) -> Result<u8, String> {
    let _lock = args.apply.then(recovery::lock).transpose()?;
    let mount = config
        .mounts
        .iter()
        .find(|m| m.name == args.mount && m.recovery.cleanup_overlays)
        .ok_or("expected a configured overlay recovery mount")?;
    let prior = Witness {
        id: args.mount_id,
        device: args.device.clone(),
    };
    let plan = Plan::prepare(config, mount, &prior, args.activation, None)?;
    let paths: Vec<_> = plan.children.keys().cloned().collect();
    if args.apply {
        plan.release()?;
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"released": args.apply, "overlays": paths, "mount":mount.path})
        );
    } else {
        let action = if args.apply {
            "released"
        } else {
            "would release"
        };
        for path in paths {
            println!("{action} {path}");
        }
        println!("{action} {}", mount.path);
    }
    Ok(0)
}

fn layers(root: &str, options: &[u8]) -> bool {
    let Ok(options) = std::str::from_utf8(options) else {
        return false;
    };
    let base = format!("{root}/containerd/io.containerd.snapshotter.v1.overlayfs/snapshots/");
    let snapshot = |path: &str, suffix: &str| {
        let n = path.strip_prefix(&base)?.strip_suffix(suffix)?;
        let id = n.parse::<u64>().ok()?;
        (id > 0 && id.to_string() == n).then_some(id)
    };
    let mut upper = None;
    let mut work = None;
    let mut lower = false;
    for option in options.split(',') {
        match option.split_once('=') {
            Some(("upperdir", p)) if upper.is_none() => {
                let Some(id) = snapshot(p, "/fs") else {
                    return false;
                };
                upper = Some(id);
            }
            Some(("workdir", p)) if work.is_none() => {
                let Some(id) = snapshot(p, "/work") else {
                    return false;
                };
                work = Some(id);
            }
            Some(("lowerdir", p)) if !lower => {
                if !p.split(':').all(|s| snapshot(s, "/fs").is_some()) {
                    return false;
                }
                lower = true;
            }
            Some(("upperdir" | "workdir" | "lowerdir", _)) => return false,
            _ => continue,
        }
    }
    lower && upper.is_some() && upper == work
}

type Tree = BTreeMap<String, Witness>;

fn children(m: &Mount, prior: &Witness, entries: &[Entry]) -> Result<Tree, &'static str> {
    let parent = mountinfo::lookup(entries, &m.path)?.ok_or("stale parent disappeared")?;
    if parent.id != prior.id
        || parent.device != prior.device
        || parent.filesystem != m.filesystem
        || !parent.full_root
        || parent.read_only
        || m.path == "/"
    {
        return Err("stale parent changed or read-only");
    }
    let prefix = format!("{}/", m.path);
    let docker = format!("{prefix}docker/rootfs/overlayfs/");
    let mut tree = Tree::new();
    for e in entries {
        if e.path.starts_with(prefix.as_bytes()) {
            let path = std::str::from_utf8(&e.path).map_err(|_| "unexpected submount path")?;
            if e.parent != prior.id
                || !e.full_root
                || !path
                    .strip_prefix(&docker)
                    .is_some_and(|id| m.recovery.drain_containers.iter().any(|s| s == id))
                || !e
                    .overlay_options
                    .as_deref()
                    .is_some_and(|o| layers(&m.path, o))
                || mountinfo::lookup(entries, path)?.is_none()
                || entries
                    .iter()
                    .any(|other| other.id != e.id && other.device == e.device)
            {
                return Err("unexpected child mount or Docker layer, cleanup refused");
            }
            tree.insert(
                path.to_owned(),
                Witness {
                    id: e.id,
                    device: e.device.clone(),
                },
            );
        } else if (e.device == prior.device && e.id != prior.id) || e.parent == prior.id {
            return Err("stale parent has another alias or child");
        }
    }
    Ok(tree)
}

pub struct Plan<'a> {
    config: &'a Config,
    mount: &'a Mount,
    prior: &'a Witness,
    activation: u64,
    returned: (PathBuf, String),
    children: Tree,
    removed: Vec<String>,
    deadline: Option<u64>,
}

impl<'a> Plan<'a> {
    pub fn prepare(
        config: &'a Config,
        mount: &'a Mount,
        prior: &'a Witness,
        activation: u64,
        deadline: Option<u64>,
    ) -> Result<Self, &'static str> {
        if !mount.recovery.cleanup_overlays || activation == 0 {
            return Err("overlay cleanup needs an authorized group activation");
        }
        drain::host().map_err(|_| "overlay cleanup requires host root")?;
        for path in Path::new(&mount.path).ancestors().skip(1) {
            let meta = fs::symlink_metadata(path).map_err(|_| "cannot inspect mount ancestors")?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err("unsafe mount ancestors");
            }
        }
        let table = linux::table().map_err(|_| "mount table unavailable")?;
        let entries = mountinfo::parse(&table).map_err(|_| "invalid mount table")?;
        let children = children(mount, prior, &entries)?;
        if children.is_empty() {
            return Err("waiting for host release, no Docker overlays");
        }
        if !matches!(
            linux::identify(&prior.device, &mount.uuid),
            Ok(Identity::Absent)
        ) {
            return Err("old device has not disappeared");
        }
        let returned = recovery::device(mount)?;
        if prior.device == returned.1
            || entries.iter().any(|e| e.device == returned.1)
            || !recovery::probe(&returned.0, mount)
        {
            return Err("returning device busy or signature unverified");
        }
        let plan = Self {
            config,
            mount,
            prior,
            activation,
            returned,
            children,
            removed: Vec::new(),
            deadline,
        };
        plan.check(false)?;
        Ok(plan)
    }

    fn check(&self, released: bool) -> Result<(), &'static str> {
        let m = self.mount;
        let config = self.config;
        ownership::check(config).map_err(|_| "cannot verify recovery ownership")?;
        let group = config.drain_group(&m.name).ok_or("missing Docker group")?;
        if handoff::inactive(config, group).ok() != Some(self.activation) {
            return Err("Docker group still busy or activation changed");
        }
        if !orphans::tasks()
            .map_err(|_| "runtime inspection failed")?
            .is_empty()
        {
            return Err("runtime tasks still present");
        }
        let fstab = fs::read_to_string("/etc/fstab").map_err(|_| "cannot inspect fstab")?;
        recovery::options(&fstab, m)?;
        let table = linux::table().map_err(|_| "mount table unavailable")?;
        let entries = mountinfo::parse(&table).map_err(|_| "invalid mount table")?;
        let devices = [&self.prior.device, &self.returned.1]
            .into_iter()
            .chain(self.children.values().map(|w| &w.device))
            .chain(&self.removed)
            .map(String::as_str);
        if entries
            .iter()
            .any(|e| e.device == self.returned.1 || self.removed.contains(&e.device))
            || (released && mountinfo::occupied(&entries, &m.path, &self.prior.device))
            || (!released && children(m, self.prior, &entries)? != self.children)
        {
            return Err("mount tree changed during Docker cleanup");
        }
        let refs = inspector::scan(config.use_inspector, &entries, devices, true)
            .map_err(|_| "overlay reference scan failed")?;
        if released {
            refs.require_release()?;
        } else {
            refs.require_idle()?;
        }
        if self
            .deadline
            .is_some_and(|limit| recovery::now_secs() >= limit)
        {
            return Err("overlay cleanup deadline reached");
        }
        if !matches!(
            linux::identify(&self.prior.device, &m.uuid),
            Ok(Identity::Absent)
        ) || recovery::device(m)? != self.returned
            || linux::table().as_ref() != Ok(&table)
        {
            return Err("device or mounts changed during Docker cleanup");
        }
        Ok(())
    }

    pub fn release(mut self) -> Result<(), &'static str> {
        while let Some(path) = self.children.keys().next().cloned() {
            self.check(false)?;
            unmount(&path)?;
            self.removed
                .push(self.children.remove(&path).unwrap().device);
        }
        self.check(false)?;
        unmount(&self.mount.path)?;
        self.check(true)
    }
}

fn unmount(path: &str) -> Result<(), &'static str> {
    let path = CString::new(path).map_err(|_| "invalid mount path")?;
    // SAFETY: a live NUL-terminated absolute path, no force or lazy detach.
    if unsafe { libc::umount2(path.as_ptr(), libc::UMOUNT_NOFOLLOW) } != 0 {
        eprintln!(
            "mountguard: cannot release {path:?}: {}",
            std::io::Error::last_os_error()
        );
        return Err("ordinary unmount failed, inspect manually");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_pinned_root_and_exact_allowlisted_docker_layers() {
        let mut cfg = Config::parse(include_str!("../examples/migration.toml")).unwrap();
        let m = &mut cfg.mounts[0];
        m.path = "/srv".into();
        let id = "ab".repeat(32);
        m.recovery.drain_containers.push(id.clone());
        let prior = Witness {
            id: 128,
            device: "8:1".into(),
        };
        let base = "/srv/containerd/io.containerd.snapshotter.v1.overlayfs/snapshots";
        let tree = format!(
            "1 0 0:1 / / rw - tmpfs tmpfs rw\n128 1 8:1 / /srv rw shared:177 - ext4 /dev/sda1 rw\n289 128 0:46 / /srv/docker/rootfs/overlayfs/{id} rw shared:265 - overlay overlay ro,lowerdir={base}/2/fs:{base}/1/fs,upperdir={base}/3/fs,workdir={base}/3/work,uuid=null\n"
        );
        let check = |s: &str| children(m, &prior, &mountinfo::parse(s.as_bytes()).unwrap());
        assert_eq!(check(&tree).unwrap().len(), 1);
        for bad in [
            tree.replace("128 1 ", "129 1 "),
            tree.replace("8:1 ", "8:2 "),
            tree.replace(&id, &"cd".repeat(32)),
            tree.replace("3/work", "4/work"),
            tree.replace("2/fs", "../fs"),
            tree.replace("overlay overlay", "overlay other"),
            tree.replace("289 128", "289 1"),
            tree.replace("/srv/docker", "/srv/other"),
            format!("{tree}4 128 0:3 / /srv/other rw - tmpfs tmpfs rw\n"),
            format!("{tree}4 1 8:1 / /alias rw - ext4 /dev/sda1 rw\n"),
            format!("{tree}4 1 0:46 / /alias rw - overlay overlay rw\n"),
            format!(
                "{tree}4 289 0:3 / /srv/docker/rootfs/overlayfs/{id}/nested rw - tmpfs tmpfs rw\n"
            ),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
    }
}
