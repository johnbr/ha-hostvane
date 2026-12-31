//! GPUs: NVIDIA through `nvidia-smi`, AMD through sysfs, Intel through its
//! perf counters (see `i915`).
//!
//! NVML itself is not loaded: `nvmlInit` costs about 22 MB of resident
//! memory that `nvmlShutdown` never returns, four times the rest of the
//! agent. `nvidia-smi` does the same work in ~20 ms of wall time when
//! `nvidia-persistenced` is running, once a minute by default.
//!
//! A wedged driver can leave `nvidia-smi` stuck in the kernel, where it
//! can't be killed. The child is then kept, polled, and no new one is
//! started until it exits, so a hang costs one process, not one per run.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::i915;
use crate::util::{Root, round};

const TIMEOUT: Duration = Duration::from_secs(5);
const QUERY: &str = "index,uuid,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,fan.speed";
const SMI_PATHS: &[&str] =
    &["/usr/bin/nvidia-smi", "/usr/local/bin/nvidia-smi", "/opt/bin/nvidia-smi", "/usr/sbin/nvidia-smi"];

/// A part of the GPU that works on its own, such as the video decoder.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Engine {
    pub name: String,
    pub utilization: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Gpu {
    /// `gpu0`, `gpu1` (NVIDIA, by index), `card0` (AMD, by DRM card) or
    /// `intel0`.
    pub id: String,
    pub vendor: &'static str,
    pub name: String,
    pub utilization: Option<f64>,
    /// Intel only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<Engine>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub memory_percent: Option<f64>,
    pub temperature: Option<f64>,
    /// Watts.
    pub power: Option<f64>,
    pub fan: Option<f64>,
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// One CSV line per GPU, in `QUERY` order; `[N/A]` and `[Not Supported]`
/// fields become `None`.
pub fn parse_smi(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() < 9 {
                return None;
            }
            let mib = |s: &str| num(s).map(|v| (v * 1024.0 * 1024.0) as u64);
            let (used, total) = (mib(f[4]), mib(f[5]));
            Some(Gpu {
                id: format!("gpu{}", f[0]),
                vendor: "nvidia",
                name: f[2].to_string(),
                utilization: num(f[3]),
                engines: Vec::new(),
                memory_used: used,
                memory_total: total,
                memory_percent: match (used, total) {
                    (Some(u), Some(t)) if t > 0 => Some(round(u as f64 * 100.0 / t as f64, 1)),
                    _ => None,
                },
                temperature: num(f[6]),
                power: num(f[7]).map(|w| round(w, 1)),
                fan: num(f[8]),
            })
        })
        .collect()
}

fn amd(root: &Root) -> Vec<Gpu> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(root.path("/sys/class/drm")) else { return out };
    let mut cards: Vec<String> = dir
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("card") && n[4..].chars().all(|c| c.is_ascii_digit()))
        .collect();
    cards.sort();
    for card in cards {
        let dev = format!("/sys/class/drm/{card}/device");
        if root.read_trim(&format!("{dev}/vendor")).as_deref() != Some("0x1002") {
            continue;
        }
        let Some(busy) = root.read_trim(&format!("{dev}/gpu_busy_percent")).and_then(|s| num(&s)) else { continue };
        let int = |f: &str| root.read_trim(&format!("{dev}/{f}")).and_then(|s| s.parse::<u64>().ok());
        let (used, total) = (int("mem_info_vram_used"), int("mem_info_vram_total"));
        let hwmon = std::fs::read_dir(root.path(&format!("{dev}/hwmon")))
            .ok()
            .and_then(|mut d| d.next()?.ok())
            .map(|e| format!("{dev}/hwmon/{}", e.file_name().to_string_lossy()));
        let hw = |f: &str, scale: f64| {
            hwmon.as_ref().and_then(|h| root.read_trim(&format!("{h}/{f}"))).and_then(|s| num(&s)).map(|v| v / scale)
        };
        out.push(Gpu {
            id: card.clone(),
            vendor: "amd",
            name: format!("AMD GPU {card}"),
            utilization: Some(busy),
            engines: Vec::new(),
            memory_used: used,
            memory_total: total,
            memory_percent: match (used, total) {
                (Some(u), Some(t)) if t > 0 => Some(round(u as f64 * 100.0 / t as f64, 1)),
                _ => None,
            },
            temperature: hw("temp1_input", 1000.0),
            power: hw("power1_average", 1e6).or_else(|| hw("power1_input", 1e6)).map(|w| round(w, 1)),
            fan: None,
        });
    }
    out
}

/// Counters give a rate between two readings. The regular readings and the
/// live ones each have their own last one, so that watching doesn't shorten
/// what the others average over.
#[derive(Clone, Copy)]
pub enum Pace {
    Regular,
    Live,
}

pub struct GpuCollector {
    root: Root,
    intel: i915::Counters,
    last: [Option<i915::Sample>; 2],
    smi: Option<PathBuf>,
    stuck: Option<Child>,
    pub error: Option<String>,
}

impl GpuCollector {
    pub fn new(root: Root, smi: Option<PathBuf>, intel: i915::Counters) -> Self {
        // Only look for nvidia-smi where the NVIDIA driver is loaded.
        let smi = if root.path("/proc/driver/nvidia/version").exists() {
            smi.or_else(|| SMI_PATHS.iter().map(Path::new).find(|p| p.exists()).map(Path::to_path_buf))
        } else {
            None
        };
        GpuCollector { root, intel, last: [None, None], smi, stuck: None, error: None }
    }

    fn nvidia(&mut self) -> Vec<Gpu> {
        let Some(smi) = self.smi.clone() else { return Vec::new() };
        if let Some(c) = self.stuck.as_mut() {
            match c.try_wait() {
                Ok(None) => {
                    self.error = Some("nvidia-smi from an earlier reading is still stuck".into());
                    return Vec::new();
                }
                _ => self.stuck = None,
            }
        }
        let child = Command::new(&smi)
            .arg(format!("--query-gpu={QUERY}"))
            .arg("--format=csv,noheader,nounits")
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(format!("{}: {e}", smi.display()));
                return Vec::new();
            }
        };
        let t0 = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut out = String::new();
                    if let Some(mut so) = child.stdout.take() {
                        let _ = so.read_to_string(&mut out);
                    }
                    if !status.success() {
                        // Most often: no permission on /dev/nvidiactl (the
                        // agent's user needs the device's group, `video`).
                        self.error = Some(format!("nvidia-smi exited with {status}"));
                        return Vec::new();
                    }
                    self.error = None;
                    return parse_smi(&out);
                }
                Ok(None) if t0.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = child.kill();
                    self.error = Some("nvidia-smi timed out".into());
                    self.stuck = Some(child);
                    return Vec::new();
                }
            }
        }
    }

    /// Start counting for `pace` afresh; false where nothing needs it.
    pub fn restart(&mut self, pace: Pace) -> bool {
        let counts = !self.intel.is_empty();
        self.last[pace as usize] = counts.then(|| self.intel.sample());
        counts
    }

    pub fn collect(&mut self, pace: Pace) -> Vec<Gpu> {
        let mut v = self.nvidia();
        v.extend(amd(&self.root));
        if !self.intel.is_empty() {
            let now = self.intel.sample();
            if let Some(before) = self.last[pace as usize].replace(now.clone()) {
                v.extend(self.intel.between(&before, &now));
            }
        }
        if self.error.is_none() {
            self.error = self.intel.error.clone();
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi() {
        let out = "0, GPU-1234, NVIDIA GeForce RTX 3050, 7, 1853, 8192, 52, 34.80, 0\n\
                   1, GPU-5678, Tesla T4, [N/A], 0, 15360, 40, [Not Supported], [N/A]\n";
        let g = parse_smi(out);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].id, "gpu0");
        assert_eq!(g[0].name, "NVIDIA GeForce RTX 3050");
        assert_eq!(g[0].utilization, Some(7.0));
        assert_eq!(g[0].memory_used, Some(1853 * 1024 * 1024));
        assert_eq!(g[0].memory_percent, Some(22.6));
        assert_eq!(g[0].power, Some(34.8));
        assert_eq!(g[1].utilization, None);
        assert_eq!(g[1].power, None);
        assert_eq!(g[1].memory_percent, Some(0.0));
    }
}
