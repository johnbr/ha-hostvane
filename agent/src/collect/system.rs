//! Static facts about the host: identity, OS, kernel, hardware.

use std::ffi::CStr;
use std::path::Path;

use serde::Serialize;

use crate::util::{Root, hex, read_trim_path, round};

#[derive(Clone, Debug, Default, Serialize)]
pub struct OsRelease {
    pub id: Option<String>,
    pub name: Option<String>,
    pub pretty_name: Option<String>,
    pub version_id: Option<String>,
}

pub fn parse_os_release(text: &str) -> OsRelease {
    let mut o = OsRelease::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
        match k.trim() {
            "ID" => o.id = Some(v),
            "NAME" => o.name = Some(v),
            "PRETTY_NAME" => o.pretty_name = Some(v),
            "VERSION_ID" => o.version_id = Some(v),
            _ => {}
        }
    }
    o
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Hardware {
    pub vendor: Option<String>,
    pub product: Option<String>,
    pub board: Option<String>,
    pub cpu_model: Option<String>,
    pub cpu_count: u32,
}

pub fn cpu_model(cpuinfo: &str) -> Option<String> {
    for key in ["model name", "Hardware", "Model", "cpu model"] {
        for line in cpuinfo.lines() {
            if let Some((k, v)) = line.split_once(':')
                && k.trim() == key
            {
                let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Uname {
    pub nodename: String,
    pub release: String,
    pub machine: String,
}

pub fn uname() -> Uname {
    // SAFETY: uname fills the zeroed struct; its fields are NUL-terminated.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return Uname::default();
    }
    let s = |f: &[libc::c_char]| unsafe { CStr::from_ptr(f.as_ptr()) }.to_string_lossy().into_owned();
    Uname { nodename: s(&u.nodename), release: s(&u.release), machine: s(&u.machine) }
}

pub fn cpu_count() -> u32 {
    // SAFETY: sysconf has no memory side effects.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n > 0 { n as u32 } else { 1 }
}

/// A stable, non-reversible id for this machine: SHA-256 of the systemd
/// machine id (salted, so it can't be joined to other uses of that id),
/// falling back to a random id persisted in the state directory.
pub fn host_id(root: &Root, state_dir: &Path) -> String {
    let mid = root.read_trim("/etc/machine-id").or_else(|| root.read_trim("/var/lib/dbus/machine-id"));
    if let Some(m) = mid {
        let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, format!("hostvane:{m}").as_bytes());
        return hex(&d.as_ref()[..12]);
    }
    let p = state_dir.join("host_id");
    if let Some(id) = read_trim_path(&p) {
        return id;
    }
    let mut b = [0u8; 12];
    let _ = aws_lc_rs::rand::fill(&mut b);
    let id = hex(&b);
    let _ = std::fs::write(&p, format!("{id}\n"));
    id
}

pub fn hostname(root: &Root, uname: &Uname) -> String {
    if root.is_slash() {
        return uname.nodename.clone();
    }
    root.read_trim("/etc/hostname").unwrap_or_else(|| uname.nodename.clone())
}

pub fn hardware(root: &Root) -> Hardware {
    let dmi = |f: &str| {
        root.read_trim(&format!("/sys/class/dmi/id/{f}"))
            .filter(|v| !v.eq_ignore_ascii_case("To be filled by O.E.M.") && !v.eq_ignore_ascii_case("Default string"))
    };
    Hardware {
        vendor: dmi("sys_vendor"),
        product: dmi("product_name")
            .or_else(|| root.read_trim("/proc/device-tree/model").map(|s| s.trim_end_matches('\0').to_string())),
        board: dmi("board_name"),
        cpu_model: root.read("/proc/cpuinfo").ok().as_deref().and_then(cpu_model),
        cpu_count: cpu_count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release() {
        let o = parse_os_release("NAME=Gentoo\nID=gentoo\nPRETTY_NAME=\"Gentoo Linux\"\nVERSION_ID=\"2.18\"\n");
        assert_eq!(o.id.as_deref(), Some("gentoo"));
        assert_eq!(o.pretty_name.as_deref(), Some("Gentoo Linux"));
        assert_eq!(o.version_id.as_deref(), Some("2.18"));
    }

    #[test]
    fn cpu_models() {
        let x86 = "processor\t: 0\nmodel name\t: Intel(R) Core(TM)   i5-8500T CPU @ 2.10GHz\n";
        assert_eq!(cpu_model(x86).as_deref(), Some("Intel(R) Core(TM) i5-8500T CPU @ 2.10GHz"));
        let pi = "processor\t: 0\nBogoMIPS\t: 108.00\nModel\t\t: Raspberry Pi 4 Model B Rev 1.4\n";
        assert_eq!(cpu_model(pi).as_deref(), Some("Raspberry Pi 4 Model B Rev 1.4"));
    }

    #[test]
    fn uname_works() {
        let u = uname();
        assert!(!u.release.is_empty() && !u.machine.is_empty());
    }
}

// ------------------------------------------------------------ clock, kernel

/// The kernel's view of clock discipline (`adjtimex`), as left by chrony
/// or ntpd.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Clock {
    pub synced: bool,
    pub offset_ms: f64,
    pub est_error_ms: f64,
    pub max_error_ms: f64,
}

pub fn clock() -> Option<Clock> {
    const STA_UNSYNC: i32 = 0x0040;
    const STA_NANO: i32 = 0x2000;
    const TIME_ERROR: i32 = 5;
    // SAFETY: modes = 0 only reads; the kernel fills the struct we pass.
    let mut t: libc::timex = unsafe { std::mem::zeroed() };
    let state = unsafe { libc::adjtimex(&mut t) };
    if state < 0 {
        return None;
    }
    let off = if t.status & STA_NANO != 0 { t.offset as f64 / 1e6 } else { t.offset as f64 / 1e3 };
    Some(Clock {
        synced: t.status & STA_UNSYNC == 0 && state != TIME_ERROR,
        offset_ms: round(off, 3),
        est_error_ms: round(t.esterror as f64 / 1e3, 3),
        max_error_ms: round(t.maxerror as f64 / 1e3, 3),
    })
}

/// Kernel tables that fill up, and memory errors.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct KernelCounters {
    pub open_files_percent: Option<f64>,
    pub conntrack_percent: Option<f64>,
    /// EDAC corrected and uncorrected memory errors since boot, if the
    /// machine has an EDAC driver loaded.
    pub memory_errors_corrected: Option<u64>,
    pub memory_errors_uncorrected: Option<u64>,
}

pub fn kernel_counters(root: &Root) -> KernelCounters {
    let open_files_percent = root.read_trim("/proc/sys/fs/file-nr").and_then(|t| {
        let f: Vec<f64> = t.split_ascii_whitespace().filter_map(|x| x.parse().ok()).collect();
        (f.len() == 3 && f[2] > 0.0).then(|| round(f[0] * 100.0 / f[2], 2))
    });
    let num = |p: &str| root.read_trim(p).and_then(|s| s.parse::<f64>().ok());
    let conntrack_percent =
        match (num("/proc/sys/net/netfilter/nf_conntrack_count"), num("/proc/sys/net/netfilter/nf_conntrack_max")) {
            (Some(c), Some(m)) if m > 0.0 => Some(round(c * 100.0 / m, 2)),
            _ => None,
        };
    let (mut ce, mut ue, mut any) = (0u64, 0u64, false);
    if let Ok(d) = std::fs::read_dir(root.path("/sys/devices/system/edac/mc")) {
        for e in d.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with("mc") || !n[2..].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let get = |f: &str| {
                root.read_trim(&format!("/sys/devices/system/edac/mc/{n}/{f}")).and_then(|s| s.parse::<u64>().ok())
            };
            if let (Some(c), Some(u)) = (get("ce_count"), get("ue_count")) {
                ce += c;
                ue += u;
                any = true;
            }
        }
    }
    KernelCounters {
        open_files_percent,
        conntrack_percent,
        memory_errors_corrected: any.then_some(ce),
        memory_errors_uncorrected: any.then_some(ue),
    }
}
