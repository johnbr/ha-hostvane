//! Disk health (SMART) from smartctl.
//!
//! Reading SMART needs root, and the agent runs unprivileged, so the work is
//! split in two. `hostvane smart`, run as root by a systemd timer or its own
//! OpenRC service (`--loop`), runs smartctl on each physical disk and writes
//! a short summary to `<state_dir>/smart.json`. The agent only reads that
//! file. smartctl is asked not to wake a disk in standby (`-n standby`): such
//! a disk keeps its last reading, marked `standby`.
//!
//! The verdict (`ok`, `warn`, `fail`, plus the reasons) uses the drive's own
//! data only, so it means the same on any host:
//!
//! - fail: the drive's overall SMART check failed; an attribute is failing
//!   now; pending or offline-uncorrectable sectors; the last self-test
//!   failed; an NVMe critical warning other than temperature.
//! - warn: reallocated sectors; interface CRC errors; NVMe media errors;
//!   NVMe wear at 90 % or more, or spare below its threshold; over the
//!   drive's own temperature limit (or 55 °C for a disk, 70 °C for an SSD
//!   when it states none).
//!
//! An aborted or interrupted self-test is not a failure: a host that
//! suspends or reboots aborts them routinely.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::util::{Root, any_glob, round, wall};

pub const FILE: &str = "smart.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SelfTest {
    /// `Short`, `Extended`, `Short offline`, ...
    pub kind: String,
    /// smartctl's own wording: `Completed without error`, ...
    pub status: String,
    /// `None` for a test that was aborted or is still running.
    pub passed: Option<bool>,
    /// Power-on hours since the test ran.
    pub hours_ago: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SmartDisk {
    /// Kernel name, as in `disks`: `sda`, `nvme0n1`.
    pub name: String,
    pub model: Option<String>,
    /// `nvme`, `ssd`, `hdd` or `unknown`.
    pub kind: String,
    pub capacity: Option<u64>,
    /// The drive's overall SMART self-assessment.
    pub passed: Option<bool>,
    pub temperature: Option<f64>,
    /// The temperature the drive itself calls too hot, when it says.
    pub temperature_limit: Option<f64>,
    pub power_on_hours: Option<u64>,
    /// Rated endurance used, percent (NVMe, and SSDs that report it).
    pub wear_percent: Option<f64>,
    pub available_spare: Option<f64>,
    pub reallocated: Option<u64>,
    pub pending: Option<u64>,
    pub uncorrectable: Option<u64>,
    pub crc_errors: Option<u64>,
    pub media_errors: Option<u64>,
    pub critical_warning: Option<u64>,
    pub self_test: Option<SelfTest>,
    /// `ok`, `warn`, `fail`, or `unknown` (asleep since the agent started
    /// checking it, say).
    pub status: String,
    pub reasons: Vec<String>,
    /// Wall-clock time of the reading.
    pub checked: f64,
    /// Asleep at the last check; the values are from `checked`.
    #[serde(default)]
    pub standby: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SmartReport {
    /// Wall-clock time of the last check.
    pub updated: f64,
    pub disks: Vec<SmartDisk>,
    /// Why there are no readings: smartctl missing, say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Seconds since `updated`, filled in by the agent when it serves the
    /// report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age: Option<f64>,
}

fn u(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().filter(|x| *x >= 0.0).map(|x| x as u64))
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// The raw value of an ATA attribute, and whether it is failing now.
fn ata_attr(v: &Value, id: u64) -> Option<(u64, bool)> {
    v["ata_smart_attributes"]["table"].as_array()?.iter().find(|a| a["id"].as_u64() == Some(id)).map(|a| {
        // Some vendors pack extra counters into the high bytes of a raw
        // value; the low 32 bits are the count for these attributes.
        let raw = u(&a["raw"]["value"]).unwrap_or(0) & 0xffff_ffff;
        (raw, a["when_failed"].as_str() == Some("now"))
    })
}

fn self_test(v: &Value, poh: Option<u64>) -> Option<SelfTest> {
    if let Some(t) = v["nvme_self_test_log"]["table"].as_array().and_then(|t| t.first()) {
        let code = t["self_test_result"]["value"].as_u64()?;
        let passed = match code {
            0 => Some(true),
            5..=7 => Some(false),
            _ => None,
        };
        return Some(SelfTest {
            kind: t["self_test_code"]["string"].as_str().unwrap_or("").into(),
            status: t["self_test_result"]["string"].as_str().unwrap_or("").into(),
            passed,
            hours_ago: poh.zip(u(&t["power_on_hours"])).map(|(now, then)| now.saturating_sub(then)),
        });
    }
    let log = &v["ata_smart_self_test_log"];
    let t = ["extended", "standard"].iter().find_map(|k| log[k]["table"].as_array().and_then(|t| t.first()))?;
    // smartctl sets `passed` only for a completed or failed test.
    let passed = t["status"]["passed"].as_bool();
    // The ATA log stores hours in 16 bits, so it wraps every 65,536.
    let hours_ago = poh.zip(u(&t["lifetime_hours"])).map(|(now, then)| (now.wrapping_sub(then)) % 65536);
    Some(SelfTest {
        kind: t["type"]["string"].as_str().unwrap_or("").into(),
        status: t["status"]["string"].as_str().unwrap_or("").into(),
        passed,
        hours_ago,
    })
}

/// Did smartctl leave the disk asleep rather than read it?
pub fn in_standby(v: &Value) -> bool {
    let exit = v["smartctl"]["exit_status"].as_u64().unwrap_or(0);
    exit & 2 != 0
        && v["smartctl"]["messages"].as_array().is_some_and(|m| {
            m.iter().any(|x| {
                let s = x["string"].as_str().unwrap_or("").to_ascii_uppercase();
                s.contains("STANDBY") || s.contains("SLEEP")
            })
        })
}

/// One disk's reading from `smartctl --json -x`, or `None` when smartctl
/// got nothing useful from it (no SMART, or a bridge it can't see through).
pub fn summarize(name: &str, v: &Value, now: f64) -> Option<SmartDisk> {
    let model = v["model_name"].as_str().or(v["scsi_model_name"].as_str()).map(|s| s.trim().to_string());
    let passed = v["smart_status"]["passed"].as_bool();
    if model.is_none() && passed.is_none() {
        return None;
    }
    let nvme = v["device"]["protocol"].as_str() == Some("NVMe") || v["nvme_smart_health_information_log"].is_object();
    let rot = u(&v["rotation_rate"]);
    let kind = if nvme {
        "nvme"
    } else {
        match rot {
            Some(0) => "ssd",
            Some(_) => "hdd",
            None => "unknown",
        }
    };
    let poh = u(&v["power_on_time"]["hours"]);
    let nv = &v["nvme_smart_health_information_log"];
    let temperature = f(&v["temperature"]["current"]).or_else(|| f(&nv["temperature"]));
    let temperature_limit = f(&v["temperature"]["op_limit_max"])
        .or_else(|| f(&v["nvme_composite_temperature_threshold"]["warning"]))
        .filter(|t| *t > 0.0);
    let wear = f(&nv["percentage_used"]).or_else(|| f(&v["endurance_used"]["current_percent"]));
    let spare = f(&nv["available_spare"]).or_else(|| f(&v["spare_available"]["current_percent"]));
    let spare_min = f(&nv["available_spare_threshold"]).or_else(|| f(&v["spare_available"]["threshold_percent"]));
    let attr = |id| ata_attr(v, id);
    let mut d = SmartDisk {
        name: name.into(),
        model,
        kind: kind.into(),
        capacity: u(&v["user_capacity"]["bytes"]),
        passed,
        temperature,
        temperature_limit,
        power_on_hours: poh,
        wear_percent: wear,
        available_spare: spare,
        reallocated: attr(5).map(|a| a.0),
        pending: attr(197).map(|a| a.0),
        uncorrectable: attr(198).map(|a| a.0),
        crc_errors: attr(199).map(|a| a.0),
        media_errors: u(&nv["media_errors"]),
        critical_warning: u(&nv["critical_warning"]),
        self_test: self_test(v, poh),
        status: String::new(),
        reasons: Vec::new(),
        checked: now,
        standby: false,
    };
    let failing_now: Vec<String> = v["ata_smart_attributes"]["table"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter(|a| a["when_failed"].as_str() == Some("now"))
                .map(|a| a["name"].as_str().unwrap_or("attribute").replace('_', " "))
                .collect()
        })
        .unwrap_or_default();
    verdict(&mut d, &failing_now, spare_min);
    Some(d)
}

fn verdict(d: &mut SmartDisk, failing_now: &[String], spare_min: Option<f64>) {
    let mut fail = Vec::new();
    let mut warn = Vec::new();
    if d.passed == Some(false) {
        fail.push("SMART overall check failed".to_string());
    }
    for a in failing_now {
        fail.push(format!("{a} failing"));
    }
    let n = |x: Option<u64>| x.filter(|n| *n > 0);
    if let Some(n) = n(d.pending) {
        fail.push(format!("{n} pending sectors"));
    }
    if let Some(n) = n(d.uncorrectable) {
        fail.push(format!("{n} uncorrectable sectors"));
    }
    if let Some(t) = &d.self_test
        && t.passed == Some(false)
    {
        fail.push(format!("last self-test: {}", t.status));
    }
    if let Some(cw) = n(d.critical_warning) {
        // Bit 1 is temperature; the rest (spare, reliability, read-only,
        // backup) mean the drive is degrading.
        if cw & !0b10 != 0 {
            fail.push(format!("NVMe critical warning 0x{cw:02x}"));
        } else {
            warn.push("NVMe temperature warning".to_string());
        }
    }
    if let Some(n) = n(d.reallocated) {
        warn.push(format!("{n} reallocated sectors"));
    }
    if let Some(n) = n(d.crc_errors) {
        warn.push(format!("{n} interface CRC errors (cable?)"));
    }
    if let Some(n) = n(d.media_errors) {
        warn.push(format!("{n} media errors"));
    }
    if let Some(w) = d.wear_percent.filter(|w| *w >= 90.0) {
        warn.push(format!("{w:.0} % of rated endurance used"));
    }
    if let (Some(s), Some(min)) = (d.available_spare, spare_min)
        && min > 0.0
        && s <= min
    {
        warn.push(format!("spare at {s:.0} % (threshold {min:.0} %)"));
    }
    if let Some(t) = d.temperature {
        let limit = d.temperature_limit.unwrap_or(if d.kind == "hdd" { 55.0 } else { 70.0 });
        if t >= limit {
            warn.push(format!("{t:.0} °C (limit {limit:.0} °C)"));
        }
    }
    d.status = if !fail.is_empty() {
        "fail"
    } else if !warn.is_empty() {
        "warn"
    } else {
        "ok"
    }
    .into();
    fail.extend(warn);
    d.reasons = fail;
}

// ------------------------------------------------------------------ agent

/// What the agent reads: the last report, re-read only when the file
/// changes.
#[derive(Default)]
pub struct Reader {
    mtime: Option<std::time::SystemTime>,
    report: Option<SmartReport>,
}

impl Reader {
    pub fn read(&mut self, path: &Path) -> Option<SmartReport> {
        let Ok(meta) = std::fs::metadata(path) else {
            self.mtime = None;
            self.report = None;
            return None;
        };
        let mtime = meta.modified().ok();
        if mtime.is_none() || mtime != self.mtime {
            self.mtime = mtime;
            self.report = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        }
        self.report.clone()
    }
}

// ------------------------------------------------------------------ root helper

/// Physical disks: whole devices backed by hardware (`/sys/block/X/device`),
/// which leaves out md, dm, loop and zram, through the `[disks]` filters
/// and `[smart] exclude`.
pub fn devices(root: &Root, cfg: &Config) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(root.path("/sys/block"))
        .map(|rd| rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    out.retain(|n| {
        root.path(&format!("/sys/block/{n}/device")).exists()
            && super::disk::wanted(root, &cfg.disks, n)
            && !any_glob(&cfg.smart.exclude, n)
    });
    out.sort();
    out
}

/// Run `cmd`, give up after `timeout`, and return what it printed.
fn run_timeout(mut cmd: Command, timeout: Duration) -> std::io::Result<Option<Vec<u8>>> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut out = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(reader.join().ok());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One pass over every disk: the report `hostvane smart` writes.
pub fn check(cfg: &Config) -> SmartReport {
    let root = Root::new(&cfg.root);
    let path = cfg.state_dir.join(FILE);
    let prev: Option<SmartReport> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let now = wall();
    let mut report = SmartReport { updated: round(now, 0), ..Default::default() };
    let timeout = Duration::from_secs_f64(cfg.smart.timeout);
    for name in devices(&root, cfg) {
        let mut cmd = Command::new(&cfg.smart.smartctl);
        cmd.args(["--json=c", "-x", "-n", "standby"]).arg(format!("/dev/{name}"));
        let out = match run_timeout(cmd, timeout) {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                report.error = Some(format!("{} not found: install smartmontools", cfg.smart.smartctl));
                return report;
            }
            Err(e) => {
                report.error = Some(format!("{}: {e}", cfg.smart.smartctl));
                return report;
            }
        };
        let Some(out) = out else {
            crate::log!("WARN", "smartctl on /dev/{name} took over {:.0} s; skipped", cfg.smart.timeout);
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&out) else { continue };
        if in_standby(&v) {
            let last = prev.as_ref().and_then(|p| p.disks.iter().find(|d| d.name == name)).cloned();
            report.disks.push(match last {
                Some(d) => SmartDisk { standby: true, ..d },
                None => SmartDisk {
                    name: name.clone(),
                    kind: "unknown".into(),
                    status: "unknown".into(),
                    checked: round(now, 0),
                    standby: true,
                    ..Default::default()
                },
            });
            continue;
        }
        if let Some(d) = summarize(&name, &v, round(now, 0)) {
            report.disks.push(d);
        }
    }
    report
}

/// Write the report where the agent reads it: readable by the agent's user,
/// replaced atomically.
pub fn write(cfg: &Config, report: &SmartReport) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let path = cfg.state_dir.join(FILE);
    let tmp = cfg.state_dir.join(format!("{FILE}.tmp"));
    let body = serde_json::to_vec(report).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let p = format!("{}/tests/fixtures/smart/{name}.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn nvme() {
        let d = summarize("nvme0n1", &fixture("nvme"), 1.0).unwrap();
        assert_eq!(d.kind, "nvme");
        assert_eq!(d.model.as_deref(), Some("Samsung SSD 980 PRO 1TB"));
        assert_eq!(d.passed, Some(true));
        assert_eq!(d.temperature, Some(41.0));
        assert_eq!(d.temperature_limit, Some(82.0));
        assert_eq!(d.wear_percent, Some(3.0));
        assert_eq!(d.available_spare, Some(100.0));
        assert_eq!(d.media_errors, Some(0));
        let t = d.self_test.unwrap();
        assert_eq!((t.kind.as_str(), t.passed, t.hours_ago), ("Short", Some(true), Some(3)));
        assert_eq!(d.status, "ok");
        assert!(d.reasons.is_empty());
    }

    #[test]
    fn ata_through_usb() {
        let d = summarize("sda", &fixture("ata-usb"), 1.0).unwrap();
        assert_eq!(d.kind, "hdd");
        assert_eq!(d.temperature, Some(37.0));
        assert_eq!(d.temperature_limit, Some(65.0));
        assert_eq!((d.reallocated, d.pending, d.uncorrectable, d.crc_errors), (Some(0), Some(0), Some(0), Some(0)));
        // 70,489 power-on hours; the log's 16-bit 4,939 wrapped once.
        assert_eq!(d.self_test.as_ref().unwrap().hours_ago, Some(14));
        assert_eq!(d.status, "ok", "{:?}", d.reasons);
        assert!(!in_standby(&fixture("ata-usb")), "the bridge's -n note isn't standby");
    }

    fn set_attr(v: &mut Value, id: u64, raw: u64) {
        for a in v["ata_smart_attributes"]["table"].as_array_mut().unwrap() {
            if a["id"] == id {
                a["raw"]["value"] = raw.into();
            }
        }
    }

    #[test]
    fn verdicts() {
        let mut v = fixture("ata-usb");
        set_attr(&mut v, 5, 8);
        let d = summarize("sda", &v, 1.0).unwrap();
        assert_eq!((d.status.as_str(), d.reasons[0].as_str()), ("warn", "8 reallocated sectors"));

        set_attr(&mut v, 197, 2);
        let d = summarize("sda", &v, 1.0).unwrap();
        assert_eq!(d.status, "fail");
        assert_eq!(d.reasons, ["2 pending sectors", "8 reallocated sectors"]);

        let mut v = fixture("ata-usb");
        v["smart_status"]["passed"] = false.into();
        assert_eq!(summarize("sda", &v, 1.0).unwrap().status, "fail");

        let mut v = fixture("ata-usb");
        v["temperature"]["current"] = 66.into();
        assert_eq!(summarize("sda", &v, 1.0).unwrap().status, "warn");

        let mut v = fixture("nvme");
        v["nvme_smart_health_information_log"]["critical_warning"] = 0x02.into();
        assert_eq!(summarize("n", &v, 1.0).unwrap().status, "warn");
        v["nvme_smart_health_information_log"]["critical_warning"] = 0x04.into();
        assert_eq!(summarize("n", &v, 1.0).unwrap().status, "fail");

        let mut v = fixture("nvme");
        v["nvme_smart_health_information_log"]["percentage_used"] = 95.into();
        assert_eq!(summarize("n", &v, 1.0).unwrap().status, "warn");
    }

    #[test]
    fn self_test_outcomes() {
        let mut v = fixture("nvme");
        let t = &mut v["nvme_self_test_log"]["table"][0]["self_test_result"];
        t["value"] = 2.into();
        t["string"] = "Aborted: Controller Reset".into();
        let d = summarize("n", &v, 1.0).unwrap();
        assert_eq!((d.self_test.as_ref().unwrap().passed, d.status.as_str()), (None, "ok"), "an abort isn't a failure");
        v["nvme_self_test_log"]["table"][0]["self_test_result"]["value"] = 7.into();
        assert_eq!(summarize("n", &v, 1.0).unwrap().status, "fail");

        let mut v = fixture("ata-usb");
        v["ata_smart_self_test_log"]["extended"]["table"][0]["status"] =
            serde_json::json!({"value": 7, "string": "Completed: read failure", "passed": false});
        assert_eq!(summarize("sda", &v, 1.0).unwrap().status, "fail");
    }

    #[test]
    fn standby_and_nothing() {
        let v = serde_json::json!({"smartctl": {"exit_status": 2, "messages": [
            {"string": "Device is in STANDBY mode, exit(2)", "severity": "information"}]}});
        assert!(in_standby(&v));
        assert!(summarize("sdz", &v, 1.0).is_none());
        let v = serde_json::json!({"smartctl": {"exit_status": 1}});
        assert!(!in_standby(&v));
    }

    #[test]
    fn reader_rereads_on_change() {
        let dir = std::env::temp_dir().join(format!("hv-smart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config { state_dir: dir.clone(), ..Default::default() };
        let mut r = Reader::default();
        assert!(r.read(&dir.join(FILE)).is_none());
        let rep = SmartReport {
            updated: 5.0,
            disks: vec![SmartDisk { name: "sda".into(), ..Default::default() }],
            ..Default::default()
        };
        let p = write(&cfg, &rep).unwrap();
        assert_eq!(r.read(&p).unwrap().disks[0].name, "sda");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
