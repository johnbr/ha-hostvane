//! hostvane: a tiny Linux host metrics agent for Home Assistant.

mod caps;
mod collect;
mod config;
mod control;
mod events;
mod http;
mod prometheus;
mod server;
mod state;
mod util;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use config::{Config, DEFAULT_CONFIG};
use util::{Root, read_trim_path};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

const USAGE: &str = "\
hostvane: a tiny Linux host metrics agent for Home Assistant

usage:
  hostvane [run]   [-c FILE]            run the agent (the service does this)
  hostvane pair    [-c FILE] [--host H] print the pairing string to paste into HA
  hostvane check   [-c FILE]            sample once and print what HA would get
  hostvane notify  suspend|resume       tell HA the host is about to sleep or has
                   [-c FILE]            woken (run by the sleep hook; always exits 0)
  hostvane id      [-c FILE]            print this host's id (as HA records it)
  hostvane port    [-c FILE]            print the port HA should use
  hostvane groups  [-c FILE]            print the groups the agent's user needs to read
                                        this host's package logs (portage on Gentoo)
  hostvane caps    [-c FILE]            print the capability the agent needs to read
                                        this host's GPU (cap_perfmon for Intel)
  hostvane smart   [-c FILE] [--loop]   as root: check each disk's SMART health with
                                        smartctl for the agent to report; --loop
                                        repeats every [smart] interval
  hostvane version

  -c, --config FILE   default /etc/hostvane/hostvane.toml
";

struct Args {
    cmd: String,
    config: PathBuf,
    explicit_config: bool,
    host: Option<String>,
    arg: Option<String>,
    looping: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        cmd: "run".into(),
        config: PathBuf::from(DEFAULT_CONFIG),
        explicit_config: false,
        host: None,
        arg: None,
        looping: false,
    };
    let mut it = std::env::args().skip(1);
    let mut cmd_seen = false;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                a.config = it.next().ok_or("--config needs a file")?.into();
                a.explicit_config = true;
            }
            "--host" => a.host = Some(it.next().ok_or("--host needs a value")?),
            "--loop" => a.looping = true,
            "-h" | "--help" | "help" => a.cmd = "help".into(),
            "-V" | "--version" => a.cmd = "version".into(),
            c if !cmd_seen && !c.starts_with('-') => {
                a.cmd = c.into();
                cmd_seen = true;
            }
            c if a.cmd == "notify" && a.arg.is_none() && !c.starts_with('-') => a.arg = Some(c.into()),
            other => return Err(format!("unexpected argument: {other}")),
        }
    }
    Ok(a)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("hostvane: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match args.cmd.as_str() {
        "help" => {
            print!("{USAGE}");
            Ok(())
        }
        "version" => {
            println!("hostvane {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "notify" => {
            notify(&args);
            Ok(())
        }
        "run" | "pair" | "check" | "id" | "port" | "groups" | "caps" | "smart" => {
            match Config::load(&args.config, args.explicit_config) {
                Err(e) => Err(e),
                Ok(cfg) => match args.cmd.as_str() {
                    "run" => run(cfg),
                    "pair" => pair(&cfg, args.host.as_deref()),
                    "smart" => smart(&cfg, args.looping),
                    "id" => {
                        println!("{}", collect::system::host_id(&Root::new(&cfg.root), &cfg.state_dir));
                        Ok(())
                    }
                    "port" => {
                        println!("{}", port(&cfg));
                        Ok(())
                    }
                    "caps" => {
                        if cfg.gpu.enabled && collect::i915::present(&Root::new(&cfg.root)) {
                            println!("{}", collect::i915::CAPABILITY);
                        }
                        Ok(())
                    }
                    "groups" => {
                        if cfg.packages.enabled {
                            collect::packages::groups(&Root::new(&cfg.root)).iter().for_each(|g| println!("{g}"));
                        }
                        Ok(())
                    }
                    _ => check(&cfg),
                },
            }
        }
        other => Err(format!("unknown command: {other}\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log!("ERROR", "{e}");
            ExitCode::FAILURE
        }
    }
}

/// `hostvane smart`: smartctl needs root, the agent doesn't run as root, so
/// this writes the readings to the state directory for the agent to serve.
fn smart(cfg: &Config, looping: bool) -> Result<(), String> {
    use collect::smart;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("hostvane smart needs root: smartctl reads the disks directly".into());
    }
    if !cfg.smart.enabled {
        println!("SMART is off ([smart] enabled = false)");
        return Ok(());
    }
    std::fs::create_dir_all(&cfg.state_dir).map_err(|e| format!("{}: {e}", cfg.state_dir.display()))?;
    // One check at a time: a systemd timer and a hand-run check can overlap.
    let lock_path = cfg.state_dir.join("smart.lock");
    let lock = std::fs::File::create(&lock_path).map_err(|e| format!("{}: {e}", lock_path.display()))?;
    loop {
        // SAFETY: flock on a descriptor we own.
        let locked = unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if locked {
            let report = smart::check(cfg);
            let path = smart::write(cfg, &report)?;
            // SAFETY: as above.
            unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_UN) };
            if looping {
                if let Some(e) = &report.error {
                    log!("WARN", "{e}");
                }
            } else {
                if let Some(e) = &report.error {
                    println!("{e}");
                }
                for d in &report.disks {
                    let model = d.model.as_deref().unwrap_or("?");
                    let temp = d.temperature.map(|t| format!(", {t:.0} °C")).unwrap_or_default();
                    let state = if d.standby { " (asleep; last reading)" } else { "" };
                    let why = if d.reasons.is_empty() { String::new() } else { format!(": {}", d.reasons.join("; ")) };
                    println!("{:<10} {:<7} {model}{temp}{state}{why}", d.name, d.status);
                }
                println!("Wrote {}", path.display());
            }
        } else if !looping {
            return Err("another 'hostvane smart' is running".into());
        }
        if !looping {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs_f64(cfg.smart.interval));
    }
}

fn run(cfg: Config) -> Result<(), String> {
    // SAFETY: the handler only stores to an atomic, which is signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let cfg = Arc::new(cfg);
    let root = Root::new(&cfg.root);
    // First of all: what the agent may start with a capability for, and then
    // without it, before there is another thread or anything to connect to.
    let intel = intel_counters(&cfg, &root)?;
    state::ensure_dir(&cfg.state_dir)?;
    let token = state::token(&cfg.state_dir, true)?;
    let identity = collect::identity(&root, &cfg.state_dir);

    let listeners = server::bind(&cfg.listen)?;
    if !cfg.tls && !server::all_loopback(&listeners) {
        return Err("tls = false is only allowed when every listen address is loopback".into());
    }
    let tls = if cfg.tls { Some(state::tls(&cfg, &identity.hostname, true)?) } else { None };

    let shared = Arc::new(shared_for(&cfg, &root, identity, cfg.sample_interval));
    shared.events.push("started", None);
    // A marker left by a shutdown that never finished must not label the
    // next plain service stop.
    let _ = std::fs::remove_file(stop_marker(&cfg));
    match control::bind(&cfg.control_socket) {
        Ok(l) => {
            let ev = shared.events.clone();
            std::thread::Builder::new()
                .name("control".into())
                .stack_size(128 * 1024)
                .spawn(move || control::serve(l, ev))
                .map_err(|e| format!("spawn control: {e}"))?;
        }
        // Sleep hooks then can't announce a suspend; HA sees the host go
        // offline instead. Everything else works.
        Err(e) => log!("WARN", "{e}; suspend announcements are disabled"),
    }
    // Fill both collectors before the first request can arrive, so /v1/info
    // has an inventory from the start.
    {
        let mut c = collect::FastCollector::new(root.clone(), &cfg);
        if let (Some(s), load, mem) = c.sample() {
            collect::record(&shared, s, load, mem);
        }
    }
    let spawn = |name: &str, f: fn(Arc<collect::Shared>, Root, Arc<Config>, &'static AtomicBool)| {
        let (sh, r, c) = (shared.clone(), root.clone(), cfg.clone());
        std::thread::Builder::new()
            .name(name.into())
            .stack_size(256 * 1024)
            .spawn(move || f(sh, r, c, &STOP))
            .map_err(|e| format!("spawn {name}: {e}"))
    };
    let mut slow = collect::SlowCollector::new(root.clone(), cfg.clone());
    shared.set_slow(slow.collect());
    {
        let (sh, interval) = (shared.clone(), cfg.slow_interval);
        std::thread::Builder::new()
            .name("slow".into())
            .stack_size(256 * 1024)
            .spawn(move || collect::slow_loop(sh, slow, interval, &STOP))
            .map_err(|e| format!("spawn slow: {e}"))?;
    }
    if cfg.processes.enabled {
        spawn("procs", collect::proc_loop)?;
    }
    if cfg.gpu.enabled {
        if let Some(e) = &intel.error {
            log!("WARN", "{e}");
        }
        let c = collect::gpu::GpuCollector::new(root.clone(), cfg.gpu.nvidia_smi.clone(), intel);
        let (sh, interval) = (shared.clone(), cfg.gpu.interval);
        std::thread::Builder::new()
            .name("gpu".into())
            .stack_size(256 * 1024)
            .spawn(move || collect::gpu_loop(sh, c, interval, &STOP))
            .map_err(|e| format!("spawn gpu: {e}"))?;
    }
    if cfg.ups.enabled {
        spawn("ups", collect::ups_loop)?;
    }
    if cfg.packages.enabled {
        spawn("packages", collect::package_loop)?;
    }
    spawn("fast", |sh, r, c, stop| {
        // The first sample was taken above; start one interval later.
        std::thread::sleep(std::time::Duration::from_secs_f64(c.sample_interval));
        collect::fast_loop(sh, r, c, stop)
    })?;

    let addrs: Vec<String> = listeners.iter().filter_map(|l| l.local_addr().ok()).map(|a| a.to_string()).collect();
    log!(
        "INFO",
        "hostvane {} on {} host {} ({}), listening on {} ({}); `hostvane pair` prints the pairing string",
        env!("CARGO_PKG_VERSION"),
        shared.identity.kernel,
        shared.identity.hostname,
        shared.identity.host_id,
        addrs.join(", "),
        tls.as_ref().map(|t| format!("TLS, {}", t.fingerprint)).unwrap_or_else(|| "plain HTTP".into()),
    );
    let api = Arc::new(server::Api { shared, token });
    let events = api.shared.events.clone();
    server::serve(listeners, api, tls.map(|t| t.config), &STOP);
    let reason = stop_reason(&root, &stop_marker(&cfg));
    log!("INFO", "stopping ({reason})");
    // Let HA's long-poll hear why before the process goes. The connection
    // threads are still running; only the accept loop has ended.
    let seq = events.push("stopping", Some(reason.into()));
    events.wait_delivered(seq, control::DELIVERY_WAIT);
    let _ = std::fs::remove_file(&cfg.control_socket);
    Ok(())
}

/// Where the OpenRC init script records why the machine is going down.
fn stop_marker(cfg: &Config) -> PathBuf {
    cfg.control_socket.parent().map_or_else(|| PathBuf::from("/run/hostvane"), Path::to_path_buf).join("stop-reason")
}

/// Why the agent is being stopped: the whole machine going down, or just
/// the service.
fn stop_reason(root: &Root, marker: &Path) -> &'static str {
    // OpenRC's init script leaves the reason here (contrib/openrc): a reboot
    // ALSO goes to the "shutdown" runlevel, marked only by RC_REBOOT=YES in
    // the init script's environment, so softlevel alone reads every reboot
    // as a shutdown.
    match read_trim_path(marker).as_deref() {
        Some("reboot") => return "reboot",
        Some("shutdown") => return "shutdown",
        _ => {}
    }
    // Older init scripts: OpenRC records the runlevel it is changing to.
    match root.read_trim("/run/openrc/softlevel").as_deref() {
        Some("reboot") => return "reboot",
        Some("shutdown") => return "shutdown",
        _ => {}
    }
    // systemd: systemd-user-sessions creates /run/nologin as the system goes
    // down; reboot and power-off can't be told apart from here.
    if root.path("/run/systemd/system").is_dir() && root.path("/run/nologin").exists() {
        return "shutdown";
    }
    "service"
}

fn notify(args: &Args) {
    let event = args.arg.as_deref().unwrap_or("");
    if event != "suspend" && event != "resume" {
        eprintln!("hostvane notify: expected suspend or resume");
        return;
    }
    let socket = Config::load(&args.config, args.explicit_config)
        .map(|c| c.control_socket)
        .unwrap_or_else(|_| Config::default().control_socket);
    let reply = control::notify(&socket, event);
    if reply.starts_with("ok") {
        println!("hostvane: {event}: {reply}");
    } else {
        eprintln!("hostvane: {event}: {reply}");
    }
}

fn pair(cfg: &Config, host: Option<&str>) -> Result<(), String> {
    let token = state::token(&cfg.state_dir, false)
        .map_err(|e| format!("{e}\n(run this as root or the hostvane user, after the agent has started once)"))?;
    let fp = if cfg.tls {
        let hostname = collect::system::uname().nodename;
        Some(state::tls(cfg, &hostname, false)?.fingerprint)
    } else {
        None
    };
    let port = port(cfg);
    let host = match host {
        Some(h) => h.to_string(),
        None => {
            state::primary_ip().map(|ip| ip.to_string()).ok_or("could not work out this host's address; pass --host")?
        }
    };
    println!("{}", state::pairing_string(&host, port, &token, fp.as_deref()));
    Ok(())
}

/// The port of the first listen address, as HA should dial it.
fn port(cfg: &Config) -> u16 {
    cfg.listen
        .first()
        .and_then(|a| a.rsplit_once(':'))
        .and_then(|(_, p)| p.parse().ok())
        .unwrap_or(config::DEFAULT_PORT)
}

/// Open the Intel GPU's counters, then drop the capability that took.
fn intel_counters(cfg: &Config, root: &Root) -> Result<collect::i915::Counters, String> {
    let c = if cfg.gpu.enabled && collect::i915::present(root) {
        // Without it, opening them fails and says what is missing.
        let _ = caps::take_up();
        collect::i915::Counters::open(root)
    } else {
        Default::default()
    };
    caps::drop_all().map_err(|e| format!("could not give up the agent's capabilities: {e}"))?;
    Ok(c)
}

fn check(cfg: &Config) -> Result<(), String> {
    let root = Root::new(&cfg.root);
    let intel = intel_counters(cfg, &root)?;
    let mut gpu = collect::gpu::GpuCollector::new(root.clone(), cfg.gpu.nvidia_smi.clone(), intel);
    gpu.restart(collect::gpu::Pace::Regular);
    let shared = shared_for(cfg, &root, collect::identity(&root, &std::env::temp_dir()), 1.0);
    let mut c = collect::FastCollector::new(root.clone(), cfg);
    let mut pc = collect::procs::ProcessCollector::new(root.clone(), cfg.processes.clone());
    if cfg.processes.enabled {
        pc.scan();
    }
    for i in 0..2 {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        if let (Some(s), load, mem) = c.sample() {
            collect::record(&shared, s, load, mem);
        }
    }
    shared.set_slow(collect::SlowCollector::new(root.clone(), Arc::new(cfg.clone())).collect());
    if cfg.processes.enabled {
        shared.set_procs(pc.scan().snapshot);
    }
    if cfg.gpu.enabled {
        let gpus = gpu.collect(collect::gpu::Pace::Regular);
        shared.set_gpu(collect::GpuState { gpus, error: gpu.error.clone(), updated_mono: Some(util::monotonic()) });
    }
    if cfg.packages.enabled {
        shared.set_packages(collect::packages::PackageCollector::new(root.clone()).collect());
    }
    let out = serde_json::json!({ "info": shared.info(), "metrics": shared.metrics(2.0) });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    Ok(())
}

fn shared_for(cfg: &Config, root: &Root, identity: collect::Identity, interval: f64) -> collect::Shared {
    let mut sh = collect::Shared::new(identity, interval);
    sh.top = cfg.processes.top;
    sh.psi_status = collect::psi::status(root);
    sh.processes_enabled = cfg.processes.enabled;
    sh.prometheus = cfg.prometheus;
    sh
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reboot_marker_beats_the_shutdown_runlevel() {
        let dir = std::env::temp_dir().join(format!("hv-stop-{}", std::process::id()));
        fs::create_dir_all(dir.join("run/openrc")).unwrap();
        fs::write(dir.join("run/openrc/softlevel"), "shutdown").unwrap();
        let root = Root::new(&dir);
        let marker = dir.join("stop-reason");
        assert_eq!(stop_reason(&root, &marker), "shutdown");
        fs::write(&marker, "reboot\n").unwrap();
        assert_eq!(stop_reason(&root, &marker), "reboot");
        fs::remove_file(&marker).unwrap();
        fs::write(dir.join("run/openrc/softlevel"), "default").unwrap();
        assert_eq!(stop_reason(&root, &marker), "service");
        fs::remove_dir_all(&dir).unwrap();
    }
}
