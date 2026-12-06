use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};

const LIMIT: usize = 512 * 1024;
const INVALID: &str = "conversation.framework.engineering_backup_request_invalid";
const UNKNOWN: &str = "conversation.framework.engineering_backup_export_unknown";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveBackup {
    project_id: String,
    conversation_id: String,
    backup_ref: String,
    bytes_base64: String,
    sha256: String,
    protected_roots: Vec<PathBuf>,
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_request(value: Value) -> Result<(SaveBackup, Vec<u8>), &'static str> {
    let request: SaveBackup = serde_json::from_value(value).map_err(|_| INVALID)?;
    if !hex(&request.project_id, 32)
        || !hex(&request.conversation_id, 32)
        || !hex(&request.backup_ref, 64)
        || !hex(&request.sha256, 64)
        || request.bytes_base64.len() > LIMIT.div_ceil(3) * 4
        || request.protected_roots.is_empty()
        || request.protected_roots.len() > 16
        || request
            .protected_roots
            .iter()
            .any(|path| !path.is_absolute() || path.to_str().is_none_or(|text| text.len() > 4096))
    {
        return Err(INVALID);
    }
    let bytes = STANDARD
        .decode(&request.bytes_base64)
        .map_err(|_| INVALID)?;
    if bytes.len() > LIMIT || format!("{:x}", Sha256::digest(&bytes)) != request.sha256 {
        return Err(INVALID);
    }
    Ok((request, bytes))
}

pub(super) fn save(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    payload: Value,
) -> Result<Value, &'static str> {
    let (request, bytes) = read_request(payload)?;
    let selected = app
        .dialog()
        .file()
        .set_title("导出原文件备份（仅新建副本）")
        .set_file_name(format!("backup-{}.txt", &request.backup_ref[..12]))
        .blocking_save_file();
    let Some(selected) = selected else {
        return Ok(json!({"status": "cancelled"}));
    };
    let target = selected.into_path().map_err(|_| INVALID)?;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    publish(&target, &bytes, &request.protected_roots)
}

#[cfg(windows)]
fn publish(path: &Path, bytes: &[u8], protected_roots: &[PathBuf]) -> Result<Value, &'static str> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use yichen_file_native::{NativeDirectory, NativeError, validate_new_name};

    let invalid = || Ok(json!({"status": "rejected"}));
    let Some(parent_path) = path.parent() else {
        return invalid();
    };
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return invalid();
    };
    if !path.is_absolute()
        || validate_new_name(name).is_err()
        || name.contains('~')
        || bytes.len() > LIMIT
        || path.symlink_metadata().is_ok()
    {
        return invalid();
    }
    let Ok(parent) = NativeDirectory::open_trusted(parent_path) else {
        return invalid();
    };
    let Ok(canonical_parent) = parent_path.canonicalize() else {
        return invalid();
    };
    let dos_prefix = |value: &OsStr| -> bool {
        let words: Vec<u16> = value.encode_wide().take(8).collect();
        words.starts_with(&[92, 92, 63, 92]) && words.get(5) == Some(&58)
    };
    if !dos_prefix(canonical_parent.as_os_str()) {
        return invalid();
    }
    let canonical_target = canonical_parent.join(name);
    let folded = |value: &Path| value.to_string_lossy().replace('/', "\\").to_lowercase();
    let target = folded(&canonical_target);
    if protected_roots.iter().any(|root| {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let root = folded(&root);
        let dos = |value: String| value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned();
        let root = dos(root);
        let target = dos(target.clone());
        target == root || target.starts_with(&format!("{}\\", root.trim_end_matches('\\')))
    }) {
        return invalid();
    }
    let temporary = format!(".yichen-backup-export-{}.tmp", crate::ipc::random_hex(16)?);
    let mut staged = match parent.create_file(&temporary) {
        Ok(staged) => staged,
        Err(NativeError::EffectUncertain) => return Err(UNKNOWN),
        Err(_) => return invalid(),
    };
    if staged.write_range(0, bytes).is_err() {
        let snapshot = staged.snapshot().map_err(|_| UNKNOWN)?;
        drop(staged);
        parent
            .remove_owned_child(OsStr::new(&temporary), snapshot)
            .map_err(|_| UNKNOWN)?;
        return invalid();
    }
    match staged.rename_to(&parent, name) {
        Ok(_) => Ok(json!({"status": "saved", "display_name": name, "size_bytes": bytes.len()})),
        Err(NativeError::Conflict) => {
            let snapshot = staged.snapshot().map_err(|_| UNKNOWN)?;
            drop(staged);
            parent
                .remove_owned_child(OsStr::new(&temporary), snapshot)
                .map_err(|_| UNKNOWN)?;
            invalid()
        }
        Err(_) => Err(UNKNOWN),
    }
}

#[cfg(not(windows))]
fn publish(
    _path: &Path,
    _bytes: &[u8],
    _protected_roots: &[PathBuf],
) -> Result<Value, &'static str> {
    Ok(json!({"status": "rejected"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_rejects_raw_destination_and_digest_mismatch() {
        let roots = if cfg!(windows) {
            "C:/protected"
        } else {
            "/protected"
        };
        let body = json!({"project_id": "a".repeat(32), "conversation_id": "b".repeat(32),
            "backup_ref": "c".repeat(64), "bytes_base64": "aGk=", "sha256": format!("{:x}", Sha256::digest(b"hi")),
            "protected_roots": [roots]});
        assert!(read_request(body.clone()).is_ok());
        let mut invalid = body.clone();
        invalid["path"] = json!(roots);
        assert!(read_request(invalid).is_err());
        let mut invalid = body;
        invalid["bytes_base64"] = json!("d3Jvbmc=");
        assert!(read_request(invalid).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn publication_preserves_existing_file_and_protected_roots() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap()
            .join(".tmp")
            .join(format!(
                "engineering-backup-native-{}",
                crate::ipc::random_hex(10).unwrap()
            ));
        std::fs::create_dir_all(&root).unwrap();
        let protected = root.join("protected");
        std::fs::create_dir(&protected).unwrap();
        let target = root.join("copy.txt");
        let protected_roots = [protected.clone()];
        assert_eq!(
            publish(&target, b"exact original bytes", &protected_roots).unwrap()["status"],
            "saved"
        );
        assert_eq!(
            publish(&target, b"must not overwrite", &protected_roots).unwrap()["status"],
            "rejected"
        );
        assert_eq!(std::fs::read(target).unwrap(), b"exact original bytes");
        assert_eq!(
            publish(
                &protected.join("refused.txt"),
                b"never written",
                &protected_roots
            )
            .unwrap()["status"],
            "rejected"
        );
        assert!(!protected.join("refused.txt").exists());
    }
}
