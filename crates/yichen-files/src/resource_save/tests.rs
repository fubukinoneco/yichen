use super::*;
use std::fs;
use std::path::PathBuf;

fn fixture() -> PathBuf {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).unwrap();
    let suffix = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let root = workspace
        .join(".validation")
        .join(format!("resource-save-{suffix}"));
    fs::create_dir_all(&root).unwrap();
    root
}

fn payload(bytes: &[u8]) -> SystemSaveFileRequest {
    SystemSaveFileRequest {
        suggested_name: "notes.txt".into(),
        format: "txt".into(),
        mime_type: "text/plain".into(),
        bytes: bytes.to_vec(),
    }
}

#[test]
fn resource_save_creates_real_files_is_idempotent_and_survives_restart() {
    let installation = fixture();
    let root = ResourceDataRoot::initialize(&installation).unwrap();
    let request = payload(b"first complete file");
    let first = root
        .save("person-a", "yichen.research_reader", &request)
        .unwrap();
    assert_eq!(
        fs::read(installation.join(&first.relative_path)).unwrap(),
        request.bytes
    );
    first.file.validate().unwrap();
    assert_eq!(
        root.save("person-a", "yichen.research_reader", &request)
            .unwrap(),
        first
    );
    drop(root);
    let root = ResourceDataRoot::initialize(&installation).unwrap();
    assert_eq!(
        root.save("person-a", "yichen.research_reader", &request)
            .unwrap(),
        first
    );
    let changed = root
        .save(
            "person-a",
            "yichen.research_reader",
            &payload(b"new version"),
        )
        .unwrap();
    assert_ne!(first.relative_path, changed.relative_path);
    assert_eq!(
        fs::read(installation.join(first.relative_path)).unwrap(),
        request.bytes
    );
    assert_eq!(
        fs::read(installation.join(changed.relative_path)).unwrap(),
        b"new version"
    );
}

#[test]
fn resource_save_keeps_actor_and_producer_separate_and_never_overwrites_external_edits() {
    let installation = fixture();
    let root = ResourceDataRoot::initialize(&installation).unwrap();
    let request = payload(b"generated");
    let original = root
        .save("person-a", "yichen.research_reader", &request)
        .unwrap();
    let actor = root
        .save("person-b", "yichen.research_reader", &request)
        .unwrap();
    let producer = root
        .save("person-a", "yichen.inspiration_generator", &request)
        .unwrap();
    assert_ne!(original.relative_path, actor.relative_path);
    assert_ne!(original.relative_path, producer.relative_path);
    fs::write(installation.join(&original.relative_path), b"user edited").unwrap();
    assert_eq!(
        root.save("person-a", "yichen.research_reader", &request),
        Err(ResourceSaveError::Conflict)
    );
    assert_eq!(
        fs::read(installation.join(original.relative_path)).unwrap(),
        b"user edited"
    );
    assert_eq!(
        fs::read(installation.join(actor.relative_path)).unwrap(),
        request.bytes
    );
}

#[test]
fn resource_save_refuses_paths_devices_oversize_and_invalid_root_without_fallback() {
    let installation = fixture();
    let root = ResourceDataRoot::initialize(&installation).unwrap();
    for scope in ["..", "CON", "a/b", "a\\b", "C:", "", "."] {
        assert_eq!(
            root.save(scope, "module", &payload(b"x")),
            Err(ResourceSaveError::Invalid)
        );
        assert_eq!(
            root.save("person-a", scope, &payload(b"x")),
            Err(ResourceSaveError::Invalid)
        );
    }
    let mut request = payload(b"x");
    request.suggested_name = "../outside.txt".into();
    assert_eq!(
        root.save("person-a", "module", &request),
        Err(ResourceSaveError::Invalid)
    );
    request = payload(&vec![0; yichen_contracts::SYSTEM_SAVE_FILE_MAX_BYTES + 1]);
    assert_eq!(
        root.save("person-a", "module", &request),
        Err(ResourceSaveError::Invalid)
    );
    let blocked = fixture();
    fs::write(blocked.join(RESOURCE_DATA_DIRECTORY), b"existing user file").unwrap();
    assert!(ResourceDataRoot::initialize(&blocked).is_err());
    assert_eq!(
        fs::read(blocked.join(RESOURCE_DATA_DIRECTORY)).unwrap(),
        b"existing user file"
    );
    assert!(!blocked.join("data").exists());
}

#[test]
fn resource_save_handles_empty_and_multichunk_payloads_and_rejects_hardlink_aliases() {
    let installation = fixture();
    let root = ResourceDataRoot::initialize(&installation).unwrap();
    for bytes in [Vec::new(), vec![123; 1_048_576 + 73]] {
        let receipt = root.save("person-a", "module", &payload(&bytes)).unwrap();
        assert_eq!(
            fs::read(installation.join(&receipt.relative_path)).unwrap(),
            bytes
        );
        assert_eq!(
            root.save("person-a", "module", &payload(&bytes)).unwrap(),
            receipt
        );
    }
    let request = payload(b"linked");
    let receipt = root.save("person-a", "module", &request).unwrap();
    fs::hard_link(
        installation.join(&receipt.relative_path),
        installation.join("user-alias.txt"),
    )
    .unwrap();
    assert!(root.save("person-a", "module", &request).is_err());
    assert_eq!(
        fs::read(installation.join("user-alias.txt")).unwrap(),
        request.bytes
    );
}
