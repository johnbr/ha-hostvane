//! What the package manager is installing right now: portage, apt or dnf.
//!
//! Read from the logs each one writes anyway, so nothing is run and nothing
//! is locked. A log alone can't tell a running transaction from one that was
//! killed, so "active" always means a live process as well.
//!
//! Idle costs a `stat` of a few files every `INTERVAL`: a package manager
//! writes to its log as it starts, and only a changed log is read and only
//! then is the process table searched.
//!
//! Command lines and user names, which some of these logs hold, are never
//! reported.

pub mod apt;
pub mod dnf;
pub mod portage;

use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::procs::parse_stat;
use crate::util::{Root, monotonic, round};

/// Seconds between looks at the logs.
pub const INTERVAL: f64 = 2.0;
/// Least seconds between two `packages` events that only report progress. A
/// start or a finish is always sent at once.
const PROGRESS_GAP: f64 = 10.0;
/// Seconds between searches for a package manager on a host without one yet
/// (dnf has no log until it first runs).
const DETECT_EVERY: f64 = 60.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Current {
    /// Which of `total` this is.
    pub n: Option<u32>,
    /// `llvm-23.1.3`: without the category, epoch or architecture.
    pub name: String,
    pub phase: String,
    /// Unix time this package was started (portage).
    pub started: Option<f64>,
    /// Seconds since then, as of this answer.
    pub elapsed: Option<f64>,
    /// Seconds its last successful build took, any version (portage).
    pub last_duration: Option<f64>,
}

/// Packages not started yet (portage, when its resume list can be matched).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Remaining {
    pub count: u32,
    /// Their last build times, summed.
    pub seconds: f64,
    /// How many have never been built here, so are missing from `seconds`.
    pub unknown: u32,
}

/// The last finished run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct LastRun {
    pub finished: f64,
    pub done: u32,
    pub total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Report {
    /// `portage`, `apt` or `dnf`.
    pub manager: &'static str,
    pub active: bool,
    pub phase: Option<String>,
    /// Unix time the run started.
    pub started: Option<f64>,
    pub total: Option<u32>,
    pub done: Option<u32>,
    pub current: Vec<Current>,
    pub remaining: Option<Remaining>,
    /// Seconds until the whole run is done, as of this answer. `null` when
    /// there is nothing to base it on.
    pub eta: Option<f64>,
    pub last: Option<LastRun>,
    /// Why there are no readings, such as a log this user can't read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Report {
    /// The report with its running times as of `now`.
    pub fn at(mut self, now: f64) -> Report {
        for c in &mut self.current {
            c.elapsed = c.started.map(|t| round((now - t).max(0.0), 0));
        }
        self.eta = self.remaining.and_then(|r| {
            let known = self.current.iter().filter_map(|c| Some((c.last_duration? - c.elapsed?).max(0.0)));
            let left = r.seconds + known.sum::<f64>();
            // Everything still to come is new, or overrunning its last time.
            (left > 0.0).then_some(left)
        });
        self
    }

    /// What a `packages` event is sent for: not the phases, of which portage
    /// logs five a package.
    fn milestone(&self) -> (bool, Option<u32>, Option<u32>, Vec<&str>) {
        (self.active, self.done, self.total, self.current.iter().map(|c| c.name.as_str()).collect())
    }

    /// `portage 14/18 llvm-23.1.3`, for the event and the agent's log.
    pub fn summary(&self) -> String {
        let mut s = self.manager.to_string();
        if !self.active {
            return s + " finished";
        }
        if let (Some(d), Some(t)) = (self.done, self.total) {
            s += &format!(" {d}/{t}");
        }
        match self.current.last() {
            Some(c) => s + " " + &c.name,
            None => s,
        }
    }
}

/// A process a report depends on. The start time tells it from a later one
/// with the same pid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pid {
    pub pid: u32,
    ticks: u64,
}

#[derive(Clone, Debug)]
pub struct Proc {
    pub id: Pid,
    pub comm: String,
    /// Unix time.
    pub start: f64,
}

/// Every process: names and start times only.
pub fn processes(root: &Root) -> Vec<Proc> {
    let Some(btime) = boot_time(root) else { return Vec::new() };
    // SAFETY: sysconf has no side effects.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let Ok(dir) = std::fs::read_dir(root.path("/proc")) else { return Vec::new() };
    dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let st = parse_stat(&root.read(&format!("/proc/{pid}/stat")).ok()?)?;
            Some(Proc { id: Pid { pid, ticks: st.start }, comm: st.comm, start: btime + st.start as f64 / hz })
        })
        .collect()
}

fn boot_time(root: &Root) -> Option<f64> {
    root.read("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

fn alive(root: &Root, p: &Pid) -> bool {
    root.read(&format!("/proc/{}/stat", p.pid)).ok().and_then(|s| parse_stat(&s)).is_some_and(|s| s.start == p.ticks)
}

/// The last `max` bytes of a log, from the start of a line.
pub fn tail(path: &Path, max: u64) -> io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let from = len.saturating_sub(max);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::new();
    // Bounded: the log may be growing.
    f.take(max).read_to_end(&mut buf)?;
    let skip = if from > 0 { buf.iter().position(|b| *b == b'\n').map_or(buf.len(), |i| i + 1) } else { 0 };
    Ok(String::from_utf8_lossy(&buf[skip..]).into_owned())
}

/// The last `max` bytes of a log that its writer rotates to `<log>.1`, which
/// can happen in the middle of a run.
pub fn rotated_tail(path: &Path, max: u64) -> io::Result<String> {
    let log = tail(path, max)?;
    let room = max.saturating_sub(log.len() as u64);
    let mut before = path.as_os_str().to_owned();
    before.push(".1");
    let old = if room > 0 { tail(Path::new(&before), room).unwrap_or_default() } else { String::new() };
    Ok(if old.is_empty() { log } else { old + &log })
}

/// Unix time of `2026-12-30T20:13:23+0000`, as both dnfs log it.
pub fn iso_time(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() != 24 || !s.is_ascii() || b[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    // Days since 1970-01-01, by counting years from March.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + d - 1 - 719_468;
    let east = num(20..22)? * 3600 + num(22..24)? * 60;
    let east = if b[19] == b'-' { -east } else { east };
    Some((days * 86400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)? - east) as f64)
}

/// Unix time of `2026-12-30 20:13:14` in the host's time zone (apt, dpkg).
pub fn local_time(s: &str) -> Option<f64> {
    if s.len() != 19 || !s.is_ascii() {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<i32>().ok();
    // SAFETY: tm is plain data; mktime reads it and may normalise it.
    let t = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = num(0..4)? - 1900;
        tm.tm_mon = num(5..7)? - 1;
        tm.tm_mday = num(8..10)?;
        tm.tm_hour = num(11..13)?;
        tm.tm_min = num(14..16)?;
        tm.tm_sec = num(17..19)?;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    (t != -1).then_some(t as f64)
}

/// `python3-libs-0:3.14.10-2.fc43.x86_64` as `python3-libs-3.14.10-2.fc43`.
pub fn rpm_name(nevra: &str) -> String {
    let s = nevra.rsplit_once('.').map_or(nevra, |(nevr, _arch)| nevr);
    match s.split_once(':') {
        Some((ne, vr)) => match ne.rsplit_once('-') {
            Some((name, epoch)) if epoch.bytes().all(|b| b.is_ascii_digit()) => format!("{name}-{vr}"),
            _ => s.to_string(),
        },
        None => s.to_string(),
    }
}

/// One package manager's reader.
trait Source: Send {
    /// The files whose change means there is something new to read.
    fn watched(&self) -> Vec<PathBuf>;
    /// Read them. The processes are those the report's `active` rests on.
    fn read(&mut self, root: &Root) -> (Report, Vec<Pid>);
}

fn detect(root: &Root) -> Option<Box<dyn Source>> {
    if root.path("/var/db/pkg").is_dir() && root.path("/etc/portage").exists() {
        Some(Box::new(portage::Portage::new(root)))
    } else if root.path("/var/lib/dpkg/status").exists() {
        Some(Box::new(apt::Apt::new(root)))
    } else if dnf::present(root) {
        Some(Box::new(dnf::Dnf::new(root)))
    } else {
        None
    }
}

/// Size, time and identity of each watched file, `None` where it is missing.
type Signature = Vec<Option<(u64, u64, i64, i64)>>;

pub struct PackageCollector {
    root: Root,
    source: Option<Box<dyn Source>>,
    detected: Option<f64>,
    seen: Option<Signature>,
    pids: Vec<Pid>,
    report: Option<Report>,
    /// The report the last event was sent for, and when.
    told: Option<(Report, f64)>,
}

impl PackageCollector {
    pub fn new(root: Root) -> Self {
        PackageCollector { root, source: None, detected: None, seen: None, pids: Vec::new(), report: None, told: None }
    }

    /// Look at the logs. `None` on a host with no package manager we know.
    pub fn collect(&mut self) -> Option<Report> {
        if self.source.is_none() && self.detected.is_none_or(|t| monotonic() - t >= DETECT_EVERY) {
            self.detected = Some(monotonic());
            self.source = detect(&self.root);
        }
        let source = self.source.as_mut()?;
        let sig = |m: Metadata| (m.ino(), m.len(), m.mtime(), m.mtime_nsec());
        let now: Signature = source.watched().iter().map(|p| std::fs::metadata(p).ok().map(sig)).collect();
        // A process that ended without a word to its log was killed.
        let gone = self.pids.iter().any(|p| !alive(&self.root, p));
        if gone || self.seen.as_ref() != Some(&now) {
            let (report, pids) = source.read(&self.root);
            (self.report, self.pids, self.seen) = (Some(report), pids, Some(now));
        }
        self.report.clone()
    }

    /// The event the newest report deserves, if any.
    pub fn news(&mut self) -> Option<String> {
        let r = self.report.as_ref()?;
        let now = monotonic();
        let due = match &self.told {
            // The agent has just started: a run under way is news, an idle
            // package manager is not.
            None => r.active,
            Some((old, at)) => old.active != r.active || (r.milestone() != old.milestone() && now - at >= PROGRESS_GAP),
        };
        if due || self.told.is_none() {
            self.told = Some((r.clone(), now));
        }
        due.then(|| r.summary())
    }
}

/// The groups the agent's user needs for the logs it should read and can't
/// as an ordinary user: `portage` on a Gentoo host.
pub fn groups(root: &Root) -> Vec<&'static str> {
    if portage::Portage::needs_group(root) { vec!["portage"] } else { Vec::new() }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// A scratch root directory, removed when dropped.
    pub struct Scratch(pub PathBuf);

    impl Scratch {
        pub fn new(name: &str) -> Scratch {
            let d = std::env::temp_dir().join(format!("hv-pkg-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("proc")).unwrap();
            fs::write(d.join("proc/stat"), "cpu 0\nbtime 1000000\n").unwrap();
            Scratch(d)
        }

        pub fn root(&self) -> Root {
            Root::new(&self.0)
        }

        pub fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        /// A process started `at` (Unix time).
        pub fn process(&self, pid: u32, comm: &str, args: &[&str], at: f64) {
            // SAFETY: sysconf has no side effects.
            let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
            let ticks = ((at - 1_000_000.0) * hz) as u64;
            let mut f = vec!["0".to_string(); 50];
            f[0] = "S".into();
            f[19] = ticks.to_string();
            self.write(&format!("proc/{pid}/stat"), &format!("{pid} ({comm}) {}", f.join(" ")));
            self.write(&format!("proc/{pid}/cmdline"), &(args.join("\0") + "\0"));
        }

        pub fn kill(&self, pid: u32) {
            fs::remove_dir_all(self.0.join(format!("proc/{pid}"))).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn times() {
        assert_eq!(iso_time("1970-01-01T00:00:00+0000"), Some(0.0));
        assert_eq!(iso_time("2026-12-30T20:13:23+0000"), Some(1_798_661_603.0));
        assert_eq!(iso_time("2026-12-30T12:13:23-0800"), Some(1_798_661_603.0));
        assert_eq!(iso_time("2024-02-29T23:59:59+0530"), Some(1_709_231_399.0));
        assert_eq!(iso_time(" nano           x86_64   "), None);
        // Whatever the zone, an hour is an hour.
        let (a, b) = (local_time("2026-12-30 20:13:14").unwrap(), local_time("2026-12-30 21:13:14").unwrap());
        assert_eq!(b - a, 3600.0);
        assert_eq!(local_time("not a time at all.."), None);
    }

    #[test]
    fn rpm_names() {
        assert_eq!(rpm_name("python3-libs-0:3.14.10-2.fc43.x86_64"), "python3-libs-3.14.10-2.fc43");
        assert_eq!(rpm_name("tree-1.8.0-10.el9.x86_64"), "tree-1.8.0-10.el9");
        assert_eq!(rpm_name("7zip-0:26.06-1.fc43.x86_64"), "7zip-26.06-1.fc43");
        assert_eq!(rpm_name("openssl-libs-1:3.5.1-7.el9.noarch"), "openssl-libs-3.5.1-7.el9");
    }

    #[test]
    fn tails_start_on_a_line() {
        let s = Scratch::new("tail");
        s.write("log", "first line\nsecond\nthird\n");
        assert_eq!(tail(&s.0.join("log"), 1000).unwrap(), "first line\nsecond\nthird\n");
        assert_eq!(tail(&s.0.join("log"), 9).unwrap(), "third\n");
        assert_eq!(rotated_tail(&s.0.join("log"), 1000).unwrap(), "first line\nsecond\nthird\n");
        s.write("log.1", "oldest\nolder\n");
        assert_eq!(rotated_tail(&s.0.join("log"), 1000).unwrap(), "oldest\nolder\nfirst line\nsecond\nthird\n");
        assert_eq!(rotated_tail(&s.0.join("log"), 33).unwrap(), "older\nfirst line\nsecond\nthird\n");
        assert_eq!(rotated_tail(&s.0.join("log"), 9).unwrap(), "third\n");
    }

    #[test]
    fn eta_counts_down_and_gives_up_when_overrunning() {
        let cur = |last| Current { started: Some(1000.0), last_duration: last, ..Default::default() };
        let r = |last, seconds| Report {
            current: vec![cur(last)],
            remaining: Some(Remaining { count: 2, seconds, unknown: 0 }),
            ..Default::default()
        };
        let a = r(Some(500.0), 100.0).at(1200.0);
        assert_eq!((a.current[0].elapsed, a.eta), (Some(200.0), Some(400.0)));
        assert_eq!(r(Some(500.0), 100.0).at(9000.0).eta, Some(100.0), "overrunning: only the rest");
        assert_eq!(r(None, 0.0).at(1200.0).eta, None, "nothing to go by");
        let unmatched = Report { current: vec![cur(Some(500.0))], ..Default::default() };
        assert_eq!(unmatched.at(1200.0).eta, None, "what is still to come is not known");
    }

    #[test]
    fn a_run_is_followed_from_start_to_a_kill() {
        let s = Scratch::new("follow");
        s.write("var/lib/dpkg/status", "");
        let mut c = PackageCollector::new(s.root());
        let idle = c.collect().unwrap();
        assert_eq!((idle.manager, idle.active), ("apt", false));
        assert_eq!(c.news(), None, "idle at start is not news");

        let start = local_time("2026-12-30 20:13:14").unwrap();
        s.process(42, "apt-get", &["apt-get", "install", "tree"], start - 3.0);
        s.write(
            "var/log/apt/history.log",
            "\nStart-Date: 2026-12-30  20:13:14\nCommandline: apt-get install tree\nInstall: tree:amd64 (2.1.0-1)\n",
        );
        assert!(c.collect().unwrap().active);
        assert_eq!(c.news().as_deref(), Some("apt 0/1"));
        s.write("var/log/dpkg.log", "2026-12-30 20:13:14 install tree:amd64 <none> 2.1.0-1\n");
        assert_eq!(c.collect().unwrap().current[0].name, "tree");
        assert_eq!(c.news(), None, "progress so soon after the start waits");

        s.kill(42);
        assert!(!c.collect().unwrap().active, "killed without a word to the log");
        assert_eq!(c.news().as_deref(), Some("apt finished"));
        assert_eq!(c.news(), None);
    }

    #[test]
    fn this_machine_reads() {
        let mut c = PackageCollector::new(Root::new("/"));
        if let Some(r) = c.collect() {
            assert!(["portage", "apt", "dnf"].contains(&r.manager));
        }
        assert!(processes(&Root::new("/")).iter().any(|p| p.id.pid == std::process::id()));
    }
}
