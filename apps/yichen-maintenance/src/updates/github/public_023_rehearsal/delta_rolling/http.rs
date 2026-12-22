use super::{BTreeMap, MaintenanceResult, VOLUMES, download};
use reqwest::{blocking::{Client, Response}, header::RANGE, redirect::Policy};
use std::{io::{BufRead, BufReader, Read, Write}, net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering}, thread, time::Duration};

const DEADLINE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span { pub asset: String, pub start: u64, pub size: u64 }

#[derive(Clone, Copy)]
pub(super) enum Fault { None, WrongRange, TruncateFirst(usize), CorruptSecond }

pub(super) fn run<T>(assets: &BTreeMap<String, Vec<u8>>, fault: Fault,
    fetch: impl FnOnce(&mut dyn FnMut(&str, u64, u64) -> MaintenanceResult<Response>) -> T) -> (T, Vec<Span>) {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    assert!(address.ip().is_loopback());
    listener.set_nonblocking(true).unwrap();
    let client = Client::builder().no_proxy().redirect(Policy::none()).http1_only().timeout(DEADLINE).build().unwrap();
    let stop = AtomicBool::new(false);
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> { fn drop(&mut self) { self.0.store(true, Ordering::Release); } }
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut spans = Vec::new();
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, remote)) => {
                        assert!(remote.ip().is_loopback());
                        assert!(spans.len() < 12, "unexpected range request loop");
                        spans.push(respond(stream, assets, fault, spans.is_empty()));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(2)),
                    Err(error) => panic!("fixture HTTP listener: {error}"),
                }
            }
            spans
        });
        let stop = Stop(&stop);
        let result = fetch(&mut |name, start, size| {
            assert!(VOLUMES.contains(&name));
            let total = assets[name].len() as u64;
            let end = start.checked_add(size).filter(|end| size != 0 && *end <= total).unwrap() - 1;
            let response = client.get(format!("http://{address}/{name}"))
                .header(RANGE, format!("bytes={start}-{end}")).send().unwrap();
            download::verify_asset_range_fixture(response, start, size, total)
        });
        drop(stop);
        (result, server.join().unwrap())
    })
}

fn respond(mut stream: TcpStream, assets: &BTreeMap<String, Vec<u8>>, fault: Fault, first: bool) -> Span {
    // A Windows accepted socket may inherit nonblocking mode from the listener.
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    stream.set_write_timeout(Some(DEADLINE)).unwrap();
    let authority = stream.local_addr().unwrap().to_string();
    let (asset, start, end) = read_range(&mut stream, &authority);
    let volume = &assets[asset.as_str()];
    let body = &volume[start as usize..=end as usize];
    let size = body.len() as u64;
    let range_start = if first && matches!(fault, Fault::WrongRange) { start + 1 } else { start };
    let mut response = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range_start}-{end}/{}\r\n\
        Content-Length: {size}\r\nConnection: close\r\n\r\n", volume.len()).into_bytes();
    let truncated = match fault {
        Fault::TruncateFirst(count) if first => {
            assert!(count > 0 && count < body.len());
            response.extend_from_slice(&body[..count]);
            true
        }
        Fault::CorruptSecond if asset == VOLUMES[1] => {
            response.push(body[0] ^ 0x80);
            response.extend_from_slice(&body[1..]);
            false
        }
        _ => { response.extend_from_slice(body); false }
    };
    stream.write_all(&response).unwrap();
    if truncated { stream.shutdown(Shutdown::Write).unwrap(); }
    Span { asset, start, size }
}

fn read_range(stream: &mut TcpStream, authority: &str) -> (String, u64, u64) {
    let mut reader = BufReader::new(stream).take(8192);
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let asset = line.strip_prefix("GET /").and_then(|path| path.strip_suffix(" HTTP/1.1\r\n")).unwrap().to_owned();
    assert!(VOLUMES.contains(&asset.as_str()));
    let mut range = None;
    let mut host = false;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" { break; }
        let (header, value) = line.split_once(':').unwrap();
        assert!(!["authorization", "cookie", "proxy-authorization"].iter().any(|name| header.eq_ignore_ascii_case(name)));
        if header.eq_ignore_ascii_case("host") {
            assert!(!host && value.trim() == authority, "the request must use the exact loopback origin");
            host = true;
        } else if header.eq_ignore_ascii_case("range") {
            let (start, end) = value.trim().strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            assert!(range.replace((start.parse().unwrap(), end.parse().unwrap())).is_none());
        }
    }
    assert!(host, "missing HTTP/1.1 Host");
    let (start, end) = range.expect("the downloader must send a byte range");
    (asset, start, end)
}
