//! Fedora's and Red Hat's dnf, from its logs.
//!
//! dnf5 logs everything to `/var/log/dnf5.log` with its process id: the
//! downloads, how many packages the transaction has (as it verifies them)
//! and each one as it is installed. dnf4 prints its transaction summary to
//! `/var/log/dnf.log` and each package to `/var/log/dnf.rpm.log`, without a
//! process id.
//!
//! dnf4 writes these logs in the user's language, so on a host set to another
//! one there may be nothing to recognise and nothing is reported.

use std::path::PathBuf;

use super::{Current, LastRun, Pid, Report, Source, iso_time, processes, rotated_tail, rpm_name};
use crate::util::Root;

const DNF5: &str = "/var/log/dnf5.log";
const DNF4: &str = "/var/log/dnf.log";
const DNF4_RPM: &str = "/var/log/dnf.rpm.log";
/// Both rotate at 1 MB. dnf5 logs at debug level: installing 100 packages is
/// some 500 KB.
const TAIL: u64 = 2 * 1024 * 1024;

pub fn present(root: &Root) -> bool {
    [DNF5, DNF4, "/usr/bin/dnf5", "/usr/bin/dnf"].iter().any(|p| root.path(p).exists())
}

/// One run of either dnf.
#[derive(Clone, Debug, Default, PartialEq)]
struct Run {
    /// dnf5 only.
    pid: Option<u32>,
    started: f64,
    last: f64,
    ended: bool,
    phase: &'static str,
    /// It got as far as changing the system.
    transaction: bool,
    total: Option<u32>,
    done: u32,
    current: Option<(Option<u32>, String)>,
    /// New packages in the transaction; none when it only removes.
    incoming: u32,
    installed: u32,
    removed: u32,
}

/// `2026-12-30T20:13:32+0000 [19] INFO text`: time, pid if any, and text.
fn split_line(l: &str) -> Option<(f64, Option<u32>, &str)> {
    let t = iso_time(l.get(..24)?)?;
    let rest = l.get(25..)?;
    let (pid, rest) = match rest.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((p, r)) => (p.parse().ok(), r),
        None => (None, rest),
    };
    let (_level, text) = rest.split_once(' ')?;
    Some((t, pid, text))
}

/// `"python3-0:3.14.10-2.fc43.x86_64" total 31156`, from the quote on.
fn quoted(s: &str) -> Option<String> {
    Some(rpm_name(s.strip_prefix('"')?.split_once('"')?.0))
}

fn dnf5_run(log: &str) -> Option<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (t, pid, text) in log.lines().filter_map(split_line) {
        if text.starts_with("--- DNF5 launched") {
            runs.push(Run { pid, started: t, last: t, ..Default::default() });
            continue;
        }
        // No launch line: it is before the part of the log we read.
        let i = runs.iter().rposition(|r| r.pid == pid).unwrap_or_else(|| {
            runs.push(Run { pid, started: t, ..Default::default() });
            runs.len() - 1
        });
        let r = &mut runs[i];
        r.last = t;
        if text == "DNF5 finished" {
            r.ended = true;
        } else if let Some(url) = text.strip_prefix("[librepo] Downloading: ") {
            if let Some(file) = url.rsplit('/').next().and_then(|f| f.strip_suffix(".rpm")) {
                r.phase = "Downloading";
                r.current = Some((None, rpm_name(file)));
            }
        } else if let Some(event) = text.strip_prefix("RPM callback ") {
            let total = |s: &str| s.parse::<u32>().ok();
            if let Some(n) = event.strip_prefix("verify start, total ").and_then(total) {
                (r.phase, r.current, r.incoming, r.transaction) = ("Verifying", None, n, true);
                r.total = Some(n);
            } else if let Some(n) = event.strip_prefix("transaction start, total ").and_then(total) {
                // Every element, the old half of each upgrade included: the
                // number that counts only when nothing new comes in.
                (r.phase, r.current, r.transaction) = ("Preparing", None, true);
                if r.incoming == 0 {
                    r.total = Some(n);
                }
            } else if let Some(p) = event.strip_prefix("install start ").and_then(quoted) {
                (r.phase, r.transaction) = ("Installing", true);
                r.current = Some((Some(r.installed + 1), p));
            } else if event.starts_with("install stop ") {
                r.installed += 1;
            } else if let Some(p) = event.strip_prefix("uninstall start ").and_then(quoted) {
                r.transaction = true;
                if r.incoming + r.installed > 0 {
                    (r.phase, r.current) = ("Cleaning up", Some((None, p)));
                } else {
                    (r.phase, r.current) = ("Removing", Some((Some(r.removed + 1), p)));
                }
            } else if event.starts_with("uninstall stop ") {
                r.removed += 1;
            }
            // Installs count even if the line with their number is out of reach.
            r.done = if r.incoming + r.installed > 0 { r.installed } else { r.removed };
        }
    }
    // A search or a list is a run too, with nothing to show.
    runs.into_iter().rev().find(|r| !r.phase.is_empty())
}

fn dnf4_run(log: &str, rpm: &str) -> Option<Run> {
    let mut run: Option<Run> = None;
    let mut found: Option<Run> = None;
    // Unix time the transaction itself began.
    let mut began = f64::MAX;
    let mut summary = false;
    for l in log.lines() {
        let Some((t, _, text)) = split_line(l) else {
            // The transaction's table is one message over many lines.
            if l == "Transaction Summary" {
                summary = true;
            } else if let (true, Some(r)) = (summary, run.as_mut()) {
                let mut w = l.split_whitespace();
                if let (Some("Install" | "Upgrade" | "Downgrade" | "Reinstall" | "Remove"), Some(n)) =
                    (w.next(), w.next().and_then(|n| n.parse::<u32>().ok()))
                {
                    *r.total.get_or_insert(0) += n;
                }
            }
            continue;
        };
        summary = false;
        if text == "--- logging initialized ---" {
            run = Some(Run { started: t, last: t, ..Default::default() });
            continue;
        }
        let Some(r) = run.as_mut() else { continue };
        r.last = t;
        match text.trim_end() {
            "Downloading Packages:" => r.phase = "Downloading",
            "Running transaction check" | "Running transaction test" => r.phase = "Verifying",
            "Running transaction" => {
                (r.phase, r.transaction) = ("Preparing", true);
                began = t;
            }
            "Complete!" => r.ended = true,
            _ => {}
        }
        if !r.phase.is_empty() {
            found = Some(r.clone());
        }
    }
    let mut r = found?;
    if !r.transaction {
        return Some(r);
    }
    for (t, _, text) in rpm.lines().filter_map(split_line).filter(|x| x.0 >= began) {
        // Logged as rpm is about to handle the package.
        let Some((action, p)) = text.split_once(": ") else { continue };
        r.last = r.last.max(t);
        match action {
            "Installed" | "Install" | "Upgrade" | "Downgrade" | "Reinstall" | "Erase" | "Removed" => {
                r.installed += 1;
                r.phase = if matches!(action, "Erase" | "Removed") { "Removing" } else { "Installing" };
                r.current = Some((Some(r.installed), rpm_name(p)));
            }
            // The old half of an upgrade, once the new one is in.
            "Upgraded" | "Downgraded" | "Reinstalled" | "Obsoleted" | "Cleanup" => {
                (r.phase, r.current) = ("Cleaning up", Some((None, rpm_name(p))));
            }
            _ => {}
        }
    }
    let at_one = !r.ended && matches!(r.phase, "Installing" | "Removing");
    r.done = r.installed - u32::from(at_one && r.installed > 0);
    Some(r)
}

pub struct Dnf {
    dnf5: PathBuf,
    dnf4: PathBuf,
    rpm: PathBuf,
}

impl Dnf {
    pub fn new(root: &Root) -> Self {
        Dnf { dnf5: root.path(DNF5), dnf4: root.path(DNF4), rpm: root.path(DNF4_RPM) }
    }
}

impl Source for Dnf {
    fn watched(&self) -> Vec<PathBuf> {
        vec![self.dnf5.clone(), self.dnf4.clone(), self.rpm.clone()]
    }

    fn read(&mut self, root: &Root) -> (Report, Vec<Pid>) {
        let mut r = Report { manager: "dnf", ..Default::default() };
        let mut read = |p: &PathBuf| match rotated_tail(p, TAIL) {
            Ok(t) => t,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    r.error = Some(format!("{}: {e}", p.display()));
                }
                String::new()
            }
        };
        let (five, four, rpm) = (read(&self.dnf5), read(&self.dnf4), read(&self.rpm));
        // A host can have both; the one used last is the one that matters.
        let mut runs: Vec<Run> = [dnf5_run(&five), dnf4_run(&four, &rpm)].into_iter().flatten().collect();
        runs.sort_by(|a, b| b.last.total_cmp(&a.last));
        let Some(run) = runs.into_iter().next() else { return (r, Vec::new()) };
        let owner = if run.ended {
            None
        } else {
            processes(root).into_iter().find(|p| {
                let dnf = p.comm.starts_with("dnf") || p.comm == "yum";
                dnf && run.pid.is_none_or(|pid| pid == p.id.pid) && p.start <= run.started + 2.0
            })
        };
        let Some(owner) = owner else {
            if run.transaction {
                let total = run.total.unwrap_or(run.done);
                r.last = Some(LastRun { finished: run.last, done: run.done, total });
            }
            return (r, Vec::new());
        };
        r.active = true;
        r.started = Some(run.started);
        r.total = run.total;
        r.done = Some(run.done);
        r.phase = Some(run.phase.into());
        r.current = run
            .current
            .into_iter()
            .map(|(n, name)| Current { n, name, phase: run.phase.into(), ..Default::default() })
            .collect();
        (r, vec![owner.id])
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;

    // Recorded in a Fedora 43 container, `dnf install tree less nano`, with
    // most of its packages left out.
    const FIVE: &str = r#"2026-12-30T20:13:23+0000 [7] INFO DNF5 finished
2026-12-30T20:13:23+0000 [19] INFO --- DNF5 launched with arguments: "dnf install -y tree less nano" ---
2026-12-30T20:13:30+0000 [19] INFO [librepo] Downloading: https://mirrors.fedoraproject.org/metalink?repo=fedora-43&arch=x86_64
2026-12-30T20:13:30+0000 [19] INFO [librepo] Downloading: http://mirror/Packages/t/tree-2.2.1-2.fc43.x86_64.rpm
2026-12-30T20:13:31+0000 [19] INFO RPM callback verify start, total 2
2026-12-30T20:13:32+0000 [19] INFO RPM callback verify stop, total 2
2026-12-30T20:13:32+0000 [19] INFO RPM callback transaction start, total 3
2026-12-30T20:13:32+0000 [19] INFO RPM callback transaction stop, total 3
2026-12-30T20:13:33+0000 [19] INFO RPM callback install start "less-0:710-2.fc43.x86_64" total 495628
2026-12-30T20:13:33+0000 [19] INFO RPM callback install stop "less-0:710-2.fc43.x86_64" amount 495628 total 495628
2026-12-30T20:13:33+0000 [19] INFO RPM callback install start "tree-0:2.2.1-2.fc43.x86_64" total 116276
2026-12-30T20:13:33+0000 [19] INFO RPM callback install stop "tree-0:2.2.1-2.fc43.x86_64" amount 116276 total 116276
2026-12-30T20:13:33+0000 [19] INFO RPM callback uninstall start "less-0:700-1.fc43.x86_64" total 9
2026-12-30T20:13:33+0000 [19] INFO RPM callback uninstall stop "less-0:700-1.fc43.x86_64" amount 9 total 9
2026-12-30T20:13:33+0000 [19] INFO DNF5 finished
"#;

    fn first(log: &str, n: usize) -> String {
        log.lines().take(n).map(|l| format!("{l}\n")).collect()
    }

    #[test]
    fn dnf5_counts_the_new_packages_only() {
        let at = |n: usize| {
            dnf5_run(&first(FIVE, n)).map(|r| (r.phase, r.done, r.total, r.current.map(|c| (c.0, c.1)), r.ended))
        };
        assert_eq!(at(3), None, "metadata is not a package");
        assert_eq!(at(4), Some(("Downloading", 0, None, Some((None, "tree-2.2.1-2.fc43".into())), false)));
        assert_eq!(at(5), Some(("Verifying", 0, Some(2), None, false)));
        assert_eq!(at(7), Some(("Preparing", 0, Some(2), None, false)), "not the 3 with the old one");
        assert_eq!(at(11), Some(("Installing", 1, Some(2), Some((Some(2), "tree-2.2.1-2.fc43".into())), false)));
        assert_eq!(at(13), Some(("Cleaning up", 2, Some(2), Some((None, "less-700-1.fc43".into())), false)));
        assert!(at(15).unwrap().4);
    }

    #[test]
    fn dnf5_removal_and_a_search_after_it() {
        let log = r#"2026-12-30T20:20:00+0000 [30] INFO --- DNF5 launched with arguments: "dnf remove tree" ---
2026-12-30T20:20:01+0000 [30] INFO RPM callback transaction start, total 1
2026-12-30T20:20:01+0000 [30] INFO RPM callback uninstall start "tree-0:2.2.1-2.fc43.x86_64" total 9
2026-12-30T20:20:01+0000 [30] INFO RPM callback uninstall stop "tree-0:2.2.1-2.fc43.x86_64" amount 9 total 9
2026-12-30T20:20:02+0000 [30] INFO DNF5 finished
2026-12-30T20:30:00+0000 [31] INFO --- DNF5 launched with arguments: "dnf search tree" ---
"#;
        let r = dnf5_run(&first(log, 3)).unwrap();
        assert_eq!((r.phase, r.done, r.total, r.current.unwrap().0), ("Removing", 0, Some(1), Some(1)));
        let r = dnf5_run(log).unwrap();
        assert_eq!((r.pid, r.ended, r.done), (Some(30), true, 1), "the search has nothing to show");
    }

    #[test]
    fn dnf5_log_rotated_in_the_middle() {
        let s = Scratch::new("rotated");
        let lines: Vec<&str> = FIVE.lines().collect();
        s.write("var/log/dnf5.log.1", &(lines[..7].join("\n") + "\n"));
        s.write("var/log/dnf5.log", &(lines[7..10].join("\n") + "\n"));
        s.process(19, "dnf", &["dnf"], iso_time("2026-12-30T20:13:23+0000").unwrap());
        let r = Dnf::new(&s.root()).read(&s.root()).0;
        assert_eq!((r.active, r.done, r.total), (true, Some(1), Some(2)));
        // Further back than we read: what was installed still counts.
        let r = dnf5_run(&(lines[6..12].join("\n") + "\n")).unwrap();
        assert_eq!((r.done, r.total), (2, Some(3)));
    }

    // Recorded in a Rocky Linux 9 container.
    const FOUR: &str = "2026-12-30T20:13:09+0000 INFO --- logging initialized ---
2026-12-30T20:13:21+0000 INFO --- logging initialized ---
2026-12-30T20:13:22+0000 INFO Dependencies resolved.
2026-12-30T20:13:22+0000 INFO ================================================================================
 Package        Architecture     Version                 Repository        Size
================================================================================
Installing:
 nano           x86_64           5.6.1-7.el9             baseos           691 k
 tree           x86_64           1.8.0-10.el9            baseos            55 k

Transaction Summary
================================================================================
Install  2 Packages

2026-12-30T20:13:22+0000 INFO Total download size: 746 k
2026-12-30T20:13:22+0000 INFO Downloading Packages:
2026-12-30T20:13:23+0000 INFO Running transaction check
2026-12-30T20:13:23+0000 INFO Transaction check succeeded.
2026-12-30T20:13:23+0000 INFO Running transaction
2026-12-30T20:13:23+0000 DDEBUG RPM transaction start.
2026-12-30T20:13:23+0000 INFO Complete!
";
    const FOUR_RPM: &str = "2026-12-30T20:13:09+0000 INFO --- logging initialized ---
2026-12-30T20:13:21+0000 INFO --- logging initialized ---
2026-12-30T20:13:23+0000 SUBDEBUG Installed: tree-1.8.0-10.el9.x86_64
2026-12-30T20:13:23+0000 SUBDEBUG Installed: nano-5.6.1-7.el9.x86_64
";

    #[test]
    fn dnf4_from_both_logs() {
        let at = |n: usize, rpm: usize| {
            dnf4_run(&first(FOUR, n), &first(FOUR_RPM, rpm)).map(|r| (r.phase, r.done, r.total, r.current, r.ended))
        };
        assert_eq!(at(15, 2), None, "still asking");
        assert_eq!(at(16, 2), Some(("Downloading", 0, Some(2), None, false)));
        assert_eq!(at(19, 2), Some(("Preparing", 0, Some(2), None, false)));
        let nano = Some((Some(2), "nano-5.6.1-7.el9".to_string()));
        assert_eq!(at(20, 4), Some(("Installing", 1, Some(2), nano.clone(), false)), "nano is not done yet");
        assert_eq!(at(21, 4), Some(("Installing", 2, Some(2), nano, true)));
    }

    #[test]
    fn active_needs_the_process() {
        let s = Scratch::new("dnf");
        s.write("var/log/dnf5.log", &first(FIVE, 11));
        let start = iso_time("2026-12-30T20:13:23+0000").unwrap();
        let mut dnf = Dnf::new(&s.root());
        let (r, _) = dnf.read(&s.root());
        assert!(!r.active, "killed");
        assert_eq!(r.last.map(|l| (l.done, l.total)), Some((1, 2)));
        s.process(18, "dnf", &["dnf"], start);
        assert!(!dnf.read(&s.root()).0.active, "another dnf");
        s.process(19, "dnf", &["dnf"], start);
        let (r, pids) = dnf.read(&s.root());
        assert_eq!((r.active, r.done, r.total, pids.len()), (true, Some(1), Some(2), 1));
        // dnf4 has no pid to go by, only the name and the start time.
        let s = Scratch::new("dnf4");
        s.write("var/log/dnf.log", &first(FOUR, 20));
        s.write("var/log/dnf.rpm.log", FOUR_RPM);
        s.process(5, "yum", &["yum"], iso_time("2026-12-30T20:13:20+0000").unwrap());
        assert!(Dnf::new(&s.root()).read(&s.root()).0.active);
    }
}
