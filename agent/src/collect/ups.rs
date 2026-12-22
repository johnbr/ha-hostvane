//! UPSes through NUT's network server, `upsd` (default `127.0.0.1:3493`).
//!
//! The agent speaks NUT's plain-text protocol itself: `LIST UPS`, then
//! `LIST VAR <ups>` for each. Neither needs a login, so there is no
//! password to configure, and nothing here can change a UPS. Talking to
//! `upsd` rather than reading the driver keeps every UPS NUT supports,
//! and a host whose `upsd` listens only on loopback still reports.
//!
//! A refused connection to the default address means NUT isn't installed:
//! that is no UPS, not an error.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::Serialize;

use crate::util::round;

pub const DEFAULT_SERVER: &str = "127.0.0.1:3493";
/// A sane bound on one `LIST VAR` answer; real UPSes report under 150.
const MAX_LINES: usize = 2000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ups {
    /// The NUT name made safe for entity ids: `cbp1500pfc`.
    pub id: String,
    /// The NUT name, as `upsc` takes it.
    pub name: String,
    pub server: String,
    pub description: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    /// `online`, `on_battery`, `low_battery`, `offline` (the driver lost the
    /// UPS) or `unknown`.
    pub status: &'static str,
    /// `ups.status` as NUT reports it: `OL CHRG`, `OB DISCHRG LB`, ...
    pub flags: Vec<String>,
    pub charging: bool,
    pub replace_battery: bool,
    pub overload: bool,
    pub bypass: bool,
    /// Percent.
    pub charge: Option<f64>,
    /// Seconds of runtime left at the present load.
    pub runtime: Option<f64>,
    /// Percent of rated load.
    pub load: Option<f64>,
    /// Watts out: `ups.realpower`, else load × `ups.realpower.nominal`.
    pub power: Option<f64>,
    pub power_nominal: Option<f64>,
    pub input_voltage: Option<f64>,
    pub output_voltage: Option<f64>,
    pub battery_voltage: Option<f64>,
    pub input_frequency: Option<f64>,
    pub temperature: Option<f64>,
    pub test_result: Option<String>,
    pub alarm: Option<String>,
    /// Why this UPS needs attention, empty when it doesn't.
    pub problems: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub upses: Vec<Ups>,
    pub error: Option<String>,
}

fn num(vars: &BTreeMap<String, String>, key: &str) -> Option<f64> {
    vars.get(key)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn text(vars: &BTreeMap<String, String>, key: &str) -> Option<String> {
    vars.get(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// `CBP1500PFC` → `cbp1500pfc`; anything but `[a-z0-9]` becomes `_`.
pub fn slug(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() { "ups".into() } else { s }
}

/// Turn one UPS's variables into a reading. No variables at all means
/// `upsd` answered `ERR DATA-STALE` / `DRIVER-NOT-CONNECTED` for it.
pub fn summarize(name: &str, server: &str, description: Option<String>, vars: &BTreeMap<String, String>) -> Ups {
    let flags: Vec<String> =
        vars.get("ups.status").map(|s| s.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    let has = |f: &str| flags.iter().any(|x| x == f);
    let status = if vars.is_empty() {
        "offline"
    } else if has("LB") {
        "low_battery"
    } else if has("OB") {
        "on_battery"
    } else if has("OL") {
        "online"
    } else if has("OFF") {
        "offline"
    } else {
        "unknown"
    };
    let charger = text(vars, "battery.charger.status").unwrap_or_default();
    let charging = has("CHRG") || charger.eq_ignore_ascii_case("charging");
    let load = num(vars, "ups.load");
    let power_nominal = num(vars, "ups.realpower.nominal");
    let power =
        num(vars, "ups.realpower").or_else(|| Some(round(load? * power_nominal? / 100.0, 0))).map(|w| round(w, 0));
    let test_result = text(vars, "ups.test.result");
    let alarm = text(vars, "ups.alarm");
    let mut problems = Vec::new();
    match status {
        "offline" => problems.push("not reporting".to_string()),
        "low_battery" => problems.push("battery low".to_string()),
        "on_battery" => problems.push("on battery".to_string()),
        _ => {}
    }
    if has("RB") {
        problems.push("replace battery".into());
    }
    if has("OVER") {
        problems.push("overloaded".into());
    }
    if has("BYPASS") {
        problems.push("on bypass".into());
    }
    if let Some(a) = &alarm {
        problems.push(format!("alarm: {a}"));
    }
    if let Some(t) = &test_result {
        let l = t.to_ascii_lowercase();
        if l.contains("fail") || l.contains("warning") || l.contains("error") {
            problems.push(format!("self-test: {t}"));
        }
    }
    Ups {
        id: slug(name),
        name: name.to_string(),
        server: server.to_string(),
        description: description.filter(|d| !d.is_empty() && d != "Unavailable" && d != "Description unavailable"),
        manufacturer: text(vars, "device.mfr").or_else(|| text(vars, "ups.mfr")),
        model: text(vars, "device.model").or_else(|| text(vars, "ups.model")),
        status,
        charging,
        replace_battery: has("RB"),
        overload: has("OVER"),
        bypass: has("BYPASS"),
        flags,
        charge: num(vars, "battery.charge"),
        runtime: num(vars, "battery.runtime"),
        load,
        power,
        power_nominal,
        input_voltage: num(vars, "input.voltage"),
        output_voltage: num(vars, "output.voltage"),
        battery_voltage: num(vars, "battery.voltage"),
        input_frequency: num(vars, "input.frequency"),
        temperature: num(vars, "ups.temperature").or_else(|| num(vars, "battery.temperature")),
        test_result,
        alarm,
        problems,
    }
}

/// Split one protocol line into words, honouring NUT's quoting
/// (`"a \"b\" c"` is one word, `\\` a backslash).
pub fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut esc, mut any) = (false, false, false);
    for c in line.chars() {
        if esc {
            cur.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            quoted = !quoted;
            any = true;
        } else if c.is_whitespace() && !quoted {
            if any || !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                any = false;
            }
        } else {
            cur.push(c);
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Conn {
    fn open(server: &str, timeout: Duration) -> std::io::Result<Conn> {
        let mut last = std::io::Error::other("no address");
        for addr in server.to_socket_addrs()? {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(s) => {
                    s.set_read_timeout(Some(timeout))?;
                    s.set_write_timeout(Some(timeout))?;
                    let writer = s.try_clone()?;
                    return Ok(Conn { reader: BufReader::new(s), writer });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Send `cmd`, then collect the `BEGIN LIST …` / `END LIST …` body.
    /// `Ok(Err(code))` is NUT's own `ERR <code>` answer.
    fn list(&mut self, cmd: &str) -> std::io::Result<Result<Vec<Vec<String>>, String>> {
        self.writer.write_all(format!("{cmd}\n").as_bytes())?;
        let mut rows = Vec::new();
        let mut line = String::new();
        let mut begun = false;
        for _ in 0..MAX_LINES {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "upsd closed the connection"));
            }
            let w = words(line.trim_end());
            match w.first().map(String::as_str) {
                Some("ERR") => return Ok(Err(w.get(1).cloned().unwrap_or_else(|| "UNKNOWN".into()))),
                Some("BEGIN") => begun = true,
                Some("END") if begun => return Ok(Ok(rows)),
                _ if begun => rows.push(w),
                _ => {}
            }
        }
        Err(std::io::Error::other("answer too long"))
    }
}

/// One `upsd`: every UPS it serves, minus `exclude`d names.
fn read_server(server: &str, timeout: Duration, exclude: &[String]) -> Result<Vec<Ups>, String> {
    let mut c = Conn::open(server, timeout).map_err(|e| format!("{server}: {e}"))?;
    let names = match c.list("LIST UPS").map_err(|e| format!("{server}: {e}"))? {
        Ok(rows) => rows,
        Err(code) => return Err(format!("{server}: LIST UPS: {code}")),
    };
    let mut out = Vec::new();
    for row in names {
        // UPS <name> "<description>"
        let (Some(name), desc) = (row.get(1), row.get(2).cloned()) else { continue };
        if exclude.iter().any(|x| x == name) {
            continue;
        }
        let vars = match c.list(&format!("LIST VAR {name}")).map_err(|e| format!("{server}: {e}"))? {
            Ok(rows) => rows
                .into_iter()
                .filter(|r| r.len() >= 4 && r[0] == "VAR")
                .map(|mut r| (r.swap_remove(2), r.pop().unwrap_or_default()))
                .collect(),
            // DATA-STALE, DRIVER-NOT-CONNECTED: the UPS is configured but
            // its driver has lost it.
            Err(_) => BTreeMap::new(),
        };
        out.push(summarize(name, server, desc, &vars));
    }
    let _ = c.writer.write_all(b"LOGOUT\n");
    Ok(out)
}

pub struct UpsCollector {
    servers: Vec<String>,
    exclude: Vec<String>,
    timeout: Duration,
    last: BTreeMap<String, &'static str>,
}

impl UpsCollector {
    pub fn new(servers: Vec<String>, exclude: Vec<String>, timeout: f64) -> Self {
        UpsCollector { servers, exclude, timeout: Duration::from_secs_f64(timeout), last: BTreeMap::new() }
    }

    /// Read every server. Ids stay unique when two servers share a name.
    pub fn collect(&mut self) -> Report {
        let mut r = Report::default();
        let mut errors = Vec::new();
        for s in &self.servers {
            match read_server(s, self.timeout, &self.exclude) {
                Ok(list) => r.upses.extend(list),
                // NUT not installed on this host: say nothing.
                Err(e) if s == DEFAULT_SERVER && e.contains("refused") => {}
                Err(e) => errors.push(e),
            }
        }
        let mut seen = BTreeMap::<String, u32>::new();
        for u in &mut r.upses {
            let n = seen.entry(u.id.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                u.id = format!("{}_{n}", u.id);
            }
        }
        if !errors.is_empty() {
            r.error = Some(errors.join("; "));
        }
        r
    }

    /// Status changes since the last reading, as `name: from → to`. The
    /// first reading reports nothing.
    pub fn changes(&mut self, upses: &[Ups]) -> Vec<String> {
        let first = self.last.is_empty();
        let mut out = Vec::new();
        let mut now = BTreeMap::new();
        for u in upses {
            if let Some(prev) = self.last.get(&u.id)
                && *prev != u.status
            {
                out.push(format!("{}: {prev} → {}", u.name, u.status));
            }
            now.insert(u.id.clone(), u.status);
        }
        self.last = now;
        if first { Vec::new() } else { out }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn words_honour_quotes() {
        assert_eq!(words(r#"VAR ups ups.status "OL CHRG""#), ["VAR", "ups", "ups.status", "OL CHRG"]);
        assert_eq!(words(r#"UPS a "say \"hi\" \\ ok""#), ["UPS", "a", r#"say "hi" \ ok"#]);
        assert_eq!(words(r#"VAR a x """#), ["VAR", "a", "x", ""]);
    }

    #[test]
    fn online_line_interactive() {
        let v = vars(&[
            ("ups.status", "OL"),
            ("battery.charge", "100"),
            ("battery.runtime", "1163"),
            ("battery.charger.status", "resting"),
            ("ups.load", "33"),
            ("ups.realpower", "346"),
            ("ups.realpower.nominal", "1080"),
            ("input.voltage", "121.3"),
            ("battery.voltage", "38.5"),
            ("device.mfr", "EATON"),
            ("device.model", "Eaton 5SC 1500"),
            ("ups.test.result", "Done and passed"),
        ]);
        let u = summarize("5SC1500", DEFAULT_SERVER, Some("Description unavailable".into()), &v);
        assert_eq!(u.id, "5sc1500");
        assert_eq!(u.status, "online");
        assert!(!u.charging);
        assert_eq!(u.power, Some(346.0));
        assert_eq!(u.model.as_deref(), Some("Eaton 5SC 1500"));
        assert_eq!(u.description, None);
        assert!(u.problems.is_empty(), "{:?}", u.problems);
    }

    #[test]
    fn power_from_load_and_states() {
        let u = summarize(
            "a",
            "s",
            None,
            &vars(&[("ups.status", "OL CHRG"), ("ups.load", "15"), ("ups.realpower.nominal", "1000")]),
        );
        assert_eq!((u.status, u.charging, u.power), ("online", true, Some(150.0)));
        let u = summarize("a", "s", None, &vars(&[("ups.status", "OB DISCHRG")]));
        assert_eq!((u.status, u.problems.as_slice()), ("on_battery", ["on battery".to_string()].as_slice()));
        let u = summarize("a", "s", None, &vars(&[("ups.status", "OB DISCHRG LB")]));
        assert_eq!(u.status, "low_battery");
        let u =
            summarize("a", "s", None, &vars(&[("ups.status", "OL RB OVER"), ("ups.test.result", "Done and warning")]));
        assert_eq!(u.problems, ["replace battery", "overloaded", "self-test: Done and warning"]);
        assert!(u.replace_battery && u.overload);
        let u = summarize("a", "s", None, &BTreeMap::new());
        assert_eq!((u.status, u.problems.as_slice()), ("offline", ["not reporting".to_string()].as_slice()));
    }

    #[test]
    fn changes_skip_the_first_reading() {
        let mut c = UpsCollector::new(vec![], vec![], 1.0);
        let on = summarize("A", "s", None, &vars(&[("ups.status", "OL")]));
        let ob = summarize("A", "s", None, &vars(&[("ups.status", "OB")]));
        assert!(c.changes(std::slice::from_ref(&on)).is_empty());
        assert!(c.changes(std::slice::from_ref(&on)).is_empty());
        assert_eq!(c.changes(std::slice::from_ref(&ob)), ["A: online → on_battery"]);
    }

    /// A fake upsd: answers LIST UPS / LIST VAR the way NUT does.
    #[test]
    fn talks_to_upsd() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            let mut line = String::new();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let reply = match line.trim() {
                    "LIST UPS" => "BEGIN LIST UPS\nUPS rack \"Rack UPS\"\nUPS gone \"Unplugged\"\nEND LIST UPS\n".into(),
                    "LIST VAR rack" => "BEGIN LIST VAR rack\nVAR rack ups.status \"OB DISCHRG\"\nVAR rack battery.charge \"87\"\nVAR rack device.model \"Back-UPS 900\"\nEND LIST VAR rack\n".to_string(),
                    "LIST VAR gone" => "ERR DATA-STALE\n".to_string(),
                    "LOGOUT" => break,
                    _ => "ERR UNKNOWN-COMMAND\n".to_string(),
                };
                w.write_all(reply.as_bytes()).unwrap();
            }
        });
        let mut c = UpsCollector::new(vec![addr], vec![], 2.0);
        let r = c.collect();
        t.join().unwrap();
        assert_eq!(r.error, None);
        assert_eq!(r.upses.len(), 2);
        let rack = &r.upses[0];
        assert_eq!((rack.id.as_str(), rack.status, rack.charge), ("rack", "on_battery", Some(87.0)));
        assert_eq!(rack.description.as_deref(), Some("Rack UPS"));
        assert_eq!(r.upses[1].status, "offline");
    }

    #[test]
    fn unreachable_server_is_an_error_but_missing_nut_is_not() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        drop(l);
        let r = UpsCollector::new(vec![addr], vec![], 1.0).collect();
        assert!(r.error.is_some());
        assert!(r.upses.is_empty());
    }
}
