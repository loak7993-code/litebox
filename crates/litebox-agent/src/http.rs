//! Minimal HTTP/1.1 server exposing the JSON-RPC dispatcher, plus a
//! WebSocket endpoint that streams logcat events. std::net only, thread per
//! connection, no async runtime.
//!
//! Hardening: optional bearer-token auth on every route (including WebSocket
//! and MCP), constant-time token comparison, capped header/body sizes and
//! connection counts, read/write timeouts, and structured JSON errors.

use crate::service::{RpcError, VmService};
use crate::util::ct_eq;
use litebox_json::Json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_MAX_HEADER_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_CONNECTIONS: usize = 128;
const DEFAULT_MAX_HEADERS: usize = 128;
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const WS_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Server tuning knobs. `from_env()` reads `LITEBOX_TOKEN`,
/// `LITEBOX_MAX_BODY_BYTES`, and `LITEBOX_MAX_CONNECTIONS`.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub token: Option<String>,
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
    pub max_connections: usize,
    pub max_headers: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub ws_poll_interval: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            token: None,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_headers: DEFAULT_MAX_HEADERS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            ws_poll_interval: WS_POLL_INTERVAL,
        }
    }
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let mut cfg = ServerConfig::default();
        if let Ok(token) = std::env::var("LITEBOX_TOKEN") {
            if !token.is_empty() {
                cfg.token = Some(token);
            }
        }
        if let Ok(v) = std::env::var("LITEBOX_MAX_BODY_BYTES") {
            if let Ok(n) = v.trim().parse::<usize>() {
                if n > 0 {
                    cfg.max_body_bytes = n;
                }
            }
        }
        if let Ok(v) = std::env::var("LITEBOX_MAX_CONNECTIONS") {
            if let Ok(n) = v.trim().parse::<usize>() {
                if n > 0 {
                    cfg.max_connections = n;
                }
            }
        }
        cfg
    }
}

pub struct HttpServer {
    pub addr: String,
    pub running: Arc<AtomicBool>,
}

impl HttpServer {
    pub fn serve(addr: &str, service: Arc<Mutex<VmService>>) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        Self::serve_listener(listener, service, ServerConfig::from_env()).map(|_| ())
    }

    pub fn serve_with_config(
        addr: &str,
        service: Arc<Mutex<VmService>>,
        cfg: ServerConfig,
    ) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        Self::serve_listener(listener, service, cfg).map(|_| ())
    }

    /// Serve on an already-bound listener. Returns the shared running flag;
    /// setting it to false stops accepting new connections.
    pub fn serve_listener(
        listener: TcpListener,
        service: Arc<Mutex<VmService>>,
        cfg: ServerConfig,
    ) -> std::io::Result<Arc<AtomicBool>> {
        let running = Arc::new(AtomicBool::new(true));
        let running_accept = running.clone();
        let cfg = Arc::new(cfg);
        let active = Arc::new(AtomicUsize::new(0));
        listener.set_nonblocking(true)?;
        std::thread::Builder::new()
            .name("litebox-http-accept".to_string())
            .spawn(move || {
                while running_accept.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stream.set_nonblocking(false).is_err() {
                                continue;
                            }
                            let cur = active.fetch_add(1, Ordering::SeqCst);
                            if cur >= cfg.max_connections {
                                active.fetch_sub(1, Ordering::SeqCst);
                                let resp = Response::json(
                                    "503 Service Unavailable",
                                    json_error("overloaded", "too many concurrent connections"),
                                    true,
                                );
                                let _ = write_response(&mut &stream, &resp, false);
                                continue;
                            }
                            let svc = service.clone();
                            let cfg2 = cfg.clone();
                            let running2 = running_accept.clone();
                            let active2 = active.clone();
                            let spawned = std::thread::Builder::new()
                                .name("litebox-http-conn".to_string())
                                .spawn(move || {
                                    let _guard = ActiveGuard(active2);
                                    handle_conn(stream, svc, cfg2, running2);
                                });
                            if spawned.is_err() {
                                // thread limit reached: drop the connection, release the slot
                                // (the guard is inside the closure, so decrement here)
                                active.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(running)
    }
}

struct ActiveGuard(Arc<AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Response {
    status: &'static str,
    body: String,
    close: bool,
    extra_headers: Vec<&'static str>,
}

impl Response {
    fn json(status: &'static str, body: String, close: bool) -> Self {
        Response {
            status,
            body,
            close,
            extra_headers: Vec::new(),
        }
    }
    fn with_header(mut self, header: &'static str) -> Self {
        self.extra_headers.push(header);
        self
    }
}

fn json_error(code: &str, message: &str) -> String {
    Json::obj(vec![
        ("error", Json::str(code)),
        ("message", Json::str(message)),
    ])
    .to_string()
}

fn write_response(
    stream: &mut &TcpStream,
    resp: &Response,
    keep_alive: bool,
) -> std::io::Result<()> {
    let connection = if keep_alive && !resp.close {
        "keep-alive"
    } else {
        "close"
    };
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n",
        resp.status,
        resp.body.len(),
        connection
    );
    for h in &resp.extra_headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut stream = *stream;
    stream.write_all(head.as_bytes())?;
    if !resp.body.is_empty() {
        stream.write_all(resp.body.as_bytes())?;
    }
    stream.flush()
}

/// When a token is configured, require it via `Authorization: Bearer <t>`,
/// `X-Litebox-Token: <t>`, or (for `/events` only, because browser WebSocket
/// clients cannot set headers) `?token=<t>`. Unset = open (local use).
fn authorized(req: &Request, token: Option<&str>) -> bool {
    let Some(expected) = token else {
        return true;
    };
    if let Some(h) = req.header("authorization") {
        if let Some((scheme, value)) = h.split_once(' ') {
            if scheme.eq_ignore_ascii_case("bearer")
                && ct_eq(value.trim().as_bytes(), expected.as_bytes())
            {
                return true;
            }
        }
    }
    if let Some(h) = req.header("x-litebox-token") {
        if ct_eq(h.trim().as_bytes(), expected.as_bytes()) {
            return true;
        }
    }
    if req.path == "/events" {
        if let Some(t) = req.query_param("token") {
            if ct_eq(t.as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
    }
    false
}

fn handle_conn(
    mut stream: TcpStream,
    service: Arc<Mutex<VmService>>,
    cfg: Arc<ServerConfig>,
    running: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(cfg.read_timeout));
    let _ = stream.set_write_timeout(Some(cfg.write_timeout));
    let _ = stream.set_nodelay(true);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if !running.load(Ordering::SeqCst) {
            return;
        }
        let req = match read_request(&mut stream, &mut buf, &cfg) {
            ReadOutcome::Request(r) => r,
            ReadOutcome::Closed => return,
            ReadOutcome::Error(resp) => {
                let _ = write_response(&mut &stream, &resp, false);
                return;
            }
        };
        // Auth gate: every route (RPC, MCP, status, tools, WebSocket) requires it.
        if !authorized(&req, cfg.token.as_deref()) {
            let resp = Response::json(
                "401 Unauthorized",
                json_error(
                    "unauthorized",
                    "send Authorization: Bearer <token> or X-Litebox-Token",
                ),
                true,
            )
            .with_header("WWW-Authenticate: Bearer realm=\"litebox\"");
            let _ = write_response(&mut &stream, &resp, false);
            return;
        }
        // WebSocket upgrade
        if req.path == "/events" && req.is_ws_upgrade() {
            let Some(key) = req
                .header("sec-websocket-key")
                .filter(|k| !k.trim().is_empty())
            else {
                let resp = Response::json(
                    "400 Bad Request",
                    json_error("bad_request", "missing Sec-WebSocket-Key"),
                    true,
                );
                let _ = write_response(&mut &stream, &resp, false);
                return;
            };
            let accept = ws_accept(key.trim());
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            if stream
                .write_all(resp.as_bytes())
                .and_then(|_| stream.flush())
                .is_err()
            {
                return;
            }
            let _ = ws_stream_events(&mut stream, service.clone(), &cfg, &running);
            return;
        }
        let keep_alive = req.keep_alive();
        let resp = route(&req, &service);
        let ok = write_response(&mut &stream, &resp, keep_alive);
        if ok.is_err() || !keep_alive || resp.close {
            return;
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    http11: bool,
}

impl Request {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
    fn query_param(&self, name: &str) -> Option<&str> {
        let q = self.query.as_deref()?;
        for pair in q.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == name {
                return Some(v);
            }
        }
        None
    }
    fn keep_alive(&self) -> bool {
        match self.header("connection") {
            Some(c) => {
                let lower = c.to_ascii_lowercase();
                let tokens: Vec<&str> = lower.split(',').map(|t| t.trim()).collect();
                if tokens.contains(&"close") {
                    false
                } else if tokens.contains(&"keep-alive") {
                    true
                } else {
                    self.http11
                }
            }
            None => self.http11,
        }
    }
    fn is_ws_upgrade(&self) -> bool {
        self.header("upgrade")
            .map(|u| u.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false)
            && self
                .header("connection")
                .map(|c| c.to_ascii_lowercase().contains("upgrade"))
                .unwrap_or(false)
    }
}

enum ReadOutcome {
    Request(Request),
    Closed,
    Error(Response),
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn read_request(stream: &mut TcpStream, buf: &mut Vec<u8>, cfg: &ServerConfig) -> ReadOutcome {
    let mut tmp = [0u8; 4096];
    // read until \r\n\r\n, bounded by max_header_bytes
    let header_end = loop {
        if let Some(pos) = find_subsequence(buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > cfg.max_header_bytes {
            return ReadOutcome::Error(Response::json(
                "431 Request Header Fields Too Large",
                json_error(
                    "headers_too_large",
                    "request headers exceed the configured limit",
                ),
                true,
            ));
        }
        match stream.read(&mut tmp) {
            Ok(0) => return ReadOutcome::Closed,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return ReadOutcome::Error(Response::json(
                    "408 Request Timeout",
                    json_error("timeout", "request was not completed in time"),
                    true,
                ));
            }
            Err(_) => return ReadOutcome::Closed,
        }
    };
    if header_end > cfg.max_header_bytes {
        return ReadOutcome::Error(Response::json(
            "431 Request Header Fields Too Large",
            json_error(
                "headers_too_large",
                "request headers exceed the configured limit",
            ),
            true,
        ));
    }
    let header_text = match std::str::from_utf8(&buf[..header_end]) {
        Ok(s) => s.to_string(),
        Err(_) => {
            return ReadOutcome::Error(Response::json(
                "400 Bad Request",
                json_error("bad_request", "request headers are not valid UTF-8"),
                true,
            ));
        }
    };
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method_raw = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method_raw.is_empty()
        || target.is_empty()
        || !version.starts_with("HTTP/1.")
        || parts.next().is_some()
        || !method_raw.bytes().all(is_token_byte)
    {
        return ReadOutcome::Error(Response::json(
            "400 Bad Request",
            json_error("bad_request", "malformed request line"),
            true,
        ));
    }
    let method = method_raw.to_ascii_uppercase();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q.to_string())),
        None => (target, None),
    };
    if !path.starts_with('/') {
        return ReadOutcome::Error(Response::json(
            "400 Bad Request",
            json_error("bad_request", "request target must start with /"),
            true,
        ));
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return ReadOutcome::Error(Response::json(
                "400 Bad Request",
                json_error("bad_request", "malformed header line"),
                true,
            ));
        };
        let name = k.trim();
        if name.is_empty() || name.len() > 128 || !name.bytes().all(is_token_byte) {
            return ReadOutcome::Error(Response::json(
                "400 Bad Request",
                json_error("bad_request", "malformed header name"),
                true,
            ));
        }
        if headers.len() >= cfg.max_headers {
            return ReadOutcome::Error(Response::json(
                "431 Request Header Fields Too Large",
                json_error("headers_too_large", "too many headers"),
                true,
            ));
        }
        let value = v.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(n) = value.parse::<u64>() else {
                return ReadOutcome::Error(Response::json(
                    "400 Bad Request",
                    json_error("bad_request", "invalid Content-Length"),
                    true,
                ));
            };
            if n > cfg.max_body_bytes as u64 {
                return ReadOutcome::Error(Response::json(
                    "413 Payload Too Large",
                    json_error(
                        "payload_too_large",
                        "request body exceeds the configured limit",
                    ),
                    true,
                ));
            }
            if let Some(prev) = content_length {
                if prev != n as usize {
                    return ReadOutcome::Error(Response::json(
                        "400 Bad Request",
                        json_error("bad_request", "conflicting Content-Length headers"),
                        true,
                    ));
                }
            }
            content_length = Some(n as usize);
        }
        if name.eq_ignore_ascii_case("transfer-encoding") && !value.eq_ignore_ascii_case("identity")
        {
            return ReadOutcome::Error(Response::json(
                "400 Bad Request",
                json_error(
                    "bad_request",
                    "Transfer-Encoding is not supported; send Content-Length",
                ),
                true,
            ));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    let body_start = header_end + 4;
    let content_length = content_length.unwrap_or(0);
    let total = body_start + content_length;
    while buf.len() < total {
        match stream.read(&mut tmp) {
            Ok(0) => {
                return ReadOutcome::Error(Response::json(
                    "400 Bad Request",
                    json_error("bad_request", "request body truncated"),
                    true,
                ));
            }
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return ReadOutcome::Error(Response::json(
                    "408 Request Timeout",
                    json_error("timeout", "request body was not completed in time"),
                    true,
                ));
            }
            Err(_) => return ReadOutcome::Closed,
        }
    }
    let body = buf[body_start..total].to_vec();
    buf.drain(..total);
    ReadOutcome::Request(Request {
        method,
        path: path.to_string(),
        query,
        headers,
        body,
        http11: version == "HTTP/1.1",
    })
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn route(req: &Request, service: &Arc<Mutex<VmService>>) -> Response {
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/rpc") => {
            let body = String::from_utf8_lossy(&req.body).into_owned();
            let reply = json_rpc_call(&body, service);
            Response::json("200 OK", reply, false)
        }
        ("GET", "/status") => match service.lock() {
            Ok(mut svc) => match svc.dispatch("vm.status", &Json::Null) {
                Ok(v) => Response::json("200 OK", v.to_string(), false),
                Err(e) => Response::json(
                    "200 OK",
                    json_rpc_error(Json::Null, e.code, &e.message),
                    false,
                ),
            },
            Err(_) => Response::json(
                "503 Service Unavailable",
                json_error("service_unavailable", "service lock poisoned"),
                true,
            ),
        },
        ("GET", "/tools") => Response::json("200 OK", tool_list_json(), false),
        ("POST", "/mcp") => {
            // MCP streamable-http transport: POST a JSON-RPC message, get one back
            let body = String::from_utf8_lossy(&req.body).into_owned();
            let reply = mcp_handle(&body, service);
            Response::json("200 OK", reply, false)
        }
        ("GET", "/events") => Response::json(
            "426 Upgrade Required",
            json_error("upgrade_required", "connect with a WebSocket client"),
            false,
        )
        .with_header("Upgrade: websocket"),
        (_, "/rpc") | (_, "/mcp") => Response::json(
            "405 Method Not Allowed",
            json_error("method_not_allowed", "use POST for this route"),
            false,
        )
        .with_header("Allow: POST"),
        (_, "/status") | (_, "/tools") | (_, "/events") => Response::json(
            "405 Method Not Allowed",
            json_error("method_not_allowed", "use GET for this route"),
            false,
        )
        .with_header("Allow: GET"),
        _ => Response::json(
            "404 Not Found",
            json_error("not_found", "unknown route"),
            false,
        ),
    }
}

fn json_rpc_error(id: Json, code: i64, msg: &str) -> String {
    Json::obj(vec![
        ("jsonrpc", Json::str("2.0")),
        ("id", id),
        (
            "error",
            Json::obj(vec![
                ("code", Json::num(code as f64)),
                ("message", Json::str(msg)),
            ]),
        ),
    ])
    .to_string()
}

/// JSON-RPC 2.0 envelope handling shared by /rpc, MCP and the CLI.
pub fn json_rpc_call(body: &str, service: &Arc<Mutex<VmService>>) -> String {
    let parsed = Json::parse(body);
    let Ok(req) = parsed else {
        return json_rpc_error(Json::Null, -32700, "parse error");
    };
    let id = req.get("id").cloned().unwrap_or(Json::Null);
    let Some(method) = req.str_field("method") else {
        return json_rpc_error(id, -32600, "missing method");
    };
    let params = req.get("params").cloned().unwrap_or(Json::Null);
    // batch of named tools as one envelope
    let is_batch = method == "batch";
    if is_batch {
        let items = params.as_arr().unwrap_or(&[]);
        let mut out = Vec::new();
        for item in items {
            let m = item.str_field("method").unwrap_or_default();
            let p = item.get("params").cloned().unwrap_or(Json::Null);
            let res = match service.lock() {
                Ok(mut svc) => svc.dispatch(m, &p),
                Err(_) => Err(RpcError::internal("service lock poisoned")),
            };
            match res {
                Ok(v) => out.push(v),
                Err(e) => out.push(Json::obj(vec![("error", Json::str(e.message))])),
            }
        }
        return Json::Arr(out).to_string();
    }
    let res = match service.lock() {
        Ok(mut svc) => svc.dispatch(method, &params),
        Err(_) => Err(RpcError::internal("service lock poisoned")),
    };
    match res {
        Ok(v) => Json::obj(vec![
            ("jsonrpc", Json::str("2.0")),
            ("id", id),
            ("result", v),
        ])
        .to_string(),
        Err(e) => json_rpc_error(id, e.code, &e.message),
    }
}

// ---------- WebSocket event stream ----------

fn ws_accept(key: &str) -> String {
    const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(GUID);
    crate::util::base64(&crate::util::sha1(&input))
}

fn ws_stream_events(
    stream: &mut TcpStream,
    service: Arc<Mutex<VmService>>,
    cfg: &ServerConfig,
    running: &Arc<AtomicBool>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(cfg.ws_poll_interval));
    let mut cursor: u64 = 0;
    let mut scratch = [0u8; 64];
    loop {
        if !running.load(Ordering::SeqCst) {
            return Ok(());
        }
        // Detect client disconnect or a close frame without blocking the stream.
        match stream.peek(&mut scratch) {
            Ok(0) => return Ok(()),
            Ok(_) => match stream.read(&mut scratch) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    if scratch[..n].iter().any(|b| (b & 0x0F) == 0x8) {
                        return Ok(());
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => return Ok(()),
            },
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => return Ok(()),
        }
        let (events, next) = {
            let Ok(svc) = service.lock() else {
                return Ok(());
            };
            let (e, c) = svc.machine.bus.take_after(cursor, 200);
            let next = if e.is_empty() {
                c
            } else {
                e.last().map(|x| x.seq + 1).unwrap_or(c)
            };
            (e, next)
        };
        if !events.is_empty() {
            cursor = next;
            let arr = Json::Arr(
                events
                    .iter()
                    .map(|e| {
                        Json::obj(vec![
                            ("seq", Json::num(e.seq as f64)),
                            ("level", Json::str(e.level.as_str())),
                            ("tag", Json::str(e.tag.clone())),
                            ("msg", Json::str(e.msg.clone())),
                        ])
                    })
                    .collect::<Vec<_>>(),
            );
            let payload = Json::obj(vec![("events", arr)]).to_string();
            ws_send_text(stream, &payload)?;
        }
    }
}

fn ws_send_text(stream: &mut TcpStream, text: &str) -> std::io::Result<()> {
    let payload = text.as_bytes();
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x81); // FIN + text
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= 0xFFFF {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame)?;
    stream.flush()
}

// ---------- MCP helpers ----------

pub const MCP_TOOL_LIST: &[(&str, &str, &str)] = &[
    ("vm.status", "VM state, stats, app handles", ""),
    ("vm.reset", "Reboot the VM (fresh state)", ""),
    ("pm.install", "Install an APK by path", "{path: string}"),
    ("pm.list", "List installed packages", ""),
    ("pm.uninstall", "Remove a package", "{package: string}"),
    (
        "app.start",
        "Start an app's launcher activity",
        "{package: string}",
    ),
    (
        "app.stop",
        "Stop a running app",
        "{handle or package: string}",
    ),
    ("app.list", "List running app handles", ""),
    (
        "run",
        "Run the VM until pause or settle",
        "{budget?: number}",
    ),
    ("resume", "Resume from a pause", "{budget?: number}"),
    ("step", "Step N instructions", "{n?: number}"),
    ("pause", "Pause the VM", ""),
    (
        "breakpoints.set",
        "Set a breakpoint (method-level or pc)",
        "{class?: string, method?: string} or {method: number, pc: number}",
    ),
    ("breakpoints.list", "List breakpoints", ""),
    ("breakpoints.clear", "Clear all breakpoints", ""),
    ("state.tasks", "List VM tasks/threads", ""),
    ("state.frames", "Stack frames of a task", "{task?: number}"),
    ("state.heap", "Heap statistics", ""),
    (
        "state.objects",
        "List live object refs by class",
        "{class?: string, limit?: number}",
    ),
    ("state.object", "Inspect an object by ref", "{ref: number}"),
    (
        "state.statics",
        "Static fields of a class",
        "{class: string}",
    ),
    (
        "object.write",
        "Patch an object field",
        "{ref: number, field: string, value: any}",
    ),
    (
        "static.write",
        "Patch a static field",
        "{class: string, field: string, value: any}",
    ),
    (
        "call",
        "Invoke a method directly",
        "{class: string, method: string, sig: string, args?: any[], this?: number}",
    ),
    (
        "screen.png",
        "Screenshot (file or base64)",
        "{out?: string}",
    ),
    ("screen.info", "Framebuffer info", ""),
    (
        "logcat",
        "Read event stream since cursor",
        "{cursor?: number, level?: string, tag?: string}",
    ),
    (
        "snapshot.save",
        "Snapshot the full VM state",
        "{path?: string}",
    ),
    ("snapshot.load", "Restore a snapshot", "{path: string}"),
    ("api.coverage", "Implemented framework API surface", ""),
    (
        "adb.devices",
        "List adb devices (real Android: android15 container, hardware)",
        "",
    ),
    (
        "adb.connect",
        "Connect adb to a host:port",
        "{host: string}",
    ),
    (
        "adb.shell",
        "Run a shell command on a real Android device",
        "{cmd: string, serial?: string, timeout?: number}",
    ),
    (
        "adb.install",
        "Install an APK on a real device",
        "{path: string, serial?: string}",
    ),
    (
        "adb.uninstall",
        "Remove a package from a real device",
        "{package: string, serial?: string}",
    ),
    (
        "adb.am_start",
        "Launch an activity on a real device",
        "{component: string, serial?: string}",
    ),
    (
        "adb.input",
        "Input tap/swipe/text/keyevent",
        "{kind: string, args: number[]|string, serial?: string}",
    ),
    (
        "adb.screencap",
        "Screenshot a real device (PNG)",
        "{out?: string, serial?: string}",
    ),
    (
        "adb.logcat",
        "Real device logcat dump",
        "{tail?: number, filter?: string, serial?: string}",
    ),
    (
        "adb.packages",
        "List third-party packages on a real device",
        "{serial?: string}",
    ),
    (
        "adb.ui",
        "UI hierarchy dump (parsed nodes with bounds/text)",
        "{serial?: string}",
    ),
];

pub fn tool_list_json() -> String {
    let tools = MCP_TOOL_LIST
        .iter()
        .map(|(name, desc, params)| {
            Json::obj(vec![
                ("name", Json::str(*name)),
                ("description", Json::str(*desc)),
                ("params", Json::str(*params)),
            ])
        })
        .collect();
    Json::Arr(tools).to_string()
}

pub fn mcp_handle(body: &str, service: &Arc<Mutex<VmService>>) -> String {
    let Ok(req) = Json::parse(body) else {
        return json_rpc_error(Json::Null, -32700, "parse error");
    };
    let id = req.get("id").cloned().unwrap_or(Json::Null);
    let Some(method) = req.str_field("method") else {
        return json_rpc_error(id, -32600, "missing method");
    };
    let params = req.get("params").cloned().unwrap_or(Json::Null);
    match method {
        "initialize" => Json::obj(vec![
            ("jsonrpc", Json::str("2.0")),
            ("id", id),
            (
                "result",
                Json::obj(vec![
                    ("protocolVersion", Json::str("2024-11-05")),
                    (
                        "serverInfo",
                        Json::obj(vec![
                            ("name", Json::str("litebox")),
                            ("version", Json::str(env!("CARGO_PKG_VERSION"))),
                        ]),
                    ),
                    (
                        "capabilities",
                        Json::obj(vec![("tools", Json::obj(vec![]))]),
                    ),
                ]),
            ),
        ])
        .to_string(),
        "tools/list" => {
            let tools = MCP_TOOL_LIST
                .iter()
                .map(|(name, desc, params)| {
                    Json::obj(vec![
                        ("name", Json::str(*name)),
                        ("description", Json::str(*desc)),
                        (
                            "inputSchema",
                            Json::obj(vec![
                                ("type", Json::str("object")),
                                ("additionalProperties", Json::Bool(true)),
                            ]),
                        ),
                        ("_params_hint", Json::str(*params)),
                    ])
                })
                .collect();
            Json::obj(vec![
                ("jsonrpc", Json::str("2.0")),
                ("id", id),
                ("result", Json::obj(vec![("tools", Json::Arr(tools))])),
            ])
            .to_string()
        }
        "tools/call" => {
            let name = params.str_field("name").unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(Json::Null);
            let res = match service.lock() {
                Ok(mut svc) => svc.dispatch(name, &args),
                Err(_) => Err(RpcError::internal("service lock poisoned")),
            };
            match res {
                Ok(v) => {
                    let text = v.to_pretty();
                    Json::obj(vec![
                        ("jsonrpc", Json::str("2.0")),
                        ("id", id),
                        (
                            "result",
                            Json::obj(vec![
                                (
                                    "content",
                                    Json::Arr(vec![Json::obj(vec![
                                        ("type", Json::str("text")),
                                        ("text", Json::str(text)),
                                    ])]),
                                ),
                                ("structuredContent", v),
                            ]),
                        ),
                    ])
                    .to_string()
                }
                Err(e) => Json::obj(vec![
                    ("jsonrpc", Json::str("2.0")),
                    ("id", id),
                    (
                        "result",
                        Json::obj(vec![
                            ("isError", Json::Bool(true)),
                            (
                                "content",
                                Json::Arr(vec![Json::obj(vec![
                                    ("type", Json::str("text")),
                                    ("text", Json::str(format!("{} {}", e.code, e.message))),
                                ])]),
                            ),
                        ]),
                    ),
                ])
                .to_string(),
            }
        }
        "notifications/initialized" => Json::Null.to_string(),
        _ => json_rpc_error(id, -32601, &format!("unknown MCP method: {method}")),
    }
}
