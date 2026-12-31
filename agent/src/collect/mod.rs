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
//!
//! While a client asks for live readings (`?live=1`) the fast thread samples
//! every second. The extra samples go to a short buffer of their own, never
//! to the ring, so every other request's averages and the history are the
//! same whether or not somebody is watching.

pub mod cgroup;
pub mod cpu;
pub mod disk;
pub mod fs;
pub mod gpu;
pub mod history;
pub mod hwmon;
pub mod i915;
pub mod mem;
pub mod net;
pub mod packages;
pub mod procs;
pub mod psi;
pub mod services;
pub mod smart;
pub mod system;
pub mod ups;
pub mod vmstat;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Config;
use crate::events::Events;
use crate::log;
use crate::util::{Root, boottime, monotonic, round, wall};

pub const API_VERSION: u32 = 1;
/// Longest window a request may ask for, seconds.
pub const MAX_WINDOW: f64 = 900.0;
/// Seconds between samples while a client is live.
const LIVE_STEP: f64 = 1.0;
/// How long one live request keeps the fast sampling going. Each renews it,
/// so a client that goes away costs nothing after this.
const LIVE_LEASE: Duration = Duration::from_secs(10);
/// Longest a live request waits for the next sample: only a stalled sampler
/// takes this long, and the answer then says so in `collectors.fast_age`.
const LIVE_WAIT: Duration = Duration::from_secs(3);
/// Samples kept for live rates: the newest, and enough before it to find one
/// a step older.
const LIVE_KEEP: usize = 4;

#[derive(Clone, Debug)]
pub struct FastSample {
    pub mono: f64,
    pub boot: f64,
    pub wall: f64,
    pub cpu: cpu::CpuTicks,
    pub net: Vec<net::NetCounters>,
    pub psi: Option<psi::Psi>,
    pub vm: Option<vmstat::VmStat>,
    pub disks: Vec<disk::DiskCounters>,
    pub cgroups: Vec<cgroup::CgCounters>,
}

#[derive(Debug, Default)]
pub struct FastState {
    pub ring: VecDeque<FastSample>,
    /// The newest few samples, those between two of the ring's included.
    live: VecDeque<FastSample>,
    /// Sample every `LIVE_STEP` until then.
    live_until: Option<Instant>,
    /// Samples taken so far: how a live request knows a new one from the last.
    taken: u64,
    pub load: Option<mem::LoadAvg>,
    pub mem: Option<mem::MemInfo>,
    pub suspends: u32,
    pub last_resume: Option<f64>,
    pub history: history::History,
}

impl FastState {
    fn is_live(&self, now: Instant) -> bool {
        self.live_until.is_some_and(|t| t > now)
    }
}

#[derive(Debug, Default)]
pub struct SlowState {
    pub fs: Vec<fs::FsUsage>,
    pub temps: Vec<hwmon::Temp>,
    pub services: Option<services::Report>,
    pub clock: Option<system::Clock>,
    pub kernel: system::KernelCounters,
    pub smart: Option<smart::SmartReport>,
    pub updated_mono: Option<f64>,
    pub duration_ms: f64,
}

#[derive(Debug, Default)]
pub struct UpsState {
    pub upses: Vec<ups::Ups>,
    pub error: Option<String>,
    pub updated_mono: Option<f64>,
}

#[derive(Debug, Default)]
pub struct GpuState {
    pub gpus: Vec<gpu::Gpu>,
    pub error: Option<String>,
    pub updated_mono: Option<f64>,
}

#[derive(Debug, Default)]
pub struct PackageState {
    pub report: Option<packages::Report>,
    pub updated_mono: Option<f64>,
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
    /// Online CPUs and page size, for per-cgroup CPU and swap rates.
    pub ncpu: f64,
    pub page: u64,
    /// Length of the top-process lists in `/v1/metrics`.
    pub top: usize,
    /// `psi::status()` at start: pressure needs a boot option to change.
    pub psi_status: &'static str,
    /// Which optional collectors this run has, for `capabilities`.
    pub processes_enabled: bool,
    pub prometheus: bool,
    fast: Mutex<FastState>,
    /// With `fast`: a sample was taken, or a client went live.
    fast_cv: Condvar,
    slow: Mutex<SlowState>,
    procs: Mutex<procs::Snapshot>,
    gpu: Mutex<GpuState>,
    /// The newest reading taken for a live client, while there is one.
    gpu_live: Mutex<Option<GpuState>>,
    ups: Mutex<UpsState>,
    packages: Mutex<PackageState>,
}

/// A poisoned lock only means a collector panicked mid-update; the data is
/// plain values, so keep serving it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn new(identity: Identity, interval: f64) -> Self {
        // SAFETY: sysconf has no side effects.
        let (ncpu, page) = unsafe { (libc::sysconf(libc::_SC_NPROCESSORS_ONLN), libc::sysconf(libc::_SC_PAGESIZE)) };
        Shared {
            identity,
            interval,
            events: Arc::new(Events::new()),
            ncpu: if ncpu > 0 { ncpu as f64 } else { 1.0 },
            page: if page > 0 { page as u64 } else { 4096 },
            top: 5,
            psi_status: "unavailable",
            processes_enabled: false,
            prometheus: false,
            fast: Mutex::new(FastState { history: history::History::new(interval), ..Default::default() }),
            fast_cv: Condvar::new(),
            slow: Mutex::default(),
            procs: Mutex::default(),
            gpu: Mutex::default(),
            gpu_live: Mutex::default(),
            ups: Mutex::default(),
            packages: Mutex::default(),
        }
    }

    pub fn set_slow(&self, s: SlowState) {
        *lock(&self.slow) = s;
    }

    pub fn set_procs(&self, s: procs::Snapshot) {
        *lock(&self.procs) = s;
    }

    pub fn set_gpu(&self, s: GpuState) {
        *lock(&self.gpu) = s;
    }

    pub fn set_gpu_live(&self, s: Option<GpuState>) {
        *lock(&self.gpu_live) = s;
    }

    pub fn set_ups(&self, s: UpsState) {
        *lock(&self.ups) = s;
    }

    pub fn set_packages(&self, report: Option<packages::Report>) {
        *lock(&self.packages) = PackageState { report, updated_mono: Some(monotonic()) };
    }

    fn ring_capacity(&self) -> usize {
        (MAX_WINDOW / self.interval).ceil() as usize + 2
    }

    /// Sleep until the ring's next sample is due at `next`, or until the next
    /// live one if that is sooner. A client going live ends the wait at once.
    fn wait_for_tick(&self, next: Instant) {
        let mut st = lock(&self.fast);
        let start = Instant::now();
        let was_live = st.is_live(start);
        let due = if was_live { live_due(start, next) } else { next };
        loop {
            let now = Instant::now();
            if now >= due || (!was_live && st.is_live(now)) {
                return;
            }
            st = self.fast_cv.wait_timeout(st, due - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Shared {
    /// Sleep until `until`, or until there is something for the live GPU
    /// readings to do: a client went live or away, or (while one is) a sample
    /// newer than `seen` was taken. Returns whether one is live, and the
    /// newest sample's number.
    fn wait_for_gpu(&self, until: Instant, was_live: bool, seen: u64) -> (bool, u64) {
        let mut st = lock(&self.fast);
        loop {
            let now = Instant::now();
            let live = st.is_live(now);
            if now >= until || live != was_live || (live && st.taken != seen) {
                return (live, st.taken);
            }
            st = self.fast_cv.wait_timeout(st, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// When to take the next live sample: on whole steps before `next`, so the
/// ring's own sample is one of them and no two are much under a step apart.
fn live_due(now: Instant, next: Instant) -> Instant {
    let left = next.saturating_duration_since(now).as_secs_f64();
    let mut steps = ((left / LIVE_STEP).ceil() - 1.0).max(0.0);
    if steps > 0.0 && left - steps * LIVE_STEP < LIVE_STEP / 2.0 {
        steps -= 1.0;
    }
    next.checked_sub(Duration::from_secs_f64(steps * LIVE_STEP)).unwrap_or(next)
}

/// Reads the cheap counters. Buffers are reused between ticks.
pub struct FastCollector {
    root: Root,
    net_cfg: crate::config::NetConfig,
    disk_cfg: crate::config::DiskConfig,
    cgroup_cfg: Vec<String>,
    buf: String,
    /// Interface / disk name → reported or not. A per-pod interface lives a
    /// few minutes, so the caches are dropped at every rescan.
    wanted: std::collections::HashMap<String, bool>,
    wanted_disks: std::collections::HashMap<String, bool>,
    cgroups: Vec<String>,
    psi: bool,
    scanned: f64,
}

impl FastCollector {
    pub fn new(root: Root, cfg: &Config) -> Self {
        let cgroups = cgroup::discover(&root, &cfg.cgroups.paths);
        let psi = root.path("/proc/pressure/cpu").exists();
        FastCollector {
            root,
            net_cfg: cfg.network.clone(),
            disk_cfg: cfg.disks.clone(),
            cgroup_cfg: cfg.cgroups.paths.clone(),
            buf: String::with_capacity(8192),
            wanted: std::collections::HashMap::new(),
            wanted_disks: std::collections::HashMap::new(),
            cgroups,
            psi,
            scanned: monotonic(),
        }
    }

    fn wanted(&mut self, name: &str) -> bool {
        if let Some(&w) = self.wanted.get(name) {
            return w;
        }
        let w = net::wanted(&self.root, &self.net_cfg, name);
        self.wanted.insert(name.to_string(), w);
        w
    }

    fn wanted_disk(&mut self, name: &str) -> bool {
        if let Some(&w) = self.wanted_disks.get(name) {
            return w;
        }
        let w = disk::wanted(&self.root, &self.disk_cfg, name);
        self.wanted_disks.insert(name.to_string(), w);
        w
    }

    pub fn sample(&mut self) -> (Option<FastSample>, Option<mem::LoadAvg>, Option<mem::MemInfo>) {
        let mono = monotonic();
        let boot = boottime();
        if mono - self.scanned > RESCAN_SECS {
            self.wanted.clear();
            self.wanted_disks.clear();
            self.cgroups = cgroup::discover(&self.root, &self.cgroup_cfg);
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
        let disks = match self.root.read_into("/proc/diskstats", &mut self.buf) {
            Ok(()) => {
                let all = disk::parse(&self.buf);
                all.into_iter().filter(|d| self.wanted_disk(&d.name)).collect()
            }
            Err(_) => Vec::new(),
        };
        let vm = self.root.read_into("/proc/vmstat", &mut self.buf).ok().and_then(|_| vmstat::parse(&self.buf));
        let psi = if self.psi { psi::read(&self.root, "/proc/pressure", "", &mut self.buf) } else { None };
        let cgroups = {
            let paths = std::mem::take(&mut self.cgroups);
            let v = paths.iter().filter_map(|p| cgroup::read(&self.root, p, &mut self.buf)).collect();
            self.cgroups = paths;
            v
        };
        let sample = stat.map(|s| FastSample { mono, boot, wall: wall(), cpu: s.cpu, net, psi, vm, disks, cgroups });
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

/// Record one of the ring's samples, `interval` after the last.
pub fn record(shared: &Shared, sample: FastSample, load: Option<mem::LoadAvg>, meminfo: Option<mem::MemInfo>) -> Tick {
    store(shared, sample, load, meminfo, true)
}

/// Keep a sample; one between two of the ring's (`regular` false) is only for
/// live requests. A gap on CLOCK_BOOTTIME that CLOCK_MONOTONIC doesn't share
/// means the machine slept in between: every rate window that would span the
/// sleep is discarded.
fn store(
    shared: &Shared,
    sample: FastSample,
    load: Option<mem::LoadAvg>,
    meminfo: Option<mem::MemInfo>,
    regular: bool,
) -> Tick {
    let cap = shared.ring_capacity();
    let mut st = lock(&shared.fast);
    let mut tick = Tick::Normal;
    if let Some(prev) = st.live.back() {
        let slept = (sample.boot - prev.boot) - (sample.mono - prev.mono);
        if slept > shared.interval.max(2.0) {
            st.ring.clear();
            st.live.clear();
            st.suspends += 1;
            st.last_resume = Some(sample.wall);
            tick = Tick::Resumed(slept);
        }
    }
    if load.is_some() {
        st.load = load;
    }
    if meminfo.is_some() {
        st.mem = meminfo;
    }
    st.live.push_back(sample.clone());
    while st.live.len() > LIVE_KEEP {
        st.live.pop_front();
    }
    // Just after a resume the ring is empty: any sample will do to start it.
    if regular || st.ring.is_empty() {
        st.ring.push_back(sample);
        while st.ring.len() > cap {
            st.ring.pop_front();
        }
        let FastState { ring, history, mem, .. } = &mut *st;
        history.observe(ring, mem.as_ref());
    }
    st.taken += 1;
    drop(st);
    shared.fast_cv.notify_all();
    tick
}

pub fn fast_loop(shared: Arc<Shared>, root: Root, cfg: Arc<Config>, stop: &'static AtomicBool) {
    let mut c = FastCollector::new(root, &cfg);
    let period = Duration::from_secs_f64(cfg.sample_interval);
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let regular = Instant::now() >= next;
        let (sample, load, meminfo) = c.sample();
        match sample {
            Some(s) => {
                if let Tick::Resumed(slept) = store(&shared, s, load, meminfo, regular) {
                    log!("INFO", "resumed after about {:.0} s asleep", slept);
                    shared.events.resumed(Some(slept));
                }
            }
            None => log!("WARN", "could not read /proc/stat"),
        }
        if regular {
            next = (next + period).max(Instant::now());
        }
        shared.wait_for_tick(next);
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
    services: services::ServiceCollector,
    smart: smart::Reader,
    scanned: Option<f64>,
}

impl SlowCollector {
    pub fn new(root: Root, cfg: Arc<Config>) -> Self {
        let services = services::ServiceCollector::new(root.clone(), cfg.services.clone());
        SlowCollector {
            root,
            cfg,
            mounts: Vec::new(),
            sensors: Vec::new(),
            services,
            smart: smart::Reader::default(),
            scanned: None,
        }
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
            services: self.services.collect(),
            clock: system::clock(),
            kernel: system::kernel_counters(&self.root),
            smart: if self.cfg.smart.enabled { self.smart.read(&self.cfg.state_dir.join(smart::FILE)) } else { None },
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

/// Process scans on their own thread: a blocked `/proc/<pid>` read stalls
/// only this.
pub fn proc_loop(shared: Arc<Shared>, root: Root, cfg: Arc<Config>, stop: &'static AtomicBool) {
    let mut c = procs::ProcessCollector::new(root, cfg.processes.clone());
    let period = Duration::from_secs_f64(cfg.processes.interval);
    while !stop.load(Ordering::Relaxed) {
        let r = c.scan();
        for h in &r.newly_hung {
            let what = match &h.thread {
                Some(t) => format!("{} ({}), thread {t} ({})", h.name, h.pid, h.tid),
                None => format!("{} ({})", h.name, h.pid),
            };
            log!("WARN", "hung task: {what}, in D for {:.0} s", h.seconds);
            shared.events.push("hung_task", Some(what));
        }
        shared.set_procs(r.snapshot);
        std::thread::sleep(period);
    }
}

/// A live GPU reading may take one part in this many of the time: where
/// `nvidia-smi` is slow (it loads the driver when nothing else has it open),
/// live readings come further apart instead.
const GPU_DUTY: u32 = 20;

/// GPUs on their own thread: a wedged driver can block a reading. While a
/// client is live they are read again after each of its samples, apart from
/// the regular readings, which carry on as if nobody watched.
pub fn gpu_loop(shared: Arc<Shared>, mut c: gpu::GpuCollector, interval: f64, stop: &'static AtomicBool) {
    let period = Duration::from_secs_f64(interval);
    let read = |c: &mut gpu::GpuCollector, pace| {
        let gpus = c.collect(pace);
        GpuState { gpus, error: c.error.clone(), updated_mono: Some(monotonic()) }
    };
    if c.restart(gpu::Pace::Regular) {
        std::thread::sleep(Duration::from_secs(1));
    }
    let mut next = Instant::now();
    // When the next live reading may be taken, while a client is live.
    let mut live: Option<Instant> = None;
    let mut took = Duration::MAX;
    let mut seen = 0;
    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= next {
            shared.set_gpu(read(&mut c, gpu::Pace::Regular));
            next = Instant::now() + period;
        }
        let (is_live, taken) = shared.wait_for_gpu(next, live.is_some(), seen);
        let new = taken != seen;
        seen = taken;
        let start = Instant::now();
        match live {
            _ if !is_live => {
                if live.take().is_some() {
                    shared.set_gpu_live(None);
                }
                continue;
            }
            // Counters give their first reading with the next sample.
            None if c.restart(gpu::Pace::Live) => {
                live = Some(start);
                continue;
            }
            Some(due) if !new || start < due => continue,
            _ => {}
        }
        let s = read(&mut c, gpu::Pace::Live);
        // No reading is worse than the last regular one: that shows instead.
        shared.set_gpu_live((!s.gpus.is_empty()).then_some(s));
        // One slow reading between quick ones is no reason to hold back.
        let last = std::mem::replace(&mut took, start.elapsed());
        live = Some(start + took.min(last) * GPU_DUTY);
    }
}

/// UPSes on their own thread: a server that stops answering costs its
/// timeout here, nowhere else. A status change is pushed as a `ups` event.
pub fn ups_loop(shared: Arc<Shared>, _root: Root, cfg: Arc<Config>, stop: &'static AtomicBool) {
    let mut c = ups::UpsCollector::new(cfg.ups.servers.clone(), cfg.ups.exclude.clone(), cfg.ups.timeout);
    let period = Duration::from_secs_f64(cfg.ups.interval);
    while !stop.load(Ordering::Relaxed) {
        let r = c.collect();
        for change in c.changes(&r.upses) {
            log!("INFO", "UPS {change}");
            shared.events.push("ups", Some(change));
        }
        shared.set_ups(UpsState { upses: r.upses, error: r.error, updated_mono: Some(monotonic()) });
        std::thread::sleep(period);
    }
}

/// The package manager's logs on their own thread: a big one takes a moment
/// to read. A run that starts, moves on or ends is a `packages` event.
pub fn package_loop(shared: Arc<Shared>, root: Root, _cfg: Arc<Config>, stop: &'static AtomicBool) {
    let mut c = packages::PackageCollector::new(root);
    while !stop.load(Ordering::Relaxed) {
        shared.set_packages(c.collect());
        if let Some(what) = c.news() {
            shared.events.push("packages", Some(what));
        }
        std::thread::sleep(Duration::from_secs_f64(packages::INTERVAL));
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
    pub process_age: Option<f64>,
    pub process_duration_ms: f64,
    pub gpu_age: Option<f64>,
    /// The GPU readings were taken for this live request, not at their own
    /// slower pace.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gpu_live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_error: Option<String>,
    pub ups_age: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ups_error: Option<String>,
    pub packages_age: Option<f64>,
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
    /// Set on the answer to `?live=1`: the rates are those of the newest
    /// sample, and asking again waits for the next one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    pub cpu: Option<cpu::CpuUsage>,
    /// Highest 10-s CPU usage within the window, percent; `null` when live.
    pub cpu_peak: Option<f64>,
    pub load: Option<mem::LoadAvg>,
    pub memory: Option<mem::MemReport>,
    pub filesystems: Vec<fs::FsUsage>,
    pub network: Vec<NetRate>,
    pub temperatures: Vec<hwmon::Temp>,
    /// `null` when the kernel has no pressure data (see `pressure_status`
    /// in `/v1/info`).
    pub pressure: Option<psi::Pressure>,
    pub vm: Option<vmstat::VmReport>,
    pub disks: Vec<disk::DiskRate>,
    pub cgroups: Vec<cgroup::CgroupReport>,
    pub processes: Option<procs::Summary>,
    pub services: Option<services::Report>,
    pub gpus: Vec<gpu::Gpu>,
    pub ups: Vec<ups::Ups>,
    /// Disk health, when `hostvane smart` has run (it needs root).
    pub smart: Option<smart::SmartReport>,
    /// What the package manager is doing; `null` without one we know.
    pub packages: Option<packages::Report>,
    pub clock: Option<system::Clock>,
    pub kernel: system::KernelCounters,
    pub uptime: Uptime,
    pub suspend: Suspend,
    pub collectors: Collectors,
    /// Fine-step points since `?history_since=`, when asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<history::Series>,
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
        self.readings(window.clamp(self.interval, MAX_WINDOW), false)
    }

    /// Wait for the next sample and report its rates, with the sampler at
    /// `LIVE_STEP` for as long as somebody keeps asking.
    pub fn metrics_live(&self) -> Metrics {
        {
            let mut st = lock(&self.fast);
            let seen = st.taken;
            let start = Instant::now();
            st.live_until = Some(start + LIVE_LEASE);
            self.fast_cv.notify_all();
            while st.taken == seen {
                let Some(left) = LIVE_WAIT.checked_sub(start.elapsed()) else { break };
                st = self.fast_cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        self.readings(LIVE_STEP, true)
    }

    fn readings(&self, window: f64, live: bool) -> Metrics {
        let now = monotonic();
        let ((cpu, cpu_peak), net, span, load, memory, fast_age, suspend, pressure, vm, disks, cgroups) = {
            let st = lock(&self.fast);
            let ring = if live { &st.live } else { &st.ring };
            let picked = pick(ring, window);
            let span = picked.map(|(a, b)| round(b.mono - a.mono, 1));
            let dt = picked.map(|(a, b)| b.mono - a.mono).unwrap_or(0.0);
            let cpu = picked.and_then(|(a, b)| cpu::usage(&a.cpu, &b.cpu));
            let pressure = picked.and_then(|(a, b)| psi::rates(a.psi.as_ref()?, b.psi.as_ref()?, dt));
            let newest = ring.back();
            let vm = newest
                .and_then(|n| n.vm.as_ref())
                .map(|v| vmstat::report(picked.and_then(|(a, _)| a.vm.as_ref()), v, dt, self.page));
            let disks = newest
                .map(|n| {
                    n.disks
                        .iter()
                        .map(|d| disk::rate(picked.and_then(|(a, _)| a.disks.iter().find(|o| o.name == d.name)), d, dt))
                        .collect()
                })
                .unwrap_or_default();
            let cgroups = newest
                .map(|n| {
                    n.cgroups
                        .iter()
                        .map(|c| {
                            let base = picked.and_then(|(a, _)| a.cgroups.iter().find(|o| o.path == c.path));
                            cgroup::report(base, c, dt, self.ncpu)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let net = match ring.back() {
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
            let fast_age = ring.back().map(|s| round(now - s.mono, 1));
            let cpu_peak = if live { None } else { st.history.cpu_peak(wall(), window) };
            (
                (cpu, cpu_peak),
                net,
                span,
                st.load,
                st.mem.map(|m| m.report()),
                fast_age,
                Suspend { count: st.suspends, last_resume: st.last_resume, pending: false },
                pressure,
                vm,
                disks,
                cgroups,
            )
        };
        let (filesystems, temperatures, services, smart, clock, kernel, slow_age, slow_duration_ms) = {
            let st = lock(&self.slow);
            (
                st.fs.clone(),
                st.temps.clone(),
                st.services.clone(),
                st.smart
                    .clone()
                    .map(|r| smart::SmartReport { age: Some(round((wall() - r.updated).max(0.0), 0)), ..r }),
                st.clock,
                st.kernel,
                st.updated_mono.map(|t| round(now - t, 1)),
                st.duration_ms,
            )
        };
        let (processes, process_age, process_duration_ms) = {
            let p = lock(&self.procs);
            (p.updated_mono.map(|_| p.summary(self.top)), p.updated_mono.map(|t| round(now - t, 1)), p.duration_ms)
        };
        let (gpus, gpu_age, gpu_error, gpu_live) = {
            let of = |g: &GpuState| (g.gpus.clone(), g.updated_mono.map(|t| round(now - t, 1)), g.error.clone());
            let watched = if live { lock(&self.gpu_live).as_ref().map(of) } else { None };
            let is_live = watched.is_some();
            let (gpus, age, error) = watched.unwrap_or_else(|| of(&lock(&self.gpu)));
            (gpus, age, error, is_live)
        };
        let (upses, ups_age, ups_error) = {
            let u = lock(&self.ups);
            (u.upses.clone(), u.updated_mono.map(|t| round(now - t, 1)), u.error.clone())
        };
        let (packages, packages_age) = {
            let p = lock(&self.packages);
            (p.report.clone().map(|r| r.at(wall())), p.updated_mono.map(|t| round(now - t, 1)))
        };
        Metrics {
            api: API_VERSION,
            host_id: self.identity.host_id.clone(),
            agent: self.agent_run(),
            time: round(wall(), 3),
            boot_id: self.identity.boot_id.clone(),
            window: span,
            live,
            cpu,
            cpu_peak,
            load,
            memory,
            filesystems,
            network: net,
            temperatures,
            pressure,
            vm,
            disks,
            cgroups,
            processes,
            services,
            gpus,
            ups: upses,
            smart,
            packages,
            clock,
            kernel,
            uptime: Uptime { boot_time: self.identity.boot_time, seconds: round(boottime(), 0) },
            suspend: Suspend { pending: self.events.suspending(), ..suspend },
            collectors: Collectors {
                fast_age,
                slow_age,
                slow_duration_ms,
                process_age,
                process_duration_ms,
                gpu_age,
                gpu_live,
                gpu_error,
                ups_age,
                ups_error,
                packages_age,
            },
            history: None,
        }
    }

    /// `/v1/history`: the fine-step points newer than `since` (wall time).
    pub fn history(&self, since: f64) -> history::Series {
        lock(&self.fast).history.since(since)
    }

    /// `/v1/processes`: the last scan's table, filtered and sorted.
    pub fn processes(&self, sort: &str, state: Option<char>, limit: usize) -> ProcessList {
        let p = lock(&self.procs);
        let mut v: Vec<procs::Process> =
            p.processes.iter().filter(|r| state.is_none_or(|s| r.state == s)).cloned().collect();
        if sort == "memory" {
            v.sort_by_key(|p| std::cmp::Reverse(p.memory));
        }
        v.truncate(limit);
        ProcessList {
            age: p.updated_mono.map(|t| round(monotonic() - t, 1)),
            cpu_window: p.cpu_window,
            hung: p.hung.clone(),
            processes: v,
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
        let (disks, cgroups) = {
            let st = lock(&self.fast);
            st.ring
                .back()
                .map(|s| {
                    (
                        s.disks.iter().map(|d| d.name.clone()).collect(),
                        s.cgroups
                            .iter()
                            .map(|c| CgroupItem { id: cgroup::id(&c.path), path: c.path.clone() })
                            .collect(),
                    )
                })
                .unwrap_or_default()
        };
        let gpus: Vec<GpuItem> = lock(&self.gpu)
            .gpus
            .iter()
            .map(|g| GpuItem { id: g.id.clone(), vendor: g.vendor, name: g.name.clone() })
            .collect();
        let (filesystems, temperatures, services) = {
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
                st.services.as_ref().map(|r| r.services.iter().map(|s| s.name.clone()).collect()).unwrap_or_default(),
            )
        };
        let mut capabilities = vec![
            "cpu",
            "load",
            "memory",
            "filesystems",
            "network",
            "temperatures",
            "uptime",
            "suspend",
            "events",
            "disks",
            "vm",
            "clock",
            "cgroups",
            "history",
        ];
        if self.psi_status == "ok" {
            capabilities.push("pressure");
        }
        if self.processes_enabled {
            capabilities.push("processes");
        }
        if lock(&self.slow).services.is_some() {
            capabilities.push("services");
        }
        if !gpus.is_empty() {
            capabilities.push("gpu");
        }
        let ups: Vec<UpsItem> = lock(&self.ups)
            .upses
            .iter()
            .map(|u| UpsItem { id: u.id.clone(), name: u.name.clone(), model: u.model.clone() })
            .collect();
        if !ups.is_empty() {
            capabilities.push("ups");
        }
        if lock(&self.packages).report.is_some() {
            capabilities.push("packages");
        }
        if self.prometheus {
            capabilities.push("prometheus");
        }
        Info {
            api: API_VERSION,
            agent_version: env!("CARGO_PKG_VERSION"),
            agent: self.agent_run(),
            identity: self.identity.clone(),
            memory_total,
            cpus: self.ncpu as u32,
            pressure_status: self.psi_status,
            capabilities,
            inventory: Inventory { filesystems, network, temperatures, disks, cgroups, gpus, services, ups },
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
pub struct CgroupItem {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct GpuItem {
    pub id: String,
    pub vendor: &'static str,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct Inventory {
    pub filesystems: Vec<FsItem>,
    pub network: Vec<String>,
    pub temperatures: Vec<TempItem>,
    pub disks: Vec<String>,
    pub cgroups: Vec<CgroupItem>,
    pub gpus: Vec<GpuItem>,
    pub services: Vec<String>,
    pub ups: Vec<UpsItem>,
}

#[derive(Debug, Serialize)]
pub struct UpsItem {
    pub id: String,
    pub name: String,
    pub model: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ProcessList {
    pub age: Option<f64>,
    pub cpu_window: Option<f64>,
    pub hung: Vec<procs::Hung>,
    pub processes: Vec<procs::Process>,
}

#[derive(Debug, Serialize)]
pub struct Info {
    pub api: u32,
    pub agent_version: &'static str,
    pub agent: AgentRun,
    #[serde(flatten)]
    pub identity: Identity,
    pub memory_total: Option<u64>,
    pub cpus: u32,
    /// `ok`, `disabled` (booted with psi=0) or `unavailable` (no PSI in
    /// this kernel, or `CONFIG_PSI_DEFAULT_DISABLED` without `psi=1`).
    pub pressure_status: &'static str,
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
            psi: Some(psi::Psi { io: psi::Stall { some: mono as u64 * 100_000, full: 0 }, ..Default::default() }),
            vm: None,
            disks: vec![disk::DiskCounters { name: "sda".into(), io_ticks: mono as u64 * 500, ..Default::default() }],
            cgroups: Vec::new(),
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
        // 0.1 s of io stall per second; 500 ms of 1000 busy.
        assert_eq!(m.pressure.unwrap().io.some, 10.0);
        assert_eq!(m.disks[0].busy_percent, Some(50.0));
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

    #[test]
    fn live_samples_change_nothing_else() {
        // Two agents see the same load; somebody watches one of them live.
        let (quiet, watched) = (Shared::new(ident(), 5.0), Shared::new(ident(), 5.0));
        for i in 0..=300u64 {
            let t = i as f64;
            // Uneven load, so a wrong base sample would show.
            let s = || sample(t, t, i * i, i * 100, i * i * 10);
            if i % 5 == 0 {
                record(&quiet, s(), None, None);
            }
            store(&watched, s(), None, None, i % 5 == 0);
        }
        let json = |sh: &Shared, w: f64| {
            let m = sh.metrics(w);
            serde_json::to_value((m.window, m.cpu, m.cpu_peak, m.network, m.pressure, m.disks)).unwrap()
        };
        for w in [5.0, 60.0, 900.0] {
            assert_eq!(json(&quiet, w), json(&watched, w), "window {w}");
        }
        assert_eq!(lock(&quiet.fast).ring.len(), lock(&watched.fast).ring.len());
        assert_eq!(quiet.history(0.0).t, watched.history(0.0).t);
        assert_eq!(quiet.history(0.0).cpu, watched.history(0.0).cpu);
        // Live: the last second only, (300² - 299²) × 10 bytes of it.
        let m = watched.readings(LIVE_STEP, true);
        assert!(m.live);
        assert_eq!(m.window, Some(1.0));
        assert_eq!(m.network[0].rx_bytes_per_s, Some(5990.0));
        assert!(m.cpu_peak.is_none());
        assert_eq!(lock(&watched.fast).live.len(), LIVE_KEEP);
    }

    #[test]
    fn suspend_noticed_by_a_live_sample() {
        let sh = Shared::new(ident(), 5.0);
        record(&sh, sample(0.0, 0.0, 0, 0, 0), None, None);
        record(&sh, sample(5.0, 5.0, 50, 450, 100), None, None);
        store(&sh, sample(6.0, 6.0, 60, 540, 100), None, None, false);
        let t = store(&sh, sample(7.0, 3607.0, 70, 630, 200), None, None, false);
        assert_eq!(t, Tick::Resumed(3600.0));
        assert!(sh.readings(LIVE_STEP, true).cpu.is_none(), "no live rate across a suspend");
        let m = sh.metrics(30.0);
        assert!(m.cpu.is_none());
        assert_eq!(m.network.len(), 1, "the interfaces are still there");
        assert_eq!(m.suspend.count, 1);
    }

    #[test]
    fn live_ticks_line_up_with_the_ring() {
        let now = Instant::now();
        let due = |left: f64| {
            let d = live_due(now, now + Duration::from_secs_f64(left)) - now;
            (d.as_secs_f64() * 1000.0).round() / 1000.0
        };
        assert_eq!(due(5.0), 1.0);
        assert_eq!(due(4.3), 1.3); // 0.3 would crowd the sample just taken
        assert_eq!(due(3.7), 0.7);
        assert_eq!(due(1.0), 1.0);
        assert_eq!(due(0.2), 0.2); // the ring's own sample is never moved
        assert_eq!(due(0.0), 0.0);
    }

    #[test]
    fn a_live_client_speeds_up_the_sampler() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let cfg = Arc::new(Config { sample_interval: 30.0, ..Default::default() });
        let sh = Arc::new(Shared::new(ident(), cfg.sample_interval));
        let t = {
            let (sh, cfg) = (sh.clone(), cfg.clone());
            std::thread::spawn(move || fast_loop(sh, Root::new("/"), cfg, &STOP))
        };
        while lock(&sh.fast).taken == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Mid-way to a sample 30 s off, the first request gets one at once.
        let t0 = Instant::now();
        sh.metrics_live();
        assert!(t0.elapsed() < Duration::from_millis(500), "{:?}", t0.elapsed());
        // Each one after that waits for a new sample, about a step later.
        sh.metrics_live();
        let taken = lock(&sh.fast).taken;
        let t0 = Instant::now();
        let m = sh.metrics_live();
        assert_eq!(lock(&sh.fast).taken, taken + 1);
        let e = t0.elapsed().as_secs_f64();
        assert!((0.7..1.8).contains(&e), "{e}");
        assert!((0.7..1.8).contains(&m.window.unwrap()), "{:?}", m.window);
        assert_eq!(lock(&sh.fast).ring.len(), 1, "live samples stay out of the ring");
        STOP.store(true, Ordering::Relaxed);
        t.join().unwrap(); // still live, so it wakes within a step
    }

    #[test]
    fn live_gpu_readings_are_apart_from_the_regular_ones() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let dir = std::env::temp_dir().join(format!("hv-gpu-live-{}", std::process::id()));
        let dev = dir.join("sys/class/drm/card0/device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("vendor"), "0x1002").unwrap();
        let busy = |v: &str| std::fs::write(dev.join("gpu_busy_percent"), v).unwrap();
        let util = |m: &Metrics| (m.gpus.first().and_then(|g| g.utilization), m.collectors.gpu_live);
        busy("7");
        let sh = Arc::new(Shared::new(ident(), 30.0));
        let c = gpu::GpuCollector::new(Root::new(&dir), None, i915::Counters::default());
        let t = {
            let sh = sh.clone();
            std::thread::spawn(move || gpu_loop(sh, c, 3600.0, &STOP))
        };
        let until = |what: &str, f: &dyn Fn() -> bool| {
            let t0 = Instant::now();
            while !f() {
                assert!(t0.elapsed() < Duration::from_secs(5), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until("first regular reading", &|| util(&sh.metrics(60.0)).0 == Some(7.0));
        busy("90");
        let live_for = |d| {
            lock(&sh.fast).live_until = Some(Instant::now() + d);
            sh.fast_cv.notify_all();
        };
        live_for(Duration::from_secs(60));
        until("first live reading", &|| util(&sh.readings(LIVE_STEP, true)) == (Some(90.0), true));
        // Each new sample brings a new reading.
        busy("30");
        std::thread::sleep(Duration::from_millis(20));
        store(&sh, sample(1.0, 1.0, 1, 1, 1), None, None, false);
        until("next live reading", &|| util(&sh.readings(LIVE_STEP, true)).0 == Some(30.0));
        // The polls that entities follow saw none of it.
        assert_eq!(util(&sh.metrics(60.0)), (Some(7.0), false));
        // Nobody live any more: their reading goes.
        live_for(Duration::ZERO);
        until("back to the regular one", &|| util(&sh.readings(LIVE_STEP, true)) == (Some(7.0), false));
        STOP.store(true, Ordering::Relaxed);
        drop(t); // asleep until its next regular reading
        std::fs::remove_dir_all(&dir).unwrap();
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
        let mut c = FastCollector::new(root.clone(), &cfg);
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
        let mut pc = procs::ProcessCollector::new(root.clone(), cfg.processes.clone());
        pc.scan();
        let t = std::time::Instant::now();
        for _ in 0..10 {
            std::hint::black_box(pc.scan());
        }
        println!("process scan: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / 10.0);
        for f in ["/proc/stat", "/proc/net/dev", "/proc/meminfo", "/proc/loadavg", "/proc/diskstats", "/proc/vmstat"] {
            let t = std::time::Instant::now();
            for _ in 0..n {
                root.read_into(f, &mut buf).unwrap();
            }
            println!("{f}: {:.1} us", t.elapsed().as_secs_f64() * 1e6 / n as f64);
        }
    }
}
