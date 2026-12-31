//! `GET /metrics`: the same snapshot in the Prometheus text format, for a
//! scraper that would otherwise need node-exporter beside this agent.
//! Opt-in (`prometheus = true`), and bearer-token protected like the rest.

use std::fmt::Write;

use crate::collect::Metrics;

struct Out {
    s: String,
    last: &'static str,
}

impl Out {
    fn family(&mut self, name: &'static str, kind: &str, help: &str) {
        if self.last != name {
            let _ = writeln!(self.s, "# HELP hostvane_{name} {help}\n# TYPE hostvane_{name} {kind}");
            self.last = name;
        }
    }

    fn put(&mut self, name: &'static str, kind: &str, help: &str, labels: &[(&str, &str)], v: Option<f64>) {
        let Some(v) = v else { return };
        self.family(name, kind, help);
        let _ = write!(self.s, "hostvane_{name}");
        if !labels.is_empty() {
            self.s.push('{');
            for (i, (k, val)) in labels.iter().enumerate() {
                if i > 0 {
                    self.s.push(',');
                }
                let esc = val.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
                let _ = write!(self.s, "{k}=\"{esc}\"");
            }
            self.s.push('}');
        }
        let _ = writeln!(self.s, " {v}");
    }
}

const G: &str = "gauge";
const C: &str = "counter";

pub fn render(m: &Metrics) -> String {
    let mut o = Out { s: String::with_capacity(8192), last: "" };
    if let Some(c) = &m.cpu {
        for (mode, v) in
            [("busy", c.usage), ("user", c.user), ("system", c.system), ("iowait", c.iowait), ("steal", c.steal)]
        {
            o.put("cpu_percent", G, "CPU time over the window, percent of all CPUs.", &[("mode", mode)], Some(v));
        }
    }
    if let Some(l) = &m.load {
        for (p, v) in [("1m", l.m1), ("5m", l.m5), ("15m", l.m15)] {
            o.put("load", G, "Load average.", &[("period", p)], Some(v));
        }
    }
    if let Some(mem) = &m.memory {
        o.put("memory_total_bytes", G, "Physical memory.", &[], Some(mem.total as f64));
        o.put("memory_available_bytes", G, "Memory available for new work.", &[], Some(mem.available as f64));
        o.put("swap_total_bytes", G, "Swap space.", &[], Some(mem.swap_total as f64));
        o.put("swap_used_bytes", G, "Swap in use.", &[], Some(mem.swap_used as f64));
    }
    for f in &m.filesystems {
        let l = [("mount", f.mount.as_str()), ("device", f.device.as_str()), ("fstype", f.fstype.as_str())];
        o.put("filesystem_size_bytes", G, "Filesystem size.", &l, Some(f.total as f64));
        o.put("filesystem_avail_bytes", G, "Space available to unprivileged users.", &l, Some(f.available as f64));
    }
    for n in &m.network {
        let l = [("interface", n.name.as_str())];
        o.put("network_receive_bytes_per_second", G, "Received over the window.", &l, n.rx_bytes_per_s);
        o.put("network_transmit_bytes_per_second", G, "Sent over the window.", &l, n.tx_bytes_per_s);
        o.put("network_errors_total", C, "Receive and transmit errors.", &l, Some((n.rx_errors + n.tx_errors) as f64));
    }
    for t in &m.temperatures {
        o.put("temperature_celsius", G, "Sensor temperature.", &[("sensor", t.id.as_str())], Some(t.celsius));
    }
    if let Some(p) = &m.pressure {
        for (res, s) in [("cpu", p.cpu), ("memory", p.memory), ("io", p.io)] {
            o.put(
                "pressure_percent",
                G,
                "Share of the window stalled (PSI).",
                &[("resource", res), ("kind", "some")],
                Some(s.some),
            );
            o.put(
                "pressure_percent",
                G,
                "Share of the window stalled (PSI).",
                &[("resource", res), ("kind", "full")],
                Some(s.full),
            );
        }
    }
    if let Some(v) = &m.vm {
        o.put("swap_in_bytes_per_second", G, "Swapped in over the window.", &[], v.swap_in_bytes_per_s);
        o.put("swap_out_bytes_per_second", G, "Swapped out over the window.", &[], v.swap_out_bytes_per_s);
        o.put("oom_kills_total", C, "Processes killed by the OOM killer.", &[], Some(v.oom_kills as f64));
    }
    for d in &m.disks {
        let l = [("device", d.name.as_str())];
        o.put("disk_busy_percent", G, "Share of the window with I/O in flight.", &l, d.busy_percent);
        o.put("disk_read_bytes_per_second", G, "Read over the window.", &l, d.read_bytes_per_s);
        o.put("disk_written_bytes_per_second", G, "Written over the window.", &l, d.write_bytes_per_s);
    }
    for c in &m.cgroups {
        let l = [("cgroup", c.path.as_str())];
        o.put("cgroup_cpu_percent", G, "cgroup CPU over the window, percent of all CPUs.", &l, c.cpu_percent);
        o.put("cgroup_memory_bytes", G, "cgroup memory.current.", &l, c.memory.map(|v| v as f64));
    }
    if let Some(p) = &m.processes {
        o.put("processes", G, "Processes.", &[], Some(p.total as f64));
        for (st, v) in [("running", p.running), ("blocked", p.blocked), ("zombie", p.zombie)] {
            o.put("tasks", G, "Tasks (threads) by state.", &[("state", st)], Some(v as f64));
        }
        o.put("hung_tasks", G, "Tasks in uninterruptible sleep too long.", &[], Some(p.hung.len() as f64));
    }
    if let Some(s) = &m.services {
        for svc in &s.services {
            let up = if svc.state == "running" { 1.0 } else { 0.0 };
            o.put(
                "service_up",
                G,
                "1 if a watched service is running.",
                &[("service", svc.name.as_str()), ("state", svc.state)],
                Some(up),
            );
        }
    }
    for g in &m.gpus {
        let l = [("gpu", g.id.as_str()), ("name", g.name.as_str())];
        o.put("gpu_utilization_percent", G, "GPU utilization.", &l, g.utilization);
        o.put("gpu_memory_used_bytes", G, "GPU memory in use.", &l, g.memory_used.map(|v| v as f64));
        o.put("gpu_temperature_celsius", G, "GPU temperature.", &l, g.temperature);
        o.put("gpu_power_watts", G, "GPU power draw.", &l, g.power);
    }
    for g in &m.gpus {
        for e in &g.engines {
            let l = [("gpu", g.id.as_str()), ("name", g.name.as_str()), ("engine", e.name.as_str())];
            o.put("gpu_engine_utilization_percent", G, "Utilization of one of the GPU's engines.", &l, e.utilization);
        }
    }
    // Families must stay contiguous: one loop per family.
    for u in &m.ups {
        let v = match u.status {
            "online" => Some(1.0),
            "on_battery" => Some(0.5),
            "low_battery" | "offline" => Some(0.0),
            _ => None,
        };
        let l = [("ups", u.name.as_str())];
        o.put("ups_status", G, "1 on mains, 0.5 on battery, 0 low battery or not reporting.", &l, v);
    }
    for u in &m.ups {
        let l = [("ups", u.name.as_str())];
        o.put("ups_battery_charge_percent", G, "UPS battery charge.", &l, u.charge);
    }
    for u in &m.ups {
        let l = [("ups", u.name.as_str())];
        o.put("ups_runtime_seconds", G, "UPS runtime left at the present load.", &l, u.runtime);
    }
    for u in &m.ups {
        let l = [("ups", u.name.as_str())];
        o.put("ups_load_percent", G, "UPS load, percent of rated.", &l, u.load);
    }
    for u in &m.ups {
        let l = [("ups", u.name.as_str())];
        o.put("ups_power_watts", G, "UPS output power.", &l, u.power);
    }
    if let Some(r) = &m.smart {
        // Families must stay contiguous: one loop per family.
        for d in &r.disks {
            let ok = match d.status.as_str() {
                "ok" => Some(1.0),
                "warn" => Some(0.5),
                "fail" => Some(0.0),
                _ => None,
            };
            o.put("disk_smart_health", G, "SMART verdict: 1 ok, 0.5 warn, 0 fail.", &[("disk", d.name.as_str())], ok);
        }
        for d in &r.disks {
            o.put(
                "disk_smart_temperature_celsius",
                G,
                "Drive temperature from SMART.",
                &[("disk", d.name.as_str())],
                d.temperature,
            );
        }
    }
    if let Some(c) = &m.clock {
        o.put("clock_synced", G, "1 if the kernel clock is synchronized.", &[], Some(if c.synced { 1.0 } else { 0.0 }));
        o.put("clock_max_error_seconds", G, "Kernel's maximum clock error.", &[], Some(c.max_error_ms / 1000.0));
    }
    o.put("boot_time_seconds", G, "Boot time, unix seconds.", &[], m.uptime.boot_time.map(|b| b as f64));
    o.s
}
