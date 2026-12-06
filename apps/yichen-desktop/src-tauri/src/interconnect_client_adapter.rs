//! Native scope/signing/storage composition for the one shared outbound client.
use std::cell::Cell;
use std::time::Instant;

use super::*;
use crate::server_account_credentials::AccountGrantStoreAdapter;
use yichen_contracts::{RemoteChallengeProof, RemoteHandshakeChallenge};
use yichen_identity::{ProtectedSecretRef, SecretBytes};
use yichen_interconnect::client::{self, AccountCredentialBinding, AccountGrantStore, ClientError,
    MemberAuthenticationInput, MemberAuthenticationPort};

pub(super) fn map_error(error: ClientError) -> &'static str {
    match error {
        ClientError::Local(code) => code,
        ClientError::Remote(error) => map_remote_failure(&error.code),
    }
}

pub(super) fn typed_response(response: RemoteWireResponse) -> Result<RemoteWireResponse, ClientError> {
    match response {
        RemoteWireResponse::Failure { error } => Err(ClientError::Remote(error)),
        response => Ok(response),
    }
}

struct NativeMemberAuthentication<'a> {
    identity: &'a DesktopIdentityState,
    scope: &'a AuthenticatedInterconnectScope,
}

impl MemberAuthenticationPort for NativeMemberAuthentication<'_> {
    fn check_current(&self, person: &str, device: &str) -> Result<(), &'static str> {
        self.identity.check_interconnect_scope(self.scope)?;
        if person != self.scope.native.owner_person_id || device != self.scope.native.device_id {
            return Err("remote.request_context_changed");
        }
        Ok(())
    }

    fn challenge_proof(&self, hello: &RemoteHandshakeHello,
        challenge: &RemoteHandshakeChallenge) -> Result<RemoteChallengeProof, &'static str> {
        self.identity.with_current_interconnect_material(self.scope, |_, device, _| {
            create_device_challenge_proof(hello, challenge, device, ipc::unix_time_ms()?)
                .map_err(|_| "remote.challenge_proof_failed")
        })
    }

    fn persist_grant(&self, workspace_id: &str, grant: &ServerAccountGrant) -> Result<(), &'static str> {
        self.identity.check_interconnect_scope(self.scope)?;
        persist_server_account_grant(self.scope, workspace_id, grant, None)?;
        self.identity.check_interconnect_scope(self.scope)
    }
}

pub(super) fn authenticate_connection_scoped(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    connection: &mut RemoteTlsConnection,
    server_license: &ServerLicense,
    hello: RemoteHandshakeHello,
    device_license_base64: String,
    member_card: Option<ServerMemberCard>,
    join_password: Option<&str>,
    account_auth: Option<ServerAccountAuthentication>,
) -> Result<RemoteAuthenticationResult, &'static str> {
    let port = NativeMemberAuthentication { identity, scope };
    let input = MemberAuthenticationInput {
        hello, server_license: server_license.clone(), device_license_base64, member_card,
        join_password: join_password.map(RemoteRegistrationSecret::new).transpose()
            .map_err(|_| "workspace.join_password_invalid")?,
        account_auth,
    };
    // Native diagnostics run only after the shared wire envelope/message binding.
    client::authenticate_member_with(input, &port, |request| {
        typed_response(exchange_raw(connection, request).map_err(ClientError::Local)?)
    }).map_err(map_error)
}

pub(super) fn persist_server_account_grant(
    scope: &AuthenticatedInterconnectScope, workspace_id: &str,
    grant: &ServerAccountGrant, application_id: Option<&str>,
) -> Result<(), &'static str> {
    let binding = credential_binding(scope, workspace_id);
    let now = ipc::unix_time_ms()?;
    let store = physical_store(scope);
    client::persist_account_grant(&binding, grant, application_id, now,
        &AccountGrantDiagnosticStore::new(&store))
}

struct AccountGrantDiagnosticStore<'a> {
    store: &'a dyn AccountGrantStore,
    next_write: Cell<usize>,
}

impl<'a> AccountGrantDiagnosticStore<'a> {
    fn new(store: &'a dyn AccountGrantStore) -> Self {
        Self { store, next_write: Cell::new(0) }
    }
}

impl AccountGrantStore for AccountGrantDiagnosticStore<'_> {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        self.store.load(reference)
    }

    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        // The shared persist call writes the member alias, then the optional application alias.
        let stage = if self.next_write.replace(self.next_write.get() + 1) == 0 {
            "account_grant.member.write"
        } else {
            "account_grant.application.write"
        };
        let started = Instant::now();
        crate::interconnect_debug::record(stage, Some("interconnect.operation_started"), 0, None, None);
        let result = self.store.replace(reference, secret);
        crate::interconnect_debug::record(stage,
            Some(result.as_ref().err().copied().unwrap_or("interconnect.command_returned")),
            started.elapsed().as_millis() as u64, None, None);
        result
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.store.delete(reference)
    }
}

pub(super) fn load_server_account_authentication(
    scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection,
) -> Result<Option<ServerAccountAuthentication>, &'static str> {
    let binding = credential_binding(scope, &known.workspace_id);
    client::load_account_authentication(&binding, known.member_card.as_ref(),
        known.application_id.as_deref(), ipc::unix_time_ms()?, &physical_store(scope))
}

fn credential_binding<'a>(scope: &'a AuthenticatedInterconnectScope,
    workspace_id: &'a str) -> AccountCredentialBinding<'a> {
    AccountCredentialBinding { person_id: &scope.native.owner_person_id,
        device_id: &scope.native.device_id, workspace_id }
}

fn physical_store(scope: &AuthenticatedInterconnectScope) -> AccountGrantStoreAdapter<'_> {
    AccountGrantStoreAdapter { person_id: &scope.native.owner_person_id,
        device_id: &scope.native.device_id }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const STORE_ERROR: &str = "server.account_credential_store_unavailable";

    struct RecordingGrantStore {
        failure_at: Option<usize>,
        writes: RefCell<Vec<(String, Vec<u8>)>>,
        loads: Cell<usize>,
        deletes: Cell<usize>,
    }

    impl AccountGrantStore for RecordingGrantStore {
        fn load(&self, _: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
            self.loads.set(self.loads.get() + 1);
            Err(STORE_ERROR)
        }

        fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
            let index = self.writes.borrow().len();
            self.writes.borrow_mut().push((reference.as_str().to_owned(), secret.expose().to_vec()));
            if self.failure_at == Some(index) { Err(STORE_ERROR) } else { Ok(()) }
        }

        fn delete(&self, _: &ProtectedSecretRef) -> Result<(), &'static str> {
            self.deletes.set(self.deletes.get() + 1);
            Err(STORE_ERROR)
        }
    }

    #[test]
    fn account_grant_diagnostics_preserve_write_order_result_and_redaction() {
        let person = "1".repeat(64);
        let device = "2".repeat(32);
        let workspace = "3".repeat(32);
        let application = "7".repeat(32);
        let trace = yichen_contracts::TraceContext::root("8".repeat(32), "9".repeat(16)).unwrap();
        let binding = AccountCredentialBinding { person_id: &person, device_id: &device, workspace_id: &workspace };
        let grant = ServerAccountGrant {
            account_name: "never_export_account_name".into(), member_id: "4".repeat(32),
            grant_id: "5".repeat(32), secret: RemoteRegistrationSecret::new("6".repeat(64)).unwrap(),
            credential_generation: 1, expires_at_unix_ms: 100,
        };
        let references = [&grant.member_id, &application].map(|selector| {
            client::credential_reference(&person, &device, &workspace, selector).unwrap().as_str().to_owned()
        });
        let encoded_grant = serde_json::to_vec(&grant).unwrap();
        for failure_at in [Some(0), Some(1), None] {
            let store = RecordingGrantStore { failure_at, writes: RefCell::new(Vec::new()),
                loads: Cell::new(0), deletes: Cell::new(0) };
            let (result, output) = crate::interconnect_debug::capture_records(|| {
                let span = crate::interconnect_debug::Span::new("server.registration_submit");
                crate::interconnect_debug::record_command_trace(&trace.trace_id);
                span.finish(client::persist_account_grant(&binding, &grant, Some(&application), 1,
                    &AccountGrantDiagnosticStore::new(&store)))
            });
            assert_eq!(result, if failure_at.is_some() { Err(STORE_ERROR) } else { Ok(()) });
            let count = if failure_at == Some(0) { 1 } else { 2 };
            let writes = store.writes.borrow();
            assert_eq!(writes.len(), count);
            for (index, (reference, secret)) in writes.iter().enumerate() {
                assert_eq!(reference, &references[index]);
                assert_eq!(secret, &encoded_grant);
            }
            assert_eq!((store.loads.get(), store.deletes.get()), (0, 0));

            let export: serde_json::Value = serde_json::from_str(&output).unwrap();
            let records = export["records"].as_array().unwrap();
            let trace_record = records.iter().find(|record| record["stage"] == "interconnect.command_trace").unwrap();
            assert_eq!(trace_record["trace_id"], trace.trace_id);
            let operation = trace_record["local_operation_id"].as_u64().unwrap();
            assert_ne!(operation, 0);
            assert!(records.iter().all(|record| record["local_operation_id"] == operation));
            let aliases: Vec<_> = records.iter().filter(|record| {
                record["stage"].as_str().unwrap().starts_with("account_grant.")
            }).collect();
            assert_eq!(aliases.len(), count * 2);
            for (index, pair) in aliases.chunks_exact(2).enumerate() {
                let stage = if index == 0 { "account_grant.member.write" } else { "account_grant.application.write" };
                assert_eq!(pair[0]["stage"], stage);
                assert_eq!(pair[1]["stage"], stage);
                assert_eq!(pair[0]["code"], "interconnect.operation_started");
                assert_eq!(pair[1]["code"], if failure_at == Some(index) {
                    STORE_ERROR
                } else {
                    "interconnect.command_returned"
                });
                assert!(pair.iter().all(|record| record["candidate_index"].is_null()
                    && record["target"].is_null() && record["os_error"].is_null()));
            }
            for forbidden in [&person, &device, &workspace, &application, &grant.member_id,
                &grant.grant_id, &grant.account_name, &references[0], &references[1]] {
                assert!(!output.contains(forbidden), "sensitive value in diagnostics");
            }
            assert!(!output.contains(grant.secret.expose()));
        }
    }

    #[test]
    fn account_grant_diagnostics_delegate_load_and_delete_without_records() {
        let store = RecordingGrantStore { failure_at: None, writes: RefCell::new(Vec::new()),
            loads: Cell::new(0), deletes: Cell::new(0) };
        let diagnostic = AccountGrantDiagnosticStore::new(&store);
        let reference = ProtectedSecretRef::new("never.export.reference").unwrap();
        let (_, output) = crate::interconnect_debug::capture_records(|| {
            assert_eq!(diagnostic.load(&reference).err(), Some(STORE_ERROR));
            assert_eq!(diagnostic.delete(&reference), Err(STORE_ERROR));
        });
        assert_eq!((store.loads.get(), store.deletes.get()), (1, 1));
        assert!(store.writes.borrow().is_empty());
        let export: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(export["records"].as_array().unwrap().is_empty());
    }

    #[test]
    fn validated_auth_failure_preserves_native_code_and_diagnostics_boundary() {
        for code in ["server.account_login_required", "remote.request_context_changed"] {
            let failure = typed_response(failure_response(code)).err().expect("typed failure");
            assert_eq!(failure.code(), code);
            assert_eq!(map_error(failure), map_remote_failure(code));
        }
        assert_eq!(map_error(ClientError::Local("remote.read_timeout")), "remote.read_timeout");
    }
}
