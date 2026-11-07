//! A task borrows an existing component namespace, not a path-based OS grant.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;
use crate::auth::AuthenticatedInterconnectScope;
use crate::component_host::ComponentToolLoanScope;
use crate::private_tool_host::{
    NativeCallerScope, NativeResultAuthority, PrivateToolCallerKind, PrivateToolHost,
    PrivateToolResourceAccessKind, PrivateToolResourceAccessProof,
};
use crate::private_tool_runtime::owner::{
    PrivateToolOwnerFinalizationMode, PrivateToolOwnerFinalizationProof,
};
use crate::private_tool_runtime::{
    PrivateToolOwnerHandoffAccessKind, PrivateToolOwnerHandoffProof,
};

#[path = "component_user_data_gc.rs"]
mod gc;
pub(crate) use gc::{ComponentUserDataCommittedHead, ComponentUserDataDocumentReadback};

const INVALID: &str = "component.user_data_loan_invalid";
const DENIED: &str = "component.user_data_loan_denied";
const RELEASED: &str = "component.user_data_loan_released";
const UNAVAILABLE: &str = "component.user_data_loan_unavailable";
const DELIVERY_CAPACITY: &str = "component.user_data_loan_delivery_capacity_reached";
const MAX_RESOURCES: usize = 32;
// The existing document store admits at most 512 chunks and retains two heads.
const MAX_DELIVERY_PATHS_PER_RESOURCE: usize = 514;
const MAX_DELIVERY_PATHS_PER_LOAN: usize = MAX_LIST_ENTRIES;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComponentUserDataLoanResourceKind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComponentUserDataLoanOperation {
    AtomicReplace,
    Delete,
    List,
    Read,
}

impl ComponentUserDataLoanOperation {
    fn feature(self) -> &'static str {
        match self {
            Self::AtomicReplace => "user_data.atomic_replace",
            Self::Delete => "user_data.delete",
            Self::List => "user_data.list",
            Self::Read => "user_data.read",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentUserDataLoanResourceDeclaration {
    pub(crate) resource_ref: String,
    pub(crate) kind: ComponentUserDataLoanResourceKind,
    pub(crate) relative_path: String,
    pub(crate) operations: Vec<ComponentUserDataLoanOperation>,
    #[serde(default)]
    pub(crate) delivery_read_paths: Vec<String>,
}

/// Captured SDK shape only, not a current grant or a deserializable capability.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct ComponentUserDataResourceProjection {
    pub(crate) resource_ref: String,
    pub(crate) kind: ComponentUserDataLoanResourceKind,
    pub(crate) relative_path: String,
    pub(crate) operations: Vec<ComponentUserDataLoanOperation>,
}

struct LoanResource {
    declaration: ComponentUserDataLoanResourceDeclaration,
    operations: BTreeSet<ComponentUserDataLoanOperation>,
}

impl LoanResource {
    fn contains(&self, path: &str) -> bool {
        path == self.declaration.relative_path
            || self.declaration.kind == ComponentUserDataLoanResourceKind::Directory
                && path
                    .strip_prefix(&self.declaration.relative_path)
                    .is_some_and(|suffix| suffix.starts_with('/'))
    }

    fn allows_path(&self, operation: ComponentUserDataLoanOperation, path: &str) -> bool {
        self.contains(path)
            && (self.declaration.kind == ComponentUserDataLoanResourceKind::File
                || operation == ComponentUserDataLoanOperation::List
                || path != self.declaration.relative_path)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoanPhase {
    Executing,
    DeliveryOnly,
    Released,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoanRole {
    Execution,
    OwnerHandoff,
}

struct LoanLifecycle {
    phase: LoanPhase,
    delivery_paths: BTreeMap<String, BTreeSet<String>>,
}

struct LoanState {
    role: LoanRole,
    loan_id: String,
    native_scope: AuthenticatedInterconnectScope,
    caller: NativeCallerScope,
    component_scope: ComponentToolLoanScope,
    user_data: DesktopComponentUserDataState,
    resources: BTreeMap<String, LoanResource>,
    lifecycle: Mutex<LoanLifecycle>,
}

/// Clones retain the same process-local authority and retirement state. There
/// is no constructor from a path, renderer owner ID, or persisted token.
#[derive(Clone)]
pub(crate) struct ComponentUserDataLoan {
    state: Arc<LoanState>,
}

/// Held by the original business owner's single writer, never handed to a
/// model tool handler. It cannot be converted into an execution capability.
#[derive(Clone)]
pub(crate) struct ComponentUserDataOwnerLoan {
    loan: ComponentUserDataLoan,
}

pub(crate) struct ComponentUserDataFinalizationReadback {
    pub(crate) relative_path: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) sha256: String,
    pub(crate) size_bytes: u64,
}

#[derive(Clone)]
enum AccessAuthority {
    Execution {
        broker: PrivateToolHost,
        proof: PrivateToolResourceAccessProof,
    },
    Delivery,
    OwnerHandoff {
        proof: PrivateToolOwnerHandoffProof,
    },
    Finalization {
        proof: PrivateToolOwnerFinalizationProof,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessTarget {
    Path,
    Document,
}

/// The native broker or the captured delivery owner constructs this seal.
/// Business JSON cannot deserialize it or substitute a different target.
#[derive(Clone)]
pub(crate) struct ComponentUserDataLoanAccess {
    state: Arc<LoanState>,
    authority: AccessAuthority,
    operation: ComponentUserDataLoanOperation,
    resource_ref: String,
    relative_path: String,
    target: AccessTarget,
}

impl ComponentUserDataLoan {
    pub(crate) fn capture(
        user_data: &DesktopComponentUserDataState,
        components: &DesktopComponentState,
        native_scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
        loan_id: &str,
        declarations: Vec<ComponentUserDataLoanResourceDeclaration>,
    ) -> Result<Self, &'static str> {
        Self::capture_for_role(
            user_data,
            components,
            native_scope,
            component_id,
            instance_id,
            loan_id,
            declarations,
            LoanRole::Execution,
        )
    }

    fn capture_for_role(
        user_data: &DesktopComponentUserDataState,
        components: &DesktopComponentState,
        native_scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
        loan_id: &str,
        declarations: Vec<ComponentUserDataLoanResourceDeclaration>,
        role: LoanRole,
    ) -> Result<Self, &'static str> {
        if !valid_ref(loan_id) {
            return Err(INVALID);
        }
        validate_person_id(&native_scope.native.owner_person_id)?;
        let (resources, lifecycle) = validate_resources(declarations)?;
        if role == LoanRole::Execution
            && resources.values().any(|resource| {
                resource
                    .operations
                    .contains(&ComponentUserDataLoanOperation::Delete)
            })
        {
            return Err(DENIED);
        }
        let features: BTreeSet<_> = resources
            .values()
            .flat_map(|resource| {
                resource
                    .operations
                    .iter()
                    .map(|operation| operation.feature())
            })
            .collect();
        let required: Vec<_> = features.into_iter().collect();
        let component_scope = components.capture_standard_tool_scope_for_loan(
            component_id,
            instance_id,
            &native_scope.native.owner_person_id,
            &native_scope.native.personal_workspace_id,
            COMPONENT_USER_DATA_PACKAGE_ID,
            &required,
        )?;
        let caller = NativeCallerScope::new(
            &native_scope.native.owner_person_id,
            &native_scope.native.personal_workspace_id,
            PrivateToolCallerKind::Component,
            component_id,
            instance_id,
        )?;
        Ok(Self {
            state: Arc::new(LoanState {
                role,
                loan_id: loan_id.to_owned(),
                native_scope: native_scope.clone(),
                caller,
                component_scope,
                user_data: user_data.clone(),
                resources,
                lifecycle: Mutex::new(lifecycle),
            }),
        })
    }

    pub(crate) fn authorize_private_call(
        &self,
        broker: &PrivateToolHost,
        authority: &NativeResultAuthority,
        call: &serde_json::Value,
        operation: ComponentUserDataLoanOperation,
        resource_ref: &str,
        relative_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        if self.state.role != LoanRole::Execution
            || operation == ComponentUserDataLoanOperation::Delete
        {
            return Err(DENIED);
        }
        self.resource_for(operation, resource_ref, relative_path)?;
        if self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?.phase != LoanPhase::Executing {
            return Err(RELEASED);
        }
        let kind = if operation == ComponentUserDataLoanOperation::AtomicReplace {
            PrivateToolResourceAccessKind::Write
        } else {
            PrivateToolResourceAccessKind::Read
        };
        let proof = broker.authorize_resource_access(authority, call, kind)?;
        if !proof.matches(&self.state.loan_id, &self.state.caller) || proof.kind() != kind {
            return Err(DENIED);
        }
        Ok(ComponentUserDataLoanAccess {
            state: Arc::clone(&self.state),
            authority: AccessAuthority::Execution {
                broker: broker.clone(),
                proof,
            },
            operation,
            resource_ref: resource_ref.to_owned(),
            relative_path: relative_path.to_owned(),
            target: AccessTarget::Path,
        })
    }

    /// This is only a captured owner's readback preparation. The outer native
    /// loan still proves the original execution/report before calling it.
    pub(crate) fn authorize_delivery_read(
        &self,
        native_scope: &AuthenticatedInterconnectScope,
        loan_id: &str,
        resource_ref: &str,
        relative_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        if self.state.role != LoanRole::Execution {
            return Err(DENIED);
        }
        self.check_owner(native_scope)?;
        if loan_id != self.state.loan_id {
            return Err(DENIED);
        }
        self.resource_for(
            ComponentUserDataLoanOperation::Read,
            resource_ref,
            relative_path,
        )?;
        let lifecycle = self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.phase != LoanPhase::DeliveryOnly
            || !lifecycle
                .delivery_paths
                .get(resource_ref)
                .is_some_and(|paths| paths.contains(relative_path))
        {
            return Err(DENIED);
        }
        Ok(ComponentUserDataLoanAccess {
            state: Arc::clone(&self.state),
            authority: AccessAuthority::Delivery,
            operation: ComponentUserDataLoanOperation::Read,
            resource_ref: resource_ref.to_owned(),
            relative_path: relative_path.to_owned(),
            target: AccessTarget::Path,
        })
    }

    pub(crate) fn read(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
    ) -> Result<ComponentUserDataReadResult, &'static str> {
        if access.target != AccessTarget::Path {
            return Err(DENIED);
        }
        self.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::Read,
            |_| {
                let root = self.state.user_data.existing_component_root(
                    self.state.component_scope.person_id(),
                    self.state.component_scope.component_id(),
                )?;
                read_from_root(root.as_deref(), &access.relative_path)
            },
        )
    }

    pub(crate) fn list(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
    ) -> Result<ComponentUserDataListResult, &'static str> {
        self.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::List,
            |_| {
                let root = self.state.user_data.existing_component_root(
                    self.state.component_scope.person_id(),
                    self.state.component_scope.component_id(),
                )?;
                list_from_root(root.as_deref(), &access.relative_path)
            },
        )
    }

    pub(crate) fn atomic_replace(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        bytes: &[u8],
    ) -> Result<ComponentUserDataMutationResult, &'static str> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("component.user_data_file_too_large");
        }
        self.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::AtomicReplace,
            |resource| {
                // Reserve before any possible publication. A lost/uncertain result
                // keeps the exact target readable; it does not prove a write.
                if self.state.role == LoanRole::Execution {
                    self.state
                        .lifecycle
                        .lock()
                        .map_err(|_| UNAVAILABLE)?
                        .reserve_delivery_path(resource, &access.relative_path)?;
                }
                let root = self.state.user_data.ensure_component_root(
                    self.state.component_scope.person_id(),
                    self.state.component_scope.component_id(),
                )?;
                atomic_replace_in_root_with_commit(&root, &access.relative_path, bytes, || {
                    let lifecycle = self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                    self.check_access_phase(access, &lifecycle)?;
                    self.check_existing_path(&access.relative_path)?;
                    let current = identity
                        .authenticated_interconnect_scope()?
                        .ok_or("identity.authentication_required")?;
                    self.check_owner(&current)?;
                    let native = identity.enter_interconnect_commit(&self.state.native_scope)?;
                    Ok((lifecycle, native))
                })?;
                Ok(ComponentUserDataMutationResult { applied: true })
            },
        )
    }

    pub(crate) fn retire_execution(&self) -> Result<(), &'static str> {
        let mut lifecycle = self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.phase == LoanPhase::Executing {
            lifecycle.phase = LoanPhase::DeliveryOnly;
        }
        Ok(())
    }

    pub(crate) fn release(&self) -> Result<(), &'static str> {
        let mut lifecycle = self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        lifecycle.phase = LoanPhase::Released;
        lifecycle.delivery_paths.clear();
        Ok(())
    }

    fn with_access<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        expected: ComponentUserDataLoanOperation,
        action: impl FnOnce(&LoanResource) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if !Arc::ptr_eq(&self.state, &access.state) || access.operation != expected {
            return Err(DENIED);
        }
        let resource = if access.target == AccessTarget::Document {
            if expected != ComponentUserDataLoanOperation::Read
                || self.state.role != LoanRole::OwnerHandoff
            {
                return Err(DENIED);
            }
            self.resource_for_document_read(&access.resource_ref, &access.relative_path)?
        } else {
            self.resource_for(expected, &access.resource_ref, &access.relative_path)?
        };
        let mutation_completed = Cell::new(false);
        let operation = || {
            components.with_borrowed_standard_tool_scope(&self.state.component_scope, || {
                let _operation = self
                    .state
                    .user_data
                    .operation
                    .lock()
                    .map_err(|_| "component.user_data_state_unavailable")?;
                self.check_access_phase(
                    access,
                    &*self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?,
                )?;
                self.check_owner(
                    &identity
                        .authenticated_interconnect_scope()?
                        .ok_or("identity.authentication_required")?,
                )?;
                self.check_existing_path(&access.relative_path)?;
                let result = action(resource)?;
                if matches!(
                    expected,
                    ComponentUserDataLoanOperation::AtomicReplace
                        | ComponentUserDataLoanOperation::Delete
                ) {
                    mutation_completed.set(true);
                }
                self.check_owner(
                    &identity
                        .authenticated_interconnect_scope()?
                        .ok_or("identity.authentication_required")?,
                )?;
                self.check_access_phase(
                    access,
                    &*self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?,
                )?;
                Ok(result)
            })
        };
        let result = match &access.authority {
            AccessAuthority::Execution { broker, proof } => {
                broker.with_resource_access(proof, operation)
            }
            AccessAuthority::Delivery => operation(),
            AccessAuthority::OwnerHandoff { proof } => proof.with_access(operation),
            AccessAuthority::Finalization { proof } => proof.with_access(operation),
        };
        result.map_err(|error| {
            if mutation_completed.get() {
                "component.user_data_write_outcome_unknown"
            } else {
                error
            }
        })
    }

    fn resource_for(
        &self,
        operation: ComponentUserDataLoanOperation,
        resource_ref: &str,
        path: &str,
    ) -> Result<&LoanResource, &'static str> {
        checked_path(path)?;
        if matches!(
            operation,
            ComponentUserDataLoanOperation::AtomicReplace | ComponentUserDataLoanOperation::Delete
        ) && relative_segments(path, false)?
            .iter()
            .any(|segment| segment.eq_ignore_ascii_case("handoff-finalization"))
        {
            return Err(DENIED);
        }
        let resource = self.state.resources.get(resource_ref).ok_or(DENIED)?;
        if !resource.operations.contains(&operation) || !resource.allows_path(operation, path) {
            return Err(DENIED);
        }
        Ok(resource)
    }

    fn check_existing_path(&self, relative_path: &str) -> Result<(), &'static str> {
        let component_root = self
            .state
            .user_data
            .identities_root
            .join(self.state.component_scope.person_id())
            .join("component-user-data")
            .join(self.state.component_scope.component_id());
        let target = relative_segments(relative_path, false)?.iter().fold(
            component_root,
            |mut path, segment| {
                path.push(segment);
                path
            },
        );
        gc::reject_existing_reparse_chain(&self.state.user_data.identities_root, &target)
    }

    fn resource_for_document_read(
        &self,
        resource_ref: &str,
        store_path: &str,
    ) -> Result<&LoanResource, &'static str> {
        checked_path(store_path)?;
        let resource = self.state.resources.get(resource_ref).ok_or(DENIED)?;
        if resource.declaration.kind != ComponentUserDataLoanResourceKind::Directory
            || !resource
                .operations
                .contains(&ComponentUserDataLoanOperation::Read)
            || !resource.contains(store_path)
        {
            return Err(DENIED);
        }
        Ok(resource)
    }

    fn check_access_phase(
        &self,
        access: &ComponentUserDataLoanAccess,
        lifecycle: &LoanLifecycle,
    ) -> Result<(), &'static str> {
        let permitted = match &access.authority {
            AccessAuthority::Execution { broker, proof } => {
                broker.validate_resource_access(proof)?;
                self.state.role == LoanRole::Execution && lifecycle.phase == LoanPhase::Executing
            }
            AccessAuthority::Delivery => {
                self.state.role == LoanRole::Execution
                    && lifecycle.phase == LoanPhase::DeliveryOnly
                    && access.operation == ComponentUserDataLoanOperation::Read
                    && lifecycle
                        .delivery_paths
                        .get(&access.resource_ref)
                        .is_some_and(|paths| paths.contains(&access.relative_path))
            }
            AccessAuthority::OwnerHandoff { proof } => {
                proof.require_current_session()?;
                self.state.role == LoanRole::OwnerHandoff && lifecycle.phase == LoanPhase::Executing
            }
            AccessAuthority::Finalization { proof } => {
                proof.require_current_session()?;
                self.state.role == LoanRole::OwnerHandoff
                    && lifecycle.phase == LoanPhase::Executing
                    && access.operation == ComponentUserDataLoanOperation::Read
            }
        };
        permitted.then_some(()).ok_or(RELEASED)
    }

    fn check_owner(&self, current: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
        let expected = &self.state.native_scope;
        if current.epoch != expected.epoch
            || current.native.owner_person_id != expected.native.owner_person_id
            || current.native.personal_workspace_id != expected.native.personal_workspace_id
            || current.native.native_principal_id != expected.native.native_principal_id
            || current.native.device_id != expected.native.device_id
        {
            return Err(DENIED);
        }
        Ok(())
    }
}

impl ComponentUserDataLoan {
    fn authorize_finalization_document_read(
        &self,
        proof: &PrivateToolOwnerFinalizationProof,
        resource_ref: &str,
        store_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        if self.state.role != LoanRole::OwnerHandoff
            || !proof.matches(&self.state.loan_id, &self.state.caller)
            || !proof.matches_store(resource_ref, store_path)
        {
            return Err(DENIED);
        }
        self.resource_for_document_read(resource_ref, store_path)?;
        if self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?.phase != LoanPhase::Executing {
            return Err(RELEASED);
        }
        Ok(ComponentUserDataLoanAccess {
            state: Arc::clone(&self.state),
            authority: AccessAuthority::Finalization {
                proof: proof.clone(),
            },
            operation: ComponentUserDataLoanOperation::Read,
            resource_ref: resource_ref.to_owned(),
            relative_path: store_path.to_owned(),
            target: AccessTarget::Document,
        })
    }

    fn with_verified_document<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        revision: u64,
        body_sha256: &str,
        verify: impl FnOnce(ComponentUserDataDocumentReadback) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if access.target != AccessTarget::Document {
            return Err(DENIED);
        }
        self.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::Read,
            |_| {
                let root = self
                    .state
                    .user_data
                    .existing_component_root(
                        self.state.component_scope.person_id(),
                        self.state.component_scope.component_id(),
                    )?
                    .ok_or("component.user_data_document_readback_mismatch")?;
                verify(gc::read_verified_document(
                    &self.state.user_data.identities_root,
                    &root,
                    &access.relative_path,
                    revision,
                    body_sha256,
                )?)
            },
        )
    }

    fn with_finalization_document<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        revision: u64,
        body_sha256: &str,
        finalization_id: &str,
        prepare: impl FnOnce(
            ComponentUserDataDocumentReadback,
            Option<Vec<u8>>,
        ) -> Result<PrivateToolOwnerFinalizationProof, &'static str>,
        confirm: impl FnOnce(
            &PrivateToolOwnerFinalizationProof,
            ComponentUserDataFinalizationReadback,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if access.target != AccessTarget::Document {
            return Err(DENIED);
        }
        let record_path = finalization_record_path(&access.relative_path, finalization_id)?;
        let attempted = Cell::new(false);
        let result = self.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::Read,
            |resource| {
                if !resource.allows_path(ComponentUserDataLoanOperation::Read, &record_path) {
                    return Err(DENIED);
                }
                self.check_existing_path(&record_path)?;
                let root = self
                    .state
                    .user_data
                    .existing_component_root(
                        self.state.component_scope.person_id(),
                        self.state.component_scope.component_id(),
                    )?
                    .ok_or("component.user_data_document_readback_mismatch")?;
                let document = gc::read_verified_document(
                    &self.state.user_data.identities_root,
                    &root,
                    &access.relative_path,
                    revision,
                    body_sha256,
                )?;
                let existing = read_from_root(Some(&root), &record_path)?.bytes;
                // Native callbacks only inspect or seal memory; they must not reenter this mutex.
                let proof = prepare(document, existing)?;
                if !proof.matches(&self.state.loan_id, &self.state.caller)
                    || !proof.matches_store(&access.resource_ref, &access.relative_path)
                    || proof.relative_path() != record_path
                {
                    return Err(DENIED);
                }
                let readback = finalization_record_io(
                    &root,
                    &record_path,
                    proof.expected_bytes(),
                    proof.mode(),
                    resource
                        .operations
                        .contains(&ComponentUserDataLoanOperation::AtomicReplace),
                    &attempted,
                    || {
                        let lifecycle = self.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                        self.check_access_phase(access, &lifecycle)?;
                        self.check_existing_path(&record_path)?;
                        self.check_owner(
                            &identity
                                .authenticated_interconnect_scope()?
                                .ok_or("identity.authentication_required")?,
                        )?;
                        let native =
                            identity.enter_interconnect_commit(&self.state.native_scope)?;
                        proof.validate_before_publish()?;
                        Ok((lifecycle, native))
                    },
                    || {
                        proof.validate_before_readback()?;
                        self.check_owner(
                            &identity
                                .authenticated_interconnect_scope()?
                                .ok_or("identity.authentication_required")?,
                        )?;
                        self.check_existing_path(&record_path)
                    },
                )?;
                confirm(&proof, readback)
            },
        );
        result.map_err(|error| {
            if attempted.get() {
                "component.user_data_write_outcome_unknown"
            } else {
                error
            }
        })
    }

    fn with_finalization_readback<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        proof: &PrivateToolOwnerFinalizationProof,
        resource_ref: &str,
        confirm: impl FnOnce(
            &PrivateToolOwnerFinalizationProof,
            ComponentUserDataFinalizationReadback,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if self.state.role != LoanRole::OwnerHandoff
            || !proof.matches(&self.state.loan_id, &self.state.caller)
        {
            return Err(DENIED);
        }
        let store_path = finalization_store_path(proof.relative_path())?;
        if !proof.matches_store(resource_ref, &store_path) {
            return Err(DENIED);
        }
        self.resource_for_document_read(resource_ref, &store_path)?;
        let access = ComponentUserDataLoanAccess {
            state: Arc::clone(&self.state),
            authority: AccessAuthority::Finalization {
                proof: proof.clone(),
            },
            operation: ComponentUserDataLoanOperation::Read,
            resource_ref: resource_ref.to_owned(),
            relative_path: proof.relative_path().to_owned(),
            target: AccessTarget::Path,
        };
        self.with_access(
            identity,
            components,
            &access,
            ComponentUserDataLoanOperation::Read,
            |_| {
                let root = self
                    .state
                    .user_data
                    .existing_component_root(
                        self.state.component_scope.person_id(),
                        self.state.component_scope.component_id(),
                    )?
                    .ok_or("component.user_data_finalization_missing")?;
                proof.validate_before_readback()?;
                let bytes = read_from_root(Some(&root), proof.relative_path())?
                    .bytes
                    .ok_or("component.user_data_finalization_missing")?;
                confirm(
                    proof,
                    confirmed_finalization_bytes(
                        proof.relative_path(),
                        proof.expected_bytes(),
                        bytes,
                    )?,
                )
            },
        )
    }
}

fn finalization_record_path(store: &str, id: &str) -> Result<String, &'static str> {
    checked_path(store)?;
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(INVALID);
    }
    let path = format!("{store}/handoff-finalization/{id}.json");
    checked_path(&path)?;
    Ok(path)
}

fn finalization_store_path(path: &str) -> Result<String, &'static str> {
    checked_path(path)?;
    let segments = relative_segments(path, false)?;
    if segments.len() < 3 || segments[segments.len() - 2] != "handoff-finalization" {
        return Err(INVALID);
    }
    let store = segments[..segments.len() - 2].join("/");
    let id = segments
        .last()
        .unwrap()
        .strip_suffix(".json")
        .ok_or(INVALID)?;
    if finalization_record_path(&store, id)? != path {
        return Err(INVALID);
    }
    Ok(store)
}

fn confirmed_finalization_bytes(
    path: &str,
    expected: &[u8],
    bytes: Vec<u8>,
) -> Result<ComponentUserDataFinalizationReadback, &'static str> {
    if expected.is_empty() || expected.len() > MAX_FILE_BYTES {
        return Err(INVALID);
    }
    if bytes != expected {
        return Err("component.user_data_finalization_conflict");
    }
    Ok(ComponentUserDataFinalizationReadback {
        relative_path: path.to_owned(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        size_bytes: bytes.len() as u64,
        bytes,
    })
}

fn finalization_record_io<G>(
    root: &Path,
    path: &str,
    expected: &[u8],
    mode: PrivateToolOwnerFinalizationMode,
    allow_first_publish: bool,
    attempted: &Cell<bool>,
    before_publish: impl FnOnce() -> Result<G, &'static str>,
    mut before_readback: impl FnMut() -> Result<(), &'static str>,
) -> Result<ComponentUserDataFinalizationReadback, &'static str> {
    finalization_store_path(path)?;
    if expected.is_empty() || expected.len() > MAX_FILE_BYTES {
        return Err(INVALID);
    }
    before_readback()?;
    if let Some(bytes) = read_from_root(Some(root), path)?.bytes {
        return confirmed_finalization_bytes(path, expected, bytes);
    }
    if mode != PrivateToolOwnerFinalizationMode::FirstPublish {
        return Err("component.user_data_finalization_missing");
    }
    if attempted.get() {
        return Err("component.user_data_write_outcome_unknown");
    }
    if !allow_first_publish {
        return Err(DENIED);
    }
    #[cfg(not(windows))]
    return Err("component.user_data_finalization_unsupported");
    #[cfg(windows)]
    {
        let published = atomic_replace_in_root_with_publish(
            root,
            path,
            expected,
            || {
                let guard = before_publish()?;
                attempted.set(true);
                Ok(guard)
            },
            |source, target| publish_component_user_data_file(source, target, false),
        );
        if !attempted.get() {
            published?;
        }
        // An uncertain create is only reconciled by reading this exact record, never replayed.
        let readback = (|| {
            before_readback()?;
            let bytes = read_from_root(Some(root), path)?
                .bytes
                .ok_or("component.user_data_finalization_missing")?;
            confirmed_finalization_bytes(path, expected, bytes)
        })();
        readback.map_err(|error| {
            if attempted.get() {
                "component.user_data_write_outcome_unknown"
            } else {
                error
            }
        })
    }
}

impl ComponentUserDataOwnerLoan {
    pub(crate) fn capture(
        user_data: &DesktopComponentUserDataState,
        components: &DesktopComponentState,
        native_scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
        loan_id: &str,
        declarations: Vec<ComponentUserDataLoanResourceDeclaration>,
    ) -> Result<Self, &'static str> {
        Ok(Self {
            loan: ComponentUserDataLoan::capture_for_role(
                user_data,
                components,
                native_scope,
                component_id,
                instance_id,
                loan_id,
                declarations,
                LoanRole::OwnerHandoff,
            )?,
        })
    }

    pub(crate) fn resource_projection(
        &self,
        loan_id: &str,
        caller: &NativeCallerScope,
    ) -> Result<Vec<ComponentUserDataResourceProjection>, &'static str> {
        if self.loan.state.role != LoanRole::OwnerHandoff
            || self.loan.state.loan_id != loan_id
            || &self.loan.state.caller != caller
        {
            return Err(DENIED);
        }
        // A released loan may expose its original receipt shape, never new I/O authority.
        Ok(self
            .loan
            .state
            .resources
            .values()
            .map(|resource| ComponentUserDataResourceProjection {
                resource_ref: resource.declaration.resource_ref.clone(),
                kind: resource.declaration.kind,
                relative_path: resource.declaration.relative_path.clone(),
                operations: resource.operations.iter().copied().collect(),
            })
            .collect())
    }

    pub(crate) fn authorize_owner_access(
        &self,
        proof: &PrivateToolOwnerHandoffProof,
        operation: ComponentUserDataLoanOperation,
        resource_ref: &str,
        relative_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        let kind = match operation {
            ComponentUserDataLoanOperation::AtomicReplace => {
                PrivateToolOwnerHandoffAccessKind::Write
            }
            ComponentUserDataLoanOperation::Delete => PrivateToolOwnerHandoffAccessKind::Gc,
            ComponentUserDataLoanOperation::Read | ComponentUserDataLoanOperation::List => {
                PrivateToolOwnerHandoffAccessKind::Read
            }
        };
        if !proof.matches(&self.loan.state.loan_id, &self.loan.state.caller) || proof.kind() != kind
        {
            return Err(DENIED);
        }
        if operation == ComponentUserDataLoanOperation::Delete
            && !proof.matches_gc(resource_ref, relative_path)
        {
            return Err(DENIED);
        }
        self.loan
            .resource_for(operation, resource_ref, relative_path)?;
        if self
            .loan
            .state
            .lifecycle
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .phase
            != LoanPhase::Executing
        {
            return Err(RELEASED);
        }
        Ok(ComponentUserDataLoanAccess {
            state: Arc::clone(&self.loan.state),
            authority: AccessAuthority::OwnerHandoff {
                proof: proof.clone(),
            },
            operation,
            resource_ref: resource_ref.to_owned(),
            relative_path: relative_path.to_owned(),
            target: AccessTarget::Path,
        })
    }

    pub(crate) fn authorize_document_read(
        &self,
        proof: &PrivateToolOwnerHandoffProof,
        resource_ref: &str,
        store_relative_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        if !proof.matches(&self.loan.state.loan_id, &self.loan.state.caller)
            || proof.kind() != PrivateToolOwnerHandoffAccessKind::Read
        {
            return Err(DENIED);
        }
        self.loan
            .resource_for_document_read(resource_ref, store_relative_path)?;
        if self
            .loan
            .state
            .lifecycle
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .phase
            != LoanPhase::Executing
        {
            return Err(RELEASED);
        }
        Ok(ComponentUserDataLoanAccess {
            state: Arc::clone(&self.loan.state),
            authority: AccessAuthority::OwnerHandoff {
                proof: proof.clone(),
            },
            operation: ComponentUserDataLoanOperation::Read,
            resource_ref: resource_ref.to_owned(),
            relative_path: store_relative_path.to_owned(),
            target: AccessTarget::Document,
        })
    }

    pub(crate) fn authorize_finalization_document_read(
        &self,
        proof: &PrivateToolOwnerFinalizationProof,
        resource_ref: &str,
        store_path: &str,
    ) -> Result<ComponentUserDataLoanAccess, &'static str> {
        self.loan
            .authorize_finalization_document_read(proof, resource_ref, store_path)
    }

    pub(crate) fn with_finalization_document<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        expected_revision: u64,
        expected_body_sha256: &str,
        finalization_id: &str,
        prepare: impl FnOnce(
            ComponentUserDataDocumentReadback,
            Option<Vec<u8>>,
        ) -> Result<PrivateToolOwnerFinalizationProof, &'static str>,
        confirm: impl FnOnce(
            &PrivateToolOwnerFinalizationProof,
            ComponentUserDataFinalizationReadback,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.loan.with_finalization_document(
            identity,
            components,
            access,
            expected_revision,
            expected_body_sha256,
            finalization_id,
            prepare,
            confirm,
        )
    }

    pub(crate) fn with_finalization_readback<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        proof: &PrivateToolOwnerFinalizationProof,
        resource_ref: &str,
        confirm: impl FnOnce(
            &PrivateToolOwnerFinalizationProof,
            ComponentUserDataFinalizationReadback,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.loan
            .with_finalization_readback(identity, components, proof, resource_ref, confirm)
    }

    pub(crate) fn read_verified_document(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        expected_revision: u64,
        expected_body_sha256: &str,
    ) -> Result<ComponentUserDataDocumentReadback, &'static str> {
        self.with_verified_document(
            identity,
            components,
            access,
            expected_revision,
            expected_body_sha256,
            Ok,
        )
    }

    pub(crate) fn with_verified_document<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        expected_revision: u64,
        expected_body_sha256: &str,
        verify: impl FnOnce(ComponentUserDataDocumentReadback) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.loan.with_verified_document(
            identity,
            components,
            access,
            expected_revision,
            expected_body_sha256,
            verify,
        )
    }

    pub(crate) fn with_verified_document_head<T>(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        head_slot: u8,
        observe: impl FnOnce(Option<ComponentUserDataCommittedHead>) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if access.target != AccessTarget::Document || head_slot > 1 {
            return Err(DENIED);
        }
        self.loan.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::Read,
            |_| {
                let root = self.loan.state.user_data.existing_component_root(
                    self.loan.state.component_scope.person_id(),
                    self.loan.state.component_scope.component_id(),
                )?;
                let head = match root {
                    None => None,
                    Some(root) => gc::read_verified_document_head(
                        &self.loan.state.user_data.identities_root,
                        &root,
                        &access.relative_path,
                        head_slot,
                    )?,
                };
                observe(head)
            },
        )
    }

    pub(crate) fn read(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
    ) -> Result<ComponentUserDataReadResult, &'static str> {
        self.loan.read(identity, components, access)
    }

    pub(crate) fn list(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
    ) -> Result<ComponentUserDataListResult, &'static str> {
        self.loan.list(identity, components, access)
    }

    pub(crate) fn atomic_replace(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
        bytes: &[u8],
    ) -> Result<ComponentUserDataMutationResult, &'static str> {
        self.loan
            .atomic_replace(identity, components, access, bytes)
    }

    pub(crate) fn release(&self) -> Result<(), &'static str> {
        self.loan.release()
    }

    pub(crate) fn delete(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        access: &ComponentUserDataLoanAccess,
    ) -> Result<ComponentUserDataMutationResult, &'static str> {
        self.loan.with_access(
            identity,
            components,
            access,
            ComponentUserDataLoanOperation::Delete,
            |resource| {
                let AccessAuthority::OwnerHandoff { proof } = &access.authority else {
                    return Err(DENIED);
                };
                if proof.kind() != PrivateToolOwnerHandoffAccessKind::Gc
                    || !proof.matches_gc(&access.resource_ref, &access.relative_path)
                {
                    return Err(DENIED);
                }
                if resource.declaration.kind != ComponentUserDataLoanResourceKind::Directory
                    || !resource
                        .operations
                        .contains(&ComponentUserDataLoanOperation::Read)
                {
                    return Err(DENIED);
                }
                let store_path = gc::store_relative_path(&access.relative_path)?;
                if !resource.contains(&format!("{store_path}/head-0.json"))
                    || !resource.contains(&format!("{store_path}/head-1.json"))
                {
                    return Err(DENIED);
                }
                let root = self.loan.state.user_data.existing_component_root(
                    self.loan.state.component_scope.person_id(),
                    self.loan.state.component_scope.component_id(),
                )?;
                let Some(root) = root else {
                    return Ok(ComponentUserDataMutationResult { applied: false });
                };
                gc::delete_confirmed_chunk(
                    &self.loan.state.user_data.identities_root,
                    &root,
                    &access.relative_path,
                    |actual_pair| {
                        if !proof.matches_gc(&access.resource_ref, &access.relative_path) {
                            return Err(DENIED);
                        }
                        if !proof.matches_gc_head_pair(actual_pair) {
                            return Err(DENIED);
                        }
                        proof.with_access(|| Ok(()))?;
                        let lifecycle =
                            self.loan.state.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                        self.loan.check_access_phase(access, &lifecycle)?;
                        self.loan.check_owner(
                            &identity
                                .authenticated_interconnect_scope()?
                                .ok_or("identity.authentication_required")?,
                        )?;
                        let native =
                            identity.enter_interconnect_commit(&self.loan.state.native_scope)?;
                        Ok((lifecycle, native))
                    },
                )
            },
        )
    }
}

impl LoanLifecycle {
    fn reserve_delivery_path(
        &mut self,
        resource: &LoanResource,
        path: &str,
    ) -> Result<(), &'static str> {
        if self.phase != LoanPhase::Executing {
            return Err(RELEASED);
        }
        if !resource
            .operations
            .contains(&ComponentUserDataLoanOperation::Read)
            || !resource
                .operations
                .contains(&ComponentUserDataLoanOperation::AtomicReplace)
        {
            return Ok(());
        }
        let retained = self
            .delivery_paths
            .get(&resource.declaration.resource_ref)
            .ok_or(UNAVAILABLE)?;
        if retained.contains(path) {
            return Ok(());
        }
        if retained.len() >= MAX_DELIVERY_PATHS_PER_RESOURCE
            || self
                .delivery_paths
                .values()
                .map(BTreeSet::len)
                .sum::<usize>()
                >= MAX_DELIVERY_PATHS_PER_LOAN
        {
            return Err(DELIVERY_CAPACITY);
        }
        self.delivery_paths
            .get_mut(&resource.declaration.resource_ref)
            .ok_or(UNAVAILABLE)?
            .insert(path.to_owned());
        Ok(())
    }
}

fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'@' | b'-')
        })
}

fn checked_path(path: &str) -> Result<(), &'static str> {
    let segments = relative_segments(path, false).map_err(|_| INVALID)?;
    if segments
        .iter()
        .any(|segment| segment.to_ascii_lowercase().starts_with("__yichen_"))
    {
        return Err(INVALID);
    }
    Ok(())
}

fn validate_resources(
    declarations: Vec<ComponentUserDataLoanResourceDeclaration>,
) -> Result<(BTreeMap<String, LoanResource>, LoanLifecycle), &'static str> {
    if declarations.is_empty() || declarations.len() > MAX_RESOURCES {
        return Err(INVALID);
    }
    let mut resources = BTreeMap::new();
    let mut delivery_paths = BTreeMap::new();
    let mut total_delivery_paths = 0;
    for declaration in declarations {
        checked_path(&declaration.relative_path)?;
        let operations: BTreeSet<_> = declaration.operations.iter().copied().collect();
        if !valid_ref(&declaration.resource_ref)
            || operations.is_empty()
            || operations.len() != declaration.operations.len()
            || declaration.kind == ComponentUserDataLoanResourceKind::File
                && operations.contains(&ComponentUserDataLoanOperation::List)
            || !operations.contains(&ComponentUserDataLoanOperation::Read)
                && !declaration.delivery_read_paths.is_empty()
            || declaration.delivery_read_paths.len() > MAX_DELIVERY_PATHS_PER_RESOURCE
            || resources.contains_key(&declaration.resource_ref)
            || operations.contains(&ComponentUserDataLoanOperation::Delete)
                && (declaration.kind != ComponentUserDataLoanResourceKind::Directory
                    || !operations.contains(&ComponentUserDataLoanOperation::Read))
        {
            return Err(INVALID);
        }
        let delivery: BTreeSet<_> = declaration.delivery_read_paths.iter().cloned().collect();
        if delivery.len() != declaration.delivery_read_paths.len() {
            return Err(INVALID);
        }
        let resource = LoanResource {
            declaration,
            operations,
        };
        for path in &delivery {
            checked_path(path)?;
            if !resource.allows_path(ComponentUserDataLoanOperation::Read, path) {
                return Err(DENIED);
            }
        }
        total_delivery_paths += delivery.len();
        if total_delivery_paths > MAX_DELIVERY_PATHS_PER_LOAN {
            return Err(DELIVERY_CAPACITY);
        }
        delivery_paths.insert(resource.declaration.resource_ref.clone(), delivery);
        resources.insert(resource.declaration.resource_ref.clone(), resource);
    }
    Ok((
        resources,
        LoanLifecycle {
            phase: LoanPhase::Executing,
            delivery_paths,
        },
    ))
}

#[cfg(test)]
#[path = "component_user_data_loan_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "component_user_data_finalization_tests.rs"]
mod finalization_tests;
