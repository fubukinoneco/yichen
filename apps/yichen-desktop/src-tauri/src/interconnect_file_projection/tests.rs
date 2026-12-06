use super::*;
use yichen_contracts::{
    LOCAL_FILE_LIST_PAGE_MAX, ServerFileAction, WORKSPACE_PAGE_SCHEMA_VERSION,
    WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES,
};

#[test]
fn shortcut_lookup_is_readonly_original_receipt_metadata_not_a_new_save_or_live_view() {
    let resource = WorkspaceRemoteResourceRequest { workspace_id: "workspace".into(), content_id: CONTENT_ID.into(),
        operation: SHORTCUTS_LOOKUP.into(), effect: RemoteRequestEffect::ReadOnly, idempotency_key: None,
        arguments: serde_json::json!({ "view": { "view_ref": "a".repeat(64), "page_generation": 1 },
            "operation_id": "b".repeat(32), "directory_ref": "c".repeat(64), "expected_revision": "d".repeat(64),
            "display_name": "Original" }) };
    assert_eq!(resource_policy(&resource), Ok(("workspace.read", RemoteRequestEffect::ReadOnly)));
    let request = ReadRequest::parse(&resource).unwrap();
    assert!(matches!(&request.action, ReadAction::ShortcutLookup(_)));
    assert_eq!(request.check_result(&Value::Null), Ok(()), "absent receipt is unknown, not a new save");
    let mut write = resource.clone(); write.effect = RemoteRequestEffect::Mutation; write.idempotency_key = Some("b".repeat(32));
    assert!(ReadRequest::parse(&write).is_err());
    let mut leaked = list_page("file".into(), 1).entries.remove(0);
    leaked.display_selector = Some("native-owner-selector".into());
    assert!(check_remote_mutation_support(&leaked).is_err());
}

#[test]
fn metadata_format_opt_in_preserves_the_legacy_page_and_never_grants_workspace_read() {
    let mut page = empty_page();
    page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
        module_id: "server.forum".into(),
        display_name: "Forum".into(),
        kind: WorkspaceFixedModuleKind::Forum,
        availability: WorkspacePageAvailability::Available,
        service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
    });
    let legacy = capabilities(&["forum.read", "workspace.read"]);
    let supported = capabilities(&["forum.read", "workspace.read", METADATA_CAPABILITY]);
    assert!(!supports_metadata(&legacy));
    assert!(supports_metadata(&supported));
    assert!(!supports_metadata(&capabilities(&[METADATA_CAPABILITY])));

    append_declaration(&mut page, WorkspacePageAvailability::Available, true);
    assert!(
        !legacy_page_parses(&page),
        "the old typed enum rejects the new kind"
    );
    append_declaration(&mut page, WorkspacePageAvailability::Available, false);
    assert!(legacy_page_parses(&page));
    assert_eq!(page.fixed_modules.len(), 1);
    let mut granted = legacy.clone();
    negotiate_metadata(&page, &supported, &mut granted);
    assert_eq!(
        granted, legacy,
        "an absent declaration cannot install file support"
    );

    append_declaration(&mut page, WorkspacePageAvailability::Available, true);
    let mut not_requested = legacy.clone();
    negotiate_metadata(&page, &legacy, &mut not_requested);
    assert_eq!(not_requested, legacy);
    let mut no_workspace_permission = capabilities(&["forum.read"]);
    negotiate_metadata(&page, &supported, &mut no_workspace_permission);
    assert_eq!(no_workspace_permission, capabilities(&["forum.read"]));
    let mut unnegotiated_page = page.clone();
    filter_for_negotiated_session(&mut unnegotiated_page, &no_workspace_permission);
    assert!(legacy_page_parses(&unnegotiated_page));
    negotiate_metadata(&page, &supported, &mut granted);
    negotiate_metadata(&page, &supported, &mut granted);
    assert_eq!(
        granted, supported,
        "negotiation installs only the supported format once"
    );
    assert!(page.components.is_empty());
}

fn capabilities(values: &[&str]) -> Vec<String> {
    let mut result: Vec<String> = values.iter().map(|value| (*value).into()).collect();
    result.sort();
    result
}

// The pre-LocalFiles enum is intentionally frozen; the other page DTOs did not change.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyModuleKind {
    Profile,
    Workspaces,
    ResourceManager,
    JobCenter,
    LlmJobStatus,
    DownloadCenter,
    ComponentCatalog,
    AiFloating,
    Settings,
    Conversation,
    BeichenChat,
    Forum,
    Repository,
    Browser,
    PixelRoom,
    Planning,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyModule {
    module_id: String,
    display_name: String,
    kind: LegacyModuleKind,
    availability: WorkspacePageAvailability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_mode: Option<WorkspaceModuleServiceMode>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyPage {
    schema_version: u16,
    workspace_id: String,
    display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    public_description: Option<String>,
    kind: WorkspaceEntryKind,
    fixed_modules: Vec<LegacyModule>,
    components: Vec<yichen_contracts::WorkspaceComponentSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    channels: Vec<yichen_contracts::WorkspaceChannelDeclaration>,
    missing_components: Vec<yichen_contracts::WorkspaceMissingComponent>,
}

pub(super) fn legacy_page_parses(page: &WorkspacePageDeclaration) -> bool {
    let value = serde_json::to_value(page).unwrap();
    serde_json::from_value::<LegacyPage>(value.clone())
        .is_ok_and(|legacy| serde_json::to_value(legacy).unwrap() == value)
}

#[test]
fn file_failures_keep_permission_storage_and_bounded_read_recovery_distinct() {
    for code in [
        "local_files.denied",
        "local_files.not_found",
        "local_files.unavailable",
        "local_files.storage_unavailable",
        "local_files.stale_reference",
        "local_files.conflict",
        "local_files.invalid_request",
        "local_files.limit_exceeded",
        "local_files.storage_integrity",
        "local_files.intake_uncertain",
        "local_files.effect_uncertain",
    ] {
        let (category, retryability, _) = error_metadata(code).unwrap();
        assert!(category.permits(retryability));
        assert_ne!(
            retryability,
            Retryability::Automatic,
            "page limits/revocation/unknown effects must not auto-loop"
        );
    }
    assert_eq!(
        error_metadata("local_files.denied").unwrap().0,
        ErrorCategory::Authorization
    );
    assert_eq!(
        error_metadata("local_files.storage_integrity").unwrap().0,
        ErrorCategory::Integrity
    );
    assert_eq!(
        error_metadata("local_files.limit_exceeded").unwrap().1,
        Retryability::AfterCondition
    );
    assert!(
        error_metadata("remote.request_context_changed").is_none(),
        "global source failure keeps its original classification"
    );
}

#[test]
fn changed_source_fails_even_when_the_optional_file_facade_is_absent() {
    for installed in [false, true] {
        let mut checks = 0;
        assert_eq!(
            service_availability(
                || {
                    checks += 1;
                    if checks == 2 {
                        Err("remote.request_context_changed")
                    } else {
                        Ok(())
                    }
                },
                installed,
            ),
            Err("remote.request_context_changed")
        );
    }
    assert_eq!(
        service_availability(|| Err("identity.authentication_required"), true),
        Err("identity.authentication_required")
    );
}

#[test]
fn installed_service_does_not_claim_published_directories_or_object_authorization() {
    for (installed, expected) in [
        (true, WorkspacePageAvailability::Available),
        (false, WorkspacePageAvailability::Missing),
    ] {
        let availability = service_availability(|| Ok(()), installed).unwrap();
        assert_eq!(availability, expected);
        let mut page = empty_page();
        append_declaration(&mut page, availability, true);
        page.validate().unwrap();
        assert_eq!(
            page.fixed_modules[0].kind,
            WorkspaceFixedModuleKind::LocalFiles
        );
        assert_eq!(
            page.fixed_modules[0].service_mode,
            Some(WorkspaceModuleServiceMode::WorkspaceService)
        );
        assert_eq!(page.fixed_modules[0].availability, expected);
        assert!(page.components.is_empty());
        let declaration = serde_json::to_value(&page.fixed_modules[0]).unwrap();
        assert_eq!(declaration.as_object().unwrap().len(), 5);
        for private in ["entries", "directory_ref", "path", "grants", "file_rules"] {
            assert!(declaration.get(private).is_none());
        }
    }
}

#[test]
fn file_projection_never_displaces_other_modules_or_adds_component_quotas() {
    let mut page = empty_page();
    for index in 0..WORKSPACE_PAGE_MAX_FIXED_MODULES {
        page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
            module_id: format!("server.module{index}"),
            display_name: format!("Module {index}"),
            kind: WorkspaceFixedModuleKind::Forum,
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
    }
    let original = page.clone();
    append_declaration(&mut page, WorkspacePageAvailability::Blocked, true);
    assert_eq!(page, original);
    page.validate().unwrap();
}

#[test]
fn readonly_routes_reject_effects_paths_actors_and_oversized_pages_before_domain_creation() {
    for operation in [PUBLISHED_ENTRIES, DIRECTORY_TARGETS, LIST] {
        let valid = request(operation, 64);
        assert_eq!(required_capability(&valid), Ok("workspace.read"));
        assert_eq!(
            super::super::server_resource_policy(&valid),
            Ok(("workspace.read", RemoteRequestEffect::ReadOnly))
        );
        let excessive = request(operation, 65);
        assert_eq!(
            required_capability(&excessive),
            Err("local_files.limit_exceeded")
        );
        let mut mutation = valid.clone();
        mutation.effect = RemoteRequestEffect::Mutation;
        mutation.idempotency_key = Some("1".repeat(32));
        assert_eq!(
            required_capability(&mutation),
            Err("remote.resource_binding_invalid")
        );
        for private in ["path", "member_id", "actor_person_id", "connection_epoch"] {
            let mut forged = valid.clone();
            forged.arguments[private] = serde_json::json!("forged");
            assert_eq!(
                required_capability(&forged),
                Err("remote.resource_request_invalid")
            );
        }
    }
    for operation in [
        "local_files.publish_directory",
        "local_files.discover_roots",
        "local_files.enter_published_directory",
        "local_files.recycle_list",
        "local_files.recycle_restore",
        "local_files.recycle_restore_original",
        "local_files.recycle_purge",
        "local_files.recycle_purge_lookup",
        "local_files.recycle_purge_cancel",
    ] {
        let resource = request(operation, 1);
        resource.validate().unwrap();
        assert_eq!(
            required_capability(&resource),
            Err("remote.unsupported_operation")
        );
        assert_eq!(super::super::server_resource_policy(&resource), Err("remote.unsupported_operation"));
    }
    for operation in [
        "local_files_recycle_list",
        "local_files_recycle_restore",
        "local_files_recycle_restore_original",
        "local_files_recycle_purge",
        "local_files_recycle_purge_lookup",
        "local_files_recycle_purge_cancel",
    ] {
        let resource = request(operation, 1);
        assert!(resource.validate().is_err());
        assert_eq!(
            required_capability(&resource),
            Err("remote.resource_request_invalid")
        );
        assert_eq!(super::super::server_resource_policy(&resource), Err("remote.resource_request_invalid"));
    }
    let disguised_mutation = request("local_files.mutate", 1);
    assert_eq!(required_capability(&disguised_mutation), Err("remote.resource_binding_invalid"));
    assert_eq!(super::super::server_resource_policy(&disguised_mutation), Err("remote.resource_binding_invalid"));
    let mut wrong_ref = request(LIST, 1);
    wrong_ref.arguments["directory_ref"] = serde_json::json!("I:\\private");
    assert_eq!(
        required_capability(&wrong_ref),
        Err("remote.resource_request_invalid")
    );
}

#[test]
fn entry_selection_is_logical_only_and_does_not_accept_an_earlier_actor_ref_or_path() {
    for selector in [
        yichen_contracts::LocalFilePublishedEntrySelector::Root {
            root_id: "a".repeat(64),
            security_generation: 1,
        },
        yichen_contracts::LocalFilePublishedEntrySelector::Directory {
            directory_anchor: format!("loc:{}:0000000000000001", "b".repeat(64)),
        },
    ] {
        let mut resource = request(ENTER_PUBLISHED_ENTRY, 1);
        resource.arguments =
            serde_json::to_value(LocalFileEnterPublishedEntryRequest { selector }).unwrap();
        assert_eq!(required_capability(&resource), Ok("workspace.read"));
        resource.arguments["entry_ref"] = serde_json::json!("c".repeat(64));
        assert_eq!(
            required_capability(&resource),
            Err("remote.resource_request_invalid")
        );
    }
    for selector in [
        serde_json::json!({"kind":"root", "root_id":"a", "security_generation":0}),
        serde_json::json!({"kind":"directory", "directory_anchor":"I:\\private"}),
        serde_json::json!({"kind":"directory", "directory_anchor":format!("dir:{}:0000000000000001", "b".repeat(64))}),
        serde_json::json!({"kind":"directory", "directory_anchor":"b".repeat(64)}),
        serde_json::json!({"kind":"directory", "directory_anchor":format!("loc:{}:0000000000000000", "b".repeat(64))}),
        serde_json::json!({"kind":"directory", "directory_anchor":format!("loc:{}:0000000000000001", "b".repeat(64)), "path":"I:\\private"}),
    ] {
        let mut resource = request(ENTER_PUBLISHED_ENTRY, 1);
        resource.arguments = serde_json::json!({"selector":selector});
        assert_eq!(
            required_capability(&resource),
            Err("remote.resource_request_invalid")
        );
    }
}

#[test]
fn file_service_qualification_requires_the_exact_server_source_kind_and_available_service() {
    let mut page = empty_page();
    assert_eq!(
        require_service(&page, "workspace1", "workspace1"),
        Err("remote.resource_forbidden")
    );
    append_declaration(&mut page, WorkspacePageAvailability::Available, true);
    assert_eq!(require_service(&page, "workspace1", "workspace1"), Ok(()));
    assert_eq!(
        require_service(&page, "other", "workspace1"),
        Err("remote.resource_binding_invalid")
    );
    assert_eq!(
        require_service(&page, "workspace1", "other"),
        Err("remote.resource_binding_invalid")
    );
    page.kind = WorkspaceEntryKind::TrustedDevice;
    assert_eq!(
        require_service(&page, "workspace1", "workspace1"),
        Err("remote.resource_binding_invalid")
    );
    page.kind = WorkspaceEntryKind::Server;
    page.fixed_modules[0].kind = WorkspaceFixedModuleKind::Repository;
    assert_eq!(
        require_service(&page, "workspace1", "workspace1"),
        Err("remote.resource_forbidden")
    );
    page.fixed_modules[0].kind = WorkspaceFixedModuleKind::LocalFiles;
    page.fixed_modules[0].service_mode = Some(WorkspaceModuleServiceMode::LocalOnly);
    assert_eq!(
        require_service(&page, "workspace1", "workspace1"),
        Err("remote.resource_forbidden")
    );
    page.fixed_modules[0].service_mode = Some(WorkspaceModuleServiceMode::WorkspaceService);
    for unavailable in [
        WorkspacePageAvailability::Missing,
        WorkspacePageAvailability::Blocked,
    ] {
        page.fixed_modules[0].availability = unavailable;
        assert_eq!(
            require_service(&page, "workspace1", "workspace1"),
            Err("remote.resource_forbidden")
        );
    }
}

#[test]
fn readonly_results_remain_bound_to_requested_directory_operation_and_typed_page() {
    let resource = request(LIST, 1);
    let mut page = list_page("File".into(), 1);
    let result = |page: &LocalFileListPage| WorkspaceRemoteResourceResult {
        content_id: CONTENT_ID.into(),
        operation: LIST.into(),
        data: serde_json::to_value(page).unwrap(),
    };
    assert_eq!(check_result(&resource, &result(&page)), Ok(()));
    page.directory_ref = "d".repeat(64);
    assert_eq!(
        check_result(&resource, &result(&page)),
        Err("remote.resource_response_binding_invalid")
    );
    page.directory_ref = "a".repeat(64);
    page.entries.push(page.entries[0].clone());
    assert_eq!(
        check_result(&resource, &result(&page)),
        Err("remote.resource_response_binding_invalid")
    );
    page.entries.pop();
    page.next_cursor = Some("I:\\private".into());
    assert_eq!(
        check_result(&resource, &result(&page)),
        Err("remote.resource_response_invalid")
    );
    page.next_cursor = None;
    let mut foreign = result(&page);
    foreign.operation = DIRECTORY_TARGETS.into();
    assert_eq!(
        check_result(&resource, &foreign),
        Err("remote.resource_response_binding_invalid")
    );
    foreign = result(&page);
    foreign.data["host_path"] = serde_json::json!("I:\\private");
    assert_eq!(
        check_result(&resource, &foreign),
        Err("remote.resource_response_invalid")
    );
}

#[test]
fn longest_legal_unicode_and_worst_json_escape_list_pages_fit_the_existing_wire_budget() {
    let unicode_name = "\u{0800}".repeat(255);
    yichen_file_native::validate_new_name(&unicode_name).unwrap();
    assert_eq!(unicode_name.encode_utf16().count(), 255);
    let oversized = list_page(unicode_name.clone(), usize::from(LOCAL_FILE_LIST_PAGE_MAX));
    assert!(
        serde_json::to_vec(&oversized).unwrap().len() > WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
    );
    assert!(
        LocalFileListRequest {
            directory_ref: "a".repeat(64),
            cursor: None,
            page_size: LOCAL_FILE_LIST_PAGE_MAX
        }
        .validate()
        .is_ok(),
        "local page contract remains 256"
    );
    // Controls are not legal new Windows names; six-byte JSON escapes conservatively
    // cover an existing provider's display text without granting it operational-name authority.
    for name in [unicode_name, "\u{0001}".repeat(255)] {
        let page = list_page(name, usize::from(LOCAL_FILE_REMOTE_PAGE_MAX));
        let encoded = serde_json::to_value(&page).unwrap();
        assert!(
            serde_json::to_vec(&page).unwrap().len() < WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
        );
        let result = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: LIST.into(),
            data: encoded,
        };
        result.validate().unwrap();
        assert!(
            serde_json::to_vec(&result).unwrap().len() < WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
        );
        assert_eq!(
            check_result(&request(LIST, LOCAL_FILE_REMOTE_PAGE_MAX), &result),
            Ok(())
        );
    }
}

#[test]
fn largest_public_manager_target_page_fits_without_trimming_any_continuation() {
    // The escaped-control variant is a conservative serialization bound, not
    // permission to publish a name rejected by the owner's normal validator.
    for display_name in ["\u{10000}".repeat(128), "\u{0001}".repeat(128)] {
        let target = yichen_contracts::LocalFileDirectoryTarget {
            root_id: "f".repeat(128),
            root_security_generation: u64::MAX,
            definition_version: u64::MAX,
            directory_anchor: format!("loc:{}:{:016x}", "e".repeat(64), u64::MAX),
            display_name,
        };
        let page = LocalFileDirectoryTargetsPage {
            targets: vec![target; usize::from(LOCAL_FILE_REMOTE_PAGE_MAX)],
            next_after: Some(format!("a:{}", "c".repeat(130))),
        };
        let result = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: DIRECTORY_TARGETS.into(),
            data: serde_json::to_value(&page).unwrap(),
        };
        result.validate().unwrap();
        assert!(
            serde_json::to_vec(&result).unwrap().len() < WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
        );
        assert_eq!(
            check_result(
                &request(DIRECTORY_TARGETS, LOCAL_FILE_REMOTE_PAGE_MAX),
                &result
            ),
            Ok(())
        );
    }
}

#[test]
fn largest_public_entry_pages_fit_both_selectors_and_never_claim_checked_filesystem_metadata() {
    for selector in [
        yichen_contracts::LocalFilePublishedEntrySelector::Root {
            root_id: "f".repeat(128),
            security_generation: i64::MAX as u64,
        },
        yichen_contracts::LocalFilePublishedEntrySelector::Directory {
            // The current loc revision is PG-bigint bounded; its maximal valid hex still occupies16 bytes.
            directory_anchor: format!("loc:{}:{:016x}", "e".repeat(64), i64::MAX as u64),
        },
    ] {
        selector.validate().unwrap();
        let entry = yichen_contracts::LocalFilePublishedEntry {
            selector,
            display_name: "\u{10000}".repeat(128),
            availability: LocalFileAvailability::Unchecked,
        };
        let page = LocalFilePublishedEntriesPage {
            entries: vec![entry; usize::from(LOCAL_FILE_REMOTE_PAGE_MAX)],
            next_after: Some(format!("a:{}", "c".repeat(130))),
        };
        let mut result = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: PUBLISHED_ENTRIES.into(),
            data: serde_json::to_value(&page).unwrap(),
        };
        result.validate().unwrap();
        assert!(
            serde_json::to_vec(&result).unwrap().len() < WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
        );
        let resource = request(PUBLISHED_ENTRIES, LOCAL_FILE_REMOTE_PAGE_MAX);
        assert_eq!(check_result(&resource, &result), Ok(()));
        let mut escaped_page = page.clone();
        for entry in &mut escaped_page.entries {
            entry.display_name = "\u{0001}".repeat(128);
        }
        let escaped_result = WorkspaceRemoteResourceResult {
            content_id: CONTENT_ID.into(),
            operation: PUBLISHED_ENTRIES.into(),
            data: serde_json::to_value(escaped_page).unwrap(),
        };
        escaped_result.validate().unwrap();
        assert!(
            serde_json::to_vec(&escaped_result).unwrap().len()
                < WORKSPACE_REMOTE_RESOURCE_MAX_RESULT_BYTES
        );
        assert_eq!(result.data["entries"][0].as_object().unwrap().len(), 3);
        for private in [
            "entry_ref",
            "path",
            "byte_length",
            "revision",
            "allowed_actions",
        ] {
            assert!(result.data["entries"][0].get(private).is_none());
        }
        result.data["entries"][0]["availability"] = serde_json::json!("available");
        assert_eq!(
            check_result(&resource, &result),
            Err("remote.resource_response_binding_invalid")
        );
        result.data["entries"][0]["availability"] = serde_json::json!("unchecked");
        result.data["entries"][0]["entry_ref"] = serde_json::json!("b".repeat(64));
        assert_eq!(
            check_result(&resource, &result),
            Err("remote.resource_response_invalid")
        );
    }
}

fn request(operation: &str, page_size: u16) -> WorkspaceRemoteResourceRequest {
    let arguments = if operation == LIST {
        serde_json::to_value(LocalFileListRequest {
            directory_ref: "a".repeat(64),
            cursor: None,
            page_size,
        })
        .unwrap()
    } else {
        serde_json::to_value(LocalFileDirectoryTargetsRequest {
            after: None,
            page_size,
        })
        .unwrap()
    };
    WorkspaceRemoteResourceRequest {
        workspace_id: "workspace1".into(),
        content_id: CONTENT_ID.into(),
        operation: operation.into(),
        effect: RemoteRequestEffect::ReadOnly,
        idempotency_key: None,
        arguments,
    }
}

fn list_page(name: String, size: usize) -> LocalFileListPage {
    let entry = LocalFileEntryView {
        entry_ref: "b".repeat(64),
        display_name: name,
        kind: LocalFileEntryKind::File,
        revision: "c".repeat(64),
        byte_length: Some(u64::MAX),
        allowed_actions: vec![
            ServerFileAction::List,
            ServerFileAction::ReadPreview,
            ServerFileAction::Download,
            ServerFileAction::CreateFile,
            ServerFileAction::ModifyExisting,
            ServerFileAction::Mkdir,
            ServerFileAction::Delete,
            ServerFileAction::MoveRename,
        ],
        mutation_actions: None,
        display_selector: None,
    };
    LocalFileListPage {
        directory_ref: "a".repeat(64),
        revision: "e".repeat(64),
        entries: vec![entry; size],
        next_cursor: Some("f".repeat(64)),
        resolved_root: None,
    }
}

fn empty_page() -> WorkspacePageDeclaration {
    WorkspacePageDeclaration {
        schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
        workspace_id: "workspace1".into(),
        display_name: "Owned server".into(),
        public_description: None,
        kind: WorkspaceEntryKind::Server,
        fixed_modules: Vec::new(),
        components: Vec::new(),
        channels: Vec::new(),
        missing_components: Vec::new(),
    }
}
