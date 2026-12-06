//! Loopback bridge used by the companion browser extension.
//!
//! The bridge listens on 127.0.0.1 only, is started on demand by the first
//! "capture active tab" request, and never exposes anything to the network.
//! A pairing code protects the endpoint so random local processes cannot
//! inject pages.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::Rng;

use super::now_unix_ms;

pub const BRIDGE_PORT: u16 = 17823;
const CAPTURE_TTL_MS: u64 = 120_000;
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct BridgeCapture {
    pub url: String,
    pub title: Option<String>,
    pub received_at_unix_ms: u64,
}

pub struct BrowserBridgeState {
    listener: Mutex<Option<Arc<TcpListener>>>,
    pairing_code: Mutex<String>,
    captures: Arc<Mutex<HashMap<String, BridgeCapture>>>,
}

impl BrowserBridgeState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            listener: Mutex::new(None),
            pairing_code: Mutex::new(random_pairing_code()),
            captures: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn ensure_started(&self) -> Result<(), &'static str> {
        let mut guard = self
            .listener
            .lock()
            .map_err(|_| "external_platform.browser_bridge_locked")?;
        if guard.is_some() {
            return Ok(());
        }
        let listener = Arc::new(
            TcpListener::bind(("127.0.0.1", BRIDGE_PORT))
                .map_err(|_| "external_platform.browser_bridge_bind_failed")?,
        );
        let captures = Arc::clone(&self.captures);
        let code = self
            .pairing_code
            .lock()
            .map_err(|_| "external_platform.browser_bridge_locked")?
            .clone();
        *guard = Some(Arc::clone(&listener));
        std::thread::spawn(move || bridge_serve(listener, captures, code));
        Ok(())
    }

    pub fn pairing_info(&self) -> Result<(u16, String), &'static str> {
        let code = self
            .pairing_code
            .lock()
            .map_err(|_| "external_platform.browser_bridge_locked")?
            .clone();
        Ok((BRIDGE_PORT, code))
    }

    pub fn take_capture(&self, browser: &str) -> Option<BridgeCapture> {
        let mut captures = self.captures.lock().ok()?;
        let now = now_unix_ms();
        captures
            .retain(|_, capture| now.saturating_sub(capture.received_at_unix_ms) <= CAPTURE_TTL_MS);
        captures.remove(browser)
    }
}

impl Default for BrowserBridgeState {
    fn default() -> Self {
        Self::new()
    }
}

fn random_pairing_code() -> String {
    let mut rng = rand::thread_rng();
    let value: u32 = rng.gen_range(0..1_000_000);
    format!("{value:06}")
}

fn bridge_serve(
    listener: Arc<TcpListener>,
    captures: Arc<Mutex<HashMap<String, BridgeCapture>>>,
    code: String,
) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let response = handle_connection(&mut stream, &captures, &code);
        let _ = write_response(&mut stream, response);
    }
}

fn handle_connection(
    stream: &mut TcpStream,
    captures: &Arc<Mutex<HashMap<String, BridgeCapture>>>,
    code: &str,
) -> (u16, String) {
    let Some((head, body)) = read_request(stream) else {
        return (400, json_response(false, "请求无效"));
    };
    let mut head_lines = head.lines();
    let Some(request_line) = head_lines.next() else {
        return (400, json_response(false, "请求无效"));
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method != "POST" || path != "/v1/capture" {
        return (404, json_response(false, "接口不存在"));
    }
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&body) else {
        return (400, json_response(false, "请求体无效"));
    };
    let token = payload
        .get("token")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if token != code {
        return (401, json_response(false, "配对码不正确"));
    }
    let url = payload
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return (400, json_response(false, "URL 无效"));
    }
    let title = payload
        .get("title")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned);
    let browser = payload
        .get("browser")
        .and_then(serde_json::Value::as_str)
        .filter(|value| matches!(*value, "chrome" | "edge" | "firefox"))
        .unwrap_or("chrome");
    let mut captures = match captures.lock() {
        Ok(captures) => captures,
        Err(_) => return (500, json_response(false, "服务不可用")),
    };
    captures.insert(
        browser.to_owned(),
        BridgeCapture {
            url: url.to_owned(),
            title,
            received_at_unix_ms: now_unix_ms(),
        },
    );
    (200, json_response(true, "已接收"))
}

fn json_response(ok: bool, message: &str) -> String {
    format!(
        "{{\"ok\":{},\"message\":\"{}\"}}",
        if ok { "true" } else { "false" },
        message
    )
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 2048];
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        let Some(header_end) = find_subsequence(&buffer, b"\r\n\r\n") else {
            if buffer.len() > MAX_BODY_BYTES {
                return None;
            }
            continue;
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let body_start = header_end + 4;
        let content_length = content_length(&head);
        if let Some(length) = content_length {
            while buffer.len() < body_start + length {
                let read = stream.read(&mut chunk).ok()?;
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_BODY_BYTES {
                    return None;
                }
            }
        }
        let body = String::from_utf8_lossy(&buffer[body_start..]).to_string();
        return Some((head, body));
    }
}

fn content_length(head: &str) -> Option<usize> {
    for line in head.lines().skip(1) {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse().ok();
            }
        }
    }
    None
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn write_response(stream: &mut TcpStream, (status, body): (u16, String)) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let payload = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(payload.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_code_is_six_digits() {
        for _ in 0..50 {
            let code = random_pairing_code();
            assert_eq!(code.len(), 6);
            assert!(code.chars().all(|ch| ch.is_ascii_digit()));
        }
    }

    #[test]
    fn find_subsequence_works() {
        assert_eq!(find_subsequence(b"abc\r\n\r\ndef", b"\r\n\r\n"), Some(3));
        assert_eq!(find_subsequence(b"abc", b"\r\n\r\n"), None);
    }
}
