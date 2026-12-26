use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::model::SessionSnapshot;
use crate::paths::{atomic_write_bytes, HudPaths};

pub const FAST_BRIDGE_TIMEOUT: Duration = Duration::from_millis(450);
const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024;

/// Navigation jump packet exchanged with the Antigravity sidecar via HTTP `/jump` and `nav_request.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavJumpRequest {
    pub seq: i64,
    pub conversation_id: String,
    pub project_id: String,
    pub workspace_name: String,
    pub requested_at: i64,
}

#[derive(Debug, Deserialize)]
struct FastBridgeFile {
    port: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JumpHttpResponseBody {
    #[serde(default)]
    sent: bool,
    #[serde(default)]
    ws_clients: usize,
    #[serde(default)]
    waiters: usize,
}

/// Result of attempting a fast loopback `/jump` POST (plus retry if port rotated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpDispatchResult {
    pub nav_file_written: bool,
    pub initial_port: u16,
    pub retry_port: Option<u16>,
    pub delivered_to_live_client: bool,
}

/// Loopback `<1ms` fast-jump client paired with atomic `nav_request.json` fallback writes.
#[derive(Debug, Clone)]
pub struct FastBridgeClient {
    inner: Arc<FastBridgeInner>,
}

#[derive(Debug)]
struct FastBridgeInner {
    fast_bridge_file: PathBuf,
    nav_request_file: PathBuf,
    cached_port: AtomicU16,
    last_seq: AtomicI64,
    timeout: Duration,
}

impl FastBridgeClient {
    pub fn from_paths(paths: &HudPaths) -> Self {
        Self::new(
            paths.fast_bridge_file.clone(),
            paths.nav_request_file.clone(),
        )
    }

    pub fn new(fast_bridge_file: PathBuf, nav_request_file: PathBuf) -> Self {
        Self::with_timeout(fast_bridge_file, nav_request_file, FAST_BRIDGE_TIMEOUT)
    }

    pub fn with_timeout(
        fast_bridge_file: PathBuf,
        nav_request_file: PathBuf,
        timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(FastBridgeInner {
                fast_bridge_file,
                nav_request_file,
                cached_port: AtomicU16::new(0),
                last_seq: AtomicI64::new(0),
                timeout,
            }),
        }
    }

    /// Reads the active sidecar port from `fast_bridge.json`, caching it on success.
    pub fn read_fast_bridge_port(&self) -> u16 {
        let Ok(bytes) = fs::read(&self.inner.fast_bridge_file) else {
            return 0;
        };
        let Ok(parsed) = serde_json::from_slice::<FastBridgeFile>(&bytes) else {
            return 0;
        };
        if parsed.port > 0 && parsed.port < 65536 {
            let port = parsed.port as u16;
            self.inner.cached_port.store(port, Ordering::Relaxed);
            return port;
        }
        0
    }

    pub fn build_request(&self, session: &SessionSnapshot) -> NavJumpRequest {
        let now_ms = Utc::now().timestamp_millis();
        let seq = self.next_monotonic_seq(now_ms);
        NavJumpRequest {
            seq,
            conversation_id: session.id.clone(),
            project_id: session.project_id.clone(),
            workspace_name: session.workspace_name.clone(),
            requested_at: now_ms,
        }
    }

    fn next_monotonic_seq(&self, now_ms: i64) -> i64 {
        let mut prev = self.inner.last_seq.load(Ordering::Relaxed);
        loop {
            let next = if now_ms > prev { now_ms } else { prev + 1 };
            match self.inner.last_seq.compare_exchange_weak(
                prev,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    /// Dispatches a click-to-jump asynchronously so the UI thread never blocks on disk or TCP I/O.
    pub fn jump_to_session_async(&self, session: &SessionSnapshot) {
        if session.id == "demo-preview-session" || session.id.trim().is_empty() {
            return;
        }
        let req = self.build_request(session);
        let client = self.clone();
        std::thread::spawn(move || {
            let _ = client.dispatch_request_sync(&req);
        });
    }

    /// Executes both the background atomic `nav_request.json` write and loopback HTTP POST
    /// (with stale-port retry when `wsClients == 0 && waiters == 0` or connection fails).
    pub fn dispatch_request_sync(&self, req: &NavJumpRequest) -> JumpDispatchResult {
        let Ok(body) = serde_json::to_vec(req) else {
            return JumpDispatchResult {
                nav_file_written: false,
                initial_port: 0,
                retry_port: None,
                delivered_to_live_client: false,
            };
        };

        // Always inspect fast_bridge.json first so we avoid stale ports after language_server restart.
        let disk_port = self.read_fast_bridge_port();
        let port = if disk_port > 0 {
            disk_port
        } else {
            self.inner.cached_port.load(Ordering::Relaxed)
        };

        // Write nav_request.json in parallel off the HTTP critical path.
        let nav_path = self.inner.nav_request_file.clone();
        let nav_body = body.clone();
        let nav_writer =
            std::thread::spawn(move || atomic_write_bytes(&nav_path, &nav_body).is_ok());

        let mut delivered = false;
        let mut retry_port = None;

        if port > 0 {
            delivered = post_jump_http(port, &body, self.inner.timeout);
            if !delivered {
                let fresh_port = self.read_fast_bridge_port();
                if fresh_port > 0 && fresh_port != port {
                    retry_port = Some(fresh_port);
                    delivered = post_jump_http(fresh_port, &body, self.inner.timeout);
                }
            }
        }

        let nav_file_written = nav_writer.join().unwrap_or(false);
        JumpDispatchResult {
            nav_file_written,
            initial_port: port,
            retry_port,
            delivered_to_live_client: delivered,
        }
    }
}

/// Sends a minimal raw HTTP/1.1 `POST /jump` request over `std::net::TcpStream` to `127.0.0.1:<port>`.
/// Returns `true` iff HTTP 200 and response JSON reports `sent && (wsClients > 0 || waiters > 0)`.
pub fn post_jump_http(port: u16, json_body: &[u8], timeout: Duration) -> bool {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let header = format!(
        "POST /jump HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        json_body.len()
    );
    if stream.write_all(header.as_bytes()).is_err() {
        return false;
    }
    if stream.write_all(json_body).is_err() {
        return false;
    }
    let _ = stream.flush();

    let mut resp = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(MAX_HTTP_RESPONSE_BYTES.saturating_sub(resp.len()));
                resp.extend_from_slice(&chunk[..take]);
                if resp.len() >= MAX_HTTP_RESPONSE_BYTES {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    parse_jump_http_response(&resp)
}

fn parse_jump_http_response(raw: &[u8]) -> bool {
    let Some(split_pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let headers_raw = String::from_utf8_lossy(&raw[..split_pos]);
    let mut lines = headers_raw.lines();
    let Some(status_line) = lines.next() else {
        return false;
    };
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code != 200 {
        return false;
    }

    let is_chunked = lines.any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let body_slice = &raw[split_pos + 4..];
    let decoded_chunked;
    let body_bytes: &[u8] = if is_chunked {
        decoded_chunked = decode_chunked_body(body_slice);
        &decoded_chunked
    } else {
        body_slice
    };

    let Ok(parsed) = serde_json::from_slice::<JumpHttpResponseBody>(body_bytes) else {
        return false;
    };
    parsed.sent && (parsed.ws_clients > 0 || parsed.waiters > 0)
}

fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        let Some(end) = pos.checked_add(chunk_len) else {
            break;
        };
        if end > raw.len() {
            out.extend_from_slice(&raw[pos..]);
            break;
        }
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use tempfile::TempDir;

    fn read_http_request_body(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                        let content_len = hdr_str
                            .lines()
                            .find_map(|l| {
                                let lower = l.to_ascii_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= hdr_end + 4 + content_len {
                            return String::from_utf8_lossy(
                                &buf[hdr_end + 4..hdr_end + 4 + content_len],
                            )
                            .into_owned();
                        }
                    }
                }
                Err(_) => break,
            }
        }
        String::new()
    }

    #[test]
    fn fast_bridge_posts_jump_and_writes_nav_request_atomically() {
        let dir = TempDir::new().unwrap();
        let fast_bridge_file = dir.path().join("fast_bridge.json");
        let nav_request_file = dir.path().join("nav_request.json");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(&fast_bridge_file, format!(r#"{{"port":{port}}}"#)).unwrap();

        let (body_tx, body_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let body = read_http_request_body(&mut stream);
            let _ = body_tx.send(body);
            let resp_body = r#"{"ok":true,"sent":true,"wsClients":1,"waiters":0}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let client = FastBridgeClient::new(fast_bridge_file, nav_request_file.clone());
        let req = NavJumpRequest {
            seq: 1_766_700_000_001,
            conversation_id: "conv-jump-1".to_string(),
            project_id: "proj-42".to_string(),
            workspace_name: "agy-floating-hud".to_string(),
            requested_at: 1_766_700_000_001,
        };
        let res = client.dispatch_request_sync(&req);
        server.join().unwrap();

        assert!(res.nav_file_written);
        assert_eq!(res.initial_port, port);
        assert_eq!(res.retry_port, None);
        assert!(res.delivered_to_live_client);

        let received: NavJumpRequest = serde_json::from_str(&body_rx.recv().unwrap()).unwrap();
        assert_eq!(received, req);

        let on_disk: NavJumpRequest =
            serde_json::from_slice(&fs::read(&nav_request_file).unwrap()).unwrap();
        assert_eq!(on_disk, req);
    }

    #[test]
    fn fast_bridge_retries_rotated_port_when_stale_server_has_zero_clients() {
        let dir = TempDir::new().unwrap();
        let fast_bridge_file = dir.path().join("fast_bridge.json");
        let nav_request_file = dir.path().join("nav_request.json");

        let stale_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stale_port = stale_listener.local_addr().unwrap().port();

        let fresh_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fresh_port = fresh_listener.local_addr().unwrap().port();

        fs::write(&fast_bridge_file, format!(r#"{{"port":{stale_port}}}"#)).unwrap();

        let bridge_file_clone = fast_bridge_file.clone();
        let stale_server = std::thread::spawn(move || {
            let (mut stream, _) = stale_listener.accept().unwrap();
            let _ = read_http_request_body(&mut stream);
            // Simulate sidecar rotating fast_bridge.json to the new server
            fs::write(&bridge_file_clone, format!(r#"{{"port":{fresh_port}}}"#)).unwrap();
            let resp_body = r#"{"ok":true,"sent":true,"wsClients":0,"waiters":0}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let fresh_server = std::thread::spawn(move || {
            let (mut stream, _) = fresh_listener.accept().unwrap();
            let _ = read_http_request_body(&mut stream);
            // Respond using Transfer-Encoding: chunked to verify chunked decoding too!
            let json_body = r#"{"ok":true,"sent":true,"wsClients":0,"waiters":1}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                json_body.len(),
                json_body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let client = FastBridgeClient::new(fast_bridge_file, nav_request_file);
        let req = NavJumpRequest {
            seq: 2000,
            conversation_id: "conv-retry".to_string(),
            project_id: String::new(),
            workspace_name: "ws".to_string(),
            requested_at: 2000,
        };
        let res = client.dispatch_request_sync(&req);
        stale_server.join().unwrap();
        fresh_server.join().unwrap();

        assert!(res.nav_file_written);
        assert_eq!(res.initial_port, stale_port);
        assert_eq!(res.retry_port, Some(fresh_port));
        assert!(res.delivered_to_live_client);
    }
}
