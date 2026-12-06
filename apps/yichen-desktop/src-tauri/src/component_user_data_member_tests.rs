use super::*;
use yichen_components::NetworkComponentInstanceOwner;

fn fixture() -> (PathBuf, DesktopComponentUserDataState, String) {
    let root = std::env::temp_dir().join(format!(
        "yichen-member-component-user-data-{}-{}",
        std::process::id(),
        NEXT_WRITE_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let host = "a".repeat(64);
    fs::create_dir_all(root.join(&host)).unwrap();
    let state = DesktopComponentUserDataState::new(root.clone()).unwrap();
    (root, state, host)
}

fn scope(host: &str, member: char, device: &str, workspace: &str) -> MemberComponentDataScope {
    MemberComponentDataScope::from_network_owner(
        host,
        &NetworkComponentInstanceOwner {
            workspace_id: workspace.to_owned(),
            person_id: "b".repeat(64),
            device_id: device.to_owned(),
            member_id: Some(member.to_string().repeat(32)),
            client_session_id: "c".repeat(32),
            component_id: "yichen.entry_wordbook".to_owned(),
        },
    )
    .unwrap()
}

#[test]
fn existing_v1_member_files_are_read_and_written_in_place_after_reopening() {
    let (root, state, host) = fixture();
    let member = scope(&host, 'd', "device-1", "workspace-1");
    let legacy = root.join(&host).join("component-member-projections-v1")
        .join(hex::encode(b"workspace-1"))
        .join(hex::encode("d".repeat(32).as_bytes()))
        .join("yichen.entry_wordbook").join("user-data");
    fs::create_dir_all(&legacy).unwrap();
    let target = legacy.join("book.json");
    fs::write(&target, b"legacy book").unwrap();
    assert_eq!(state.read_member(&member, "book.json").unwrap().bytes.as_deref(), Some(b"legacy book".as_slice()));
    state.atomic_replace_member(&member, "book.json", b"updated legacy book").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"updated legacy book");
    drop(state);
    let reopened = DesktopComponentUserDataState::new(root.clone()).unwrap();
    assert_eq!(reopened.read_member(&member, "book.json").unwrap().bytes.as_deref(), Some(b"updated legacy book".as_slice()));
    assert_eq!(reopened.list_member(&member, "").unwrap().entries[0].name, "book.json");
    reopened.delete_member(&member, "book.json").unwrap();
    assert!(!target.exists());
    assert!(!root.join(&host).join("m2").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn members_share_saved_knowledge_books_across_devices_without_reading_the_host_or_other_members() {
    let (root, state, host) = fixture();
    let path = "books/book-1/entries/entry-1.json";
    let component = "yichen.entry_wordbook";
    state
        .atomic_replace(&host, component, path, b"host private book")
        .unwrap();
    let first = scope(&host, 'd', "device-1", "workspace-1");
    let second_device = scope(&host, 'd', "device-2", "workspace-1");
    let other_member = scope(&host, 'e', "device-1", "workspace-1");
    let other_workspace = scope(&host, 'd', "device-1", "workspace-2");
    assert!(state.read_member(&first, path).unwrap().bytes.is_none());
    state
        .atomic_replace_member(&first, path, b"member first commit")
        .unwrap();
    assert_eq!(
        state
            .read_member(&second_device, path)
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"member first commit".as_slice())
    );
    assert!(
        state
            .read_member(&other_member, path)
            .unwrap()
            .bytes
            .is_none()
    );
    assert!(
        state
            .read_member(&other_workspace, path)
            .unwrap()
            .bytes
            .is_none()
    );
    state
        .atomic_replace_member(&second_device, path, b"member second commit")
        .unwrap();
    assert_eq!(
        state.read_member(&first, path).unwrap().bytes.as_deref(),
        Some(b"member second commit".as_slice())
    );
    assert_eq!(
        state.read(&host, component, path).unwrap().bytes.as_deref(),
        Some(b"host private book".as_slice())
    );
    drop(state);
    let reopened = DesktopComponentUserDataState::new(root.clone()).unwrap();
    assert_eq!(
        reopened
            .read_member(&second_device, path)
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"member second commit".as_slice())
    );
    let selector = NativeMemberComponentProjectionSelector {
        workspace_id: "workspace-1".to_owned(),
        member_id: "d".repeat(32),
        object: None,
    };
    let owner_selection = native_member_scope(&host, component, Some(&selector))
        .unwrap()
        .unwrap();
    assert_eq!(owner_selection, first);
    assert!(
        native_member_scope(&host, component, None)
            .unwrap()
            .is_none()
    );
    reopened
        .atomic_replace_member(&owner_selection, path, b"owner managed commit")
        .unwrap();
    assert_eq!(
        reopened
            .read_member(&second_device, path)
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"owner managed commit".as_slice())
    );
    let list = reopened
        .list_member(&owner_selection, "books/book-1/entries")
        .unwrap();
    assert_eq!(list.entries.len(), 1);
    assert_eq!(list.entries[0].name, "entry-1.json");
    reopened
        .delete_member(&owner_selection, "books/book-1")
        .unwrap();
    assert!(reopened.read_member(&first, path).unwrap().bytes.is_none());
    assert_eq!(
        reopened
            .read(&host, component, path)
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"host private book".as_slice())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn member_writes_keep_existing_path_and_size_guards_and_report_contention_without_waiting() {
    let (root, state, host) = fixture();
    let member = scope(&host, 'd', "device-1", "workspace-1");
    for path in [
        "../host.json",
        "/host.json",
        "book\\entry.json",
        "CON.json",
        "",
    ] {
        assert!(
            state
                .atomic_replace_member(&member, path, b"forged")
                .is_err()
        );
    }
    assert_eq!(
        state.atomic_replace_member(&member, "large.json", &vec![0; MAX_FILE_BYTES + 1]),
        Err("component.user_data_file_too_large")
    );
    assert!(native_member_scope(&host, "yichen.entry_wordbook", Some(&NativeMemberComponentProjectionSelector {
        workspace_id: "workspace-1".to_owned(),
        member_id: "d".repeat(32),
        object: Some(crate::component_member_data_scope::MemberAnnotationObject::ReaderDocumentSha256 { sha256: "c".repeat(64) }),
    })).is_err());
    let guard = state.operation.lock().unwrap();
    assert_eq!(
        state.atomic_replace_member(&member, "book.json", b"busy"),
        Err("component.user_data_busy")
    );
    drop(guard);
    assert!(
        state
            .read_member(&member, "book.json")
            .unwrap()
            .bytes
            .is_none()
    );
    fs::remove_dir_all(root).unwrap();
}
