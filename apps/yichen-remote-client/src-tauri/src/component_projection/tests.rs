use super::*;
use serde_json::json;

fn entry() -> serde_json::Value {
    json!({"component_id":"yichen.owned","component_version":"1.0.0","renderer_id":"yichen.owned.main",
        "view_ids":["yichen.owned.window"],"viewport_style_ids":["yichen.owned.default"],
        "script_path":"component-author/owned.js","style_path":"component-author/owned.css"})
}

#[test]
fn packaged_index_is_closed_bounded_and_never_selects_a_url_or_parent_path() {
    let catalog =
        |entries| serde_json::to_vec(&json!({"schema_version":1,"entries":entries})).unwrap();
    assert!(BundledCatalog::parse(&catalog(vec![entry()])).is_ok());
    assert!(BundledCatalog::parse(&catalog(Vec::<serde_json::Value>::new())).is_ok());
    for path in [
        "../owner.js",
        "component-author/../owner.js",
        "https://example.com/author.js",
        "component-author/sub/author.js",
        "component-author/author.js?source=owner",
        "component-author/a%2fb.js",
    ] {
        let mut invalid = entry();
        invalid["script_path"] = json!(path);
        assert!(BundledCatalog::parse(&catalog(vec![invalid])).is_err());
    }
    assert!(BundledCatalog::parse(&catalog(vec![entry(); 129])).is_err());
    assert!(BundledCatalog::parse(&vec![b' '; MAX_CATALOG_BYTES + 1]).is_err());
    assert!(BundledCatalog::parse(br#"{"schema_version":2,"entries":[]}"#).is_err());
}

#[test]
fn absent_renderer_is_unsupported_without_a_second_renderer_or_scope_fallback() {
    let bytes = serde_json::to_vec(&json!({"schema_version":1,"entries":[entry()]})).unwrap();
    let catalog = BundledCatalog::parse(&bytes).unwrap();
    assert!(catalog.supports(
        "yichen.owned",
        "1.0.0",
        "yichen.owned.window",
        "yichen.owned.default"
    ));
    assert!(!catalog.supports(
        "yichen.owned",
        "2.0.0",
        "yichen.owned.window",
        "yichen.owned.default"
    ));
    assert!(!catalog.supports(
        "yichen.owner",
        "1.0.0",
        "yichen.owned.window",
        "yichen.owned.default"
    ));
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn canonical_file_seed_is_optional_closed_local_metadata_not_an_authority_or_path() {
    let mut request = json!({"component_id":"yichen.video_player", "component_version":"0.1.0",
        "view_id":null, "viewport_style_id":null});
    assert!(serde_json::from_value::<OpenRequest>(request.clone()).unwrap().canonical_file_media_seed.is_none());
    let seed = json!({"call_id":"original-call", "directory_ref":"d".repeat(64), "cursor":null,
        "entry_ref":"e".repeat(64), "expected_revision":"f".repeat(64), "kind":"video"});
    request["canonical_file_media_seed"] = seed.clone();
    let decoded = serde_json::from_value::<OpenRequest>(request.clone()).unwrap();
    let captured = decoded.canonical_file_media_seed.unwrap();
    captured.validate().unwrap();
    assert_eq!(serde_json::to_value(captured).unwrap(), seed);
    for field in ["path", "url", "display_name", "size_bytes", "actor", "instance_id"] {
        let mut altered = request.clone();
        altered["canonical_file_media_seed"][field] = json!("untrusted");
        assert!(serde_json::from_value::<OpenRequest>(altered).is_err(), "{field}");
    }
    request["canonical_file_media_seed"]["entry_ref"] = json!("file:///private/movie.mp4");
    assert!(serde_json::from_value::<OpenRequest>(request).unwrap()
        .canonical_file_media_seed.unwrap().validate().is_err());
}

#[test]
fn author_decoder_has_only_the_eight_named_methods_and_no_native_scope_arguments() {
    for method in [
        "getStatus",
        "publishStatus",
        "getContent",
        "publishContent",
        "rejectContentPatch",
        "pullCommands",
        "acknowledgeCommand",
        "reportDiagnostic",
    ] {
        assert!(
            port::AuthorRequest::parse(
                &json!({"request_id":"r1","method":method,"args":{}}).to_string()
            )
            .is_ok()
        );
    }
    for method in [
        "invoke",
        "filePick",
        "plugin:__TAURI_CHANNEL__|fetch",
        "instance_close",
        "cancel",
        "session_close",
    ] {
        assert!(
            port::AuthorRequest::parse(
                &json!({"request_id":"r1","method":method,"args":{}}).to_string()
            )
            .is_err()
        );
    }
    assert!(
        port::AuthorRequest::parse(
            r#"{"request_id":"r1","method":"getStatus","args":{},"instance_id":"owner"}"#
        )
        .is_err()
    );
    assert!(
        port::AuthorRequest::parse(
            r#"{"request_id":"r1);invoke()","method":"getStatus","args":{}}"#
        )
        .is_err()
    );
    assert!(port::AuthorRequest::parse(&"x".repeat(port::MAX_MESSAGE_BYTES + 1)).is_err());
    assert_eq!(
        parse_author_request(r#"{"request_id":"r1","method":"invoke","args":{}}"#).unwrap(),
        "r1"
    );
}

#[test]
fn retired_view_keeps_capacity_until_actual_ui_drop_and_open_request_completion() {
    for state in [OPENING, UNCERTAIN, READY] {
        assert!(!release_allowed(state, false, true, false, true));
    }
    assert!(!release_allowed(RETIRED, true, true, false, true));
    assert!(!release_allowed(RETIRED, false, false, false, true));
    assert!(!release_allowed(RETIRED, false, true, true, true));
    assert!(!release_allowed(RETIRED, false, true, false, false));
    assert!(release_allowed(RETIRED, false, true, false, true));
}

#[test]
fn original_unknown_is_never_reclassified_as_a_new_open_or_freed_by_reload() {
    for state in [OPENING, UNCERTAIN, READY, RETIRED] {
        assert_eq!(
            existing_slot_error(state, true),
            Some("remote.mutation_outcome_unknown")
        );
        assert!(!release_allowed(state, false, true, true, true));
    }
    assert_eq!(
        existing_slot_error(RETIRED, false),
        Some("component.view_cleanup_pending")
    );
}

#[test]
fn create_rejection_requires_a_correlated_pre_effect_host_error() {
    use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability};
    let host = |code: &str| ClientError::Remote(Box::new(ErrorEnvelope::new(code, ErrorCategory::Authorization,
        format!("error.{code}"), Retryability::Manual, ErrorSeverity::Warning, "1".repeat(32)).unwrap()));
    for code in ["remote.capability_forbidden", "server.authorization_denied", "component.catalog_stale", "remote.component_instance_capacity_reached"] {
        assert!(transport::create_was_refused(&host(code)), "{code}");
        assert!(!transport::create_was_refused(&ClientError::Local(code)), "local code is not a host fact");
    }
    for code in ["remote.component_runtime_unavailable", "remote.component_operation_pending", "remote.mutation_effect_uncertain",
        "server.authorization_effect_uncertain", "remote.component_create_failed"] {
        assert!(!transport::create_was_refused(&host(code)), "{code}");
    }
    for code in ["remote.response_binding_invalid", "remote.response_receive_failed", "remote.request_send_failed"] {
        assert!(!transport::create_was_refused(&ClientError::Local(code)));
    }
}

#[test]
fn contention_is_a_distinct_try_only_result_not_an_authentication_failure() {
    let lock = Mutex::new(());
    let _held = lock.lock().unwrap();
    assert_eq!(
        try_lock_error(lock.try_lock().unwrap_err()),
        "remote.control_busy"
    );
    let active = AtomicBool::new(true);
    assert_eq!(
        port::current_after_check(&active, Err("remote.control_busy".into())),
        Err("remote.control_busy")
    );
    assert!(active.load(Ordering::Acquire));
    assert_eq!(port::current_after_check(&active, Ok(())), Ok(true));
    assert_eq!(
        port::current_after_check(&active, Err("remote.request_context_changed".into())),
        Ok(false)
    );
    assert_eq!(port::current_after_check(&active, Ok(())), Ok(false));
}

#[test]
fn ready_multi_instance_is_allowed_while_unknown_fence_is_view_independent() {
    // This production predicate runs after the native owner/component match. View/style/version
    // are deliberately not inputs: changing them cannot turn an original unknown into a new CREATE.
    assert_eq!(existing_slot_error(READY, false), None);
    assert_eq!(
        existing_slot_error(READY, true),
        Some("remote.mutation_outcome_unknown")
    );
    assert_eq!(
        existing_slot_error(UNCERTAIN, false),
        Some("remote.mutation_outcome_unknown")
    );
    assert_eq!(
        existing_slot_error(OPENING, false),
        Some("component.view_already_open")
    );
    assert_eq!(
        existing_slot_error(RETIRED, false),
        Some("component.view_cleanup_pending")
    );
}
