//! Anonymous dependency transfers with bounded no-progress handling.
use std::fmt;
use std::future::Future;
use std::io::{self, Write};
#[cfg(windows)]
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::{Client, Url};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{self, Instant, Interval, MissedTickBehavior};

use super::{
    Download, MaintenanceResult, PendingDownload, dependency_redirect, dependency_status,
    may_try_next_source, redirect_location, verify_file,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(60);
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const ZERO_SAMPLE_LIMIT: u8 = 3;
const LARGE_ARTIFACT: u64 = 64 * 1024 * 1024;
pub(super) const STALLED: &str = "maintenance.download.transfer_stalled";

pub(crate) struct TransferClient {
    client: Client,
    runtime: Runtime,
    sample_interval: Duration,
    last_refresh: Mutex<Option<Instant>>,
}

impl TransferClient {
    pub(crate) fn new() -> MaintenanceResult<Self> {
        Self::with_builder(Self::builder(), SAMPLE_INTERVAL)
    }

    pub(super) fn builder() -> reqwest::ClientBuilder {
        Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .retry(reqwest::retry::never())
            // Connect is bounded separately; there is no total transfer deadline.
            .connect_timeout(Duration::from_secs(20))
            .user_agent("YiChen-maintenance/1")
    }

    pub(super) fn with_builder(builder: reqwest::ClientBuilder, sample_interval: Duration) -> MaintenanceResult<Self> {
        let client = builder.build().map_err(|_| "maintenance.download.client_failed")?;
        // The existing scoped workers drive their own streams. Only HTTP I/O needs
        // a shared runtime worker, and no detached task writes a cache file.
        let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()
            .map_err(|_| "maintenance.download.client_failed")?;
        Ok(Self { client, runtime, sample_interval, last_refresh: Mutex::new(None) })
    }

    pub(super) fn dependency(
        &self, download: &Download, path: &Path, url: &Url, next: Option<&Url>,
    ) -> MaintenanceResult<PathBuf> {
        self.runtime.block_on(async {
            let mut progress = Progress::new(download, host(url), self.sample_interval);
            progress.start();
            let result = self.receive(path, url, &mut progress).await;
            // receive() has already dropped its request, response and file before
            // this function can return to the ordered source loop.
            if let Err(error) = &result { progress.failure(error, next); }
            result
        })
    }

    async fn receive(&self, path: &Path, source: &Url, progress: &mut Progress<'_>) -> MaintenanceResult<PathBuf> {
        let request = self.client.get(source.clone());
        let mut response = progress.wait(request.send()).await?.map_err(request_error)?;
        if matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
            let url = dependency_redirect(source, redirect_location(response.headers())?)?;
            drop(response);
            progress.redirect(host(&url));
            response = progress.wait(self.client.get(url).send()).await?.map_err(request_error)?;
        }
        dependency_status(response.status().as_u16())?;
        let download = progress.download;
        if response.content_length().is_some_and(|size| size != download.size_bytes) {
            return Err("maintenance.download.size_mismatch".into());
        }
        let mut pending = PendingDownload::create(path, download)?;
        while let Some(chunk) = progress.wait(response.chunk()).await?.map_err(|_| "maintenance.download.interrupted")? {
            pending.write(&chunk)?;
            progress.copied = pending.copied;
            progress.refresh(&self.last_refresh);
        }
        drop(response);
        if progress.copied == download.size_bytes && download.size_bytes >= LARGE_ARTIFACT {
            notice(Tone::Info, format_args!("[\u{6821}\u{9a8c} / Verifying] {}", download.name.escape_debug()));
        }
        let path = pending.finish()?;
        notice(Tone::Complete, format_args!("[\u{5df2}\u{6821}\u{9a8c} / Verified] {}  @ {}  {}",
            short_name(&download.name), progress.host, amount(download.size_bytes as f64)));
        Ok(path)
    }
}

fn request_error(error: reqwest::Error) -> &'static str {
    if error.is_connect() && error.is_timeout() {
        "maintenance.download.connection_timeout"
    } else {
        "maintenance.download.network_failed"
    }
}

pub(super) fn reuse_verified(download: &Download, path: &Path) -> MaintenanceResult<bool> {
    match path.symlink_metadata() {
        Ok(_) => {},
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err("maintenance.download.file_unreadable".into()),
    }
    if download.size_bytes >= LARGE_ARTIFACT {
        notice(Tone::Info, format_args!("[\u{6821}\u{9a8c}\u{7f13}\u{5b58} / Checking cache] {}", download.name.escape_debug()));
    }
    if let Err(error) = verify_file(path, download.size_bytes, &download.sha256) {
        notice(Tone::Error, format_args!("[\u{7f13}\u{5b58}\u{6821}\u{9a8c}\u{5931}\u{8d25} / Cache verification failed] {}  ({error})",
            download.name.escape_debug()));
        return Err(error);
    }
    notice(Tone::Complete, format_args!("[\u{5df2}\u{7f13}\u{5b58} / Cache verified] {}", short_name(&download.name)));
    Ok(true)
}

fn host(url: &Url) -> &str { url.host_str().unwrap_or("unknown") }

struct Progress<'a> {
    download: &'a Download,
    host: String,
    ticker: Interval,
    last_at: Instant,
    last_report_at: Instant,
    last_bytes: u64,
    copied: u64,
    zero_samples: u8,
    speed: Option<f64>,
}

impl<'a> Progress<'a> {
    fn new(download: &'a Download, host: &str, interval: Duration) -> Self {
        let now = Instant::now();
        let mut ticker = time::interval_at(now + interval, interval);
        // A delayed poll must not turn missed ticks into several instant zero samples.
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self { download, host: host.to_owned(), ticker, last_at: now, last_report_at: now,
            last_bytes: 0, copied: 0, zero_samples: 0, speed: None }
    }

    async fn wait<F: Future>(&mut self, future: F) -> MaintenanceResult<F::Output> {
        tokio::pin!(future);
        loop {
            tokio::select! {
                biased;
                _ = self.ticker.tick() => {
                    self.sample();
                    if self.zero_samples == ZERO_SAMPLE_LIMIT { return Err(STALLED.into()); }
                }
                output = &mut future => return Ok(output),
            }
        }
    }

    fn start(&self) {
        if self.download.size_bytes >= LARGE_ARTIFACT {
            notice(Tone::Info, format_args!("\n[\u{4e0b}\u{8f7d} / Download] {}\n  {}  |  {}",
                self.download.name.escape_debug(), self.host, amount(self.download.size_bytes as f64)));
        }
    }

    fn redirect(&mut self, next: &str) {
        if self.host == next { return; }
        notice(Tone::Info, format_args!("[\u{4e0b}\u{8f7d}\u{5730}\u{5740} / Download host] {}  {} -> {}",
            self.download.name.escape_debug(), self.host, next));
        self.host = next.to_owned();
    }

    fn sample(&mut self) {
        let now = Instant::now();
        let delta = self.copied - self.last_bytes;
        self.speed = Some(delta as f64 / (now - self.last_at).as_secs_f64());
        self.last_at = now;
        self.last_report_at = now;
        self.last_bytes = self.copied;
        self.zero_samples = if delta == 0 { self.zero_samples + 1 } else { 0 };
        self.report(self.speed, self.zero_samples);
    }

    fn refresh(&mut self, last_refresh: &Mutex<Option<Instant>>) {
        if self.download.size_bytes < LARGE_ARTIFACT || self.copied == self.download.size_bytes { return; }
        let now = Instant::now();
        if now - self.last_report_at < REFRESH_INTERVAL { return; }
        self.last_report_at = now;
        // Extra byte-count refreshes are throttled across workers. They never
        // advance the idle streak or recompute the minute's average.
        let Ok(mut last) = last_refresh.lock() else { return; };
        if last.is_some_and(|previous| now.saturating_duration_since(previous) < REFRESH_INTERVAL) { return; }
        *last = Some(now);
        drop(last);
        self.report(self.speed.filter(|rate| *rate > 0.0), 0);
    }

    fn report(&self, speed: Option<f64>, idle: u8) {
        let text = progress_block(&self.download.name, &self.host, self.copied, self.download.size_bytes, speed, idle);
        let tone = if idle == 0 { Tone::Info } else { Tone::Warning };
        notice(tone, format_args!("{text}"));
    }

    fn failure(&self, error: &str, next: Option<&Url>) {
        let name = short_name(&self.download.name);
        let reason = match error {
            STALLED => "\u{8fde}\u{7eed}\u{4e09}\u{6b21}\u{65e0}\u{6570}\u{636e} / three idle samples",
            "maintenance.download.connection_timeout" => "\u{8fde}\u{63a5}\u{8d85}\u{65f6} / connection timed out",
            "maintenance.download.network_failed" => "\u{7f51}\u{7edc}\u{6545}\u{969c} / network error",
            "maintenance.download.source_unavailable" => "\u{6765}\u{6e90}\u{4e0d}\u{53ef}\u{7528} / source unavailable",
            "maintenance.download.interrupted" => "\u{4f20}\u{8f93}\u{4e2d}\u{65ad} / transfer interrupted",
            _ => error,
        };
        match (may_try_next_source(error), next) {
            (true, Some(next)) => notice(Tone::Warning, format_args!(
                "\n[\u{5207}\u{6362}\u{6765}\u{6e90} / Switching source] {name}\n  {} -> {}\n  {reason}", self.host, host(next))),
            (true, None) => notice(Tone::Error, format_args!(
                "\n[\u{505c}\u{6b62} / Stopped] {name}  @ {}\n  {reason}; \u{65e0}\u{5176}\u{4ed6}\u{6765}\u{6e90} / no next source", self.host)),
            (false, _) => notice(Tone::Error, format_args!(
                "\n[\u{5931}\u{8d25} / Failed] {name}  {}  ({reason})", self.host)),
        }
    }
}

fn short_name(name: &str) -> String {
    let escaped = name.escape_default().to_string();
    if escaped.len() <= 34 { escaped }
    else { format!("{}...{}", &escaped[..23], &escaped[escaped.len() - 8..]) }
}

fn progress_block(name: &str, host: &str, copied: u64, total: u64, rate: Option<f64>, idle: u8) -> String {
    const WIDTH: usize = 16;
    let filled = (copied * WIDTH as u64 / total) as usize;
    let bar = format!("{}{}", "#".repeat(filled), "-".repeat(WIDTH - filled));
    let speed = match rate {
        Some(value) if value > 0.0 && value < 1.0 => "<1 B/s".into(),
        Some(value) => format!("{}/s", amount(value)),
        None => "\u{6d4b}\u{901f}\u{4e2d} / sampling".into(),
    };
    let idle = if idle == 0 { String::new() } else { format!("  (\u{65e0}\u{6570}\u{636e} / idle {idle}/{ZERO_SAMPLE_LIMIT})") };
    format!("\n  {}  @ {}\n  [{bar}] {:>5.1}%  {} / {}  {speed}{idle}",
        short_name(name), host.escape_debug(), 100.0 * copied as f64 / total as f64,
        amount(copied as f64), amount(total as f64))
}

fn amount(bytes: f64) -> String {
    if bytes >= 1024.0 * 1024.0 * 1024.0 { format!("{:.2} GiB", bytes / (1024.0 * 1024.0 * 1024.0)) }
    else if bytes >= 1024.0 * 1024.0 { format!("{:.1} MiB", bytes / (1024.0 * 1024.0)) }
    else if bytes >= 1024.0 { format!("{:.1} KiB", bytes / 1024.0) }
    else { format!("{bytes:.0} B") }
}

enum Tone { Info, Warning, Complete, Error }

pub(crate) fn transfer_heading(text: fmt::Arguments<'_>) {
    notice(Tone::Info, format_args!("\n[{text}]"));
}

fn notice(tone: Tone, text: fmt::Arguments<'_>) {
    let stderr = io::stderr();
    let mut output = stderr.lock();
    #[cfg(windows)]
    let mut console = if stderr.is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        use winapi_util::console::{Color, Console, Intense};
        Console::stderr().ok().map(|mut console| {
            let color = match tone { Tone::Info => Color::Cyan, Tone::Warning => Color::Yellow,
                Tone::Complete => Color::Green, Tone::Error => Color::Red };
            let _ = console.fg(Intense::Yes, color);
            console
        })
    } else { None };
    #[cfg(not(windows))]
    let _ = tone;
    // Console failure must not change the transfer or verification result.
    let _ = writeln!(output, "{text}");
    let _ = output.flush();
    #[cfg(windows)]
    if let Some(console) = &mut console { let _ = console.reset(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::deps::tests::Fixture;
    use std::cell::Cell;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    fn tiny_download() -> Download {
        Download {
            name: "fixture.whl".into(),
            url: "https://files.pythonhosted.org/fixture.whl".into(),
            size_bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        }
    }

    #[test]
    fn third_zero_cancels_the_wait_and_any_real_progress_resets_the_streak() {
        let runtime = Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let start = Instant::now();
            let download = tiny_download();
            let mut progress = Progress::new(&download, "example.test", SAMPLE_INTERVAL);
            progress.wait(time::sleep(Duration::from_secs(150))).await.unwrap();
            assert_eq!(progress.zero_samples, 2);
            // This positive rate is less than one byte per second. It is still progress.
            progress.copied = 1;
            progress.wait(time::sleep(Duration::from_secs(120))).await.unwrap();
            assert_eq!(progress.zero_samples, 1);

            struct MarkDropped<'a>(&'a Cell<bool>);
            impl Drop for MarkDropped<'_> { fn drop(&mut self) { self.0.set(true); } }
            let dropped = Cell::new(false);
            let guard = MarkDropped(&dropped);
            let result = progress.wait(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            }).await;
            assert_eq!(result.unwrap_err(), STALLED);
            assert!(dropped.get());
            assert_eq!(start.elapsed().as_secs(), 6 * 60);
        });
    }

    #[test]
    fn delayed_polling_does_not_invent_multiple_zero_samples() {
        let runtime = Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let download = tiny_download();
            let mut progress = Progress::new(&download, "example.test", SAMPLE_INTERVAL);
            time::advance(Duration::from_secs(600)).await;
            progress.wait(time::sleep(Duration::from_secs(1))).await.unwrap();
            assert_eq!(progress.zero_samples, 1);
        });
    }

    #[test]
    fn interim_refresh_does_not_resample_the_rate_or_advance_the_idle_streak() {
        let runtime = Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let mut download = tiny_download();
            download.size_bytes = LARGE_ARTIFACT;
            let mut progress = Progress::new(&download, "example.test", SAMPLE_INTERVAL);
            let refresh = Mutex::new(None);
            progress.copied = 120;
            time::advance(REFRESH_INTERVAL).await;
            progress.refresh(&refresh);
            assert!(refresh.lock().unwrap().is_some());
            assert!(progress.speed.is_none());
            assert_eq!(progress.last_bytes, 0);
            assert_eq!(progress.zero_samples, 0);
            progress.wait(time::sleep(SAMPLE_INTERVAL)).await.unwrap();
            assert!((progress.speed.unwrap() - 2.0).abs() < 0.001);
            assert_eq!(progress.last_bytes, 120);
        });
    }

    #[test]
    fn progress_bar_is_compact_and_only_shows_a_sanitized_name_and_host() {
        let url = Url::parse("https://release-assets.githubusercontent.com/signed?signature=secret").unwrap();
        let text = progress_block("fixture\x1b[31m\n.whl", host(&url), 512 * 1024, 1024 * 1024, Some(1.5 * 1024.0 * 1024.0), 0);
        let lines: Vec<_> = text.trim_start_matches('\n').lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("release-assets.githubusercontent.com"));
        assert!(lines[1].contains("[########--------]  50.0%  512.0 KiB / 1.0 MiB  1.5 MiB/s"));
        assert!(!text.contains("/signed") && !text.contains("secret"));
        assert!(text.chars().all(|c| !c.is_control() || c == '\n'));
        assert!(short_name(&"a".repeat(180)).len() <= 34);
    }

    fn accept_request(listener: &TcpListener, path: &str) -> TcpStream {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("loopback accept failed for {path}: {error}"),
            }
        };
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let count = socket.read(&mut buffer).unwrap();
            assert!(count > 0 && request.len() < 8192);
            request.extend_from_slice(&buffer[..count]);
        }
        assert!(request.starts_with(format!("GET {path} HTTP/1.1\r\n").as_bytes()));
        socket
    }

    #[test]
    fn stalled_loopback_response_is_dropped_before_reusing_the_ordered_sources() {
        let fixture = Fixture::new();
        let download = tiny_download();
        let path = super::super::cache_path(&fixture.context, &download).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let sources = [
            Url::parse(&format!("http://first.test:{}/first", address.port())).unwrap(),
            Url::parse(&format!("http://second.test:{}/second", address.port())).unwrap(),
        ];
        let client = TransferClient::with_builder(TransferClient::builder().https_only(false).no_proxy()
            .resolve("first.test", address).resolve("second.test", address), Duration::from_millis(250)).unwrap();

        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                let mut first = accept_request(&listener, "/first");
                first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na").unwrap();
                let mut second = accept_request(&listener, "/second");
                second.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").unwrap();
                match first.read(&mut [0; 1]) {
                    Ok(0) => {},
                    Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted) => {},
                    result => panic!("stalled response did not close: {result:?}"),
                }
            });
            let mut errors = Vec::new();
            let result = super::super::ordered_sources(&sources, |source, next| {
                let result = client.dependency(&download, &path, source, next);
                if let Err(error) = &result { errors.push(error.clone()); }
                result
            }).unwrap();
            assert_eq!(errors, [STALLED]);
            assert_eq!(result, path);
            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            assert!(reuse_verified(&download, &path).unwrap());
            let partials: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten().filter(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "part")
            }).collect();
            assert_eq!(partials.len(), 1);
            assert_eq!(std::fs::read(partials[0].path()).unwrap(), b"a");
            server.join().unwrap();
        });
    }

}
