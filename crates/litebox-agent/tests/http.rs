//! Integration tests for the HTTP / WebSocket / MCP control plane.
//! These use a real loopback listener and raw HTTP requests so they exercise
//! parsing, auth, size limits and error responses end to end.
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use litebox_agent::http::{HttpServer, ServerConfig};
use litebox_agent::service::VmService;

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct TestServer {
    addr: SocketAddr,
    running: Arc<AtomicBool>,
    home: PathBuf,
}

impl TestServer {
    fn start(cfg: ServerConfig) -> Self {
        let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let home =
            std::env::temp_dir().join(format!("litebox-http-test-{}-{n}", std::process::id()));
        let core_cfg = litebox_core::Config {
            home: home.clone(),
            ..Default::default()
        };
        let service = Arc::new(Mutex::new(VmService::new(core_cfg).expect("service init")));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let running = HttpServer::serve_listener(listener, service, cfg).expect("serve");
        TestServer {
            addr,
            running,
            home,
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn config(token: Option<&str>) -> ServerConfig {
    ServerConfig {
        token: token.map(|s| s.to_string()),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

fn connect(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    s
}

/// Send a raw request (which must include `Connection: close`) and read the
/// full response.
fn request(addr: SocketAddr, raw: &str) -> String {
    let mut s = connect(addr);
    s.write_all(raw.as_bytes()).expect("write");
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = Vec::new();
    s.read_to_end(&mut out).expect("read");
    String::from_utf8_lossy(&out).into_owned()
}

fn get(addr: SocketAddr, path: &str, headers: &str) -> String {
    request(
        addr,
        &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Connection: close\r\n\r\n"),
    )
}

fn post(addr: SocketAddr, path: &str, headers: &str, body: &str) -> String {
    request(
        addr,
        &format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    )
}

fn status_line(resp: &str) -> &str {
    resp.lines().next().unwrap_or("")
}

fn body(resp: &str) -> &str {
    resp.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("")
}

/// Send an upgrade request and read just the response headers (the server
/// keeps the socket open after a 101).
fn ws_head(addr: SocketAddr, path: &str, headers: &str) -> String {
    let mut s = connect(addr);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{headers}\r\n"
    );
    s.write_all(req.as_bytes()).expect("write");
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match s.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                out.push(byte[0]);
                if out.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn auth_is_required_on_every_route() {
    let srv = TestServer::start(config(Some("s3cret-token")));
    let a = srv.addr;

    for (name, resp) in [
        ("status", get(a, "/status", "")),
        ("rpc", post(a, "/rpc", "", "{}")),
        ("mcp", post(a, "/mcp", "", "{}")),
        ("tools", get(a, "/tools", "")),
        ("events", get(a, "/events", "")),
        ("events-ws", ws_head(a, "/events", "")),
        (
            "status-wrong-bearer",
            get(a, "/status", "Authorization: Bearer wrong\r\n"),
        ),
        (
            "tools-wrong-header",
            get(a, "/tools", "X-Litebox-Token: wrong\r\n"),
        ),
        (
            "status-query-token",
            get(a, "/status?token=s3cret-token", ""),
        ),
        (
            "events-ws-wrong-token",
            ws_head(a, "/events?token=wrong", ""),
        ),
    ] {
        assert!(
            status_line(&resp).starts_with("HTTP/1.1 401"),
            "{name} should be 401, got: {:?}",
            status_line(&resp)
        );
    }
    let unauth = get(a, "/status", "");
    assert!(
        unauth.contains("WWW-Authenticate: Bearer"),
        "401 advertises Bearer auth"
    );
    assert!(unauth.contains("Cache-Control: no-store"));

    let bearer = get(a, "/status", "Authorization: Bearer s3cret-token\r\n");
    assert!(
        status_line(&bearer).starts_with("HTTP/1.1 200"),
        "bearer status: {}",
        status_line(&bearer)
    );
    assert!(
        body(&bearer).contains("\"paused\""),
        "status body: {}",
        body(&bearer)
    );

    let header = get(a, "/tools", "X-Litebox-Token: s3cret-token\r\n");
    assert!(
        status_line(&header).starts_with("HTTP/1.1 200"),
        "header tools: {}",
        status_line(&header)
    );
    assert!(
        body(&header).contains("vm.status"),
        "tools body: {}",
        body(&header)
    );

    let ws = ws_head(a, "/events?token=s3cret-token", "");
    assert!(
        status_line(&ws).starts_with("HTTP/1.1 101"),
        "ws upgrade: {}",
        status_line(&ws)
    );
    assert!(
        ws.contains("Sec-WebSocket-Accept:"),
        "ws accept header: {ws}"
    );
}

#[test]
fn rpc_mcp_limits_and_error_responses() {
    let mut cfg = config(None);
    cfg.max_body_bytes = 64;
    cfg.max_header_bytes = 512;
    let srv = TestServer::start(cfg);
    let a = srv.addr;

    let rpc = post(
        a,
        "/rpc",
        "Content-Type: application/json\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"vm.status\",\"params\":null}",
    );
    assert!(
        status_line(&rpc).starts_with("HTTP/1.1 200"),
        "rpc: {}",
        status_line(&rpc)
    );
    assert!(body(&rpc).contains("\"id\":7"), "rpc body: {}", body(&rpc));
    assert!(
        body(&rpc).contains("\"result\""),
        "rpc body: {}",
        body(&rpc)
    );

    let malformed = post(a, "/rpc", "", "{\"jsonrpc\":");
    assert!(status_line(&malformed).starts_with("HTTP/1.1 200"));
    assert!(
        body(&malformed).contains("-32700"),
        "parse error: {}",
        body(&malformed)
    );

    let init = post(
        a,
        "/mcp",
        "",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}",
    );
    assert!(
        body(&init).contains("protocolVersion"),
        "init: {}",
        body(&init)
    );

    let tools = post(
        a,
        "/mcp",
        "",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}",
    );
    assert!(
        body(&tools).contains("vm.status"),
        "mcp tools: {}",
        body(&tools)
    );

    assert!(status_line(&get(a, "/nope", "")).starts_with("HTTP/1.1 404"));
    let wrong_method = get(a, "/rpc", "");
    assert!(status_line(&wrong_method).starts_with("HTTP/1.1 405"));
    assert!(wrong_method.contains("Allow: POST"));
    let wrong_method2 = post(a, "/status", "", "");
    assert!(status_line(&wrong_method2).starts_with("HTTP/1.1 405"));
    assert!(wrong_method2.contains("Allow: GET"));
    let upgrade = get(a, "/events", "");
    assert!(status_line(&upgrade).starts_with("HTTP/1.1 426"));

    let too_large = request(
        a,
        "POST /rpc HTTP/1.1\r\nHost: localhost\r\nContent-Length: 65\r\nConnection: close\r\n\r\n",
    );
    assert!(
        status_line(&too_large).starts_with("HTTP/1.1 413"),
        "413: {}",
        status_line(&too_large)
    );

    let big_header = format!("X-Pad: {}\r\n", "a".repeat(600));
    let header_too_large = get(a, "/status", &big_header);
    assert!(
        status_line(&header_too_large).starts_with("HTTP/1.1 431"),
        "431: {}",
        status_line(&header_too_large)
    );

    let bad_line = request(a, "BROKEN\r\n\r\n");
    assert!(
        status_line(&bad_line).starts_with("HTTP/1.1 400"),
        "400: {}",
        status_line(&bad_line)
    );

    let dup_len = request(
        a,
        "POST /rpc HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{}",
    );
    assert!(
        status_line(&dup_len).starts_with("HTTP/1.1 400"),
        "dup CL: {}",
        status_line(&dup_len)
    );

    let te = request(
        a,
        "POST /rpc HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    assert!(
        status_line(&te).starts_with("HTTP/1.1 400"),
        "TE: {}",
        status_line(&te)
    );
}
