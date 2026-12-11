//! `/proc/vmstat`: swap traffic, major faults and the OOM killer.

use serde::Serialize;

use crate::util::round;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VmStat {
    pub pswpin: u64,
    pub pswpout: u64,
    pub pgmajfault: u64,
    pub oom_kill: u64,
}

pub fn parse(text: &str) -> Option<VmStat> {
    let mut v = VmStat::default();
    let mut seen = false;
    for line in text.lines() {
        let Some((k, n)) = line.split_once(' ') else { continue };
        let slot = match k {
            "pswpin" => &mut v.pswpin,
            "pswpout" => &mut v.pswpout,
            "pgmajfault" => &mut v.pgmajfault,
            "oom_kill" => &mut v.oom_kill,
            _ => continue,
        };
        *slot = n.trim().parse().unwrap_or(0);
        seen = true;
    }
    seen.then_some(v)
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct VmReport {
    /// Swapped in / out, bytes per second over the window.
    pub swap_in_bytes_per_s: Option<f64>,
    pub swap_out_bytes_per_s: Option<f64>,
    pub major_faults_per_s: Option<f64>,
    /// Processes killed by the OOM killer since boot.
    pub oom_kills: u64,
}

pub fn report(a: Option<&VmStat>, b: &VmStat, dt: f64, page: u64) -> VmReport {
    let r = |x: u64, y: u64, scale: u64| (dt > 0.0 && y >= x).then(|| round((y - x) as f64 * scale as f64 / dt, 1));
    VmReport {
        swap_in_bytes_per_s: a.and_then(|a| r(a.pswpin, b.pswpin, page)),
        swap_out_bytes_per_s: a.and_then(|a| r(a.pswpout, b.pswpout, page)),
        major_faults_per_s: a.and_then(|a| r(a.pgmajfault, b.pgmajfault, 1)),
        oom_kills: b.oom_kill,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_rates() {
        let a = parse("nr_free_pages 1\npswpin 10\npswpout 20\npgmajfault 100\noom_kill 2\n").unwrap();
        assert_eq!(a, VmStat { pswpin: 10, pswpout: 20, pgmajfault: 100, oom_kill: 2 });
        let b = VmStat { pswpin: 40, pswpout: 20, pgmajfault: 160, oom_kill: 3 };
        let r = report(Some(&a), &b, 30.0, 4096);
        assert_eq!(r.swap_in_bytes_per_s, Some(4096.0));
        assert_eq!(r.swap_out_bytes_per_s, Some(0.0));
        assert_eq!(r.major_faults_per_s, Some(2.0));
        assert_eq!(r.oom_kills, 3);
        assert_eq!(report(None, &b, 30.0, 4096).swap_in_bytes_per_s, None);
    }
}
