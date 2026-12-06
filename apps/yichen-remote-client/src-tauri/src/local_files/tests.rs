use serde_json::{Value, json};
use yichen_contracts::*;

use super::*;
use super::response::CONTENT_ID;

fn session() -> RemoteAuthenticatedSession {
    let result = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: "1".repeat(32), kind: RemoteAuthenticatedSessionKind::ServerMember,
        server_id: Some("2".repeat(32)), workspace_id: "3".repeat(32), person_id: "4".repeat(64),
        device_id: "5".repeat(32), member_id: Some("6".repeat(32)),
        granted_capabilities: vec![LOCAL_FILES_METADATA_CAPABILITY.into(), "workspace.read".into()],
        policy_generation: 1, created_at_unix_ms: 1, idle_expires_at_unix_ms: 60_000, expires_at_unix_ms: 60_000 };
    result.validate().unwrap();
    result
}

fn wrapper(operation: &str, data: Value) -> Value {
    serde_json::to_value(WorkspaceRemoteResourceResult { content_id: CONTENT_ID.into(), operation: operation.into(), data }).unwrap()
}

fn entry(kind: LocalFileEntryKind) -> LocalFileEntryView {
    LocalFileEntryView { entry_ref: "a".repeat(64), display_name: "Synthetic entry".into(), kind,
        revision: "b".repeat(64), byte_length: (kind == LocalFileEntryKind::File).then_some(20),
        allowed_actions: vec![ServerFileAction::List], mutation_actions: None, display_selector: None }
}

#[test]
fn thin_metadata_requests_are_fixed_readonly_and_require_original_opt_in_and_source_session() {
    let session = session();
    let reads = [
        LocalFilesRead::PublishedEntries { request: LocalFilePublishedEntriesRequest { after: Some("a:original".into()), page_size: 2 } },
        LocalFilesRead::DirectoryTargets { request: LocalFileDirectoryTargetsRequest { after: None, page_size: 2 } },
        LocalFilesRead::EnterPublishedEntry { request: LocalFileEnterPublishedEntryRequest {
            selector: LocalFilePublishedEntrySelector::Root { root_id: "synthetic-root".into(), security_generation: 1 } } },
        LocalFilesRead::List { request: LocalFileListRequest { directory_ref: "a".repeat(64), cursor: Some("b".repeat(64)), page_size: 2 } },
    ];
    for read in reads {
        let request = read.request(&session.workspace_id, &session, 10).unwrap();
        assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
        assert!(request.idempotency.is_none());
        assert_eq!(request.operation, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION);
        let resource: WorkspaceRemoteResourceRequest = serde_json::from_value(request.payload).unwrap();
        assert_eq!(resource.content_id, CONTENT_ID);
        assert_eq!(resource.operation, read.operation());
        assert_eq!(resource.effect, RemoteRequestEffect::ReadOnly);
        assert!(resource.idempotency_key.is_none());
        let mut no_opt_in = session.clone(); no_opt_in.granted_capabilities.retain(|cap| cap != LOCAL_FILES_METADATA_CAPABILITY);
        assert_eq!(read.request(&session.workspace_id, &no_opt_in, 10).err(), Some("remote.capability_forbidden"));
        assert_eq!(read.request(&"9".repeat(32), &session, 10).err(), Some("remote.request_context_changed"));
    }
    for input in [json!({"kind":"publish","request":{"directory_ref":"a".repeat(64)}}),
        json!({"kind":"list","request":{"directory_ref":"a".repeat(64),"cursor":null,"page_size":2},"path":"private-canary"}),
        json!({"kind":"list","request":{"directory_ref":"a".repeat(64),"cursor":null,"page_size":2,"session_id":"1".repeat(32)}}),
        json!({"kind":"enter_published_entry","request":{"selector":{"kind":"root","root_id":"I:\\private-canary","security_generation":1}}})] {
        match serde_json::from_value::<LocalFilesRead>(input) {
            Ok(read) => assert!(read.validate().is_err()),
            Err(_) => {}
        }
    }
    assert_eq!(LocalFilesRead::List { request: LocalFileListRequest { directory_ref: "a".repeat(64), cursor: None,
        page_size: LOCAL_FILE_REMOTE_PAGE_MAX + 1 } }.validate(), Err("local_files.limit_exceeded"));
}

#[test]
fn thin_metadata_pages_preserve_items_cursor_and_directory_binding_without_native_authority() {
    let read = LocalFilesRead::List { request: LocalFileListRequest { directory_ref: "a".repeat(64), cursor: None, page_size: 2 } };
    let page = LocalFileListPage { directory_ref: "a".repeat(64), revision: "b".repeat(64),
        entries: vec![entry(LocalFileEntryKind::File), entry(LocalFileEntryKind::Directory)], next_cursor: Some("c".repeat(64)),
        resolved_root: None };
    let original = wrapper(read.operation(), serde_json::to_value(&page).unwrap());
    let LocalFilesResult::List { page: actual } = read.result(original.clone()).unwrap() else { panic!("fixed list kind"); };
    assert_eq!(actual, page);
    let mut wrong = original.clone(); wrong["content_id"] = json!("server.forum");
    assert_eq!(read.result(wrong).err(), Some("remote.resource_response_binding_invalid"));
    let mut wrong = original.clone(); wrong["data"]["directory_ref"] = json!("9".repeat(64));
    assert_eq!(read.result(wrong).err(), Some("remote.resource_response_binding_invalid"));
    let mut wrong = original.clone(); wrong["data"]["entries"].as_array_mut().unwrap().push(serde_json::to_value(entry(LocalFileEntryKind::File)).unwrap());
    assert_eq!(read.result(wrong).err(), Some("remote.resource_response_binding_invalid"));
    let second = LocalFilesRead::List { request: LocalFileListRequest { directory_ref: "a".repeat(64), cursor: page.next_cursor,
        page_size: 2 } };
    assert_eq!(second.result(original).err(), Some("remote.resource_response_binding_invalid"));
    let enter = LocalFilesRead::EnterPublishedEntry { request: LocalFileEnterPublishedEntryRequest {
        selector: LocalFilePublishedEntrySelector::Root { root_id: "synthetic-root".into(), security_generation: 1 } } };
    assert!(enter.result(wrapper(enter.operation(), serde_json::to_value(entry(LocalFileEntryKind::Directory)).unwrap())).is_ok());
    assert_eq!(enter.result(wrapper(enter.operation(), serde_json::to_value(entry(LocalFileEntryKind::File)).unwrap())).err(),
        Some("remote.resource_response_binding_invalid"));
}

#[test]
fn thin_publication_catalog_keeps_unchecked_bookmarks_and_never_turns_them_into_file_authority() {
    let read = LocalFilesRead::PublishedEntries { request: LocalFilePublishedEntriesRequest { after: Some("a:original".into()), page_size: 1 } };
    let page = LocalFilePublishedEntriesPage { entries: vec![LocalFilePublishedEntry {
        selector: LocalFilePublishedEntrySelector::Directory { directory_anchor: format!("loc:{}:{:016x}", "a".repeat(64), 1) },
        display_name: "Synthetic published directory".into(), availability: LocalFileAvailability::Unchecked }], next_after: Some("a:next".into()) };
    assert!(read.result(wrapper(read.operation(), serde_json::to_value(&page).unwrap())).is_ok());
    let mut legacy = page.clone();
    legacy.entries[0].selector = LocalFilePublishedEntrySelector::Directory {
        directory_anchor: format!("dir:{}:{:016x}", "a".repeat(64), 1),
    };
    // Legacy syntax fails the DTO before page/context binding is considered.
    assert_eq!(read.result(wrapper(read.operation(), serde_json::to_value(legacy).unwrap())).err(),
        Some("remote.resource_response_invalid"));
    let mut wrong = page.clone(); wrong.entries[0].availability = LocalFileAvailability::Available;
    assert_eq!(read.result(wrapper(read.operation(), serde_json::to_value(wrong).unwrap())).err(), Some("remote.resource_response_binding_invalid"));
    let mut wrong = page; wrong.next_after = Some("a:original".into());
    assert_eq!(read.result(wrapper(read.operation(), serde_json::to_value(wrong).unwrap())).err(), Some("remote.resource_response_binding_invalid"));
}
