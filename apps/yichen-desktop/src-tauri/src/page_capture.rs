use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use sha2::{Digest, Sha256};

const CAPTURE_TTL_MS: u64 = 5 * 60 * 1_000;
const MAX_CAPTURE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RETAINED_CAPTURES: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageCaptureArtifact {
    pub artifact_ref: String,
    pub captured_view_id: String,
    pub captured_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub mime_type: &'static str,
    pub size_bytes: u64,
    pub content_digest: String,
    pub generation: u64,
}

#[derive(Debug, Clone)]
struct StoredCapture {
    public: PageCaptureArtifact,
    person_id: String,
    workspace_id: String,
    path: PathBuf,
}

#[derive(Default)]
struct PageCaptureInner {
    captures: HashMap<String, StoredCapture>,
    // A consumed artifact remains readable until its lease expires.  The
    // model reads the temporary path after the bridge response returns, so
    // deleting it from `consume` would race the next model invocation.
    consumed: HashMap<String, u64>,
}

/// Owns logical capture references and replay fences. Physical paths never
/// leave the Desktop boundary.
pub struct DesktopPageCaptureState {
    root: PathBuf,
    inner: Mutex<PageCaptureInner>,
}

impl DesktopPageCaptureState {
    pub fn new(root: PathBuf) -> Result<Self, &'static str> {
        fs::create_dir_all(&root).map_err(|_| "page_capture.storage_unavailable")?;
        // The in-memory replay fence is intentionally not persisted.  Any
        // files left by a previous desktop process therefore cannot be
        // replayed and are safe to remove at startup.
        clear_storage(&root)?;
        Ok(Self {
            root,
            inner: Mutex::new(PageCaptureInner::default()),
        })
    }

    pub fn pending_path(
        &self,
        person_id: &str,
        generation: u64,
        nonce: &str,
    ) -> Result<PathBuf, &'static str> {
        validate_fence(person_id, generation)?;
        if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("page_capture.request_invalid");
        }
        let directory = self.root.join(person_id).join(generation.to_string());
        fs::create_dir_all(&directory).map_err(|_| "page_capture.storage_unavailable")?;
        Ok(directory.join(format!("pending-{nonce}.png")))
    }

    pub fn commit(
        &self,
        person_id: &str,
        workspace_id: &str,
        view_id: &str,
        generation: u64,
        pending_path: &Path,
        now_unix_ms: u64,
    ) -> Result<PageCaptureArtifact, &'static str> {
        validate_fence(person_id, generation)?;
        if workspace_id.is_empty() || view_id.is_empty() || now_unix_ms == 0 {
            return Err("page_capture.request_invalid");
        }
        let canonical = pending_path
            .canonicalize()
            .map_err(|_| "page_capture.capture_failed")?;
        let allowed = self
            .root
            .join(person_id)
            .join(generation.to_string())
            .canonicalize()
            .map_err(|_| "page_capture.storage_unavailable")?;
        if !canonical.starts_with(&allowed) || !canonical.is_file() {
            return Err("page_capture.reference_rejected");
        }
        let bytes = fs::read(&canonical).map_err(|_| "page_capture.capture_failed")?;
        if bytes.len() < 32 || bytes.len() as u64 > MAX_CAPTURE_BYTES || !is_png(&bytes) {
            let _ = fs::remove_file(&canonical);
            return Err("page_capture.capture_invalid");
        }
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let nonce = canonical
            .file_stem()
            .and_then(|value| value.to_str())
            .and_then(|value| value.strip_prefix("pending-"))
            .filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("page_capture.reference_rejected")?;
        let artifact_ref = format!("page-capture-{}-{nonce}", &digest[..16]);
        let expires_at_unix_ms = now_unix_ms
            .checked_add(CAPTURE_TTL_MS)
            .ok_or("page_capture.request_invalid")?;
        let public = PageCaptureArtifact {
            artifact_ref: artifact_ref.clone(),
            captured_view_id: view_id.to_owned(),
            captured_at_unix_ms: now_unix_ms,
            expires_at_unix_ms,
            mime_type: "image/png",
            size_bytes: bytes.len() as u64,
            content_digest: digest,
            generation,
        };
        let stored = StoredCapture {
            public: public.clone(),
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            path: canonical,
        };
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "page_capture.storage_unavailable")?;
        cleanup_expired(&mut inner, now_unix_ms);
        while inner.captures.len() >= MAX_RETAINED_CAPTURES {
            if evict_oldest(&mut inner).is_err() {
                let _ = fs::remove_file(&stored.path);
                return Err("page_capture.storage_unavailable");
            }
        }
        inner.captures.insert(artifact_ref, stored);
        Ok(public)
    }

    pub fn consume(
        &self,
        artifact_ref: &str,
        expected_digest: &str,
        person_id: &str,
        workspace_id: &str,
        generation: u64,
        now_unix_ms: u64,
    ) -> Result<PathBuf, &'static str> {
        validate_fence(person_id, generation)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "page_capture.storage_unavailable")?;
        if inner.consumed.contains_key(artifact_ref) {
            return Err("page_capture.replay_rejected");
        }
        let stored = inner
            .captures
            .get(artifact_ref)
            .ok_or("page_capture.reference_rejected")?;
        if stored.person_id != person_id
            || stored.workspace_id != workspace_id
            || stored.public.generation != generation
        {
            return Err("page_capture.scope_mismatch");
        }
        if now_unix_ms > stored.public.expires_at_unix_ms {
            return Err("page_capture.expired");
        }
        if stored.public.content_digest != expected_digest {
            return Err("page_capture.integrity_failed");
        }
        let bytes = fs::read(&stored.path).map_err(|_| "page_capture.reference_rejected")?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected_digest {
            return Err("page_capture.integrity_failed");
        }
        let path = stored.path.clone();
        inner.consumed.insert(artifact_ref.to_owned(), now_unix_ms);
        Ok(path)
    }
}

fn cleanup_expired(inner: &mut PageCaptureInner, now_unix_ms: u64) {
    let expired: Vec<String> = inner
        .captures
        .iter()
        .filter(|(_, stored)| now_unix_ms > stored.public.expires_at_unix_ms)
        .map(|(artifact_ref, _)| artifact_ref.clone())
        .collect();
    for artifact_ref in expired {
        let _ = remove_capture(inner, &artifact_ref);
    }
}

fn evict_oldest(inner: &mut PageCaptureInner) -> Result<(), ()> {
    let oldest = inner
        .captures
        .iter()
        .min_by(|(left_ref, left), (right_ref, right)| {
            left.public
                .captured_at_unix_ms
                .cmp(&right.public.captured_at_unix_ms)
                .then_with(|| left_ref.cmp(right_ref))
        })
        .map(|(artifact_ref, _)| artifact_ref.clone());
    if let Some(artifact_ref) = oldest {
        remove_capture(inner, &artifact_ref)?;
    }
    Ok(())
}

fn remove_capture(inner: &mut PageCaptureInner, artifact_ref: &str) -> Result<(), ()> {
    let Some(path) = inner
        .captures
        .get(artifact_ref)
        .map(|stored| stored.path.clone())
    else {
        return Ok(());
    };
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(()),
    }
    inner.captures.remove(artifact_ref);
    inner.consumed.remove(artifact_ref);
    Ok(())
}

fn clear_storage(root: &Path) -> Result<(), &'static str> {
    let entries = fs::read_dir(root).map_err(|_| "page_capture.storage_unavailable")?;
    for entry in entries {
        let path = entry
            .map_err(|_| "page_capture.storage_unavailable")?
            .path();
        if path.is_dir() {
            fs::remove_dir_all(path).map_err(|_| "page_capture.storage_unavailable")?;
        } else {
            fs::remove_file(path).map_err(|_| "page_capture.storage_unavailable")?;
        }
    }
    Ok(())
}

fn validate_fence(person_id: &str, generation: u64) -> Result<(), &'static str> {
    if generation == 0
        || person_id.len() != 64
        || !person_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("page_capture.request_invalid");
    }
    Ok(())
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && bytes.windows(4).any(|window| window == b"IHDR")
        && bytes.windows(4).any(|window| window == b"IDAT")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(byte: char) -> String {
        std::iter::repeat_n(byte, 64).collect()
    }

    fn png(marker: u8) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\nIHDR".to_vec();
        bytes.extend(std::iter::repeat_n(marker, 48));
        bytes.extend_from_slice(b"IDAT");
        bytes
    }

    #[test]
    fn real_pixel_payload_changes_with_the_current_view() {
        let root = std::env::temp_dir().join(format!("yichen-capture-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = DesktopPageCaptureState::new(root.clone()).expect("capture state");
        let owner = person('a');
        let first_path = state
            .pending_path(&owner, 7, &"1".repeat(32))
            .expect("path");
        fs::write(&first_path, png(1)).expect("first pixels");
        let first = state
            .commit(&owner, "workspace-a", "home", 7, &first_path, 10)
            .expect("first artifact");
        let second_path = state
            .pending_path(&owner, 7, &"2".repeat(32))
            .expect("path");
        fs::write(&second_path, png(2)).expect("second pixels");
        let second = state
            .commit(&owner, "workspace-a", "settings", 7, &second_path, 11)
            .expect("second artifact");
        assert!(first.size_bytes > 0);
        assert_ne!(first.content_digest, second.content_digest);
        assert_ne!(first.captured_view_id, second.captured_view_id);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn materialization_rejects_scope_expiry_integrity_and_replay() {
        let root =
            std::env::temp_dir().join(format!("yichen-capture-fence-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = DesktopPageCaptureState::new(root.clone()).expect("capture state");
        let owner = person('a');
        let path = state
            .pending_path(&owner, 3, &"3".repeat(32))
            .expect("path");
        fs::write(&path, png(9)).expect("pixels");
        let artifact = state
            .commit(&owner, "workspace-a", "home", 3, &path, 100)
            .expect("artifact");
        assert_eq!(
            state.consume(
                &artifact.artifact_ref,
                &artifact.content_digest,
                &person('b'),
                "workspace-a",
                3,
                101
            ),
            Err("page_capture.scope_mismatch")
        );
        assert_eq!(
            state.consume(
                &artifact.artifact_ref,
                &"0".repeat(64),
                &owner,
                "workspace-a",
                3,
                101
            ),
            Err("page_capture.integrity_failed")
        );
        assert!(
            state
                .consume(
                    &artifact.artifact_ref,
                    &artifact.content_digest,
                    &owner,
                    "workspace-a",
                    3,
                    101
                )
                .is_ok()
        );
        assert_eq!(
            state.consume(
                &artifact.artifact_ref,
                &artifact.content_digest,
                &owner,
                "workspace-a",
                3,
                102
            ),
            Err("page_capture.replay_rejected")
        );

        let expired_path = state
            .pending_path(&owner, 3, &"4".repeat(32))
            .expect("path");
        fs::write(&expired_path, png(8)).expect("pixels");
        let expired = state
            .commit(&owner, "workspace-a", "home", 3, &expired_path, 100)
            .expect("artifact");
        assert_eq!(
            state.consume(
                &expired.artifact_ref,
                &expired.content_digest,
                &owner,
                "workspace-a",
                3,
                100 + CAPTURE_TTL_MS + 1
            ),
            Err("page_capture.expired")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn public_artifact_never_serializes_a_host_path_or_owner() {
        let public = PageCaptureArtifact {
            artifact_ref: "page-capture-ref".to_owned(),
            captured_view_id: "home".to_owned(),
            captured_at_unix_ms: 1,
            expires_at_unix_ms: 2,
            mime_type: "image/png",
            size_bytes: 40,
            content_digest: "0".repeat(64),
            generation: 1,
        };
        let value = serde_json::to_value(public).expect("serialize");
        let text = value.to_string();
        assert!(!text.contains("path"));
        assert!(!text.contains("person"));
        assert!(!text.contains("workspace"));
    }

    #[test]
    fn startup_removes_unreplayable_files_from_previous_process() {
        let root =
            std::env::temp_dir().join(format!("yichen-capture-startup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let orphan = root.join("orphan").join("7").join("pending-deadbeef.png");
        fs::create_dir_all(orphan.parent().expect("orphan parent")).expect("directory");
        fs::write(&orphan, png(3)).expect("orphan pixels");
        let _state = DesktopPageCaptureState::new(root.clone()).expect("capture state");
        assert!(!orphan.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cache_evicts_the_oldest_capture_at_ten_and_cleans_expired_files() {
        let root = std::env::temp_dir().join(format!("yichen-capture-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = DesktopPageCaptureState::new(root.clone()).expect("capture state");
        let owner = person('a');
        let mut artifacts = Vec::new();
        for index in 0..MAX_RETAINED_CAPTURES {
            let nonce = format!("{:032x}", index + 1);
            let path = state.pending_path(&owner, 3, &nonce).expect("pending path");
            fs::write(&path, png(index as u8)).expect("pixels");
            artifacts.push(
                state
                    .commit(&owner, "workspace-a", "home", 3, &path, 100 + index as u64)
                    .expect("live artifact"),
            );
        }
        let eleventh_nonce = format!("{:032x}", MAX_RETAINED_CAPTURES + 1);
        let eleventh_path = state
            .pending_path(&owner, 3, &eleventh_nonce)
            .expect("pending path");
        fs::write(&eleventh_path, png(99)).expect("pixels");
        let eleventh = state
            .commit(
                &owner,
                "workspace-a",
                "home",
                3,
                &eleventh_path,
                100 + MAX_RETAINED_CAPTURES as u64,
            )
            .expect("eleventh capture evicts the oldest lease");
        assert!(eleventh_path.exists());
        assert_eq!(
            state.consume(
                &artifacts[0].artifact_ref,
                &artifacts[0].content_digest,
                &owner,
                "workspace-a",
                3,
                100 + MAX_RETAINED_CAPTURES as u64,
            ),
            Err("page_capture.reference_rejected")
        );

        let after_expiry_nonce = format!("{:032x}", MAX_RETAINED_CAPTURES + 2);
        let after_expiry_path = state
            .pending_path(&owner, 3, &after_expiry_nonce)
            .expect("pending path");
        fs::write(&after_expiry_path, png(100)).expect("pixels");
        let cleanup_time = eleventh.expires_at_unix_ms + 1;
        state
            .commit(
                &owner,
                "workspace-a",
                "home",
                3,
                &after_expiry_path,
                cleanup_time,
            )
            .expect("expired lease is cleaned before accepting capture");
        assert!(!eleventh_path.exists());
        assert_eq!(eleventh.captured_at_unix_ms, 110);
        let _ = fs::remove_dir_all(root);
    }
}
