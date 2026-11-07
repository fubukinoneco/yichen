use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

fn owner(member: char, device: &str) -> NetworkComponentInstanceOwner {
    NetworkComponentInstanceOwner {
        workspace_id: "sharing-workspace-1".to_owned(),
        person_id: "b".repeat(64),
        device_id: device.to_owned(),
        member_id: Some(member.to_string().repeat(32)),
        client_session_id: "c".repeat(32),
        component_id: "yichen.reader".to_owned(),
    }
}

fn fixture() -> (PathBuf, String) {
    let root = std::env::temp_dir().join(format!(
        "yichen-member-data-scope-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    let host = "a".repeat(64);
    fs::create_dir_all(root.join(&host)).unwrap();
    (root, host)
}

fn legacy_component_path(root: &Path, host: &str, owner: &NetworkComponentInstanceOwner) -> PathBuf {
    root.join(host)
        .join(MEMBER_PROJECTION_DIRECTORY)
        .join(hex::encode(owner.workspace_id.as_bytes()))
        .join(hex::encode(owner.member_id.as_deref().unwrap().as_bytes()))
        .join(&owner.component_id)
}

#[test]
fn compact_storage_keys_keep_the_full_digest_and_isolate_case_and_tuple_boundaries() {
    let host = "a".repeat(64);
    let member = "d".repeat(32);
    let make = |workspace: &str, component: &str| {
        MemberComponentDataScope::from_native_owner(&host, workspace, &member, component).unwrap()
    };
    let first = make("a", "dyichen.reader");
    let second = make("ad", "yichen.reader");
    assert_eq!(
        format!("{}{}{}", first.workspace_id, first.member_id, first.component_id),
        format!("{}{}{}", second.workspace_id, second.member_id, second.component_id)
    );
    assert_ne!(first.storage_key(), second.storage_key());
    assert_ne!(
        make("workspaceA", "yichen.reader").storage_key(),
        make("workspacea", "yichen.reader").storage_key()
    );
    let key = first.storage_key();
    assert_eq!(key.len(), 52);
    assert!(key.bytes().all(|byte| byte.is_ascii_lowercase() || matches!(byte, b'2'..=b'7')));
    let bytes = BASE32_NOPAD.decode(key.to_ascii_uppercase().as_bytes()).unwrap();
    assert_eq!(bytes.len(), 32);
    assert_eq!(BASE32_NOPAD.encode(&bytes).to_ascii_lowercase(), key);
    for changed in [
        MemberComponentDataScope::from_native_owner(&"b".repeat(64), "a", &member, "dyichen.reader").unwrap(),
        MemberComponentDataScope::from_native_owner(&host, "a", &"e".repeat(32), "dyichen.reader").unwrap(),
        make("a", "yichen.reader"),
    ] {
        assert_ne!(key, changed.storage_key());
    }
}

#[test]
fn compact_roots_are_bounded_and_do_not_place_workspace_path_characters_on_disk() {
    let (root, host) = fixture();
    let workspace = "../C:\\x:".repeat(16);
    assert_eq!(workspace.len(), 128);
    let scope = MemberComponentDataScope::from_native_owner(
        &host, &workspace, &"d".repeat(32), "yichen.reader",
    ).unwrap();
    let user_data = scope.user_data_root(&root, true).unwrap().unwrap();
    let host_root = root.canonicalize().unwrap().join(&host);
    let relative = user_data.strip_prefix(&host_root).unwrap();
    assert_eq!(relative.components().count(), 3);
    assert_eq!(relative.to_string_lossy().encode_utf16().count(), 65);
    assert_eq!(user_data.parent().unwrap().file_name().unwrap(), scope.storage_key().as_str());
    let lower_workspace = MemberComponentDataScope::from_native_owner(
        &host, &workspace.to_ascii_lowercase(), &"d".repeat(32), "yichen.reader",
    ).unwrap().user_data_root(&root, true).unwrap().unwrap();
    assert_ne!(user_data.to_string_lossy().to_ascii_lowercase(), lower_workspace.to_string_lossy().to_ascii_lowercase());
    fs::write(user_data.join("scope-marker"), b"first scope").unwrap();
    assert!(!lower_workspace.join("scope-marker").exists());
    let annotation = MemberAnnotationScope::new(scope, MemberAnnotationObject::ReaderDocumentSha256 {
        sha256: "1".repeat(64),
    }).unwrap().snapshot_path(&root, true).unwrap().unwrap();
    assert_eq!(annotation.strip_prefix(&host_root).unwrap().to_string_lossy().encode_utf16().count(), 127);
    assert_eq!(annotation.file_name().unwrap(), format!("{}.json", "1".repeat(64)).as_str());
    assert!(!root.join(&host).join(MEMBER_PROJECTION_DIRECTORY).exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn maximal_workspace_uses_compact_storage_even_when_the_legacy_container_exists() {
    let (root, host) = fixture();
    fs::create_dir(root.join(&host).join(MEMBER_PROJECTION_DIRECTORY)).unwrap();
    let scope = MemberComponentDataScope::from_native_owner(
        &host, &"w".repeat(128), &"d".repeat(32), "yichen.reader",
    ).unwrap();
    let path = scope.user_data_root(&root, true).unwrap().unwrap();
    assert_eq!(path.parent().unwrap().file_name().unwrap(), scope.storage_key().as_str());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_roots_are_reused_but_two_existing_layouts_fail_closed() {
    let (root, host) = fixture();
    let actor = owner('d', "device-1");
    let scope = MemberComponentDataScope::from_network_owner(&host, &actor).unwrap();
    let legacy = legacy_component_path(&root, &host, &actor);
    fs::create_dir_all(legacy.join("user-data")).unwrap();
    fs::write(legacy.join("user-data/book.json"), b"legacy data").unwrap();
    assert_eq!(scope.component_root(&root, true).unwrap(), Some(legacy.canonicalize().unwrap()));
    let annotation = MemberAnnotationScope::new(scope.clone(), MemberAnnotationObject::ReaderDocumentSha256 {
        sha256: "1".repeat(64),
    }).unwrap();
    let old_annotation = annotation.snapshot_path(&root, true).unwrap().unwrap();
    assert!(old_annotation.ends_with(Path::new("annotations/reader-document-sha256").join(format!("{}.v1.json", "1".repeat(64)))));
    let compact = root.join(&host).join(COMPACT_MEMBER_PROJECTION_DIRECTORY).join(scope.storage_key());
    fs::create_dir_all(&compact).unwrap();
    fs::write(compact.join("sentinel"), b"compact data").unwrap();
    for create in [false, true] {
        assert_eq!(scope.user_data_root(&root, create), Err("component.member_data_layout_conflict"));
        assert_eq!(annotation.snapshot_path(&root, create), Err("component.member_data_layout_conflict"));
    }
    assert_eq!(fs::read(legacy.join("user-data/book.json")).unwrap(), b"legacy data");
    assert_eq!(fs::read(compact.join("sentinel")).unwrap(), b"compact data");
    assert!(!compact.join("user-data").exists());
    assert!(!compact.join("a").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unsafe_compact_container_is_not_replaced_or_treated_as_missing() {
    let (root, host) = fixture();
    let unsafe_path = root.join(&host).join(COMPACT_MEMBER_PROJECTION_DIRECTORY);
    fs::write(&unsafe_path, b"not a directory").unwrap();
    let scope = MemberComponentDataScope::from_network_owner(&host, &owner('d', "device-1")).unwrap();
    for create in [false, true] {
        assert_eq!(scope.component_root(&root, create), Err("component.member_data_path_unsafe"));
    }
    assert_eq!(fs::read(unsafe_path).unwrap(), b"not a directory");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn persistence_is_shared_by_member_not_by_person_device_or_session() {
    let first = owner('d', "device-1");
    let mut second = owner('d', "device-2");
    second.person_id = "e".repeat(64);
    second.client_session_id = "f".repeat(32);
    let host = "a".repeat(64);
    let first_scope = MemberComponentDataScope::from_network_owner(&host, &first).unwrap();
    let second_scope = MemberComponentDataScope::from_network_owner(&host, &second).unwrap();
    assert_eq!(first_scope, second_scope);
    assert_eq!(
        first_scope,
        MemberComponentDataScope::from_native_owner(
            &"a".repeat(64),
            &second.workspace_id,
            second.member_id.as_deref().unwrap(),
            &second.component_id,
        )
        .unwrap(),
    );
    assert_eq!(first_scope.member_id(), "d".repeat(32));
    let serialized = serde_json::to_value(first_scope).unwrap();
    assert_eq!(serialized["host_person_id"], host);
    assert_eq!(serialized["member_id"], "d".repeat(32));
    assert!(serialized.get("instance_id").is_none());
    assert!(serialized.get("person_id").is_none());
    assert!(serialized.get("device_id").is_none());
}

#[test]
fn member_workspace_and_document_keys_are_independent_and_not_the_personal_root() {
    let (root, host) = fixture();
    let first_owner = owner('d', "device-1");
    let first = MemberComponentDataScope::from_network_owner(&host, &first_owner).unwrap();
    let other =
        MemberComponentDataScope::from_network_owner(&host, &owner('e', "device-1")).unwrap();
    let mut next_workspace_owner = first_owner;
    next_workspace_owner.workspace_id = "sharing-workspace-2".to_owned();
    let next_workspace =
        MemberComponentDataScope::from_network_owner(&host, &next_workspace_owner).unwrap();
    assert!(first.user_data_root(&root, false).unwrap().is_none());
    let first_path = first.user_data_root(&root, true).unwrap().unwrap();
    assert_ne!(
        first_path,
        other.user_data_root(&root, true).unwrap().unwrap()
    );
    assert_ne!(
        first_path,
        next_workspace.user_data_root(&root, true).unwrap().unwrap()
    );
    assert!(!root.join(&host).join("component-user-data").exists());
    let document = |sha256: char| MemberAnnotationObject::ReaderDocumentSha256 {
        sha256: sha256.to_string().repeat(64),
    };
    let annotation = MemberAnnotationScope::new(first.clone(), document('1')).unwrap();
    let another_document = MemberAnnotationScope::new(first, document('2')).unwrap();
    assert_ne!(
        annotation.snapshot_path(&root, true).unwrap(),
        another_document.snapshot_path(&root, true).unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_host_and_untrusted_or_malformed_identifiers_do_not_create_data_roots() {
    let (root, host) = fixture();
    let mut personal = owner('d', "device-1");
    personal.member_id = None;
    assert!(MemberComponentDataScope::from_network_owner(&host, &personal).is_err());
    let mut forged = owner('d', "device-1");
    forged.member_id = Some("../owner".to_owned());
    assert!(MemberComponentDataScope::from_network_owner(&host, &forged).is_err());
    let scope =
        MemberComponentDataScope::from_network_owner(&"b".repeat(64), &owner('d', "device-1"))
            .unwrap();
    assert_eq!(
        scope.user_data_root(&root, true),
        Err("component.member_data_host_unavailable")
    );
    assert!(!root.join("b".repeat(64)).exists());
    fs::write(
        root.join(&host).join(MEMBER_PROJECTION_DIRECTORY),
        b"not a directory",
    )
    .unwrap();
    let scope =
        MemberComponentDataScope::from_network_owner(&host, &owner('d', "device-1")).unwrap();
    assert_eq!(
        scope.user_data_root(&root, true),
        Err("component.member_data_path_unsafe")
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn an_existing_projection_directory_link_cannot_escape_the_host_root() {
    let (root, host) = fixture();
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join(&host).join(MEMBER_PROJECTION_DIRECTORY))
        .unwrap();
    let scope =
        MemberComponentDataScope::from_network_owner(&host, &owner('d', "device-1")).unwrap();
    assert_eq!(
        scope.user_data_root(&root, true),
        Err("component.member_data_path_unsafe")
    );
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
}
