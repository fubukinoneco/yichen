use postgres::Client;
use yichen_contracts::ServerLicense;
use yichen_server::{
    PostgresServerStore, ServerInitializationErrorKind, ServerInitializationRecoveryBinding,
    ServerOwnerRecord, ServerWorkspaceRecord, ServerWorkspaceState,
    recover_interrupted_server_activation, verify_server_runtime_binding,
    verify_server_runtime_binding_in_store,
};

use crate::auth::{
    AuthenticatedInterconnectScope, DesktopIdentityState, native_device_principal_id,
};

/// Captured only from the current native identity and original Server records.
/// Deserializing an origin or public account ID can never create this evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedLocalServerCreator {
    identity_epoch: String,
    workspace_id: String,
    server_id: String,
    member_ref: String,
    person_id: String,
    device_id: String,
    source_workspace_id: String,
    native_principal_id: String,
}

impl VerifiedLocalServerCreator {
    pub(crate) fn member_ref(&self) -> &str {
        &self.member_ref
    }
    pub(crate) fn business_account_id(&self) -> &str {
        &self.native_principal_id
    }
    pub(crate) fn formal_person_account_id(&self) -> &str {
        &self.person_id
    }
    pub(crate) fn native_principal_id(&self) -> &str {
        &self.native_principal_id
    }
    #[cfg(test)]
    pub(crate) fn synthetic_for_authority_test() -> Self {
        Self {
            identity_epoch: "synthetic-epoch".to_owned(), workspace_id: "4".repeat(32),
            server_id: "3".repeat(32), member_ref: "5".repeat(32), person_id: "1".repeat(64),
            device_id: "2".repeat(32), source_workspace_id: "native-source".to_owned(),
            native_principal_id: native_device_principal_id(&"1".repeat(64), &"2".repeat(32)).unwrap(),
        }
    }
    pub(crate) fn project_member(&self, member_ref: &str) -> String {
        if member_ref == self.member_ref {
            self.native_principal_id.clone()
        } else {
            member_ref.to_owned()
        }
    }
    pub(crate) fn origin(
        &self,
        identity: &DesktopIdentityState,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<serde_json::Value, &'static str> {
        self.origin_for_version(identity, scope, 1)
    }
    pub(crate) fn origin_v2(
        &self,
        identity: &DesktopIdentityState,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<serde_json::Value, &'static str> {
        self.origin_for_version(identity, scope, 2)
    }
    fn origin_for_version(
        &self,
        identity: &DesktopIdentityState,
        scope: &AuthenticatedInterconnectScope,
        version: u8,
    ) -> Result<serde_json::Value, &'static str> {
        identity.check_interconnect_scope(scope)?;
        if self.identity_epoch != scope.epoch
            || self.person_id != scope.native.owner_person_id
            || self.device_id != scope.native.device_id
            || self.source_workspace_id != scope.native.personal_workspace_id
        {
            return Err("server.owner_authentication_required");
        }
        Ok(
            serde_json::json!({"version":version,"kind":"server","server_id":self.server_id,
            "workspace_id":self.workspace_id,"actor_ref":self.member_ref,
            "verified_native_owner":{"person_id":self.person_id,"device_id":self.device_id,
                "source_workspace_id":self.source_workspace_id,"native_principal_id":self.native_principal_id},
            "source_ref":null}),
        )
    }
}

pub(crate) fn capture_local_server_creator(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    membership: &yichen_server::PostgresMembershipStore,
    workspace_id: &str,
) -> Result<Option<VerifiedLocalServerCreator>, &'static str> {
    identity.check_interconnect_scope(scope)?;
    let owner = membership
        .owner(workspace_id)
        .map_err(|_| "server.owner_unavailable")?;
    if !creator_owner_matches_scope(&owner, scope) {
        return Err("server.owner_authentication_required");
    }
    let member = membership
        .read_owner_principal(&owner)
        .map_err(|_| "server.owner_principal_unavailable")?;
    identity.check_interconnect_scope(scope)?;
    member
        .map(|member| creator_from_member(scope, &owner, &member))
        .transpose()
}

fn creator_owner_matches_scope(
    owner: &ServerOwnerRecord,
    scope: &AuthenticatedInterconnectScope,
) -> bool {
    owner.person_id == scope.native.owner_person_id
        && owner.identity_public_key == scope.identity_public_key
        && owner.device_id == scope.native.device_id
        && owner.device_public_key == scope.device_public_key
}

fn creator_from_member(
    scope: &AuthenticatedInterconnectScope,
    owner: &ServerOwnerRecord,
    member: &yichen_server::ServerMemberRecord,
) -> Result<VerifiedLocalServerCreator, &'static str> {
    if !creator_owner_matches_scope(owner, scope)
        || member.workspace_id != owner.workspace_id
        || member.person_id != owner.person_id
        || member.status != yichen_contracts::ServerMemberStatus::Active
        || member.role != yichen_contracts::ServerMemberRole::Owner
        || member.primary_role_id != "core_administrator"
        || native_device_principal_id(&owner.person_id, &owner.device_id)?
            != scope.native.native_principal_id
    {
        return Err("server.owner_authentication_required");
    }
    Ok(VerifiedLocalServerCreator {
        identity_epoch: scope.epoch.clone(),
        workspace_id: member.workspace_id.clone(),
        server_id: member.server_id.clone(),
        member_ref: member.member_id.clone(),
        person_id: owner.person_id.clone(),
        device_id: owner.device_id.clone(),
        source_workspace_id: scope.native.personal_workspace_id.clone(),
        native_principal_id: scope.native.native_principal_id.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedServerOwnerBinding {
    owner_person_id: String,
    owner_identity_public_key: String,
    owner_device_id: String,
    owner_device_public_key: String,
}

impl OwnedServerOwnerBinding {
    pub(crate) fn from_interconnect_scope(
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Self {
        Self {
            owner_person_id: scope.native.owner_person_id.clone(),
            owner_identity_public_key: scope.identity_public_key.clone(),
            owner_device_id: scope.native.device_id.clone(),
            owner_device_public_key: scope.device_public_key.clone(),
        }
    }

    fn borrowed(&self) -> ServerInitializationRecoveryBinding<'_> {
        ServerInitializationRecoveryBinding {
            owner_person_id: &self.owner_person_id,
            owner_identity_public_key: &self.owner_identity_public_key,
            owner_device_id: &self.owner_device_id,
            owner_device_public_key: &self.owner_device_public_key,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedServerOwnerBinding {
    workspace_id: String,
    server_id: String,
    display_name: String,
    server_public_key: String,
    tls_certificate_sha256: String,
    created_at_unix_ms: u64,
    expires_at_unix_ms: Option<u64>,
}

impl VerifiedServerOwnerBinding {
    pub(crate) fn verify_license(&self, license: &ServerLicense) -> Result<(), &'static str> {
        if self.workspace_id == license.claims.workspace_id
            && self.server_id == license.claims.server_id
            && self.display_name == license.claims.display_name
            && self.server_public_key == license.claims.server_public_key
            && self.tls_certificate_sha256 == license.claims.tls_certificate_sha256
            && self.created_at_unix_ms == license.claims.created_at_unix_ms
            && self.expires_at_unix_ms == license.claims.expires_at_unix_ms
        {
            Ok(())
        } else {
            Err("server.runtime_binding_invalid")
        }
    }
}

pub fn verify_active_records(
    identity: &DesktopIdentityState,
    workspace: &ServerWorkspaceRecord,
    owner: &ServerOwnerRecord,
    license: &ServerLicense,
) -> Result<(), &'static str> {
    with_authenticated_binding(identity, |binding| {
        verify_server_runtime_binding(workspace, owner, license, binding)
    })?;
    if workspace.state != ServerWorkspaceState::Active {
        return Err("server.initialization_incomplete");
    }
    Ok(())
}

pub fn verify_active_client(
    identity: &DesktopIdentityState,
    client: Client,
    license: &ServerLicense,
) -> Result<Client, &'static str> {
    authorize_active_client(identity, client, license).map(|(client, _)| client)
}

pub(crate) fn verify_active_client_with_owner_binding(
    binding: &OwnedServerOwnerBinding,
    client: Client,
    license: &ServerLicense,
) -> Result<Client, &'static str> {
    authorize_active_client_with_owner_binding(binding, client, license).map(|(client, _)| client)
}

pub(crate) fn authorize_active_client(
    identity: &DesktopIdentityState,
    client: Client,
    license: &ServerLicense,
) -> Result<(Client, VerifiedServerOwnerBinding), &'static str> {
    let binding = authenticated_owner_binding(identity)?;
    authorize_active_client_with_owner_binding(&binding, client, license)
}

pub(crate) fn authorize_active_client_with_owner_binding(
    binding: &OwnedServerOwnerBinding,
    client: Client,
    license: &ServerLicense,
) -> Result<(Client, VerifiedServerOwnerBinding), &'static str> {
    let (client, authorization, state) =
        verify_client_binding_with_owner_binding(binding, client, license)?;
    if state != ServerWorkspaceState::Active {
        return Err("server.initialization_incomplete");
    }
    Ok((client, authorization))
}

pub(crate) fn verify_recoverable_client(
    identity: &DesktopIdentityState,
    client: Client,
    license: &ServerLicense,
) -> Result<Client, &'static str> {
    let binding = authenticated_owner_binding(identity)?;
    verify_client_binding_with_owner_binding(&binding, client, license).map(|(client, _, _)| client)
}

fn verify_client_binding_with_owner_binding(
    binding: &OwnedServerOwnerBinding,
    client: Client,
    license: &ServerLicense,
) -> Result<(Client, VerifiedServerOwnerBinding, ServerWorkspaceState), &'static str> {
    let store = PostgresServerStore::new(client);
    let verified = verify_server_runtime_binding_in_store(&store, license, &binding.borrowed())
        .map_err(map_binding_error)?;
    let state = verified.workspace.state;
    let client = store
        .into_client()
        .map_err(|_| "server.runtime_binding_unavailable")?;
    Ok((
        client,
        VerifiedServerOwnerBinding {
            workspace_id: license.claims.workspace_id.clone(),
            server_id: license.claims.server_id.clone(),
            display_name: license.claims.display_name.clone(),
            server_public_key: license.claims.server_public_key.clone(),
            tls_certificate_sha256: license.claims.tls_certificate_sha256.clone(),
            created_at_unix_ms: license.claims.created_at_unix_ms,
            expires_at_unix_ms: license.claims.expires_at_unix_ms,
        },
        state,
    ))
}

pub fn recover_activation(
    identity: &DesktopIdentityState,
    client: Client,
    license: &ServerLicense,
    activated_at_unix_ms: u64,
) -> Result<(Client, VerifiedServerOwnerBinding), &'static str> {
    let store = PostgresServerStore::new(client);
    with_authenticated_binding(identity, |binding| {
        recover_interrupted_server_activation(&store, license, binding, activated_at_unix_ms)
            .map(drop)
    })?;
    let client = store
        .into_client()
        .map_err(|_| "server.runtime_binding_unavailable")?;
    authorize_active_client(identity, client, license)
}

fn with_authenticated_binding<T>(
    identity: &DesktopIdentityState,
    operation: impl FnOnce(
        &ServerInitializationRecoveryBinding<'_>,
    ) -> Result<T, yichen_server::ServerInitializationError>,
) -> Result<T, &'static str> {
    let binding = authenticated_owner_binding(identity)?;
    operation(&binding.borrowed()).map_err(map_binding_error)
}

pub(crate) fn authenticated_owner_binding(
    identity: &DesktopIdentityState,
) -> Result<OwnedServerOwnerBinding, &'static str> {
    identity
        .with_authenticated_owner_initialization_material(|person, device| {
            OwnedServerOwnerBinding {
                owner_person_id: person.person_id().as_str().to_owned(),
                owner_identity_public_key: lower_hex(person.identity_public_key().as_bytes()),
                owner_device_id: device.license().device_id().as_str().to_owned(),
                owner_device_public_key: lower_hex(device.license().device_public_key().as_bytes()),
            }
        })?
        .ok_or("identity.authentication_required")
}

fn map_binding_error(error: yichen_server::ServerInitializationError) -> &'static str {
    match error.kind() {
        ServerInitializationErrorKind::OwnerInvalid => "server.owner_authentication_required",
        ServerInitializationErrorKind::DatabaseFailed => "server.runtime_binding_unavailable",
        _ => "server.runtime_binding_invalid",
    }
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(char::from(DIGITS[usize::from(byte >> 4)]));
        value.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{
        IDENTITY_CONFIRM_BACKUP_COMMAND, IDENTITY_CREATE_COMMAND, IDENTITY_LOGIN_COMMAND,
        IDENTITY_LOGOUT_COMMAND,
    };
    use std::{collections::BTreeMap, sync::Mutex};
    use yichen_contracts::{
        CommandEnvelope, CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest,
        IdentityLoginRequest, IdentityLogoutRequest,
    };
    use yichen_identity::{
        ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
        ProtectedSecretStoreErrorKind, SecretBytes,
    };

    #[derive(Default)]
    struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemorySecrets {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().unwrap();
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }
        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.0.lock().unwrap();
            let bytes = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }
        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .unwrap()
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    fn request<T>(id: &str, command: &str, payload: T) -> CommandEnvelope<T> {
        CommandEnvelope::new(crate::ipc::fresh_trace().unwrap(), id, command, payload).unwrap()
    }

    fn creator_identity() -> (DesktopIdentityState, AuthenticatedInterconnectScope) {
        let nonce = yichen_identity::IdentityCrypto::new()
            .random_identifier::<16>()
            .unwrap();
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.validation/pdi-20261017/owner-native-fixtures")
            .join(lower_hex(&nonce));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let layout = yichen_runtime::DataRootLayout::initialize(
            &std::env::current_exe().unwrap(),
            Some(&root),
        )
        .unwrap();
        let identity = DesktopIdentityState::new_with_secret_store_for_test(
            layout,
            "1".repeat(64),
            Box::<MemorySecrets>::default(),
        );
        assert!(matches!(
            identity
                .handle_create(request(
                    "creator-create",
                    IDENTITY_CREATE_COMMAND,
                    IdentityCreateRequest {
                        account_name: "synthetic-creator".to_owned(),
                        display_name: "Synthetic creator".to_owned(),
                        device_name: "Synthetic device".to_owned(),
                        passphrase: "synthetic fixture passphrase".to_owned()
                    }
                ))
                .unwrap()
                .outcome,
            CommandOutcome::Succeeded { .. }
        ));
        assert!(matches!(
            identity
                .handle_confirm_backup(request(
                    "creator-backup",
                    IDENTITY_CONFIRM_BACKUP_COMMAND,
                    IdentityBackupConfirmRequest {}
                ))
                .unwrap()
                .outcome,
            CommandOutcome::Succeeded { .. }
        ));
        let scope = identity
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        (identity, scope)
    }

    fn creator_records(
        scope: &AuthenticatedInterconnectScope,
    ) -> (ServerOwnerRecord, yichen_server::ServerMemberRecord) {
        let owner = ServerOwnerRecord {
            workspace_id: "2".repeat(32),
            person_id: scope.native.owner_person_id.clone(),
            identity_public_key: scope.identity_public_key.clone(),
            device_id: scope.native.device_id.clone(),
            device_public_key: scope.device_public_key.clone(),
            bound_at_unix_ms: 1,
        };
        let member = yichen_server::ServerMemberRecord {
            member_id: "4".repeat(32),
            workspace_id: owner.workspace_id.clone(),
            server_id: "3".repeat(32),
            person_id: owner.person_id.clone(),
            display_name: "Synthetic legacy creator".to_owned(),
            role: yichen_contracts::ServerMemberRole::Owner,
            primary_role_id: "core_administrator".to_owned(),
            status: yichen_contracts::ServerMemberStatus::Active,
            group_ids: vec!["all_members".to_owned(), "core_administrator".to_owned()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        (owner, member)
    }

    #[test]
    fn native_creator_projection_preserves_legacy_member_ref_and_rejects_epoch_and_record_drift() {
        let (identity, scope) = creator_identity();
        let (owner, member) = creator_records(&scope);
        let creator = creator_from_member(&scope, &owner, &member).unwrap();
        assert_ne!(creator.member_ref(), owner.workspace_id);
        assert_eq!(
            creator.project_member(&member.member_id),
            scope.native.native_principal_id
        );
        assert_eq!(creator.project_member(&"5".repeat(32)), "5".repeat(32));
        let origin = creator.origin(&identity, &scope).unwrap();
        assert_eq!(origin["version"], 1);
        assert_eq!(creator.business_account_id(), scope.native.native_principal_id);
        assert_eq!(creator.formal_person_account_id(), scope.native.owner_person_id);
        let person_origin = creator.origin_v2(&identity, &scope).unwrap();
        assert_eq!(person_origin["version"], 2);
        assert_eq!(person_origin["actor_ref"], member.member_id);
        assert_eq!(person_origin["verified_native_owner"], origin["verified_native_owner"]);
        assert_eq!(origin["actor_ref"], member.member_id);
        assert_eq!(
            origin["verified_native_owner"]["native_principal_id"],
            scope.native.native_principal_id
        );
        for field in ["person", "identity_key", "device", "device_key"] {
            let mut changed = owner.clone();
            match field {
                "person" => changed.person_id = "9".repeat(64),
                "identity_key" => changed.identity_public_key = "9".repeat(64),
                "device" => changed.device_id = "9".repeat(32),
                "device_key" => changed.device_public_key = "9".repeat(64),
                _ => unreachable!(),
            }
            assert!(
                creator_from_member(&scope, &changed, &member).is_err(),
                "owner drift: {field}"
            );
        }
        for field in ["person", "workspace", "status", "role", "primary_role"] {
            let mut changed = member.clone();
            match field {
                "person" => changed.person_id = "9".repeat(64),
                "workspace" => changed.workspace_id = "9".repeat(32),
                "status" => changed.status = yichen_contracts::ServerMemberStatus::Suspended,
                "role" => changed.role = yichen_contracts::ServerMemberRole::Member,
                "primary_role" => changed.primary_role_id = "administrator".to_owned(),
                _ => unreachable!(),
            }
            assert!(
                creator_from_member(&scope, &owner, &changed).is_err(),
                "member drift: {field}"
            );
        }
        identity
            .handle_logout(request(
                "creator-logout",
                IDENTITY_LOGOUT_COMMAND,
                IdentityLogoutRequest {},
            ))
            .unwrap();
        assert!(creator.origin(&identity, &scope).is_err());
        assert!(matches!(
            identity
                .handle_login(request(
                    "creator-login",
                    IDENTITY_LOGIN_COMMAND,
                    IdentityLoginRequest {
                        account_name: "synthetic-creator".to_owned(),
                        passphrase: "synthetic fixture passphrase".to_owned()
                    }
                ))
                .unwrap()
                .outcome,
            CommandOutcome::Succeeded { .. }
        ));
        let renewed = identity
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        assert_eq!(renewed.native, scope.native);
        assert_ne!(renewed.epoch, scope.epoch);
        assert!(creator.origin(&identity, &scope).is_err());
        assert!(
            creator.origin(&identity, &renewed).is_err(),
            "fresh same-person/device scope cannot renew old evidence"
        );
        assert!(
            creator_from_member(&renewed, &owner, &member)
                .unwrap()
                .origin(&identity, &renewed)
                .is_ok()
        );
    }

    fn test_license() -> ServerLicense {
        ServerLicense {
            claims: yichen_contracts::ServerLicenseClaims {
                schema_version: yichen_contracts::SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "1".repeat(32),
                workspace_id: "2".repeat(32),
                display_name: "Bound server".to_owned(),
                server_public_key: "3".repeat(64),
                tls_server_name: "server.test".to_owned(),
                tls_certificate_der_base64: "AA".to_owned(),
                tls_certificate_sha256: "4".repeat(64),
                candidate_addresses: vec!["https://127.0.0.1:39002".to_owned()],
                registration_path: "/v1/registration".to_owned(),
                created_at_unix_ms: 10,
                expires_at_unix_ms: None,
            },
            signature: "5".repeat(128),
        }
    }

    fn token_for(license: &ServerLicense) -> VerifiedServerOwnerBinding {
        VerifiedServerOwnerBinding {
            workspace_id: license.claims.workspace_id.clone(),
            server_id: license.claims.server_id.clone(),
            display_name: license.claims.display_name.clone(),
            server_public_key: license.claims.server_public_key.clone(),
            tls_certificate_sha256: license.claims.tls_certificate_sha256.clone(),
            created_at_unix_ms: license.claims.created_at_unix_ms,
            expires_at_unix_ms: license.claims.expires_at_unix_ms,
        }
    }

    #[test]
    fn binding_keys_use_fixed_lowercase_hex() {
        assert_eq!(lower_hex(&[0x00, 0xab, 0xff]), "00abff");
    }

    #[test]
    fn owned_binding_lends_only_stable_public_identity_fields() {
        let owned = OwnedServerOwnerBinding {
            owner_person_id: "person".to_owned(),
            owner_identity_public_key: "identity-key".to_owned(),
            owner_device_id: "device".to_owned(),
            owner_device_public_key: "device-key".to_owned(),
        };

        let borrowed = owned.borrowed();
        assert_eq!(borrowed.owner_person_id, "person");
        assert_eq!(borrowed.owner_identity_public_key, "identity-key");
        assert_eq!(borrowed.owner_device_id, "device");
        assert_eq!(borrowed.owner_device_public_key, "device-key");
    }

    #[test]
    fn owner_token_allows_endpoint_rotation_but_rejects_immutable_license_drift() {
        let license = test_license();
        let token = token_for(&license);
        let mut endpoint_rotation = license.clone();
        endpoint_rotation.claims.candidate_addresses = vec!["https://127.0.0.1:49002".to_owned()];
        assert!(token.verify_license(&endpoint_rotation).is_ok());

        for drift in ["display", "tls", "created", "expiry"] {
            let mut changed = license.clone();
            match drift {
                "display" => changed.claims.display_name = "Foreign server".to_owned(),
                "tls" => changed.claims.tls_certificate_sha256 = "6".repeat(64),
                "created" => changed.claims.created_at_unix_ms += 1,
                "expiry" => changed.claims.expires_at_unix_ms = Some(99),
                _ => unreachable!(),
            }
            assert_eq!(
                token.verify_license(&changed),
                Err("server.runtime_binding_invalid"),
                "drift: {drift}"
            );
        }
    }
}
