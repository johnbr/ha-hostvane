//! `/proc/meminfo` and `/proc/loadavg`.

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemInfo {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

/// Values in `/proc/meminfo` are kB; returned in bytes.
pub fn parse_meminfo(text: &str) -> Option<MemInfo> {
    let mut m = MemInfo::default();
    let mut have_avail = false;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else { continue };
        let kb: u64 = rest.split_ascii_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let b = kb * 1024;
        match key {
            "MemTotal" => m.total = b,
            "MemFree" => m.free = b,
            "MemAvailable" => {
                m.available = b;
                have_avail = true;
            }
            "SwapTotal" => m.swap_total = b,
            "SwapFree" => m.swap_free = b,
            _ => {}
        }
    }
    if !have_avail {
        // Pre-3.14 kernels: the free figure is the only honest floor.
        m.available = m.free;
    }
    (m.total > 0).then_some(m)
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct MemReport {
    pub total: u64,
    pub available: u64,
    pub used: u64,
    pub used_percent: f64,
    pub swap_total: u64,
    pub swap_used: u64,
    /// `null` when the host has no swap.
    pub swap_used_percent: Option<f64>,
}

impl MemInfo {
    /// "Used" is total − available, as `free` and psutil report it.
    pub fn report(&self) -> MemReport {
        let used = self.total.saturating_sub(self.available);
        let swap_used = self.swap_total.saturating_sub(self.swap_free);
        MemReport {
            total: self.total,
            available: self.available,
            used,
            used_percent: crate::util::round(used as f64 * 100.0 / self.total as f64, 1),
            swap_total: self.swap_total,
            swap_used,
            swap_used_percent: (self.swap_total > 0)
                .then(|| crate::util::round(swap_used as f64 * 100.0 / self.swap_total as f64, 1)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct LoadAvg {
    #[serde(rename = "1m")]
    pub m1: f64,
    #[serde(rename = "5m")]
    pub m5: f64,
    #[serde(rename = "15m")]
    pub m15: f64,
}

pub fn parse_loadavg(text: &str) -> Option<LoadAvg> {
    let mut it = text.split_ascii_whitespace().map(|f| f.parse::<f64>());
    Some(LoadAvg { m1: it.next()?.ok()?, m5: it.next()?.ok()?, m15: it.next()?.ok()? })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMINFO: &str = "MemTotal:       32603244 kB\n\
MemFree:         6739320 kB\n\
MemAvailable:   19000000 kB\n\
Buffers:          100000 kB\n\
SwapTotal:      20971516 kB\n\
SwapFree:       15728637 kB\n";

    #[test]
    fn meminfo_report() {
        let m = parse_meminfo(MEMINFO).unwrap();
        assert_eq!(m.total, 32603244 * 1024);
        let r = m.report();
        assert_eq!(r.used, (32603244 - 19000000) * 1024);
        assert_eq!(r.used_percent, 41.7);
        assert_eq!(r.swap_used_percent, Some(25.0));
    }

    #[test]
    fn no_swap_is_null() {
        let m = parse_meminfo("MemTotal: 1000 kB\nMemAvailable: 500 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n").unwrap();
        assert_eq!(m.report().swap_used_percent, None);
    }

    #[test]
    fn loadavg() {
        let l = parse_loadavg("0.52 0.61 0.70 2/555 12345\n").unwrap();
        assert_eq!(l, LoadAvg { m1: 0.52, m5: 0.61, m15: 0.70 });
        assert!(parse_loadavg("garbage").is_none());
    }
}
