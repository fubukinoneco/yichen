//! Trusted local installation owner. User renderers never receive this state,
//! its identity scope, a workbench grant, or its verified package bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::Webview;
use yichen_components::{
    ComponentRuntimePackageMember, VerifiedComponentRuntimePackage,
    validate_component_runtime_package,
};
use yichen_contracts::{
    COMPONENT_RUNTIME_COMPRESSION_ALLOWANCE_BYTES, COMPONENT_RUNTIME_DESCRIPTOR_PATH,
    COMPONENT_RUNTIME_MAX_CODE_BYTES, COMPONENT_RUNTIME_MAX_COMPRESSION_RATIO,
    COMPONENT_RUNTIME_MAX_MEMBERS, COMPONENT_RUNTIME_MAX_UNPACKED_BYTES,
    COMPONENT_RUNTIME_MAX_ZIP_BYTES, ComponentRuntimeAssetRole, MOD_REPOSITORY_SCHEMA_VERSION,
    ModPackageKind, ModPackageManifest, ModPendingInstallRecord, ModPendingInstallStatus,
};
use yichen_mod_store::{
    PostgresModStore, RuntimeActivationExpectation, RuntimeActivationHead,
    RuntimeActivationReceipt, RuntimeFeature, RuntimeHead, RuntimeLocalConfirmation,
    RuntimeOwnerIdentity, RuntimePackageMaterial, RuntimePendingSnapshot, RuntimePinKind,
    RuntimeReviewEvidence, RuntimeReviewMaterial, RuntimeVersionPin, RuntimeVersionSnapshot,
};
use zip::{CompressionMethod, ZipArchive};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::desktop_instance::DesktopDataRootWriterLease;
use crate::ipc;
use crate::ipc_caller::is_main_renderer;
use crate::llm_workbench::NativeWorkbenchInterruptionProof;

const INVALID: &str = "mod_store.component_runtime_invalid";
const SCOPE_CHANGED: &str = "mod_store.component_runtime_scope_changed";
const UNAVAILABLE: &str = "mod_store.component_runtime_unavailable";
const MAX_REVIEW_PAGE_BYTES: usize = 8192;
const COMPONENT_INSTALL_GUIDE: &[u8] =
    include_bytes!("../../../../assets/help/component-install.md");
pub(crate) const MODSTORE_REVIEW_TASK_TYPE: &str = "modstore.component-runtime.review.v1";
pub(crate) const MODSTORE_MODULE_ID: &str = "yichen.modstore";
pub(crate) const MODSTORE_REVIEW_DECLARATION_REF: &str = "modstore.component-runtime.review.v1";

pub(crate) struct DesktopComponentPackageInstallState {
    host_session_ref: String,
    initialized_workspaces: Mutex<BTreeSet<(String, String)>>,
}

/// The original module's workbench adapter implements this using the original
/// accepted Task, report pull and ACK. No UI/author-provided result is accepted.
/// A dead workbench generation must reject, never reopen or replay its Task.
pub(crate) trait CompletedModStoreReviewPort {
    fn collect_completed_review(
        &self,
        identity: &DesktopIdentityState,
        subject: &ModStoreRuntimeReviewSubject,
    ) -> Result<RuntimeReviewMaterial, &'static str>;

    fn acknowledge_durable_review(
        &self,
        identity: &DesktopIdentityState,
        subject: &ModStoreRuntimeReviewSubject,
        material: &RuntimeReviewMaterial,
    ) -> Result<RuntimeReviewEvidence, &'static str>;
}

/// Installed bytes still need the existing host bootstrap, provider and feature
/// checks. There is deliberately no default or permissive implementation.
pub(crate) trait ComponentRuntimeActivationPort {
    fn validate_activation(
        &self,
        package: &VerifiedComponentRuntimePackage,
        approved_features: &[RuntimeFeature],
        context: &ComponentRuntimeActivationContext,
    ) -> Result<(), &'static str>;
}

/// Database preflight facts and the exact prior bytes. This is neither a
/// deserializable caller grant nor proof that a business schema can migrate.
#[derive(Clone, Debug)]
pub(crate) struct ComponentRuntimeActivationContext {
    pub(crate) expected: RuntimeActivationExpectation,
    pub(crate) previous_version: Option<RuntimeVersionSnapshot>,
}

impl ComponentRuntimeActivationContext {
    pub(crate) fn from_source_snapshot(
        source_generation: u64,
        head: &RuntimeHead,
        stored: RuntimeVersionSnapshot,
    ) -> Result<Self, &'static str> {
        let expected = RuntimeActivationExpectation {
            source_generation,
            previous_head: Some(RuntimeActivationHead {
                component_id: head.component_id.clone(),
                component_version: head.component_version.clone(),
                version_digest: stored.material.version_digest.clone(),
                generation: head.generation,
                admission_state: head.admission_state,
            }),
        };
        Self::from_database_versions(expected, Some(stored), &head.component_id)
    }

    fn from_database_versions(
        expected: RuntimeActivationExpectation,
        previous_version: Option<RuntimeVersionSnapshot>,
        component_id: &str,
    ) -> Result<Self, &'static str> {
        expected.validate_for(component_id).map_err(store_error)?;
        match (&expected.previous_head, &previous_version) {
            (None, None) => {}
            (Some(head), Some(previous))
                if previous.material.component_id == head.component_id
                    && previous.material.component_version == head.component_version
                    && previous.material.version_digest == head.version_digest => {}
            _ => return Err(INVALID),
        }
        Ok(Self {
            expected,
            previous_version,
        })
    }
}

pub(crate) struct VerifiedRuntimeZip {
    package: VerifiedComponentRuntimePackage,
    material: RuntimePackageMaterial,
    zip_sha256: String,
}

impl VerifiedRuntimeZip {
    pub(crate) fn author_package(&self) -> &VerifiedComponentRuntimePackage {
        &self.package
    }
}

pub(crate) struct ModStoreRuntimeReviewSubject {
    scope: AuthenticatedInterconnectScope,
    owner_instance_ref: String,
    frozen: RuntimePendingSnapshot,
    verified: VerifiedRuntimeZip,
    host_session_ref: String,
    review_coverage: Mutex<ReviewCoverage>,
}

#[derive(Default)]
pub(crate) struct ReviewCoverage {
    members: BTreeMap<String, Vec<(usize, usize)>>,
    handbook: Vec<(usize, usize)>,
}

pub(crate) enum ReviewMaterial<'a> {
    Member(&'a str),
    Handbook,
}

pub(crate) enum ModStoreReviewSubject {
    Component(ModStoreRuntimeReviewSubject),
    Archive(crate::mod_store_owned_archive::OwnedArchiveReviewSubject),
}

impl ModStoreReviewSubject {
    pub(crate) fn owner_instance_ref(&self) -> &str {
        match self { Self::Component(value) => value.owner_instance_ref(), Self::Archive(value) => value.owner_instance_ref() }
    }
    pub(crate) fn native_scope(&self) -> &AuthenticatedInterconnectScope {
        match self { Self::Component(value) => value.native_scope(), Self::Archive(value) => value.native_scope() }
    }
    pub(crate) fn authorize(&self, identity: &DesktopIdentityState) -> Result<(), &'static str> {
        match self { Self::Component(value) => value.authorize(identity), Self::Archive(value) => value.authorize(identity) }
    }
    pub(crate) fn handbook_ref(&self) -> &str {
        match self { Self::Component(_) => "handbooks/component_install.md", Self::Archive(value) => &value.binding.handbook_ref }
    }
    pub(crate) fn member_count(&self) -> usize {
        match self { Self::Component(value) => value.frozen().material.members.len(), Self::Archive(value) => value.binding.members.len() }
    }
    pub(crate) fn describe(&self, identity: &DesktopIdentityState) -> Result<Value, &'static str> {
        match self { Self::Component(value) => value.describe(identity), Self::Archive(value) => value.describe(identity) }
    }
    pub(crate) fn list_members(&self, identity: &DesktopIdentityState, offset: usize, limit: usize) -> Result<Value, &'static str> {
        match self { Self::Component(value) => value.list_members(identity, offset, limit),
            Self::Archive(value) => value.list_members(identity, offset, limit) }
    }
    pub(crate) fn read_member(&self, identity: &DesktopIdentityState, path: &str, offset: usize, limit: usize) -> Result<Value, &'static str> {
        match self { Self::Component(value) => value.read_member(identity, path, offset, limit),
            Self::Archive(value) => value.read_member(identity, path, offset, limit) }
    }
    pub(crate) fn read_handbook(&self, identity: &DesktopIdentityState, offset: usize, limit: usize) -> Result<Value, &'static str> {
        match self { Self::Component(value) => value.read_handbook(identity, offset, limit),
            Self::Archive(value) => value.read_handbook(identity, offset, limit) }
    }
    pub(crate) fn validate_review(&self, material: &RuntimeReviewMaterial) -> Result<(), &'static str> {
        match self {
            Self::Component(value) => material.validate_binding(&value.frozen().pending_id, &value.frozen().zip_sha256,
                &value.frozen().material),
            Self::Archive(value) => value.binding.validate_review(material),
        }.map_err(store_error)
    }
    #[cfg(test)]
    pub(crate) fn frozen(&self) -> &RuntimePendingSnapshot {
        let Self::Component(value) = self else { panic!("component fixture only") };
        value.frozen()
    }
    #[cfg(test)]
    pub(crate) fn component(&self) -> &ModStoreRuntimeReviewSubject {
        let Self::Component(value) = self else { panic!("component fixture only") };
        value
    }
    #[cfg(test)]
    pub(crate) fn package(&self) -> &VerifiedComponentRuntimePackage {
        self.component().package()
    }
}

#[derive(Serialize)]
pub(crate) struct RuntimeInstallPreview {
    pub pending_id: String,
    pub component_id: String,
    pub component_version: String,
    pub provider_id: String,
    pub zip_sha256: String,
    pub version_digest: String,
    pub permissions_digest: String,
    pub requested_features: Vec<yichen_mod_store::RuntimeRequestedFeature>,
}

impl DesktopComponentPackageInstallState {
    pub(crate) fn new(_writer: &DesktopDataRootWriterLease) -> Result<Self, &'static str> {
        if !cfg!(windows) {
            return Err("mod_store.component_runtime_platform_unsupported");
        }
        Ok(Self {
            host_session_ref: format!("component-host:{}", ipc::random_hex(32)?),
            initialized_workspaces: Mutex::new(BTreeSet::new()),
        })
    }

    pub(crate) fn host_session_ref(&self) -> &str {
        &self.host_session_ref
    }

    pub(crate) fn bind_runtime_workspace(
        &self,
        identity: &DesktopIdentityState,
        scope: &AuthenticatedInterconnectScope,
        writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
    ) -> Result<RuntimeOwnerIdentity, &'static str> {
        require_current(identity, scope)?;
        self.initialize_workspace(identity, writer, store, scope)?;
        Ok(owner_of(scope))
    }

    pub(crate) fn retire_interrupted_runtime_pins(
        &self,
        _writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        original: &RuntimeVersionPin,
        proof: &NativeWorkbenchInterruptionProof,
    ) -> Result<u64, &'static str> {
        if original.kind == RuntimePinKind::Instance
            || original.host_session_ref != self.host_session_ref
            || !proof.matches(
                &original.owner.person_id,
                &original.owner.workspace_id,
                &original.session_ref,
            )
        {
            return Err(SCOPE_CHANGED);
        }
        // Logical retirement only. The original code blobs and Unknown history
        // remain; this does not claim physical end or completion of old I/O.
        store
            .abandon_runtime_workbench_session(
                &original.owner,
                &self.host_session_ref,
                &original.session_ref,
                ipc::unix_time_ms()?,
            )
            .map_err(store_error)
    }

    /// Bytes must originate from the original trusted local import/picker UI.
    /// They are untrusted package data and confer no host file access.
    pub(crate) fn import_zip(
        &self,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
        writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        import_request_ref: &str,
        zip_bytes: &[u8],
    ) -> Result<RuntimeInstallPreview, &'static str> {
        require_current(identity, captured_host)?;
        let owner = owner_of(captured_host);
        self.initialize_workspace(identity, writer, store, captured_host)?;
        let verified = verify_runtime_zip(zip_bytes)?;
        let manifest = verified.package.author_manifest();
        let operation_key = operation_key(captured_host, import_request_ref, &verified.zip_sha256)?;
        let pending_id = format!("pending.{operation_key}");
        let package = ModPackageManifest {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            package_id: verified.package.descriptor().package_id.clone(),
            package_kind: ModPackageKind::Component,
            display_name: manifest.display_name.clone(),
            version_label: manifest.component_version.clone(),
            description: manifest.summary.clone(),
            zip_sha256: verified.zip_sha256.clone(),
            zip_size_bytes: zip_bytes.len() as u64,
            install_handbook_ref: "handbooks/component_install.md".to_owned(),
        };
        package.validate().map_err(|_| INVALID)?;
        require_current(identity, captured_host)?;
        let record = ModPendingInstallRecord {
            pending_id,
            package,
            zip_reference_id: format!("mod.zip.{operation_key}"),
            status: ModPendingInstallStatus::NeedsLlmReview,
            imported_at_unix_ms: ipc::unix_time_ms()?,
            llm_install_notes: None,
        };
        let frozen = store
            .freeze_local_runtime_pending(
                &owner,
                &record,
                &verified.material,
                zip_bytes,
                ipc::unix_time_ms()?,
            )
            .map_err(store_error)?;
        require_current(identity, captured_host)?;
        preview(&frozen)
    }

    pub(crate) fn capture_pending_review(
        &self,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
        writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        pending_id: &str,
    ) -> Result<Arc<ModStoreRuntimeReviewSubject>, &'static str> {
        require_current(identity, captured_host)?;
        self.initialize_workspace(identity, writer, store, captured_host)?;
        let owner = owner_of(captured_host);
        let frozen = match store.runtime_pending_snapshot(&owner, pending_id) {
            Ok(snapshot) => snapshot,
            Err(error) if error.kind() == yichen_mod_store::ModStoreErrorKind::NotFound => {
                let zip_bytes = store
                    .pending_repository_zip(pending_id)
                    .map_err(store_error)?;
                let verified = verify_runtime_zip(&zip_bytes)?;
                require_current(identity, captured_host)?;
                store
                    .freeze_runtime_pending(
                        &owner,
                        pending_id,
                        &verified.material,
                        &zip_bytes,
                        ipc::unix_time_ms()?,
                    )
                    .map_err(store_error)?
            }
            Err(error) => return Err(store_error(error)),
        };
        let verified = verify_runtime_zip(&frozen.zip_bytes)?;
        if verified.material != frozen.material || verified.zip_sha256 != frozen.zip_sha256 {
            return Err(INVALID);
        }
        let owner_instance_ref = format!(
            "modstore-review:{}",
            sha256(format!("{}\0{}", pending_id, frozen.zip_sha256).as_bytes())
        );
        require_current(identity, captured_host)?;
        Ok(Arc::new(ModStoreRuntimeReviewSubject {
            scope: captured_host.clone(),
            owner_instance_ref,
            frozen,
            verified,
            host_session_ref: self.host_session_ref.clone(),
            review_coverage: Mutex::new(ReviewCoverage::default()),
        }))
    }

    pub(crate) fn persist_completed_review(
        &self,
        identity: &DesktopIdentityState,
        store: &PostgresModStore,
        subject: &ModStoreRuntimeReviewSubject,
        port: &dyn CompletedModStoreReviewPort,
    ) -> Result<RuntimeInstallPreview, &'static str> {
        subject.authorize(identity)?;
        if subject.host_session_ref != self.host_session_ref {
            return Err(SCOPE_CHANGED);
        }
        subject.require_complete_material_coverage()?;
        let material = port.collect_completed_review(identity, subject)?;
        material
            .validate_binding(
                &subject.frozen.pending_id,
                &subject.frozen.zip_sha256,
                &subject.frozen.material,
            )
            .map_err(store_error)?;
        subject.authorize(identity)?;
        store
            .record_runtime_review_material(
                &subject.frozen.owner,
                &subject.frozen.pending_id,
                &material,
            )
            .map_err(store_error)?;
        if store
            .runtime_review_material(&subject.frozen.owner, &material.review_id)
            .map_err(store_error)?
            != material
        {
            return Err(INVALID);
        }
        subject.authorize(identity)?;
        let evidence = port.acknowledge_durable_review(identity, subject, &material)?;
        evidence.validate().map_err(store_error)?;
        if evidence.material != material {
            return Err(INVALID);
        }
        store
            .record_runtime_review(&subject.frozen.owner, &subject.frozen.pending_id, &evidence)
            .map_err(store_error)?;
        subject.authorize(identity)?;
        preview(&subject.frozen)
    }

    pub(crate) fn confirm_local(
        &self,
        caller: &Webview,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
        writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        confirmation_request_ref: &str,
        pending_id: &str,
        review_id: &str,
        approved_features: Vec<RuntimeFeature>,
    ) -> Result<RuntimeLocalConfirmation, &'static str> {
        if !is_main_renderer(caller) {
            return Err("mod_store.local_confirmation_required");
        }
        require_current(identity, captured_host)?;
        self.initialize_workspace(identity, writer, store, captured_host)?;
        let frozen = store
            .runtime_pending_snapshot(&owner_of(captured_host), pending_id)
            .map_err(store_error)?;
        let confirmation_id = format!(
            "component-confirm:{}",
            operation_key(
                captured_host,
                confirmation_request_ref,
                &format!(
                    "{}:{}:{}",
                    pending_id,
                    review_id,
                    sha256(&serde_json::to_vec(&approved_features).map_err(|_| INVALID)?)
                )
            )?
        );
        match store.runtime_install_confirmation(&frozen.owner, &confirmation_id) {
            Ok(original)
                if original.pending_id == pending_id
                    && original.review_id == review_id
                    && original.zip_sha256 == frozen.zip_sha256
                    && original.version_digest == frozen.material.version_digest
                    && original.approved_features == approved_features =>
            {
                require_current(identity, captured_host)?;
                return Ok(original);
            }
            Ok(_) => return Err(INVALID),
            Err(error) if error.kind() == yichen_mod_store::ModStoreErrorKind::NotFound => {}
            Err(error) => return Err(store_error(error)),
        }
        let confirmation = RuntimeLocalConfirmation {
            confirmation_id,
            review_id: review_id.to_owned(),
            pending_id: pending_id.to_owned(),
            zip_sha256: frozen.zip_sha256.clone(),
            version_digest: frozen.material.version_digest.clone(),
            permissions_digest: frozen.material.permissions_digest().map_err(store_error)?,
            approved_features,
            confirmed_previous_head: store
                .runtime_activation_expectation(&frozen.owner, &frozen.material.component_id)
                .map_err(store_error)?
                .previous_head,
            confirmed_at_unix_ms: ipc::unix_time_ms()?,
        };
        confirmation
            .validate(&frozen.material)
            .map_err(store_error)?;
        require_current(identity, captured_host)?;
        store
            .confirm_runtime_install_guarded(&frozen.owner, &confirmation, || {
                identity.enter_interconnect_commit(captured_host)
            })
            .map_err(store_error)?;
        require_current(identity, captured_host)?;
        Ok(confirmation)
    }

    pub(crate) fn activate_confirmed(
        &self,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
        writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        confirmation_id: &str,
        activation_id: &str,
        port: &dyn ComponentRuntimeActivationPort,
    ) -> Result<RuntimeActivationReceipt, &'static str> {
        require_current(identity, captured_host)?;
        self.initialize_workspace(identity, writer, store, captured_host)?;
        let owner = owner_of(captured_host);
        // An unknown commit is read back using its original activation ID before
        // any attempt to publish again. Changed identities cannot claim it.
        if let Some(receipt) = store
            .runtime_activation_receipt(&owner, activation_id)
            .map_err(store_error)?
        {
            if receipt.confirmation_id != confirmation_id {
                return Err(INVALID);
            }
            require_current(identity, captured_host)?;
            return Ok(receipt);
        }
        let confirmation = store
            .runtime_install_confirmation(&owner, confirmation_id)
            .map_err(store_error)?;
        let frozen = store
            .runtime_pending_snapshot(&owner, &confirmation.pending_id)
            .map_err(store_error)?;
        let verified = verify_runtime_zip(&frozen.zip_bytes)?;
        if verified.material != frozen.material {
            return Err(INVALID);
        }
        let expected = store
            .runtime_activation_expectation(&owner, &verified.material.component_id)
            .map_err(store_error)?;
        if expected.previous_head != confirmation.confirmed_previous_head {
            return Err("mod_store.component_runtime_state_conflict");
        }
        let previous_version = expected
            .previous_head
            .as_ref()
            .map(|head| {
                store
                    .runtime_version_snapshot(&owner, &head.component_id, &head.component_version)
                    .map_err(store_error)
            })
            .transpose()?;
        let context = ComponentRuntimeActivationContext::from_database_versions(
            expected,
            previous_version,
            &verified.material.component_id,
        )?;
        port.validate_activation(&verified.package, &confirmation.approved_features, &context)?;
        require_current(identity, captured_host)?;
        let receipt = store
            .activate_runtime_package_guarded(
                &owner,
                &frozen.pending_id,
                confirmation_id,
                activation_id,
                &verified.material,
                verified.package.members(),
                &context.expected,
                ipc::unix_time_ms()?,
                || identity.enter_interconnect_commit(captured_host),
            )
            .map_err(store_error)?;
        require_current(identity, captured_host)?;
        Ok(receipt)
    }

    fn initialize_workspace(
        &self,
        identity: &DesktopIdentityState,
        _writer: &DesktopDataRootWriterLease,
        store: &PostgresModStore,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        require_current(identity, scope)?;
        let owner = owner_of(scope);
        let key = (owner.person_id.clone(), owner.workspace_id.clone());
        let mut initialized = self
            .initialized_workspaces
            .lock()
            .map_err(|_| UNAVAILABLE)?;
        if !initialized.contains(&key) {
            store
                .abandon_previous_runtime_host_sessions(
                    &owner,
                    &self.host_session_ref,
                    ipc::unix_time_ms()?,
                )
                .map_err(store_error)?;
            require_current(identity, scope)?;
            initialized.insert(key);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn capture_review_subject_fixture(
    scope: AuthenticatedInterconnectScope,
    host_session_ref: &str,
    pending_id: &str,
    zip_bytes: &[u8],
) -> Result<Arc<ModStoreRuntimeReviewSubject>, &'static str> {
    let verified = verify_runtime_zip(zip_bytes)?;
    let frozen = RuntimePendingSnapshot {
        pending_id: pending_id.to_owned(),
        owner: owner_of(&scope),
        material: verified.material.clone(),
        zip_sha256: verified.zip_sha256.clone(),
        zip_bytes: Arc::from(zip_bytes),
    };
    let owner_instance_ref = format!(
        "modstore-review:{}",
        sha256(format!("{}\0{}", pending_id, frozen.zip_sha256).as_bytes())
    );
    Ok(Arc::new(ModStoreRuntimeReviewSubject {
        scope,
        owner_instance_ref,
        frozen,
        verified,
        host_session_ref: host_session_ref.to_owned(),
        review_coverage: Mutex::new(ReviewCoverage::default()),
    }))
}

#[cfg(test)]
pub(crate) fn require_review_coverage_fixture(
    subject: &ModStoreRuntimeReviewSubject,
) -> Result<(), &'static str> {
    subject.require_complete_material_coverage()
}

impl ModStoreRuntimeReviewSubject {
    pub(crate) fn owner_instance_ref(&self) -> &str {
        &self.owner_instance_ref
    }
    pub(crate) fn native_scope(&self) -> &AuthenticatedInterconnectScope {
        &self.scope
    }
    pub(crate) fn frozen(&self) -> &RuntimePendingSnapshot {
        &self.frozen
    }
    pub(crate) fn package(&self) -> &VerifiedComponentRuntimePackage {
        &self.verified.package
    }

    pub(crate) fn authorize(&self, identity: &DesktopIdentityState) -> Result<(), &'static str> {
        require_current(identity, &self.scope)
    }

    pub(crate) fn describe(&self, identity: &DesktopIdentityState) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        Ok(json!({
            "pending_id":self.frozen.pending_id,"zip_sha256":self.frozen.zip_sha256,
            "version_digest":self.frozen.material.version_digest,
            "permissions_digest":self.frozen.material.permissions_digest().map_err(store_error)?,
            "component_id":self.frozen.material.component_id,"component_version":self.frozen.material.component_version,
            "provider_id":self.frozen.material.provider_id,"requested_features":self.frozen.material.requested_features,
            "member_count":self.frozen.material.members.len(),
            "handbook_ref":"handbooks/component_install.md",
            "content_is_untrusted_review_data":true,
        }))
    }

    pub(crate) fn list_members(
        &self,
        identity: &DesktopIdentityState,
        offset: usize,
        limit: usize,
    ) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        if limit == 0 || limit > 100 || offset > self.frozen.material.members.len() {
            return Err(INVALID);
        }
        let end = offset
            .saturating_add(limit)
            .min(self.frozen.material.members.len());
        Ok(
            json!({"members":&self.frozen.material.members[offset..end],"next_offset":end,
                  "complete":end==self.frozen.material.members.len()}),
        )
    }

    pub(crate) fn read_member(
        &self,
        identity: &DesktopIdentityState,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        let bytes = self.verified.package.members().get(path).ok_or(INVALID)?;
        let page = review_text_page(bytes, offset, limit)?;
        self.review_coverage
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .record(
                ReviewMaterial::Member(path),
                offset,
                page.get("next_offset")
                    .and_then(Value::as_u64)
                    .ok_or(INVALID)? as usize,
            )?;
        Ok(page)
    }

    pub(crate) fn read_handbook(
        &self,
        identity: &DesktopIdentityState,
        offset: usize,
        limit: usize,
    ) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        let page = review_text_page(COMPONENT_INSTALL_GUIDE, offset, limit)?;
        self.review_coverage
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .record(
                ReviewMaterial::Handbook,
                offset,
                page.get("next_offset")
                    .and_then(Value::as_u64)
                    .ok_or(INVALID)? as usize,
            )?;
        Ok(page)
    }

    fn require_complete_material_coverage(&self) -> Result<(), &'static str> {
        let coverage = self.review_coverage.lock().map_err(|_| UNAVAILABLE)?;
        for (path, length) in self
            .verified
            .package
            .descriptor()
            .assets
            .iter()
            .filter(|asset| asset.role != ComponentRuntimeAssetRole::Image)
            .map(|asset| (asset.path.as_str(), asset.size_bytes as usize))
            .chain(std::iter::once((
                COMPONENT_RUNTIME_DESCRIPTOR_PATH,
                self.verified
                    .package
                    .members()
                    .get(COMPONENT_RUNTIME_DESCRIPTOR_PATH)
                    .ok_or(INVALID)?
                    .len(),
            )))
        {
            if !coverage.complete(ReviewMaterial::Member(path), length) {
                return Err("mod_store.runtime_review_materials_incomplete");
            }
        }
        if !coverage.complete(ReviewMaterial::Handbook, COMPONENT_INSTALL_GUIDE.len()) {
            return Err("mod_store.runtime_review_materials_incomplete");
        }
        Ok(())
    }
}

impl ReviewCoverage {
    pub(crate) fn record(&mut self, material: ReviewMaterial<'_>, start: usize, end: usize) -> Result<(), &'static str> {
        if end < start {
            return Err(INVALID);
        }
        let intervals = match material {
            ReviewMaterial::Member(path) => self.members.entry(path.to_owned()).or_default(),
            ReviewMaterial::Handbook => &mut self.handbook,
        };
        if intervals.len() >= 1024 {
            return Err("mod_store.runtime_review_coverage_limit");
        }
        intervals.push((start, end));
        intervals.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(intervals.len());
        for &(left, right) in intervals.iter() {
            if let Some(last) = merged.last_mut().filter(|last| left <= last.1) {
                last.1 = last.1.max(right);
            } else {
                merged.push((left, right));
            }
        }
        *intervals = merged;
        Ok(())
    }
    pub(crate) fn complete(&self, material: ReviewMaterial<'_>, size: usize) -> bool {
        let ranges = match material {
            ReviewMaterial::Member(path) => self.members.get(path).map_or(&[][..], Vec::as_slice),
            ReviewMaterial::Handbook => self.handbook.as_slice(),
        };
        ranges == [(0, size)]
    }
}

pub(crate) fn verify_runtime_zip(bytes: &[u8]) -> Result<VerifiedRuntimeZip, &'static str> {
    let members = read_runtime_zip_members(bytes)?;
    let package = validate_component_runtime_package(members).map_err(|_| INVALID)?;
    let material = RuntimePackageMaterial::from_verified_members(
        package.author_manifest(),
        &package.descriptor().package_id,
        package.version_digest().to_owned(),
        package.members(),
    )
    .map_err(store_error)?;
    Ok(VerifiedRuntimeZip {
        package,
        material,
        zip_sha256: sha256(bytes),
    })
}

fn read_runtime_zip_members(
    bytes: &[u8],
) -> Result<Vec<ComponentRuntimePackageMember>, &'static str> {
    preflight_zip32(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| INVALID)?;
    if archive.offset() != 0
        || archive.len() == 0
        || archive.len() > COMPONENT_RUNTIME_MAX_MEMBERS
        || archive.has_overlapping_files().map_err(|_| INVALID)?
        || !archive.comment().is_empty()
        || archive.zip64_comment().is_some()
    {
        return Err(INVALID);
    }
    let mut members = Vec::with_capacity(archive.len());
    let mut names = BTreeSet::new();
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|_| INVALID)?;
        let path = entry.name().to_owned();
        if !entry.is_file()
            || entry.is_symlink()
            || entry.encrypted()
            || entry.name_raw() != path.as_bytes()
            || !canonical_member_name(&path)
            || !names.insert(path.to_ascii_lowercase())
            || entry.compression() != CompressionMethod::Stored
            || entry.size() > COMPONENT_RUNTIME_MAX_CODE_BYTES as u64
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || entry.size()
                > entry
                    .compressed_size()
                    .saturating_mul(COMPONENT_RUNTIME_MAX_COMPRESSION_RATIO)
                    .saturating_add(COMPONENT_RUNTIME_COMPRESSION_ALLOWANCE_BYTES)
        {
            return Err(INVALID);
        }
        total = total.checked_add(entry.size()).ok_or(INVALID)?;
        if total > COMPONENT_RUNTIME_MAX_UNPACKED_BYTES as u64 {
            return Err(INVALID);
        }
        let size = entry.size();
        let mut member_bytes = Vec::with_capacity(usize::try_from(size).map_err(|_| INVALID)?);
        entry
            .take(size + 1)
            .read_to_end(&mut member_bytes)
            .map_err(|_| INVALID)?;
        if member_bytes.len() as u64 != size {
            return Err(INVALID);
        }
        members.push(ComponentRuntimePackageMember {
            path,
            bytes: member_bytes,
        });
    }
    Ok(members)
}

// This is only a pre-allocation count/size gate. The existing ZIP library parses
// and validates the archive and local/central records; no extraction is performed.
fn preflight_zip32(bytes: &[u8]) -> Result<(), &'static str> {
    preflight_zip32_limits(bytes, COMPONENT_RUNTIME_MAX_ZIP_BYTES, COMPONENT_RUNTIME_MAX_MEMBERS)
}

pub(crate) fn preflight_zip32_limits(bytes: &[u8], max_bytes: usize, max_members: usize) -> Result<(), &'static str> {
    if bytes.len() < 22 || bytes.len() > max_bytes {
        return Err(INVALID);
    }
    let footer = &bytes[bytes.len() - 22..];
    let count = usize::from(u16::from_le_bytes([footer[10], footer[11]]));
    let central_size = u32::from_le_bytes(footer[12..16].try_into().map_err(|_| INVALID)?) as usize;
    let central_start =
        u32::from_le_bytes(footer[16..20].try_into().map_err(|_| INVALID)?) as usize;
    if footer[..4] != *b"PK\x05\x06"
        || footer[4..8] != [0; 4]
        || footer[8..10] != footer[10..12]
        || footer[20..22] != [0; 2]
        || count == 0
        || count > max_members
        || central_start.checked_add(central_size) != Some(bytes.len() - 22)
        || central_size < count * 46
    {
        return Err(INVALID);
    }
    Ok(())
}

pub(crate) fn canonical_member_name(path: &str) -> bool {
    path.len() <= 512
        && path.is_ascii()
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| yichen_file_native::validate_new_name(part).is_ok())
}

pub(crate) fn review_text_page(bytes: &[u8], offset: usize, limit: usize) -> Result<Value, &'static str> {
    if limit == 0 || limit > MAX_REVIEW_PAGE_BYTES {
        return Err(INVALID);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "mod_store.review_member_not_utf8")?;
    if offset > bytes.len() || !text.is_char_boundary(offset) {
        return Err(INVALID);
    }
    let mut end = offset.saturating_add(limit).min(bytes.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset && offset < bytes.len() {
        return Err(INVALID);
    }
    Ok(
        json!({"text":&text[offset..end],"offset":offset,"next_offset":end,"total_bytes":bytes.len(),"complete":end==bytes.len()}),
    )
}

fn preview(frozen: &RuntimePendingSnapshot) -> Result<RuntimeInstallPreview, &'static str> {
    Ok(RuntimeInstallPreview {
        pending_id: frozen.pending_id.clone(),
        component_id: frozen.material.component_id.clone(),
        component_version: frozen.material.component_version.clone(),
        provider_id: frozen.material.provider_id.clone(),
        zip_sha256: frozen.zip_sha256.clone(),
        version_digest: frozen.material.version_digest.clone(),
        permissions_digest: frozen.material.permissions_digest().map_err(store_error)?,
        requested_features: frozen.material.requested_features.clone(),
    })
}
fn owner_of(scope: &AuthenticatedInterconnectScope) -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity {
        person_id: scope.native.owner_person_id.clone(),
        workspace_id: scope.native.personal_workspace_id.clone(),
    }
}
fn require_current(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    identity
        .with_current_interconnect_scope(scope, |_| Ok(()))
        .map_err(|_| SCOPE_CHANGED)
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn operation_key(
    scope: &AuthenticatedInterconnectScope,
    request_ref: &str,
    content_ref: &str,
) -> Result<String, &'static str> {
    if request_ref.is_empty()
        || request_ref.len() > 192
        || !request_ref.is_ascii()
        || request_ref
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        return Err(INVALID);
    }
    Ok(sha256(
        format!(
            "{}\0{}\0{}\0{}",
            scope.native.owner_person_id,
            scope.native.personal_workspace_id,
            request_ref,
            content_ref
        )
        .as_bytes(),
    ))
}
fn store_error(error: yichen_mod_store::ModStoreError) -> &'static str {
    match error.kind() {
        yichen_mod_store::ModStoreErrorKind::EffectUncertain => {
            "mod_store.component_runtime_effect_unknown"
        }
        yichen_mod_store::ModStoreErrorKind::Unauthorized => {
            "mod_store.component_runtime_owner_denied"
        }
        yichen_mod_store::ModStoreErrorKind::StateConflict => {
            "mod_store.component_runtime_state_conflict"
        }
        yichen_mod_store::ModStoreErrorKind::IntegrityMismatch => {
            "mod_store.component_runtime_integrity_mismatch"
        }
        _ => UNAVAILABLE,
    }
}

#[cfg(test)]
#[path = "component_package_install_tests.rs"]
mod tests;
