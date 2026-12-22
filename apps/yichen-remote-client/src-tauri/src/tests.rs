use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use yichen_contracts::{ServerAccountGrant, ServerMemberCard, WorkspaceInvitation};
use yichen_identity::{FormalIdentityPackageService, KdfParameters, ProtectedSecretRef, ProtectedSecretStore,
    ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput};
use yichen_interconnect::client::{AccountGrantStore, credential_reference, random_hex, unix_time_ms};

use crate::{ConnectionStatus, RemoteClient, SourceSelection, metadata::SourceRecord};

#[derive(Default)]
struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);
impl ProtectedSecretStore for MemorySecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut data = self.0.lock().unwrap();
        if data.contains_key(reference.as_str()) { return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists)); }
        data.insert(reference.as_str().into(), secret.expose().to_vec()); Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.0.lock().unwrap().get(reference.as_str()).cloned().and_then(|bytes| SecretBytes::from_bytes(bytes).ok())
            .ok_or(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str()); Ok(())
    }
}
impl AccountGrantStore for MemorySecrets {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        Ok(self.0.lock().unwrap().get(reference.as_str()).cloned().map(|bytes| SecretBytes::from_bytes(bytes).unwrap()))
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.0.lock().unwrap().insert(reference.as_str().into(), secret.expose().to_vec()); Ok(())
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.0.lock().unwrap().remove(reference.as_str()); Ok(())
    }
}

#[test]
fn authorization_native_only_actions_are_refused_before_scope_storage_or_admission() {
    use yichen_contracts::ServerAuthorizationManagementRequest as Action;
    let root = std::env::temp_dir().join(format!("yichen-thin-local-a1-{}", random_hex::<16>().unwrap()));
    let store = Arc::new(MemorySecrets::default());
    let client = RemoteClient::with_stores(&root, store.clone(), store.clone()).unwrap();
    let selection = SourceSelection { scope_epoch: "1".repeat(32), workspace_id: "2".repeat(32), source_revision: "3".repeat(32) };
    for action in [Action::Initialize { operation_id: "4".repeat(32), trace_id: "5".repeat(32) },
        Action::MigrationDryRun { mappings: vec![] }, Action::ActivateMigration { operation_id: "4".repeat(32), trace_id: "5".repeat(32),
            plan: yichen_contracts::ServerAuthorizationMigrationPlan { groups: vec![], members: vec![], legacy_member_ids: vec![], forum_exposure: vec![] } }] {
        assert_eq!(client.manage_server_authorization(&selection, action).err().unwrap().code(), "server.owner_required");
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
        assert!(store.0.lock().unwrap().is_empty());
        assert!(client.core.inner.lock().unwrap().identity.is_none());
    }
    client.shutdown().unwrap();
    drop(client);
    let root = root.canonicalize().unwrap();
    let temporary = std::env::temp_dir().canonicalize().unwrap();
    assert!(root.is_absolute() && root.starts_with(&temporary) && root != temporary);
    assert!(root.file_name().unwrap().to_str().unwrap().starts_with("yichen-thin-local-a1-"));
    std::fs::remove_dir_all(root).unwrap();
}

fn old_public_source() -> SourceRecord {
    #[derive(serde::Deserialize)]
    struct Legacy { member_card: ServerMemberCard, invitation_code: String }
    let legacy: Legacy = serde_json::from_str(include_str!(
        "../../../../crates/yichen-interconnect/src/client/fixtures/legacy_host_member_card.json")).unwrap();
    let WorkspaceInvitation::Server { server_license } = yichen_interconnect::decode_invitation_code(&legacy.invitation_code).unwrap()
        else { panic!("owned legacy public server license"); };
    SourceRecord { license: server_license, member_card: Some(legacy.member_card), page: None, logout_fact: None }
}

#[test]
fn connected_source_summary_copies_original_component_slots_without_offline_authority() {
    use yichen_contracts::{ComponentServiceMode, WorkspaceComponentSlot, WorkspaceEntryKind,
        WorkspacePageAvailability, WorkspacePageDeclaration, WORKSPACE_PAGE_SCHEMA_VERSION};
    let mut record = old_public_source();
    let workspace = record.license.claims.workspace_id.clone();
    let components = vec![WorkspaceComponentSlot {
        component_id: "yichen.owned".into(), required_version: "0.1.0".into(),
        display_name: "Owned component".into(), default_view_id: "yichen.owned.view.main.window".into(),
        availability: WorkspacePageAvailability::Available,
        service_mode: Some(ComponentServiceMode::WorkspaceService),
    }, WorkspaceComponentSlot {
        component_id: "yichen.blocked".into(), required_version: "0.2.0".into(),
        display_name: "Blocked component".into(), default_view_id: "yichen.blocked.view.main.window".into(),
        availability: WorkspacePageAvailability::Blocked,
        service_mode: Some(ComponentServiceMode::WorkspaceService),
    }];
    record.page = Some(WorkspacePageDeclaration {
        schema_version: WORKSPACE_PAGE_SCHEMA_VERSION, workspace_id: workspace.clone(),
        display_name: "Owned page".into(), public_description: None, kind: WorkspaceEntryKind::Server,
        fixed_modules: Vec::new(), components: components.clone(), channels: Vec::new(),
        missing_components: Vec::new(),
    });
    record.page.as_ref().unwrap().validate().unwrap();
    let mut sources = crate::metadata::Sources::default();
    sources.insert(record).unwrap();
    for status in [ConnectionStatus::Disconnected, ConnectionStatus::Connecting,
        ConnectionStatus::Offline, ConnectionStatus::LoginRequired, ConnectionStatus::Rejected,
        ConnectionStatus::EffectUnknown] {
        sources.get_mut(&workspace).unwrap().status = status;
        assert!(sources.summaries()[0].components.is_empty());
        assert_eq!(sources.get(&workspace).unwrap().record.page.as_ref().unwrap().components, components);
    }
    sources.get_mut(&workspace).unwrap().status = ConnectionStatus::Connected;
    let summary = sources.summaries().remove(0);
    assert_eq!(summary.components, components);
    assert_eq!(summary.source_revision, sources.get(&workspace).unwrap().revision);
}

#[test]
fn native_scope_forget_restart_and_identity_switch_reject_late_grant_publication() {
    let root = std::env::temp_dir().join(format!("yichen-thin-contract-{}", random_hex::<16>().unwrap()));
    std::fs::create_dir(&root).unwrap();
    // Everything in this root is generated here; no OS secret backend or native files API is used.
    let store = Arc::new(MemorySecrets::default());
    let client = RemoteClient::with_stores(&root.join("client"), store.clone(), store.clone()).unwrap();
    let password = || SecretInput::from_utf8("owned-synthetic-identity-123".into()).unwrap();
    let packages = FormalIdentityPackageService::with_kdf_parameters(KdfParameters { memory_kib: 19_456, iterations: 1, parallelism: 1 }).unwrap();
    let mut created = packages.create_at_path(&root.join("source.yid"), "owned.client", "Synthetic Client", &password(), unix_time_ms().unwrap()).unwrap();
    created.confirm_backup();
    let person = created.identity().person_id().as_str().to_owned();
    let epoch = client.snapshot().unwrap().scope_epoch;
    client.import_identity(&epoch, &root.join("source.yid"), "owned.client", password(), "Owned Test Device").unwrap();
    let record = old_public_source();
    let workspace = record.license.claims.workspace_id.clone();
    let member = record.member_card.as_ref().unwrap().claims.member_id.clone();
    {
        let mut inner = client.core.inner.lock().unwrap();
        inner.sources.insert(record).unwrap();
        inner.sources.get_mut(&workspace).unwrap().status = ConnectionStatus::Connected;
    }
    let scope = client.scope(&workspace).unwrap();
    let selected = SourceSelection { scope_epoch: scope.epoch.clone(), workspace_id: workspace.clone(), source_revision: scope.source_revision.clone() };
    check_logout_fact_contract(&client, &scope, &selected, &member);
    let snapshot = client.snapshot().unwrap();
    let source = &snapshot.sources[0];
    let selected = SourceSelection { scope_epoch: snapshot.scope_epoch, workspace_id: workspace.clone(), source_revision: source.source_revision.clone() };
    let scope = client.selected_scope(&selected).unwrap();
    let grant = ServerAccountGrant { account_name: "synthetic_member".into(), member_id: member.clone(), grant_id: "1".repeat(32),
        secret: yichen_contracts::RemoteRegistrationSecret::new("2".repeat(64)).unwrap(), credential_generation: 1,
        expires_at_unix_ms: unix_time_ms().unwrap() + 60_000 };
    let reference = credential_reference(client.binding(&scope).person_id, client.binding(&scope).device_id, &workspace, &member).unwrap();
    store.replace(&reference, &SecretBytes::from_bytes(serde_json::to_vec(&grant).unwrap()).unwrap()).unwrap();
    client.forget(&selected).unwrap();
    assert!(client.check(&scope).is_err());
    assert!(client.selected_scope(&selected).is_err());
    assert!(AccountGrantStore::load(store.as_ref(), &reference).unwrap().is_none());
    assert!(crate::metadata::Sources::load(&scope.material.directory).unwrap().get(&workspace).is_none());
    assert_eq!(client.persist_grant_for_test(&scope, &grant), Err("remote.request_context_changed"));
    assert!(AccountGrantStore::load(store.as_ref(), &reference).unwrap().is_none());
    let before_lock = client.snapshot().unwrap().scope_epoch;
    client.lock_identity(&before_lock).unwrap();
    assert!(client.unlock_identity(&before_lock, &person, password()).is_err());
    let current = client.snapshot().unwrap().scope_epoch;
    client.unlock_identity(&current, &person, password()).unwrap();
    assert!(client.snapshot().unwrap().sources.is_empty());
    assert!(client.check(&scope).is_err());
    client.shutdown().unwrap();
    drop(client);
    let root = root.canonicalize().unwrap();
    let temporary = std::env::temp_dir().canonicalize().unwrap();
    assert!(root.is_absolute() && root.starts_with(&temporary) && root != temporary);
    assert!(root.file_name().unwrap().to_str().unwrap().starts_with("yichen-thin-contract-"));
    std::fs::remove_dir_all(&root).unwrap();
}

fn check_logout_fact_contract(client: &RemoteClient, scope: &crate::state::Scope, selection: &SourceSelection, member: &str) {
    use yichen_contracts::*;
    use yichen_interconnect::client::account_management_request;
    let now = unix_time_ms().unwrap();
    let server_id = client.core.inner.lock().unwrap().sources.get(&scope.workspace_id).unwrap().record.license.claims.server_id.clone();
    // A pure original wire contract, not a claimed server authentication receipt.
    let session = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION, session_id: "3".repeat(32),
        kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some(server_id), workspace_id: scope.workspace_id.clone(),
        person_id: client.binding(scope).person_id.into(), device_id: client.binding(scope).device_id.into(), member_id: Some(member.into()),
        granted_capabilities: vec!["forum.read".into(), "workspace.read".into()], policy_generation: 1,
        created_at_unix_ms: now, idle_expires_at_unix_ms: now + 60_000, expires_at_unix_ms: now + 60_000 };
    let request = account_management_request(&ServerAccountManagementRequest::Logout { all_devices: false }, &session, now).unwrap();
    let slot = scope.material.directory.join("client-sources-a.json");
    std::fs::create_dir(&slot).unwrap();
    let mut sends = 0;
    if client.prepare_logout(scope, &request, member).is_ok() { sends += 1; }
    assert_eq!(sends, 0, "first metadata failure permits no send");
    std::fs::remove_dir(&slot).unwrap();
    client.prepare_logout(scope, &request, member).unwrap();
    let restored = crate::metadata::Sources::load(&scope.material.directory).unwrap();
    assert!(restored.get(&scope.workspace_id).unwrap().status == ConnectionStatus::EffectUnknown);
    assert!(restored.get(&scope.workspace_id).unwrap().record.logout_fact.as_ref().unwrap().state == crate::LogoutFactStatus::Pending);
    assert_eq!(client.reconcile_logout_reply(scope, &request, member, Err("remote.response_binding_invalid".into())).unwrap_err().code(), "remote.effect_unknown");
    let response = |request: &RemoteRequestEnvelope<serde_json::Value>, member: &str| RemoteWireResponse::Session { response: Box::new(RemoteResponseEnvelope {
        protocol_version: request.protocol_version, trace: request.trace.clone(), request_id: request.request_id.clone(), server_time_unix_ms: now,
        outcome: RemoteResponseOutcome::Succeeded { data: serde_json::json!({"member_id": member,"login_required":true}) },
        idempotency: Some(IdempotencyResult::new(request.idempotency.as_ref().unwrap().key.clone(), IdempotencyResultOrigin::Executed).unwrap()),
    }) };
    assert_eq!(client.reconcile_logout_reply(scope, &request, member, Ok(response(&request, &"9".repeat(32)))).unwrap_err().code(), "remote.effect_unknown");
    assert!(client.prepare_logout(scope, &request, member).is_err(), "unknown original operation is never resent");
    let observed = std::cell::Cell::new(false);
    client.disconnect_before(selection, &|epoch, closing| {
        let closing = closing.expect("disconnect owns a single source");
        assert_eq!(epoch, scope.epoch);
        assert_eq!(closing.source_revision, scope.source_revision);
        assert!(client.check(closing).is_ok(), "original authority is checked before replacing revision");
        observed.set(true);
    }).unwrap();
    assert!(observed.get());
    assert!(client.check(scope).is_err());
    assert!(crate::metadata::Sources::load(&scope.material.directory).unwrap().get(&scope.workspace_id).unwrap().record.logout_fact.is_some());
    assert_eq!(client.reconcile_logout_reply(scope, &request, member, Ok(response(&request, member))).unwrap_err().code(), "remote.request_context_changed");
    {
        let mut inner = client.core.inner.lock().unwrap();
        let source = inner.sources.get_mut(&scope.workspace_id).unwrap();
        // Only the actual authenticated password-success branch calls this state transform.
        source.record.logout_fact.as_mut().unwrap().supersede();
        assert!(source.record.logout_fact.as_ref().unwrap().state == crate::LogoutFactStatus::Superseded);
        source.status = ConnectionStatus::Connected;
        inner.sources.save(&scope.material.directory).unwrap();
    }
    let snapshot = client.snapshot().unwrap();
    let current = SourceSelection { scope_epoch: snapshot.scope_epoch, workspace_id: scope.workspace_id.clone(), source_revision: snapshot.sources[0].source_revision.clone() };
    let current_scope = client.selected_scope(&current).unwrap();
    let next = account_management_request(&ServerAccountManagementRequest::Logout { all_devices: false }, &session, now).unwrap();
    client.prepare_logout(&current_scope, &next, member).unwrap();
    client.reconcile_logout_reply(&current_scope, &next, member, Ok(response(&next, member))).unwrap();
    assert!(crate::metadata::Sources::load(&scope.material.directory).unwrap().get(&scope.workspace_id).unwrap().record.logout_fact.is_none());
}

#[test]
fn renderer_forum_contract_cannot_supply_mutation_path_or_raw_wire_authority() {
    for input in [
        r#"{"kind":"delete","thread_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
        r#"{"kind":"boards","effect":"mutation"}"#,
        r#"{"kind":"boards","path":"C:\\secret"}"#,
        r#"{"kind":"boards","session_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
    ] { assert!(serde_json::from_str::<crate::ForumRead>(input).is_err()); }
    let request = crate::ForumRead::Boards {}.invocation(&"3".repeat(32)).unwrap();
    assert_eq!(request.content_id, "server.forum");
    assert_eq!(request.effect, yichen_contracts::RemoteRequestEffect::ReadOnly);
    assert!(request.idempotency_key.is_none());
    assert!(crate::ForumRead::Threads { board_id: "../outside".into(), cursor: None }.invocation(&"3".repeat(32)).is_err());
}

#[test]
fn manual_feedback_is_a_bounded_whitelist_not_a_log_or_secret_dump() {
    let diagnostics = crate::diagnostics::Diagnostics::default();
    for _ in 0..300 { diagnostics.record(crate::FeedbackStage::Authenticate,
        Err("private-password-path-cookie-canary"), 12); }
    let bytes = serde_json::to_vec(&diagnostics.package().unwrap()).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("canary"));
    assert!(!text.contains("password"));
    assert!(!text.contains("identity"));
    assert!(text.len() < 65_536);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["events"].as_array().unwrap().len(), 256);
    let event = &value["events"][0];
    assert_eq!(event.as_object().unwrap().len(), 4);
    assert_eq!(event["outcome"], "rejected");
    assert_eq!(value["architecture"], std::env::consts::ARCH);
    assert_eq!(value["secret_backend"], "injected_store");
    assert_eq!(value["plaintext_fallback"], false);
    diagnostics.package_error(crate::FeedbackStage::IdentityPackageRead, yichen_identity::IdentityPackageErrorKind::IoFailure, 7);
    diagnostics.device_error(false, yichen_identity::DeviceRegistrationErrorKind::SecretStoreUnavailable, 3);
    diagnostics.record(crate::FeedbackStage::Connect, Err("remote.name_resolution_failed"), 15);
    let value = serde_json::to_value(diagnostics.package().unwrap()).unwrap();
    let events = value["events"].as_array().unwrap();
    assert_eq!(events[253]["outcome"], "identity_package.io_failure");
    assert_eq!(events[254]["stage"], "protected_secret_read");
    assert_eq!(events[254]["outcome"], "device.secret_store_unavailable");
    assert_eq!(events[255]["outcome"], "remote.name_resolution_failed");
    diagnostics.registry_error(false, yichen_identity::LocalIdentityRegistryErrorKind::MalformedRegistry, 2);
    let value = serde_json::to_value(diagnostics.package().unwrap()).unwrap();
    let last = &value["events"][255];
    assert_eq!(last["stage"], "identity_registry_read");
    assert_eq!(last["outcome"], "identity_registry.malformed");
}
