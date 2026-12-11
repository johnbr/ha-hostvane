//! `/proc/stat`: aggregate CPU time counters and the boot time.

use serde::Serialize;

/// Jiffy counters from the aggregate `cpu` line. `guest`/`guest_nice` are
/// left out: the kernel already counts them inside `user`/`nice`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CpuTicks {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Stat {
    pub cpu: CpuTicks,
    /// Boot time, unix seconds (`btime`).
    pub btime: Option<u64>,
}

pub fn parse_stat(text: &str) -> Option<Stat> {
    let mut out = Stat::default();
    let mut seen_cpu = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("cpu ") {
            let v: Vec<u64> = rest.split_ascii_whitespace().map(|f| f.parse().unwrap_or(0)).collect();
            let g = |i: usize| v.get(i).copied().unwrap_or(0);
            out.cpu = CpuTicks {
                user: g(0),
                nice: g(1),
                system: g(2),
                idle: g(3),
                iowait: g(4),
                irq: g(5),
                softirq: g(6),
                steal: g(7),
            };
            seen_cpu = v.len() >= 4;
        } else if let Some(rest) = line.strip_prefix("btime ") {
            out.btime = rest.trim().parse().ok();
        }
    }
    seen_cpu.then_some(out)
}

/// Percentages of CPU time over an interval.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct CpuUsage {
    /// Busy time: everything except idle and iowait.
    pub usage: f64,
    pub user: f64,
    pub system: f64,
    pub iowait: f64,
    pub steal: f64,
}

/// `old` → `new`. Each field is differenced with saturation: the kernel's
/// iowait counter is documented as able to go backwards.
pub fn usage(old: &CpuTicks, new: &CpuTicks) -> Option<CpuUsage> {
    let d = |a: u64, b: u64| b.saturating_sub(a) as f64;
    let user = d(old.user, new.user) + d(old.nice, new.nice);
    let system = d(old.system, new.system) + d(old.irq, new.irq) + d(old.softirq, new.softirq);
    let idle = d(old.idle, new.idle);
    let iowait = d(old.iowait, new.iowait);
    let steal = d(old.steal, new.steal);
    let total = user + system + idle + iowait + steal;
    if total <= 0.0 {
        return None;
    }
    let pct = |x: f64| crate::util::round(x * 100.0 / total, 1);
    Some(CpuUsage {
        usage: pct(user + system + steal),
        user: pct(user),
        system: pct(system),
        iowait: pct(iowait),
        steal: pct(steal),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "cpu  10132153 290696 3084719 46828483 16683 0 25195 0 175628 0\n\
cpu0 1393280 32966 572056 13343292 6130 0 17875 0 23933 0\n\
intr 1462898 0 0\n\
ctxt 4113024\n\
btime 1765150000\n\
processes 26442\n";

    #[test]
    fn parses_aggregate_line_and_btime() {
        let s = parse_stat(STAT).unwrap();
        assert_eq!(s.cpu.user, 10132153);
        assert_eq!(s.cpu.idle, 46828483);
        assert_eq!(s.cpu.softirq, 25195);
        assert_eq!(s.btime, Some(1765150000));
    }

    #[test]
    fn usage_excludes_iowait_from_busy() {
        let a = CpuTicks { user: 100, idle: 800, iowait: 100, ..Default::default() };
        let b = CpuTicks { user: 200, idle: 1500, iowait: 300, ..Default::default() };
        let u = usage(&a, &b).unwrap();
        // 100 user + 700 idle + 200 iowait = 1000 jiffies
        assert_eq!(u.usage, 10.0);
        assert_eq!(u.iowait, 20.0);
    }

    #[test]
    fn backwards_iowait_saturates() {
        let a = CpuTicks { user: 100, idle: 800, iowait: 500, ..Default::default() };
        let b = CpuTicks { user: 150, idle: 850, iowait: 490, ..Default::default() };
        let u = usage(&a, &b).unwrap();
        assert_eq!(u.iowait, 0.0);
        assert_eq!(u.usage, 50.0);
    }

    #[test]
    fn no_time_no_usage() {
        let a = CpuTicks::default();
        assert!(usage(&a, &a).is_none());
    }
}
