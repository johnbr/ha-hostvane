//! `/etc/hostvane/hostvane.toml`. Every key is optional.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_PORT: u16 = 9640;
pub const DEFAULT_CONFIG: &str = "/etc/hostvane/hostvane.toml";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Addresses to listen on. `[::]` also accepts IPv4 where the kernel
    /// allows dual-stack sockets; the agent falls back to `0.0.0.0` if IPv6
    /// is unavailable.
    pub listen: Vec<String>,
    /// TLS is required unless every listen address is loopback.
    pub tls: bool,
    /// Optional operator-supplied certificate and key (PEM). When unset, a
    /// self-signed pair is generated in `state_dir` on first start and HA
    /// pins its fingerprint.
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    /// Token, self-signed certificate and persisted state live here.
    pub state_dir: PathBuf,
    /// Where the host's `/proc`, `/sys` and `/etc` are mounted. `/` unless
    /// the agent itself runs in a container.
    pub root: PathBuf,
    /// Seconds between samples of the cheap counters (CPU, memory, network).
    pub sample_interval: f64,
    /// Seconds between the slower collectors (filesystems, temperatures).
    pub slow_interval: f64,
    pub filesystems: FsConfig,
    pub network: NetConfig,
    pub temperatures: TempConfig,
    pub disks: DiskConfig,
    pub smart: SmartConfig,
    pub processes: ProcConfig,
    pub cgroups: CgroupConfig,
    pub services: ServiceConfig,
    pub gpu: GpuConfig,
    pub ups: UpsConfig,
    pub packages: PackageConfig,
    /// Serve `GET /metrics` in the Prometheus text format (bearer token
    /// required, like every other route).
    pub prometheus: bool,
    /// Unix socket the sleep hooks use (`hostvane notify`). The service
    /// manager creates its directory.
    pub control_socket: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: vec![format!("[::]:{DEFAULT_PORT}")],
            tls: true,
            tls_cert: None,
            tls_key: None,
            state_dir: PathBuf::from("/var/lib/hostvane"),
            root: PathBuf::from("/"),
            sample_interval: 5.0,
            slow_interval: 30.0,
            filesystems: FsConfig::default(),
            network: NetConfig::default(),
            temperatures: TempConfig::default(),
            disks: DiskConfig::default(),
            smart: SmartConfig::default(),
            processes: ProcConfig::default(),
            cgroups: CgroupConfig::default(),
            services: ServiceConfig::default(),
            gpu: GpuConfig::default(),
            ups: UpsConfig::default(),
            packages: PackageConfig::default(),
            prometheus: false,
            control_socket: PathBuf::from("/run/hostvane/control.sock"),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FsConfig {
    /// Mountpoint globs. When non-empty, only these are reported (and they
    /// are reported even if they would otherwise be filtered out).
    pub include: Vec<String>,
    /// Mountpoint globs never reported.
    pub exclude: Vec<String>,
    /// Report NFS/CIFS/sshfs mounts too. Off: `statvfs` blocks on a dead server.
    pub include_network: bool,
}

impl Default for FsConfig {
    fn default() -> Self {
        FsConfig {
            include: Vec::new(),
            exclude: [
                "/var/lib/docker*",
                "/var/lib/containers*",
                "/var/lib/kubelet*",
                "/var/lib/rancher*",
                "/var/log/pods*",
                "/run/*",
                "/snap/*",
                "/var/snap/*",
                "/proc/*",
                "/sys/*",
                "/dev/*",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            include_network: false,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NetConfig {
    /// Interface-name globs. Empty means "every interface backed by a device".
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TempConfig {
    /// Temperature id globs (e.g. `acpitz_*`) never reported.
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DiskConfig {
    /// Block device globs (`sd*`, `nvme0n1`). Empty means every whole
    /// device in `/sys/block` that `exclude` doesn't drop.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Default for DiskConfig {
    fn default() -> Self {
        DiskConfig {
            include: Vec::new(),
            exclude: ["loop*", "ram*", "zram*", "nbd*", "sr*", "fd*"].iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// Disk health. Reading SMART needs root, so the agent never runs smartctl
/// itself: `hostvane smart`, run as root by a timer or its own service,
/// writes `<state_dir>/smart.json`, and the agent reports what it finds there.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SmartConfig {
    /// Report the disks' SMART health (when `hostvane smart` has run).
    pub enabled: bool,
    /// Seconds between checks for `hostvane smart --loop` (300-86400). The
    /// systemd timer has its own schedule.
    pub interval: f64,
    /// Seconds one disk may take before smartctl is stopped (5-600): a
    /// failing disk can hang a SMART command.
    pub timeout: f64,
    /// Block device globs never checked, beyond `[disks]`' own filters.
    pub exclude: Vec<String>,
    /// The smartctl program, found on PATH unless a full path is given.
    pub smartctl: String,
}

impl Default for SmartConfig {
    fn default() -> Self {
        SmartConfig { enabled: true, interval: 1800.0, timeout: 60.0, exclude: Vec::new(), smartctl: "smartctl".into() }
    }
}

/// How a process is named in the top lists.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ProcNames {
    /// The kernel's short name (`comm`) only.
    Comm,
    /// `comm`, plus the script for interpreters: `hass (python3.14)`.
    #[default]
    Interpreters,
    /// Also report each process's full command line. Off by default:
    /// command lines can carry passwords (ffmpeg and camera URLs, say).
    Full,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProcConfig {
    pub enabled: bool,
    /// Seconds between process-table scans.
    pub interval: f64,
    /// Length of the top-CPU and top-memory lists in `/v1/metrics`.
    pub top: usize,
    /// A task continuously in uninterruptible sleep (D), without a single
    /// context switch, for this many seconds is reported as hung.
    pub hung_after: f64,
    pub names: ProcNames,
}

impl Default for ProcConfig {
    fn default() -> Self {
        ProcConfig { enabled: true, interval: 30.0, top: 5, hung_after: 90.0, names: ProcNames::Interpreters }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CgroupConfig {
    /// cgroup v2 paths under `/sys/fs/cgroup` to report CPU, memory and
    /// pressure for. Paths that don't exist are skipped, so the default
    /// list names the usual container and service roots.
    pub paths: Vec<String>,
}

impl Default for CgroupConfig {
    fn default() -> Self {
        CgroupConfig {
            paths: [
                "docker",
                "kubepods",
                "kubepods.slice",
                "machine.slice",
                "system.slice",
                "user.slice",
                "libpod_parent",
                "portage",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServiceConfig {
    pub enabled: bool,
    /// Services to watch. Empty means the ones the host starts at boot:
    /// OpenRC's `default` runlevel, or systemd's `multi-user.target.wants`.
    pub watch: Vec<String>,
    /// Globs never watched.
    pub exclude: Vec<String>,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        ServiceConfig { enabled: true, watch: Vec::new(), exclude: Vec::new() }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GpuConfig {
    pub enabled: bool,
    /// Seconds between GPU readings. Each NVIDIA reading runs `nvidia-smi`
    /// (about 15 ms of CPU), so this is slower than the other collectors.
    pub interval: f64,
    /// Where `nvidia-smi` is, if not in the usual places.
    pub nvidia_smi: Option<PathBuf>,
}

impl Default for GpuConfig {
    fn default() -> Self {
        GpuConfig { enabled: true, interval: 60.0, nvidia_smi: None }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpsConfig {
    pub enabled: bool,
    /// NUT servers (`upsd`) as `host:port`. The default is the local one;
    /// if nothing listens there, the host simply has no UPS.
    pub servers: Vec<String>,
    /// NUT UPS names never reported.
    pub exclude: Vec<String>,
    /// Seconds between readings. A status change (on battery, back on
    /// mains) is also pushed to Home Assistant at once.
    pub interval: f64,
    /// Seconds to wait for each server.
    pub timeout: f64,
}

impl Default for UpsConfig {
    fn default() -> Self {
        UpsConfig {
            enabled: true,
            servers: vec![crate::collect::ups::DEFAULT_SERVER.to_string()],
            exclude: Vec::new(),
            interval: 10.0,
            timeout: 3.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PackageConfig {
    /// Report what portage, apt or dnf is installing, from its logs. When
    /// off, `install.sh` doesn't add the agent to the `portage` group.
    pub enabled: bool,
}

impl Default for PackageConfig {
    fn default() -> Self {
        PackageConfig { enabled: true }
    }
}

impl Config {
    /// Load `path`. A missing file at the default path means defaults; a
    /// missing file the operator named explicitly is an error.
    pub fn load(path: &Path, explicit: bool) -> Result<Config, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => return Ok(Config::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let cfg: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), String> {
        if self.listen.is_empty() {
            return Err("listen: at least one address is required".into());
        }
        if !(1.0..=60.0).contains(&self.sample_interval) {
            return Err("sample_interval must be between 1 and 60 seconds".into());
        }
        if !(5.0..=600.0).contains(&self.slow_interval) {
            return Err("slow_interval must be between 5 and 600 seconds".into());
        }
        if !(5.0..=600.0).contains(&self.processes.interval) {
            return Err("processes.interval must be between 5 and 600 seconds".into());
        }
        if self.processes.hung_after < self.processes.interval {
            return Err("processes.hung_after must be at least processes.interval".into());
        }
        if !(10.0..=3600.0).contains(&self.gpu.interval) {
            return Err("gpu.interval must be between 10 and 3600 seconds".into());
        }
        if !(2.0..=600.0).contains(&self.ups.interval) {
            return Err("ups.interval must be between 2 and 600 seconds".into());
        }
        if !(0.5..=30.0).contains(&self.ups.timeout) {
            return Err("ups.timeout must be between 0.5 and 30 seconds".into());
        }
        if self.ups.servers.iter().any(|s| !s.contains(':')) {
            return Err("ups.servers: each entry is host:port".into());
        }
        if !(300.0..=86400.0).contains(&self.smart.interval) {
            return Err("smart.interval must be between 300 and 86400 seconds".into());
        }
        if !(5.0..=600.0).contains(&self.smart.timeout) {
            return Err("smart.timeout must be between 5 and 600 seconds".into());
        }
        if self.tls_cert.is_some() != self.tls_key.is_some() {
            return Err("tls_cert and tls_key must be set together".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_is_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.listen, vec!["[::]:9640"]);
        assert!(c.tls);
        assert!(c.filesystems.exclude.iter().any(|e| e.starts_with("/var/lib/kubelet")));
        assert_eq!(c.processes.names, ProcNames::Interpreters);
        assert!(!c.prometheus);
    }

    #[test]
    fn overrides_and_unknown_keys() {
        let c: Config =
            toml::from_str("listen = [\"127.0.0.1:9000\"]\ntls = false\n[network]\ninclude = [\"eth0\"]\n").unwrap();
        assert_eq!(c.listen, vec!["127.0.0.1:9000"]);
        assert_eq!(c.network.include, vec!["eth0"]);
        assert!(toml::from_str::<Config>("bogus = 1\n").is_err());
    }

    #[test]
    fn validation() {
        let c = Config { sample_interval: 0.1, ..Default::default() };
        assert!(c.validate().is_err());
        let c = Config { tls_cert: Some("/x".into()), ..Default::default() };
        assert!(c.validate().is_err());
        let c: Config = toml::from_str("[processes]\nnames = \"full\"\nhung_after = 5\n").unwrap();
        assert_eq!(c.processes.names, ProcNames::Full);
        assert!(c.validate().is_err(), "hung_after below the scan interval");
    }
}
