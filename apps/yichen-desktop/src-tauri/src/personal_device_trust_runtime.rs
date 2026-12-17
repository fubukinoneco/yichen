use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    DESKTOP_INTERCONNECT_SCHEMA_VERSION, PERSONAL_DEVICE_TRUST_SCHEMA_VERSION, PdiClientOnlySource,
    PdiClientPresentation, PersonalDeviceApplication, PersonalDeviceApplicationStatus,
    PersonalDeviceApplicationSummary, PersonalDeviceSource, PersonalDeviceSourceKind,
    PersonalDeviceTrustSnapshot, PersonalTrustBundle, PersonalTrustPresentation,
    PersonalTrustedDeviceSummary, PersonalWorkspaceDescriptor,
    PdiHostSourceRefV1, PdiSoftwareSourceRefV1, PdiPersonalRosterAudienceV1, PdiPersonalRosterAuthorizationV1,
    PdiPersonalRosterSourceV1,
    REMOTE_PERSONAL_TRUST_MAX_BUNDLE_BYTES, RemoteHandshakeHello,
};
use yichen_identity::{DeviceLicense, DeviceType, IdentityLocalProfile, PublicSigningKey, RegisteredDevice};
use yichen_interconnect::{
    create_personal_device_revocation, create_personal_device_trust_proof,
    create_personal_workspace_descriptor, merge_personal_trust_bundles,
    personal_device_license_record, verify_pdi_client_presentation,
    verify_personal_trust_bundle_with_local_rejections, verify_personal_workspace_descriptor,
};

use crate::personal_device_trust_store::{PersonalDeviceTrustState, PersonalDeviceTrustStore};

const MAX_APPLICATIONS: usize = 32;

#[cfg(test)]
std::thread_local! {
    static TEST_REQUIRED_TRUST_LOADS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, PartialEq, Eq)]
struct ActivePersonalTrustContext {
    profile: IdentityLocalProfile,
    identity_public_key: PublicSigningKey,
    current_device_id: String,
}

#[derive(Default)]
pub(crate) struct PersonalDeviceTrustRuntime {
    operation: Mutex<()>,
    active: Mutex<Option<ActivePersonalTrustContext>>,
    mutation_epoch: AtomicU64,
}

pub(crate) enum PersonalTrustHostDecision {
    Trusted(PersonalTrustBundle),
    ApprovalRequired {
        application_id: String,
        requested_at_unix_ms: u64,
    },
}

pub(crate) enum PersonalPdiHostDecision {
    Trusted(AuthenticatedPersonalAuthority),
    ApprovalRequired {
        application_id: String,
        requested_at_unix_ms: u64,
    },
}

/// Created only after native license, source, proof and current trust checks.
/// This is deliberately neither Serialize nor Deserialize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthenticatedPersonalAuthority {
    host_person_id: String,
    host_device_id: String,
    host_workspace_id: String,
    person_id: String,
    device_id: String,
    device_type: DeviceType,
    device_public_key: String,
    source_workspace_id: String,
    source_kind: PersonalDeviceSourceKind,
    descriptor_id: Option<String>,
    trust_generation: u64,
    handshake_sequence: u64,
}

impl AuthenticatedPersonalAuthority {
    pub(crate) fn host_person_id(&self) -> &str {
        &self.host_person_id
    }
    pub(crate) fn host_device_id(&self) -> &str {
        &self.host_device_id
    }
    pub(crate) fn host_workspace_id(&self) -> &str {
        &self.host_workspace_id
    }
    pub(crate) fn person_id(&self) -> &str {
        &self.person_id
    }
    pub(crate) fn device_id(&self) -> &str {
        &self.device_id
    }
    pub(crate) const fn device_type(&self) -> DeviceType {
        self.device_type
    }
    pub(crate) fn device_public_key(&self) -> &str {
        &self.device_public_key
    }
    pub(crate) fn source_workspace_id(&self) -> &str {
        &self.source_workspace_id
    }
    pub(crate) const fn source_kind(&self) -> PersonalDeviceSourceKind {
        self.source_kind
    }
    pub(crate) const fn trust_generation(&self) -> u64 {
        self.trust_generation
    }
    pub(crate) const fn handshake_sequence(&self) -> u64 {
        self.handshake_sequence
    }
}

pub(crate) struct PersonalSessionAuthorizationGuard<'a> {
    _operation: std::sync::MutexGuard<'a, ()>,
    current_authority: AuthenticatedPersonalAuthority,
}

/// Verified outside identity/SQL commit guards, and valid only until this exact
/// runtime begins another trust/context mutation. Never deserialized from wire.
pub(crate) struct PreparedPersonalSessionAuthorization<'runtime> {
    runtime: &'runtime PersonalDeviceTrustRuntime,
    context: ActivePersonalTrustContext,
    mutation_epoch: u64,
    current_authority: AuthenticatedPersonalAuthority,
}

pub(crate) struct PreparedPersonalSourceProjectionRead<'runtime> {
    runtime: &'runtime PersonalDeviceTrustRuntime,
    context: ActivePersonalTrustContext,
    mutation_epoch: u64,
    source: PdiSoftwareSourceRefV1,
}

impl PreparedPersonalSourceProjectionRead<'_> {
    pub(crate) fn source_ref(&self) -> &PdiSoftwareSourceRefV1 { &self.source }
}

pub(crate) struct PersonalSourceProjectionReadGuard<'a> {
    _operation: std::sync::MutexGuard<'a, ()>,
}

pub(crate) struct PreparedPersonalRosterProjectionRead<'runtime> {
    runtime: &'runtime PersonalDeviceTrustRuntime,
    context: ActivePersonalTrustContext,
    mutation_epoch: u64,
    sources: Vec<PdiPersonalRosterSourceV1>,
}

impl PreparedPersonalRosterProjectionRead<'_> {
    pub(crate) fn sources(&self) -> &[PdiPersonalRosterSourceV1] { &self.sources }
}

impl PreparedPersonalSessionAuthorization<'_> {
    pub(crate) const fn current_authority(&self) -> &AuthenticatedPersonalAuthority {
        &self.current_authority
    }
}

impl PersonalSessionAuthorizationGuard<'_> {
    pub(crate) const fn current_authority(&self) -> &AuthenticatedPersonalAuthority {
        &self.current_authority
    }
}

pub(crate) struct VerifiedPersonalPeer<'a> {
    license: &'a DeviceLicense,
}

impl VerifiedPersonalPeer<'_> {
    pub(crate) const fn license(&self) -> &DeviceLicense {
        self.license
    }
}

impl PersonalDeviceTrustRuntime {
    pub(crate) fn deactivate(&self) -> Result<(), &'static str> {
        let _guard = self.lock_mutation()?;
        self.active
            .lock()
            .map_err(|_| "personal.trust_runtime_unavailable")?
            .take();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn activate(
        &self,
        profile: &IdentityLocalProfile,
        identity_public_key: PublicSigningKey,
        device: &RegisteredDevice,
        workspace_id: &str,
        display_name: &str,
        tls_certificate_der: &[u8],
        tls_certificate_sha256: &str,
        candidate_addresses: Vec<String>,
        now_unix_ms: u64,
    ) -> Result<PersonalTrustPresentation, &'static str> {
        let _guard = self.lock_mutation()?;
        let store = PersonalDeviceTrustStore::for_profile(profile).map_err(map_store_error)?;
        let loaded = store.load(&identity_public_key).map_err(map_store_error)?;
        let license = personal_device_license_record(device.license())
            .map_err(|_| "personal.trust_device_license_invalid")?;
        let revision = loaded
            .as_ref()
            .and_then(|state| latest_descriptor_for_device(state.bundle(), &license.device_id))
            .map_or(1, |descriptor| {
                if descriptor.claims.workspace_id == workspace_id
                    && descriptor.claims.display_name == display_name
                    && descriptor.claims.tls_certificate_sha256 == tls_certificate_sha256
                    && descriptor.claims.candidate_addresses == candidate_addresses
                {
                    descriptor.claims.revision
                } else {
                    descriptor.claims.revision.saturating_add(1)
                }
            });
        let descriptor = if let Some(existing) = loaded
            .as_ref()
            .and_then(|state| latest_descriptor_for_device(state.bundle(), &license.device_id))
            .filter(|existing| {
                existing.claims.workspace_id == workspace_id
                    && existing.claims.display_name == display_name
                    && existing.claims.tls_certificate_sha256 == tls_certificate_sha256
                    && existing.claims.candidate_addresses == candidate_addresses
            }) {
            existing.clone()
        } else {
            create_personal_workspace_descriptor(
                device,
                workspace_id,
                display_name,
                tls_certificate_der,
                tls_certificate_sha256,
                candidate_addresses,
                revision,
                now_unix_ms,
            )
            .map_err(|_| "personal.workspace_descriptor_invalid")?
        };

        let mut state = match loaded {
            Some(state) => state,
            None => PersonalDeviceTrustState::new(
                PersonalTrustBundle {
                    schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                    person_id: license.person_id.clone(),
                    trust_root_device_id: license.device_id.clone(),
                    device_licenses: vec![license.clone()],
                    proofs: Vec::new(),
                    revocations: Vec::new(),
                    workspace_descriptors: vec![descriptor.clone()],
                },
                Vec::new(),
            )
            .map_err(map_store_error)?,
        };
        let mut bundle = state.bundle().clone();
        insert_license(&mut bundle, license)?;
        insert_descriptor(&mut bundle, descriptor.clone());
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle.clone());
        let state = store
            .save(&identity_public_key, state)
            .map_err(map_store_error)?;
        *self
            .active
            .lock()
            .map_err(|_| "personal.trust_runtime_unavailable")? =
            Some(ActivePersonalTrustContext {
                profile: profile.clone(),
                identity_public_key,
                current_device_id: device.license().device_id().as_str().to_owned(),
            });
        Ok(PersonalTrustPresentation {
            workspace_descriptor: descriptor,
            trust_bundle: Some(state.bundle().clone()),
        })
    }

    pub(crate) fn presentation(&self) -> Result<PersonalTrustPresentation, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context()?;
        let state = load_required(&context)?;
        let descriptor = latest_descriptor_for_device(state.bundle(), &context.current_device_id)
            .ok_or("personal.workspace_descriptor_unavailable")?
            .clone();
        Ok(PersonalTrustPresentation {
            workspace_descriptor: descriptor,
            trust_bundle: Some(state.bundle().clone()),
        })
    }

    pub(crate) fn current_application_id(
        &self,
        expected_profile: &IdentityLocalProfile,
    ) -> Result<String, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let license = state
            .bundle()
            .device_licenses
            .iter()
            .find(|license| license.device_id == context.current_device_id)
            .ok_or("personal.trust_device_license_invalid")?;
        Ok(stable_application_id(
            &license.device_id,
            &license.device_public_key,
        ))
    }

    pub(crate) fn current_device_id(
        &self,
        expected_profile: &IdentityLocalProfile,
    ) -> Result<String, &'static str> {
        Ok(self
            .context_for_profile(expected_profile)?
            .current_device_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn authenticate_presented_device(
        &self,
        expected_host_identity: &PublicSigningKey,
        expected_host_device_id: &str,
        expected_host_workspace_id: &str,
        device_license: &DeviceLicense,
        presentation: &PersonalTrustPresentation,
        now_unix_ms: u64,
        prove_key_possession: impl FnOnce(&VerifiedPersonalPeer<'_>) -> Result<(), &'static str>,
    ) -> Result<PersonalTrustHostDecision, &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context()?;
        if context.identity_public_key != *expected_host_identity
            || context.current_device_id != expected_host_device_id
            || context.profile.personal_workspace_id() != expected_host_workspace_id
        {
            return Err("personal.trust_context_changed");
        }
        let peer = validate_presentation(&context, device_license, presentation)?;
        // Keep this proof and admission under the same identity/trust operation fence.
        prove_key_possession(&peer)?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = store
            .load(&context.identity_public_key)
            .map_err(map_store_error)?
            .ok_or("personal.trust_store_uninitialized")?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if !verified.is_device_trusted(&context.current_device_id) {
            return Err("personal.trust_current_device_not_approved");
        }
        let device_id = device_license.device_id().as_str();
        if !verified.is_device_trusted(device_id) {
            let application = application_from_presentation(
                device_license,
                presentation.workspace_descriptor.clone(),
                verified.is_locally_rejected(device_id),
                now_unix_ms,
                state.applications(),
            )?;
            let mut applications = state.applications().to_vec();
            applications.retain(|existing| existing.application_id != application.application_id);
            applications.push(application.clone());
            trim_applications(&mut applications);
            state.replace_applications(applications);
            store
                .save(&context.identity_public_key, state)
                .map_err(map_store_error)?;
            return Ok(PersonalTrustHostDecision::ApprovalRequired {
                application_id: application.application_id,
                requested_at_unix_ms: application.requested_at_unix_ms,
            });
        }

        let mut bundle = state.bundle().clone();
        if let Some(incoming) = &presentation.trust_bundle {
            if incoming.trust_root_device_id == bundle.trust_root_device_id {
                bundle = merge_personal_trust_bundles(
                    &bundle,
                    incoming,
                    &context.identity_public_key,
                    state.locally_rejected_device_ids(),
                )
                .map_err(|_| "personal.trust_bundle_merge_failed")?;
            } else {
                validate_isolated_bootstrap(incoming, &context.identity_public_key, device_id)?;
            }
        }
        insert_license(
            &mut bundle,
            personal_device_license_record(device_license)
                .map_err(|_| "personal.trust_device_license_invalid")?,
        )?;
        insert_descriptor(&mut bundle, presentation.workspace_descriptor.clone());
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle.clone());
        let mut applications = state.applications().to_vec();
        applications.retain(|application| application.device_license.device_id != device_id);
        state.replace_applications(applications);
        let state = store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if !verified.is_device_trusted(&context.current_device_id)
            || !verified.is_device_trusted(device_id)
        {
            return Err("personal.trust_device_revoked");
        }
        Ok(PersonalTrustHostDecision::Trusted(state.bundle().clone()))
    }

    pub(crate) fn is_trusted_device(&self, device_id: &str) -> Result<bool, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context()?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        Ok(verified.is_device_trusted(&context.current_device_id)
            && verified.is_device_trusted(device_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn authenticate_client_only(
        &self,
        expected_host_identity: &PublicSigningKey,
        expected_host_device_id: &str,
        expected_host_workspace_id: &str,
        hello: &RemoteHandshakeHello,
        presentation: &PdiClientPresentation,
        now_unix_ms: u64,
        prove_key_possession: impl FnOnce(&VerifiedPersonalPeer<'_>) -> Result<(), &'static str>,
    ) -> Result<PersonalPdiHostDecision, &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context()?;
        ensure_host_context(
            &context,
            expected_host_identity,
            expected_host_device_id,
            expected_host_workspace_id,
        )?;
        let client = verify_pdi_client_presentation(
            &context.identity_public_key,
            expected_host_device_id,
            expected_host_workspace_id,
            hello,
            presentation,
            now_unix_ms,
        )?;
        let peer = VerifiedPersonalPeer {
            license: client.license(),
        };
        prove_key_possession(&peer)?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if !verified.is_device_trusted(&context.current_device_id) {
            return Err("personal.trust_current_device_not_approved");
        }
        let claims = &client.source().client_credential.claims;
        let source_already_approved =
            state.client_only_sources().iter().any(|existing| {
                let existing = &existing.client_credential.claims;
                existing.device_id == claims.device_id
                    && existing.device_public_key == claims.device_public_key
                    && existing.source_workspace_id == claims.source_workspace_id
            }) || latest_descriptor_for_device(state.bundle(), &claims.device_id).is_some_and(
                |descriptor| {
                    descriptor.claims.workspace_id == claims.source_workspace_id
                        && descriptor.claims.owner_device_public_key == claims.device_public_key
                },
            );
        if !verified.is_device_trusted(&claims.device_id) || !source_already_approved {
            let application = application_from_client_only(
                client.license(),
                client.source().clone(),
                verified.is_locally_rejected(&claims.device_id),
                now_unix_ms,
                state.applications(),
            )?;
            let mut applications = state.applications().to_vec();
            applications.retain(|existing| existing.application_id != application.application_id);
            applications.push(application.clone());
            trim_applications(&mut applications);
            state.replace_applications(applications);
            store
                .save(&context.identity_public_key, state)
                .map_err(map_store_error)?;
            return Ok(PersonalPdiHostDecision::ApprovalRequired {
                application_id: application.application_id,
                requested_at_unix_ms: application.requested_at_unix_ms,
            });
        }
        let mut bundle = state.bundle().clone();
        insert_license(
            &mut bundle,
            personal_device_license_record(client.license())
                .map_err(|_| "personal.trust_device_license_invalid")?,
        )?;
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle);
        state.replace_client_only_source(client.source().clone());
        let mut applications = state.applications().to_vec();
        applications.retain(|application| application.device_license.device_id != claims.device_id);
        state.replace_applications(applications);
        let handshake_sequence = state
            .record_authenticated_handshake(
                &claims.device_id,
                &claims.source_workspace_id,
                &hello.handshake_id,
            )
            .map_err(map_store_error)?;
        let state = store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        let authority = authority_for_source(
            &context,
            &state,
            client.license(),
            &claims.source_workspace_id,
            PersonalDeviceSourceKind::ClientOnlySource,
            None,
            handshake_sequence,
        )?;
        Ok(PersonalPdiHostDecision::Trusted(authority))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn capture_listener_authority(
        &self,
        expected_host_identity: &PublicSigningKey,
        expected_host_device_id: &str,
        expected_host_workspace_id: &str,
        license: &DeviceLicense,
        presentation: &PersonalTrustPresentation,
        negotiated_pdi_capabilities: &[String],
        handshake_id: &str,
    ) -> Result<AuthenticatedPersonalAuthority, &'static str> {
        yichen_contracts::validate_pdi_client_capabilities(negotiated_pdi_capabilities)
            .map_err(|_| "remote.unsupported_operation")?;
        let _guard = self.lock_mutation()?;
        let context = self.context()?;
        ensure_host_context(
            &context,
            expected_host_identity,
            expected_host_device_id,
            expected_host_workspace_id,
        )?;
        validate_presentation(&context, license, presentation)?;
        let mut state = load_required(&context)?;
        let descriptor = &presentation.workspace_descriptor;
        if latest_descriptor_for_device(state.bundle(), license.device_id().as_str())
            != Some(descriptor)
        {
            return Err("personal.workspace_descriptor_untrusted");
        }
        // Validate before advancing the source-issued durable sequence.
        authority_for_source(
            &context,
            &state,
            license,
            &descriptor.claims.workspace_id,
            PersonalDeviceSourceKind::ListenerDescriptor,
            Some(descriptor.claims.descriptor_id.clone()),
            1,
        )?;
        let sequence = state
            .record_authenticated_handshake(
                license.device_id().as_str(),
                &descriptor.claims.workspace_id,
                handshake_id,
            )
            .map_err(map_store_error)?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let state = store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        authority_for_source(
            &context,
            &state,
            license,
            &descriptor.claims.workspace_id,
            PersonalDeviceSourceKind::ListenerDescriptor,
            Some(descriptor.claims.descriptor_id.clone()),
            sequence,
        )
    }

    pub(crate) fn prepare_source_projection_read<'runtime>(
        &'runtime self,
        expected_profile: &IdentityLocalProfile,
        host: &PdiHostSourceRefV1,
        source: &PdiSoftwareSourceRefV1,
    ) -> Result<PreparedPersonalSourceProjectionRead<'runtime>, &'static str> {
        host.validate().map_err(|_| "workspace.source_mismatch")?;
        source.validate().map_err(|_| "workspace.source_mismatch")?;
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        if host.person_id != context.profile.person_id().as_str() || host.device_id != context.current_device_id
            || host.source_workspace_id != context.profile.personal_workspace_id() || source.person_id != host.person_id {
            return Err("personal.trust_context_changed");
        }
        let state = load_required(&context)?;
        let verified = state.verified_bundle(&context.identity_public_key).map_err(map_store_error)?;
        if !verified.is_device_trusted(&context.current_device_id) || !verified.is_device_trusted(&source.device_id) {
            return Err("personal.trust_device_revoked");
        }
        let is_native_self = source.device_id == host.device_id && source.source_workspace_id == host.source_workspace_id;
        if !is_native_self {
            let sequence = state.authenticated_handshake_sequence(&source.device_id,&source.source_workspace_id)
                .ok_or("personal.trust_source_changed")?;
            let record = state.bundle().device_licenses.iter().find(|record|
                record.person_id == source.person_id && record.device_id == source.device_id)
                .ok_or("personal.trust_device_revoked")?;
            let license = decode_license(record,&context.identity_public_key)?;
            let descriptor = latest_descriptor_for_device(state.bundle(),&source.device_id)
                .filter(|descriptor| descriptor.claims.workspace_id == source.source_workspace_id);
            let (kind,descriptor_id) = if let Some(descriptor) = descriptor {
                (PersonalDeviceSourceKind::ListenerDescriptor,Some(descriptor.claims.descriptor_id.clone()))
            } else {(PersonalDeviceSourceKind::ClientOnlySource,None)};
            authority_for_source(&context,&state,&license,&source.source_workspace_id,kind,descriptor_id,sequence)?;
        }
        Ok(PreparedPersonalSourceProjectionRead {runtime:self,context,
            mutation_epoch:self.mutation_epoch.load(Ordering::Acquire),source:source.clone()})
    }

    /// Read-only source fence. It neither creates nor returns a session authority.
    pub(crate) fn enter_source_projection_read<'a>(
        &'a self,
        prepared: &PreparedPersonalSourceProjectionRead<'_>,
    ) -> Result<PersonalSourceProjectionReadGuard<'a>, &'static str> {
        self.enter_projection_read_basis(prepared.runtime,&prepared.context,prepared.mutation_epoch)
    }

    pub(crate) fn enter_roster_projection_read<'a>(
        &'a self, prepared: &PreparedPersonalRosterProjectionRead<'_>,
    ) -> Result<PersonalSourceProjectionReadGuard<'a>, &'static str> {
        self.enter_projection_read_basis(prepared.runtime,&prepared.context,prepared.mutation_epoch)
    }

    fn enter_projection_read_basis<'a>(
        &'a self, runtime: &Self, context: &ActivePersonalTrustContext, mutation_epoch: u64,
    ) -> Result<PersonalSourceProjectionReadGuard<'a>, &'static str> {
        let guard = self.operation.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "personal.trust_operation_busy",
            std::sync::TryLockError::Poisoned(_) => "personal.trust_runtime_unavailable",
        })?;
        if !std::ptr::eq(self,runtime) || self.mutation_epoch.load(Ordering::Acquire) != mutation_epoch {
            return Err("personal.trust_context_changed");
        }
        let active = self.active.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "personal.trust_operation_busy",
            std::sync::TryLockError::Poisoned(_) => "personal.trust_runtime_unavailable",
        })?;
        if active.as_ref() != Some(context) { return Err("personal.trust_context_changed"); }
        Ok(PersonalSourceProjectionReadGuard {_operation:guard})
    }

    pub(crate) fn authorize_personal_session(
        &self,
        authority: &AuthenticatedPersonalAuthority,
    ) -> Result<AuthenticatedPersonalAuthority, &'static str> {
        self.with_authorized_personal_session(authority, |current| Ok(current.clone()))
    }

    /// Compatibility wrapper for callers not already holding an identity commit
    /// guard. Preparation performs bounded store I/O before the memory fence.
    pub(crate) fn with_authorized_personal_session<T>(
        &self,
        authority: &AuthenticatedPersonalAuthority,
        operation: impl FnOnce(&AuthenticatedPersonalAuthority) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let prepared = self.prepare_personal_session_authorization(authority)?;
        let guard = self.enter_authorized_personal_session(&prepared)?;
        operation(guard.current_authority())
    }

    pub(crate) fn prepare_personal_session_authorization<'runtime>(
        &'runtime self,
        authority: &AuthenticatedPersonalAuthority,
    ) -> Result<PreparedPersonalSessionAuthorization<'runtime>, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context()?;
        if context.profile.person_id().as_str() != authority.host_person_id
            || context.current_device_id != authority.host_device_id
            || context.profile.personal_workspace_id() != authority.host_workspace_id
        {
            return Err("personal.trust_context_changed");
        }
        let state = load_required(&context)?;
        if state
            .authenticated_handshake_sequence(&authority.device_id, &authority.source_workspace_id)
            != Some(authority.handshake_sequence)
        {
            return Err("personal.trust_handshake_superseded");
        }
        let record = state
            .bundle()
            .device_licenses
            .iter()
            .find(|record| {
                record.person_id == authority.person_id
                    && record.device_id == authority.device_id
                    && record.device_public_key == authority.device_public_key
            })
            .ok_or("personal.trust_device_revoked")?;
        let license = decode_license(record, &context.identity_public_key)?;
        let current = authority_for_source(
            &context,
            &state,
            &license,
            &authority.source_workspace_id,
            authority.source_kind,
            authority.descriptor_id.clone(),
            authority.handshake_sequence,
        )?;
        Ok(PreparedPersonalSessionAuthorization {
            runtime: self,
            context,
            mutation_epoch: self.mutation_epoch.load(Ordering::Acquire),
            current_authority: current,
        })
    }

    /// Pure memory admission: never load trust files, decode licenses or verify
    /// signatures while an identity/SQL commit guard is held.
    pub(crate) fn enter_authorized_personal_session<'a>(
        &'a self,
        prepared: &PreparedPersonalSessionAuthorization<'_>,
    ) -> Result<PersonalSessionAuthorizationGuard<'a>, &'static str> {
        let guard = self.operation.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "personal.trust_operation_busy",
            std::sync::TryLockError::Poisoned(_) => "personal.trust_runtime_unavailable",
        })?;
        if !std::ptr::eq(self, prepared.runtime)
            || self.mutation_epoch.load(Ordering::Acquire) != prepared.mutation_epoch
        {
            return Err("personal.trust_context_changed");
        }
        let active = self.active.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "personal.trust_operation_busy",
            std::sync::TryLockError::Poisoned(_) => "personal.trust_runtime_unavailable",
        })?;
        if active.as_ref() != Some(&prepared.context) {
            return Err("personal.trust_context_changed");
        }
        Ok(PersonalSessionAuthorizationGuard {
            _operation: guard,
            current_authority: prepared.current_authority.clone(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn revalidate_same_root_session(
        &self,
        expected_host_identity: &PublicSigningKey,
        expected_host_device_id: &str,
        expected_host_workspace_id: &str,
        person_id: &str,
        device_id: &str,
        device_public_key: &str,
    ) -> Result<u64, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context()?;
        ensure_host_context(
            &context,
            expected_host_identity,
            expected_host_device_id,
            expected_host_workspace_id,
        )?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if person_id != context.profile.person_id().as_str()
            || !verified.is_device_trusted(&context.current_device_id)
            || !verified.is_device_trusted(device_id)
            || !state.bundle().device_licenses.iter().any(|record| {
                record.person_id == person_id
                    && record.device_id == device_id
                    && record.device_public_key == device_public_key
            })
        {
            return Err("personal.trust_device_revoked");
        }
        Ok(state.generation())
    }

    pub(crate) fn accept_remote_bundle(
        &self,
        incoming: &PersonalTrustBundle,
    ) -> Result<(), &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context()?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = store
            .load(&context.identity_public_key)
            .map_err(map_store_error)?
            .ok_or("personal.trust_store_uninitialized")?;
        let bundle = if state.bundle().trust_root_device_id == incoming.trust_root_device_id {
            merge_personal_trust_bundles(
                state.bundle(),
                incoming,
                &context.identity_public_key,
                state.locally_rejected_device_ids(),
            )
            .map_err(|_| "personal.trust_bundle_merge_failed")?
        } else {
            validate_isolated_bootstrap(
                state.bundle(),
                &context.identity_public_key,
                &context.current_device_id,
            )?;
            let verified = verify_personal_trust_bundle_with_local_rejections(
                incoming,
                &context.identity_public_key,
                state.locally_rejected_device_ids(),
            )
            .map_err(|_| "personal.trust_bundle_invalid")?;
            if !verified.is_device_trusted(&context.current_device_id) {
                return Err("personal.trust_current_device_not_approved");
            }
            incoming.clone()
        };
        let mut bundle = bundle;
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle);
        store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        Ok(())
    }

    pub(crate) fn approve(
        &self,
        expected_profile: &IdentityLocalProfile,
        application_id: &str,
        issuer: &RegisteredDevice,
        now_unix_ms: u64,
    ) -> Result<String, &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context_for_profile(expected_profile)?;
        if issuer.license().device_id().as_str() != context.current_device_id {
            return Err("personal.trust_issuer_mismatch");
        }
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = store
            .load(&context.identity_public_key)
            .map_err(map_store_error)?
            .ok_or("personal.trust_store_uninitialized")?;
        let application = state
            .applications()
            .iter()
            .find(|application| application.application_id == application_id)
            .cloned()
            .ok_or("personal.device_application_not_found")?;
        let target = decode_license(&application.device_license, &context.identity_public_key)?;
        let supersedes = state
            .bundle()
            .revocations
            .iter()
            .filter(|revocation| {
                revocation.claims.target_device_id == application.device_license.device_id
            })
            .map(|revocation| revocation.claims.revocation_id.clone())
            .collect();
        let proof = create_personal_device_trust_proof(issuer, &target, supersedes, now_unix_ms)
            .map_err(|_| "personal.device_approval_failed")?;
        let mut bundle = state.bundle().clone();
        insert_license(&mut bundle, application.device_license.clone())?;
        match application
            .source()
            .map_err(|_| "personal.device_application_invalid")?
        {
            PersonalDeviceSource::ListenerDescriptor(descriptor) => {
                insert_descriptor(&mut bundle, descriptor.clone())
            }
            PersonalDeviceSource::ClientOnlySource(source) => {
                state.replace_client_only_source(source.clone())
            }
        }
        bundle.proofs.push(proof);
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle);
        let mut rejected = state.locally_rejected_device_ids().to_vec();
        rejected.retain(|device_id| device_id != &application.device_license.device_id);
        state.replace_local_rejections(rejected);
        let mut applications = state.applications().to_vec();
        applications.retain(|candidate| candidate.application_id != application_id);
        state.replace_applications(applications);
        store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        Ok(application.device_license.device_id)
    }

    pub(crate) fn reject(
        &self,
        expected_profile: &IdentityLocalProfile,
        application_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context_for_profile(expected_profile)?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = store
            .load(&context.identity_public_key)
            .map_err(map_store_error)?
            .ok_or("personal.trust_store_uninitialized")?;
        let mut applications = state.applications().to_vec();
        let application = applications
            .iter_mut()
            .find(|application| application.application_id == application_id)
            .ok_or("personal.device_application_not_found")?;
        application.status = PersonalDeviceApplicationStatus::Rejected;
        application.updated_at_unix_ms = now_unix_ms;
        let device_id = application.device_license.device_id.clone();
        state.replace_applications(applications);
        let mut rejected = state.locally_rejected_device_ids().to_vec();
        rejected.push(device_id);
        state.replace_local_rejections(rejected);
        store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        Ok(())
    }

    pub(crate) fn revoke(
        &self,
        expected_profile: &IdentityLocalProfile,
        device_id: &str,
        issuer: &RegisteredDevice,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        let _guard = self.lock_mutation()?;
        let context = self.context_for_profile(expected_profile)?;
        let store =
            PersonalDeviceTrustStore::for_profile(&context.profile).map_err(map_store_error)?;
        let mut state = store
            .load(&context.identity_public_key)
            .map_err(map_store_error)?
            .ok_or("personal.trust_store_uninitialized")?;
        if device_id == state.bundle().trust_root_device_id
            || device_id == context.current_device_id
        {
            return Err("personal.trust_root_cannot_be_revoked");
        }
        let record = state
            .bundle()
            .device_licenses
            .iter()
            .find(|record| record.device_id == device_id)
            .ok_or("personal.trusted_device_not_found")?;
        let target = decode_license(record, &context.identity_public_key)?;
        let proof_ids = state
            .bundle()
            .proofs
            .iter()
            .filter(|proof| proof.claims.target_device_id == device_id)
            .map(|proof| proof.claims.proof_id.clone())
            .collect::<Vec<_>>();
        if proof_ids.is_empty() {
            return Err("personal.trusted_device_not_found");
        }
        let revocation = create_personal_device_revocation(issuer, &target, proof_ids, now_unix_ms)
            .map_err(|_| "personal.device_revocation_failed")?;
        let mut bundle = state.bundle().clone();
        bundle.revocations.push(revocation);
        compact_and_sort(&mut bundle);
        ensure_bundle_wire_size(&bundle)?;
        state.replace_bundle(bundle);
        let mut rejected = state.locally_rejected_device_ids().to_vec();
        rejected.push(device_id.to_owned());
        state.replace_local_rejections(rejected);
        store
            .save(&context.identity_public_key, state)
            .map_err(map_store_error)?;
        Ok(())
    }

    pub(crate) fn snapshot(
        &self,
        expected_profile: &IdentityLocalProfile,
    ) -> Result<PersonalDeviceTrustSnapshot, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        let applications = state
            .applications()
            .iter()
            .map(|application| {
                let (workspace_id, workspace_display_name, source_kind) = match application
                    .source()
                    .map_err(|_| "personal.device_application_invalid")?
                {
                    PersonalDeviceSource::ListenerDescriptor(descriptor) => (
                        descriptor.claims.workspace_id.clone(),
                        descriptor.claims.display_name.clone(),
                        PersonalDeviceSourceKind::ListenerDescriptor,
                    ),
                    PersonalDeviceSource::ClientOnlySource(source) => (
                        source.client_credential.claims.source_workspace_id.clone(),
                        application.device_license.device_name.clone(),
                        PersonalDeviceSourceKind::ClientOnlySource,
                    ),
                };
                Ok(PersonalDeviceApplicationSummary {
                    application_id: application.application_id.clone(),
                    device_id: application.device_license.device_id.clone(),
                    device_name: application.device_license.device_name.clone(),
                    workspace_id,
                    workspace_display_name,
                    source_kind,
                    status: application.status,
                    requested_at_unix_ms: application.requested_at_unix_ms,
                    updated_at_unix_ms: application.updated_at_unix_ms,
                })
            })
            .collect::<Result<Vec<_>, &'static str>>()?;
        let mut trusted_devices = Vec::new();
        for license in &state.bundle().device_licenses {
            if !verified.is_device_trusted(&license.device_id) {
                continue;
            }
            let descriptor = latest_descriptor_for_device(state.bundle(), &license.device_id);
            let client_source = state
                .client_only_sources()
                .iter()
                .find(|source| source.client_credential.claims.device_id == license.device_id);
            let (workspace_id, workspace_display_name, source_kind, reachable) =
                if let Some(descriptor) = descriptor {
                    (
                        descriptor.claims.workspace_id.clone(),
                        descriptor.claims.display_name.clone(),
                        PersonalDeviceSourceKind::ListenerDescriptor,
                        true,
                    )
                } else {
                    (
                        client_source
                            .map(|source| {
                                source.client_credential.claims.source_workspace_id.clone()
                            })
                            .unwrap_or_default(),
                        license.device_name.clone(),
                        PersonalDeviceSourceKind::ClientOnlySource,
                        false,
                    )
                };
            trusted_devices.push(PersonalTrustedDeviceSummary {
                device_id: license.device_id.clone(),
                device_name: license.device_name.clone(),
                workspace_id,
                workspace_display_name,
                source_kind,
                is_current_device: license.device_id == context.current_device_id,
                is_trust_root: license.device_id == state.bundle().trust_root_device_id,
                can_revoke: personal_device_can_revoke(
                    &license.device_id,
                    &context.current_device_id,
                    &state.bundle().trust_root_device_id,
                ),
                reachable,
            });
        }
        Ok(PersonalDeviceTrustSnapshot {
            schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
            generation: state.generation(),
            applications,
            trusted_devices,
        })
    }

    pub(crate) fn roster_sources(
        &self,
        expected_profile: &IdentityLocalProfile,
        host: &PdiHostSourceRefV1,
        audience: PdiPersonalRosterAudienceV1,
    ) -> Result<Vec<PdiPersonalRosterSourceV1>, &'static str> {
        Ok(self.prepare_roster_projection_read(expected_profile,host,audience)?.sources)
    }

    pub(crate) fn prepare_roster_projection_read<'runtime>(
        &'runtime self,
        expected_profile: &IdentityLocalProfile,
        host: &PdiHostSourceRefV1,
        audience: PdiPersonalRosterAudienceV1,
    ) -> Result<PreparedPersonalRosterProjectionRead<'runtime>, &'static str> {
        host.validate().map_err(|_| "workspace.source_mismatch")?;
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let verified = state.verified_bundle(&context.identity_public_key).map_err(map_store_error)?;
        if state.bundle().person_id != host.person_id || context.current_device_id != host.device_id
            || context.profile.personal_workspace_id()!=host.source_workspace_id {
            return Err("workspace.source_mismatch");
        }
        let mut sources = state.authenticated_handshake_sources().collect::<Vec<_>>();
        sources.push((&host.device_id,&host.source_workspace_id));
        sources.sort_unstable();
        sources.dedup();
        let mut entries = Vec::new();
        for (device_id, workspace_id) in sources {
            let license = state.bundle().device_licenses.iter().find(|license| license.device_id == device_id);
            let current_source = (device_id == host.device_id && workspace_id == host.source_workspace_id)
                || latest_descriptor_for_device(state.bundle(),device_id)
                    .is_some_and(|descriptor| descriptor.claims.workspace_id == workspace_id
                        && license.is_some_and(|license|license.device_public_key==descriptor.claims.owner_device_public_key))
                || state.client_only_sources().iter().any(|source| {
                    let claims=&source.client_credential.claims;
                    claims.person_id==host.person_id && claims.device_id==device_id && claims.source_workspace_id==workspace_id
                        && claims.target_device_id.as_deref()==Some(host.device_id.as_str())
                        && claims.target_workspace_id.as_deref()==Some(host.source_workspace_id.as_str())
                        && license.is_some_and(|license|license.device_public_key==claims.device_public_key)
                });
            let authorization = if verified.is_device_trusted(device_id) && current_source {
                PdiPersonalRosterAuthorizationV1::Authorized
            } else if !verified.is_device_trusted(device_id)
                && (license.is_some() || state.locally_rejected_device_ids().iter().any(|id| id == device_id)) {
                PdiPersonalRosterAuthorizationV1::Revoked
            } else {
                PdiPersonalRosterAuthorizationV1::Unknown
            };
            if audience == PdiPersonalRosterAudienceV1::CurrentProjection
                && authorization != PdiPersonalRosterAuthorizationV1::Authorized {
                continue;
            }
            let descriptor = state.bundle().workspace_descriptors.iter()
                .filter(|descriptor| descriptor.claims.owner_device_id == device_id
                    && descriptor.claims.workspace_id == workspace_id)
                .max_by_key(|descriptor| descriptor.claims.revision);
            let source_ref = PdiHostSourceRefV1 { person_id: host.person_id.clone(),
                device_id: device_id.to_owned(), source_workspace_id: workspace_id.to_owned() };
            entries.push(PdiPersonalRosterSourceV1 {
                is_current_host: source_ref == *host,
                source_ref,
                device_name: license.map(|license| license.device_name.clone()),
                workspace_display_name: descriptor.map(|descriptor| descriptor.claims.display_name.clone()),
                authorization,
                connection: None,
                beichen: None,
            });
        }
        Ok(PreparedPersonalRosterProjectionRead {runtime:self,context,
            mutation_epoch:self.mutation_epoch.load(Ordering::Acquire),sources:entries})
    }

    pub(crate) fn trusted_descriptors(
        &self,
        expected_profile: &IdentityLocalProfile,
    ) -> Result<Vec<PersonalWorkspaceDescriptor>, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        Ok(latest_descriptors(state.bundle())
            .into_values()
            .filter(|descriptor| {
                descriptor.claims.owner_device_id != context.current_device_id
                    && verified.is_device_trusted(&descriptor.claims.owner_device_id)
            })
            .cloned()
            .collect())
    }

    pub(crate) fn verify_trusted_descriptor(
        &self,
        expected_profile: &IdentityLocalProfile,
        descriptor: &PersonalWorkspaceDescriptor,
    ) -> Result<(), &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if !verified.is_device_trusted(&descriptor.claims.owner_device_id)
            || latest_descriptor_for_device(state.bundle(), &descriptor.claims.owner_device_id)
                != Some(descriptor)
        {
            return Err("personal.workspace_descriptor_untrusted");
        }
        Ok(())
    }

    pub(crate) fn verified_license_for_descriptor(
        &self,
        expected_profile: &IdentityLocalProfile,
        descriptor: &PersonalWorkspaceDescriptor,
    ) -> Result<DeviceLicense, &'static str> {
        let _guard = self.lock_operation()?;
        let context = self.context_for_profile(expected_profile)?;
        let state = load_required(&context)?;
        let verified = state
            .verified_bundle(&context.identity_public_key)
            .map_err(map_store_error)?;
        if !verified.is_device_trusted(&context.current_device_id)
            || !verified.is_device_trusted(&descriptor.claims.owner_device_id)
            || latest_descriptor_for_device(state.bundle(), &descriptor.claims.owner_device_id)
                != Some(descriptor)
        {
            return Err("personal.workspace_descriptor_untrusted");
        }
        let record = state
            .bundle()
            .device_licenses
            .iter()
            .find(|record| record.device_id == descriptor.claims.owner_device_id)
            .ok_or("personal.trust_device_license_invalid")?;
        let license = decode_license(record, &context.identity_public_key)?;
        verify_personal_workspace_descriptor(descriptor, &license)
            .map_err(|_| "personal.workspace_descriptor_invalid")?;
        Ok(license)
    }

    fn context(&self) -> Result<ActivePersonalTrustContext, &'static str> {
        self.active
            .lock()
            .map_err(|_| "personal.trust_runtime_unavailable")?
            .clone()
            .ok_or("personal.hosting_required")
    }

    fn context_for_profile(
        &self,
        expected_profile: &IdentityLocalProfile,
    ) -> Result<ActivePersonalTrustContext, &'static str> {
        let context = self.context()?;
        if context.profile != *expected_profile {
            return Err("personal.trust_identity_mismatch");
        }
        Ok(context)
    }

    fn lock_operation(&self) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        self.operation
            .lock()
            .map_err(|_| "personal.trust_runtime_unavailable")
    }

    fn lock_mutation(&self) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        let guard = self.lock_operation()?;
        self.mutation_epoch
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(1)
            })
            .map_err(|_| "personal.trust_generation_exhausted")?;
        Ok(guard)
    }
}

fn load_required(
    context: &ActivePersonalTrustContext,
) -> Result<PersonalDeviceTrustState, &'static str> {
    #[cfg(test)]
    TEST_REQUIRED_TRUST_LOADS.with(|loads| loads.set(loads.get() + 1));
    PersonalDeviceTrustStore::for_profile(&context.profile)
        .map_err(map_store_error)?
        .load(&context.identity_public_key)
        .map_err(map_store_error)?
        .ok_or("personal.trust_store_uninitialized")
}

fn ensure_host_context(
    context: &ActivePersonalTrustContext,
    expected_identity: &PublicSigningKey,
    expected_device_id: &str,
    expected_workspace_id: &str,
) -> Result<(), &'static str> {
    if context.identity_public_key != *expected_identity
        || context.current_device_id != expected_device_id
        || context.profile.personal_workspace_id() != expected_workspace_id
    {
        return Err("personal.trust_context_changed");
    }
    Ok(())
}

fn authority_for_source(
    context: &ActivePersonalTrustContext,
    state: &PersonalDeviceTrustState,
    license: &DeviceLicense,
    source_workspace_id: &str,
    source_kind: PersonalDeviceSourceKind,
    descriptor_id: Option<String>,
    handshake_sequence: u64,
) -> Result<AuthenticatedPersonalAuthority, &'static str> {
    ensure_distinct_personal_device(license.device_id().as_str(), &context.current_device_id)?;
    let verified = state
        .verified_bundle(&context.identity_public_key)
        .map_err(map_store_error)?;
    let record = personal_device_license_record(license)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    if record.person_id != context.profile.person_id().as_str()
        || !verified.is_device_trusted(&context.current_device_id)
        || !verified.is_device_trusted(&record.device_id)
        || !state.bundle().device_licenses.contains(&record)
    {
        return Err("personal.trust_device_revoked");
    }
    let matches_source = match source_kind {
        PersonalDeviceSourceKind::ListenerDescriptor => latest_descriptor_for_device(
            state.bundle(),
            &record.device_id,
        )
        .is_some_and(|descriptor| {
            descriptor.claims.workspace_id == source_workspace_id
                && descriptor.claims.owner_device_public_key == record.device_public_key
                && descriptor_id.as_deref() == Some(descriptor.claims.descriptor_id.as_str())
        }),
        PersonalDeviceSourceKind::ClientOnlySource => {
            state.client_only_sources().iter().any(|source| {
                let claims = &source.client_credential.claims;
                claims.person_id == record.person_id
                    && claims.device_id == record.device_id
                    && claims.device_public_key == record.device_public_key
                    && claims.source_workspace_id == source_workspace_id
                    && claims.target_device_id.as_deref()
                        == Some(context.current_device_id.as_str())
                    && claims.target_workspace_id.as_deref()
                        == Some(context.profile.personal_workspace_id())
            })
        }
    };
    if !matches_source {
        return Err("personal.trust_source_changed");
    }
    Ok(AuthenticatedPersonalAuthority {
        host_person_id: context.profile.person_id().as_str().to_owned(),
        host_device_id: context.current_device_id.clone(),
        host_workspace_id: context.profile.personal_workspace_id().to_owned(),
        person_id: record.person_id,
        device_id: record.device_id,
        device_type: license.device_type(),
        device_public_key: record.device_public_key,
        source_workspace_id: source_workspace_id.to_owned(),
        source_kind,
        descriptor_id,
        trust_generation: state.generation(),
        handshake_sequence,
    })
}

fn validate_presentation<'a>(
    context: &ActivePersonalTrustContext,
    device_license: &'a DeviceLicense,
    presentation: &PersonalTrustPresentation,
) -> Result<VerifiedPersonalPeer<'a>, &'static str> {
    ensure_distinct_personal_device(
        device_license.device_id().as_str(),
        &context.current_device_id,
    )?;
    presentation
        .validate()
        .map_err(|_| "personal.trust_presentation_invalid")?;
    device_license
        .verify_public(device_license.person_id(), &context.identity_public_key)
        .map_err(|_| "remote.peer_identity_rejected")?;
    if device_license.person_id().as_str() != presentation.workspace_descriptor.claims.person_id
        || device_license.device_id().as_str()
            != presentation.workspace_descriptor.claims.owner_device_id
    {
        return Err("personal.trust_presentation_invalid");
    }
    verify_personal_workspace_descriptor(&presentation.workspace_descriptor, device_license)
        .map_err(|_| "personal.workspace_descriptor_invalid")?;
    Ok(VerifiedPersonalPeer {
        license: device_license,
    })
}

fn ensure_distinct_personal_device(
    presented_device_id: &str,
    current_device_id: &str,
) -> Result<(), &'static str> {
    if presented_device_id == current_device_id {
        return Err("remote.peer_identity_rejected");
    }
    Ok(())
}

fn application_from_presentation(
    device_license: &DeviceLicense,
    workspace_descriptor: PersonalWorkspaceDescriptor,
    locally_rejected: bool,
    now_unix_ms: u64,
    existing: &[PersonalDeviceApplication],
) -> Result<PersonalDeviceApplication, &'static str> {
    let license = personal_device_license_record(device_license)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    let application_id = stable_application_id(&license.device_id, &license.device_public_key);
    let prior = existing
        .iter()
        .find(|application| application.application_id == application_id);
    let application = PersonalDeviceApplication {
        application_id,
        device_license: license,
        workspace_descriptor: Some(workspace_descriptor),
        client_only_source: None,
        status: if locally_rejected {
            PersonalDeviceApplicationStatus::Rejected
        } else {
            PersonalDeviceApplicationStatus::Pending
        },
        requested_at_unix_ms: prior
            .map_or(now_unix_ms, |application| application.requested_at_unix_ms),
        updated_at_unix_ms: now_unix_ms,
    };
    application
        .validate()
        .map_err(|_| "personal.device_application_invalid")?;
    Ok(application)
}

fn application_from_client_only(
    license: &DeviceLicense,
    source: PdiClientOnlySource,
    locally_rejected: bool,
    now_unix_ms: u64,
    existing: &[PersonalDeviceApplication],
) -> Result<PersonalDeviceApplication, &'static str> {
    let device_license = personal_device_license_record(license)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    let application_id =
        stable_application_id(&device_license.device_id, &device_license.device_public_key);
    let prior = existing
        .iter()
        .find(|application| application.application_id == application_id);
    let application = PersonalDeviceApplication {
        application_id,
        device_license,
        workspace_descriptor: None,
        client_only_source: Some(source),
        status: if locally_rejected {
            PersonalDeviceApplicationStatus::Rejected
        } else {
            PersonalDeviceApplicationStatus::Pending
        },
        requested_at_unix_ms: prior.map_or(now_unix_ms, |prior| prior.requested_at_unix_ms),
        updated_at_unix_ms: now_unix_ms,
    };
    application
        .validate()
        .map_err(|_| "personal.device_application_invalid")?;
    Ok(application)
}

fn stable_application_id(device_id: &str, device_public_key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.personal-device-application.v1\0");
    digest.update(device_id.as_bytes());
    digest.update([0]);
    digest.update(device_public_key.as_bytes());
    format!("{:x}", digest.finalize())[..32].to_owned()
}

fn decode_license(
    record: &yichen_contracts::PersonalDeviceLicenseRecord,
    identity_public_key: &PublicSigningKey,
) -> Result<DeviceLicense, &'static str> {
    let bytes = Base64UrlUnpadded::decode_vec(&record.device_license_base64)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    let license =
        DeviceLicense::from_bytes(&bytes).map_err(|_| "personal.trust_device_license_invalid")?;
    license
        .verify_public(license.person_id(), identity_public_key)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    let encoded = personal_device_license_record(&license)
        .map_err(|_| "personal.trust_device_license_invalid")?;
    if &encoded != record {
        return Err("personal.trust_device_license_invalid");
    }
    Ok(license)
}

fn insert_license(
    bundle: &mut PersonalTrustBundle,
    record: yichen_contracts::PersonalDeviceLicenseRecord,
) -> Result<(), &'static str> {
    if let Some(existing) = bundle
        .device_licenses
        .iter()
        .find(|existing| existing.device_id == record.device_id)
    {
        if existing != &record {
            return Err("personal.trust_device_binding_conflict");
        }
        return Ok(());
    }
    bundle.device_licenses.push(record);
    Ok(())
}

fn insert_descriptor(bundle: &mut PersonalTrustBundle, descriptor: PersonalWorkspaceDescriptor) {
    bundle.workspace_descriptors.push(descriptor);
}

fn compact_and_sort(bundle: &mut PersonalTrustBundle) {
    bundle
        .device_licenses
        .sort_by(|left, right| left.device_id.cmp(&right.device_id));
    bundle
        .proofs
        .sort_by(|left, right| left.claims.proof_id.cmp(&right.claims.proof_id));
    bundle
        .proofs
        .dedup_by(|left, right| left.claims.proof_id == right.claims.proof_id);
    bundle
        .revocations
        .sort_by(|left, right| left.claims.revocation_id.cmp(&right.claims.revocation_id));
    bundle
        .revocations
        .dedup_by(|left, right| left.claims.revocation_id == right.claims.revocation_id);
    bundle.workspace_descriptors = latest_descriptors(bundle).into_values().cloned().collect();
    bundle
        .workspace_descriptors
        .sort_by(|left, right| left.claims.descriptor_id.cmp(&right.claims.descriptor_id));
}

fn latest_descriptors(
    bundle: &PersonalTrustBundle,
) -> BTreeMap<String, &PersonalWorkspaceDescriptor> {
    let mut latest = BTreeMap::new();
    for descriptor in &bundle.workspace_descriptors {
        latest
            .entry(descriptor.claims.owner_device_id.clone())
            .and_modify(|existing: &mut &PersonalWorkspaceDescriptor| {
                if existing.claims.revision < descriptor.claims.revision {
                    *existing = descriptor;
                }
            })
            .or_insert(descriptor);
    }
    latest
}

fn latest_descriptor_for_device<'a>(
    bundle: &'a PersonalTrustBundle,
    device_id: &str,
) -> Option<&'a PersonalWorkspaceDescriptor> {
    bundle
        .workspace_descriptors
        .iter()
        .filter(|descriptor| descriptor.claims.owner_device_id == device_id)
        .max_by_key(|descriptor| descriptor.claims.revision)
}

fn validate_isolated_bootstrap(
    bundle: &PersonalTrustBundle,
    identity_public_key: &PublicSigningKey,
    expected_device_id: &str,
) -> Result<(), &'static str> {
    verify_personal_trust_bundle_with_local_rejections(bundle, identity_public_key, &[])
        .map_err(|_| "personal.trust_bundle_invalid")?;
    if bundle.trust_root_device_id != expected_device_id
        || bundle.device_licenses.len() != 1
        || bundle.device_licenses[0].device_id != expected_device_id
        || !bundle.proofs.is_empty()
        || !bundle.revocations.is_empty()
        || bundle
            .workspace_descriptors
            .iter()
            .any(|descriptor| descriptor.claims.owner_device_id != expected_device_id)
    {
        return Err("personal.trust_root_mismatch");
    }
    Ok(())
}

fn trim_applications(applications: &mut Vec<PersonalDeviceApplication>) {
    applications.sort_by(|left, right| {
        right
            .updated_at_unix_ms
            .cmp(&left.updated_at_unix_ms)
            .then_with(|| left.application_id.cmp(&right.application_id))
    });
    applications.truncate(MAX_APPLICATIONS);
    applications.sort_by(|left, right| left.application_id.cmp(&right.application_id));
}

fn ensure_bundle_wire_size(bundle: &PersonalTrustBundle) -> Result<(), &'static str> {
    if serde_json::to_vec(bundle).map_or(true, |bytes| {
        bytes.len() > REMOTE_PERSONAL_TRUST_MAX_BUNDLE_BYTES
    }) {
        return Err("personal.trust_bundle_too_large");
    }
    Ok(())
}

fn personal_device_can_revoke(
    device_id: &str,
    current_device_id: &str,
    trust_root_device_id: &str,
) -> bool {
    device_id != current_device_id && device_id != trust_root_device_id
}

fn map_store_error(_: impl std::fmt::Debug) -> &'static str {
    "personal.trust_store_unavailable"
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeHello, RemoteHandshakeIntent, TraceContext,
    };
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService,
        IdentityProfileService, KdfParameters, PersonId, ProtectedSecretRef, ProtectedSecretStore,
        ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput,
        UnlockedFormalIdentity,
    };
    use yichen_interconnect::{RemoteChallengeService, create_device_challenge_proof};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn prepared_trust_mutation_epoch_overflow_fails_before_context_or_store_changes() {
        let runtime = PersonalDeviceTrustRuntime::default();
        runtime.mutation_epoch.store(u64::MAX, Ordering::Release);
        assert_eq!(
            runtime.deactivate(),
            Err("personal.trust_generation_exhausted")
        );
        assert_eq!(runtime.mutation_epoch.load(Ordering::Acquire), u64::MAX);
        assert!(runtime.active.lock().unwrap().is_none());
    }

    #[test]
    fn trust_operation_guard_serializes_mutation_without_identity_or_disk() {
        let runtime = PersonalDeviceTrustRuntime::default();
        std::thread::scope(|threads| {
            let guard = runtime.lock_operation().unwrap();
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (completed_tx, completed_rx) = std::sync::mpsc::channel();
            let runtime = &runtime;
            let mutation = threads.spawn(move || {
                assert!(matches!(runtime.operation.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                started_tx.send(()).unwrap();
                let result = runtime.deactivate();
                completed_tx.send(()).unwrap();
                result
            });
            started_rx.recv().unwrap();
            assert!(matches!(completed_rx.recv_timeout(std::time::Duration::from_millis(20)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert_eq!(runtime.mutation_epoch.load(Ordering::Acquire), 0);
            drop(guard);
            mutation.join().unwrap().unwrap();
        });
        assert_eq!(runtime.mutation_epoch.load(Ordering::Acquire), 1);
        assert!(runtime.active.lock().unwrap().is_none());
    }

    #[derive(Default)]
    struct MemorySecretStore(Mutex<HashMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemorySecretStore {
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
            let value = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(value.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0.lock().unwrap().remove(reference.as_str());
            Ok(())
        }
    }

    fn synthetic_identity(root: &std::path::Path, name: &str) -> UnlockedFormalIdentity {
        let service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .unwrap();
        let mut creation = service
            .create_at_path(
                &root.join(format!("{name}.yid")),
                name,
                name,
                &SecretInput::from_utf8(format!("synthetic {name} password")).unwrap(),
                1_000,
            )
            .unwrap();
        creation.confirm_backup();
        creation.into_unlocked().unwrap()
    }

    fn synthetic_peer(
        root: &std::path::Path,
        name: &str,
        identity: &UnlockedFormalIdentity,
    ) -> (
        IdentityLocalProfile,
        RegisteredDevice,
        PersonalDeviceTrustRuntime,
        PersonalTrustPresentation,
    ) {
        let identities = root.join(name).join("identities");
        let workspaces = root.join(name).join("workspaces");
        fs::create_dir_all(&identities).unwrap();
        fs::create_dir_all(&workspaces).unwrap();
        let profile = IdentityProfileService::new()
            .open_or_create(&identities, &workspaces, identity.identity().person_id())
            .unwrap();
        let secrets = MemorySecretStore::default();
        let device = DeviceRegistrationService::new(&secrets)
            .register_current_device(
                &profile.paths().identity_directory().join("current.ydevice"),
                identity,
                name,
                DeviceType::Desktop,
                1_001,
            )
            .unwrap();
        let runtime = PersonalDeviceTrustRuntime::default();
        let presentation = runtime
            .activate(
                &profile,
                *identity.identity().identity_public_key(),
                &device,
                profile.personal_workspace_id(),
                name,
                b"test-certificate",
                &"a".repeat(64),
                vec!["https://127.0.0.1:28450".to_owned()],
                2_000,
            )
            .unwrap();
        (profile, device, runtime, presentation)
    }

    #[test]
    fn same_root_admission_requires_current_proof_and_preserves_approval_and_revocation() {
        let profiles = TestProfiles::new();
        let identity = synthetic_identity(&profiles.root, "same-root");
        let (host_profile, host, host_runtime, _) =
            synthetic_peer(&profiles.root, "host", &identity);
        let (_peer_profile, peer, _peer_runtime, presentation) =
            synthetic_peer(&profiles.root, "peer", &identity);
        let mut challenges = RemoteChallengeService::new();
        let mut sequence = 0_u64;
        let mut authenticate = |now: u64| {
            sequence += 1;
            let hello = RemoteHandshakeHello {
                protocol_support: REMOTE_PROTOCOL_SUPPORT,
                trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
                handshake_id: format!("same-root-handshake-{sequence}"),
                target_workspace_id: host_profile.personal_workspace_id().to_owned(),
                person_id: identity.identity().person_id().as_str().to_owned(),
                device_id: peer.license().device_id().as_str().to_owned(),
                intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
                requested_capabilities: vec!["workspace.read".to_owned()],
                client_nonce: format!("{sequence:064x}"),
                client_time_unix_ms: now,
            };
            let challenge = challenges
                .issue(
                    &hello,
                    host.license().device_id().as_str(),
                    host_profile.personal_workspace_id(),
                    now,
                    5_000,
                )
                .unwrap();
            let proof = create_device_challenge_proof(&hello, &challenge, &peer, now + 1).unwrap();
            let result = host_runtime.authenticate_presented_device(
                identity.identity().identity_public_key(),
                host.license().device_id().as_str(),
                host_profile.personal_workspace_id(),
                peer.license(),
                &presentation,
                now + 2,
                |verified| {
                    challenges
                        .verify_and_consume(&hello, &challenge, &proof, verified.license(), now + 2)
                        .map_err(|_| "remote.authentication_rejected")
                },
            );
            assert!(
                challenges
                    .verify_and_consume(&hello, &challenge, &proof, peer.license(), now + 3)
                    .is_err(),
                "consumed proof cannot be replayed"
            );
            result
        };
        let PersonalTrustHostDecision::ApprovalRequired { application_id, .. } =
            authenticate(3_000).unwrap()
        else {
            panic!("same-root possession alone must not skip source approval");
        };
        host_runtime
            .approve(&host_profile, &application_id, &host, 3_100)
            .unwrap();
        assert!(matches!(
            authenticate(3_200),
            Ok(PersonalTrustHostDecision::Trusted(_))
        ));
        host_runtime
            .revoke(
                &host_profile,
                peer.license().device_id().as_str(),
                &host,
                3_300,
            )
            .unwrap();
        let PersonalTrustHostDecision::ApprovalRequired { application_id, .. } =
            authenticate(3_400).unwrap() else { panic!("the original approval was revoked"); };
        host_runtime.approve(&host_profile, &application_id, &host, 3_450).unwrap();
        assert!(matches!(authenticate(3_500), Ok(PersonalTrustHostDecision::Trusted(_))),
            "an explicit approval covering the revocation remains valid");
        host_runtime.revoke(&host_profile, peer.license().device_id().as_str(), &host, 3_600).unwrap();
        assert!(!host_runtime.is_trusted_device(peer.license().device_id().as_str()).unwrap());
        let trust_dir = host_profile.paths().identity_directory().join("interconnect").join("personal-trust");
        let slots = ["personal-trust-a.json", "personal-trust-b.json"].map(|name| {
            let path = trust_dir.join(name);
            let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            (path, snapshot)
        });
        let (_, older) = slots.iter().min_by_key(|(_, slot)| slot["generation"].as_u64().unwrap()).unwrap();
        assert!(older["locally_rejected_device_ids"].as_array().unwrap().is_empty(),
            "the remaining older slot still holds the explicitly reapproved authority");
        let (newest, _) = slots.iter().max_by_key(|(_, slot)| slot["generation"].as_u64().unwrap()).unwrap();
        fs::write(newest, b"{").unwrap();
        assert!(matches!(authenticate(3_700), Err("personal.trust_store_unavailable")),
            "a new valid proof must not turn the old slot into session authority");
        let mut proof_called = false;
        assert!(matches!(
            host_runtime.authenticate_presented_device(
                identity.identity().identity_public_key(),
                "wrong-source-device",
                host_profile.personal_workspace_id(),
                peer.license(),
                &presentation,
                3_500,
                |_| {
                    proof_called = true;
                    Ok(())
                },
            ),
            Err("personal.trust_context_changed")
        ));
        assert!(!proof_called);
        let outsider_identity = synthetic_identity(&profiles.root, "outsider-root");
        let (_, outsider, _, outsider_presentation) =
            synthetic_peer(&profiles.root, "outsider", &outsider_identity);
        assert!(matches!(
            host_runtime.authenticate_presented_device(
                identity.identity().identity_public_key(),
                host.license().device_id().as_str(),
                host_profile.personal_workspace_id(),
                outsider.license(),
                &outsider_presentation,
                3_500,
                |_| {
                    proof_called = true;
                    Ok(())
                },
            ),
            Err("remote.peer_identity_rejected")
        ));
        assert!(
            !proof_called,
            "an independent root must not reach key possession or admission"
        );
        host_runtime.deactivate().unwrap();
        assert!(matches!(
            host_runtime.authenticate_presented_device(
                identity.identity().identity_public_key(),
                host.license().device_id().as_str(),
                host_profile.personal_workspace_id(),
                peer.license(),
                &presentation,
                3_600,
                |_| Ok(()),
            ),
            Err("personal.hosting_required")
        ));
    }

    fn client_only_presentation(
        identity: &UnlockedFormalIdentity,
        device: &RegisteredDevice,
        source_workspace_id: &str,
        host: &RegisteredDevice,
        hello: &RemoteHandshakeHello,
        now: u64,
    ) -> PdiClientPresentation {
        client_only_presentation_for_version(
            identity, device, source_workspace_id, host, hello, now,
            yichen_contracts::PDI_CLIENT_VERSION,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn client_only_presentation_for_version(
        identity: &UnlockedFormalIdentity,
        device: &RegisteredDevice,
        source_workspace_id: &str,
        host: &RegisteredDevice,
        hello: &RemoteHandshakeHello,
        now: u64,
        version: &str,
    ) -> PdiClientPresentation {
        use yichen_contracts::{
            PDI_CLIENT_CREDENTIAL_DOMAIN, PdiClientCredential,
            PdiClientCredentialClaims, PdiClientPresentationKind,
        };
        let license = personal_device_license_record(device.license()).unwrap();
        let claims = PdiClientCredentialClaims {
            schema_version: 1,
            client_version: version.into(),
            person_id: license.person_id.clone(),
            device_id: license.device_id.clone(),
            device_public_key: license.device_public_key.clone(),
            source_workspace_id: source_workspace_id.into(),
            target_device_id: Some(host.license().device_id().as_str().into()),
            target_workspace_id: Some(hello.target_workspace_id.clone()),
            handshake_id: Some(hello.handshake_id.clone()),
            client_nonce: Some(hello.client_nonce.clone()),
            issued_at_unix_ms: now,
            expires_at_unix_ms: now + yichen_contracts::PDI_CLIENT_CREDENTIAL_LIFETIME_MS,
        };
        let signature = device.sign_device(
            &yichen_identity::SignatureDomain::new(PDI_CLIENT_CREDENTIAL_DOMAIN).unwrap(),
            &serde_json::to_vec(&claims).unwrap(),
        );
        PdiClientPresentation {
            kind: PdiClientPresentationKind::ClientOnly,
            client_version: version.into(),
            person_id: license.person_id,
            device_id: license.device_id,
            source_workspace_id: source_workspace_id.into(),
            identity_public_key: identity
                .identity()
                .identity_public_key()
                .as_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            device_public_key: license.device_public_key,
            device_license_base64: license.device_license_base64,
            client_credential: PdiClientCredential {
                claims,
                device_signature: signature
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            },
        }
    }

    #[test]
    fn client_only_without_listener_is_approvable_listed_and_revocable_with_durable_sequence() {
        let profiles = TestProfiles::new();
        let identity = synthetic_identity(&profiles.root, "client-only-root");
        let (host_profile, host, runtime, _) =
            synthetic_peer(&profiles.root, "client-host", &identity);
        let phone_path = profiles.root.join("client-only-phone.ydevice");
        let secrets = MemorySecretStore::default();
        let phone = DeviceRegistrationService::new(&secrets)
            .register_current_device(
                &phone_path,
                &identity,
                "Phone without listener",
                DeviceType::Phone,
                2_001,
            )
            .unwrap();
        let phone_workspace = "native-phone-workspace";
        let roster_host=PdiHostSourceRefV1 {person_id:identity.identity().person_id().as_str().to_owned(),
            device_id:host.license().device_id().as_str().to_owned(),source_workspace_id:host_profile.personal_workspace_id().to_owned()};
        let roster_source=PdiSoftwareSourceRefV1 {person_id:roster_host.person_id.clone(),device_id:phone.license().device_id().as_str().to_owned(),
            source_workspace_id:phone_workspace.to_owned(),software_id:"beichen".to_owned()};
        let mut challenges = RemoteChallengeService::new();
        let mut number = 0;
        let mut authenticate = |now, version| {
            number += 1;
            let hello = RemoteHandshakeHello {
                protocol_support: REMOTE_PROTOCOL_SUPPORT,
                trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
                handshake_id: format!("client-only-{number}"),
                target_workspace_id: host_profile.personal_workspace_id().into(),
                person_id: phone.license().person_id().as_str().into(),
                device_id: phone.license().device_id().as_str().into(),
                intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
                requested_capabilities: (if version == yichen_contracts::PDI_CLIENT_V3_VERSION {
                    yichen_contracts::PDI_CLIENT_V3_CAPABILITIES
                } else {
                    yichen_contracts::PDI_CLIENT_CAPABILITIES
                })
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
                client_nonce: format!("{number:064x}"),
                client_time_unix_ms: now,
            };
            let presentation =
                client_only_presentation_for_version(&identity, &phone, phone_workspace, &host, &hello, now, version);
            let challenge = challenges
                .issue(
                    &hello,
                    host.license().device_id().as_str(),
                    host_profile.personal_workspace_id(),
                    now,
                    5_000,
                )
                .unwrap();
            let proof = create_device_challenge_proof(&hello, &challenge, &phone, now + 1).unwrap();
            let result = runtime.authenticate_client_only(
                identity.identity().identity_public_key(),
                host.license().device_id().as_str(),
                host_profile.personal_workspace_id(),
                &hello,
                &presentation,
                now + 2,
                |verified| {
                    challenges
                        .verify_and_consume(&hello, &challenge, &proof, verified.license(), now + 2)
                        .map_err(|_| "remote.authentication_rejected")
                },
            );
            assert!(
                challenges
                    .verify_and_consume(&hello, &challenge, &proof, phone.license(), now + 3)
                    .is_err()
            );
            result
        };
        let PersonalPdiHostDecision::ApprovalRequired { application_id, .. } =
            authenticate(3_000, yichen_contracts::PDI_CLIENT_VERSION).unwrap()
        else {
            panic!("approval required")
        };
        let pending = runtime.snapshot(&host_profile).unwrap();
        assert_eq!(
            pending.applications[0].source_kind,
            PersonalDeviceSourceKind::ClientOnlySource
        );
        assert_eq!(pending.applications[0].workspace_id, phone_workspace);
        runtime
            .reject(&host_profile, &application_id, 3_100)
            .unwrap();
        assert!(matches!(
            authenticate(3_200, yichen_contracts::PDI_CLIENT_VERSION),
            Ok(PersonalPdiHostDecision::ApprovalRequired { .. })
        ));
        assert_eq!(
            runtime.snapshot(&host_profile).unwrap().applications[0].status,
            PersonalDeviceApplicationStatus::Rejected
        );
        runtime
            .approve(&host_profile, &application_id, &host, 3_300)
            .unwrap();
        assert_eq!(runtime.roster_sources(&host_profile,&roster_host,PdiPersonalRosterAudienceV1::OwnerHistory).unwrap().len(),1,
            "approved but never authenticated is not an ever-joined source; native self remains separate");
        assert!(runtime.prepare_source_projection_read(&host_profile,&roster_host,&roster_source).is_err());
        let PersonalPdiHostDecision::Trusted(authority) = authenticate(3_400, yichen_contracts::PDI_CLIENT_VERSION).unwrap() else {
            panic!("trusted native source")
        };
        assert_eq!(authority.handshake_sequence(), 1);
        let roster=runtime.roster_sources(&host_profile,&roster_host,PdiPersonalRosterAudienceV1::OwnerHistory).unwrap();
        let joined=roster.iter().find(|entry| entry.source_ref.device_id==roster_source.device_id).unwrap();
        assert_eq!(joined.source_ref.source_workspace_id,phone_workspace);
        assert_eq!(joined.workspace_display_name,None,"client-only device name is not a workspace name");
        let projection=runtime.prepare_source_projection_read(&host_profile,&roster_host,&roster_source).unwrap();
        let roster_projection=runtime.prepare_roster_projection_read(&host_profile,&roster_host,PdiPersonalRosterAudienceV1::CurrentProjection).unwrap();
        assert_eq!(roster_projection.sources().len(),2);
        assert_eq!(projection.source_ref(),&roster_source);
        let loads=TEST_REQUIRED_TRUST_LOADS.with(std::cell::Cell::get);
        let projection_guard=runtime.enter_source_projection_read(&projection).unwrap();
        assert!(matches!(runtime.enter_source_projection_read(&projection),Err("personal.trust_operation_busy")));
        assert!(matches!(runtime.operation.try_lock(),Err(std::sync::TryLockError::WouldBlock)));
        drop(projection_guard);
        drop(runtime.enter_roster_projection_read(&roster_projection).unwrap());
        assert_eq!(TEST_REQUIRED_TRUST_LOADS.with(std::cell::Cell::get),loads,"source read commit fence performs no file I/O");
        assert!(PersonalDeviceTrustRuntime::default().enter_source_projection_read(&projection).is_err());
        let mut wrong_source=roster_source.clone();wrong_source.source_workspace_id="different-source".to_owned();
        assert!(runtime.prepare_source_projection_read(&host_profile,&roster_host,&wrong_source).is_err());
        let snapshot = runtime.snapshot(&host_profile).unwrap();
        let listed = snapshot
            .trusted_devices
            .iter()
            .find(|device| device.device_id == phone.license().device_id().as_str())
            .unwrap();
        assert!(!listed.reachable);
        assert!(listed.can_revoke);
        assert_eq!(
            listed.source_kind,
            PersonalDeviceSourceKind::ClientOnlySource
        );
        assert_eq!(listed.workspace_id, phone_workspace);
        assert!(
            runtime
                .trusted_descriptors(&host_profile)
                .unwrap()
                .is_empty(),
            "no fabricated listener connection"
        );

        let store = PersonalDeviceTrustStore::for_profile(&host_profile).unwrap();
        let state = store
            .load(identity.identity().identity_public_key())
            .unwrap()
            .unwrap();
        store
            .save(identity.identity().identity_public_key(), state.clone())
            .unwrap();
        let refreshed = runtime.authorize_personal_session(&authority).unwrap();
        assert!(refreshed.trust_generation() > authority.trust_generation());
        assert_eq!(
            refreshed.handshake_sequence(),
            1,
            "ordinary validation cannot renew presence"
        );
        let prepared = runtime
            .prepare_personal_session_authorization(&authority)
            .unwrap();
        let loads_before_commit = TEST_REQUIRED_TRUST_LOADS.with(std::cell::Cell::get);
        let guard = runtime
            .enter_authorized_personal_session(&prepared)
            .unwrap();
        assert_eq!(
            TEST_REQUIRED_TRUST_LOADS.with(std::cell::Cell::get),
            loads_before_commit,
            "commit admission must not reload trust files"
        );
        assert!(matches!(
            runtime.enter_authorized_personal_session(&prepared),
            Err("personal.trust_operation_busy")
        ));
        drop(guard);
        assert!(
            matches!(
                PersonalDeviceTrustRuntime::default().enter_authorized_personal_session(&prepared),
                Err("personal.trust_context_changed")
            ),
            "preparation is bound to the exact runtime instance"
        );
        let active = runtime.active.lock().unwrap();
        assert!(
            matches!(
                runtime.enter_authorized_personal_session(&prepared),
                Err("personal.trust_operation_busy")
            ),
            "commit cannot wait behind the active-context mutex"
        );
        drop(active);
        runtime.snapshot(&host_profile).unwrap();
        drop(
            runtime
                .enter_authorized_personal_session(&prepared)
                .unwrap(),
        );
        let mutation = runtime.lock_mutation().unwrap();
        assert!(
            matches!(
                runtime.enter_authorized_personal_session(&prepared),
                Err("personal.trust_operation_busy")
            ),
            "mutation admission does not wait for disk work"
        );
        drop(mutation);
        assert!(matches!(runtime.enter_source_projection_read(&projection),Err("personal.trust_context_changed")));
        assert!(matches!(runtime.enter_roster_projection_read(&roster_projection),Err("personal.trust_context_changed")));
        assert!(
            matches!(
                runtime.enter_authorized_personal_session(&prepared),
                Err("personal.trust_context_changed")
            ),
            "mutation epoch is invalidated before its first I/O"
        );
        let prepared = runtime
            .prepare_personal_session_authorization(&authority)
            .unwrap();
        runtime.accept_remote_bundle(state.bundle()).unwrap();
        assert!(
            matches!(
                runtime.enter_authorized_personal_session(&prepared),
                Err("personal.trust_context_changed")
            ),
            "a metadata save invalidates only the prepared attempt"
        );
        let prepared = runtime
            .prepare_personal_session_authorization(&authority)
            .unwrap();
        drop(
            runtime
                .enter_authorized_personal_session(&prepared)
                .unwrap(),
        );
        let phone_key = personal_device_license_record(phone.license())
            .unwrap()
            .device_public_key;
        runtime
            .revalidate_same_root_session(
                identity.identity().identity_public_key(),
                host.license().device_id().as_str(),
                host_profile.personal_workspace_id(),
                phone.license().person_id().as_str(),
                phone.license().device_id().as_str(),
                &phone_key,
            )
            .unwrap();

        let PersonalPdiHostDecision::Trusted(newer_authority) = authenticate(3_450, yichen_contracts::PDI_CLIENT_V3_VERSION).unwrap() else {
            panic!("second fresh proof")
        };
        assert_eq!(newer_authority.handshake_sequence(), 2);
        assert!(
            matches!(
                runtime.enter_authorized_personal_session(&prepared),
                Err("personal.trust_context_changed")
            ),
            "a newer proof invalidates an already prepared older completion"
        );
        assert!(
            matches!(
                runtime.prepare_personal_session_authorization(&authority),
                Err("personal.trust_handshake_superseded")
            ),
            "a delayed completion cannot reinstall an older durable sequence"
        );
        let newer_prepared = runtime
            .prepare_personal_session_authorization(&newer_authority)
            .unwrap();
        let newest_authority = std::thread::scope(|threads| {
            let guard = runtime.enter_authorized_personal_session(&newer_prepared).unwrap();
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (completed_tx, completed_rx) = std::sync::mpsc::channel();
            let authenticate = &mut authenticate;
            let trust = &runtime;
            let next = threads.spawn(move || {
                assert!(matches!(trust.operation.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                started_tx.send(()).unwrap();
                let decision = authenticate(3_475, yichen_contracts::PDI_CLIENT_VERSION);
                completed_tx.send(()).unwrap();
                decision
            });
            started_rx.recv().unwrap();
            assert!(matches!(completed_rx.recv_timeout(std::time::Duration::from_millis(20)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
                "a second v2 completion cannot mutate trust during a v3 final commit guard");
            assert_eq!(runtime.mutation_epoch.load(Ordering::Acquire), newer_prepared.mutation_epoch);
            // Session installation is memory-only and finishes before this guard is released.
            assert_eq!(guard.current_authority().handshake_sequence(), 2);
            drop(guard);
            let PersonalPdiHostDecision::Trusted(next) = next.join().unwrap().unwrap() else {
                panic!("fresh completion after guarded installation")
            };
            next
        });
        assert_eq!(newest_authority.handshake_sequence(), 3);
        assert!(matches!(runtime.enter_authorized_personal_session(&newer_prepared),
            Err("personal.trust_context_changed")), "a gate delayed beyond another completion cannot reinstall its session");
        assert!(matches!(runtime.prepare_personal_session_authorization(&newer_authority),
            Err("personal.trust_handshake_superseded")));
        let newest_prepared = runtime.prepare_personal_session_authorization(&newest_authority).unwrap();
        runtime.deactivate().unwrap();
        assert!(matches!(
            runtime.enter_authorized_personal_session(&newest_prepared),
            Err("personal.trust_context_changed")
        ));
        assert!(runtime.authorize_personal_session(&authority).is_err());
        assert!(runtime.prepare_source_projection_read(&host_profile,&roster_host,&roster_source).is_err());
        runtime
            .activate(
                &host_profile,
                *identity.identity().identity_public_key(),
                &host,
                host_profile.personal_workspace_id(),
                "client-host",
                b"test-certificate",
                &"a".repeat(64),
                vec!["https://127.0.0.1:28450".into()],
                3_500,
            )
            .unwrap();
        let PersonalPdiHostDecision::Trusted(next) = authenticate(3_600, yichen_contracts::PDI_CLIENT_V3_VERSION).unwrap() else {
            panic!("trusted after restart")
        };
        assert_eq!(
            next.handshake_sequence(),
            4,
            "durable per-source sequence does not restart"
        );
        let prepared_before_revoke = runtime
            .prepare_personal_session_authorization(&next)
            .unwrap();
        std::thread::scope(|threads| {
            let guard = runtime.enter_authorized_personal_session(&prepared_before_revoke).unwrap();
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (completed_tx, completed_rx) = std::sync::mpsc::channel();
            let runtime = &runtime;
            let host_profile = &host_profile;
            let phone = &phone;
            let host = &host;
            let revoke = threads.spawn(move || {
                assert!(matches!(runtime.operation.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                started_tx.send(()).unwrap();
                let result = runtime.revoke(host_profile, phone.license().device_id().as_str(), host, 3_700);
                completed_tx.send(()).unwrap();
                result
            });
            started_rx.recv().unwrap();
            assert!(matches!(completed_rx.recv_timeout(std::time::Duration::from_millis(20)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
                "revocation cannot interleave between final trust admission and installation");
            assert_eq!(runtime.mutation_epoch.load(Ordering::Acquire), prepared_before_revoke.mutation_epoch);
            drop(guard);
            revoke.join().unwrap().unwrap();
        });
        assert!(matches!(
            runtime.enter_authorized_personal_session(&prepared_before_revoke),
            Err("personal.trust_context_changed")
        ));
        assert!(runtime.authorize_personal_session(&authority).is_err());
        assert!(runtime.prepare_source_projection_read(&host_profile,&roster_host,&roster_source).is_err());
        let history=runtime.roster_sources(&host_profile,&roster_host,PdiPersonalRosterAudienceV1::OwnerHistory).unwrap();
        assert!(history.iter().any(|entry|entry.source_ref.device_id==roster_source.device_id
            && entry.authorization==PdiPersonalRosterAuthorizationV1::Revoked));
        let current=runtime.roster_sources(&host_profile,&roster_host,PdiPersonalRosterAudienceV1::CurrentProjection).unwrap();
        assert!(!current.iter().any(|entry|entry.source_ref.device_id==roster_source.device_id));
        assert!(
            runtime
                .revalidate_same_root_session(
                    identity.identity().identity_public_key(),
                    host.license().device_id().as_str(),
                    host_profile.personal_workspace_id(),
                    phone.license().person_id().as_str(),
                    phone.license().device_id().as_str(),
                    &phone_key
                )
                .is_err()
        );
        assert!(matches!(
            authenticate(3_800, yichen_contracts::PDI_CLIENT_VERSION),
            Ok(PersonalPdiHostDecision::ApprovalRequired { .. })
        ));
    }

    #[test]
    fn client_only_binding_signature_lifetime_and_proof_fail_closed() {
        let profiles = TestProfiles::new();
        let identity = synthetic_identity(&profiles.root, "client-negative-root");
        let (profile, host, runtime, _) =
            synthetic_peer(&profiles.root, "negative-host", &identity);
        let (_, peer, _, _) = synthetic_peer(&profiles.root, "negative-peer", &identity);
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
            handshake_id: "negative-pdi".into(),
            target_workspace_id: profile.personal_workspace_id().into(),
            person_id: peer.license().person_id().as_str().into(),
            device_id: peer.license().device_id().as_str().into(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: yichen_contracts::PDI_CLIENT_CAPABILITIES
                .iter()
                .map(|value| (*value).into())
                .collect(),
            client_nonce: "a".repeat(64),
            client_time_unix_ms: 3_000,
        };
        let presentation =
            client_only_presentation(&identity, &peer, "real-native-source", &host, &hello, 3_000);
        let future =
            client_only_presentation(&identity, &peer, "real-native-source", &host, &hello, 123_003);
        let mut wrong_signature = presentation.clone();
        wrong_signature.client_credential.device_signature = "0".repeat(128);
        let mut wrong_target = presentation.clone();
        wrong_target.client_credential.claims.target_device_id = Some("f".repeat(32));
        let mut unscoped = presentation.clone();
        unscoped.client_credential.claims.target_device_id = None;
        unscoped.client_credential.claims.target_workspace_id = None;
        unscoped.client_credential.claims.handshake_id = None;
        unscoped.client_credential.claims.client_nonce = None;
        let mut wrong_root = presentation.clone();
        wrong_root.identity_public_key = "f".repeat(64);
        for (invalid, now) in [
            (wrong_signature, 3_002),
            (wrong_target, 3_002),
            (unscoped, 3_002),
            (wrong_root, 3_002),
            (future, 3_002),
            (presentation.clone(), 903_000),
        ] {
            let mut proof_called = false;
            assert!(
                runtime
                    .authenticate_client_only(
                        identity.identity().identity_public_key(),
                        host.license().device_id().as_str(),
                        profile.personal_workspace_id(),
                        &hello,
                        &invalid,
                        now,
                        |_| {
                            proof_called = true;
                            Ok(())
                        }
                    )
                    .is_err()
            );
            assert!(
                !proof_called,
                "bad public material cannot reach proof or trust admission"
            );
        }
        for now in [2_999, 3_002] {
            assert!(matches!(
                runtime.authenticate_client_only(
                    identity.identity().identity_public_key(),
                    host.license().device_id().as_str(),
                    profile.personal_workspace_id(),
                    &hello,
                    &presentation,
                    now,
                    |_| Err("fixture.proof_required")
                ),
                Err("fixture.proof_required")
            ));
        }
        assert!(runtime.snapshot(&profile).unwrap().applications.is_empty());
    }

    struct TestProfiles {
        root: PathBuf,
        first: IdentityLocalProfile,
        second: IdentityLocalProfile,
    }

    impl TestProfiles {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-personal-trust-runtime-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let identities = root.join("identities");
            let workspaces = root.join("workspaces");
            fs::create_dir_all(&identities).expect("identities root");
            fs::create_dir_all(&workspaces).expect("workspaces root");
            let service = IdentityProfileService::new();
            let first = service
                .open_or_create(
                    &identities,
                    &workspaces,
                    &PersonId::parse("1".repeat(64)).expect("first person"),
                )
                .expect("first profile");
            let second = service
                .open_or_create(
                    &identities,
                    &workspaces,
                    &PersonId::parse("2".repeat(64)).expect("second person"),
                )
                .expect("second profile");
            Self {
                root,
                first,
                second,
            }
        }
    }

    impl Drop for TestProfiles {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn application_ids_are_stable_and_bounded() {
        let first = stable_application_id("a", "b");
        assert_eq!(first, stable_application_id("a", "b"));
        assert_ne!(first, stable_application_id("a", "c"));
        assert_eq!(first.len(), 32);
    }

    #[test]
    fn identity_switch_cannot_read_the_previous_persons_trust_context() {
        let profiles = TestProfiles::new();
        let runtime = PersonalDeviceTrustRuntime::default();
        let public_key = PublicSigningKey::from_bytes([
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
            0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
            0xf7, 0x07, 0x51, 0x1a,
        ])
        .expect("public key");
        *runtime.active.lock().expect("active context") = Some(ActivePersonalTrustContext {
            profile: profiles.first.clone(),
            identity_public_key: public_key,
            current_device_id: "device-a".to_owned(),
        });

        assert!(matches!(
            runtime.snapshot(&profiles.second),
            Err("personal.trust_identity_mismatch")
        ));
        runtime.deactivate().expect("logout deactivation");
        assert!(matches!(
            runtime.snapshot(&profiles.second),
            Err("personal.hosting_required")
        ));
    }

    #[test]
    fn host_rejects_the_current_device_as_a_personal_peer() {
        assert_eq!(
            ensure_distinct_personal_device("device-a", "device-a"),
            Err("remote.peer_identity_rejected")
        );
        assert_eq!(
            ensure_distinct_personal_device("device-b", "device-a"),
            Ok(())
        );
    }

    #[test]
    fn current_and_trust_root_devices_are_not_revocable() {
        assert!(!personal_device_can_revoke("current", "current", "root"));
        assert!(!personal_device_can_revoke("root", "current", "root"));
        assert!(personal_device_can_revoke("peer", "current", "root"));
    }
}
