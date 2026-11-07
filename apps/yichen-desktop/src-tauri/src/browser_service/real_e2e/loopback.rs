use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::browser_service::network::BrowserNavigationGrant;

const PROFILE_COOKIE: &str = "yichen_b10_profile=A";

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
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request_bytes = [0_u8; 8192];
    let read = stream.read(&mut request_bytes).unwrap_or(0);
    let request = String::from_utf8_lossy(&request_bytes[..read]);
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .unwrap_or("/");
    let has_profile_cookie = request.lines().any(|line| {
        line.get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
            && line.contains(PROFILE_COOKIE)
    });
    let (profile_text, cookie_header) = match path {
        "/set-a" => ("Profile A", Some(PROFILE_COOKIE)),
        "/check" if has_profile_cookie => ("Profile A", None),
        _ => ("Fresh Profile", None),
    };
    let body = if path == "/controlled" {
        "<!doctype html><html><head><meta charset=utf-8><title>B7 controlled page</title></head><body><label>Owner input <input id=b7-input></label><p id=b7-value>Input empty</p><p id=b7-counter>Counter 0</p><script>window.__b7_token=crypto.randomUUID();window.__b7_counter=0;document.querySelector('#b7-input').addEventListener('input',e=>document.querySelector('#b7-value').textContent='Input '+e.target.value);setInterval(()=>document.querySelector('#b7-counter').textContent='Counter '+(++window.__b7_counter),100);</script></body></html>".to_owned()
    } else { format!(
        "<!doctype html><html><head><meta charset=utf-8><title>BrowserService B10</title></head><body><button id=target onclick=\"this.textContent='Activated'\">Activate</button><p id=profile-state>{profile_text}</p></body></html>"
    ) };
    let mut header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(cookie) = cookie_header {
        header.push_str(&format!(
            "Set-Cookie: {cookie}; Path=/; HttpOnly; SameSite=Lax\r\n"
        ));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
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
}
