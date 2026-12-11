//! A local Unix socket for the sleep hooks: `hostvane notify suspend|resume`.
//!
//! The hook runs as root just before the machine sleeps, so it has a second
//! or two at most. It sends one line; the agent records the event, waits up
//! to [`DELIVERY_WAIT`] for Home Assistant's long-poll to carry it off, and
//! replies `ok delivered` or `ok undelivered`. The hook exits 0 either way:
//! nothing here may delay or stop a suspend.
//!
//! Only root and the agent's own user may send: anyone else could otherwise
//! make HA believe the host is asleep.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::events::Events;
use crate::log;

pub const DELIVERY_WAIT: Duration = Duration::from_millis(1500);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

/// Bind the socket, replacing a stale one from a previous run.
pub fn bind(path: &Path) -> Result<UnixListener, String> {
    if let Some(dir) = path.parent()
        && !dir.is_dir()
    {
        return Err(format!("control socket directory {} does not exist", dir.display()));
    }
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path).map_err(|e| format!("control socket {}: {e}", path.display()))?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    Ok(l)
}

fn peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for writes of the sizes passed.
    let rc = unsafe {
        libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len)
    };
    (rc == 0).then_some(cred.uid)
}

pub fn serve(listener: UnixListener, events: Arc<Events>) {
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    for conn in listener.incoming() {
        let Ok(mut s) = conn else { continue };
        let uid = peer_uid(&s);
        if uid != Some(0) && uid != Some(me) {
            let _ = s.write_all(b"error not allowed\n");
            continue;
        }
        let _ = s.set_read_timeout(Some(CLIENT_TIMEOUT));
        let _ = s.set_write_timeout(Some(CLIENT_TIMEOUT));
        let mut line = String::new();
        // One short line; anything longer is not ours.
        if BufReader::new((&s).take(64)).read_line(&mut line).is_err() {
            continue;
        }
        let reply = handle(line.trim(), &events);
        let _ = s.write_all(reply.as_bytes());
    }
}

fn handle(cmd: &str, events: &Events) -> String {
    let seq = match cmd {
        "suspend" => Some(events.push("suspend", None)),
        "resume" => events.resumed(None),
        "ping" => return "ok\n".into(),
        _ => return "error unknown command\n".into(),
    };
    let Some(seq) = seq else { return "ok duplicate\n".into() };
    log!("INFO", "{cmd} (from the sleep hook)");
    if events.wait_delivered(seq, DELIVERY_WAIT) { "ok delivered\n".into() } else { "ok undelivered\n".into() }
}

/// The client side, for `hostvane notify`. Never fails the caller: prints
/// what happened and returns.
pub fn notify(path: &Path, cmd: &str) -> String {
    let mut s = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(e) => return format!("agent not reachable at {}: {e}", path.display()),
    };
    let _ = s.set_read_timeout(Some(CLIENT_TIMEOUT));
    let _ = s.set_write_timeout(Some(CLIENT_TIMEOUT));
    if let Err(e) = s.write_all(format!("{cmd}\n").as_bytes()) {
        return format!("send failed: {e}");
    }
    let mut reply = String::new();
    match BufReader::new(&s).read_line(&mut reply) {
        Ok(_) => reply.trim().to_string(),
        Err(e) => format!("no reply: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("hostvane-ctl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.sock");
        let l = bind(&path).unwrap();
        let ev = Arc::new(Events::new());
        let e2 = ev.clone();
        std::thread::spawn(move || serve(l, e2));
        assert_eq!(notify(&path, "ping"), "ok");
        // Nobody is long-polling, so the suspend is recorded but undelivered.
        assert_eq!(notify(&path, "suspend"), "ok undelivered");
        assert_eq!(notify(&path, "bogus"), "error unknown command");
        let b = ev.wait(None, 0, Duration::ZERO);
        assert_eq!(b.events.iter().map(|e| e.event).collect::<Vec<_>>(), ["suspend"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
