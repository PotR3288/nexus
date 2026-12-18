// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! xmrig-compatible HTTP status API core shared by xtminer and edgecase.
//!
//! Both miners had drifted into near-copies of the same server (xtminer's
//! tiny_http accept path had an intermittent lost-wakeup hang on live hosts,
//! so both converged on a hand-rolled thread-per-connection responder over
//! std::net — one request per connection, Connection: close, read timeout).
//! This module owns that transport, the xmrig auth semantics, and the route
//! table; each miner supplies the miner-specific parts through [`ApiHooks`]:
//!
//! - `summary(version)` — the miner's own summary JSON (units differ: H/s
//!   windows vs graphs/s + cycles/s; v1/v2 shapes stay the miner's business).
//! - `backends()` — the /2/backends payload (CPU vs GPU descriptors).
//! - `config_json()` — the masked current config for GET /1|2/config.
//! - `put_config(body)` — validate + write; the miner owns its Config type.
//! - `json_rpc(method)` — pause/resume/stop/restart, miner-executed.
//! - `log_tail(query)` — the /log?lines=N tail (file path is the miner's).
//! - `events(query)` — the /1/events?limit=N unified event feed (default:
//!   empty array; a miner adopting the unified vocabulary overrides it).
//!
//! Auth mirrors xmrig's Httpd.cpp semantics: with a token configured, a
//! missing Authorization header is 401 and a wrong one is 403; with no token
//! configured requests are allowed (both miners bind loopback only).

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

/// Header-section cap for one request: past this without a complete
/// "\r\n\r\n" delimiter, the request is malformed (an unbounded header
/// flood must not grow the buffer).
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Body cap (Content-Length is clamped to this) — json_rpc PUT/POST bodies
/// are small config documents.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Header-COUNT cap for one request, independent of the byte cap: within the
/// 64 KiB budget a hostile client could still send ~13K minimal headers and
/// force proportional String allocations + parsing on the API thread. No real
/// HTTP client sends anywhere near this many (audit finding 5.2).
pub const MAX_HEADER_COUNT: usize = 100;
/// Per-request read timeout: covers a slow dashboard poll; payloads are
/// small and served from memory.
pub const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause after an accept error before re-entering the accept loop.
pub const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);
/// Delay before a scheduled restart so the JSON-RPC response reaches the
/// client before the process image is replaced.
pub const RESTART_RESPONSE_DELAY: Duration = Duration::from_millis(250);

/// The miner-specific half of the API. All methods return ready JSON —
/// rendering stays in the miner where the units and types live.
pub trait ApiHooks: Send + Sync {
    /// GET /1/summary and /api.json (version 1) or /2/summary (version 2).
    fn summary(&self, version: usize) -> Value;
    /// GET /2/backends — array payload.
    fn backends(&self) -> Value;
    /// GET /1|2/config — the masked current config document.
    fn config_json(&self) -> Value;
    /// PUT /1|2/config — validate + write the on-disk file. Returns the
    /// (status, payload) the endpoint should answer with. The shared
    /// `put_config_document` helper implements the common merge+validate+write
    /// flow; miners call it from here with their Config type.
    fn put_config(&self, body: &[u8]) -> (u16, Value);
    /// POST /json_rpc — pause/resume/stop/restart. Returns the (status,
    /// payload) the endpoint should answer with (miners keep HTTP-error
    /// semantics like 400 Parse error here).
    fn json_rpc(&self, method: &str, body: &[u8]) -> (u16, Value);
    /// GET /log?lines=N — the log tail, or an error payload.
    fn log_tail(&self, query: &str) -> (u16, Value);
    /// GET /1/events?limit=N — the unified-vocabulary event tail (nexus
    /// `notify::Event` JSON). Default hook: empty feed, so a miner that has
    /// not adopted the unified vocabulary yet answers 200 with `[]` instead
    /// of 404 — consumers can poll both miners uniformly.
    fn events(&self, _query: &str) -> Value {
        json!([])
    }
}

/// One parsed HTTP request, shared by the connection reader and
/// [`route`] — grouped so the path/query/headers/body tuple can't be
/// silently reshuffled at a call site.
pub struct Request {
    /// HTTP method (GET/PUT/POST).
    pub method: String,
    /// Full request URL including an optional `?query`.
    pub url: String,
    /// Header pairs as sent (case preserved; lookups are case-insensitive).
    pub headers: Vec<(String, String)>,
    /// Body bytes (Content-Length trimmed).
    pub body: Vec<u8>,
}

impl Request {
    /// Path with any `?query` split off.
    fn path(&self) -> &str {
        match self.url.split_once('?') {
            Some((p, _)) => p,
            None => &self.url,
        }
    }
}

/// Why [`check_auth`] refused a request. Map to the HTTP status with
/// [`AuthError::status_code`] — the numbers live here, not at call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// No `Authorization` header at all → 401.
    MissingHeader,
    /// Header present but malformed or wrong → 403.
    InvalidToken,
}

impl AuthError {
    /// The HTTP status this failure answers with.
    pub fn status_code(self) -> u16 {
        match self {
            AuthError::MissingHeader => 401,
            AuthError::InvalidToken => 403,
        }
    }
}

/// xmrig's auth semantics (Httpd.cpp): a configured token is required —
/// missing header → 401, malformed or wrong token → 403. With no token
/// configured every request is allowed (the server binds loopback only).
pub fn check_auth(headers: &[(String, String)], token: &str) -> Result<(), AuthError> {
    if token.is_empty() {
        return Ok(());
    }
    let value = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .map(|(_, v)| v.clone());
    match value {
        None => Err(AuthError::MissingHeader),
        Some(v) => {
            if let Some(bearer) = v.strip_prefix("Bearer ") {
                // Constant-time compare: a plain `==` short-circuits on the
                // first differing byte, leaking match length/prefix via
                // timing. Loopback-only binding mitigates, but tokens also
                // gate LAN-exposed deployments — don't hand attackers a
                // timing oracle.
                if constant_time_eq(bearer.as_bytes(), token.as_bytes()) {
                    return Ok(());
                }
            }
            Err(AuthError::InvalidToken)
        }
    }
}

/// Length-independent byte comparison: always scans the full key, XOR-
/// folding into a single accumulator. Not `subtle`-verified crypto, but it
/// removes the dominant timing signal for a bearer-token equality check.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        // Length is not secret (request bytes are attacker-chosen anyway);
        // still, burn comparable time to avoid a coarse length oracle.
        let _ = a.iter().chain(b.iter()).fold(0u8, |acc, x| acc ^ x);
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn unauthorized(code: u16) -> (u16, Value) {
    (
        code,
        json!({"error": {"code": code, "message": "Unauthorized"}}),
    )
}

/// Route one request. The endpoint table and gate ordering are frozen to
/// xtminer's (the API contract the GUI depends on):
///
/// 1. POST /json_rpc — own auth gate.
/// 2. GET /log and GET /1/events — own auth gate (before the 405 check,
///    so POST /log answers 405, not 404).
/// 3. GET|PUT /1|2/config — own auth gate (PUT allowed before the 405 check).
/// 4. Non-GET/PUT → 405 (before auth, matching xmrig).
/// 5. GET → auth → summary/backends routes.
pub fn route(hooks: &dyn ApiHooks, token: &str, req: &Request) -> (u16, Value) {
    let path = req.path();
    let query = req.url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let method = req.method.as_str();
    let headers = req.headers.as_slice();
    let body = req.body.as_slice();

    if method == "POST" && path == "/json_rpc" {
        if let Err(e) = check_auth(headers, token) {
            return unauthorized(e.status_code());
        }
        let m = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(String::from))
            .unwrap_or_default();
        return hooks.json_rpc(&m, body);
    }

    if method == "GET" && path == "/log" {
        if let Err(e) = check_auth(headers, token) {
            return unauthorized(e.status_code());
        }
        return hooks.log_tail(query);
    }

    if method == "GET" && path == "/1/events" {
        if let Err(e) = check_auth(headers, token) {
            return unauthorized(e.status_code());
        }
        return (200, hooks.events(query));
    }

    if matches!(path, "/1/config" | "/2/config") && matches!(method, "GET" | "PUT") {
        if let Err(e) = check_auth(headers, token) {
            return unauthorized(e.status_code());
        }
        if method == "GET" {
            return (200, hooks.config_json());
        }
        return hooks.put_config(body);
    }

    if method != "GET" && method != "PUT" {
        return (
            405,
            json!({"error": {"code": 405, "message": "Method not allowed"}}),
        );
    }

    if let Err(e) = check_auth(headers, token) {
        return unauthorized(e.status_code());
    }

    match path {
        "/1/summary" | "/api.json" => (200, hooks.summary(1)),
        "/2/summary" => (200, hooks.summary(2)),
        "/2/backends" => (200, hooks.backends()),

        _ => (404, json!({"error": {"code": 404, "message": "Not found"}})),
    }
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, status: u16, payload: &str) {
    let resp = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        status_reason(status),
        payload.len(),
        payload
    );
    let _ = stream.write_all(resp.as_bytes());
}

/// Find the first occurrence of `needle` in `haystack` (std has no memmem;
/// buffers here are ≤ 64 KiB so the windows scan is fine).
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Read one HTTP request: method, url, headers, body (per Content-Length).
/// Returns None on timeout or malformed input — the connection is then closed.
///
/// The header section is located by SEARCHING for the "\r\n\r\n" delimiter,
/// not by waiting for the buffer to END with it: a POST whose body arrives
/// in the same TCP segment as the headers would never satisfy an
/// ends-with check and would hang until the read timeout (live-verified:
/// GETs answered in ~4 ms while POST /json_rpc stalled 10 s and closed).
fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4; // first byte AFTER the delimiter
        }
        if buf.len() > MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.lines();
    let request_line = lines.next()?.to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let url = parts.next().unwrap_or("").to_string();

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            // Count cap on top of the byte cap (audit finding 5.2): a header
            // flood within budget must not force proportional per-header work.
            if headers.len() >= MAX_HEADER_COUNT {
                return None;
            }
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    // Body per Content-Length (json_rpc POSTs; GETs have none). Cap at 1 MiB.
    // Bytes after the delimiter already read with the header section are the
    // body prefix — keep them, only read the remainder from the socket.
    let content_length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_BODY_BYTES);
    let mut body: Vec<u8> = buf[header_end..].to_vec();
    if content_length > body.len() {
        let missing = content_length - body.len();
        body.resize(content_length, 0);
        stream
            .read_exact(&mut body[(content_length - missing)..])
            .ok()?;
    } else {
        // Pipelined extra bytes beyond this request's body are ignored —
        // the responder always answers Connection: close.
        body.truncate(content_length);
    }

    Some(Request {
        method,
        url,
        headers,
        body,
    })
}

/// Serve until the process exits, on a dedicated std thread — the mining loop
/// must never be responsible for the API. Returns None when the API is
/// disabled or the bind fails (mining continues either way).
///
/// Thread-per-connection: the accept loop only accepts; each request is
/// handled on its own short-lived thread so a slow or stalled client can
/// never block subsequent requests (the fix for tiny_http 0.12's lost-wakeup
/// hang both miners hit).
pub fn spawn_server(
    enabled: bool,
    port: u16,
    token: &str,
    hooks: Arc<dyn ApiHooks>,
) -> Option<std::thread::JoinHandle<()>> {
    if !enabled {
        log::debug!("API disabled in config");
        return None;
    }
    let addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            log::error!("Failed to bind API on {addr}: {e}");
            return None;
        }
    };
    log::info!("API listening on http://{addr} (xmrig-compatible)");
    let token = token.to_string();

    std::thread::Builder::new()
        .name("api-server".to_string())
        .spawn(move || loop {
            match listener.accept() {
                Ok((mut stream, _peer)) => {
                    let hooks = Arc::clone(&hooks);
                    let token = token.clone();
                    std::thread::Builder::new()
                        .name("api-conn".to_string())
                        .spawn(move || {
                            if stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT)).is_err() {
                                return;
                            }
                            let request = match read_request(&mut stream) {
                                Some(req) => req,
                                None => return, // timeout or malformed — close
                            };
                            let (status, payload) = route(hooks.as_ref(), &token, &request);
                            write_response(&mut stream, status, &payload.to_string());
                        })
                        .ok();
                }
                Err(e) => {
                    log::warn!("API accept error: {e}");
                    std::thread::sleep(ACCEPT_ERROR_BACKOFF);
                }
            }
        })
        // Thread creation can fail under resource limits (audit finding
        // 1.2): match the bind-failure path — mining continues without
        // the API instead of panicking the whole process.
        .map_err(|e| {
            log::error!("Failed to spawn API server thread: {e}");
        })
        .ok()
}

/// Re-exec this process with its own argv (same binary, same arguments) so a
/// restart-required config change takes effect without external supervision.
/// Runs on a detached thread after a short delay — long enough for the JSON-
/// RPC response to be flushed and acknowledged before the image is replaced.
/// Unix: `execv` keeps the PID (systemd sees no exit). Windows: spawn a
/// detached child with the same argv, then exit(0).
///
/// `failure_prefix` is prepended to the execv-failure stderr line so each
/// miner keeps its own greppable marker (e.g. "xtminer:" / "edgecase:").
pub fn schedule_restart_with_failure_prefix(failure_prefix: &str) {
    let args: Vec<String> = std::env::args().collect();
    if args.is_empty() {
        return;
    }
    let failure_prefix = failure_prefix.to_string();
    std::thread::Builder::new()
        .name("api-restart".to_string())
        .spawn(move || {
            std::thread::sleep(RESTART_RESPONSE_DELAY);
            #[cfg(unix)]
            {
                use std::ffi::CString;
                // An interior NUL in argv means a corrupted environment (audit
                // finding 1.3): skip the restart with a greppable line instead
                // of panicking on this detached thread.
                let c_args = match args
                    .iter()
                    .map(|a| CString::new(a.clone()))
                    .collect::<Result<Vec<_>, _>>()
                {
                    Ok(c) => c,
                    Err(_) => {
                        eprintln!("{failure_prefix} restart skipped: null byte in argv");
                        return;
                    }
                };
                let mut ptrs: Vec<*const libc::c_char> =
                    c_args.iter().map(|a| a.as_ptr()).collect();
                ptrs.push(std::ptr::null());
                unsafe {
                    libc::execv(ptrs[0], ptrs.as_ptr());
                }
                // execv only returns on failure.
                let err = std::io::Error::last_os_error();
                eprintln!(
                    "{} restart via execv failed ({err}) — falling back to exit(1)",
                    failure_prefix
                );
                std::process::exit(1);
            }
            #[cfg(not(unix))]
            {
                use std::os::windows::process::CommandExt;
                let mut cmd = std::process::Command::new(&args[0]);
                cmd.args(&args[1..]).creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash
                match cmd.spawn() {
                    Ok(_) => std::process::exit(0),
                    Err(err) => {
                        eprintln!("{failure_prefix} restart spawn failed ({err})");
                        std::process::exit(1);
                    }
                }
            }
        })
        .ok();
}

/// Convenience wrapper: [`schedule_restart_with_failure_prefix`] with a bare
/// "restart:" prefix.
pub fn schedule_restart() {
    schedule_restart_with_failure_prefix("restart:");
}

/// Parse the `limit=` query parameter for the /1/events feed: default 100,
/// clamped to [1, 256] (the ring's default capacity — asking for more than
/// the buffer holds is meaningless, and an unbounded limit would let a
/// poller allocate freely).
pub fn events_limit(query: &str) -> usize {
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("limit="))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 256)
}

/// Round a rate to two decimal places for API display — shared by every
/// miner's summary endpoint.
pub fn round_rate(r: f64) -> f64 {
    (r * 100.0).round() / 100.0
}

/// Tail of `logs/miner.log` in the process cwd for the GUI log pane — shared
/// by every miner, which writes its tracing file appender to that same
/// relative path (see each miner's main::init_logging). Delegates to
/// [`log_tail_of_file`].
pub fn log_tail_response(query: &str) -> (u16, Value) {
    let path = std::env::current_dir()
        .map(|d| d.join("logs").join("miner.log"))
        .unwrap_or_else(|_| std::path::PathBuf::from("logs/miner.log"));
    log_tail_of_file(query, &path)
}

/// Tail of a log file for the GUI log pane (xtminer's /log semantics):
/// `{"path": …, "lines": […]}`, last N lines in chronological order, N
/// clamped to [50, 2000] with default 500. Only the tail is read — an
/// unbounded log must not be loaded whole on every poll (via `tail_lines`).
pub fn log_tail_of_file(query: &str, path: &std::path::Path) -> (u16, Value) {
    let lines = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("lines="))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(500)
        .clamp(50, 2000);

    match tail_lines(path, lines) {
        Ok(out) => (200, json!({"path": path.to_string_lossy(), "lines": out})),
        Err(e) => (
            500,
            json!({"error": {"code": 500, "message": format!("log file unreadable: {e}")}}),
        ),
    }
}

/// Read the last `n` lines of a file WITHOUT loading it whole — an unbounded
/// log would otherwise be read in full on every GUI poll. Grows a backward
/// window from EOF until it holds `n + 1` newline boundaries (the extra one
/// delimits a possibly-partial leading line), so exactly the last `n` complete
/// lines are returned, chronological order. Cost is O(n · avg_line_len), not
/// O(file size).
fn tail_lines(path: &std::path::Path, n: usize) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(Vec::new());
    }
    const CHUNK: u64 = 8 * 1024;
    let file_end = len;
    // Grow the window backward in fixed-size chunks, reading ONLY the newly
    // expanded chunk [start, end) each iteration (each byte is read exactly
    // once). The old shape re-read [start, file_end) wholesale per iteration —
    // O(file size) I/O per poll on a log whose last `n` lines span many chunks.
    let mut chunks: Vec<Vec<u8>> = Vec::new(); // newest first
    let mut newlines = 0usize;
    let mut end = file_end;
    loop {
        let start = end.saturating_sub(CHUNK);
        f.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; (end - start) as usize]; // only the new part
        f.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        chunks.push(chunk);
        // Enough newlines to delimit `n` complete lines? Or did we reach EOF?
        if newlines > n || start == 0 {
            let mut buf = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
            for c in chunks.iter().rev() {
                buf.extend_from_slice(c);
            }
            let text = std::str::from_utf8(&buf).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "not valid UTF-8")
            })?;
            let tail: Vec<String> = text.lines().rev().take(n).map(str::to_string).collect();
            return Ok(tail.into_iter().rev().collect());
        }
        end = start; // grow the window backward, read only the new chunk next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct TestHooks {
        calls: Mutex<Vec<String>>,
    }
    impl TestHooks {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }
    impl ApiHooks for TestHooks {
        fn summary(&self, version: usize) -> Value {
            self.calls.lock().unwrap().push(format!("summary{version}"));
            json!({"algo": "test", "version": version})
        }
        fn backends(&self) -> Value {
            json!([{"type": "test"}])
        }
        fn config_json(&self) -> Value {
            json!({"masked": true})
        }
        fn put_config(&self, _body: &[u8]) -> (u16, Value) {
            self.calls.lock().unwrap().push("put".into());
            (200, json!({"status": "OK"}))
        }
        fn json_rpc(&self, method: &str, _body: &[u8]) -> (u16, Value) {
            self.calls.lock().unwrap().push(format!("rpc:{method}"));
            (200, json!({"jsonrpc": "2.0", "result": {"status": "OK"}}))
        }
        fn log_tail(&self, _query: &str) -> (u16, Value) {
            (200, json!({"path": "x", "lines": []}))
        }
    }

    /// Test request builder: route's Request argument, assembled in the
    /// shape the HTTP reader would produce.
    fn req(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> Request {
        Request {
            method: method.to_string(),
            url: url.to_string(),
            headers: headers.to_vec(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn auth_missing_token_is_401_wrong_is_403() {
        let h_none: Vec<(String, String)> = vec![];
        assert_eq!(
            check_auth(&h_none, "secret"),
            Err(super::AuthError::MissingHeader)
        );
        let h_bad = vec![("Authorization".to_string(), "Bearer wrong".to_string())];
        assert_eq!(
            check_auth(&h_bad, "secret"),
            Err(super::AuthError::InvalidToken)
        );
        let h_ok = vec![("Authorization".to_string(), "Bearer secret".to_string())];
        assert_eq!(check_auth(&h_ok, "secret"), Ok(()));
        // No token configured → always allowed.
        assert_eq!(check_auth(&h_none, ""), Ok(()));
        // Constant-time compare must still behave as an equality check.
        let h_prefix = vec![("Authorization".to_string(), "Bearer secre".to_string())];
        assert_eq!(
            check_auth(&h_prefix, "secret"),
            Err(super::AuthError::InvalidToken),
            "prefix must not match"
        );
        let h_long = vec![("Authorization".to_string(), "Bearer secretX".to_string())];
        assert_eq!(
            check_auth(&h_long, "secret"),
            Err(super::AuthError::InvalidToken),
            "longer must not match"
        );
        let h_case = vec![("AUTHORIZATION".to_string(), "Bearer secret".to_string())];
        assert_eq!(
            check_auth(&h_case, "secret"),
            Ok(()),
            "header name is case-insensitive"
        );
    }
    #[test]
    fn route_dispatches_all_endpoints() {
        let h = TestHooks::new();
        let empty: Vec<(String, String)> = vec![];

        let (st, v) = route(&h, "", &req("GET", "/2/summary", &empty, b""));
        assert_eq!(st, 200);
        assert_eq!(v["algo"], "test");

        let (st, _) = route(&h, "", &req("GET", "/1/summary", &empty, b""));
        assert_eq!(st, 200);

        let (st, _) = route(&h, "", &req("GET", "/api.json", &empty, b""));
        assert_eq!(st, 200);

        let (st, v) = route(&h, "", &req("GET", "/2/backends", &empty, b""));
        assert_eq!(st, 200);
        assert!(v.is_array());

        let (st, _) = route(&h, "", &req("GET", "/nope", &empty, b""));
        assert_eq!(st, 404);

        let (st, _) = route(&h, "", &req("DELETE", "/2/summary", &empty, b""));
        assert_eq!(st, 405);
    }

    #[test]
    fn route_config_gates_and_methods() {
        let h = TestHooks::new();

        // GET works without auth when no token configured.
        let (st, v) = route(&h, "", &req("GET", "/2/config", &[], b""));
        assert_eq!(st, 200);
        assert_eq!(v["masked"], true);

        // Auth gates the config routes.
        let (st, _) = route(&h, "secret", &req("GET", "/2/config", &[], b""));
        assert_eq!(st, 401);

        // PUT routes to the miner's put_config.
        let (st, v) = route(&h, "", &req("PUT", "/1/config", &[], b"[x]\n"));
        assert_eq!(st, 200);
        assert_eq!(v["status"], "OK");
    }

    #[test]
    fn route_json_rpc_extracts_method() {
        let h = TestHooks::new();
        let (st, v) = route(
            &h,
            "",
            &req(
                "POST",
                "/json_rpc",
                &[],
                br#"{"jsonrpc":"2.0","method":"pause","id":1}"#,
            ),
        );
        assert_eq!(st, 200);
        assert_eq!(v["result"]["status"], "OK");
        assert_eq!(h.calls.lock().unwrap().last().unwrap(), "rpc:pause");

        // Unparseable body → empty method → miner's json_rpc decides the
        // error; route always answers 200 with the miner's payload.
        let (st, _) = route(&h, "", &req("POST", "/json_rpc", &[], b"not json"));
        assert_eq!(st, 200);
    }

    #[test]
    fn log_route_gated_by_auth() {
        let h = TestHooks::new();
        let (st, _) = route(&h, "secret", &req("GET", "/log?lines=50", &[], b""));
        assert_eq!(st, 401);
        let h_bad = vec![("Authorization".to_string(), "Bearer wrong".to_string())];
        let (st, _) = route(&h, "secret", &req("GET", "/log?lines=50", &h_bad, b""));
        assert_eq!(st, 403);
        let (st, _) = route(&h, "", &req("GET", "/log?lines=50", &[], b""));
        assert_eq!(st, 200);
    }

    #[test]
    fn events_route_gated_by_auth_and_defaults_to_empty() {
        let h = TestHooks::new();
        // Auth gates the feed.
        let (st, _) = route(&h, "secret", &req("GET", "/1/events", &[], b""));
        assert_eq!(st, 401);
        let h_bad = vec![("Authorization".to_string(), "Bearer wrong".to_string())];
        let (st, _) = route(&h, "secret", &req("GET", "/1/events", &h_bad, b""));
        assert_eq!(st, 403);
        // Default hook answers 200 with an empty array (uniform polling).
        let (st, v) = route(&h, "", &req("GET", "/1/events?limit=5", &[], b""));
        assert_eq!(st, 200);
        assert_eq!(v, json!([]));
        // POST → 405 (gated before auth, same as /log).
        let (st, _) = route(&h, "", &req("POST", "/1/events", &[], b""));
        assert_eq!(st, 405);
    }

    #[test]
    fn events_limit_parsing_clamps() {
        // The real parser: default 100, clamped to [1, 256].
        assert_eq!(events_limit(""), 100);
        assert_eq!(events_limit("limit=1"), 1);
        assert_eq!(events_limit("limit=999999"), 256);
        assert_eq!(events_limit("bogus=1"), 100);
    }

    #[test]
    fn log_tail_reads_chronological_and_clamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("miner.log");
        let lines = (1..=250u32)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, &lines).unwrap();

        let (st, v) = log_tail_of_file("lines=100", &path);
        assert_eq!(st, 200);
        let arr = v["lines"].as_array().unwrap();
        assert_eq!(arr.len(), 100);
        assert_eq!(arr[0], "line 151");
        assert_eq!(arr[99], "line 250");

        // The real clamp (lower bound): lines=1 still returns at least 50.
        let (_, v) = log_tail_of_file("lines=1", &path);
        assert_eq!(v["lines"].as_array().unwrap().len(), 50);
    }

    #[test]
    fn log_tail_spans_many_chunks_without_rereading() {
        // ~200 KiB of lines: the requested tail spans dozens of 8 KiB chunks,
        // so the backward window must grow across many iterations. Each line is
        // long enough that chunk boundaries fall mid-line (no alignment luck).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        const TOTAL: u32 = 3000;
        let body: String = (1..=TOTAL)
            .map(|i| format!("line {i} {}", "x".repeat(56))) // ~64 B/line
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, &body).unwrap();

        let (st, v) = log_tail_of_file("lines=100", &path);
        assert_eq!(st, 200);
        let arr: Vec<String> = v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        assert_eq!(arr.len(), 100);
        // Exact content, chronological — first returned line is TOTAL-99.
        let expect = |i: u32| format!("line {i} {}", "x".repeat(56));
        assert_eq!(arr[0], expect(TOTAL - 99));
        assert_eq!(arr[99], expect(TOTAL));

        // Max clamp (lines=2000) on the same file: still exact.
        let (_, v) = log_tail_of_file("lines=9999", &path);
        let arr: Vec<String> = v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        assert_eq!(arr.len(), 2000);
        assert_eq!(arr[0], expect(TOTAL - 1999));
    }

    #[test]
    fn log_tail_without_trailing_newline_keeps_partial_last_line() {
        // Pre-existing semantics: a final line lacking '\n' is still returned.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonl.log");
        std::fs::write(&path, "a\nb\nc").unwrap();

        let (st, v) = log_tail_of_file("lines=50", &path);
        assert_eq!(st, 200);
        let arr: Vec<String> = v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        assert_eq!(arr, vec!["a", "b", "c"]);
    }

    /// Connected stream pair for exercising `read_request` directly.
    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let server = listener.accept().unwrap().0;
        (server, client)
    }

    #[test]
    fn read_request_rejects_header_flood_within_byte_budget() {
        // 150 minimal headers: ~9 KiB total — well under MAX_HEADER_BYTES, but
        // past the per-request header COUNT cap (audit finding 5.2).
        let (mut server, client) = socket_pair();
        std::thread::spawn(move || {
            let mut client = client;
            let mut req = String::from("GET /1/summary HTTP/1.1\r\nHost: x\r\n");
            for i in 0..150 {
                req.push_str(&format!("X-H{i}: v\r\n"));
            }
            req.push_str("\r\n");
            let _ = client.write_all(req.as_bytes());
        });
        assert!(read_request(&mut server).is_none());
    }

    #[test]
    fn read_request_still_parses_normal_header_counts() {
        // Sanity: a normal request (few headers) is unaffected by the cap.
        let (mut server, client) = socket_pair();
        std::thread::spawn(move || {
            let mut client = client;
            let _ = client.write_all(
                b"GET /1/summary HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\n\r\n",
            );
        });
        let req = read_request(&mut server).expect("normal request must parse");
        assert_eq!(req.method, "GET");
        assert_eq!(req.headers.len(), 2);
    }
}
