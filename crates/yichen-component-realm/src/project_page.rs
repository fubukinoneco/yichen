use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

use crate::{PAGE_URL, RealmError, assets::HTML};

const ORIGIN: &str = "http://component.localhost";
const PREFIX: &str = "/p/";
const MAX_BYTES: usize = 1_048_576;
const MAX_FILES: usize = 24;

#[derive(Clone)]
pub struct ProjectPageAssets {
    entry_path: String,
    source: String,
    files: BTreeMap<String, (&'static str, Arc<[u8]>)>,
    csp: String,
    connections: String,
    project_media: bool,
}

impl ProjectPageAssets {
    pub fn new(entry: &str, files: BTreeMap<String, Arc<[u8]>>) -> Result<Self, RealmError> {
        if files.len() > MAX_FILES || !files.contains_key(entry) {
            return Err(RealmError::InvalidAssets);
        }
        let mut paths = BTreeSet::new();
        let mut total = 0usize;
        let mut table = BTreeMap::new();
        let mut scripts = vec!["'unsafe-inline'".to_owned()];
        let mut styles = vec!["'unsafe-inline'".to_owned()];
        let mut images = vec!["data:".to_owned(), "blob:".to_owned()];
        let mut connections = Vec::new();
        for (name, bytes) in files {
            if !valid_path(&name) || !paths.insert(name.to_ascii_lowercase()) {
                return Err(RealmError::InvalidAssets);
            }
            total = total.saturating_add(bytes.len());
            if total > MAX_BYTES { return Err(RealmError::InvalidAssets); }
            let suffix = name.rsplit_once('.').ok_or(RealmError::InvalidAssets)?.1.to_ascii_lowercase();
            let path = format!("{PREFIX}{name}");
            let url = format!("{ORIGIN}{path}");
            let mime = match (name == entry, suffix.as_str()) {
                (true, "html") if !bytes.is_empty() && valid_text(&bytes, 256 * 1024) => "text/html; charset=utf-8",
                (false, "js") if valid_text(&bytes, 512 * 1024) => {
                    scripts.push(url.clone()); "text/javascript; charset=utf-8"
                }
                (false, "css") if valid_text(&bytes, 512 * 1024) => {
                    styles.push(url.clone()); "text/css; charset=utf-8"
                }
                (false, "png") if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
                (false, "jpg" | "jpeg") if bytes.starts_with(b"\xff\xd8\xff") => "image/jpeg",
                (false, "gif") if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") => "image/gif",
                (false, "webp") if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) => "image/webp",
                _ => return Err(RealmError::InvalidAssets),
            };
            if mime.starts_with("image/") { images.push(url.clone()); }
            if name != entry { connections.push(format!("\"{url}\"")); }
            table.insert(path, (mime, bytes));
        }
        let csp = format!("sandbox allow-scripts; default-src 'none'; script-src {}; style-src {}; img-src {}; \
            connect-src 'none'; object-src 'none'; worker-src 'none'; frame-src 'none'; child-src 'none'; \
            frame-ancestors 'none'; base-uri 'none'; form-action 'none'; font-src 'none'; media-src 'none'; manifest-src 'none'",
            scripts.join(" "), styles.join(" "), images.join(" "));
        let entry_path = format!("{PREFIX}{entry}");
        Ok(Self { source: format!("{ORIGIN}{entry_path}"), entry_path, files: table, csp, project_media: false,
            connections: format!("({}); redirects=block; webrtc=block", connections.join(" ")) })
    }

    /// Only the local display owner supplies the expected digest, never a ZIP
    /// or the rendering page. This view cannot serve any author-supplied asset.
    pub fn project_media(port: u16, expected: &str, health: &[u8]) -> Result<Self, RealmError> {
        if !(8190..=8199).contains(&port) || health.len() > 1024 || expected.len() != 16
            || !expected.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
            return Err(RealmError::InvalidAssets);
        }
        let value: serde_json::Value = serde_json::from_slice(health).map_err(|_| RealmError::InvalidAssets)?;
        if value["ok"] != true || value["service"] != "project-media" || value["version"] != "1.1"
            || value["root_fingerprint"] != expected {
            return Err(RealmError::InvalidAssets);
        }
        let source = format!("http://127.0.0.1:{port}/");
        Ok(Self {
            connections: format!(r#"("{source}"); redirects=block; webrtc=block"#), source,
            csp: "default-src 'none'; frame-ancestors 'none'; base-uri 'none'".to_owned(),
            entry_path: String::new(), files: BTreeMap::new(), project_media: true,
        })
    }

    pub(crate) fn is_project_media(&self) -> bool { self.project_media }

    pub(crate) fn permits(&self, method: &str, url: &str, ready: bool) -> bool {
        if !self.project_media || !ready {
            return self.resolve(method, url, ready).is_some();
        }
        let Some(tail) = url.strip_prefix(&self.source) else { return false; };
        match method {
            "GET" => matches!(tail, "" | "style.css" | "app.js" | "vendor/lucide.min.js"
                | "api/stats" | "api/folders" | "api/list")
                || tail.starts_with("api/list?")
                || tail.strip_prefix("media/").is_some_and(|id| id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit())),
            "POST" => matches!(tail, "api/folders" | "api/move" | "api/save" | "api/rename" | "api/tag"
                | "api/delete" | "api/cleanup" | "api/scan"),
            _ => false,
        }
    }

    pub(crate) fn source(&self) -> &str { &self.source }
    pub(crate) fn csp(&self) -> &str { &self.csp }
    pub(crate) fn connections(&self) -> &str { &self.connections }

    pub(crate) fn resolve(&self, method: &str, url: &str, ready: bool) -> Option<(&'static str, &[u8])> {
        if method != "GET" { return None; }
        if url == PAGE_URL { return (!ready).then_some(("text/html; charset=utf-8", HTML)); }
        if !ready { return None; }
        self.files.get(url.strip_prefix(ORIGIN)?).map(|(mime, bytes)| (*mime, bytes.as_ref()))
    }

    pub(crate) fn is_asset(&self, path: &str) -> bool { path != self.entry_path && self.files.contains_key(path) }
}

fn valid_path(value: &str) -> bool {
    value.len() <= 160 && value.split('/').count() <= 6 && value.split('/').all(|part|
        !part.is_empty() && part.len() <= 63 && !part.ends_with('.') && part.bytes().enumerate().all(|(i, byte)|
            byte.is_ascii_alphanumeric() || byte == b'_' || (i > 0 && matches!(byte, b'.' | b'-'))))
}

fn valid_text(bytes: &[u8], limit: usize) -> bool {
    bytes.len() <= limit && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_needs_matching_service_and_is_not_an_author_origin() {
        let root = "fedcba9876543210";
        let health = br#"{"ok":true,"service":"project-media","version":"1.1","root_fingerprint":"fedcba9876543210"}"#;
        for (port, digest, response) in [(8190, "0123456789abcdef", health.as_slice()),
            (8200, root, health), (8199, root, b"{}"), (8190, root, b"<html>")] {
            assert!(ProjectPageAssets::project_media(port, digest, response).is_err());
        }
        let media = ProjectPageAssets::project_media(8198, root, health).unwrap();
        assert!(media.permits("GET", PAGE_URL, false));
        assert!(!media.permits("GET", media.source(), false));
        assert!(media.permits("GET", media.source(), true));
        assert!(media.permits("GET", "http://127.0.0.1:8198/api/list?limit=48&folder=", true));
        assert!(media.permits("GET", "http://127.0.0.1:8198/media/0123456789abcdef", true));
        assert!(media.permits("POST", "http://127.0.0.1:8198/api/save", true));
        for url in ["http://127.0.0.1:8190/", "http://127.0.0.1:8198.evil.invalid/",
            "http://127.0.0.1:8198/api/import", "http://127.0.0.1:8198/media/0123456789abcdef?download=1",
            "http://component.localhost/p/app.js", "https://example.com/", PAGE_URL] {
            assert!(!media.permits("GET", url, true));
            assert!(!media.permits("POST", url, true));
        }
    }

    #[test]
    fn project_page_broker_releases_only_exact_declared_bytes_after_inert_document() {
        let assets = ProjectPageAssets::new("ui/index.html", BTreeMap::from([
            ("ui/index.html".to_owned(), Arc::from(&b"<!doctype html><button>Test</button>"[..])),
            ("ui/main.js".to_owned(), Arc::from(&b"document.title='ready';"[..])),
        ])).unwrap();
        assert!(assets.resolve("GET", PAGE_URL, false).is_some());
        assert!(assets.resolve("GET", PAGE_URL, true).is_none());
        let script = "http://component.localhost/p/ui/main.js";
        assert_eq!(assets.source(), "http://component.localhost/p/ui/index.html");
        assert!(!assets.is_project_media());
        assert!(!assets.permits("GET", "http://127.0.0.1:8190/", true));
        assert!(assets.resolve("GET", script, false).is_none());
        assert_eq!(assets.resolve("GET", script, true).unwrap().1, b"document.title='ready';");
        assert!(assets.resolve("POST", script, true).is_none());
        assert!(assets.resolve("GET", "http://component.localhost/p/ui/missing.js", true).is_none());
        assert!(assets.resolve("GET", "http://component.localhost/p/ui/main.js?v=2", true).is_none());
        assert!(assets.is_asset("/p/ui/main.js"));
        assert!(!assets.is_asset("/p/ui/index.html"));
        assert!(assets.connections().contains("redirects=block; webrtc=block"));
        assert!(!assets.connections().contains("*"));
        assert!(assets.csp().starts_with("sandbox allow-scripts;"));
        assert!(assets.csp().contains("connect-src 'none'"));
        assert!(assets.csp().contains("frame-ancestors 'none'"));
        assert!(!assets.csp().contains("unsafe-eval"));
    }
}
