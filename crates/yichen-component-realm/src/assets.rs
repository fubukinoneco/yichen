use std::{collections::BTreeMap, sync::Arc};

use sha2::{Digest, Sha256};

use crate::{
    MAX_ASSET_BYTES, MAX_MEDIA_ASSETS, MAX_MEDIA_BYTES, MAX_SCRIPT_BYTES, MAX_STYLE_BYTES,
    PAGE_URL, RealmError,
};

pub(crate) const HTML: &[u8] = b"<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body><div id=\"root\"></div></body></html>";

pub(crate) const AUTHOR_LOADER: &str = r#"(() => {
  'use strict';
  if (location.href !== 'http://component.localhost/view' || document.scripts.length !== 0 ||
      document.styleSheets.length !== 0) throw new Error('realm author admission changed');
  const style = document.createElement('link');
  style.rel = 'stylesheet'; style.href = '/author.css'; document.head.append(style);
  const script = document.createElement('script');
  script.src = '/author.js'; document.body.append(script);
})()"#;

pub(crate) fn connection_allowlist(scoped_media: bool) -> &'static str {
    if scoped_media {
        "(\"http://component.localhost/author.js\" \"http://component.localhost/author.css\" \"http://component.localhost/media/*\" \"http://yichen-media.localhost/*\"); redirects=block; webrtc=block"
    } else {
        "(\"http://component.localhost/author.js\" \"http://component.localhost/author.css\" \"http://component.localhost/media/*\"); redirects=block; webrtc=block"
    }
}

#[derive(Clone)]
pub struct RealmAsset {
    mime: &'static str,
    bytes: Arc<[u8]>,
}

impl RealmAsset {
    pub fn image(mime: &str, bytes: Arc<[u8]>) -> Result<Self, RealmError> {
        let mime = match mime {
            "image/png" => "image/png",
            "image/jpeg" => "image/jpeg",
            "image/gif" => "image/gif",
            "image/webp" => "image/webp",
            _ => return Err(RealmError::InvalidAssets),
        };
        if bytes.is_empty() || bytes.len() > MAX_MEDIA_BYTES {
            return Err(RealmError::InvalidAssets);
        }
        Ok(Self { mime, bytes })
    }

    pub fn mime(&self) -> &'static str {
        self.mime
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn canonical_path(&self) -> String {
        let extension = match self.mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => unreachable!("RealmAsset only stores the closed image MIME set"),
        };
        format!("/media/{:x}.{extension}", Sha256::digest(&self.bytes))
    }
}

/// An immutable response table, not a native owner or installation capability.
#[derive(Clone)]
pub struct RealmAssets {
    script: Arc<[u8]>,
    style: Arc<[u8]>,
    media: BTreeMap<String, RealmAsset>,
}

impl RealmAssets {
    pub fn new(
        script: Arc<[u8]>,
        style: Arc<[u8]>,
        media: BTreeMap<String, RealmAsset>,
    ) -> Result<Self, RealmError> {
        if script.is_empty()
            || script.len() > MAX_SCRIPT_BYTES
            || style.len() > MAX_STYLE_BYTES
            || media.len() > MAX_MEDIA_ASSETS
            || std::str::from_utf8(&script).is_err()
            || std::str::from_utf8(&style).is_err()
        {
            return Err(RealmError::InvalidAssets);
        }
        let mut total = script.len().saturating_add(style.len());
        for (path, asset) in &media {
            let canonical = asset.canonical_path();
            if path != &canonical
                && !(asset.mime == "image/jpeg"
                    && path == &format!("{}.jpeg", canonical.trim_end_matches(".jpg")))
            {
                return Err(RealmError::InvalidAssets);
            }
            total = total.saturating_add(asset.bytes.len());
            if total > MAX_ASSET_BYTES {
                return Err(RealmError::InvalidAssets);
            }
        }
        Ok(Self {
            script,
            style,
            media,
        })
    }

    pub fn resolve(&self, path: &str) -> Option<(&'static str, &[u8])> {
        match path {
            "/view" => Some(("text/html; charset=utf-8", HTML)),
            "/author.js" => Some(("text/javascript; charset=utf-8", &self.script)),
            "/author.css" => Some(("text/css; charset=utf-8", &self.style)),
            _ => self
                .media
                .get(path)
                .map(|asset| (asset.mime, asset.bytes())),
        }
    }

    pub fn permits_request(&self, method: &str, uri: &str) -> bool {
        if method != "GET" {
            return false;
        }
        exact_asset_path(uri).is_some_and(|path| self.resolve(path).is_some())
    }
}

pub(crate) fn exact_asset_path(uri: &str) -> Option<&str> {
    let path = uri.strip_prefix("http://component.localhost")?;
    if path.is_empty()
        || !path.starts_with('/')
        || path
            .bytes()
            .any(|byte| matches!(byte, b'?' | b'#' | b'%' | b'\\'))
    {
        return None;
    }
    Some(path)
}

pub(crate) fn is_author_page(uri: &str) -> bool {
    uri == PAGE_URL
}

pub(crate) fn scoped_media_request(method: &str, uri: &str) -> bool {
    if method != "GET" && method != "HEAD" {
        return false;
    }
    let Some(source) = uri.strip_prefix("http://yichen-media.localhost/") else {
        return false;
    };
    !source.is_empty()
        && source.len() <= 128
        && source
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets() -> RealmAssets {
        RealmAssets::new(
            Arc::from(&b"export {};"[..]),
            Arc::from(&b""[..]),
            BTreeMap::new(),
        )
        .expect("bounded assets")
    }

    #[test]
    fn response_table_has_no_url_aliases_or_fallback() {
        let assets = assets();
        assert!(assets.permits_request("GET", PAGE_URL));
        assert!(assets.permits_request("GET", "http://component.localhost/author.js"));
        for uri in [
            "http://component.localhost:80/view",
            "https://component.localhost/view",
            "http://component.localhost.evil/view",
            "http://component.localhost@evil/view",
            "http://component.localhost/view?q=1",
            "http://component.localhost/view#same",
            "http://component.localhost/%76iew",
            "http://component.localhost/../author.js",
            "http://component.localhost/missing",
            "file:///author.js",
            "data:text/javascript,alert(1)",
        ] {
            assert!(!assets.permits_request("GET", uri), "{uri}");
        }
        assert!(!assets.permits_request("POST", PAGE_URL));
        assert!(!assets.permits_request("HEAD", PAGE_URL));
    }

    #[test]
    fn normal_realm_first_document_has_no_author_script_style_or_fallback() {
        let assets = assets();
        let (_, document) = assets.resolve("/view").expect("fixed document");
        let document = std::str::from_utf8(document).expect("ASCII template");
        for forbidden in ["<script", "<link", "<iframe", "author.js", "author.css"] {
            assert!(!document.contains(forbidden), "{forbidden}");
        }
        assert!(AUTHOR_LOADER.contains("script.src = '/author.js'"));
        assert!(AUTHOR_LOADER.contains("style.href = '/author.css'"));
        for policy in [connection_allowlist(false), connection_allowlist(true)] {
            assert!(policy.ends_with("; redirects=block; webrtc=block"));
            assert!(!policy.contains("report-to"));
            assert!(!policy.contains("response-origin"));
        }
        assert!(!connection_allowlist(false).contains("yichen-media"));
        assert!(connection_allowlist(true).contains("\"http://yichen-media.localhost/*\""));
    }

    #[test]
    fn only_content_addressed_closed_image_types_enter_the_asset_map() {
        let image = RealmAsset::image("image/png", Arc::from(&b"image fixture"[..]))
            .expect("bounded test bytes");
        let mut media = BTreeMap::new();
        media.insert(image.canonical_path(), image.clone());
        assert!(
            RealmAssets::new(Arc::from(&b"export {};"[..]), Arc::from(&b""[..]), media).is_ok()
        );
        let mut alias = BTreeMap::new();
        alias.insert("/media/chosen.png".into(), image);
        assert!(
            RealmAssets::new(Arc::from(&b"export {};"[..]), Arc::from(&b""[..]), alias).is_err()
        );
        for mime in [
            "image/svg+xml",
            "text/html",
            "application/wasm",
            "text/javascript",
        ] {
            assert!(RealmAsset::image(mime, Arc::from(&b"fixture"[..])).is_err());
        }
    }

    #[test]
    fn scoped_media_is_a_closed_protocol_not_general_network_permission() {
        assert!(scoped_media_request(
            "GET",
            "http://yichen-media.localhost/opaque:source-1"
        ));
        assert!(scoped_media_request(
            "HEAD",
            "http://yichen-media.localhost/opaque:source-1"
        ));
        for uri in [
            "http://yichen-media.localhost/",
            "http://yichen-media.localhost/a?b=1",
            "http://yichen-media.localhost/a/b",
            "http://yichen-media.localhost:80/a",
            "http://yichen-media.localhost.evil/a",
            "http://yichen-media.localhost/%61",
        ] {
            assert!(!scoped_media_request("GET", uri));
        }
        assert!(!scoped_media_request(
            "POST",
            "http://yichen-media.localhost/a"
        ));
    }
}
