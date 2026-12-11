//! `/proc/net/dev`: per-interface byte, error and drop counters.

use crate::config::NetConfig;
use crate::util::{Root, any_glob};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetCounters {
    pub name: String,
    pub rx_bytes: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub tx_bytes: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
}

pub fn parse_net_dev(text: &str) -> Vec<NetCounters> {
    let mut out = Vec::new();
    // The first two lines are headers.
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else { continue };
        let v: Vec<u64> = rest.split_ascii_whitespace().map(|f| f.parse().unwrap_or(0)).collect();
        if v.len() < 16 {
            continue;
        }
        out.push(NetCounters {
            name: name.trim().to_string(),
            rx_bytes: v[0],
            rx_errors: v[2],
            rx_dropped: v[3],
            tx_bytes: v[8],
            tx_errors: v[10],
            tx_dropped: v[11],
        });
    }
    out
}

/// Interfaces worth reporting.
///
/// With no `include` globs, only interfaces backed by a device
/// (`/sys/class/net/<if>/device` exists) qualify: that drops loopback,
/// bridges, veth pairs and every per-pod `lxc*`/`cilium*` interface, whose
/// names change with each pod restart and would otherwise pile up entities
/// in Home Assistant. `exclude` always wins.
pub fn wanted(root: &Root, cfg: &NetConfig, name: &str) -> bool {
    if any_glob(&cfg.exclude, name) {
        return false;
    }
    if !cfg.include.is_empty() {
        return any_glob(&cfg.include, name);
    }
    root.path(&format!("/sys/class/net/{name}/device")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "Inter-|   Receive                                                |  Transmit\n \
face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    \
lo: 123456     100    0    0    0     0          0         0   123456     100    0    0    0     0       0          0\n  \
eth0: 9876543210 7654321  1    2    0     0          0      1234 1234567890 2345678  3    4    0     0       0          0\n\
lxc1a2b3c: 10 1 0 0 0 0 0 0 20 2 0 0 0 0 0 0\n";

    #[test]
    fn parses_counters() {
        let v = parse_net_dev(DEV);
        assert_eq!(v.len(), 3);
        let e = &v[1];
        assert_eq!(e.name, "eth0");
        assert_eq!(e.rx_bytes, 9876543210);
        assert_eq!(e.rx_errors, 1);
        assert_eq!(e.rx_dropped, 2);
        assert_eq!(e.tx_bytes, 1234567890);
        assert_eq!(e.tx_errors, 3);
        assert_eq!(e.tx_dropped, 4);
        assert_eq!(v[2].name, "lxc1a2b3c");
    }

    #[test]
    fn include_and_exclude_globs() {
        let root = Root::new("/nonexistent");
        let cfg = NetConfig { include: vec!["eth*".into()], exclude: vec!["eth9".into()] };
        assert!(wanted(&root, &cfg, "eth0"));
        assert!(!wanted(&root, &cfg, "eth9"));
        assert!(!wanted(&root, &cfg, "wlan0"));
        // No include list and no /sys entry: not a physical NIC.
        let cfg = NetConfig::default();
        assert!(!wanted(&root, &cfg, "eth0"));
    }
}
