//! `/proc/diskstats`: busy time and throughput per whole block device.

use serde::Serialize;

use crate::config::DiskConfig;
use crate::util::{Root, any_glob, round};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskCounters {
    pub name: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Milliseconds the device had I/O in flight.
    pub io_ticks: u64,
}

pub fn parse(text: &str) -> Vec<DiskCounters> {
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_ascii_whitespace().collect();
        if f.len() < 14 {
            continue;
        }
        let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
        // Sectors are always 512 bytes here, whatever the device's own size.
        out.push(DiskCounters {
            name: f[2].to_string(),
            read_bytes: n(5) * 512,
            write_bytes: n(9) * 512,
            io_ticks: n(12),
        });
    }
    out
}

/// Whole devices only (they have a `/sys/block` entry; partitions don't),
/// which includes md and dm devices. `exclude` drops loop, ram, zram and
/// optical drives by default.
pub fn wanted(root: &Root, cfg: &DiskConfig, name: &str) -> bool {
    if any_glob(&cfg.exclude, name) {
        return false;
    }
    if !cfg.include.is_empty() && !any_glob(&cfg.include, name) {
        return false;
    }
    root.path(&format!("/sys/block/{}", name.replace('/', "!"))).exists()
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct DiskRate {
    pub name: String,
    /// Share of the window with I/O in flight; 100 means saturated for a
    /// single-queue device.
    pub busy_percent: Option<f64>,
    pub read_bytes_per_s: Option<f64>,
    pub write_bytes_per_s: Option<f64>,
}

pub fn rate(a: Option<&DiskCounters>, b: &DiskCounters, dt: f64) -> DiskRate {
    let r = |x: u64, y: u64| (dt > 0.0 && y >= x).then(|| round((y - x) as f64 / dt, 1));
    DiskRate {
        name: b.name.clone(),
        busy_percent: a.and_then(|a| {
            (dt > 0.0 && b.io_ticks >= a.io_ticks)
                .then(|| round(((b.io_ticks - a.io_ticks) as f64 / (dt * 10.0)).min(100.0), 1))
        }),
        read_bytes_per_s: a.and_then(|a| r(a.read_bytes, b.read_bytes)),
        write_bytes_per_s: a.and_then(|a| r(a.write_bytes, b.write_bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATS: &str = "   9       0 md0 7192396 0 1549377450 26683768 1998957 0 485060416 21474588 0 6174352 48158356 0 0 0 0 0 0\n\
 259       0 nvme0n1 100 0 2000 50 10 0 4000 30 0 70 80 0 0 0 0 0 0\n\
 259       1 nvme0n1p1 1 0 8 0 0 0 0 0 0 1 1 0 0 0 0\n";

    #[test]
    fn parses() {
        let d = parse(STATS);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].name, "md0");
        assert_eq!(d[0].read_bytes, 1549377450 * 512);
        assert_eq!(d[0].io_ticks, 6174352);
        assert_eq!(d[1].write_bytes, 4000 * 512);
    }

    #[test]
    fn busy_and_throughput() {
        let a = DiskCounters { name: "sda".into(), read_bytes: 0, write_bytes: 0, io_ticks: 1000 };
        let b = DiskCounters { name: "sda".into(), read_bytes: 3_000_000, write_bytes: 0, io_ticks: 16000 };
        let r = rate(Some(&a), &b, 30.0);
        assert_eq!(r.busy_percent, Some(50.0));
        assert_eq!(r.read_bytes_per_s, Some(100000.0));
        assert_eq!(rate(None, &b, 30.0).busy_percent, None);
    }

    #[test]
    fn selection() {
        let root = Root::new("/nonexistent");
        let cfg = DiskConfig::default();
        assert!(!wanted(&root, &cfg, "loop0"));
        assert!(!wanted(&root, &cfg, "sda"), "no /sys/block entry");
    }
}
