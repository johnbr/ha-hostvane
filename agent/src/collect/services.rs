//! Service state from the init system's own files: no D-Bus, no `rc-status`.
//!
//! OpenRC keeps one marker per service in `/run/openrc/{started,failed,...}`.
//! A supervised daemon that died stays "started" there, so a started
//! daemon whose cgroup (`openrc.<name>`) has emptied is reported as
//! `crashed`, which is what `rc-status` calls it.
//!
//! systemd: a unit counts as running while its cgroup has processes. That
//! can't tell a failed unit from a stopped one, and reads a oneshot with
//! `RemainAfterExit` as stopped; exclude those.

use serde::Serialize;

use crate::config::ServiceConfig;
use crate::util::{Root, any_glob, monotonic};

const RESCAN: f64 = 300.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Manager {
    Openrc,
    Systemd,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Service {
    pub name: String,
    /// `running`, `stopped`, `failed`, `crashed`, `starting`, `stopping` or
    /// `inactive`.
    pub state: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub manager: Manager,
    pub services: Vec<Service>,
}

pub fn detect(root: &Root) -> Option<Manager> {
    if root.path("/run/openrc/softlevel").exists() {
        Some(Manager::Openrc)
    } else if root.path("/run/systemd/system").is_dir() {
        Some(Manager::Systemd)
    } else {
        None
    }
}

fn list(root: &Root, dir: &str, suffix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root.path(dir))
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter_map(|n| if suffix.is_empty() { Some(n) } else { n.strip_suffix(suffix).map(str::to_string) })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// `Some(true)` if the cgroup has processes, `None` if there is no cgroup.
fn populated(root: &Root, cgroup: &str) -> Option<bool> {
    let t = root.read(&format!("/sys/fs/cgroup/{cgroup}/cgroup.events")).ok()?;
    t.lines().find_map(|l| l.strip_prefix("populated ")).map(|v| v.trim() == "1")
}

fn marker(root: &Root, dir: &str, name: &str) -> bool {
    std::fs::symlink_metadata(root.path(&format!("/run/openrc/{dir}/{name}"))).is_ok()
}

pub fn openrc_state(root: &Root, name: &str) -> &'static str {
    if marker(root, "failed", name) {
        "failed"
    } else if marker(root, "started", name) {
        let daemon = root.path(&format!("/run/openrc/daemons/{name}")).is_dir();
        if daemon && populated(root, &format!("openrc.{name}")) == Some(false) { "crashed" } else { "running" }
    } else if marker(root, "starting", name) {
        "starting"
    } else if marker(root, "stopping", name) {
        "stopping"
    } else if marker(root, "inactive", name) {
        "inactive"
    } else {
        "stopped"
    }
}

pub fn systemd_state(root: &Root, name: &str) -> &'static str {
    let unit = if name.contains('.') { name.to_string() } else { format!("{name}.service") };
    match populated(root, &format!("system.slice/{unit}")) {
        Some(true) => "running",
        _ => "stopped",
    }
}

pub struct ServiceCollector {
    root: Root,
    cfg: ServiceConfig,
    pub manager: Option<Manager>,
    watch: Vec<String>,
    scanned: Option<f64>,
}

impl ServiceCollector {
    pub fn new(root: Root, cfg: ServiceConfig) -> Self {
        let manager = if cfg.enabled { detect(&root) } else { None };
        ServiceCollector { root, cfg, manager, watch: Vec::new(), scanned: None }
    }

    fn rescan(&mut self, m: Manager) {
        let names = if !self.cfg.watch.is_empty() {
            self.cfg.watch.clone()
        } else {
            match m {
                Manager::Openrc => list(&self.root, "/etc/runlevels/default", ""),
                Manager::Systemd => list(&self.root, "/etc/systemd/system/multi-user.target.wants", ".service"),
            }
        };
        self.watch = names.into_iter().filter(|n| !any_glob(&self.cfg.exclude, n)).collect();
        self.scanned = Some(monotonic());
    }

    pub fn collect(&mut self) -> Option<Report> {
        let m = self.manager?;
        if self.scanned.is_none_or(|t| monotonic() - t > RESCAN) {
            self.rescan(m);
        }
        let services = self
            .watch
            .iter()
            .map(|n| Service {
                name: n.clone(),
                state: match m {
                    Manager::Openrc => openrc_state(&self.root, n),
                    Manager::Systemd => systemd_state(&self.root, n),
                },
            })
            .collect();
        Some(Report { manager: m, services })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn openrc_states() {
        let dir = std::env::temp_dir().join(format!("hostvane-svc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for d in ["run/openrc/started", "run/openrc/failed", "run/openrc/daemons/sshd", "run/openrc/daemons/dead"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        fs::create_dir_all(dir.join("etc/runlevels/default")).unwrap();
        for s in ["sshd", "dead", "local", "nginx", "broken"] {
            fs::write(dir.join("etc/runlevels/default").join(s), "").unwrap();
        }
        fs::write(dir.join("run/openrc/softlevel"), "default").unwrap();
        for s in ["sshd", "dead", "local"] {
            fs::write(dir.join("run/openrc/started").join(s), "").unwrap();
        }
        fs::write(dir.join("run/openrc/failed/broken"), "").unwrap();
        for (svc, pop) in [("sshd", 1), ("dead", 0)] {
            let cg = dir.join(format!("sys/fs/cgroup/openrc.{svc}"));
            fs::create_dir_all(&cg).unwrap();
            fs::write(cg.join("cgroup.events"), format!("populated {pop}\nfrozen 0\n")).unwrap();
        }
        let root = Root::new(&dir);
        let cfg = ServiceConfig { exclude: vec!["loc*".into()], ..Default::default() };
        let mut c = ServiceCollector::new(root, cfg);
        assert_eq!(c.manager, Some(Manager::Openrc));
        let r = c.collect().unwrap();
        let got: Vec<(&str, &str)> = r.services.iter().map(|s| (s.name.as_str(), s.state)).collect();
        assert_eq!(got, vec![("broken", "failed"), ("dead", "crashed"), ("nginx", "stopped"), ("sshd", "running")]);
        let _ = fs::remove_dir_all(&dir);
    }
}
