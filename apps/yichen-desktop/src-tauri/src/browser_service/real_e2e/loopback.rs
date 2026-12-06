use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::browser_service::network::BrowserNavigationGrant;

pub(super) const PROFILE_COOKIE_NAME: &str = "yichen_b10_profile";
const PROFILE_COOKIE_VALUE: &str = "A";
const PROFILE_COOKIE_MAX_AGE_SECONDS: u32 = 600;
pub(super) const PROFILE_CHECK_CROSS_ENTRY: &str = "/profile-cross-entry";
pub(super) const PROFILE_CHECK_SAME_SURFACE: &str = "/profile-same-surface";
pub(super) const PROFILE_CHECK_REOPEN: &str = "/profile-reopen";
pub(super) const PROFILE_CHECK_FRESH: &str = "/profile-fresh";

pub(super) struct LoopbackFixture {
    origin: String,
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LoopbackFixture {
    pub(super) fn start() -> Result<Self, &'static str> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|_| "browser_service.real_e2e_fixture_bind_failed")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "browser_service.real_e2e_fixture_bind_failed")?;
        let port = listener
            .local_addr()
            .map_err(|_| "browser_service.real_e2e_fixture_bind_failed")?
            .port();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => respond(&mut stream),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            origin: format!("http://127.0.0.1:{port}"),
            port,
            stop,
            thread: Some(thread),
        })
    }

    pub(super) fn url(&self, path: &'static str) -> Result<String, &'static str> {
        if !path.starts_with('/') || path.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err("browser_service.real_e2e_fixture_path_invalid");
        }
        Ok(format!("{}{path}", self.origin))
    }

    pub(super) fn grant(&self, destination: &str) -> Result<BrowserNavigationGrant, &'static str> {
        BrowserNavigationGrant::for_registered_loopback(destination, self.port)
            .ok_or("browser_service.real_e2e_grant_unavailable")
    }
}

impl Drop for LoopbackFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn respond(stream: &mut TcpStream) {
    let mut request_bytes = [0_u8; 8192];
    let Some(read) = read_request_headers(stream, &mut request_bytes) else { return; };
    let request = String::from_utf8_lossy(&request_bytes[..read]);
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .unwrap_or("/");
    let has_profile_cookie = request.lines().filter_map(|line| line.split_once(':')).any(|(name, value)| {
        name.eq_ignore_ascii_case("cookie") && value.split(';').any(|cookie| {
            cookie.trim().split_once('=') == Some((PROFILE_COOKIE_NAME, PROFILE_COOKIE_VALUE))
        })
    });
    let profile_check = matches!(path, "/check" | PROFILE_CHECK_CROSS_ENTRY | PROFILE_CHECK_SAME_SURFACE | PROFILE_CHECK_REOPEN | PROFILE_CHECK_FRESH);
    let seed_cookie = path == "/set-a";
    let profile_text = if seed_cookie || (profile_check && has_profile_cookie) {
        "Profile A"
    } else {
        "Fresh Profile"
    };
    let body = if path == "/controlled" {
        "<!doctype html><html><head><meta charset=utf-8><title>B7 controlled page</title></head><body><label>Owner input <input id=b7-input></label><p id=b7-value>Input empty</p><p id=b7-counter>Counter 0</p><script>window.__b7_token=crypto.randomUUID();window.__b7_counter=0;document.querySelector('#b7-input').addEventListener('input',e=>document.querySelector('#b7-value').textContent='Input '+e.target.value);setInterval(()=>document.querySelector('#b7-counter').textContent='Counter '+(++window.__b7_counter),100);</script></body></html>".to_owned()
    } else if path == "/standard-next" {
        concat!(
            "<!doctype html><html><head><meta charset=utf-8><title>Standard find fixture</title></head><body>",
            "<button aria-label=\"Named fixture action\">Different visible copy</button>",
            "<label>Sample field <input value=\"Seeded input value\"></label>",
            "</body></html>",
        )
        .to_owned()
    } else { format!(
        "<!doctype html><html><head><meta charset=utf-8><title>BrowserService B10</title></head><body><button id=target onclick=\"this.textContent='Activated'\">Activate</button><p id=profile-state>{profile_text}</p></body></html>"
    ) };
    let mut header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if seed_cookie {
        // Reopening the last controller may start a new WebView2 session.
        // This gate checks persistent profile data, not session-cookie survival.
        header.push_str(&format!(
            "Set-Cookie: {PROFILE_COOKIE_NAME}={PROFILE_COOKIE_VALUE}; Max-Age={PROFILE_COOKIE_MAX_AGE_SECONDS}; Path=/; HttpOnly; SameSite=Lax\r\n"
        ));
    }
    header.push_str("\r\n");
    let header_sent = stream.write_all(header.as_bytes()).is_ok();
    let complete = header_sent && stream.write_all(body.as_bytes()).is_ok();
    if seed_cookie || profile_check {
        eprintln!("[browser-real-e2e] profile_http: route={path} cookie_received={has_profile_cookie} persistent_header_sent={} response_complete={complete}", seed_cookie && header_sent);
    }
}

fn read_request_headers(stream: &mut TcpStream, buffer: &mut [u8]) -> Option<usize> {
    stream.set_nonblocking(false).ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut filled = 0;
    while filled < buffer.len() {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        stream.set_read_timeout(Some(remaining)).ok()?;
        let count = stream.read(&mut buffer[filled..]).ok()?;
        if count == 0 { return None; }
        let search_start = filled.saturating_sub(3);
        filled += count;
        if let Some(end) = buffer[search_start..filled].windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            return Some(search_start + end + 4);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_is_scoped_to_the_fixture_origin() {
        let fixture = LoopbackFixture::start().expect("fixture");
        let url = fixture.url("/check").expect("fixture URL");
        assert!(fixture.grant(&url).is_ok());
        assert!(fixture.grant("http://127.0.0.1:1/check").is_err());
        assert!(fixture.grant("http://localhost:1/check").is_err());
    }

    #[test]
    fn seed_route_issues_a_persistent_profile_cookie() {
        let fixture = LoopbackFixture::start().expect("fixture");
        let mut stream = TcpStream::connect(("127.0.0.1", fixture.port)).expect("connect fixture");
        stream.set_read_timeout(Some(Duration::from_secs(2))).expect("read deadline");
        stream
            .write_all(b"GET /set-a HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .expect("seed request");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("seed response");
        let cookie = response.lines().find_map(|line| line.strip_prefix("Set-Cookie: "))
            .expect("persistent cookie header");
        assert_eq!(
            cookie,
            format!("{PROFILE_COOKIE_NAME}={PROFILE_COOKIE_VALUE}; Max-Age={PROFILE_COOKIE_MAX_AGE_SECONDS}; Path=/; HttpOnly; SameSite=Lax")
        );
    }
}
