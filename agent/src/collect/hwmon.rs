//! Temperatures from `/sys/class/hwmon`, with `/sys/class/thermal` as a
//! fallback for boards that expose their CPU only as a thermal zone.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use serde::Serialize;

use crate::util::{Root, any_glob, read_trim_path, round, slug};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Temp {
    /// `<chip>_<label>`, e.g. `coretemp_package_id_0`, `nvme_composite`.
    pub id: String,
    pub chip: String,
    pub label: String,
    pub celsius: f64,
    /// True for the one reading that best represents the CPU package.
    pub cpu: bool,
}

/// Is this chip/label the CPU package reading?
fn is_cpu(chip: &str, label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    match chip {
        "coretemp" => l.starts_with("package id") || l.starts_with("physical id"),
        "k10temp" => l == "tctl" || l == "tdie",
        "zenpower" => l == "tdie",
        "cpu_thermal" | "cpu-thermal" | "soc_thermal" | "x86_pkg_temp" => true,
        _ => false,
    }
}

/// A discovered sensor: what it is, and the file its reading comes from.
#[derive(Clone, Debug)]
pub struct Sensor {
    pub temp: Temp,
    pub path: PathBuf,
}

/// Re-read known sensors. Discovery (directory walks, labels) is the costly
/// part and runs far less often; a sensor that stops answering is skipped.
pub fn read(sensors: &[Sensor]) -> Vec<Temp> {
    sensors
        .iter()
        .filter_map(|s| {
            let milli = read_trim_path(&s.path)?.parse::<i64>().ok()?;
            Some(Temp { celsius: round(milli as f64 / 1000.0, 1), ..s.temp.clone() })
        })
        .collect()
}

#[cfg(test)]
pub fn collect(root: &Root, exclude: &[String]) -> Vec<Temp> {
    discover(root, exclude).into_iter().map(|s| s.temp).collect()
}

pub fn discover(root: &Root, exclude: &[String]) -> Vec<Sensor> {
    let mut out: Vec<Sensor> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    let base = root.path("/sys/class/hwmon");
    let mut chips: Vec<_> = match fs::read_dir(&base) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
        Err(_) => Vec::new(),
    };
    // hwmonN numbering follows probe order; sort numerically so ids that need
    // a disambiguating suffix get it in a stable order.
    chips.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("hwmon"))
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    for dir in chips {
        let Some(chip) = read_trim_path(&dir.join("name")) else { continue };
        let device = fs::read_link(dir.join("device"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut inputs: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("temp") && n.ends_with("_input"))
            .collect();
        inputs.sort_by_key(|n| {
            n.trim_start_matches("temp").trim_end_matches("_input").parse::<u32>().unwrap_or(u32::MAX)
        });
        for input in inputs {
            let stem = input.trim_end_matches("_input");
            let Some(raw) = read_trim_path(&dir.join(&input)) else { continue };
            let Ok(milli) = raw.parse::<i64>() else { continue };
            let label = read_trim_path(&dir.join(format!("{stem}_label"))).unwrap_or_else(|| stem.to_string());
            let mut id = format!("{}_{}", slug(&chip), slug(&label));
            if used.contains(&id) && !device.is_empty() {
                id = format!("{id}_{}", slug(&device));
            }
            let mut n = 2;
            let base_id = id.clone();
            while used.contains(&id) {
                id = format!("{base_id}_{n}");
                n += 1;
            }
            if any_glob(exclude, &id) {
                continue;
            }
            used.insert(id.clone());
            out.push(Sensor {
                temp: Temp {
                    id,
                    cpu: is_cpu(&chip, &label),
                    chip: chip.clone(),
                    label,
                    celsius: round(milli as f64 / 1000.0, 1),
                },
                path: dir.join(&input),
            });
        }
    }
    if !out.iter().any(|s| s.temp.cpu) {
        thermal_fallback(root, &mut out, &mut used, exclude);
    }
    // Only one reading is "the CPU temperature" (the first package).
    let mut seen_cpu = false;
    for t in out.iter_mut().map(|s| &mut s.temp) {
        if t.cpu {
            if seen_cpu {
                t.cpu = false;
            }
            seen_cpu = true;
        }
    }
    out
}

fn thermal_fallback(root: &Root, out: &mut Vec<Sensor>, used: &mut HashSet<String>, exclude: &[String]) {
    let Ok(rd) = fs::read_dir(root.path("/sys/class/thermal")) else { return };
    let mut zones: Vec<_> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("thermal_zone")))
        .collect();
    zones.sort();
    for z in zones {
        let Some(kind) = read_trim_path(&z.join("type")) else { continue };
        if !is_cpu(&kind, "") {
            continue;
        }
        let Some(milli) = read_trim_path(&z.join("temp")).and_then(|v| v.parse::<i64>().ok()) else {
            continue;
        };
        let id = format!("thermal_{}", slug(&kind));
        if used.contains(&id) || any_glob(exclude, &id) {
            continue;
        }
        used.insert(id.clone());
        out.push(Sensor {
            temp: Temp { id, chip: "thermal".into(), label: kind, celsius: round(milli as f64 / 1000.0, 1), cpu: true },
            path: z.join("temp"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn reads_chips_labels_and_marks_one_cpu() {
        let tmp = std::env::temp_dir().join(format!("hostvane-hwmon-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let h = tmp.join("sys/class/hwmon");
        write(&h.join("hwmon0/name"), "acpitz\n");
        write(&h.join("hwmon0/temp1_input"), "27800\n");
        write(&h.join("hwmon1/name"), "coretemp\n");
        write(&h.join("hwmon1/temp1_input"), "45000\n");
        write(&h.join("hwmon1/temp1_label"), "Package id 0\n");
        write(&h.join("hwmon1/temp2_input"), "43000\n");
        write(&h.join("hwmon1/temp2_label"), "Core 0\n");
        write(&h.join("hwmon2/name"), "nvme\n");
        write(&h.join("hwmon2/temp1_input"), "38850\n");
        write(&h.join("hwmon2/temp1_label"), "Composite\n");
        write(&h.join("hwmon3/name"), "nvme\n");
        write(&h.join("hwmon3/temp1_input"), "40850\n");
        write(&h.join("hwmon3/temp1_label"), "Composite\n");

        let t = collect(&Root::new(&tmp), &["*core_0".to_string()]);
        let ids: Vec<&str> = t.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["acpitz_temp1", "coretemp_package_id_0", "nvme_composite", "nvme_composite_2"]);
        assert!(t[1].cpu && !t[0].cpu);
        assert_eq!(t[2].celsius, 38.9);
        let _ = fs::remove_dir_all(&tmp);
    }
}
