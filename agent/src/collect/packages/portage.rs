//! Gentoo's portage, from `/var/log/emerge.log` and its resume list.
//!
//! A session's `>>> emerge (N of M)` lines minus its `::: completed emerge`
//! lines are the packages in flight, several with `--jobs`. How long each
//! took last time comes from the same log, and what is still to come from
//! the resume list in `/var/cache/edb/mtimedb`, which portage prunes after
//! every merge.
//!
//! Concurrent emerges interleave in the one log and no line says which wrote
//! it, so lines are given to sessions by evidence (see `sessions`), and a
//! running emerge is tied to its session by its start time.
//!
//! The log is readable by the `portage` group only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{Current, LastRun, Pid, Proc, Remaining, Report, Source, processes, tail};
use crate::util::Root;

const LOG: &str = "/var/log/emerge.log";
const MTIMEDB: &str = "/var/cache/edb/mtimedb";
/// Enough for the current session: a huge world update logs about 100 KB.
const TAIL: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
struct Flying {
    atom: String,
    started: i64,
    phase: String,
}

#[derive(Clone, Debug, Default)]
struct Session {
    started: i64,
    /// Time of the last line given to it.
    last: i64,
    keep_going: bool,
    total: Option<u32>,
    done: u32,
    inflight: BTreeMap<u32, Flying>,
    ended: bool,
}

/// The latest started of the sessions `f` accepts; the first of equals.
fn newest(all: &[Session], f: impl Fn(&Session) -> bool) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, s) in all.iter().enumerate() {
        if f(s) && best.is_none_or(|b| s.started > all[b].started) {
            best = Some(i);
        }
    }
    best
}

/// `1798651416:  >>> emerge ...` into its time and text.
fn split_line(line: &str) -> Option<(i64, &str)> {
    let (ts, text) = line.split_once(':')?;
    Some((ts.parse().ok()?, text.trim_start()))
}

/// `(14 of 18) rest` into its parts.
fn n_of_m(s: &str) -> Option<(u32, u32, &str)> {
    let (nm, rest) = s.strip_prefix('(')?.split_once(") ")?;
    let (n, m) = nm.split_once(" of ")?;
    Some((n.parse().ok()?, m.parse().ok()?, rest))
}

/// `(14 of 18) cat/pkg-1 to /`: the numbers and the atom.
fn merge_line(s: &str) -> Option<(u32, u32, &str)> {
    let (n, m, rest) = n_of_m(s)?;
    let (atom, _) = rest.split_once(" to ")?;
    (!atom.contains(' ')).then_some((n, m, atom))
}

/// Without a `::repository`.
fn bare(atom: &str) -> &str {
    atom.split("::").next().unwrap_or(atom)
}

/// `cat/pn-ver[-rN]` into `cat/pn` and `pn-ver[-rN]`.
fn split_atom(atom: &str) -> (String, String) {
    let atom = bare(atom);
    let pf = atom.rsplit('/').next().unwrap_or(atom);
    let version = |v: &str| {
        let v = match v.rsplit_once("-r") {
            Some((head, rev)) if !rev.is_empty() && rev.bytes().all(|b| b.is_ascii_digit()) => head,
            _ => v,
        };
        v.starts_with(|c: char| c.is_ascii_digit()) && !v.contains('-')
    };
    let key = match pf.match_indices('-').find(|(i, _)| *i > 0 && version(&pf[i + 1..])) {
        Some((i, _)) => &atom[..atom.len() - pf.len() + i],
        None => atom,
    };
    (key.to_string(), pf.to_string())
}

/// Every session in the log, with interleaved lines attributed:
///
/// - `::: completed` and `=== (N of M) phase (atom` go to the session that
///   has that atom in flight;
/// - `>>> emerge (N of M) atom` goes to a session whose total is M, else to a
///   fresh one with no total yet (N = 1 prefers the fresh one);
/// - `*** exiting` / `*** terminating` end the newest open session with
///   nothing in flight, else the newest open one;
/// - a session starting an atom that another still has in flight ends that
///   other one: it was abandoned.
///
/// Two concurrent sessions of equal totals can still be confused. That is a
/// count going wrong, never a wrong "idle".
fn sessions(log: &str) -> Vec<Session> {
    let mut all: Vec<Session> = Vec::new();
    let mut last_exit: Option<i64> = None;
    for (ts, text) in log.lines().filter_map(split_line) {
        if let Some(args) = text.strip_prefix("*** emerge ") {
            let keep_going = args.split_whitespace().any(|a| a == "--keep-going");
            all.push(Session { started: ts, last: ts, keep_going, ..Default::default() });
        } else if let Some((n, total, atom)) = text.strip_prefix(">>> emerge ").and_then(merge_line) {
            let same = |s: &Session| s.total == Some(total);
            let fresh = |s: &Session| s.total.is_none();
            let open_same = newest(&all, |s| same(s) && !s.ended);
            let open_fresh = newest(&all, |s| fresh(s) && !s.ended);
            let mut at = if n == 1 { open_fresh.or(open_same) } else { open_same.or(open_fresh) };
            if at.is_none() && n == 1 {
                // --keep-going after a failure recomputes the merge list and
                // numbers it from 1 again under the same header, with a
                // smaller total. The failed package never logs "completed"
                // and would otherwise stay in flight forever.
                at = newest(&all, |s| s.keep_going && !s.ended);
                if let Some(i) = at {
                    all[i].done = 0;
                    all[i].inflight.clear();
                }
            }
            if at.is_none() {
                let (a, b) = (newest(&all, fresh), newest(&all, same));
                at = if n == 1 { a.or(b) } else { b.or(a) };
            }
            // None: its header is before the part of the log we read.
            let Some(i) = at else { continue };
            all[i].total = Some(total);
            all[i].last = ts;
            all[i].inflight.insert(n, Flying { atom: atom.into(), started: ts, phase: "Starting".into() });
            // Portage locks a package's build directory, so another session
            // with this one in flight is no longer running. Its background
            // fetcher can outlive it with the same command line, and would
            // otherwise be taken for the run doing the work.
            for (j, s) in all.iter_mut().enumerate() {
                if j != i && s.inflight.values().any(|f| bare(&f.atom) == bare(atom)) {
                    s.inflight.clear();
                    s.ended = true;
                }
            }
        } else if let Some((n, total, atom)) = text.strip_prefix("::: completed emerge ").and_then(merge_line) {
            let has = |s: &&mut Session| s.total == Some(total) && s.inflight.get(&n).is_some_and(|f| f.atom == atom);
            if let Some(s) = all.iter_mut().rev().find(has) {
                s.inflight.remove(&n);
                s.done += 1;
                s.last = ts;
            }
        } else if let Some((n, total, rest)) = text.strip_prefix("=== ").and_then(n_of_m) {
            let Some((phase, atom)) = rest.split_once(" (") else { continue };
            let atom = atom.split([':', ')']).next().unwrap_or(atom);
            let flying = all
                .iter_mut()
                .rev()
                .filter(|s| s.total == Some(total))
                .find_map(|s| s.inflight.get_mut(&n).filter(|f| bare(&f.atom) == atom));
            if let Some(f) = flying {
                f.phase = phase.into();
            }
        } else if text.starts_with("*** exiting") || text.starts_with("*** terminating") {
            // One session's end is both lines in the same second; counting
            // both would end a second session too.
            if text.starts_with("*** exiting") {
                last_exit = Some(ts);
            } else if last_exit.is_some_and(|t| ts - t <= 2) {
                continue;
            }
            let at = newest(&all, |s| !s.ended && s.inflight.is_empty()).or_else(|| newest(&all, |s| !s.ended));
            if let Some(i) = at {
                all[i].ended = true;
                all[i].last = ts;
            }
        }
    }
    all
}

/// The session of an emerge started at `start`: the first header logged at or
/// just after that. `None` while it has logged none.
///
/// A session that has ended can't be a live process's, so an open one wins:
/// an emerge stopped and typed again within seconds leaves an ended header
/// ahead of the real one. The ended one is still the fallback, as another
/// emerge's exit can be put down to a live session.
fn session_for(start: f64, all: &[Session]) -> Option<&Session> {
    let near = |s: &&Session| (start - 3.0..=start + 600.0).contains(&(s.started as f64));
    all.iter().filter(near).find(|s| !s.ended).or_else(|| all.iter().find(near))
}

/// What an emerge command line is for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Merge,
    Sync,
    Remove,
    /// `--pretend`, `--search` and the like, which change nothing.
    Query,
}

fn kind(args: &[&str]) -> Kind {
    const QUERY: [&str; 9] = [
        "--pretend",
        "--search",
        "--searchdesc",
        "--info",
        "--version",
        "--help",
        "--list-sets",
        "--check-news",
        "--depclean-pretend",
    ];
    // -p in a cluster such as -uDNpv.
    let short = |c: &[char]| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(c));
    let long = |l: &[&str]| args.iter().any(|a| l.contains(a));
    if long(&QUERY) || short(&['p', 's', 'S']) {
        Kind::Query
    } else if long(&["--sync"]) {
        Kind::Sync
    } else if long(&["--depclean", "--unmerge", "--prune"]) || short(&['c', 'C', 'P']) {
        Kind::Remove
    } else {
        Kind::Merge
    }
}

/// The emerges at work, oldest first. emerge forks itself while building,
/// with the same command line; that is one emerge, as old as its oldest.
fn emerges(root: &Root) -> Vec<(Proc, Kind)> {
    let mut found: Vec<(Vec<u8>, Proc, Kind)> = Vec::new();
    for p in processes(root) {
        // A python script: its name in the process table is either.
        if p.comm != "emerge" && !p.comm.starts_with("python") {
            continue;
        }
        let Ok(cmd) = std::fs::read(root.path(&format!("/proc/{}/cmdline", p.id.pid))) else { continue };
        let text = String::from_utf8_lossy(&cmd);
        let argv: Vec<&str> = text.split('\0').filter(|a| !a.is_empty()).collect();
        let Some(i) = argv.iter().take(3).position(|a| *a == "emerge" || a.ends_with("/emerge")) else { continue };
        let k = kind(&argv[i + 1..]);
        if k == Kind::Query {
            continue;
        }
        match found.iter_mut().find(|f| f.0 == cmd) {
            Some(f) if p.start < f.1.start => f.1 = p,
            Some(_) => {}
            None => found.push((cmd, p, k)),
        }
    }
    found.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
    found.into_iter().map(|(_, p, k)| (p, k)).collect()
}

/// The packages portage still has to merge, from `resume` and then
/// `resume_backup`. It keeps one list, so a second emerge moves the running
/// one's to the backup and writes its own; the caller takes whichever fits.
fn resume_lists(json: &str) -> Vec<Vec<String>> {
    let Ok(db) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    ["resume", "resume_backup"]
        .iter()
        .filter_map(|k| db.get(k)?.get("mergelist")?.as_array())
        .map(|list| {
            // [type, root, cpv, action]: only merges count.
            let merges = list.iter().filter(|e| e.get(3).and_then(|a| a.as_str()) == Some("merge"));
            merges.filter_map(|e| Some(e.get(2)?.as_str()?.to_string())).collect()
        })
        .collect()
}

/// How long each package took when last built, any version. The whole log is
/// read once, when an emerge first needs it, and only what is new after that.
#[derive(Default)]
struct Durations {
    ino: u64,
    offset: u64,
    started: HashMap<String, i64>,
    last: HashMap<String, i64>,
}

impl Durations {
    fn update(&mut self, path: &Path) -> std::io::Result<()> {
        let mut f = File::open(path)?;
        let m = f.metadata()?;
        if m.ino() != self.ino || m.len() < self.offset {
            *self = Durations { ino: m.ino(), ..Default::default() };
        }
        f.seek(SeekFrom::Start(self.offset))?;
        let mut r = BufReader::new(f);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = r.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += n as u64;
            let text = String::from_utf8_lossy(&line);
            let Some((ts, text)) = split_line(text.trim_end()) else { continue };
            if let Some((_, _, atom)) = text.strip_prefix(">>> emerge ").and_then(merge_line) {
                self.started.insert(split_atom(atom).0, ts);
            } else if let Some((_, _, atom)) = text.strip_prefix("::: completed emerge ").and_then(merge_line) {
                let key = split_atom(atom).0;
                if let Some(t) = self.started.remove(&key) {
                    self.last.insert(key, ts - t);
                }
            }
        }
    }
}

pub struct Portage {
    log: PathBuf,
    mtimedb: PathBuf,
    durations: Durations,
}

impl Portage {
    pub fn new(root: &Root) -> Self {
        Portage { log: root.path(LOG), mtimedb: root.path(MTIMEDB), durations: Durations::default() }
    }

    /// Whether the log is there and only its group may read it.
    pub fn needs_group(root: &Root) -> bool {
        std::fs::metadata(root.path(LOG)).is_ok_and(|m| m.mode() & 0o044 == 0o040)
    }

    /// Fill in the session's packages and what is left of it.
    fn fill(&mut self, r: &mut Report, s: &Session) {
        r.started = Some(s.started as f64);
        r.total = s.total;
        r.done = Some(s.done);
        // Without the durations there is just no time left to show.
        let _ = self.durations.update(&self.log);
        let last = |key: &str| self.durations.last.get(key).map(|d| *d as f64);
        r.current = s
            .inflight
            .iter()
            .map(|(n, f)| {
                let (key, name) = split_atom(&f.atom);
                Current {
                    n: Some(*n),
                    name,
                    phase: f.phase.clone(),
                    started: Some(f.started as f64),
                    elapsed: None,
                    last_duration: last(&key),
                }
            })
            .collect();
        r.phase = Some(r.current.last().map_or("Between packages".into(), |c| c.phase.clone()));
        // The list must be this session's: as many as it has left, those in
        // flight among them. One left by an aborted run gives no time rather
        // than a wrong one.
        let flying: HashSet<&str> = s.inflight.values().map(|f| bare(&f.atom)).collect();
        let lists = std::fs::read_to_string(&self.mtimedb).map(|t| resume_lists(&t)).unwrap_or_default();
        let left = s.total.map(|t| t.saturating_sub(s.done) as usize);
        let fits = |l: &&Vec<String>| Some(l.len()) == left && flying.iter().all(|a| l.iter().any(|x| x == a));
        r.remaining = lists.iter().find(fits).map(|l| {
            let todo: Vec<Option<f64>> =
                l.iter().filter(|a| !flying.contains(a.as_str())).map(|a| last(&split_atom(a).0)).collect();
            Remaining {
                count: todo.len() as u32,
                // Not `sum()`: over nothing that is -0.0.
                seconds: todo.iter().flatten().fold(0.0, |a, b| a + b),
                unknown: todo.iter().filter(|d| d.is_none()).count() as u32,
            }
        });
    }
}

impl Source for Portage {
    fn watched(&self) -> Vec<PathBuf> {
        vec![self.log.clone(), self.mtimedb.clone()]
    }

    fn read(&mut self, root: &Root) -> (Report, Vec<Pid>) {
        let mut r = Report { manager: "portage", ..Default::default() };
        let log = match tail(&self.log, TAIL) {
            Ok(t) => t,
            // Nothing has been emerged here yet.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                r.error = Some(format!("{LOG}: add the agent's user to the portage group to read it"));
                return (r, Vec::new());
            }
            Err(e) => {
                r.error = Some(format!("{LOG}: {e}"));
                return (r, Vec::new());
            }
        };
        let all = sessions(&log);
        let procs = emerges(root);
        // One emerge is reported: the oldest at work that has a session. Its
        // process is alive, so an exit put down to that session is another's.
        let mine = procs.iter().find_map(|(p, _)| session_for(p.start, &all));
        if let Some((_, k)) = procs.first() {
            r.active = true;
            match mine {
                Some(s) if s.total.is_some() => self.fill(&mut r, s),
                _ => {
                    r.started = mine.map(|s| s.started as f64);
                    let phase = match k {
                        Kind::Sync => "Syncing",
                        Kind::Remove => "Removing packages",
                        _ => "Calculating dependencies",
                    };
                    r.phase = Some(phase.into());
                }
            }
        }
        r.last = all
            .iter()
            .filter(|s| mine.is_none_or(|m| !std::ptr::eq(m, *s)))
            .filter_map(|s| Some(LastRun { finished: s.last as f64, done: s.done, total: s.total? }))
            .max_by(|a, b| a.finished.total_cmp(&b.finished));
        (r, procs.iter().map(|(p, _)| p.id).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;

    fn log(rows: &[(i64, &str)]) -> String {
        rows.iter().map(|(t, s)| format!("{t}:  {s}\n")).collect()
    }

    fn flying(s: &Session) -> Vec<(u32, &str)> {
        s.inflight.iter().map(|(n, f)| (*n, f.atom.as_str())).collect()
    }

    // A 4-package run, with a one-package emerge started and finished in the
    // middle of its second package.
    const INTERLEAVED: &[(i64, &str)] = &[
        (1000, "Started emerge on: Oct 21, 2026 13:18:27"),
        (1000, "*** emerge --oneshot =dev-lang/python-3.14.9 =dev-lang/python-3.15.1 =dev-python/isort-9.0.2-r1"),
        (1010, ">>> emerge (1 of 4) dev-lang/python-3.14.9 to /"),
        (1010, "=== (1 of 4) Compiling/Merging (dev-lang/python-3.14.9::/repo/python-3.14.9.ebuild)"),
        (2400, "::: completed emerge (1 of 4) dev-lang/python-3.14.9 to /"),
        (2400, ">>> emerge (2 of 4) dev-lang/python-3.15.1 to /"),
        (2401, "=== (2 of 4) Compiling/Merging (dev-lang/python-3.15.1::/repo/python-3.15.1.ebuild)"),
        (2430, "Started emerge on: Oct 21, 2026 13:43:22"),
        (2430, "*** emerge --oneshot =media-tv/plex-media-server-1.43.5.11029-r1"),
        (2437, ">>> emerge (1 of 1) media-tv/plex-media-server-1.43.5.11029-r1 to /"),
        (2437, "=== (1 of 1) Compiling/Merging (media-tv/plex-media-server-1.43.5.11029-r1::/repo/p.ebuild)"),
        (2450, "::: completed emerge (1 of 1) media-tv/plex-media-server-1.43.5.11029-r1 to /"),
        (2450, "*** Finished. Cleaning up..."),
        (2450, "*** exiting successfully."),
        (2450, "*** terminating."),
    ];

    #[test]
    fn a_short_emerge_inside_a_long_one_does_not_hide_it() {
        let all = sessions(&log(INTERLEAVED));
        let run = session_for(1000.4, &all).unwrap();
        assert_eq!((run.total, run.done, run.ended), (Some(4), 1, false));
        assert_eq!(flying(run), [(2, "dev-lang/python-3.15.1")]);
        assert_eq!(run.inflight[&2].phase, "Compiling/Merging");
        let short = &all[1];
        assert_eq!((short.total, short.done, short.inflight.len(), short.ended), (Some(1), 1, 0, true));
        // The long run goes on after it.
        let mut rows = INTERLEAVED.to_vec();
        rows.push((3900, "::: completed emerge (2 of 4) dev-lang/python-3.15.1 to /"));
        rows.push((3900, ">>> emerge (3 of 4) dev-python/isort-9.0.2-r1 to /"));
        let all = sessions(&log(&rows));
        let run = session_for(1000.0, &all).unwrap();
        assert_eq!((run.done, flying(run)), (2, vec![(3, "dev-python/isort-9.0.2-r1")]));
        // One that has logged nothing yet has no session, not the last one.
        assert!(session_for(9000.0, &all).is_none());
    }

    #[test]
    fn two_long_runs_with_different_totals() {
        let all = sessions(&log(&[
            (100, "*** emerge world"),
            (101, ">>> emerge (1 of 3) a/one-1 to /"),
            (110, "*** emerge -1 b/two"),
            (111, ">>> emerge (1 of 2) b/two-1 to /"),
            (120, "::: completed emerge (1 of 3) a/one-1 to /"),
            (121, ">>> emerge (2 of 3) a/three-1 to /"),
            (130, "::: completed emerge (1 of 2) b/two-1 to /"),
            (131, ">>> emerge (2 of 2) b/four-1 to /"),
        ]));
        assert_eq!((all[0].total, all[0].done, flying(&all[0])), (Some(3), 1, vec![(2, "a/three-1")]));
        assert_eq!((all[1].total, all[1].done, flying(&all[1])), (Some(2), 1, vec![(2, "b/four-1")]));
    }

    #[test]
    fn a_run_typed_again_after_two_aborted_ones() {
        let all = sessions(&log(&[
            (98, "*** emerge -uDN world"),
            (106, "*** exiting unsuccessfully with status '130'."),
            (106, "*** terminating."),
            (110, "*** emerge -uDN wo rld"),
            (110, "*** exiting unsuccessfully with status '130'."),
            (110, "*** terminating."),
            (112, "*** emerge -uDN world"),
            (138, ">>> emerge (1 of 12) a/x-1 to /"),
            (139, "=== (1 of 12) Compiling/Merging (a/x-1::/repo/a/x/x-1.ebuild)"),
        ]));
        let run = session_for(111.4, &all).unwrap();
        assert_eq!((run.started, run.total, flying(run)), (112, Some(12), vec![(1, "a/x-1")]));
    }

    #[test]
    fn an_abandoned_run_whose_fetcher_lives_on_does_not_hide_the_real_one() {
        let all = sessions(&log(&[
            (511, "*** emerge --newuse --update --deep world"),
            (563, "*** emerge --newuse --update --deep world"),
            (592, ">>> emerge (1 of 14) llvm-core/llvm-common-23.1.5 to /"),
            (592, "=== (1 of 14) Cleaning (llvm-core/llvm-common-23.1.5::/repo/a.ebuild)"),
            (641, "*** terminating."),
            (667, "*** emerge --newuse --update --deep world"),
            (712, ">>> emerge (1 of 14) llvm-core/llvm-common-23.1.5 to /"),
            (730, "::: completed emerge (1 of 14) llvm-core/llvm-common-23.1.5 to /"),
            (730, ">>> emerge (2 of 14) llvm-core/clang-23.1.5-r1 to /"),
        ]));
        for start in [540.0, 666.4] {
            let run = session_for(start, &all).unwrap();
            assert_eq!((run.started, run.done, flying(run)), (667, 1, vec![(2, "llvm-core/clang-23.1.5-r1")]));
        }
    }

    #[test]
    fn keep_going_numbers_the_session_again_after_a_failure() {
        let all = sessions(&log(&[
            // A finished run whose total happens to be 31 too.
            (10, "*** emerge -uDN world"),
            (11, ">>> emerge (1 of 31) z/old-1 to /"),
            (12, "*** exiting unsuccessfully with status '1'."),
            (12, "*** terminating."),
            (100, "*** emerge --newuse --update --deep --keep-going world"),
            (160, ">>> emerge (1 of 32) media-video/ffmpeg-chromium-156 to /"),
            (175, ">>> emerge (1 of 31) www-client/google-chrome-156 to /"),
            (183, "::: completed emerge (1 of 31) www-client/google-chrome-156 to /"),
            (183, ">>> emerge (2 of 31) llvm-core/clang-20.1.8 to /"),
        ]));
        let run = session_for(99.5, &all).unwrap();
        assert_eq!((run.total, run.done, flying(run)), (Some(31), 1, vec![(2, "llvm-core/clang-20.1.8")]));
        // Without --keep-going the odd line is another log's, and dropped.
        let all = sessions(&log(&[
            (100, "*** emerge -uDN world"),
            (101, ">>> emerge (1 of 3) a/x-1 to /"),
            (120, ">>> emerge (1 of 2) b/y-1 to /"),
        ]));
        assert_eq!((all[0].total, flying(&all[0])), (Some(3), vec![(1, "a/x-1")]));
    }

    #[test]
    fn atoms() {
        let key = |a| split_atom(a).0;
        assert_eq!(split_atom("llvm-core/clang-23.1.5-r1"), ("llvm-core/clang".into(), "clang-23.1.5-r1".into()));
        assert_eq!(key("media-tv/plex-media-server-1.43.5.11029-r1::local"), "media-tv/plex-media-server");
        assert_eq!(key("media-fonts/font-adobe-100dpi-1.0.4"), "media-fonts/font-adobe-100dpi");
        assert_eq!(key("sys-devel/gcc-16.2.1_p20261212"), "sys-devel/gcc");
        assert_eq!(key("dev-python/isort"), "dev-python/isort");
    }

    #[test]
    fn command_lines() {
        assert_eq!(kind(&["-uDN", "world"]), Kind::Merge);
        assert_eq!(kind(&["-uDNpv", "world"]), Kind::Query);
        assert_eq!(kind(&["--search", "x"]), Kind::Query);
        assert_eq!(kind(&["--sync"]), Kind::Sync);
        assert_eq!(kind(&["-c", "x"]), Kind::Remove);
        assert_eq!(kind(&["--depclean"]), Kind::Remove);
    }

    #[test]
    fn a_concurrent_emerge_moves_the_list_to_the_backup() {
        let db = r#"{"resume": {"mergelist": []}, "resume_backup": {"mergelist": [
            ["ebuild", "/", "dev-lang/python-3.15.1", "merge"], ["ebuild", "/", "dev-python/isort-9.0.2-r1", "merge"],
            ["blocks", "/", "x/y-1", "nomerge"]]}}"#;
        assert_eq!(resume_lists(db), [vec![], vec!["dev-lang/python-3.15.1", "dev-python/isort-9.0.2-r1"]]);
        assert!(resume_lists("not json").is_empty());
    }

    const EMERGE: &[&str] = &["/usr/bin/python3.14", "/usr/lib/python-exec/python3.14/emerge", "-uDN", "world"];

    #[test]
    fn a_whole_run_with_its_time_left() {
        let s = Scratch::new("portage");
        let t = 1_100_000;
        // Earlier builds: one 100 s, two 50 s; three never finished.
        let history = [
            (t - 9000, "*** emerge a/one b/two c/three"),
            (t - 9000, ">>> emerge (1 of 3) a/one-1 to /"),
            (t - 8900, "::: completed emerge (1 of 3) a/one-1 to /"),
            (t - 8900, ">>> emerge (2 of 3) b/two-1 to /"),
            (t - 8850, "::: completed emerge (2 of 3) b/two-1 to /"),
            (t - 8850, ">>> emerge (3 of 3) c/three-1 to /"),
            (t - 8800, "*** exiting unsuccessfully with status '1'."),
            (t - 8800, "*** terminating."),
        ];
        s.write("var/log/emerge.log", &log(&history));
        let mut p = Portage::new(&s.root());
        let (r, pids) = p.read(&s.root());
        assert_eq!((r.active, pids.len()), (false, 0));
        assert_eq!(r.last, Some(LastRun { finished: (t - 8800) as f64, done: 2, total: 3 }));

        // Started, nothing decided yet; a --pretend beside it is no emerge.
        let mut rows = history.to_vec();
        rows.push((t, "*** emerge -uDN world"));
        s.write("var/log/emerge.log", &log(&rows));
        s.process(50, "emerge", EMERGE, t as f64 - 0.5);
        s.process(51, "emerge", EMERGE, t as f64 + 30.0);
        s.process(52, "python3.14", &["python3.14", "/usr/bin/emerge", "-pv", "x"], t as f64 - 50.0);
        let (r, pids) = p.read(&s.root());
        assert_eq!((r.active, r.phase.as_deref(), r.total), (true, Some("Calculating dependencies"), None));
        assert_eq!(pids.len(), 1, "its fork is the same emerge");

        rows.push((t + 10, ">>> emerge (1 of 4) d/zero-1 to /"));
        rows.push((t + 20, "::: completed emerge (1 of 4) d/zero-1 to /"));
        rows.push((t + 20, ">>> emerge (2 of 4) a/one-2 to /"));
        rows.push((t + 21, "=== (2 of 4) Compiling/Merging (a/one-2::/repo/one-2.ebuild)"));
        s.write("var/log/emerge.log", &log(&rows));
        let list = |a: &[&str]| {
            let e: Vec<String> = a.iter().map(|a| format!(r#"["ebuild","/","{a}","merge"]"#)).collect();
            format!(r#"{{"resume":{{"mergelist":[{}]}}}}"#, e.join(","))
        };
        s.write("var/cache/edb/mtimedb", &list(&["a/one-2", "b/two-2", "c/three-2"]));
        let r = p.read(&s.root()).0.at((t + 60) as f64);
        assert_eq!((r.done, r.total, r.started), (Some(1), Some(4), Some(t as f64)));
        let c = &r.current[0];
        assert_eq!((c.n, c.name.as_str(), c.phase.as_str()), (Some(2), "one-2", "Compiling/Merging"));
        assert_eq!((c.elapsed, c.last_duration), (Some(40.0), Some(100.0)));
        assert_eq!(r.remaining, Some(Remaining { count: 2, seconds: 50.0, unknown: 1 }));
        assert_eq!(r.eta, Some(110.0), "60 s of this one and 50 s of the next");

        // A list left by another run doesn't fit, and says nothing.
        s.write("var/cache/edb/mtimedb", &list(&["b/two-2", "c/three-2"]));
        let r = p.read(&s.root()).0.at((t + 60) as f64);
        assert_eq!((r.remaining, r.eta), (None, None));
    }

    #[test]
    fn a_log_it_may_not_read_says_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let s = Scratch::new("denied");
        s.write("var/log/emerge.log", "");
        let path = s.0.join("var/log/emerge.log");
        let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o660);
        assert!(Portage::needs_group(&s.root()));
        mode(0o644);
        assert!(!Portage::needs_group(&s.root()));
        mode(0o000);
        // Root reads it all the same.
        if File::open(&path).is_err() {
            let r = Portage::new(&s.root()).read(&s.root()).0;
            assert!(r.error.unwrap().contains("portage group"));
        }
    }
}
