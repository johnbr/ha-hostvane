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
    }
}
