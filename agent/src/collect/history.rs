//! A day of the headline readings at a fine step, for charts.
//!
//! HA polls once a minute and records one average per poll; this keeps the
//! readings in between (CPU, iowait, memory, each network interface) every
//! `step` seconds, so a chart can show what a one-minute average flattens.
//! The points are derived from the fast ring as it fills; nothing here reads
//! the system. A day at a 10-s step is 8,640 points: about 25 bytes each plus
//! 8 per interface.

use std::collections::VecDeque;

use serde::Serialize;

use super::{FastSample, cpu, mem};

/// Seconds between points (raised to the sampling interval if that is longer).
pub const STEP: f64 = 10.0;
/// How long points are kept, seconds.
pub const KEEP: f64 = 86_400.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// Wall-clock time of the reading, seconds since the epoch.
    pub t: f64,
    pub cpu: f32,
    pub iowait: f32,
    /// Memory used, percent. NaN if meminfo was unreadable.
    pub mem: f32,
    /// `(rx, tx)` bytes/s per entry of `History::nics`; NaN where unknown.
    pub net: Vec<(f32, f32)>,
}

#[derive(Debug, Default)]
pub struct History {
    pub step: f64,
    pub nics: Vec<String>,
    pub points: VecDeque<Point>,
    /// Monotonic time of the sample the last point ended on.
    last_mono: Option<f64>,
}

impl History {
    pub fn new(sample_interval: f64) -> Self {
        History { step: STEP.max(sample_interval), ..Default::default() }
    }

    fn capacity(&self) -> usize {
        (KEEP / self.step).ceil() as usize
    }

    /// Called after each fast sample is recorded. Adds a point once a full
    /// step has passed since the last one, averaged over that step.
    pub fn observe(&mut self, ring: &VecDeque<FastSample>, mem: Option<&mem::MemInfo>) {
        let Some(newest) = ring.back() else { return };
        if self.last_mono.is_some_and(|m| newest.mono - m < self.step - 0.5) {
            return;
        }
        // The latest sample at least a step older than the newest; a ring
        // emptied by a suspend has none until a step has passed again.
        let target = newest.mono - self.step + 0.5;
        let Some(base) = ring.iter().rev().skip(1).find(|s| s.mono <= target) else { return };
        let dt = newest.mono - base.mono;
        if dt > 2.0 * self.step {
            // A stall in sampling: a point would average over too long.
            self.last_mono = Some(newest.mono);
            return;
        }
        let Some(c) = cpu::usage(&base.cpu, &newest.cpu) else { return };
        let mut net = vec![(f32::NAN, f32::NAN); self.nics.len()];
        for n in &newest.net {
            let Some(o) = base.net.iter().find(|o| o.name == n.name) else { continue };
            let rate = |a: u64, b: u64| if b >= a { ((b - a) as f64 / dt).round() as f32 } else { f32::NAN };
            let i = match self.nics.iter().position(|x| *x == n.name) {
                Some(i) => i,
                None => {
                    self.nics.push(n.name.clone());
                    net.push((f32::NAN, f32::NAN));
                    self.nics.len() - 1
                }
            };
            net[i] = (rate(o.rx_bytes, n.rx_bytes), rate(o.tx_bytes, n.tx_bytes));
        }
        let mem = mem.filter(|m| m.total > 0).map_or(f32::NAN, |m| m.report().used_percent as f32);
        self.points.push_back(Point { t: newest.wall, cpu: c.usage as f32, iowait: c.iowait as f32, mem, net });
        self.last_mono = Some(newest.mono);
        let cap = self.capacity();
        while self.points.len() > cap {
            self.points.pop_front();
        }
    }

    /// Highest CPU point in the last `window` seconds before `now` (wall).
    pub fn cpu_peak(&self, now: f64, window: f64) -> Option<f64> {
        let from = now - window - 0.5;
        self.points
            .iter()
            .rev()
            .skip_while(|p| p.t > now + 0.5)
            .take_while(|p| p.t >= from)
            .map(|p| p.cpu as f64)
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
            .map(|v| crate::util::round(v, 1))
    }

    /// Points newer than `since`, as columns.
    pub fn since(&self, since: f64) -> Series {
        let start = self.points.partition_point(|p| p.t <= since);
        let pts = self.points.range(start..);
        let mut s = Series { step: self.step, ..Default::default() };
        let r1 = |v: f32| if v.is_finite() { Some((v * 10.0).round() / 10.0) } else { None };
        let mut nets: Vec<NetSeries> =
            self.nics.iter().map(|n| NetSeries { name: n.clone(), ..Default::default() }).collect();
        for p in pts {
            s.t.push(crate::util::round(p.t, 1));
            s.cpu.push(r1(p.cpu));
            s.iowait.push(r1(p.iowait));
            s.memory.push(r1(p.mem));
            for (i, n) in nets.iter_mut().enumerate() {
                let (rx, tx) = p.net.get(i).copied().unwrap_or((f32::NAN, f32::NAN));
                n.rx.push(rx.is_finite().then_some(rx));
                n.tx.push(tx.is_finite().then_some(tx));
            }
        }
        s.network = nets;
        s
    }
}

/// Columns of points: `t[i]` goes with `cpu[i]`, `memory[i]`, and so on.
/// `null` where a reading was missing.
#[derive(Debug, Default, Serialize)]
pub struct Series {
    pub step: f64,
    pub t: Vec<f64>,
    pub cpu: Vec<Option<f32>>,
    pub iowait: Vec<Option<f32>>,
    pub memory: Vec<Option<f32>>,
    pub network: Vec<NetSeries>,
}

#[derive(Debug, Default, Serialize)]
pub struct NetSeries {
    pub name: String,
    /// Bytes per second.
    pub rx: Vec<Option<f32>>,
    pub tx: Vec<Option<f32>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::net::NetCounters;

    fn s(mono: f64, busy: u64, idle: u64, rx: u64) -> FastSample {
        FastSample {
            mono,
            boot: mono,
            wall: 1000.0 + mono,
            cpu: cpu::CpuTicks { user: busy, idle, ..Default::default() },
            net: vec![NetCounters { name: "eth0".into(), rx_bytes: rx, ..Default::default() }],
            psi: None,
            vm: None,
            disks: Vec::new(),
            cgroups: Vec::new(),
        }
    }

    fn feed(h: &mut History, ring: &mut VecDeque<FastSample>, x: FastSample) {
        ring.push_back(x);
        h.observe(ring, Some(&mem::MemInfo { total: 1000, available: 250, ..Default::default() }));
    }

    #[test]
    fn a_point_per_step_averaged_over_it() {
        let mut h = History::new(5.0);
        let mut ring = VecDeque::new();
        // 5-s samples: 10 % busy for 30 s, then 90 % for 10 s.
        let mut busy = 0;
        let mut idle = 0;
        for i in 0..=8u64 {
            if i > 0 {
                let b = if i > 6 { 90 } else { 10 };
                busy += b;
                idle += 100 - b;
            }
            feed(&mut h, &mut ring, s(i as f64 * 5.0, busy, idle, i * 5000));
        }
        let cpu: Vec<f32> = h.points.iter().map(|p| p.cpu).collect();
        assert_eq!(cpu, vec![10.0, 10.0, 10.0, 90.0]);
        assert_eq!(h.points[0].net, vec![(1000.0, 0.0)]);
        assert_eq!(h.points[0].mem, 75.0);
        assert_eq!(h.cpu_peak(1040.0, 60.0), Some(90.0));
        assert_eq!(h.cpu_peak(1040.0, 5.0), Some(90.0));
        assert_eq!(h.cpu_peak(1030.0, 15.0), Some(10.0));
        let ser = h.since(1020.0);
        assert_eq!(ser.t, vec![1030.0, 1040.0]);
        assert_eq!(ser.network[0].rx, vec![Some(1000.0), Some(1000.0)]);
    }

    #[test]
    fn bounded_to_a_day() {
        let mut h = History::new(5.0);
        let mut ring = VecDeque::new();
        for i in 0..20_000u64 {
            feed(&mut h, &mut ring, s(i as f64 * 5.0, i, i, i));
            if ring.len() > 10 {
                ring.pop_front();
            }
        }
        assert_eq!(h.points.len(), 8640);
    }

    #[test]
    fn counter_reset_is_null_not_huge() {
        let mut h = History::new(5.0);
        let mut ring = VecDeque::new();
        feed(&mut h, &mut ring, s(0.0, 0, 0, 9000));
        feed(&mut h, &mut ring, s(5.0, 5, 5, 9500));
        feed(&mut h, &mut ring, s(10.0, 10, 10, 100));
        assert!(h.points[0].net[0].0.is_nan());
        assert_eq!(h.since(0.0).network[0].rx, vec![None]);
    }
}
