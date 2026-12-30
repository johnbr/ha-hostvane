//! Listening sockets, connection threads and request routing.

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::collect::{API_VERSION, Shared};
use crate::http::{ReadError, Request, Response, read_request, write_response};
use crate::log;

/// Concurrent connections served; more are closed at once. HA holds one,
/// a human with `curl` another.
const MAX_CONNECTIONS: usize = 16;
const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUESTS_PER_CONNECTION: usize = 1000;
/// Longest a `/v1/events` request is held open, seconds.
const MAX_EVENT_WAIT: f64 = 120.0;

pub struct Api {
    pub shared: Arc<Shared>,
    pub token: String,
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// Bind every configured address. `[::]` falls back to `0.0.0.0` on hosts
/// without IPv6.
pub fn bind(addrs: &[String]) -> Result<Vec<TcpListener>, String> {
    let mut out = Vec::new();
    for a in addrs {
        let sa = a
            .to_socket_addrs()
            .map_err(|e| format!("listen {a}: {e}"))?
            .next()
            .ok_or_else(|| format!("listen {a}: no usable address"))?;
        match TcpListener::bind(sa) {
            Ok(l) => out.push(l),
            Err(e) if sa.ip().is_unspecified() && sa.is_ipv6() => {
                let v4 = SocketAddr::from(([0, 0, 0, 0], sa.port()));
                log!("WARN", "listen {sa}: {e}; trying {v4}");
                out.push(TcpListener::bind(v4).map_err(|e| format!("listen {v4}: {e}"))?);
            }
            Err(e) => return Err(format!("listen {sa}: {e}")),
        }
    }
    Ok(out)
}

pub fn all_loopback(listeners: &[TcpListener]) -> bool {
    listeners.iter().all(|l| l.local_addr().map(|a| a.ip().is_loopback()).unwrap_or(false))
}

/// Accept until `stop` is set. Polls with a one-second timeout so a signal
/// is noticed promptly without a self-pipe.
pub fn serve(
    listeners: Vec<TcpListener>,
    api: Arc<Api>,
    tls: Option<Arc<rustls::ServerConfig>>,
    stop: &'static AtomicBool,
) {
    for l in &listeners {
        let _ = l.set_nonblocking(true);
    }
    let active = Arc::new(AtomicUsize::new(0));
    let mut fds: Vec<libc::pollfd> =
        listeners.iter().map(|l| libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: fds is a valid, correctly sized array of pollfd.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 1000) };
        if n <= 0 {
            continue;
        }
        for (i, pfd) in fds.iter_mut().enumerate() {
            if pfd.revents == 0 {
                continue;
            }
            pfd.revents = 0;
            while let Ok((stream, peer)) = listeners[i].accept() {
                if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let (api, tls, done) = (api.clone(), tls.clone(), active.clone());
                let spawned = std::thread::Builder::new().name("conn".into()).stack_size(256 * 1024).spawn(move || {
                    handle(stream, peer, &api, tls);
                    done.fetch_sub(1, Ordering::Relaxed);
                });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
    }
}

fn handle(stream: TcpStream, peer: SocketAddr, api: &Api, tls: Option<Arc<rustls::ServerConfig>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(FIRST_REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let tcp = match stream.try_clone() {
        Ok(t) => t,
        Err(_) => return,
    };
    let conn: Box<dyn Stream> = match tls {
        Some(cfg) => match rustls::ServerConnection::new(cfg) {
            Ok(c) => Box::new(rustls::StreamOwned::new(c, stream)),
            Err(_) => return,
        },
        None => Box::new(stream),
    };
    let mut r = BufReader::with_capacity(4096, conn);
    for served in 0..MAX_REQUESTS_PER_CONNECTION {
        let req = match read_request(&mut r) {
            Ok(req) => req,
            Err(ReadError::Closed) => return,
            Err(ReadError::Bad(status, msg)) => {
                let _ = write_response(r.get_mut(), &Response::error(status, msg), false, false);
                return;
            }
            Err(ReadError::Io(e)) => {
                if served == 0 && e.kind() != std::io::ErrorKind::UnexpectedEof {
                    // Usually a TLS handshake failure: plain HTTP to a TLS port,
                    // or a client that won't speak TLS 1.3.
                    log!("DEBUG", "{peer}: {e}");
                }
                return;
            }
        };
        let resp = route(api, &req);
        let keep = req.keep_alive && served + 1 < MAX_REQUESTS_PER_CONNECTION;
        let written = write_response(r.get_mut(), &resp, keep, req.method == "HEAD").is_ok();
        if written && let Some(seq) = resp.delivers {
            api.shared.events.delivered(seq);
        }
        if !written || !keep {
            return;
        }
        let _ = tcp.set_read_timeout(Some(IDLE_TIMEOUT));
    }
}

fn authorized(api: &Api, req: &Request) -> bool {
    let Some(h) = req.header("authorization") else { return false };
    let Some(tok) = h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")) else { return false };
    aws_lc_rs::constant_time::verify_slices_are_equal(tok.trim().as_bytes(), api.token.as_bytes()).is_ok()
}

pub fn route(api: &Api, req: &Request) -> Response {
    let get = req.method == "GET" || req.method == "HEAD";
    match req.path.as_str() {
        "/v1/health" => {
            if !get {
                return method_not_allowed("GET");
            }
            // Deliberately says nothing about the host: it is unauthenticated.
            Response::json(200, &serde_json::json!({ "status": "ok", "api": API_VERSION }))
        }
        "/v1/info" | "/v1/metrics" | "/v1/history" | "/v1/events" | "/v1/processes" | "/metrics" => {
            if !get {
                return method_not_allowed("GET");
            }
            if !authorized(api, req) {
                let mut r = Response::error(401, "missing or wrong bearer token");
                r.headers.push(("WWW-Authenticate", "Bearer realm=\"hostvane\"".into()));
                return r;
            }
            if req.path == "/v1/info" {
                Response::json(200, &api.shared.info())
            } else if req.path == "/v1/events" {
                events(api, req)
            } else if req.path == "/v1/processes" {
                processes(api, req)
            } else if req.path == "/v1/history" {
                match since_param(req, "since") {
                    Ok(since) => Response::json(200, &api.shared.history(since.unwrap_or(0.0))),
                    Err(r) => r,
                }
            } else if req.path == "/metrics" {
                if !api.shared.prometheus {
                    return Response::error(404, "not found (set prometheus = true to serve /metrics)");
                }
                let m = api.shared.metrics(window_param(req).unwrap_or(30.0));
                Response::metrics_text(200, crate::prometheus::render(&m))
            } else {
                let window = match req.param("window") {
                    None => 30.0,
                    Some(w) => match w.parse::<f64>() {
                        Ok(v) if v.is_finite() && v > 0.0 => v,
                        _ => return Response::error(400, "window must be a positive number of seconds"),
                    },
                };
                let since = match since_param(req, "history_since") {
                    Ok(s) => s,
                    Err(r) => return r,
                };
                let live = match req.param("live") {
                    None | Some("0") => false,
                    Some("1") => true,
                    Some(_) => return Response::error(400, "live must be 0 or 1"),
                };
                let mut m = if live { api.shared.metrics_live() } else { api.shared.metrics(window) };
                m.history = since.map(|s| api.shared.history(s));
                Response::json(200, &m)
            }
        }
        _ => Response::error(404, "not found"),
    }
}

/// A wall-clock time in seconds since the epoch; absent is `None`.
fn since_param(req: &Request, name: &str) -> Result<Option<f64>, Response> {
    match req.param(name).map(str::parse::<f64>) {
        None => Ok(None),
        Some(Ok(v)) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        Some(_) => Err(Response::error(400, &format!("{name} must be a time in seconds since the epoch"))),
    }
}

fn window_param(req: &Request) -> Option<f64> {
    req.param("window").and_then(|w| w.parse::<f64>().ok()).filter(|v| v.is_finite() && *v > 0.0)
}

/// `GET /v1/processes?sort=cpu|memory&state=D&limit=N`: the last scan.
fn processes(api: &Api, req: &Request) -> Response {
    if !api.shared.processes_enabled {
        return Response::error(404, "process collection is disabled ([processes] enabled = false)");
    }
    let sort = req.param("sort").unwrap_or("cpu");
    if sort != "cpu" && sort != "memory" {
        return Response::error(400, "sort must be cpu or memory");
    }
    let state = match req.param("state") {
        None => None,
        Some(s) if s.len() == 1 && s.chars().all(|c| c.is_ascii_alphabetic()) => s.chars().next(),
        Some(_) => return Response::error(400, "state must be one letter, as in ps (R, S, D, Z, ...)"),
    };
    let limit = match req.param("limit").map(str::parse::<usize>) {
        None => 50,
        Some(Ok(n)) if n > 0 => n.min(10_000),
        Some(_) => return Response::error(400, "limit must be a positive number"),
    };
    Response::json(200, &api.shared.processes(sort, state, limit))
}

/// `GET /v1/events?instance=I&since=N&timeout=S`: held open until there is
/// an event newer than `since`, or `timeout` seconds (default 55, at most
/// 120) pass.
fn events(api: &Api, req: &Request) -> Response {
    let since = match req.param("since").map(str::parse::<u64>) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return Response::error(400, "since must be an event sequence number"),
    };
    let timeout = match req.param("timeout").map(str::parse::<f64>) {
        None => 55.0,
        Some(Ok(t)) if t.is_finite() && t >= 0.0 => t.min(MAX_EVENT_WAIT),
        Some(_) => return Response::error(400, "timeout must be a number of seconds"),
    };
    let batch = api.shared.events.wait(req.param("instance"), since, Duration::from_secs_f64(timeout));
    let mut r = Response::json(200, &batch);
    r.delivers = batch.events.last().map(|e| e.seq);
    r
}

fn method_not_allowed(allow: &str) -> Response {
    let mut r = Response::error(405, "method not allowed");
    r.headers.push(("Allow", allow.into()));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::{Identity, Shared};

    fn api() -> Api {
        let id = Identity {
            host_id: "h".into(),
            hostname: "host".into(),
            os: Default::default(),
            kernel: "k".into(),
            arch: "a".into(),
            hardware: Default::default(),
            boot_id: None,
            boot_time: None,
        };
        Api { shared: Arc::new(Shared::new(id, 5.0)), token: "t".repeat(64) }
    }

    fn get(path: &str, auth: Option<&str>) -> Request {
        let mut r = Request { method: "GET".into(), path: path.into(), keep_alive: true, ..Default::default() };
        if let Some(a) = auth {
            r.headers.push(("authorization".into(), a.into()));
        }
        r
    }

    #[test]
    fn auth_rules() {
        let a = api();
        assert_eq!(route(&a, &get("/v1/health", None)).status, 200);
        assert_eq!(route(&a, &get("/v1/metrics", None)).status, 401);
        assert_eq!(route(&a, &get("/v1/metrics", Some("Bearer wrong"))).status, 401);
        let good = format!("Bearer {}", "t".repeat(64));
        assert_eq!(route(&a, &get("/v1/metrics", Some(&good))).status, 200);
        assert_eq!(route(&a, &get("/v1/info", Some(&good))).status, 200);
        assert_eq!(route(&a, &get("/nope", Some(&good))).status, 404);
        let mut post = get("/v1/info", Some(&good));
        post.method = "POST".into();
        assert_eq!(route(&a, &post).status, 405);
    }

    #[test]
    fn window_validation() {
        let a = api();
        let good = format!("Bearer {}", "t".repeat(64));
        let mut r = get("/v1/metrics", Some(&good));
        r.query.push(("window".into(), "-1".into()));
        assert_eq!(route(&a, &r).status, 400);
        r.query[0].1 = "NaN".into();
        assert_eq!(route(&a, &r).status, 400);
        r.query[0] = ("live".into(), "yes".into());
        assert_eq!(route(&a, &r).status, 400);
    }

    #[test]
    fn plain_http_round_trip() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let ls = bind(&["127.0.0.1:0".to_string()]).unwrap();
        let addr = ls[0].local_addr().unwrap();
        let a = Arc::new(api());
        std::thread::spawn(move || serve(ls, a, None, &STOP));
        let mut s = TcpStream::connect(addr).unwrap();
        // Two requests on one keep-alive connection.
        s.write_all(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n\r\nGET /v1/metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"));
        assert!(out.contains("HTTP/1.1 401 Unauthorized"));
        STOP.store(true, Ordering::Relaxed);
    }
}
