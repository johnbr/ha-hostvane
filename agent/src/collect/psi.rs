//! Pressure stall information: `/proc/pressure/{cpu,memory,io}` and the
//! same files in each cgroup (`cpu.pressure`, ...).
//!
//! The kernel's `avg10`/`avg60` are fixed windows; the cumulative `total`
//! (microseconds stalled) is kept in the ring instead, so a request gets the
//! share of its own window that was spent stalled.

use serde::Serialize;

use crate::util::{Root, round};

/// Cumulative microseconds some / all non-idle tasks were stalled.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stall {
    pub some: u64,
    pub full: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Psi {
    pub cpu: Stall,
    pub memory: Stall,
    pub io: Stall,
}

pub fn parse(text: &str) -> Option<Stall> {
    let mut out = Stall::default();
    let mut seen = false;
    for line in text.lines() {
        let (kind, rest) = line.split_once(' ')?;
        let total = rest.split_ascii_whitespace().find_map(|f| f.strip_prefix("total="))?.parse().ok()?;
        match kind {
            "some" => {
                out.some = total;
                seen = true;
            }
            "full" => out.full = total,
            _ => {}
        }
    }
    seen.then_some(out)
}

/// Read the three resources from `dir`. System-wide files are named `cpu`,
/// cgroup ones `cpu.pressure`: pass `suffix` accordingly.
pub fn read(root: &Root, dir: &str, suffix: &str, buf: &mut String) -> Option<Psi> {
    let mut one = |res: &str| root.read_into(&format!("{dir}/{res}{suffix}"), buf).ok().and_then(|_| parse(buf));
    Some(Psi { cpu: one("cpu")?, memory: one("memory")?, io: one("io")? })
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct StallPct {
    /// Percent of the window in which at least one task was stalled.
    pub some: f64,
    /// Percent in which every non-idle task was stalled at once.
    pub full: f64,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Pressure {
    pub cpu: StallPct,
    pub memory: StallPct,
    pub io: StallPct,
}

pub fn rates(a: &Psi, b: &Psi, dt: f64) -> Option<Pressure> {
    if dt <= 0.0 {
        return None;
    }
    let pct = |x: u64, y: u64| round((y.saturating_sub(x) as f64 / (dt * 1e6) * 100.0).clamp(0.0, 100.0), 2);
    let s = |x: &Stall, y: &Stall| StallPct { some: pct(x.some, y.some), full: pct(x.full, y.full) };
    Some(Pressure { cpu: s(&a.cpu, &b.cpu), memory: s(&a.memory, &b.memory), io: s(&a.io, &b.io) })
}

/// `ok`, or why there is no pressure data. Most distribution kernels are
/// built with `CONFIG_PSI` but some (Gentoo's defaults, for one) also set
/// `CONFIG_PSI_DEFAULT_DISABLED`, which needs `psi=1` on the kernel
/// command line; the files are then absent, as on a kernel without PSI.
pub fn status(root: &Root) -> &'static str {
    if root.path("/proc/pressure/cpu").exists() {
        return "ok";
    }
    match root.read("/proc/cmdline") {
        Ok(c) if c.split_ascii_whitespace().any(|a| a == "psi=0") => "disabled",
        _ => "unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CPU: &str = "some avg10=1.50 avg60=0.80 avg300=0.40 total=123456789\n\
full avg10=0.00 avg60=0.00 avg300=0.00 total=1000\n";

    #[test]
    fn parses_totals() {
        assert_eq!(parse(CPU), Some(Stall { some: 123456789, full: 1000 }));
        // Kernels before 5.13 have no `full` line for cpu.
        assert_eq!(parse("some avg10=0.00 avg60=0.00 avg300=0.00 total=5\n"), Some(Stall { some: 5, full: 0 }));
        assert_eq!(parse(""), None);
    }

    #[test]
    fn window_share() {
        let a = Psi { io: Stall { some: 0, full: 0 }, ..Default::default() };
        // 3 s of 30 stalled on io, 0.3 s fully.
        let b = Psi { io: Stall { some: 3_000_000, full: 300_000 }, ..Default::default() };
        let p = rates(&a, &b, 30.0).unwrap();
        assert_eq!(p.io.some, 10.0);
        assert_eq!(p.io.full, 1.0);
        assert_eq!(p.cpu.some, 0.0);
    }
}
