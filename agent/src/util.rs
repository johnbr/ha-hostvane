//! Small helpers shared by the collectors and the server.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The filesystem root that `/proc`, `/sys` and `/etc` are read under.
///
/// `/` normally. When the agent runs in a container with the host's root
/// mounted at, say, `/host`, every collector reads `/host/proc/...` instead.
#[derive(Clone, Debug)]
pub struct Root(PathBuf);

impl Root {
    pub fn new(p: impl Into<PathBuf>) -> Self {
        Root(p.into())
    }

    pub fn is_slash(&self) -> bool {
        self.0 == Path::new("/")
    }

    /// `rel` is an absolute-looking path such as `/proc/stat`.
    pub fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel.trim_start_matches('/'))
    }

    /// Read a whole file into `buf`, reusing its allocation.
    pub fn read_into(&self, rel: &str, buf: &mut String) -> io::Result<()> {
        buf.clear();
        File::open(self.path(rel))?.read_to_string(buf)?;
        Ok(())
    }

    pub fn read(&self, rel: &str) -> io::Result<String> {
        let mut s = String::new();
        self.read_into(rel, &mut s)?;
        Ok(s)
    }

    /// Read a short file and trim it; `None` if it is missing, unreadable or empty.
    pub fn read_trim(&self, rel: &str) -> Option<String> {
        read_trim_path(&self.path(rel))
    }
}

pub fn read_trim_path(p: &Path) -> Option<String> {
    let mut s = String::new();
    File::open(p).ok()?.read_to_string(&mut s).ok()?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn clock(id: libc::clockid_t) -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime only writes the timespec we pass it.
    unsafe { libc::clock_gettime(id, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

/// Seconds on CLOCK_MONOTONIC, which stops while the machine is suspended.
pub fn monotonic() -> f64 {
    clock(libc::CLOCK_MONOTONIC)
}

/// Seconds on CLOCK_BOOTTIME, which keeps counting through a suspend.
pub fn boottime() -> f64 {
    clock(libc::CLOCK_BOOTTIME)
}

/// Unix time, seconds.
pub fn wall() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Shell-style glob with `*` (any run, `/` included) and `?` (one character).
pub fn glob_match(pat: &str, s: &str) -> bool {
    let p = pat.as_bytes();
    let t = s.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn any_glob(pats: &[String], s: &str) -> bool {
    pats.iter().any(|p| glob_match(p, s))
}

/// Lower-case `[a-z0-9_]` identifier, for stable ids HA can build entity ids from.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_us = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_us = false;
        } else if !last_us {
            out.push('_');
            last_us = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Round to `dp` decimal places, for payload values HA will round anyway.
pub fn round(x: f64, dp: i32) -> f64 {
    let m = 10f64.powi(dp);
    (x * m).round() / m
}

pub fn hex(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Log a line to stderr; OpenRC and systemd both capture it.
#[macro_export]
macro_rules! log {
    ($lvl:literal, $($arg:tt)*) => {
        eprintln!("{} {} {}", $crate::util::log_time(), $lvl, format_args!($($arg)*))
    };
}

pub fn log_time() -> String {
    let mut t: libc::time_t = 0;
    // SAFETY: time() and localtime_r only write to the locals we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::time(&mut t);
        libc::localtime_r(&t, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("lxc*", "lxc1234abc"));
        assert!(glob_match("/var/lib/kubelet*", "/var/lib/kubelet/pods/x/volumes"));
        assert!(glob_match("eth?", "eth0"));
        assert!(!glob_match("eth?", "eth10"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
        assert!(!glob_match("docker*", "br-docker"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Package id 0"), "package_id_0");
        assert_eq!(slug("/var/lib/x"), "var_lib_x");
        assert_eq!(slug("  Tctl!! "), "tctl");
    }

    #[test]
    fn root_paths() {
        let r = Root::new("/host");
        assert_eq!(r.path("/proc/stat"), PathBuf::from("/host/proc/stat"));
        assert!(Root::new("/").is_slash());
    }
}
