//! Native module input capabilities. The original business owner supplies the
//! source; this adapter neither resolves filesystem paths nor owns its data.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::DesktopIdentityState;
use crate::llm_workbench::NativeWorkbenchSession;
use crate::module_llm_workbench::{AuthorizedModuleWorkbenchScope, ModuleWorkbenchTaskOperation};
use crate::private_tool_host::{
    NativeCallerScope, NativeResultAuthority, PrivateToolBinding, PrivateToolHost,
    PrivateToolResourceAccessKind,
};
use crate::private_tool_measurements::{
    PrivateToolIoKind, PrivateToolIoOutcome, PrivateToolMeasurementBoundary,
    PrivateToolMeasurements,
};

const INVALID: &str = "llm.workbench.private_tool.readonly_input_invalid";
const DENIED: &str = "llm.workbench.private_tool.readonly_input_scope_mismatch";
const CONFLICT: &str = "llm.workbench.private_tool.readonly_input_conflict";
const RESULT_LIMIT: &str = "llm.workbench.private_tool.readonly_input_result_limit";
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub(crate) const MAX_READONLY_TEXT_PAGE_BYTES: u32 = 8192;
const MAX_LIST_ITEMS: u32 = 100;
const MAX_JSON_RESULT_BYTES: u64 = 240 * 1024;

/// Native-only and deliberately without path, mutation, or Task operations.
/// Implementations call the original owner's bounded read APIs, including its
/// authoritative coverage and lifecycle checks, rather than a second reader.
pub(crate) trait NativeReadonlyInputSource: Send + Sync {
    fn describe(&self, identity: &DesktopIdentityState) -> Result<Value, &'static str>;
    fn list(
        &self,
        identity: &DesktopIdentityState,
        offset: u64,
        limit: u32,
    ) -> Result<NativeReadonlyInputListPage, &'static str>;
    fn read_text_page(
        &self,
        identity: &DesktopIdentityState,
        entry_ref: &str,
        offset: u64,
        limit: u32,
    ) -> Result<NativeReadonlyInputTextPage, &'static str>;
}

#[derive(Serialize)]
pub(crate) struct NativeReadonlyInputListPage {
    pub(crate) items: Vec<Value>,
    pub(crate) offset: u64,
    pub(crate) next_offset: u64,
    pub(crate) total_items: u64,
    pub(crate) complete: bool,
}

#[derive(Serialize)]
pub(crate) struct NativeReadonlyInputTextPage {
    pub(crate) text: String,
    pub(crate) offset: u64,
    pub(crate) next_offset: u64,
    pub(crate) total_bytes: u64,
    pub(crate) complete: bool,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeReadonlyInputOperationKind {
    Describe,
    List,
    ReadTextPage,
}

#[derive(Clone, Serialize)]
pub(crate) struct NativeReadonlyInputResourceProjection {
    resource_ref: String,
    kind: &'static str,
    representation: &'static str,
    operations: Vec<NativeReadonlyInputOperationKind>,
    max_list_items: u32,
    max_text_page_bytes: u32,
    max_result_bytes: u64,
}

impl NativeReadonlyInputResourceProjection {
    pub(super) fn resource_ref(&self) -> &str {
        &self.resource_ref
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum NativeReadonlyInputOperation {
    // A unit variant would let serde ignore extra fields despite the enum policy.
    Describe {},
    List {
        offset: u64,
        limit: u32,
    },
    ReadTextPage {
        entry_ref: String,
        offset: u64,
        limit: u32,
    },
}

impl NativeReadonlyInputOperation {
    fn kind(&self) -> NativeReadonlyInputOperationKind {
        match self {
            Self::Describe {} => NativeReadonlyInputOperationKind::Describe,
            Self::List { .. } => NativeReadonlyInputOperationKind::List,
            Self::ReadTextPage { .. } => NativeReadonlyInputOperationKind::ReadTextPage,
        }
    }

    fn validate(&self, limits: NativeReadonlyInputLimits) -> Result<(), &'static str> {
        let valid = match self {
            Self::Describe {} => true,
            Self::List { offset, limit } => {
                *offset <= MAX_SAFE_INTEGER && (1..=limits.max_list_items).contains(limit)
            }
            Self::ReadTextPage {
                entry_ref,
                offset,
                limit,
            } => {
                logical_entry_ref(entry_ref)
                    && *offset <= MAX_SAFE_INTEGER
                    && (1..=limits.max_text_page_bytes).contains(limit)
            }
        };
        if valid { Ok(()) } else { Err(INVALID) }
    }

    fn measurement_key(&self) -> String {
        match self {
            Self::Describe {} => "describe".to_owned(),
            Self::List { offset, limit } => format!("list:{offset}:{limit}"),
            Self::ReadTextPage {
                entry_ref,
                offset,
                limit,
            } => {
                format!("text:{entry_ref}:{offset}:{limit}")
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeReadonlyInputLimits {
    pub(crate) max_list_items: u32,
    pub(crate) max_text_page_bytes: u32,
    pub(crate) max_json_result_bytes: u64,
}

impl NativeReadonlyInputLimits {
    fn validate(self) -> Result<(), &'static str> {
        if !(1..=MAX_LIST_ITEMS).contains(&self.max_list_items)
            || !(1..=MAX_READONLY_TEXT_PAGE_BYTES).contains(&self.max_text_page_bytes)
            || !(1..=MAX_JSON_RESULT_BYTES).contains(&self.max_json_result_bytes)
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Clone)]
struct BindingOperations {
    binding: PrivateToolBinding,
    operations: BTreeSet<NativeReadonlyInputOperationKind>,
}

/// A business-owner proposal, not authority or a Worker seal. Preparation must
/// bind it to its exact original native scope, session, loan and prepared tools.
pub(crate) struct NativeReadonlyInputGrant {
    resource_ref: String,
    source: Arc<dyn NativeReadonlyInputSource>,
    bindings: Vec<BindingOperations>,
    limits: NativeReadonlyInputLimits,
}

impl NativeReadonlyInputGrant {
    pub(crate) fn new(
        resource_ref: &str,
        source: Arc<dyn NativeReadonlyInputSource>,
        bindings: Vec<(PrivateToolBinding, Vec<NativeReadonlyInputOperationKind>)>,
        limits: NativeReadonlyInputLimits,
    ) -> Result<Self, &'static str> {
        limits.validate()?;
        if !reference(resource_ref) || bindings.is_empty() || bindings.len() > 1024 {
            return Err(INVALID);
        }
        let mut captured: Vec<BindingOperations> = Vec::with_capacity(bindings.len());
        for (binding, operations) in bindings {
            let count = operations.len();
            let operations: BTreeSet<_> = operations.into_iter().collect();
            if operations.is_empty()
                || count != operations.len()
                || binding.max_result_bytes == 0
                || captured.iter().any(|other| other.binding == binding)
            {
                return Err(INVALID);
            }
            captured.push(BindingOperations {
                binding,
                operations,
            });
        }
        Ok(Self {
            resource_ref: resource_ref.to_owned(),
            source,
            bindings: captured,
            limits,
        })
    }
}

/// No Deserialize or reconstruction by resource/source name. Every source Arc
/// remains the exact native object captured by the original preparation.
#[derive(Clone)]
pub(crate) struct CapturedReadonlyInput {
    scope: AuthorizedModuleWorkbenchScope,
    caller: NativeCallerScope,
    loan_id: String,
    task_type_id: Option<String>,
    resource_ref: String,
    source: Arc<dyn NativeReadonlyInputSource>,
    bindings: Vec<BindingOperations>,
    limits: NativeReadonlyInputLimits,
}

impl CapturedReadonlyInput {
    pub(super) fn projection(&self) -> NativeReadonlyInputResourceProjection {
        let operations: BTreeSet<_> = self
            .bindings
            .iter()
            .flat_map(|binding| binding.operations.iter().copied())
            .collect();
        NativeReadonlyInputResourceProjection {
            resource_ref: self.resource_ref.clone(),
            kind: "readonly_input",
            representation: "readonly_input",
            operations: operations.into_iter().collect(),
            max_list_items: self.limits.max_list_items,
            max_text_page_bytes: self.limits.max_text_page_bytes,
            max_result_bytes: self
                .bindings
                .iter()
                .fold(self.limits.max_json_result_bytes, |maximum, binding| {
                    maximum.min(binding.binding.max_result_bytes)
                }),
        }
    }

    pub(crate) fn capture_all(
        scope: &AuthorizedModuleWorkbenchScope,
        identity: &DesktopIdentityState,
        loan_id: &str,
        task_type_id: Option<&str>,
        prepared_bindings: &[PrivateToolBinding],
        grants: Vec<NativeReadonlyInputGrant>,
    ) -> Result<HashMap<String, Self>, &'static str> {
        if !reference(loan_id) || grants.len() > 128 {
            return Err(INVALID);
        }
        let caller = scope.native_private_caller(identity, task_type_id)?;
        let mut inputs = HashMap::new();
        for grant in grants {
            if inputs.contains_key(&grant.resource_ref) {
                return Err(CONFLICT);
            }
            if grant
                .bindings
                .iter()
                .any(|value| !prepared_bindings.contains(&value.binding))
            {
                return Err(DENIED);
            }
            inputs.insert(
                grant.resource_ref.clone(),
                Self {
                    scope: scope.clone(),
                    caller: caller.native_scope().clone(),
                    loan_id: loan_id.to_owned(),
                    task_type_id: task_type_id.map(str::to_owned),
                    resource_ref: grant.resource_ref,
                    source: grant.source,
                    bindings: grant.bindings,
                    limits: grant.limits,
                },
            );
        }
        scope.authorize(identity, ModuleWorkbenchTaskOperation::Submit, task_type_id)?;
        Ok(inputs)
    }

    pub(super) fn require_registration(
        &self,
        resource_ref: &str,
        loan_id: &str,
        caller: &NativeCallerScope,
        session: Option<&NativeWorkbenchSession>,
        prepared_bindings: &[PrivateToolBinding],
    ) -> Result<(), &'static str> {
        if resource_ref != self.resource_ref
            || self
                .bindings
                .iter()
                .any(|value| !prepared_bindings.contains(&value.binding))
        {
            return Err(DENIED);
        }
        self.require_binding(loan_id, caller, session)
    }

    pub(super) fn authorize_capture(
        &self,
        identity: &DesktopIdentityState,
        resource_ref: &str,
        loan_id: &str,
        caller: &NativeCallerScope,
        session: Option<&NativeWorkbenchSession>,
        prepared_bindings: &[PrivateToolBinding],
    ) -> Result<(), &'static str> {
        self.require_registration(resource_ref, loan_id, caller, session, prepared_bindings)?;
        self.scope.authorize(
            identity,
            ModuleWorkbenchTaskOperation::Submit,
            self.task_type_id.as_deref(),
        )
    }

    pub(super) fn require_binding(
        &self,
        loan_id: &str,
        caller: &NativeCallerScope,
        session: Option<&NativeWorkbenchSession>,
    ) -> Result<(), &'static str> {
        let session = session.ok_or(DENIED)?;
        let (person_id, module_id, scope_ref) = caller.module_route()?;
        if self.loan_id != loan_id
            || &self.caller != caller
            || person_id != self.scope.person_id()
            || module_id != self.scope.module_id()
            || scope_ref != self.scope.scope_ref()
            || session.runtime_instance_ref() != self.scope.runtime_instance_ref()
        {
            return Err(DENIED);
        }
        session.require_current()?;
        self.scope.native_session().require_current()
    }

    /// This only binds provenance to an already native-reviewed Worker. It is
    /// not a seal and is never selected in place of a missing Module Worker.
    pub(crate) fn measurement_boundary(
        &self,
        binding: &PrivateToolBinding,
        review_ref: &str,
    ) -> Result<PrivateToolMeasurementBoundary, &'static str> {
        if !reference(review_ref) || !self.bindings.iter().any(|value| &value.binding == binding) {
            return Err(DENIED);
        }
        Ok(
            PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 {
                binding: binding.clone(),
                review_ref: review_ref.to_owned(),
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute(
        &self,
        identity: &DesktopIdentityState,
        broker: &PrivateToolHost,
        measurements: &PrivateToolMeasurements,
        authority: &NativeResultAuthority,
        loan_id: &str,
        caller: &NativeCallerScope,
        session: Option<&NativeWorkbenchSession>,
        call: &Value,
        binding: &PrivateToolBinding,
        operation: &NativeReadonlyInputOperation,
    ) -> Result<Value, &'static str> {
        self.require_binding(loan_id, caller, session)?;
        self.scope.authorize(
            identity,
            ModuleWorkbenchTaskOperation::Submit,
            self.task_type_id.as_deref(),
        )?;
        operation.validate(self.limits)?;
        if !self
            .bindings
            .iter()
            .any(|value| &value.binding == binding && value.operations.contains(&operation.kind()))
        {
            return Err(DENIED);
        }
        let proof = broker.authorize_resource_access(
            authority,
            call,
            PrivateToolResourceAccessKind::ReadonlyExecute,
        )?;
        if !proof.matches(loan_id, caller) || !proof.matches_binding(binding) {
            return Err(DENIED);
        }
        let _lease = broker.acquire_resource_access(&proof)?;
        let kind = if matches!(operation, NativeReadonlyInputOperation::ReadTextPage { .. }) {
            PrivateToolIoKind::Read
        } else {
            PrivateToolIoKind::List
        };
        let token = measurements.begin_io(
            call,
            kind,
            &self.resource_ref,
            &operation.measurement_key(),
            0,
        )?;
        let observed = self.observe(identity, operation);
        let (value, outcome, valid_page) = match observed {
            Ok(observed) => observed,
            Err(error) => {
                // A native source error does not certify how much was read.
                measurements.finish_io(token, PrivateToolIoOutcome::OutcomeUnknown)?;
                return Err(error);
            }
        };
        // Account actual bytes before checking post-I/O authority or budgets.
        // Failed delivery cannot erase a read that really happened.
        measurements.finish_io(token, outcome)?;
        self.require_binding(loan_id, caller, session)?;
        self.scope.authorize(
            identity,
            ModuleWorkbenchTaskOperation::Submit,
            self.task_type_id.as_deref(),
        )?;
        broker.validate_resource_access(&proof)?;
        if !valid_page {
            return Err(INVALID);
        }
        let encoded = serde_json::to_vec(&value).map_err(|_| INVALID)?.len() as u64;
        if encoded
            > self
                .limits
                .max_json_result_bytes
                .min(binding.max_result_bytes)
        {
            return Err(RESULT_LIMIT);
        }
        Ok(value)
    }

    fn observe(
        &self,
        identity: &DesktopIdentityState,
        operation: &NativeReadonlyInputOperation,
    ) -> Result<(Value, PrivateToolIoOutcome, bool), &'static str> {
        match operation {
            NativeReadonlyInputOperation::Describe {} => {
                let value = self.source.describe(identity)?;
                let encoded_bytes = serde_json::to_vec(&value).map_err(|_| INVALID)?.len() as u64;
                Ok((value, PrivateToolIoOutcome::Listed { encoded_bytes }, true))
            }
            NativeReadonlyInputOperation::List { offset, limit } => {
                let page = self.source.list(identity, *offset, *limit)?;
                let valid = page.offset == *offset
                    && page.items.len() <= *limit as usize
                    && page.total_items <= MAX_SAFE_INTEGER
                    && page.next_offset <= page.total_items
                    && page.offset.checked_add(page.items.len() as u64) == Some(page.next_offset)
                    && page.complete == (page.next_offset == page.total_items)
                    && (page.complete || !page.items.is_empty());
                let value = serde_json::to_value(page).map_err(|_| INVALID)?;
                let encoded_bytes = serde_json::to_vec(&value).map_err(|_| INVALID)?.len() as u64;
                Ok((value, PrivateToolIoOutcome::Listed { encoded_bytes }, valid))
            }
            NativeReadonlyInputOperation::ReadTextPage {
                entry_ref,
                offset,
                limit,
            } => {
                let page = self
                    .source
                    .read_text_page(identity, entry_ref, *offset, *limit)?;
                let bytes = page.text.len() as u64;
                let valid = page.offset == *offset
                    && bytes <= u64::from(*limit)
                    && page.total_bytes <= MAX_SAFE_INTEGER
                    && page.next_offset <= page.total_bytes
                    && page.offset.checked_add(bytes) == Some(page.next_offset)
                    && page.complete == (page.next_offset == page.total_bytes)
                    && (page.complete || bytes > 0);
                let value = serde_json::to_value(page).map_err(|_| INVALID)?;
                Ok((value, PrivateToolIoOutcome::Read { bytes }, valid))
            }
        }
    }
}

fn reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@/-".contains(&byte))
}

fn logical_entry_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && !value.chars().any(char::is_control)
        && !value.starts_with('/')
        && !value.contains(['\\', ':'])
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
#[path = "private_tool_readonly_input_tests.rs"]
mod tests;
