//! Desktop actions on the exact original retained by the conversation owner.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const INVALID: &str = "conversation.framework.engineering_original_request_invalid";
const DENIED: &str = "conversation.framework.engineering_original_denied";
const UNAVAILABLE: &str = "conversation.framework.engineering_original_unavailable";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenTarget {
    project_id: String,
    conversation_id: String,
    output_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    project_root: PathBuf,
    relative_file: String,
    size_bytes: u32,
    sha256: String,
    expires_at_unix_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenDispatch {
    target: OpenTarget,
    admission_ref: String,
    original: Original,
}

struct OpenAdmission {
    epoch: String,
    target: OpenTarget,
    expires: Instant,
}

fn admissions() -> &'static Mutex<HashMap<String, OpenAdmission>> {
    static OPEN: OnceLock<Mutex<HashMap<String, OpenAdmission>>> = OnceLock::new();
    OPEN.get_or_init(Mutex::default)
}

pub(super) struct OpenAdmissionRef(String);

impl Drop for OpenAdmissionRef {
    fn drop(&mut self) {
        if let Ok(mut pending) = admissions().lock() {
            pending.remove(&self.0);
        }
    }
}

pub(super) fn admit_open(epoch: &str, target: OpenTarget) -> Result<(OpenAdmissionRef, Value), &'static str> {
    if ![&target.project_id, &target.conversation_id, &target.output_ref].into_iter().all(|id| {
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(INVALID);
    }
    let mut pending = admissions().lock().map_err(|_| UNAVAILABLE)?;
    let now = Instant::now();
    pending.retain(|_, admission| admission.expires > now);
    let reference = crate::ipc::random_hex(16)?;
    if pending.len() >= 16 || pending.contains_key(&reference) {
        return Err(UNAVAILABLE);
    }
    let mut payload = serde_json::to_value(&target).map_err(|_| INVALID)?;
    payload["admission_ref"] = json!(reference);
    pending.insert(reference.clone(), OpenAdmission {
        epoch: epoch.to_owned(), target, expires: now + Duration::from_secs(10),
    });
    Ok((OpenAdmissionRef(reference), payload))
}

fn consume_open(epoch: &str, reference: &str, target: &OpenTarget) -> Result<(), &'static str> {
    let mut pending = admissions().lock().map_err(|_| UNAVAILABLE)?;
    let admission = pending.get(reference).ok_or(DENIED)?;
    if admission.epoch != epoch || admission.target != *target || admission.expires <= Instant::now() {
        return Err(DENIED);
    }
    pending.remove(reference);
    Ok(())
}

fn receipt(dispatched: bool) -> Value {
    json!({"status": if dispatched { "dispatched" } else { "unavailable" }})
}

pub(super) fn reveal(
    payload: Value,
    current: impl FnOnce() -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    #[cfg(windows)]
    {
        use yichen_contracts::FileReferenceKind;
        use yichen_platform_windows::WindowsResourceLocationOpener;
        return qualified_reveal(payload, current, |path| {
            WindowsResourceLocationOpener::new().select_target(path, FileReferenceKind::File).is_ok()
        }).map(receipt);
    }
    #[cfg(not(windows))]
    {
        let _ = (payload, current);
        Ok(receipt(false))
    }
}

pub(super) fn open(
    app: &tauri::AppHandle,
    epoch: &str,
    payload: Value,
    current: impl FnOnce() -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    let request: OpenDispatch = serde_json::from_value(payload).map_err(|_| INVALID)?;
    consume_open(epoch, &request.admission_ref, &request.target)?;
    #[cfg(windows)]
    {
        let owner = crate::lifecycle::main_window(app).map_err(|_| UNAVAILABLE)?;
        return qualified_original(request.original, current, original_association, |path, class| {
            crate::conversation_desktop_targets::validate_shell_file_path(path).is_ok()
                && yichen_webview_native::open_conversation_file(&owner, path, class).is_ok()
        }).map(receipt);
    }
    #[cfg(not(windows))]
    {
        let _ = (app, request.original, current);
        Ok(receipt(false))
    }
}

#[cfg(windows)]
fn qualified_reveal(
    payload: Value,
    current: impl FnOnce() -> Result<(), &'static str>,
    select: impl FnOnce(&Path) -> bool,
) -> Result<bool, &'static str> {
    let Ok(original) = serde_json::from_value::<Original>(payload) else { return Ok(false); };
    qualified_original(original, current, |_, _| Some(()), |path, ()| select(path))
}

#[cfg(windows)]
fn qualified_original<T>(
    original: Original,
    current: impl FnOnce() -> Result<(), &'static str>,
    qualify: impl FnOnce(&Path, &[u8]) -> Option<T>,
    dispatch: impl FnOnce(&Path, T) -> bool,
) -> Result<bool, &'static str> {
    use sha2::{Digest, Sha256};
    use std::path::{Component, Prefix};
    use yichen_file_native::{NativeDirectory, validate_new_name};

    const ATTACHMENT_LIMIT: u32 = 10 * 1024 * 1024;
    const READ_BYTES: u32 = 1024 * 1024;
    let now = crate::ipc::unix_time_ms()?;
    let remaining = original.expires_at_unix_ms.saturating_sub(now);
    if !(1..=3000).contains(&remaining) { return Ok(false); }
    let deadline = Instant::now() + Duration::from_millis(remaining);
    if original.size_bytes > ATTACHMENT_LIMIT
        || original.sha256.len() != 64
        || !original.sha256.bytes().all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
        || !original.project_root.is_absolute()
        || !matches!(original.project_root.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || original.project_root.to_str().is_none_or(|path| path.len() > 4096)
        || original.relative_file.len() > 4096 {
        return Ok(false);
    }
    let Some(parts) = Path::new(&original.relative_file).components().map(|part| match part {
        Component::Normal(name) => name.to_str().filter(|name| validate_new_name(name).is_ok() && !name.contains('~')),
        _ => None,
    }).collect::<Option<Vec<_>>>() else { return Ok(false); };
    let Some((leaf, parents)) = parts.split_last() else { return Ok(false); };
    if parts.len() > 64 || parts.join("/") != original.relative_file { return Ok(false); }

    let Ok(mut directory) = NativeDirectory::open_trusted(&original.project_root) else { return Ok(false); };
    let mut path = original.project_root;
    for name in parents {
        let Ok(child) = directory.open_directory(name.as_ref()) else { return Ok(false); };
        path.push(name);
        directory = child;
    }
    let Ok(mut file) = directory.open_file(leaf.as_ref(), false) else { return Ok(false); };
    let Ok(snapshot) = file.snapshot() else { return Ok(false); };
    if snapshot.length != u64::from(original.size_bytes) { return Ok(false); }
    let mut bytes = Vec::with_capacity(original.size_bytes as usize);
    for offset in (0..original.size_bytes).step_by(READ_BYTES as usize) {
        let length = (original.size_bytes - offset).min(READ_BYTES);
        let Ok(part) = file.read_range(snapshot, u64::from(offset), length) else { return Ok(false); };
        bytes.extend(part);
    }
    if format!("{:x}", Sha256::digest(&bytes)) != original.sha256 { return Ok(false); }
    path.push(leaf);
    let Some(qualified) = qualify(&path, &bytes) else { return Ok(false); };
    current()?;
    if Instant::now() >= deadline || crate::ipc::unix_time_ms()? >= original.expires_at_unix_ms { return Ok(false); }
    // The original file and its ancestors stay held through the native dispatch.
    let dispatched = dispatch(&path, qualified);
    drop(file);
    Ok(dispatched)
}

#[cfg(windows)]
fn original_association(path: &Path, bytes: &[u8]) -> Option<&'static str> {
    use std::str;
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let text = || !bytes.contains(&0) && str::from_utf8(bytes).is_ok();
    let ooxml = |member| document_package(bytes, member, None);
    let open_document = |mime| document_package(bytes, "content.xml", Some(mime));
    Some(match extension.as_str() {
        "txt" if text() => ".txt",
        "md" if text() => ".md",
        "markdown" if text() => ".markdown",
        "csv" if text() => ".csv",
        "tsv" if text() => ".tsv",
        "pdf" if bytes.starts_with(b"%PDF-") => ".pdf",
        "docx" if ooxml("word/document.xml") => ".docx",
        "xlsx" if ooxml("xl/workbook.xml") => ".xlsx",
        "pptx" if ooxml("ppt/presentation.xml") => ".pptx",
        "odt" if open_document(b"application/vnd.oasis.opendocument.text") => ".odt",
        "ods" if open_document(b"application/vnd.oasis.opendocument.spreadsheet") => ".ods",
        "odp" if open_document(b"application/vnd.oasis.opendocument.presentation") => ".odp",
        "png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") => ".png",
        "jpg" if bytes.starts_with(b"\xff\xd8\xff") => ".jpg",
        "jpeg" if bytes.starts_with(b"\xff\xd8\xff") => ".jpeg",
        "gif" if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") => ".gif",
        "webp" if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => ".webp",
        "bmp" if bytes.starts_with(b"BM") => ".bmp",
        "tif" if is_tiff(bytes) => ".tif",
        "tiff" if is_tiff(bytes) => ".tiff",
        "ico" if bytes.starts_with(b"\0\0\x01\0") => ".ico",
        _ => return None,
    })
}

#[cfg(windows)]
fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*")
}

#[cfg(windows)]
fn document_package(bytes: &[u8], member: &str, mime: Option<&[u8]>) -> bool {
    use std::io::{Cursor, Read};
    if !bytes.starts_with(b"PK\x03\x04") {
        return false;
    }
    let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) else { return false; };
    if archive.len() > 4096 || !archive.file_names().any(|name| name == member)
        || archive.file_names().any(|name| {
            let name = name.to_ascii_lowercase();
            name.ends_with("/vbaproject.bin") || name.starts_with("basic/") || name.starts_with("scripts/")
        }) {
        return false;
    }
    let Some(mime) = mime else { return archive.file_names().any(|name| name == "[Content_Types].xml"); };
    let Ok(mut file) = archive.by_name("mimetype") else { return false; };
    let mut content = vec![0; mime.len()];
    file.size() == mime.len() as u64 && file.read_exact(&mut content).is_ok() && content == mime
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{Cursor, Write};

    #[test]
    fn selects_only_the_verified_original_and_never_runs_a_denied_action() {
        let root = std::env::temp_dir().join(format!("yc-original-{}", crate::ipc::random_hex(8).unwrap()));
        fs::create_dir(&root).unwrap();
        let parent = root.join("with spaces");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("result.txt");
        let media = b"verified bytes";
        fs::write(&path, media).unwrap();
        let payload = json!({"project_root":root, "relative_file":"with spaces/result.txt",
            "size_bytes":media.len(), "sha256":format!("{:x}", Sha256::digest(media)),
            "expires_at_unix_ms": crate::ipc::unix_time_ms().unwrap() + 3000});
        assert!(qualified_reveal(payload.clone(), || Ok(()), |selected| {
            assert_eq!(selected, path);
            true
        }).unwrap());
        assert_eq!(qualified_reveal(payload.clone(), || Err("scope changed"), |_| panic!("stale scope")), Err("scope changed"));
        let mut expired = payload.clone();
        expired["expires_at_unix_ms"] = json!(0);
        assert!(!qualified_reveal(expired, || Ok(()), |_| panic!("late callback")).unwrap());
        for relative in ["../result.txt", "with spaces/./result.txt", "with spaces/result.txt:ads", "C:/result.txt"] {
            let mut changed = payload.clone();
            changed["relative_file"] = json!(relative);
            assert!(!qualified_reveal(changed, || Ok(()), |_| panic!("unsafe location")).unwrap());
        }
        fs::write(&path, b"modified byte!").unwrap();
        assert!(!qualified_reveal(payload, || Ok(()), |_| panic!("content changed")).unwrap());
        fs::remove_file(path).unwrap();
        fs::remove_dir(parent).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn original_open_admission_binds_owner_conversation_and_original_once() {
        let target = OpenTarget {
            project_id: "1".repeat(32), conversation_id: "2".repeat(32), output_ref: "3".repeat(32),
        };
        let (admission, wire) = admit_open("current-epoch", target.clone()).unwrap();
        assert_eq!(wire["admission_ref"].as_str(), Some(admission.0.as_str()));
        let foreign = OpenTarget { conversation_id: "4".repeat(32), ..target.clone() };
        assert_eq!(consume_open("current-epoch", &admission.0, &foreign), Err(DENIED));
        assert_eq!(consume_open("old-epoch", &admission.0, &target), Err(DENIED));
        assert_eq!(consume_open("current-epoch", &admission.0, &target), Ok(()));
        assert_eq!(consume_open("current-epoch", &admission.0, &target), Err(DENIED));
        let (abandoned, _) = admit_open("current-epoch", target.clone()).unwrap();
        let nonce = abandoned.0.clone();
        drop(abandoned);
        assert_eq!(consume_open("current-epoch", &nonce, &target), Err(DENIED));
    }

    #[test]
    fn opens_verified_supported_originals_including_multichunk_files() {
        let root = std::env::temp_dir().join(format!("yc-open-{}", crate::ipc::random_hex(8).unwrap()));
        fs::create_dir(&root).unwrap();
        let path = root.join("oversized-old-limit.txt");
        let bytes = vec![b'a'; 1024 * 1024 + 7];
        fs::write(&path, &bytes).unwrap();
        let input = |path: &Path| Original {
            project_root: root.clone(), relative_file: path.file_name().unwrap().to_str().unwrap().to_owned(),
            size_bytes: bytes.len() as u32, sha256: format!("{:x}", Sha256::digest(&bytes)),
            expires_at_unix_ms: crate::ipc::unix_time_ms().unwrap() + 3000,
        };
        assert!(qualified_original(input(&path), || Ok(()), original_association, |selected, class| {
            assert_eq!(selected, path);
            assert_eq!(class, ".txt");
            assert!(fs::OpenOptions::new().write(true).open(selected).is_err());
            true
        }).unwrap());
        assert_eq!(qualified_original(input(&path), || Err("scope changed"), original_association,
            |_, _| panic!("stale original open")), Err("scope changed"));
        let script = root.join("not-a-document.ps1");
        fs::write(&script, &bytes).unwrap();
        assert!(!qualified_original(input(&script), || Ok(()), original_association,
            |_, _| panic!("unsupported association")).unwrap());
        fs::remove_file(path).unwrap();
        fs::remove_file(script).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn original_association_checks_the_actual_file_type_and_denies_active_extensions() {
        let docx = |extra: Option<&str>| {
            let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let names = [Some("[Content_Types].xml"), Some("word/document.xml"), extra];
            for member in names.into_iter().flatten() {
                archive.start_file(member, zip::write::SimpleFileOptions::default()).unwrap();
                archive.write_all(b"<content/>").unwrap();
            }
            archive.finish().unwrap().into_inner()
        };
        let regular = docx(None);
        assert_eq!(original_association(Path::new("report.DOCX"), &regular), Some(".docx"));
        assert_eq!(original_association(Path::new("report.xlsx"), &regular), None);
        assert_eq!(original_association(Path::new("report.docx"), &docx(Some("word/vbaProject.bin"))), None);
        assert_eq!(original_association(Path::new("photo.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some(".png"));
        for name in ["photo.png", "report.pdf", "report.docx", "report.txt", "report.txt.exe", "link.url",
                     "link.lnk", "script.svg", "report.html", "book.ycnote"] {
            assert_eq!(original_association(Path::new(name), b"MZ\0\x05"), None, "{name}");
        }
        assert_eq!(original_association(Path::new("report.html"), b"<!DOCTYPE html>"), None);
    }
}
