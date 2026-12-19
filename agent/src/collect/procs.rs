//! The process table: counts by state, top CPU and memory users, and hung
//! tasks.
//!
//! This runs on its own thread. A `/proc/<pid>` read can block (the classic
//! case is a task stuck in the kernel holding its mm lock), and that must
//! only ever delay this collector, never the API.
//!
//! Rules that keep it from blocking in the first place:
//!
//! * `/proc/<pid>/cmdline` is the read that takes the target's mm lock, so
//!   it is never read for a task in uninterruptible sleep (D) or a kernel
//!   thread, and only once per process lifetime (cached by pid and start
//!   time).
//! * `stat` and `status` don't take that lock.
//!
//! CPU is measured per process between two scans, so a process that starts
//! and exits between scans (a compiler, run once per source file) would never
//! show. Two things catch it: a process born since the previous scan counts
//! everything it has used, and a parent's `cutime`/`cstime` growth (what its
//! children used before it reaped them), less what was already counted for
//! the children seen exiting, becomes a group row named after the children,
//! e.g. `cc1plus` via `ninja`, with the live ones of that name folded in.
//!
//! A hung task is one in D at every scan, with no context switch between
//! scans, for `hung_after` seconds. The context-switch test is what the
//! kernel's own detector (`CONFIG_DETECT_HUNG_TASK`) uses: a busy disk
//! writer is in D at almost every sample, but it keeps switching.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::time::Instant;

use serde::Serialize;

use crate::config::{ProcConfig, ProcNames};
use crate::util::{Root, boottime, monotonic, round};

/// Kernel thread (`PF_KTHREAD` in the stat flags field).
const PF_KTHREAD: u64 = 0x0020_0000;
const RESCAN_USERS: f64 = 300.0;
/// Interpreters whose `comm` says nothing about what they run.
const INTERPRETERS: &[&str] = &[
    "python",
    "python2",
    "python3",
    "node",
    "nodejs",
    "deno",
    "bun",
    "perl",
    "ruby",
    "php",
    "php-fpm",
    "java",
    "sh",
    "bash",
    "dash",
    "zsh",
    "ash",
    "busybox",
    "lua",
    "luajit",
    "Rscript",
    "tclsh",
    "wish",
    "mono",
    "dotnet",
    "erl",
    "beam.smp",
    "qemu-system-x86",
];

/// One `/proc/<pid>/stat` line, the fields we use.
#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub flags: u64,
    pub ppid: u32,
    pub ticks: u64,
    /// CPU of the children this process has reaped (`cutime` + `cstime`).
    pub cticks: u64,
    pub threads: u32,
    pub start: u64,
    pub rss_pages: u64,
}

pub fn parse_stat(line: &str) -> Option<Stat> {
    // comm is in parentheses and may itself contain spaces and ')'.
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    let pid = line[..open].trim().parse().ok()?;
    let comm = line.get(open + 1..close)?.to_string();
    let f: Vec<&str> = line.get(close + 2..)?.split_ascii_whitespace().collect();
    if f.len() < 22 {
        return None;
    }
    let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
    Some(Stat {
        pid,
        comm,
        state: f[0].chars().next()?,
        ppid: n(1) as u32,
        flags: n(6),
        ticks: n(11) + n(12),
        cticks: n(13) + n(14),
        threads: n(17) as u32,
        start: n(19),
        rss_pages: n(21),
    })
}

/// The name shown for a process: `comm`, or for an interpreter the script
/// it runs, as `hass (python3.14)`. `cmdline` is NUL-separated.
pub fn display_name(comm: &str, cmdline: &[u8]) -> String {
    let args: Vec<&str> =
        cmdline.split(|&b| b == 0).filter(|a| !a.is_empty()).filter_map(|a| std::str::from_utf8(a).ok()).collect();
    let mut it = args.iter().skip(1);
    let mut script: Option<&str> = None;
    while let Some(a) = it.next() {
        match *a {
            // `python -m pkg`: the module is the name.
            "-m" => {
                script = it.next().copied();
                break;
            }
            // `java -jar app.jar`
            "-jar" => {
                script = it.next().copied();
                break;
            }
            // `sh -c '...'`, `python -c`: nothing better than comm.
            "-c" | "-e" => break,
            // Options that take a value.
            "-cp" | "-classpath" | "-X" | "-W" | "--require" | "-r" => {
                it.next();
            }
            s if s.starts_with('-') => {}
            s => {
                script = Some(s);
                break;
            }
        }
    }
    match script.map(|s| s.rsplit('/').next().unwrap_or(s)).filter(|s| !s.is_empty()) {
        Some(s) if s != comm => format!("{s} ({comm})"),
        _ => comm.to_string(),
    }
}

fn is_interpreter(comm: &str) -> bool {
    let base = comm.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS.iter().any(|i| *i == comm || *i == base)
}

/// `voluntary_ctxt_switches + nonvoluntary_ctxt_switches` from a status file.
pub fn switches(status: &str) -> Option<u64> {
    let mut total = 0;
    let mut seen = false;
    for l in status.lines() {
        if let Some(v) =
            l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:"))
        {
            total += v.trim().parse::<u64>().ok()?;
            seen = true;
        }
    }
    seen.then_some(total)
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub user: Option<String>,
    pub state: char,
    /// Percent of the whole machine (all CPUs) since the previous scan.
    pub cpu: f64,
    /// Resident memory, bytes.
    pub memory: u64,
    pub threads: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub kernel: bool,
    /// Only with `names = "full"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A group row: short-lived children of the process named here (whose
    /// pid this row carries), counted since the previous scan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// In a group row, how many of them were running at the scan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Hung {
    pub pid: u32,
    pub tid: u32,
    pub name: String,
    /// The thread's own name, when it differs from the process's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Seconds in D without a context switch, as far as the scans can tell.
    pub seconds: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub updated_mono: Option<f64>,
    pub duration_ms: f64,
    /// Seconds the CPU figures cover; `None` on the first scan.
    pub cpu_window: Option<f64>,
    pub total: u32,
    pub threads: u32,
    pub running: u32,
    pub blocked: u32,
    pub zombie: u32,
    /// Every process, highest CPU first.
    pub processes: Vec<Process>,
    pub hung: Vec<Hung>,
}

/// Counters at the previous scan.
#[derive(Clone, Copy)]
struct Prev {
    ticks: u64,
    cticks: u64,
    ppid: u32,
}

/// Group rows below this share of the machine are left out: a shell running
/// the odd command is not news.
const GROUP_MIN_PCT: f64 = 0.5;

/// Display name, full command line (only with `names = "full"`), uid.
type Naming = (String, Option<String>, Option<u32>);

struct DTrack {
    since: f64,
    switches: Option<u64>,
}

pub struct ProcessCollector {
    root: Root,
    cfg: ProcConfig,
    clk_tck: f64,
    page: u64,
    ncpu: f64,
    buf: String,
    /// (pid, start time) → counters at the previous scan.
    prev: HashMap<(u32, u64), Prev>,
    prev_mono: Option<f64>,
    /// CLOCK_BOOTTIME of the previous scan in ticks, the clock of a
    /// process's start time.
    prev_boot: Option<u64>,
    /// (pid, start time) → the name its last group row had.
    labels: HashMap<(u32, u64), String>,
    /// (pid, start time) → display name, command line, uid.
    names: HashMap<(u32, u64), Naming>,
    /// (tid, start time) of tasks in D.
    dstate: HashMap<(u32, u64), DTrack>,
    /// Hung tasks already announced, so each fires one event.
    announced: HashSet<(u32, u64)>,
    users: HashMap<u32, String>,
    users_read: Option<f64>,
}

/// What a scan found that should be announced now rather than at the next
/// poll: newly hung tasks.
pub struct ScanResult {
    pub snapshot: Snapshot,
    pub newly_hung: Vec<Hung>,
}

impl ProcessCollector {
    pub fn new(root: Root, cfg: ProcConfig) -> Self {
        // SAFETY: sysconf has no side effects.
        let (tck, page, ncpu) = unsafe {
            (
                libc::sysconf(libc::_SC_CLK_TCK),
                libc::sysconf(libc::_SC_PAGESIZE),
                libc::sysconf(libc::_SC_NPROCESSORS_ONLN),
            )
        };
        ProcessCollector {
            root,
            cfg,
            clk_tck: if tck > 0 { tck as f64 } else { 100.0 },
            page: if page > 0 { page as u64 } else { 4096 },
            ncpu: if ncpu > 0 { ncpu as f64 } else { 1.0 },
            buf: String::with_capacity(1024),
            prev: HashMap::new(),
            prev_mono: None,
            prev_boot: None,
            labels: HashMap::new(),
            names: HashMap::new(),
            dstate: HashMap::new(),
            announced: HashSet::new(),
            users: HashMap::new(),
            users_read: None,
        }
    }

    fn refresh_users(&mut self, now: f64) {
        if self.users_read.is_some_and(|t| now - t < RESCAN_USERS) {
            return;
        }
        self.users_read = Some(now);
        self.users.clear();
        if let Ok(text) = self.root.read("/etc/passwd") {
            for l in text.lines() {
                let f: Vec<&str> = l.split(':').collect();
                if f.len() > 2
                    && let Ok(uid) = f[2].parse()
                {
                    self.users.insert(uid, f[0].to_string());
                }
            }
        }
    }

    fn name_for(&mut self, st: &Stat) -> Naming {
        let key = (st.pid, st.start);
        if let Some(n) = self.names.get(&key) {
            return n.clone();
        }
        let kernel = st.flags & PF_KTHREAD != 0;
        let mode = self.cfg.names;
        // Never read the command line of a kernel thread or a task in D.
        let want_cmd = !kernel
            && st.state != 'D'
            && (mode == ProcNames::Full || (mode == ProcNames::Interpreters && is_interpreter(&st.comm)));
        let cmd = want_cmd.then(|| std::fs::read(self.root.path(&format!("/proc/{}/cmdline", st.pid))).ok()).flatten();
        let name = match (&cmd, mode) {
            (Some(c), ProcNames::Interpreters | ProcNames::Full) if is_interpreter(&st.comm) => {
                display_name(&st.comm, c)
            }
            _ => st.comm.clone(),
        };
        let command = match (cmd, mode) {
            (Some(c), ProcNames::Full) => {
                let s: String = String::from_utf8_lossy(&c).replace('\0', " ").trim().to_string();
                (!s.is_empty()).then_some(s)
            }
            _ => None,
        };
        let uid = std::fs::metadata(self.root.path(&format!("/proc/{}", st.pid))).ok().map(|m| m.uid());
        let v = (name, command, uid);
        // A process whose cmdline we skipped because it was in D gets
        // another try at the next scan.
        if !(st.state == 'D' && mode != ProcNames::Comm) {
            self.names.insert(key, v.clone());
        }
        v
    }

    /// Note a task's state; returns its hung duration if it is hung.
    fn track(&mut self, now: f64, key: (u32, u64), state: char, pid: u32, tid: u32) -> Option<f64> {
        if state != 'D' {
            self.dstate.remove(&key);
            return None;
        }
        let sw = self
            .root
            .read_into(&format!("/proc/{pid}/task/{tid}/status"), &mut self.buf)
            .ok()
            .and_then(|_| switches(&self.buf));
        let t = self.dstate.entry(key).or_insert(DTrack { since: now, switches: sw });
        if sw.is_some() && t.switches != sw {
            // It ran in between: a new wait, not the same one.
            t.since = now;
            t.switches = sw;
        }
        let held = now - t.since;
        (held >= self.cfg.hung_after).then_some(held)
    }

    /// Ticks over `dt` seconds as a percent of the whole machine.
    fn pct(&self, ticks: u64, dt: f64) -> f64 {
        round(ticks as f64 / self.clk_tck / dt / self.ncpu * 100.0, 2)
    }

    /// Add a group row for each process whose children used CPU between
    /// scans that no row shows: what it reaped (`aux`'s third field), less
    /// the counters already seen for the children that exited.
    fn group_children(
        &mut self,
        procs: &mut Vec<Process>,
        aux: &[((u32, u64), u32, u64, bool)],
        cur: &HashMap<(u32, u64), Prev>,
        dt: f64,
    ) {
        let mut seen_exit: HashMap<u32, u64> = HashMap::new();
        for (k, p) in &self.prev {
            if !cur.contains_key(k) {
                *seen_exit.entry(p.ppid).or_default() += p.ticks + p.cticks;
            }
        }
        // A reparented orphan is subtracted from its old parent, so its
        // reaper can be over-credited: never more than the whole machine.
        let cap = (dt * self.clk_tck * self.ncpu) as u64;
        let mut kids: HashMap<u32, Vec<usize>> = HashMap::new();
        for (i, a) in aux.iter().enumerate() {
            kids.entry(a.1).or_default().push(i);
        }
        let mut drop: HashSet<usize> = HashSet::new();
        let mut groups: Vec<Process> = Vec::new();
        for (i, &(key, _, reaped, _)) in aux.iter().enumerate() {
            let pid = key.0;
            let ticks = reaped.saturating_sub(seen_exit.get(&pid).copied().unwrap_or(0)).min(cap);
            let cpu = self.pct(ticks, dt);
            if cpu < GROUP_MIN_PCT {
                continue;
            }
            // Its live descendants; only direct children for init and kernel
            // threads, which adopt orphans from everywhere.
            let max_depth = if pid == 1 || procs[i].kernel { 1 } else { 8 };
            let mut desc: Vec<usize> = Vec::new();
            let mut stack: Vec<(usize, u8)> =
                kids.get(&pid).map_or(Vec::new(), |v| v.iter().map(|&j| (j, 1)).collect());
            while let Some((j, depth)) = stack.pop() {
                if j == i || desc.len() >= 4096 {
                    continue;
                }
                desc.push(j);
                if depth < max_depth
                    && let Some(v) = kids.get(&aux[j].0.0)
                {
                    stack.extend(v.iter().map(|&c| (c, depth + 1)));
                }
            }
            // Name the group after the descendants born since the previous
            // scan with the most CPU (then the most of them): the compilers
            // running at the scan are the program that came and went.
            let mut tally: HashMap<&str, (f64, u32)> = HashMap::new();
            for &j in desc.iter().filter(|&&j| aux[j].3) {
                let t = tally.entry(procs[j].name.as_str()).or_default();
                t.0 += procs[j].cpu;
                t.1 += 1;
            }
            let best = tally
                .iter()
                .max_by(|a, b| a.1.0.total_cmp(&b.1.0).then(a.1.1.cmp(&b.1.1)).then(b.0.cmp(a.0)))
                .map(|(n, _)| n.to_string());
            let parent = &procs[i];
            let label = match best {
                Some(n) => n,
                None => self.labels.get(&key).cloned().unwrap_or_else(|| format!("{} children", parent.name)),
            };
            self.labels.insert(key, label.clone());
            let mut g = Process {
                pid,
                name: label.clone(),
                user: parent.user.clone(),
                state: 'S',
                cpu,
                memory: 0,
                threads: 0,
                kernel: false,
                command: None,
                via: Some(parent.name.clone()),
                count: Some(0),
            };
            // Fold in the live ones of that name.
            for &j in &desc {
                if procs[j].name == label && drop.insert(j) {
                    g.cpu += procs[j].cpu;
                    g.memory += procs[j].memory;
                    g.threads += procs[j].threads;
                    g.count = g.count.map(|c| c + 1);
                    if procs[j].state == 'R' {
                        g.state = 'R';
                    }
                }
            }
            g.cpu = round(g.cpu, 2);
            groups.push(g);
        }
        if !drop.is_empty() {
            let mut i = 0;
            procs.retain(|_| {
                i += 1;
                !drop.contains(&(i - 1))
            });
        }
        procs.extend(groups);
    }

    pub fn scan(&mut self) -> ScanResult {
        let t0 = Instant::now();
        let now = monotonic();
        self.refresh_users(now);
        let boot = (boottime() * self.clk_tck) as u64;
        let dt = self.prev_mono.map(|p| now - p).filter(|d| *d > 0.0);
        let prev_boot = self.prev_boot;
        let mut snap = Snapshot::default();
        // Per row of snap.processes: key, ppid, reaped-children ticks, born
        // since the previous scan.
        let mut aux: Vec<((u32, u64), u32, u64, bool)> = Vec::new();
        let mut cur: HashMap<(u32, u64), Prev> = HashMap::with_capacity(self.prev.len().max(256));
        let mut live_d: HashSet<(u32, u64)> = HashSet::new();
        let mut hung: Vec<((u32, u64), Hung)> = Vec::new();

        let Ok(dir) = std::fs::read_dir(self.root.path("/proc")) else {
            return ScanResult { snapshot: snap, newly_hung: Vec::new() };
        };
        let pids: Vec<u32> = dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect();
        for pid in pids {
            if self.root.read_into(&format!("/proc/{pid}/stat"), &mut self.buf).is_err() {
                continue; // exited
            }
            let Some(st) = parse_stat(&self.buf) else { continue };
            snap.total += 1;
            snap.threads += st.threads.max(1);
            let (name, command, uid) = self.name_for(&st);

            // Per-task states: the process line only shows the main thread.
            let mut tasks: Vec<(u32, char, u64, String)> = Vec::new();
            if st.threads > 1
                && let Ok(td) = std::fs::read_dir(self.root.path(&format!("/proc/{pid}/task")))
            {
                let tids: Vec<u32> = td.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect();
                for tid in tids {
                    if tid == pid {
                        tasks.push((tid, st.state, st.start, st.comm.clone()));
                    } else if self.root.read_into(&format!("/proc/{pid}/task/{tid}/stat"), &mut self.buf).is_ok()
                        && let Some(ts) = parse_stat(&self.buf)
                    {
                        tasks.push((tid, ts.state, ts.start, ts.comm));
                    }
                }
            }
            if tasks.is_empty() {
                tasks.push((pid, st.state, st.start, st.comm.clone()));
            }
            for (tid, state, start, tcomm) in tasks {
                match state {
                    'R' => snap.running += 1,
                    'D' => snap.blocked += 1,
                    'Z' => snap.zombie += 1,
                    _ => {}
                }
                let key = (tid, start);
                if state == 'D' {
                    live_d.insert(key);
                }
                if let Some(secs) = self.track(now, key, state, pid, tid) {
                    let thread = (tcomm != st.comm).then_some(tcomm);
                    hung.push((key, Hung { pid, tid, name: name.clone(), thread, seconds: round(secs, 0) }));
                }
            }

            let key = (pid, st.start);
            cur.insert(key, Prev { ticks: st.ticks, cticks: st.cticks, ppid: st.ppid });
            // Ticks used since the previous scan, own and reaped children's.
            let born = !self.prev.contains_key(&key) && prev_boot.is_some_and(|b| st.start > b);
            let used = match self.prev.get(&key) {
                Some(p) if st.ticks >= p.ticks => Some((st.ticks - p.ticks, st.cticks.saturating_sub(p.cticks))),
                Some(_) => None,
                // Born since the previous scan: all of it is in the window.
                None if born => Some((st.ticks, st.cticks)),
                None => None,
            };
            let cpu = match (dt, used) {
                (Some(dt), Some((own, _))) => self.pct(own, dt),
                _ => 0.0,
            };
            aux.push((key, st.ppid, used.map_or(0, |u| u.1), born));
            snap.processes.push(Process {
                pid,
                name,
                user: uid.map(|u| self.users.get(&u).cloned().unwrap_or_else(|| u.to_string())),
                state: st.state,
                cpu,
                memory: st.rss_pages * self.page,
                threads: st.threads,
                kernel: st.flags & PF_KTHREAD != 0,
                command,
                via: None,
                count: None,
            });
        }
        if let Some(dt) = dt {
            self.group_children(&mut snap.processes, &aux, &cur, dt);
        }

        // Forget what has exited.
        self.names.retain(|k, _| cur.contains_key(k));
        self.dstate.retain(|k, _| live_d.contains(k));
        let newly_hung: Vec<Hung> =
            hung.iter().filter(|(k, _)| !self.announced.contains(k)).map(|(_, h)| h.clone()).collect();
        self.announced = hung.iter().map(|(k, _)| *k).collect();
        let mut hung: Vec<Hung> = hung.into_iter().map(|(_, h)| h).collect();
        self.labels.retain(|k, _| cur.contains_key(k));
        self.prev = cur;
        self.prev_mono = Some(now);
        self.prev_boot = Some(boot);

        snap.processes.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)));
        hung.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
        snap.hung = hung;
        snap.cpu_window = dt.map(|d| round(d, 1));
        snap.updated_mono = Some(monotonic());
        snap.duration_ms = round(t0.elapsed().as_secs_f64() * 1000.0, 2);
        ScanResult { snapshot: snap, newly_hung }
    }
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub total: u32,
    pub threads: u32,
    /// Tasks (threads) running or runnable, in D, and zombies.
    pub running: u32,
    pub blocked: u32,
    pub zombie: u32,
    pub top_cpu: Vec<Process>,
    pub top_memory: Vec<Process>,
    pub hung: Vec<Hung>,
}

impl Snapshot {
    pub fn summary(&self, top: usize) -> Summary {
        let mut by_mem: Vec<&Process> = self.processes.iter().collect();
        by_mem.sort_by_key(|p| std::cmp::Reverse(p.memory));
        Summary {
            total: self.total,
            threads: self.threads,
            running: self.running,
            blocked: self.blocked,
            zombie: self.zombie,
            top_cpu: if self.cpu_window.is_some() {
                self.processes.iter().take(top).cloned().collect()
            } else {
                Vec::new()
            },
            top_memory: by_mem.into_iter().take(top).cloned().collect(),
            hung: self.hung.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_awkward_comm() {
        let line = "1234 (tmux: server) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 3 0 98765 12345678 2048 \
                    18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";
        let s = parse_stat(line).unwrap();
        assert_eq!(s.pid, 1234);
        assert_eq!(s.comm, "tmux: server");
        assert_eq!(s.state, 'S');
        assert_eq!(s.ticks, 300);
        assert_eq!(s.threads, 3);
        assert_eq!(s.start, 98765);
        assert_eq!(s.rss_pages, 2048);
        let k = "2 (kworker/0:1-(events)) I 2 0 0 0 -1 69238880 0 0 0 0 0 7 0 0 20 0 1 0 5 0 0 \
                 18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 0 0 0 0 0 0\n";
        let s = parse_stat(k).unwrap();
        assert_eq!(s.comm, "kworker/0:1-(events)");
        assert!(s.flags & PF_KTHREAD != 0);
    }

    #[test]
    fn interpreter_names() {
        assert!(is_interpreter("python3.14"));
        assert!(is_interpreter("node"));
        assert!(!is_interpreter("postgres"));
        assert_eq!(
            display_name("python3.14", b"/usr/bin/python3.14\0/usr/bin/hass\0--config\0/etc/ha\0"),
            "hass (python3.14)"
        );
        assert_eq!(display_name("python3", b"python3\0-u\0-m\0http.server\0"), "http.server (python3)");
        assert_eq!(display_name("java", b"java\0-Xmx1g\0-jar\0/opt/app/thing.jar\0"), "thing.jar (java)");
        assert_eq!(display_name("sh", b"/bin/sh\0-c\0sleep 5\0"), "sh");
        assert_eq!(display_name("bash", b"bash\0"), "bash");
    }

    #[test]
    fn context_switches() {
        let s = "Name:\tx\nvoluntary_ctxt_switches:\t12\nnonvoluntary_ctxt_switches:\t3\n";
        assert_eq!(switches(s), Some(15));
        assert_eq!(switches("Name:\tx\n"), None);
    }

    #[test]
    fn scans_this_machine() {
        let mut c = ProcessCollector::new(Root::new("/"), ProcConfig::default());
        let first = c.scan().snapshot;
        assert!(first.total > 1);
        assert!(first.cpu_window.is_none());
        assert!(first.summary(5).top_cpu.is_empty(), "no CPU figures from one scan");
        let me = std::process::id();
        assert!(first.processes.iter().any(|p| p.pid == me));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let second = c.scan().snapshot;
        assert!(second.cpu_window.is_some());
        assert_eq!(second.summary(3).top_cpu.len(), 3);
    }

    #[test]
    fn counts_children_that_came_and_went() {
        let mut c = ProcessCollector::new(Root::new("/"), ProcConfig::default());
        c.scan();
        // Children that start, burn CPU and are reaped between two scans.
        let t0 = Instant::now();
        while t0.elapsed().as_millis() < 400 {
            std::process::Command::new("/bin/sh")
                .args(["-c", "i=0; while [ $i -lt 20000 ]; do i=$((i+1)); done"])
                .status()
                .unwrap();
        }
        let snap = c.scan().snapshot;
        let me = std::process::id();
        let g = snap.processes.iter().find(|p| p.pid == me && p.via.is_some()).expect("a group row for our children");
        assert!(g.name.ends_with(" children"), "{}", g.name);
        assert!(g.cpu >= GROUP_MIN_PCT, "{}", g.cpu);
        assert_eq!(g.count, Some(0));
        let total: f64 = snap.processes.iter().map(|p| p.cpu).sum();
        assert!(total <= 100.5, "never more than the machine: {total}");
    }
}
