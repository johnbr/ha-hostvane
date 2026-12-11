//! Static facts about the host: identity, OS, kernel, hardware.

use std::ffi::CStr;
use std::path::Path;

use serde::Serialize;

use crate::util::{Root, hex, read_trim_path};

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
