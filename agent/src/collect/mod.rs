//! Sampling threads and the snapshot the API serves.
//!
//! Two threads read the system; the HTTP side never does. A slow or blocked
//! read (a hung NFS mount, a wedged driver) can therefore stall at most one
//! collector, and the API keeps answering with that collector's age showing
//! how stale it is.
//!
//! The fast thread keeps a ring of raw counter samples, so any request can
//! ask for rates over its own window (`?window=30`) and get an exact average
//! over that span, whoever else is polling.

pub mod cpu;
pub mod fs;
pub mod hwmon;
pub mod mem;
pub mod net;
pub mod system;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Config;
use crate::events::Events;
use crate::log;
use crate::util::{Root, boottime, monotonic, round, wall};

pub const API_VERSION: u32 = 1;
/// Longest window a request may ask for, seconds.
pub const MAX_WINDOW: f64 = 900.0;

#[derive(Clone, Debug)]
pub struct FastSample {
    pub mono: f64,
    pub boot: f64,
    pub wall: f64,
    pub cpu: cpu::CpuTicks,
    pub net: Vec<net::NetCounters>,
}

#[derive(Debug, Default)]
pub struct FastState {
    pub ring: VecDeque<FastSample>,
    pub load: Option<mem::LoadAvg>,
    pub mem: Option<mem::MemInfo>,
    pub suspends: u32,
    pub last_resume: Option<f64>,
}

#[derive(Debug, Default)]
pub struct SlowState {
    pub fs: Vec<fs::FsUsage>,
    pub temps: Vec<hwmon::Temp>,
    pub updated_mono: Option<f64>,
    pub duration_ms: f64,
}

/// Facts that don't change while the agent runs.
#[derive(Clone, Debug, Serialize)]
pub struct Identity {
    pub host_id: String,
    pub hostname: String,
    pub os: system::OsRelease,
    pub kernel: String,
    pub arch: String,
    pub hardware: system::Hardware,
    pub boot_id: Option<String>,
    pub boot_time: Option<u64>,
}

pub struct Shared {
    pub identity: Identity,
    pub interval: f64,
    pub events: Arc<Events>,
    fast: Mutex<FastState>,
    slow: Mutex<SlowState>,
}

/// A poisoned lock only means a collector panicked mid-update; the data is
/// plain values, so keep serving it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn new(identity: Identity, interval: f64) -> Self {
        Shared { identity, interval, events: Arc::new(Events::new()), fast: Mutex::default(), slow: Mutex::default() }
    }

    pub fn set_slow(&self, s: SlowState) {
        *lock(&self.slow) = s;
    }

    fn ring_capacity(&self) -> usize {
        (MAX_WINDOW / self.interval).ceil() as usize + 2
    }
}

/// Reads the cheap counters. Buffers are reused between ticks.
pub struct FastCollector {
    root: Root,
    cfg: crate::config::NetConfig,
    buf: String,
    /// Interface name → reported or not. A per-pod interface lives a few
    /// minutes, so the cache is dropped at every rescan.
    wanted: std::collections::HashMap<String, bool>,
    scanned: f64,
}

impl FastCollector {
    pub fn new(root: Root, cfg: crate::config::NetConfig) -> Self {
        FastCollector {
            root,
            cfg,
            buf: String::with_capacity(8192),
            wanted: std::collections::HashMap::new(),
            scanned: monotonic(),
        }
    }

    fn wanted(&mut self, name: &str) -> bool {
        if let Some(&w) = self.wanted.get(name) {
            return w;
        }
        let w = net::wanted(&self.root, &self.cfg, name);
        self.wanted.insert(name.to_string(), w);
        w
    }

    pub fn sample(&mut self) -> (Option<FastSample>, Option<mem::LoadAvg>, Option<mem::MemInfo>) {
        let mono = monotonic();
        let boot = boottime();
        if mono - self.scanned > RESCAN_SECS {
            self.wanted.clear();
            self.scanned = mono;
        }
        let stat = self.root.read_into("/proc/stat", &mut self.buf).ok().and_then(|_| cpu::parse_stat(&self.buf));
        let net = match self.root.read_into("/proc/net/dev", &mut self.buf) {
            Ok(()) => {
                let all = net::parse_net_dev(&self.buf);
                all.into_iter().filter(|n| self.wanted(&n.name)).collect()
            }
            Err(_) => Vec::new(),
        };
        let load = self.root.read_into("/proc/loadavg", &mut self.buf).ok().and_then(|_| mem::parse_loadavg(&self.buf));
        let meminfo =
            self.root.read_into("/proc/meminfo", &mut self.buf).ok().and_then(|_| mem::parse_meminfo(&self.buf));
        let sample = stat.map(|s| FastSample { mono, boot, wall: wall(), cpu: s.cpu, net });
        (sample, load, meminfo)
    }
}

/// What a fast tick noticed, for the caller to act on.
#[derive(Debug, PartialEq)]
pub enum Tick {
    Normal,
    /// The machine was suspended for about this many seconds.
    Resumed(f64),
}

/// Record a sample. A gap on CLOCK_BOOTTIME that CLOCK_MONOTONIC doesn't
/// share means the machine slept in between: every rate window that would
/// span the sleep is discarded.
pub fn record(shared: &Shared, sample: FastSample, load: Option<mem::LoadAvg>, meminfo: Option<mem::MemInfo>) -> Tick {
    let cap = shared.ring_capacity();
    let mut st = lock(&shared.fast);
    let mut tick = Tick::Normal;
    if let Some(prev) = st.ring.back() {
        let slept = (sample.boot - prev.boot) - (sample.mono - prev.mono);
        if slept > shared.interval.max(2.0) {
            st.ring.clear();
            st.suspends += 1;
            st.last_resume = Some(sample.wall);
            tick = Tick::Resumed(slept);
        }
    }
    st.ring.push_back(sample);
    while st.ring.len() > cap {
        st.ring.pop_front();
    }
    if load.is_some() {
        st.load = load;
    }
    if meminfo.is_some() {
        st.mem = meminfo;
    }
    tick
}

pub fn fast_loop(shared: Arc<Shared>, root: Root, cfg: Arc<Config>, stop: &'static AtomicBool) {
    let mut c = FastCollector::new(root, cfg.network.clone());
    let period = Duration::from_secs_f64(cfg.sample_interval);
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let (sample, load, meminfo) = c.sample();
        match sample {
            Some(s) => {
                if let Tick::Resumed(slept) = record(&shared, s, load, meminfo) {
                    log!("INFO", "resumed after about {:.0} s asleep", slept);
                    shared.events.resumed(Some(slept));
                }
            }
            None => log!("WARN", "could not read /proc/stat"),
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

/// How often the slow collector re-walks mountinfo and hwmon. Reading a
/// sensor or `statvfs` is cheap; finding them is not (a kubelet host has
/// hundreds of mounts), and they change rarely.
const RESCAN_SECS: f64 = 300.0;

/// Filesystems and temperatures, with discovery cached between rescans.
pub struct SlowCollector {
    root: Root,
    cfg: Arc<Config>,
    mounts: Vec<fs::Mount>,
    sensors: Vec<hwmon::Sensor>,
    scanned: Option<f64>,
}

impl SlowCollector {
    pub fn new(root: Root, cfg: Arc<Config>) -> Self {
        SlowCollector { root, cfg, mounts: Vec::new(), sensors: Vec::new(), scanned: None }
    }

    fn rescan(&mut self) {
        let info = if self.root.is_slash() { "/proc/self/mountinfo" } else { "/proc/1/mountinfo" };
        let all = self.root.read(info).map(|t| fs::parse_mountinfo(&t)).unwrap_or_default();
        self.mounts = fs::select(&all, &self.cfg.filesystems);
        self.sensors = hwmon::discover(&self.root, &self.cfg.temperatures.exclude);
        self.scanned = Some(monotonic());
    }

    pub fn collect(&mut self) -> SlowState {
        let t0 = Instant::now();
        let temps = match self.scanned {
            Some(t) if monotonic() - t < RESCAN_SECS => hwmon::read(&self.sensors),
            _ => {
                // Discovery has just read every sensor; don't read them twice.
                self.rescan();
                self.sensors.iter().map(|s| s.temp.clone()).collect()
            }
        };
        let fs = self.mounts.iter().filter_map(|m| fs::statvfs(&self.root, m)).collect();
        SlowState {
            fs,
            temps,
            updated_mono: Some(monotonic()),
            duration_ms: round(t0.elapsed().as_secs_f64() * 1000.0, 2),
        }
    }
}

/// The caller has already taken the first slow sample with `c`.
pub fn slow_loop(shared: Arc<Shared>, mut c: SlowCollector, interval: f64, stop: &'static AtomicBool) {
    let period = Duration::from_secs_f64(interval);
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(period);
        shared.set_slow(c.collect());
    }
}

// ---------------------------------------------------------------- responses

#[derive(Debug, Serialize)]
pub struct NetRate {
    pub name: String,
    /// `null` until two samples exist, or across a counter reset.
    pub rx_bytes_per_s: Option<f64>,
    pub tx_bytes_per_s: Option<f64>,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
}

#[derive(Debug, Serialize)]
pub struct Uptime {
    pub boot_time: Option<u64>,
    /// Seconds since boot, time asleep included.
    pub seconds: f64,
}

#[derive(Debug, Serialize)]
pub struct Suspend {
    pub count: u32,
    pub last_resume: Option<f64>,
    /// A suspend was announced and hasn't happened yet.
    pub pending: bool,
}

#[derive(Debug, Serialize)]
pub struct Collectors {
    /// Seconds since each collector last finished; large means stuck.
    pub fast_age: Option<f64>,
    pub slow_age: Option<f64>,
    pub slow_duration_ms: f64,
}

/// This run of the agent: `instance` changes on every start, so a client can
/// tell a restarted agent from a rebooted host (`boot_id`).
#[derive(Debug, Serialize)]
pub struct AgentRun {
    pub instance: String,
    pub started: f64,
}

#[derive(Debug, Serialize)]
pub struct Metrics {
    pub api: u32,
    pub host_id: String,
    pub agent: AgentRun,
    pub time: f64,
    pub boot_id: Option<String>,
    /// Seconds the rates below actually cover (≥ the requested window once
    /// the agent has run that long).
    pub window: Option<f64>,
    pub cpu: Option<cpu::CpuUsage>,
    pub load: Option<mem::LoadAvg>,
    pub memory: Option<mem::MemReport>,
    pub filesystems: Vec<fs::FsUsage>,
    pub network: Vec<NetRate>,
    pub temperatures: Vec<hwmon::Temp>,
    pub uptime: Uptime,
    pub suspend: Suspend,
    pub collectors: Collectors,
}

/// Pick `(base, newest)` so the span is the requested window: the latest
/// sample at least `window` older than the newest (half a second of
/// scheduling slack), else the oldest one there is.
fn pick(ring: &VecDeque<FastSample>, window: f64) -> Option<(&FastSample, &FastSample)> {
    let newest = ring.back()?;
    if ring.len() < 2 {
        return None;
    }
    let target = newest.mono - window + 0.5;
    let base = ring.iter().rev().skip(1).find(|s| s.mono <= target).unwrap_or_else(|| ring.front().expect("len >= 2"));
    Some((base, newest))
}

fn rate(a: u64, b: u64, dt: f64) -> Option<f64> {
    (b >= a && dt > 0.0).then(|| round((b - a) as f64 / dt, 1))
}

impl Shared {
    pub fn metrics(&self, window: f64) -> Metrics {
        let window = window.clamp(self.interval, MAX_WINDOW);
        let now = monotonic();
        let (cpu, net, span, load, memory, fast_age, suspend) = {
            let st = lock(&self.fast);
            let picked = pick(&st.ring, window);
            let span = picked.map(|(a, b)| round(b.mono - a.mono, 1));
            let cpu = picked.and_then(|(a, b)| cpu::usage(&a.cpu, &b.cpu));
            let net = match st.ring.back() {
                None => Vec::new(),
                Some(newest) => newest
                    .net
                    .iter()
                    .map(|n| {
                        let base = picked.and_then(|(a, _)| a.net.iter().find(|o| o.name == n.name));
                        let dt = picked.map(|(a, b)| b.mono - a.mono).unwrap_or(0.0);
                        NetRate {
                            name: n.name.clone(),
                            rx_bytes_per_s: base.and_then(|o| rate(o.rx_bytes, n.rx_bytes, dt)),
                            tx_bytes_per_s: base.and_then(|o| rate(o.tx_bytes, n.tx_bytes, dt)),
                            rx_errors: n.rx_errors,
                            tx_errors: n.tx_errors,
                            rx_dropped: n.rx_dropped,
                            tx_dropped: n.tx_dropped,
                        }
                    })
                    .collect(),
            };
            let fast_age = st.ring.back().map(|s| round(now - s.mono, 1));
            (
                cpu,
                net,
                span,
                st.load,
                st.mem.map(|m| m.report()),
                fast_age,
                Suspend { count: st.suspends, last_resume: st.last_resume, pending: false },
            )
        };
        let (filesystems, temperatures, slow_age, slow_duration_ms) = {
            let st = lock(&self.slow);
            (st.fs.clone(), st.temps.clone(), st.updated_mono.map(|t| round(now - t, 1)), st.duration_ms)
        };
        Metrics {
            api: API_VERSION,
            host_id: self.identity.host_id.clone(),
            agent: self.agent_run(),
            time: round(wall(), 3),
            boot_id: self.identity.boot_id.clone(),
            window: span,
            cpu,
            load,
            memory,
            filesystems,
            network: net,
            temperatures,
            uptime: Uptime { boot_time: self.identity.boot_time, seconds: round(boottime(), 0) },
            suspend: Suspend { pending: self.events.suspending(), ..suspend },
            collectors: Collectors { fast_age, slow_age, slow_duration_ms },
        }
    }

    fn agent_run(&self) -> AgentRun {
        AgentRun { instance: self.events.instance.clone(), started: self.events.started }
    }

    pub fn info(&self) -> Info {
        let (network, memory_total) = {
            let st = lock(&self.fast);
            let names = st.ring.back().map(|s| s.net.iter().map(|n| n.name.clone()).collect()).unwrap_or_default();
            (names, st.mem.map(|m| m.total))
        };
        let (filesystems, temperatures) = {
            let st = lock(&self.slow);
            (
                st.fs
                    .iter()
                    .map(|f| FsItem {
                        id: f.id.clone(),
                        mount: f.mount.clone(),
                        fstype: f.fstype.clone(),
                        device: f.device.clone(),
                    })
                    .collect(),
                st.temps
                    .iter()
                    .map(|t| TempItem { id: t.id.clone(), chip: t.chip.clone(), label: t.label.clone(), cpu: t.cpu })
                    .collect(),
            )
        };
        Info {
            api: API_VERSION,
            agent_version: env!("CARGO_PKG_VERSION"),
            agent: self.agent_run(),
            identity: self.identity.clone(),
            memory_total,
            capabilities: vec![
                "cpu",
                "load",
                "memory",
                "filesystems",
                "network",
                "temperatures",
                "uptime",
                "suspend",
                "events",
            ],
            inventory: Inventory { filesystems, network, temperatures },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FsItem {
    pub id: String,
    pub mount: String,
    pub fstype: String,
    pub device: String,
}

#[derive(Debug, Serialize)]
pub struct TempItem {
    pub id: String,
    pub chip: String,
    pub label: String,
    pub cpu: bool,
}

#[derive(Debug, Serialize)]
pub struct Inventory {
    pub filesystems: Vec<FsItem>,
    pub network: Vec<String>,
    pub temperatures: Vec<TempItem>,
}

#[derive(Debug, Serialize)]
pub struct Info {
    pub api: u32,
    pub agent_version: &'static str,
    pub agent: AgentRun,
    #[serde(flatten)]
    pub identity: Identity,
    pub memory_total: Option<u64>,
    pub capabilities: Vec<&'static str>,
    pub inventory: Inventory,
}

pub fn identity(root: &Root, state_dir: &std::path::Path) -> Identity {
    let u = system::uname();
    let btime = root.read("/proc/stat").ok().and_then(|t| cpu::parse_stat(&t)).and_then(|s| s.btime);
    Identity {
        host_id: system::host_id(root, state_dir),
        hostname: system::hostname(root, &u),
        os: root
            .read("/etc/os-release")
            .or_else(|_| root.read("/usr/lib/os-release"))
            .map(|t| system::parse_os_release(&t))
            .unwrap_or_default(),
        kernel: u.release,
        arch: u.machine,
        hardware: system::hardware(root),
        boot_id: root.read_trim("/proc/sys/kernel/random/boot_id"),
        boot_time: btime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident() -> Identity {
        Identity {
            host_id: "abc".into(),
            hostname: "h".into(),
            os: Default::default(),
            kernel: "k".into(),
            arch: "x86_64".into(),
            hardware: Default::default(),
            boot_id: None,
            boot_time: None,
        }
    }

    fn sample(mono: f64, boot: f64, busy: u64, idle: u64, rx: u64) -> FastSample {
        FastSample {
            mono,
            boot,
            wall: 1000.0 + boot,
            cpu: cpu::CpuTicks { user: busy, idle, ..Default::default() },
            net: vec![net::NetCounters { name: "eth0".into(), rx_bytes: rx, ..Default::default() }],
        }
    }

    #[test]
    fn window_picks_the_right_base_sample() {
        let sh = Shared::new(ident(), 5.0);
        // Every 5 s: +50 busy, +450 idle jiffies (10 %), +5000 rx bytes (1000 B/s).
        for i in 0..20u64 {
            let t = i as f64 * 5.0;
            record(&sh, sample(t, t, i * 50, i * 450, i * 5000), None, None);
        }
        let m = sh.metrics(30.0);
        assert_eq!(m.window, Some(30.0));
        assert_eq!(m.cpu.unwrap().usage, 10.0);
        assert_eq!(m.network[0].rx_bytes_per_s, Some(1000.0));
        // Asking for more than exists gives the oldest sample.
        let m = sh.metrics(900.0);
        assert_eq!(m.window, Some(95.0));
    }

    #[test]
    fn suspend_drops_windows_that_span_it() {
        let sh = Shared::new(ident(), 5.0);
        record(&sh, sample(0.0, 0.0, 0, 0, 0), None, None);
        record(&sh, sample(5.0, 5.0, 50, 450, 100), None, None);
        // Monotonic advances 5 s, boottime 3605 s: an hour asleep.
        let t = record(&sh, sample(10.0, 3610.0, 100, 900, 200), None, None);
        assert_eq!(t, Tick::Resumed(3600.0));
        let m = sh.metrics(30.0);
        assert!(m.cpu.is_none(), "no rate across a suspend");
        assert_eq!(m.suspend.count, 1);
    }

    #[test]
    fn counter_reset_gives_null_rate() {
        let sh = Shared::new(ident(), 5.0);
        record(&sh, sample(0.0, 0.0, 0, 0, 9000), None, None);
        record(&sh, sample(5.0, 5.0, 50, 450, 100), None, None);
        assert_eq!(sh.metrics(5.0).network[0].rx_bytes_per_s, None);
    }

    #[test]
    fn ring_is_bounded() {
        let sh = Shared::new(ident(), 5.0);
        for i in 0..1000u64 {
            let t = i as f64 * 5.0;
            record(&sh, sample(t, t, i, i, i), None, None);
        }
        assert_eq!(lock(&sh.fast).ring.len(), sh.ring_capacity());
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// `cargo test --release bench_ -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_samplers() {
        let root = Root::new("/");
        let cfg = Config::default();
        let mut c = FastCollector::new(root.clone(), cfg.network.clone());
        let n = 2000;
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(c.sample());
        }
        println!("fast sample: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / n as f64);
        let mut sc = SlowCollector::new(root.clone(), Arc::new(cfg.clone()));
        let t = std::time::Instant::now();
        std::hint::black_box(sc.collect());
        println!("slow sample with rescan: {:.1} us", t.elapsed().as_secs_f64() * 1e6);
        let t = std::time::Instant::now();
        for _ in 0..50 {
            std::hint::black_box(sc.collect());
        }
        println!("slow sample: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / 50.0);
        let mounts = fs::parse_mountinfo(&root.read("/proc/self/mountinfo").unwrap());
        let t = std::time::Instant::now();
        for _ in 0..50 {
            std::hint::black_box(fs::parse_mountinfo(&root.read("/proc/self/mountinfo").unwrap()));
        }
        println!("mountinfo read+parse: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / 50.0);
        for m in fs::select(&mounts, &cfg.filesystems) {
            let t = std::time::Instant::now();
            for _ in 0..50 {
                std::hint::black_box(fs::statvfs(&root, &m));
            }
            println!("statvfs {} ({}): {:.1} us", m.mountpoint, m.fstype, t.elapsed().as_secs_f64() * 1e6 / 50.0);
        }
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(hwmon::collect(&root, &[]));
        }
        println!("hwmon: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / 20.0);
        let mut buf = String::new();
        for f in ["/proc/stat", "/proc/net/dev", "/proc/meminfo", "/proc/loadavg"] {
            let t = std::time::Instant::now();
            for _ in 0..n {
                root.read_into(f, &mut buf).unwrap();
            }
            println!("{f}: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / n as f64);
        }
    }
}
