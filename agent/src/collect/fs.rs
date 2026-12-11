//! Mounted filesystems: `/proc/<pid>/mountinfo` + `statvfs(3)`.

use std::collections::HashMap;
use std::ffi::CString;

use serde::Serialize;

use crate::config::FsConfig;
use crate::util::{Root, any_glob, round, slug};

#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    /// `major:minor` of the backing device.
    pub dev: String,
    /// Path inside the filesystem that is mounted here (`/` for the whole fs).
    pub fs_root: String,
    pub mountpoint: String,
    pub fstype: String,
    pub source: String,
}

/// Undo mountinfo's octal escapes (`\040` = space, `\011` = tab, ...).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    let mut out = Vec::new();
    for line in text.lines() {
        // id parent major:minor root mountpoint options [optional...] - fstype source superopts
        let Some((pre, post)) = line.split_once(" - ") else { continue };
        let pre: Vec<&str> = pre.split(' ').collect();
        let post: Vec<&str> = post.split(' ').collect();
        if pre.len() < 5 || post.len() < 2 {
            continue;
        }
        out.push(Mount {
            dev: pre[2].to_string(),
            fs_root: unescape(pre[3]),
            mountpoint: unescape(pre[4]),
            fstype: post[0].to_string(),
            source: unescape(post[1]),
        });
    }
    out
}

/// Filesystems that never hold data worth a disk-usage gauge.
const PSEUDO: &[&str] = &[
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "ramfs",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tmpfs",
    "tracefs",
    "iso9660",
    "fuse.portal",
    "fuse.gvfsd-fuse",
    "nfsd",
];

/// Network filesystems. Off by default: `statvfs` on a hung server blocks.
const NETWORK: &[&str] =
    &["nfs", "nfs4", "cifs", "smb3", "smbfs", "ceph", "glusterfs", "fuse.sshfs", "9p", "afs", "davfs", "fuse.rclone"];

/// Choose the mounts to report and collapse duplicates.
///
/// A device mounted more than once (bind mounts, a subdirectory exposed
/// elsewhere) is reported once: at the mount of its whole filesystem if
/// there is one, otherwise at its shortest mountpoint.
pub fn select(mounts: &[Mount], cfg: &FsConfig) -> Vec<Mount> {
    let mut by_dev: HashMap<&str, &Mount> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for m in mounts {
        let explicitly = !cfg.include.is_empty() && any_glob(&cfg.include, &m.mountpoint);
        if any_glob(&cfg.exclude, &m.mountpoint) {
            continue;
        }
        if !cfg.include.is_empty() && !explicitly {
            continue;
        }
        let network = NETWORK.contains(&m.fstype.as_str());
        if !explicitly {
            if PSEUDO.contains(&m.fstype.as_str()) {
                continue;
            }
            if network && !cfg.include_network {
                continue;
            }
            if !network && !m.source.starts_with("/dev/") && m.fstype != "zfs" && m.fstype != "bcachefs" {
                continue;
            }
        }
        match by_dev.get(m.dev.as_str()) {
            None => {
                by_dev.insert(&m.dev, m);
                order.push(&m.dev);
            }
            Some(prev) => {
                let better = (m.fs_root == "/" && prev.fs_root != "/")
                    || (m.fs_root == prev.fs_root && m.mountpoint.len() < prev.mountpoint.len());
                if better {
                    by_dev.insert(&m.dev, m);
                }
            }
        }
    }
    order.into_iter().map(|d| by_dev[d].clone()).collect()
}

/// Stable id HA builds entity ids from: `/` → `root`, `/var/lib/x` → `var_lib_x`.
pub fn mount_id(mountpoint: &str) -> String {
    let s = slug(mountpoint);
    if s.is_empty() { "root".into() } else { s }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FsUsage {
    pub id: String,
    pub mount: String,
    pub fstype: String,
    pub device: String,
    pub total: u64,
    pub free: u64,
    pub available: u64,
    /// As `df` shows it: used ÷ (used + available), so blocks reserved for
    /// root count as neither.
    pub used_percent: f64,
}

pub fn statvfs(root: &Root, m: &Mount) -> Option<FsUsage> {
    let path = root.path(&m.mountpoint);
    let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs writes into the zeroed struct we own.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as u64;
    let total = st.f_blocks as u64 * f;
    let free = st.f_bfree as u64 * f;
    let available = st.f_bavail as u64 * f;
    if total == 0 {
        return None;
    }
    let used = total.saturating_sub(free);
    let denom = used + available;
    Some(FsUsage {
        id: mount_id(&m.mountpoint),
        mount: m.mountpoint.clone(),
        fstype: m.fstype.clone(),
        device: m.source.clone(),
        total,
        free,
        available,
        used_percent: if denom == 0 { 0.0 } else { round(used as f64 * 100.0 / denom as f64, 1) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shapes taken from a real host: a root fs, two data arrays, a /db volume
    // bind-mounted into three service directories, kubelet tmpfs secrets,
    // a container overlay, an NFS import and a path with a space.
    const MI: &str = "\
22 1 0:31 / / rw,relatime shared:1 - btrfs /dev/nvme0n1p3 rw,ssd
23 22 0:5 / /dev rw,nosuid shared:2 - devtmpfs devtmpfs rw
30 22 259:5 / /db rw,relatime shared:9 - xfs /dev/nvme0n1p4 rw
31 22 259:5 /postgresql /var/lib/postgresql rw,relatime shared:9 - xfs /dev/nvme0n1p4 rw
32 22 259:5 /mysql /var/lib/mysql rw,relatime shared:9 - xfs /dev/nvme0n1p4 rw
40 22 9:0 / /z rw,relatime shared:12 - xfs /dev/md0 rw
41 22 9:1 / /y rw,relatime shared:13 - xfs /dev/md1 rw
42 22 0:31 /etc/homeassistant /etc/homeassistant rw shared:1 - btrfs /dev/nvme0n1p3 rw
50 22 0:60 / /var/lib/kubelet/pods/abc/volumes/kubernetes.io~projected/kube-api-access rw - tmpfs tmpfs rw
51 22 0:61 / /var/lib/docker/overlay2/xyz/merged rw - overlay overlay rw
60 22 0:70 / /mnt/nfs rw - nfs4 172.31.0.3:/z/data rw
61 22 8:17 / /media/My\\040Disk rw - ext4 /dev/sdb1 rw
70 22 7:3 / /snap/core/1 ro - squashfs /dev/loop3 ro
";

    fn ids(v: &[Mount]) -> Vec<&str> {
        v.iter().map(|m| m.mountpoint.as_str()).collect()
    }

    #[test]
    fn default_selection_dedupes_bind_mounts() {
        let mounts = parse_mountinfo(MI);
        let cfg = FsConfig::default();
        let got = select(&mounts, &cfg);
        assert_eq!(ids(&got), vec!["/", "/db", "/z", "/y", "/media/My Disk"]);
    }

    #[test]
    fn network_only_when_asked() {
        let mounts = parse_mountinfo(MI);
        let cfg = FsConfig { include_network: true, ..Default::default() };
        assert!(ids(&select(&mounts, &cfg)).contains(&"/mnt/nfs"));
    }

    #[test]
    fn include_list_restricts() {
        let mounts = parse_mountinfo(MI);
        let cfg = FsConfig { include: vec!["/".into(), "/z".into()], ..Default::default() };
        assert_eq!(ids(&select(&mounts, &cfg)), vec!["/", "/z"]);
    }

    #[test]
    fn ids_are_stable() {
        assert_eq!(mount_id("/"), "root");
        assert_eq!(mount_id("/home"), "home");
        assert_eq!(mount_id("/media/My Disk"), "media_my_disk");
    }

    #[test]
    fn statvfs_on_slash_works() {
        let m = Mount {
            dev: "0:0".into(),
            fs_root: "/".into(),
            mountpoint: "/".into(),
            fstype: "x".into(),
            source: "/dev/x".into(),
        };
        let u = statvfs(&Root::new("/"), &m).unwrap();
        assert!(u.total > 0 && u.used_percent >= 0.0 && u.used_percent <= 100.0);
    }
}
