//! Debian's apt, from its own history and dpkg's log.
//!
//! apt writes the whole list of packages to `/var/log/apt/history.log` before
//! it starts dpkg, and an `End-Date` when it is done. dpkg logs each step to
//! `/var/log/dpkg.log`. Anything that installs through apt's library
//! (apt-get, aptitude, unattended-upgrades, PackageKit) writes both; a bare
//! `dpkg -i` has no list, and is not reported.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::{Current, LastRun, Pid, Report, Source, local_time, processes, tail};
use crate::util::Root;

const HISTORY: &str = "/var/log/apt/history.log";
const DPKG: &str = "/var/log/dpkg.log";
/// A release upgrade lists a few thousand packages in some 200 KB, and dpkg
/// logs about 600 bytes for each.
const TAIL: u64 = 2 * 1024 * 1024;
/// The programs that write the history (the kernel keeps 15 characters).
const WRITERS: [&str; 6] = ["apt", "apt-get", "aptitude", "unattended-upgr", "packagekitd", "synaptic"];

/// The newest entry in apt's history.
#[derive(Debug, Default, PartialEq)]
struct Entry<'a> {
    /// Local time, as dpkg writes it.
    start: String,
    end: Option<String>,
    /// `name:arch` in the order listed, and whether it is to be removed.
    packages: Vec<(&'a str, bool)>,
}

/// `2026-12-30  20:13:14` with one space, as in dpkg's log.
fn stamp(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn newest_entry(history: &str) -> Option<Entry<'_>> {
    let mut e: Option<Entry> = None;
    for (key, value) in history.lines().filter_map(|l| l.split_once(": ")) {
        match (key, &mut e) {
            ("Start-Date", _) => e = Some(Entry { start: stamp(value), ..Default::default() }),
            ("End-Date", Some(e)) => e.end = Some(stamp(value)),
            ("Install" | "Reinstall" | "Upgrade" | "Downgrade" | "Remove" | "Purge", Some(e)) => {
                // less:amd64 (590-2), nano:amd64 (7.2-1, automatic)
                let gone = matches!(key, "Remove" | "Purge");
                e.packages.extend(value.split("), ").filter_map(|p| Some((p.split_once(" (")?.0, gone))));
            }
            _ => {}
        }
    }
    e
}

#[derive(Debug, Default, PartialEq)]
struct Progress {
    done: u32,
    phase: Option<&'static str>,
    /// Which of the listed packages this phase is at, and how many it has
    /// begun: dpkg unpacks a whole batch and then configures it.
    at: Option<(u32, String)>,
}

fn progress(e: &Entry, dpkg: &str) -> Progress {
    // apt lists an architecture-independent package under the machine's
    // architecture, dpkg as `:all`.
    let name = |p: &'_ str| p.split(':').next().unwrap_or(p).to_string();
    let listed: HashMap<&str, (&str, bool)> = e.packages.iter().map(|p| (p.0, *p)).collect();
    let by_name: HashMap<String, (&str, bool)> = e.packages.iter().map(|p| (name(p.0), *p)).collect();
    let find = |p: &str| match p.split_once(':') {
        Some((name, "all")) => by_name.get(name).copied(),
        _ => listed.get(p).copied(),
    };
    let mut r = Progress::default();
    let mut done: HashSet<&str> = HashSet::new();
    let mut begun: HashMap<&str, HashSet<&str>> = HashMap::new();
    for l in dpkg.lines() {
        let (Some(when), Some(what)) = (l.get(..19), l.get(20..)) else { continue };
        if when < e.start.as_str() || e.end.as_deref().is_some_and(|end| when > end) {
            continue;
        }
        let mut w = what.split(' ');
        let phase = match w.next() {
            Some("install" | "upgrade") => "Unpacking",
            Some("configure") => "Configuring",
            Some("remove" | "purge") => "Removing",
            Some("trigproc") => {
                (r.phase, r.at) = (Some("Processing triggers"), None);
                continue;
            }
            Some("status") => {
                // A package about to be removed is first logged as installed.
                let gone = match w.next() {
                    Some("installed") => false,
                    Some("not-installed" | "config-files") => true,
                    _ => continue,
                };
                if let Some((p, _)) = w.next().and_then(find).filter(|p| p.1 == gone) {
                    done.insert(p);
                }
                continue;
            }
            _ => continue,
        };
        // A package apt didn't list is one dpkg handles along the way.
        let Some((p, _)) = w.next().and_then(find) else { continue };
        let set = begun.entry(phase).or_default();
        set.insert(p);
        r.phase = Some(phase);
        r.at = Some((set.len() as u32, name(p)));
    }
    r.done = done.len() as u32;
    r
}

pub struct Apt {
    history: PathBuf,
    dpkg: PathBuf,
}

impl Apt {
    pub fn new(root: &Root) -> Self {
        Apt { history: root.path(HISTORY), dpkg: root.path(DPKG) }
    }
}

impl Source for Apt {
    fn watched(&self) -> Vec<PathBuf> {
        vec![self.history.clone(), self.dpkg.clone()]
    }

    fn read(&mut self, root: &Root) -> (Report, Vec<Pid>) {
        let mut r = Report { manager: "apt", ..Default::default() };
        let history = match tail(&self.history, TAIL) {
            Ok(t) => t,
            // Not used yet, or rotated a moment ago.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (r, Vec::new()),
            Err(e) => {
                r.error = Some(format!("{HISTORY}: {e}"));
                return (r, Vec::new());
            }
        };
        let Some(entry) = newest_entry(&history).filter(|e| !e.packages.is_empty()) else { return (r, Vec::new()) };
        let p = progress(&entry, &tail(&self.dpkg, TAIL).unwrap_or_default());
        let total = entry.packages.len() as u32;
        if let Some(end) = &entry.end {
            r.last = local_time(end).map(|finished| LastRun { finished, done: p.done, total });
            return (r, Vec::new());
        }
        // No end yet: whoever wrote the entry was running before it, so a
        // later apt doesn't revive the entry of one that was killed.
        let start = local_time(&entry.start);
        let writer = processes(root)
            .into_iter()
            .find(|x| WRITERS.contains(&x.comm.as_str()) && start.is_some_and(|s| x.start <= s + 2.0));
        let Some(writer) = writer else { return (r, Vec::new()) };
        r.active = true;
        r.started = start;
        r.total = Some(total);
        r.done = Some(p.done);
        r.phase = Some(p.phase.unwrap_or("Starting").into());
        r.current =
            p.at.into_iter()
                .map(|(n, name)| Current {
                    n: Some(n),
                    name,
                    phase: p.phase.unwrap_or_default().into(),
                    ..Default::default()
                })
                .collect();
        (r, vec![writer.id])
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;

    // Recorded in a Debian 12 container, `apt-get install tree less nano`.
    const LOGGED: &str = "
Start-Date: 2026-12-30  20:13:14
Commandline: apt-get install -y tree less nano
Install: libgpm2:amd64 (1.20.7-10+b1, automatic), less:amd64 (590-2.1~deb12u2), nano:amd64 (7.2-1+deb12u1), libncursesw6:amd64 (6.4-4, automatic), tree:amd64 (2.1.0-1)
";
    const STEPS: &str = "2026-12-30 20:13:14 startup archives unpack
2026-12-30 20:13:14 install less:amd64 <none> 590-2.1~deb12u2
2026-12-30 20:13:14 status half-installed less:amd64 590-2.1~deb12u2
2026-12-30 20:13:14 status unpacked less:amd64 590-2.1~deb12u2
2026-12-30 20:13:14 install libncursesw6:amd64 <none> 6.4-4
2026-12-30 20:13:14 status triggers-pending libc-bin:amd64 2.36-9+deb12u14
2026-12-30 20:13:14 status unpacked libncursesw6:amd64 6.4-4
2026-12-30 20:13:14 startup packages configure
2026-12-30 20:13:14 configure libgpm2:amd64 1.20.7-10+b1 <none>
2026-12-30 20:13:14 status half-configured libgpm2:amd64 1.20.7-10+b1
2026-12-30 20:13:14 status installed libgpm2:amd64 1.20.7-10+b1
2026-12-30 20:13:14 configure less:amd64 590-2.1~deb12u2 <none>
2026-12-30 20:13:15 status installed less:amd64 590-2.1~deb12u2
2026-12-30 20:13:15 trigproc libc-bin:amd64 2.36-9+deb12u14 <none>
2026-12-30 20:13:15 status installed libc-bin:amd64 2.36-9+deb12u14
";

    fn first(n: usize) -> String {
        STEPS.lines().take(n).map(|l| format!("{l}\n")).collect()
    }

    #[test]
    fn follows_dpkg_through_its_phases() {
        let e = newest_entry(LOGGED).unwrap();
        assert_eq!((e.packages.len(), e.end.as_deref()), (5, None));
        let at = |n: usize| {
            let p = progress(&e, &first(n));
            (p.done, p.phase, p.at.map(|(n, name)| format!("{n} {name}")))
        };
        assert_eq!(at(1), (0, None, None));
        assert_eq!(at(5), (0, Some("Unpacking"), Some("2 libncursesw6".into())));
        assert_eq!(at(9), (0, Some("Configuring"), Some("1 libgpm2".into())));
        assert_eq!(at(13), (2, Some("Configuring"), Some("2 less".into())));
        // libc-bin wasn't in the list, so it doesn't count.
        assert_eq!(at(15), (2, Some("Processing triggers"), None));
    }

    #[test]
    fn counts_only_this_entry_and_matches_arch_all() {
        let history = "\nStart-Date: 2026-12-29  08:00:00\nInstall: old:amd64 (1)\nEnd-Date: 2026-12-29  08:00:09\n
Start-Date: 2026-12-30  09:00:00\nUpgrade: tzdata:amd64 (1, 2), libc6:i386 (1, 2)\nRemove: nano:amd64 (7)\n";
        let e = newest_entry(history).unwrap();
        assert_eq!(e.packages, [("tzdata:amd64", false), ("libc6:i386", false), ("nano:amd64", true)]);
        let p = progress(
            &e,
            "2026-12-29 08:00:05 status installed tzdata:all 1
2026-12-30 09:00:01 status installed nano:amd64 7
2026-12-30 09:00:01 remove nano:amd64 7 <none>
2026-12-30 09:00:01 status config-files nano:amd64 7
2026-12-30 09:00:02 upgrade tzdata:all 1 2
2026-12-30 09:00:03 status installed tzdata:all 2
2026-12-30 09:00:03 status installed libc6:amd64 2
",
        );
        assert_eq!((p.done, p.phase), (2, Some("Unpacking")), "not yesterday's, nor the other libc6");
        let p = progress(
            &e,
            "2026-12-30 09:00:01 status installed nano:amd64 7\n2026-12-30 09:00:01 remove nano:amd64 7 <none>\n",
        );
        assert_eq!((p.done, p.phase), (0, Some("Removing")), "on its way out, not done");
    }

    #[test]
    fn active_needs_the_process_that_wrote_the_entry() {
        let s = Scratch::new("apt");
        s.write("var/log/apt/history.log", LOGGED);
        s.write("var/log/dpkg.log", &first(5));
        let start = local_time("2026-12-30 20:13:14").unwrap();
        let mut apt = Apt::new(&s.root());
        assert!(!apt.read(&s.root()).0.active, "killed: nobody is running");
        s.process(7, "apt", &["apt", "list"], start + 500.0);
        assert!(!apt.read(&s.root()).0.active, "a later apt is not that run");
        s.process(8, "apt-get", &["apt-get", "install"], start - 20.0);
        let (r, pids) = apt.read(&s.root());
        assert_eq!((r.active, r.done, r.total, pids.len()), (true, Some(0), Some(5), 1));
        assert_eq!((r.current[0].n, r.current[0].name.as_str()), (Some(2), "libncursesw6"));

        s.write("var/log/apt/history.log", &format!("{LOGGED}End-Date: 2026-12-30  20:13:15\n"));
        s.write("var/log/dpkg.log", STEPS);
        let (r, pids) = apt.read(&s.root());
        assert_eq!((r.active, pids.len()), (false, 0), "finished, though apt-get hasn't exited yet");
        assert_eq!(r.last, Some(LastRun { finished: start + 1.0, done: 2, total: 5 }));
    }
}
