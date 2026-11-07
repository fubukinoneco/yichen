use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{
    COMPONENT_RUNTIME_MAX_CODE_BYTES, COMPONENT_RUNTIME_MAX_MEMBERS,
    COMPONENT_RUNTIME_MAX_UNPACKED_BYTES, ComponentAuthorManifest, ComponentDependencyRequirement,
};

use crate::{ModStoreError, ModStoreErrorKind, sha256_hex};

pub const RUNTIME_STORE_MAX_RECORD_BYTES: usize = 1024 * 1024;
pub const RUNTIME_STORE_MAX_FEATURES: usize = 512;
pub const RUNTIME_STORE_MAX_OPEN_PINS: i64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeOwnerIdentity {
    pub person_id: String,
    pub workspace_id: String,
}

impl RuntimeOwnerIdentity {
    pub fn validate(&self) -> Result<(), ModStoreError> {
        validate_ref(&self.person_id, 128)?;
        validate_ref(&self.workspace_id, 192)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeFeature {
    pub package_id: String,
    pub feature_slice: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRequestedFeature {
    pub feature: RuntimeFeature,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeMemberDigest {
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Created only after the package validator accepted the actual bytes. It is
/// durable material, not a permission or an executable-code security seal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimePackageMaterial {
    pub package_id: String,
    pub component_id: String,
    pub component_version: String,
    pub provider_id: String,
    pub version_digest: String,
    pub members: Vec<RuntimeMemberDigest>,
    pub requested_features: Vec<RuntimeRequestedFeature>,
}

impl RuntimePackageMaterial {
    pub fn from_verified_members(
        manifest: &ComponentAuthorManifest,
        package_id: &str,
        version_digest: String,
        members: &BTreeMap<String, Arc<[u8]>>,
    ) -> Result<Self, ModStoreError> {
        manifest.validate().map_err(|_| invalid())?;
        let material = Self {
            package_id: package_id.to_owned(),
            component_id: manifest.component_id.clone(),
            component_version: manifest.component_version.clone(),
            provider_id: manifest.provider_id.clone(),
            version_digest,
            members: members
                .iter()
                .map(|(path, bytes)| RuntimeMemberDigest {
                    path: path.clone(),
                    sha256: sha256_hex(bytes),
                    size_bytes: bytes.len() as u64,
                })
                .collect(),
            requested_features: requested_features(manifest)?,
        };
        material.validate()?;
        Ok(material)
    }

    pub fn validate(&self) -> Result<(), ModStoreError> {
        validate_ref(&self.component_id, 128)?;
        validate_ref(&self.package_id, 128)?;
        validate_ref(&self.component_version, 128)?;
        validate_ref(&self.provider_id, 128)?;
        validate_sha256(&self.version_digest)?;
        // System identifiers can only come from the compiled-in source owner.
        if self.component_id.starts_with("yichen.")
            || self.component_id.starts_with("beichen.")
            || self.provider_id == "provider.yichen"
            || self.provider_id.starts_with("yichen.")
            || self.provider_id.starts_with("beichen.")
            || self.members.is_empty()
            || self.members.len() > COMPONENT_RUNTIME_MAX_MEMBERS
            || self.requested_features.len() > RUNTIME_STORE_MAX_FEATURES
        {
            return Err(invalid());
        }
        let mut paths = BTreeSet::new();
        let mut total = 0_u64;
        for member in &self.members {
            validate_member_path(&member.path)?;
            validate_sha256(&member.sha256)?;
            if !paths.insert(member.path.to_ascii_lowercase())
                || member.size_bytes > COMPONENT_RUNTIME_MAX_CODE_BYTES as u64
            {
                return Err(invalid());
            }
            total = total.checked_add(member.size_bytes).ok_or_else(invalid)?;
        }
        if total > COMPONENT_RUNTIME_MAX_UNPACKED_BYTES as u64
            || !self
                .members
                .windows(2)
                .all(|pair| pair[0].path < pair[1].path)
        {
            return Err(invalid());
        }
        let mut features = BTreeSet::new();
        for requested in &self.requested_features {
            validate_ref(&requested.feature.package_id, 128)?;
            validate_ref(&requested.feature.feature_slice, 192)?;
            if !features.insert(&requested.feature) {
                return Err(invalid());
            }
        }
        if !self
            .requested_features
            .windows(2)
            .all(|pair| pair[0].feature < pair[1].feature)
        {
            return Err(invalid());
        }
        bounded_json(self, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        Ok(())
    }

    pub fn permissions_digest(&self) -> Result<String, ModStoreError> {
        Ok(sha256_hex(
            bounded_json(&self.requested_features, 256 * 1024)?.as_bytes(),
        ))
    }

    pub fn validate_grants(&self, grants: &[RuntimeFeature]) -> Result<(), ModStoreError> {
        let granted: BTreeSet<_> = grants.iter().collect();
        if granted.len() != grants.len()
            || grants.len() > RUNTIME_STORE_MAX_FEATURES
            || !grants.windows(2).all(|pair| pair[0] < pair[1])
            || self
                .requested_features
                .iter()
                .any(|request| request.required && !granted.contains(&request.feature))
            || grants.iter().any(|feature| {
                !self
                    .requested_features
                    .iter()
                    .any(|request| &request.feature == feature)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn verify_members(
        &self,
        members: &BTreeMap<String, Arc<[u8]>>,
    ) -> Result<(), ModStoreError> {
        self.validate()?;
        if self.members.len() != members.len() {
            return Err(integrity());
        }
        for member in &self.members {
            let bytes = members.get(&member.path).ok_or_else(integrity)?;
            if member.size_bytes != bytes.len() as u64 || member.sha256 != sha256_hex(bytes) {
                return Err(integrity());
            }
        }
        Ok(())
    }
}

fn requested_features(
    manifest: &ComponentAuthorManifest,
) -> Result<Vec<RuntimeRequestedFeature>, ModStoreError> {
    let mut result = BTreeMap::new();
    // A user renderer cannot acquire a backend capability by declaring it.
    if !manifest.content.backend_capability_requirements.is_empty() {
        return Err(invalid());
    }
    for dependency in &manifest.content.tool_requirements {
        for (features, required) in [
            (
                &dependency.feature_slices,
                dependency.requirement == ComponentDependencyRequirement::Required,
            ),
            (&dependency.optional_feature_slices, false),
        ] {
            for feature_slice in features {
                let key = RuntimeFeature {
                    package_id: dependency.package_id.clone(),
                    feature_slice: feature_slice.clone(),
                };
                if result.insert(key, required).is_some() {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(result
        .into_iter()
        .map(|(feature, required)| RuntimeRequestedFeature { feature, required })
        .collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeReviewMaterial {
    pub review_id: String,
    pub task_ref: String,
    pub execution_ref: String,
    pub report_ref: String,
    /// Complete original submit/Task/report records, durably stored before ACK.
    pub original_request: Value,
    pub original_task: Value,
    pub original_report: Value,
    pub collected_at_unix_ms: u64,
}

impl RuntimeReviewMaterial {
    pub fn validate(&self) -> Result<(), ModStoreError> {
        for value in [
            &self.review_id,
            &self.task_ref,
            &self.execution_ref,
            &self.report_ref,
        ] {
            validate_ref(value, 256)?;
        }
        if self.collected_at_unix_ms == 0
            || [
                &self.original_request,
                &self.original_task,
                &self.original_report,
            ]
            .iter()
            .any(|value| !value.is_object())
        {
            return Err(invalid());
        }
        if self
            .original_request
            .get("schema_version")
            .and_then(Value::as_str)
            != Some("2.0")
            || self
                .original_request
                .get("operation")
                .and_then(Value::as_str)
                != Some("llm.task.submit")
            || self
                .original_request
                .get("external_task_ref")
                .and_then(Value::as_str)
                != Some(self.task_ref.as_str())
        {
            return Err(invalid());
        }
        let task = self.original_task.get("task").ok_or_else(invalid)?;
        if self
            .original_task
            .get("schema_version")
            .and_then(Value::as_str)
            != Some("2.0")
            || self.original_task.get("operation").and_then(Value::as_str)
                != Some("llm.task.get.result")
            || self
                .original_task
                .get("execution_ref")
                .and_then(Value::as_str)
                != Some(self.execution_ref.as_str())
            || self.original_task.get("error") != Some(&Value::Null)
            || task.get("execution_ref").and_then(Value::as_str)
                != Some(self.execution_ref.as_str())
            || task.get("lifecycle_state").and_then(Value::as_str) != Some("terminal")
            || task.get("terminal_disposition").and_then(Value::as_str) != Some("completed")
            || task.get("task_port_ref").and_then(Value::as_str)
                != Some("port:llm-workbench-module-v2")
            || self
                .original_report
                .get("schema_version")
                .and_then(Value::as_str)
                != Some("terminal-report.v1")
            || self
                .original_report
                .get("report_ref")
                .and_then(Value::as_str)
                != Some(self.report_ref.as_str())
            || self
                .original_report
                .get("execution_ref")
                .and_then(Value::as_str)
                != Some(self.execution_ref.as_str())
            || self
                .original_report
                .get("external_task_ref")
                .and_then(Value::as_str)
                != Some(self.task_ref.as_str())
            || self.original_report.get("task_port_ref") != task.get("task_port_ref")
            || self
                .original_report
                .get("terminal_disposition")
                .and_then(Value::as_str)
                != Some("completed")
            || [
                "acceptance_coverage_verified",
                "required_evidence_committed",
                "structured_self_review_committed",
            ]
            .iter()
            .any(|key| self.original_report.get(key).and_then(Value::as_bool) != Some(true))
        {
            return Err(invalid());
        }
        bounded_json(self, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        Ok(())
    }

    pub fn validate_binding(
        &self,
        pending_id: &str,
        zip_sha256: &str,
        package: &RuntimePackageMaterial,
    ) -> Result<(), ModStoreError> {
        self.validate()?;
        let binding = self
            .original_request
            .get("business_input")
            .and_then(|value| value.get("package_review"))
            .ok_or_else(invalid)?;
        if binding.get("pending_id").and_then(Value::as_str) != Some(pending_id)
            || binding.get("zip_sha256").and_then(Value::as_str) != Some(zip_sha256)
            || binding.get("version_digest").and_then(Value::as_str)
                != Some(package.version_digest.as_str())
            || binding.get("permissions_digest").and_then(Value::as_str)
                != Some(package.permissions_digest()?.as_str())
        {
            return Err(integrity());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeReviewEvidence {
    pub material: RuntimeReviewMaterial,
    pub acknowledgement_request: Value,
    pub acknowledgement_response: Value,
    pub reviewed_at_unix_ms: u64,
}

impl RuntimeReviewEvidence {
    pub fn validate(&self) -> Result<(), ModStoreError> {
        self.material.validate()?;
        if self.reviewed_at_unix_ms < self.material.collected_at_unix_ms {
            return Err(invalid());
        }
        let request = &self.acknowledgement_request;
        let response = &self.acknowledgement_response;
        if request.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || request.get("operation").and_then(Value::as_str)
                != Some("llm.task.terminal-report.ack")
            || request.get("report_ref").and_then(Value::as_str)
                != Some(self.material.report_ref.as_str())
            || request.get("disposition").and_then(Value::as_str) != Some("accepted")
            || request
                .get("caller_idempotency_key")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            || !matches!(request.get("reason"), Some(Value::Null | Value::String(_)))
            || response.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || response.get("operation").and_then(Value::as_str)
                != Some("llm.task.terminal-report.ack.result")
            || response.get("acknowledged").and_then(Value::as_bool) != Some(true)
            || response.get("error") != Some(&Value::Null)
            || response
                .get("acknowledged_at_unix_ms")
                .and_then(Value::as_u64)
                .is_none()
            || ["caller_idempotency_key", "report_ref", "disposition"]
                .iter()
                .any(|key| request.get(key) != response.get(key))
        {
            return Err(invalid());
        }
        bounded_json(self, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeLocalConfirmation {
    pub confirmation_id: String,
    pub review_id: String,
    pub pending_id: String,
    pub zip_sha256: String,
    pub version_digest: String,
    pub permissions_digest: String,
    pub approved_features: Vec<RuntimeFeature>,
    /// A required persistent fact, not authority. Missing old draft fields must
    /// not deserialize as an initial-install `None`.
    #[serde(deserialize_with = "required_previous_head")]
    pub confirmed_previous_head: Option<RuntimeActivationHead>,
    pub confirmed_at_unix_ms: u64,
}

impl RuntimeLocalConfirmation {
    pub fn validate(&self, material: &RuntimePackageMaterial) -> Result<(), ModStoreError> {
        for value in [&self.confirmation_id, &self.review_id, &self.pending_id] {
            validate_ref(value, 256)?;
        }
        for value in [
            &self.zip_sha256,
            &self.version_digest,
            &self.permissions_digest,
        ] {
            validate_sha256(value)?;
        }
        if self.confirmed_at_unix_ms == 0
            || self.version_digest != material.version_digest
            || self.permissions_digest != material.permissions_digest()?
        {
            return Err(invalid());
        }
        material.validate_grants(&self.approved_features)?;
        if let Some(head) = &self.confirmed_previous_head {
            head.validate_for(&material.component_id)?;
        }
        bounded_json(self, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        Ok(())
    }
}

fn required_previous_head<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RuntimeActivationHead>, D::Error> {
    Option::<RuntimeActivationHead>::deserialize(deserializer)
}

/// Immutable facts captured from the original database. Parsing this DTO never
/// authorizes activation; the transaction compares it with the actual head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeActivationHead {
    pub component_id: String,
    pub component_version: String,
    pub version_digest: String,
    pub generation: u64,
    pub admission_state: RuntimeAdmissionState,
}

impl RuntimeActivationHead {
    pub fn validate_for(&self, component_id: &str) -> Result<(), ModStoreError> {
        validate_ref(&self.component_id, 128)?;
        validate_ref(&self.component_version, 128)?;
        validate_sha256(&self.version_digest)?;
        if self.component_id != component_id
            || self.generation == 0
            || self.generation > i64::MAX as u64
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Native preflight facts, deliberately not a deserializable caller capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeActivationExpectation {
    pub source_generation: u64,
    pub previous_head: Option<RuntimeActivationHead>,
}

impl RuntimeActivationExpectation {
    pub fn validate_for(&self, component_id: &str) -> Result<(), ModStoreError> {
        if self.source_generation > i64::MAX as u64 {
            return Err(invalid());
        }
        if let Some(head) = &self.previous_head {
            head.validate_for(component_id)?;
            if head.generation > self.source_generation {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeAdmissionState {
    Active,
    DrainingDisable,
    DrainingUninstall,
    Disabled,
    Uninstalled,
}

impl RuntimeAdmissionState {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::DrainingDisable => "draining_disable",
            Self::DrainingUninstall => "draining_uninstall",
            Self::Disabled => "disabled",
            Self::Uninstalled => "uninstalled",
        }
    }
    pub(super) fn parse(value: &str) -> Result<Self, ModStoreError> {
        match value {
            "active" => Ok(Self::Active),
            "draining_disable" => Ok(Self::DrainingDisable),
            "draining_uninstall" => Ok(Self::DrainingUninstall),
            "disabled" => Ok(Self::Disabled),
            "uninstalled" => Ok(Self::Uninstalled),
            _ => Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeStopAction {
    Disable,
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePinKind {
    Instance,
    Task,
    Handoff,
}

impl RuntimePinKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::Task => "task",
            Self::Handoff => "handoff",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeVersionPin {
    pub pin_id: String,
    pub component_id: String,
    pub component_version: String,
    pub version_digest: String,
    pub owner: RuntimeOwnerIdentity,
    pub kind: RuntimePinKind,
    pub parent_pin_id: Option<String>,
    /// Captured by the native host, never a user-code restart/recovery token.
    pub session_ref: String,
    pub host_session_ref: String,
}

/// Read-only database history, not an executable handle or a Task recovery token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimePinLifecycle {
    Live,
    Finalized,
    AbandonedUnknown,
}

impl RuntimePinLifecycle {
    pub(super) fn parse(value: &str) -> Result<Self, ModStoreError> {
        match value {
            "live" => Ok(Self::Live),
            "finalized" => Ok(Self::Finalized),
            "abandoned_unknown" => Ok(Self::AbandonedUnknown),
            _ => Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimePinSnapshot {
    pub pin: RuntimeVersionPin,
    pub lifecycle: RuntimePinLifecycle,
}

#[derive(Clone, Debug)]
pub struct RuntimePinAdmission {
    pub pin_id: String,
    pub component_id: String,
    pub expected_generation: u64,
    pub kind: RuntimePinKind,
    pub parent_pin_id: Option<String>,
    pub host_session_ref: String,
    pub session_ref: String,
    pub admitted_at_unix_ms: u64,
}

impl RuntimePinAdmission {
    pub fn validate(&self) -> Result<(), ModStoreError> {
        for value in [
            &self.pin_id,
            &self.component_id,
            &self.host_session_ref,
            &self.session_ref,
        ] {
            validate_ref(value, 256)?;
        }
        if let Some(parent) = &self.parent_pin_id {
            validate_ref(parent, 256)?;
        }
        if self.expected_generation == 0
            || self.admitted_at_unix_ms == 0
            || (self.kind == RuntimePinKind::Instance && self.parent_pin_id.is_some())
            || (self.kind != RuntimePinKind::Instance && self.parent_pin_id.is_none())
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeActivationReceipt {
    pub activation_id: String,
    pub component_id: String,
    pub component_version: String,
    pub version_digest: String,
    pub generation: u64,
    pub confirmation_id: String,
    pub activated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeHead {
    pub component_id: String,
    pub component_version: String,
    pub generation: u64,
    pub admission_state: RuntimeAdmissionState,
    pub open_pins: u64,
}

#[derive(Clone, Debug)]
pub struct RuntimeVersionSnapshot {
    pub owner: RuntimeOwnerIdentity,
    pub material: RuntimePackageMaterial,
    pub granted_features: Vec<RuntimeFeature>,
    pub members: BTreeMap<String, Arc<[u8]>>,
}

#[derive(Clone, Debug)]
pub struct RuntimePendingSnapshot {
    pub pending_id: String,
    pub owner: RuntimeOwnerIdentity,
    pub material: RuntimePackageMaterial,
    pub zip_sha256: String,
    pub zip_bytes: Arc<[u8]>,
}

pub const RUNTIME_SAVED_REVIEW_MAX_PAGE_SIZE: u16 = 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedReviewCursor {
    pub collected_at_unix_ms: u64,
    pub review_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedReviewSummary {
    pub review_id: String,
    pub collected_at_unix_ms: u64,
    /// True only after reading and validating the original persisted ACK chain.
    /// This is not permission, confirmation or runtime admission.
    pub accepted_ack_stored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedReviewPage {
    pub pending_id: String,
    pub reviews: Vec<RuntimeSavedReviewSummary>,
    pub next_cursor: Option<RuntimeSavedReviewCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedConfirmationCursor {
    pub confirmed_at_unix_ms: u64,
    pub confirmation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedConfirmation {
    pub confirmation: RuntimeLocalConfirmation,
    pub receipt: Option<RuntimeActivationReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSavedConfirmationPage {
    pub confirmations: Vec<RuntimeSavedConfirmation>,
    pub next_cursor: Option<RuntimeSavedConfirmationCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCatalogSnapshot {
    pub generation: u64,
    pub heads: Vec<RuntimeHead>,
}

pub(super) fn bounded_json<T: Serialize + ?Sized>(
    value: &T,
    max: usize,
) -> Result<String, ModStoreError> {
    let json = serde_json::to_string(value).map_err(|_| invalid())?;
    if json.len() > max {
        return Err(invalid());
    }
    Ok(json)
}

pub(super) fn validate_sha256(value: &str) -> Result<(), ModStoreError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn validate_ref(value: &str, max: usize) -> Result<(), ModStoreError> {
    if value.is_empty()
        || value.len() > max
        || !value.is_ascii()
        || value
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || b"._-:/@".contains(&byte)))
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn validate_member_path(value: &str) -> Result<(), ModStoreError> {
    if value.len() > 512 || value.is_empty() || !value.is_ascii() || value.contains('\\') {
        return Err(invalid());
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.ends_with([' ', '.'])
            || segment
                .bytes()
                .any(|byte| !(byte.is_ascii_alphanumeric() || b"._-".contains(&byte)))
        {
            return Err(invalid());
        }
        let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.len() == 1 && matches!(suffix.as_bytes()[0], b'1'..=b'9')
            })
        }) {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn invalid() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::InvalidInput)
}
pub(super) fn integrity() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::IntegrityMismatch)
}
