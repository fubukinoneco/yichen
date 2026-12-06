//! Reveal a verified original only on the authenticated conversation-owner callback.
use serde_json::{Value, json};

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
        }).map(|dispatched| json!({"status": if dispatched { "dispatched" } else { "unavailable" }}));
    }
    #[cfg(not(windows))]
    {
        let _ = (payload, current);
        Ok(json!({"status": "unavailable"}))
    }
}

#[cfg(windows)]
fn qualified_reveal(
    payload: Value,
    current: impl FnOnce() -> Result<(), &'static str>,
    select: impl FnOnce(&std::path::Path) -> bool,
) -> Result<bool, &'static str> {
    use serde::Deserialize;
    use sha2::{Digest, Sha256};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::time::{Duration, Instant};
    use yichen_file_native::{NativeDirectory, validate_new_name};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Original {
        project_root: PathBuf,
        relative_file: String,
        size_bytes: u32,
        sha256: String,
        expires_at_unix_ms: u64,
    }

    let Ok(original) = serde_json::from_value::<Original>(payload) else { return Ok(false); };
    let now = crate::ipc::unix_time_ms()?;
    let remaining = original.expires_at_unix_ms.saturating_sub(now);
    if !(1..=3000).contains(&remaining) { return Ok(false); }
    let deadline = Instant::now() + Duration::from_millis(remaining);
    if original.size_bytes > 512 * 1024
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
    let Ok(bytes) = file.read_range(snapshot, 0, original.size_bytes) else { return Ok(false); };
    if format!("{:x}", Sha256::digest(bytes)) != original.sha256 { return Ok(false); }
    current()?;
    if Instant::now() >= deadline || crate::ipc::unix_time_ms()? >= original.expires_at_unix_ms { return Ok(false); }
    path.push(leaf);
    // Ancestors and the original file stay held across the native selection call.
    let dispatched = select(&path);
    drop(file);
    Ok(dispatched)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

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
}
