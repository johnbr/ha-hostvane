//! Intel graphics: how busy each engine is, from the i915 driver's perf
//! counters, as `intel_gpu_top` reads them.
//!
//! Nothing an ordinary user can read says this. The idle time in sysfs
//! (`rc6_residency_ms`) stands still while the GPU is powered down, so a GPU
//! nobody uses looks fully busy; and asking for it wakes the GPU. Reading
//! these counters doesn't.
//!
//! There is no power reading: the processor's meter for its graphics
//! (RAPL's `energy-gpu`) says 2 W on an N100 whose GPU is powered down, and
//! 0.5 W while it plays a video.
//!
//! Opening the counters needs CAP_PERFMON, reading them doesn't. So the agent
//! opens them as it starts and then gives the capability up for good, before
//! it listens on the network (`caps::drop_all`).

use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;

use super::gpu::{Engine, Gpu};
use crate::util::{Root, monotonic, round};

const PMUS: &str = "/sys/bus/event_source/devices";
/// The capability opening the counters takes, as `setcap` spells it.
pub const CAPABILITY: &str = "cap_perfmon";

/// `struct perf_event_attr` as first published (PERF_ATTR_SIZE_VER0): a
/// counter needs nothing newer, and any kernel accepts it.
#[repr(C)]
#[derive(Default)]
struct PerfAttr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

/// Open the counter `config` of the PMU `kind`, for all processes. Such a PMU
/// counts for the device; `cpu` is just the CPU the kernel reads it on.
fn open_counter(kind: u32, config: u64, cpu: i32) -> std::io::Result<File> {
    const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 8;
    let attr = PerfAttr { kind, size: size_of::<PerfAttr>() as u32, config, ..Default::default() };
    // SAFETY: `attr` is a valid perf_event_attr of the size it states, which
    // the kernel only reads; the descriptor returned is ours alone.
    unsafe {
        let fd = libc::syscall(libc::SYS_perf_event_open, &attr, -1 as libc::pid_t, cpu, -1, PERF_FLAG_FD_CLOEXEC);
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(File::from_raw_fd(fd as i32)) }
    }
}

fn read_counter(mut f: &File) -> Option<u64> {
    let mut b = [0u8; 8];
    f.read_exact(&mut b).ok()?;
    Some(u64::from_ne_bytes(b))
}

/// `config=0x1000`.
fn parse_config(s: &str) -> Option<u64> {
    let v = s.trim().split_once('=')?.1;
    u64::from_str_radix(v.strip_prefix("0x")?, 16).ok()
}

/// Engine classes in the order to list them, by the driver's prefix.
const CLASSES: &[(&str, &str)] =
    &[("rcs", "3D"), ("ccs", "Compute"), ("vcs", "Video"), ("vecs", "Video enhance"), ("bcs", "Copy")];

/// Name the engines among a PMU's events: `vcs0-busy` is "Video", numbered
/// only where the GPU has several.
fn engines(events: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (prefix, label) in CLASSES {
        let mut of_class: Vec<(u32, &String)> = events
            .iter()
            .filter_map(|e| Some((e.strip_suffix("-busy")?.strip_prefix(prefix)?.parse().ok()?, e)))
            .collect();
        of_class.sort();
        let many = of_class.len() > 1;
        for (n, event) in of_class {
            out.push((event.clone(), if many { format!("{label} {n}") } else { label.to_string() }));
        }
    }
    out
}

/// The i915 PMUs: `i915` is the integrated GPU, `i915_0000_03_00.0` a card.
fn pmus(root: &Root) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root.path(PMUS))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n == "i915" || n.starts_with("i915_"))
        .collect();
    v.sort();
    v
}

/// Whether this host has a GPU that only `CAPABILITY` lets the agent read.
pub fn present(root: &Root) -> bool {
    !pmus(root).is_empty()
}

/// A GPU's engines, by name.
type Device = Vec<(String, File)>;
/// Nanoseconds each of a GPU's engines has been busy.
type Busy = Vec<Option<u64>>;

/// The counters' values at one moment.
#[derive(Debug, Clone)]
pub struct Sample {
    at: f64,
    devices: Vec<Busy>,
}

/// The open counters of every Intel GPU here.
#[derive(Default)]
pub struct Counters {
    devices: Vec<Device>,
    pub error: Option<String>,
}

impl Counters {
    /// Open them, while the process still may.
    pub fn open(root: &Root) -> Self {
        let mut out = Counters::default();
        // The kernel's counters are this machine's, whatever `root` says.
        if !root.is_slash() {
            return out;
        }
        for pmu in pmus(root) {
            match open_device(root, &pmu) {
                Ok(d) => out.devices.push(d),
                Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
                    out.error = Some(
                        "an Intel GPU is present, but reading it takes CAP_PERFMON: see \"GPUs\" in the README".into(),
                    );
                }
                Err(e) => out.error = Some(format!("{pmu} counters: {e}")),
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    pub fn sample(&self) -> Sample {
        let read = |d: &Device| d.iter().map(|(_, f)| read_counter(f)).collect();
        Sample { at: monotonic(), devices: self.devices.iter().map(read).collect() }
    }

    /// What the GPUs did from `a` to `b`.
    pub fn between(&self, a: &Sample, b: &Sample) -> Vec<Gpu> {
        self.devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let names = d.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>();
                Some(report(i, &names, b.at - a.at, a.devices.get(i)?, b.devices.get(i)?))
            })
            .collect()
    }
}

fn open_device(root: &Root, pmu: &str) -> std::io::Result<Device> {
    let dir = format!("{PMUS}/{pmu}");
    let missing = |what: &str| std::io::Error::new(std::io::ErrorKind::NotFound, format!("no {what}"));
    let int =
        |f: &str| root.read_trim(&format!("{dir}/{f}")).and_then(|s| s.split([',', '-']).next()?.parse::<u32>().ok());
    let kind = int("type").ok_or_else(|| missing("type"))?;
    let cpu = int("cpumask").unwrap_or(0) as i32;
    let events: Vec<String> = std::fs::read_dir(root.path(&format!("{dir}/events")))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    let mut open = Vec::new();
    for (event, name) in engines(&events) {
        let Some(config) = root.read_trim(&format!("{dir}/events/{event}")).and_then(|s| parse_config(&s)) else {
            continue;
        };
        open.push((name, open_counter(kind, config, cpu)?));
    }
    if open.is_empty() {
        return Err(missing("engines"));
    }
    Ok(open)
}

/// One GPU's reading. Its utilization is that of its busiest engine: a GPU
/// flat out decoding video is busy, however idle its 3D side.
fn report(index: usize, names: &[&str], dt: f64, a: &Busy, b: &Busy) -> Gpu {
    let busy = |i: usize| {
        let (x, y) = (a.get(i).copied()??, b.get(i).copied()??);
        (dt > 0.0).then(|| round((y.saturating_sub(x) as f64 / 1e7 / dt).min(100.0), 1))
    };
    let engines: Vec<Engine> =
        names.iter().enumerate().map(|(i, n)| Engine { name: n.to_string(), utilization: busy(i) }).collect();
    Gpu {
        // Not the DRM card's number, which can change from boot to boot.
        id: format!("intel{index}"),
        vendor: "intel",
        name: if index == 0 { "Intel GPU".into() } else { format!("Intel GPU {}", index + 1) },
        utilization: engines.iter().filter_map(|e| e.utilization).reduce(f64::max),
        engines,
        memory_used: None,
        memory_total: None,
        memory_percent: None,
        temperature: None,
        power: None,
        fan: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_engines() {
        let ev = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let names = |v: &[&str]| engines(&ev(v)).into_iter().map(|(_, n)| n).collect::<Vec<_>>();
        // As an N100's driver lists them, with the events that aren't engines.
        let n100 = [
            "actual-frequency",
            "bcs0-busy",
            "bcs0-sema",
            "bcs0-wait",
            "interrupts",
            "rc6-residency",
            "rcs0-busy",
            "rcs0-busy.unit",
            "software-gt-awake-time",
            "vcs0-busy",
            "vecs0-busy",
        ];
        assert_eq!(names(&n100), ["3D", "Video", "Video enhance", "Copy"]);
        assert_eq!(names(&["vcs1-busy", "ccs0-busy", "vcs0-busy"]), ["Compute", "Video 0", "Video 1"]);
        assert!(names(&["interrupts"]).is_empty());
        assert_eq!(parse_config("config=0x1000\n"), Some(0x1000));
        assert_eq!(parse_config("config=1"), None);
    }

    #[test]
    fn reports_the_busiest_engine() {
        // Two seconds: 3D busy for 0.1 of them, video for 1.5.
        let a = vec![Some(1_000), Some(5_000_000_000), Some(7)];
        let b = vec![Some(100_001_000), Some(6_500_000_000), None];
        let g = report(0, &["3D", "Video", "Copy"], 2.0, &a, &b);
        assert_eq!((g.id.as_str(), g.name.as_str(), g.utilization), ("intel0", "Intel GPU", Some(75.0)));
        assert_eq!(g.engines.iter().map(|e| e.utilization).collect::<Vec<_>>(), [Some(5.0), Some(75.0), None]);
        // A counter ahead of our clock is full, not over; one that restarted
        // is idle.
        let one = |dt, a, b| report(1, &["3D"], dt, &vec![a], &vec![b]);
        let g = one(1.0, Some(0), Some(1_004_000_000));
        assert_eq!((g.id.as_str(), g.name.as_str(), g.utilization), ("intel1", "Intel GPU 2", Some(100.0)));
        assert_eq!(one(1.0, Some(9), Some(1)).utilization, Some(0.0));
        // Nothing readable, or no time between: unknown, not idle.
        assert_eq!(one(1.0, None, Some(1)).utilization, None);
        assert_eq!(one(0.0, Some(1), Some(1)).utilization, None);
    }

    #[test]
    fn finds_the_gpus() {
        let dir = std::env::temp_dir().join(format!("hv-i915-{}", std::process::id()));
        let root = Root::new(&dir);
        assert!(!present(&root));
        for d in ["i915", "i915_0000_03_00.0", "cpu", "power"] {
            std::fs::create_dir_all(dir.join(format!("sys/bus/event_source/devices/{d}"))).unwrap();
        }
        assert_eq!(pmus(&root), ["i915", "i915_0000_03_00.0"]);
        assert!(present(&root));
        // Another root's PMU numbers mean nothing to this kernel.
        let c = Counters::open(&root);
        assert!(c.is_empty() && c.error.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
