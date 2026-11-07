use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;

use yichen_contracts::*;
use yichen_identity::{ProtectedSecretRef, SecretBytes};

use super::*;

fn legacy() -> (ServerMemberCard, ServerLicense) {
    let public: serde_json::Value = serde_json::from_str(include_str!("fixtures/legacy_host_member_card.json"))
        .expect("legacy synthetic public fixture");
    let card = serde_json::from_value(public["member_card"].clone()).expect("original card bytes");
    let WorkspaceInvitation::Server { server_license } = crate::decode_invitation_code(
        public["invitation_code"].as_str().expect("original invitation code"),
    ).expect("original invitation decoder/signature") else { panic!("server fixture"); };
    (card, server_license)
}

fn session() -> RemoteAuthenticatedSession {
    let (card, _) = legacy();
    RemoteAuthenticatedSession {
        schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: "1".repeat(32),
        kind: RemoteAuthenticatedSessionKind::ServerMember,
        server_id: Some(card.claims.server_id),
        workspace_id: card.claims.workspace_id,
        person_id: card.claims.person_id,
        device_id: card.claims.allowed_devices[0].device_id.clone(),
        member_id: Some(card.claims.member_id),
        granted_capabilities: vec!["forum.read".into(), "workspace.read".into()],
        policy_generation: card.claims.policy_generation,
        created_at_unix_ms: card.claims.issued_at_unix_ms,
        idle_expires_at_unix_ms: card.claims.issued_at_unix_ms + 900_000,
        expires_at_unix_ms: card.claims.expires_at_unix_ms,
    }
}

fn authentication() -> RemoteAuthenticationResult {
    let (card, _) = legacy();
    RemoteAuthenticationResult {
        session: session(),
        workspace_page: WorkspacePageDeclaration {
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: card.claims.workspace_id.clone(),
            display_name: "Synthetic original host".into(),
            public_description: None,
            kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![], components: vec![], channels: vec![], missing_components: vec![],
        },
        member_card: Some(card),
        account_grant: None,
        member_role_id: Some("member".into()),
        member_role_display_name: Some("Synthetic member".into()),
        personal_trust_bundle: None,
    }
}

#[test]
fn original_host_member_card_bytes_survive_shared_verifier_extraction() {
    let (card, license) = legacy();
    verify_member_card(&card, &license.claims.server_public_key).expect("pre-extraction actual host signature");
    let mut changed = card.clone();
    changed.claims.policy_generation += 1;
    assert_eq!(verify_member_card(&changed, &license.claims.server_public_key), Err(MemberCardError::SignatureInvalid));
    assert_eq!(verify_member_card(&card, &"1".repeat(64)), Err(MemberCardError::SignatureInvalid));
}

#[test]
fn server_client_clock_tolerance_is_inclusive_and_overflow_safe() {
    assert_eq!(SERVER_CLIENT_CLOCK_SKEW_MS, 120_000);
    assert_eq!(SERVER_CLIENT_CLOCK_SKEW_MS, PDI_CLIENT_CLOCK_SKEW_MS);
    for (timestamp, now, expected) in [
        (0, 0, true),
        (0, u64::MAX, true),
        (1, 0, true),
        (120_000, 0, true),
        (120_001, 0, false),
        (u64::MAX, 0, false),
        (u64::MAX, u64::MAX, true),
        (u64::MAX, u64::MAX - 120_000, true),
        (u64::MAX, u64::MAX - 120_001, false),
    ] {
        assert_eq!(crate::client::server_timestamp_within_clock_tolerance(timestamp, now),
            expected, "timestamp={timestamp}, now={now}");
    }
}

#[test]
fn original_authentication_card_tolerates_bounded_clock_skew_and_exact_server_binding() {
    let mut result = authentication();
    let (_, license) = legacy();
    let issued = result.member_card.as_ref().unwrap().claims.issued_at_unix_ms;
    result.session.created_at_unix_ms = issued - 120_001;
    result.validate().expect("original signed card with an already-created session");
    for ahead in [0, 1, 120_000] {
        verify_server_authentication(&license, &result, issued - ahead)
            .expect("signed card within the client clock allowance");
    }
    assert_eq!(verify_server_authentication(&license, &result, issued - 120_001), Err("remote.member_card_binding_invalid"));
    assert_eq!(verify_server_authentication(&license, &result, result.session.expires_at_unix_ms), Err("remote.member_card_binding_invalid"));
    let mut wrong = result.clone();
    wrong.session.workspace_id = "9".repeat(32);
    assert_eq!(verify_server_authentication(&license, &wrong, issued), Err("remote.authentication_binding_invalid"));
}

#[test]
fn original_authentication_session_has_its_own_bounded_future_check() {
    let mut result = authentication();
    let (_, license) = legacy();
    let now = result.member_card.as_ref().unwrap().claims.issued_at_unix_ms + 3_600_000;
    result.session.idle_expires_at_unix_ms = now + 900_000;
    for ahead in [0, 1, 120_000, 120_001] {
        result.session.created_at_unix_ms = now + ahead;
        result.validate().expect("old signed card with a newly-created session");
        let expected = if ahead <= 120_000 { Ok(()) } else { Err("remote.session_expired") };
        assert_eq!(verify_server_authentication(&license, &result, now), expected,
            "session ahead by {ahead}ms with a card issued in the past");
    }
}

#[test]
fn original_authentication_expiration_cutoffs_remain_strict() {
    let result = authentication();
    let (_, license) = legacy();
    let card = result.member_card.as_ref().unwrap();
    let mut expired_card = result.clone();
    let card_cutoff = card.claims.expires_at_unix_ms;
    expired_card.session.created_at_unix_ms = card_cutoff - 1_000;
    expired_card.session.idle_expires_at_unix_ms = card_cutoff + 1_000;
    expired_card.session.expires_at_unix_ms = card_cutoff + 2_000;
    expired_card.validate().expect("live session independent of the signed card cutoff");
    verify_server_authentication(&license, &expired_card, card_cutoff - 1).unwrap();
    assert_eq!(verify_server_authentication(&license, &expired_card, card_cutoff),
        Err("remote.member_card_binding_invalid"));

    let cutoff = card.claims.issued_at_unix_ms + 600_000;
    let mut expired_session = result;
    expired_session.session.idle_expires_at_unix_ms = cutoff;
    expired_session.session.expires_at_unix_ms = cutoff;
    expired_session.validate().expect("bounded session before the card cutoff");
    verify_server_authentication(&license, &expired_session, cutoff - 1).unwrap();
    assert_eq!(verify_server_authentication(&license, &expired_session, cutoff),
        Err("remote.session_expired"));

    expired_session.session.idle_expires_at_unix_ms = cutoff - 1;
    expired_session.validate().expect("idle cutoff before the absolute cutoff");
    verify_server_authentication(&license, &expired_session, cutoff - 2).unwrap();
    assert_eq!(verify_server_authentication(&license, &expired_session, cutoff - 1),
        Err("remote.session_expired"));
}

#[test]
fn tolerated_clock_skew_never_relaxes_signature_source_identity_or_policy_binding() {
    let mut result = authentication();
    let (_, license) = legacy();
    let now = result.member_card.as_ref().unwrap().claims.issued_at_unix_ms - 1;
    result.session.created_at_unix_ms = now;
    verify_server_authentication(&license, &result, now).unwrap();

    let mut wrong_server = result.clone();
    wrong_server.session.server_id = Some("9".repeat(32));
    let mut wrong_workspace = result.clone();
    wrong_workspace.session.workspace_id = "9".repeat(32);
    let mut wrong_person = result.clone();
    wrong_person.session.person_id = "9".repeat(64);
    let mut wrong_member = result.clone();
    wrong_member.session.member_id = Some("9".repeat(32));
    let mut wrong_device = result.clone();
    wrong_device.session.device_id = "9".repeat(32);
    let mut wrong_policy = result.clone();
    wrong_policy.session.policy_generation += 1;
    let mut wrong_signature = result;
    wrong_signature.member_card.as_mut().unwrap().signature.replace_range(..2, "aa");
    for (result, expected) in [
        (wrong_server, "remote.authentication_binding_invalid"),
        (wrong_workspace, "remote.authentication_binding_invalid"),
        (wrong_person, "remote.member_card_binding_invalid"),
        (wrong_member, "remote.member_card_binding_invalid"),
        (wrong_device, "remote.member_card_binding_invalid"),
        (wrong_policy, "remote.member_card_binding_invalid"),
        (wrong_signature, "remote.member_card_invalid"),
    ] {
        assert_eq!(verify_server_authentication(&license, &result, now), Err(expected));
    }
}

#[test]
fn original_account_reference_namespace_and_length_delimited_bytes_are_frozen() {
    assert_eq!(credential_reference(&"a".repeat(64), &"b".repeat(32), &"c".repeat(32), "alice")
        .unwrap().as_str(), "serveraccount.3db7965444469caedb9c468feed8f1a0c307decd8d43c2f3986d55265bd0c2e1");
    assert!(credential_reference("invalid", &"b".repeat(32), &"c".repeat(32), "alice").is_err());
    assert!(credential_reference(&"a".repeat(64), &"b".repeat(32), &"c".repeat(32), "a\nb").is_err());
    assert_ne!(credential_reference(&"a".repeat(64), &"b".repeat(32), &"c".repeat(32), "alice").unwrap().as_str(),
        credential_reference(&"a".repeat(64), &"b".repeat(32), &"d".repeat(32), "alice").unwrap().as_str());
}

#[derive(Default)]
struct MemoryGrants(Mutex<BTreeMap<String, Vec<u8>>>);
impl AccountGrantStore for MemoryGrants {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        self.0.lock().unwrap().get(reference.as_str()).cloned()
            .map(SecretBytes::from_bytes).transpose().map_err(|_| "server.account_credential_invalid")
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.0.lock().unwrap().insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.0.lock().unwrap().remove(reference.as_str()); Ok(())
    }
}

#[test]
fn refresh_grants_remain_secret_store_only_and_exact_member_bound() {
    let (card, _) = legacy();
    let authorization = card.claims.account_authorization.as_ref().unwrap();
    let grant = ServerAccountGrant {
        account_name: "synthetic_member".into(), member_id: card.claims.member_id.clone(),
        grant_id: authorization.grant_id.clone(), credential_generation: authorization.credential_generation,
        secret: RemoteRegistrationSecret::new("a".repeat(64)).unwrap(),
        expires_at_unix_ms: card.claims.expires_at_unix_ms,
    };
    let binding = AccountCredentialBinding { person_id: &card.claims.person_id,
        device_id: &card.claims.allowed_devices[0].device_id, workspace_id: &card.claims.workspace_id };
    let store = MemoryGrants::default();
    assert!(load_account_authentication(&binding, Some(&card), None, 1, &store).is_err());
    persist_account_grant(&binding, &grant, None, 1, &store).unwrap();
    let Some(ServerAccountAuthentication::Refresh { member_id, grant_id, secret }) =
        load_account_authentication(&binding, Some(&card), None, 1, &store).unwrap()
        else { panic!("original refresh form"); };
    assert_eq!(member_id, grant.member_id); assert_eq!(grant_id, grant.grant_id);
    assert_eq!(secret.expose(), grant.secret.expose());
    assert!(load_account_authentication(&binding, Some(&card), None, grant.expires_at_unix_ms, &store).is_err());
    let unrelated = AccountCredentialBinding { workspace_id: &"e".repeat(32), ..binding };
    assert!(load_account_authentication(&unrelated, Some(&card), None, 1, &store).is_err());
}

#[test]
fn authentication_expiry_preserves_intent_but_disconnect_and_scope_clear_do_not() {
    let state = ClientSessionState::default(); let session = session();
    state.remember("pin", session.clone(), session.created_at_unix_ms).unwrap();
    assert!(state.cached(&session.workspace_id, &session.person_id, &session.device_id, "other", session.created_at_unix_ms).unwrap().is_none());
    assert!(state.cached(&session.workspace_id, &session.person_id, &session.device_id, "pin", session.expires_at_unix_ms).unwrap().is_none());
    assert_eq!(state.connected_workspaces(&session.person_id, &session.device_id).unwrap(), vec![session.workspace_id.clone()]);
    state.disconnect(&session.workspace_id).unwrap();
    assert!(state.connected_workspaces(&session.person_id, &session.device_id).unwrap().is_empty());
    state.remember("pin", session.clone(), session.created_at_unix_ms).unwrap(); state.clear().unwrap();
    assert!(state.connected_workspaces(&session.person_id, &session.device_id).unwrap().is_empty());
}

#[test]
fn a_stale_session_cannot_invalidate_or_update_a_new_session() {
    let state = ClientSessionState::default(); let old = session(); let mut new = old.clone();
    new.session_id = "2".repeat(32);
    state.remember("pin", new.clone(), new.created_at_unix_ms).unwrap();
    assert!(!state.invalidate_if_current(&old).unwrap());
    state.mark_success(&old, old.expires_at_unix_ms).unwrap();
    assert_eq!(state.cached(&new.workspace_id, &new.person_id, &new.device_id, "pin", new.created_at_unix_ms).unwrap(), Some(new));
}

fn response(request: &RemoteRequestEnvelope<serde_json::Value>, data: serde_json::Value) -> RemoteWireResponse {
    RemoteWireResponse::Session { response: Box::new(RemoteResponseEnvelope {
        protocol_version: request.protocol_version, trace: request.trace.clone(),
        request_id: request.request_id.clone(), server_time_unix_ms: 1,
        outcome: RemoteResponseOutcome::Succeeded { data }, idempotency: None,
    }) }
}

#[test]
fn keepalive_response_is_correlated_and_cannot_claim_a_different_member() {
    let session = session(); let request = keepalive_request(&session, 1).unwrap();
    let data = serde_json::json!({"workspace_id":session.workspace_id,"member_id":session.member_id,
        "device_id":session.device_id,"observed_at_unix_ms":1});
    keepalive_result(&request, response(&request, data.clone()), &session).unwrap();
    let mut wrong = data; wrong["member_id"] = "wrong".into();
    assert_eq!(keepalive_result(&request, response(&request, wrong), &session).unwrap_err().code(), "remote.response_binding_invalid");
    let mut wire = response(&request, serde_json::json!({}));
    if let RemoteWireResponse::Session { response } = &mut wire { response.request_id = "9".repeat(32); }
    assert_eq!(session_response(&request, wire).unwrap_err().code(), "remote.response_binding_invalid");
}

#[test]
fn capability_result_preserves_read_only_and_body_bindings() {
    let session = session();
    let invocation = WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: session.workspace_id.clone(), content_id: "server.forum".into(),
        action: "forum.boards_list".into(), effect: RemoteRequestEffect::ReadOnly,
        arguments: serde_json::json!({}), idempotency_key: None,
    };
    let request = capability_request(&invocation, &session, "forum.read", 1).unwrap();
    let result = WorkspaceRemoteCapabilityInvokeResult { content_id: invocation.content_id.clone(),
        action: invocation.action.clone(), data: serde_json::json!({"boards":[]}) };
    capability_result(&request, &invocation, response(&request, serde_json::to_value(&result).unwrap())).unwrap();
    let mut wrong = result; wrong.action = "forum.thread_create".into();
    assert!(capability_result(&request, &invocation, response(&request, serde_json::to_value(wrong).unwrap())).is_err());
    assert!(capability_request(&invocation, &session, "forum.write", 1).is_err());
}

#[test]
fn account_mutation_requires_original_idempotency_and_member_receipt() {
    let session = session();
    let member = session.member_id.as_deref().unwrap();
    let request = account_management_request(&ServerAccountManagementRequest::Logout { all_devices: false }, &session, 1).unwrap();
    assert_eq!(request.operation, SERVER_ACCOUNT_MANAGE_ACTION);
    assert_eq!(request.effect, RemoteRequestEffect::Mutation);
    assert_eq!(request.idempotency.as_ref().unwrap().scope, SERVER_ACCOUNT_MANAGE_ACTION);
    let data = serde_json::to_value(ServerAccountManagementResult { member_id: member.into(), login_required: true }).unwrap();
    let mut receipt = response(&request, data.clone());
    if let RemoteWireResponse::Session { response } = &mut receipt {
        response.idempotency = Some(IdempotencyResult::new(request.idempotency.as_ref().unwrap().key.clone(), IdempotencyResultOrigin::Executed).unwrap());
    }
    account_management_result(&request, member, receipt.clone()).unwrap();
    assert!(account_management_result(&request, member, response(&request, data)).is_err());
    assert!(account_management_result(&request, &"9".repeat(32), receipt.clone()).is_err());
    if let RemoteWireResponse::Session { response } = &mut receipt { response.request_id = "9".repeat(32); }
    assert!(account_management_result(&request, member, receipt).is_err());
}

#[test]
fn readonly_reauthentication_is_bounded_and_preserves_unknown_effects() {
    let sessions = Cell::new(0);
    let invocations = Cell::new(0);
    let invalidations = Cell::new(0);
    let result = read_with_reauthentication(
        || { sessions.set(sessions.get() + 1); Ok(session()) },
        |_| { invocations.set(invocations.get() + 1); Err::<(), _>("remote.session_expired".into()) },
        |_| { invalidations.set(invalidations.get() + 1); Ok(()) });
    assert_eq!(result.unwrap_err().code(), "remote.session_expired");
    assert_eq!((sessions.get(), invocations.get(), invalidations.get()), (2, 2, 1));
    invocations.set(0);
    let result = read_with_reauthentication(|| Ok(session()),
        |_| { invocations.set(invocations.get() + 1); Err::<(), _>("remote.effect_unknown".into()) },
        |_| panic!("unknown is never reauthenticated/replayed"));
    assert_eq!(result.unwrap_err().code(), "remote.effect_unknown");
    assert_eq!(invocations.get(), 1);
}

struct SyntheticPort { session: RemoteAuthenticatedSession, current: Cell<bool>, stores: Cell<usize> }
impl MemberAuthenticationPort for SyntheticPort {
    fn check_current(&self, person: &str, device: &str) -> Result<(), &'static str> {
        if self.current.get() && person == self.session.person_id && device == self.session.device_id { Ok(()) }
        else { Err("remote.request_context_changed") }
    }
    fn challenge_proof(&self, hello: &RemoteHandshakeHello, challenge: &RemoteHandshakeChallenge) -> Result<RemoteChallengeProof, &'static str> {
        self.check_current(&hello.person_id, &hello.device_id)?;
        Ok(RemoteChallengeProof { handshake_id: hello.handshake_id.clone(), challenge_id: challenge.challenge_id.clone(),
            person_id: hello.person_id.clone(), device_id: hello.device_id.clone(), signature: "1".repeat(128), signed_at_unix_ms: 1 })
    }
    fn persist_grant(&self, _: &str, _: &ServerAccountGrant) -> Result<(), &'static str> {
        self.stores.set(self.stores.get() + 1); Ok(())
    }
}

#[test]
fn synthetic_port_contract_refuses_a_changed_native_scope_before_publication() {
    let result = authentication(); let session = result.session.clone();
    let hello = member_hello(&session.person_id, &session.device_id, &session.workspace_id,
        vec!["forum.read".into()], 1).unwrap();
    let challenge = crate::RemoteChallengeService::new().issue(&hello,
        session.server_id.as_deref().unwrap(), &session.workspace_id, 1, 30_000).unwrap();
    let port = SyntheticPort { session, current: Cell::new(true), stores: Cell::new(0) };
    let input = MemberAuthenticationInput { hello, server_license: legacy().1,
        device_license_base64: "synthetic-port-contract-only".into(),
        member_card: None, join_password: None, account_auth: None };
    let mut calls = 0;
    let error = super::member_auth::authenticate_member_with(input, &port, |_| {
        calls += 1;
        if calls == 1 { Ok(RemoteWireResponse::Challenge { challenge: Box::new(challenge.clone()) }) }
        else { port.current.set(false); Ok(RemoteWireResponse::AuthenticationResult { result: Box::new(result.clone()) }) }
    }).unwrap_err();
    assert_eq!(error.code(), "remote.request_context_changed");
    assert_eq!(calls, 2); assert_eq!(port.stores.get(), 0);
}

struct GrantRecordingPort {
    scope: SyntheticPort,
    store: MemoryGrants,
}

impl MemberAuthenticationPort for GrantRecordingPort {
    fn check_current(&self, person: &str, device: &str) -> Result<(), &'static str> {
        self.scope.check_current(person, device)
    }
    fn challenge_proof(&self, hello: &RemoteHandshakeHello, challenge: &RemoteHandshakeChallenge)
        -> Result<RemoteChallengeProof, &'static str> {
        self.scope.challenge_proof(hello, challenge)
    }
    fn persist_grant(&self, workspace: &str, grant: &ServerAccountGrant) -> Result<(), &'static str> {
        self.scope.stores.set(self.scope.stores.get() + 1);
        persist_account_grant(&AccountCredentialBinding {
            person_id: &self.scope.session.person_id,
            device_id: &self.scope.session.device_id,
            workspace_id: workspace,
        }, grant, None, 1, &self.store)
    }
}

#[test]
fn invalid_server_result_never_replaces_an_existing_protected_grant() {
    let (card, license) = legacy();
    let authorization = card.claims.account_authorization.as_ref().unwrap();
    let old = ServerAccountGrant {
        account_name: "synthetic_member".into(), member_id: card.claims.member_id.clone(),
        grant_id: authorization.grant_id.clone(), credential_generation: authorization.credential_generation,
        secret: RemoteRegistrationSecret::new("a".repeat(64)).unwrap(),
        expires_at_unix_ms: card.claims.expires_at_unix_ms,
    };
    let mut result = authentication();
    let mut replacement = old.clone();
    replacement.secret = RemoteRegistrationSecret::new("b".repeat(64)).unwrap();
    result.account_grant = Some(replacement);
    result.validate().unwrap();
    let session = result.session.clone();
    let port = GrantRecordingPort {
        scope: SyntheticPort { session: session.clone(), current: Cell::new(true), stores: Cell::new(0) },
        store: MemoryGrants::default(),
    };
    let binding = AccountCredentialBinding {
        person_id: &session.person_id, device_id: &session.device_id, workspace_id: &session.workspace_id,
    };
    persist_account_grant(&binding, &old, None, 1, &port.store).unwrap();
    let reference = credential_reference(binding.person_id, binding.device_id, binding.workspace_id,
        &old.member_id).unwrap();
    let before = port.store.load(&reference).unwrap().unwrap().expose().to_vec();

    let mut invalid_card = result.clone();
    invalid_card.member_card.as_mut().unwrap().signature.replace_range(..2, "aa");
    invalid_card.validate().expect("malformed signature bytes remain contract-valid for crypto rejection");
    let mut invalid_page = result.clone();
    invalid_page.workspace_page.workspace_id = "9".repeat(32);
    let mut wrong_server = license.clone();
    wrong_server.claims.server_public_key = "1".repeat(64);
    for (result, license, expected) in [
        (invalid_card, license.clone(), "remote.member_card_invalid"),
        (invalid_page, license.clone(), "remote.authentication_result_invalid"),
        (result, wrong_server, "remote.member_card_invalid"),
    ] {
        let hello = member_hello(&session.person_id, &session.device_id, &session.workspace_id,
            vec!["forum.read".into()], 1).unwrap();
        let challenge = crate::RemoteChallengeService::new().issue(&hello,
            session.server_id.as_deref().unwrap(), &session.workspace_id, 1, 30_000).unwrap();
        let input = MemberAuthenticationInput {
            hello, server_license: license, device_license_base64: "synthetic-port-contract-only".into(),
            member_card: Some(card.clone()), join_password: None, account_auth: None,
        };
        let mut calls = 0;
        let error = authenticate_member_with(input, &port, |_| {
            calls += 1;
            if calls == 1 { Ok(RemoteWireResponse::Challenge { challenge: Box::new(challenge.clone()) }) }
            else { Ok(RemoteWireResponse::AuthenticationResult { result: Box::new(result.clone()) }) }
        }).unwrap_err();
        assert_eq!(error.code(), expected);
        assert_eq!(calls, 2);
        assert_eq!(port.scope.stores.get(), 0);
        assert_eq!(port.store.load(&reference).unwrap().unwrap().expose(), before);
    }
}
