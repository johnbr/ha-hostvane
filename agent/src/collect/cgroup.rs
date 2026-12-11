//! cgroup v2: CPU, memory and pressure for a configured set of groups.

use serde::Serialize;

use super::psi;
use crate::util::{Root, round, slug};

const BASE: &str = "/sys/fs/cgroup";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CgCounters {
    pub path: String,
    /// `cpu.stat` usage_usec.
    pub cpu_usec: u64,
    pub memory: Option<u64>,
    pub memory_max: Option<u64>,
    pub oom_kills: u64,
    pub psi: Option<psi::Psi>,
}

/// The configured paths that exist on this host, as `/sys/fs/cgroup/...`
/// relative paths. Only the unified (v2) hierarchy is read.
pub fn discover(root: &Root, paths: &[String]) -> Vec<String> {
    if !root.path(&format!("{BASE}/cgroup.controllers")).exists() {
        return Vec::new();
    }
    paths
        .iter()
        .map(|p| p.trim_matches('/').to_string())
        .filter(|p| !p.is_empty() && !p.contains("..") && root.path(&format!("{BASE}/{p}/cgroup.procs")).exists())
        .collect()
}

fn field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')?.trim().parse().ok())
}

pub fn read(root: &Root, path: &str, buf: &mut String) -> Option<CgCounters> {
    let dir = format!("{BASE}/{path}");
    root.read_into(&format!("{dir}/cpu.stat"), buf).ok()?;
    let cpu_usec = field(buf, "usage_usec")?;
    let num = |name: &str, buf: &mut String| {
        root.read_into(&format!("{dir}/{name}"), buf).ok().and_then(|_| buf.trim().parse::<u64>().ok())
    };
    let memory = num("memory.current", buf);
    let memory_max = num("memory.max", buf); // "max" doesn't parse: unlimited
    let oom_kills =
        root.read_into(&format!("{dir}/memory.events"), buf).ok().and_then(|_| field(buf, "oom_kill")).unwrap_or(0);
    let psi = psi::read(root, &dir, ".pressure", buf);
    Some(CgCounters { path: path.to_string(), cpu_usec, memory, memory_max, oom_kills, psi })
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CgroupReport {
    pub id: String,
    pub path: String,
    /// Percent of the whole machine (all CPUs) over the window.
    pub cpu_percent: Option<f64>,
    pub memory: Option<u64>,
    pub memory_max: Option<u64>,
    pub oom_kills: u64,
    pub pressure: Option<psi::Pressure>,
}

pub fn id(path: &str) -> String {
    slug(path)
}

pub fn report(a: Option<&CgCounters>, b: &CgCounters, dt: f64, ncpu: f64) -> CgroupReport {
    CgroupReport {
        id: id(&b.path),
        path: b.path.clone(),
        cpu_percent: a.and_then(|a| {
            (dt > 0.0 && b.cpu_usec >= a.cpu_usec)
                .then(|| round((b.cpu_usec - a.cpu_usec) as f64 / (dt * 1e6 * ncpu.max(1.0)) * 100.0, 1))
        }),
        memory: b.memory,
        memory_max: b.memory_max,
        oom_kills: b.oom_kills,
        pressure: a.and_then(|a| psi::rates(a.psi.as_ref()?, b.psi.as_ref()?, dt)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_cgroup_tree() {
        let dir = std::env::temp_dir().join(format!("hostvane-cg-{}", std::process::id()));
        let g = dir.join("sys/fs/cgroup/docker");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(dir.join("sys/fs/cgroup/cgroup.controllers"), "cpu memory\n").unwrap();
        std::fs::write(g.join("cgroup.procs"), "").unwrap();
        std::fs::write(g.join("cpu.stat"), "usage_usec 5000000\nuser_usec 1\n").unwrap();
        std::fs::write(g.join("memory.current"), "1048576\n").unwrap();
        std::fs::write(g.join("memory.max"), "max\n").unwrap();
        std::fs::write(g.join("memory.events"), "low 0\noom 1\noom_kill 1\n").unwrap();
        let root = Root::new(&dir);
        let paths = discover(&root, &["docker".into(), "kubepods".into(), "../etc".into()]);
        assert_eq!(paths, vec!["docker"]);
        let mut buf = String::new();
        let b = read(&root, "docker", &mut buf).unwrap();
        assert_eq!(b.memory, Some(1048576));
        assert_eq!(b.memory_max, None);
        assert_eq!(b.oom_kills, 1);
        let a = CgCounters { cpu_usec: 2_000_000, ..b.clone() };
        // 3 s of CPU over 10 s on a 4-CPU machine.
        assert_eq!(report(Some(&a), &b, 10.0, 4.0).cpu_percent, Some(7.5));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
