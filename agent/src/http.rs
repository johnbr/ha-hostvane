//! A deliberately small HTTP/1.1 implementation: enough for a JSON API
//! polled by Home Assistant and `curl`, with hard limits on everything a
//! client controls.

use std::io::{self, BufRead, Read, Write};

pub const MAX_HEAD: usize = 8 * 1024;
pub const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Header names lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub keep_alive: bool,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug)]
pub enum ReadError {
    /// The peer closed (or timed out) between requests: not an error.
    Closed,
    /// Malformed or over-limit request; answer with this status, then close.
    Bad(u16, &'static str),
    Io(io::Error),
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let h = |c: u8| (c as char).to_digit(16);
                match (h(b[i + 1]), h(b[i + 2])) {
                    (Some(x), Some(y)) => {
                        out.push((x * 16 + y) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .take(32)
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(p), String::new()),
        })
        .collect()
}

/// Read one line, counting it against the head budget.
fn read_line<R: BufRead>(r: &mut R, budget: &mut usize, first: bool) -> Result<String, ReadError> {
    let mut line = Vec::new();
    let n = r.by_ref().take(*budget as u64 + 1).read_until(b'\n', &mut line).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock
        | io::ErrorKind::TimedOut
        | io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
            if first =>
        {
            ReadError::Closed
        }
        _ => ReadError::Io(e),
    })?;
    if n == 0 {
        return Err(if first { ReadError::Closed } else { ReadError::Bad(400, "truncated request") });
    }
    if n > *budget {
        return Err(ReadError::Bad(431, "request head too large"));
    }
    *budget -= n;
    if line.last() != Some(&b'\n') {
        return Err(ReadError::Bad(400, "truncated request"));
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| ReadError::Bad(400, "request head is not UTF-8"))
}

pub fn read_request<R: BufRead>(r: &mut R) -> Result<Request, ReadError> {
    let mut budget = MAX_HEAD;
    let mut start = read_line(r, &mut budget, true)?;
    // Tolerate a stray blank line between pipelined requests (RFC 9112 §2.2).
    if start.is_empty() {
        start = read_line(r, &mut budget, true)?;
    }
    let mut parts = start.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ReadError::Bad(400, "bad request line"));
    };
    let http11 = match version {
        "HTTP/1.1" => true,
        "HTTP/1.0" => false,
        _ => return Err(ReadError::Bad(505, "HTTP version not supported")),
    };
    if !target.starts_with('/') {
        return Err(ReadError::Bad(400, "bad request target"));
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, parse_query(q)),
        None => (target, Vec::new()),
    };
    let mut headers = Vec::new();
    loop {
        let line = read_line(r, &mut budget, false)?;
        if line.is_empty() {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(ReadError::Bad(400, "bad header line"));
        };
        if headers.len() >= 64 {
            return Err(ReadError::Bad(431, "too many headers"));
        }
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let mut req = Request { method: method.to_string(), path: path.to_string(), query, headers, ..Default::default() };
    if req.header("transfer-encoding").is_some() {
        return Err(ReadError::Bad(501, "chunked request bodies are not supported"));
    }
    let len = match req.header("content-length") {
        None => 0,
        Some(v) => v.parse::<usize>().map_err(|_| ReadError::Bad(400, "bad content-length"))?,
    };
    if len > MAX_BODY {
        return Err(ReadError::Bad(413, "request body too large"));
    }
    if len > 0 {
        req.body = vec![0; len];
        r.read_exact(&mut req.body).map_err(ReadError::Io)?;
    }
    let conn = req.header("connection").map(|v| v.to_ascii_lowercase());
    req.keep_alive = match conn.as_deref() {
        Some(c) if c.contains("close") => false,
        Some(c) if c.contains("keep-alive") => true,
        _ => http11,
    };
    Ok(req)
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(&'static str, String)>,
    /// For `/v1/events`: the newest event seq in the body, reported as
    /// delivered once the response has been written.
    pub delivers: Option<u64>,
}

impl Response {
    pub fn json<T: serde::Serialize>(status: u16, v: &T) -> Response {
        let mut body = serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec());
        body.push(b'\n');
        Response { status, content_type: "application/json", body, headers: Vec::new(), delivers: None }
    }

    /// Prometheus text exposition format.
    pub fn metrics_text(status: u16, body: String) -> Response {
        Response {
            status,
            content_type: "text/plain; version=0.0.4; charset=utf-8",
            body: body.into_bytes(),
            headers: Vec::new(),
            delivers: None,
        }
    }

    pub fn error(status: u16, msg: &str) -> Response {
        Response::json(status, &serde_json::json!({ "error": msg }))
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

pub fn write_response<W: Write>(w: &mut W, resp: &Response, keep_alive: bool, head_only: bool) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: {}\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len(),
        if keep_alive { "keep-alive" } else { "close" },
    );
    for (k, v) in &resp.headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    if !head_only {
        w.write_all(&resp.body)?;
    }
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn req(s: &str) -> Result<Request, ReadError> {
        read_request(&mut Cursor::new(s.as_bytes().to_vec()))
    }

    #[test]
    fn parses_get_with_query_and_headers() {
        let r =
            req("GET /v1/metrics?window=30&x=a%20b HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer abc\r\n\r\n").unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/v1/metrics");
        assert_eq!(r.param("window"), Some("30"));
        assert_eq!(r.param("x"), Some("a b"));
        assert_eq!(r.header("authorization"), Some("Bearer abc"));
        assert!(r.keep_alive);
    }

    #[test]
    fn http10_and_connection_close() {
        assert!(!req("GET / HTTP/1.0\r\n\r\n").unwrap().keep_alive);
        assert!(!req("GET / HTTP/1.1\r\nConnection: close\r\n\r\n").unwrap().keep_alive);
    }

    #[test]
    fn body_is_read_to_content_length() {
        let r = req("POST /x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhelloEXTRA").unwrap();
        assert_eq!(r.body, b"hello");
    }

    #[test]
    fn limits() {
        let big = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_HEAD));
        assert!(matches!(req(&big), Err(ReadError::Bad(431, _))));
        assert!(matches!(req("POST / HTTP/1.1\r\nContent-Length: 999999\r\n\r\n"), Err(ReadError::Bad(413, _))));
        assert!(matches!(req("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), Err(ReadError::Bad(501, _))));
        assert!(matches!(req("GET / HTTP/2\r\n\r\n"), Err(ReadError::Bad(505, _))));
        assert!(matches!(req("GARBAGE\r\n\r\n"), Err(ReadError::Bad(400, _))));
        assert!(matches!(req("GET http://x/ HTTP/1.1\r\n\r\n"), Err(ReadError::Bad(400, _))));
        assert!(matches!(req(""), Err(ReadError::Closed)));
        assert!(matches!(req("GET / HTTP/1.1\r\nHost: x"), Err(ReadError::Bad(400, _))));
    }

    #[test]
    fn writes_response() {
        let mut out = Vec::new();
        write_response(&mut out, &Response::error(404, "nope"), false, false).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(s.contains("Connection: close\r\n"));
        assert!(s.ends_with("{\"error\":\"nope\"}\n"));
    }
}
