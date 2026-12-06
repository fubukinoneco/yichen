use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::validate_namespace;

pub const YICHEN_DIAGNOSTIC_CONTRACT_VERSION: u16 = 1;
pub const YICHEN_DIAGNOSTIC_APPEND_COMMAND: &str = "yichen.diagnostics_append";
pub const YICHEN_DIAGNOSTIC_RECENT_COMMAND: &str = "yichen.diagnostics_recent";
pub const YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS: u16 = 512;
pub const YICHEN_DIAGNOSTIC_MAX_RECORD_BYTES: usize = 1_024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub enum YichenDiagnosticCode {
    #[serde(rename = "component.discovery_completed")]
    ComponentDiscoveryCompleted,
    #[serde(rename = "component.discovery_failed")]
    ComponentDiscoveryFailed,
    #[serde(rename = "component.initialization_completed")]
    ComponentInitializationCompleted,
    #[serde(rename = "component.initialization_failed")]
    ComponentInitializationFailed,
    #[serde(rename = "component.instance_created")]
    ComponentInstanceCreated,
    #[serde(rename = "component.instance_create_failed")]
    ComponentInstanceCreateFailed,
    #[serde(rename = "component.instance_controlled")]
    ComponentInstanceControlled,
    #[serde(rename = "component.instance_control_failed")]
    ComponentInstanceControlFailed,
    #[serde(rename = "component.projection_bound")]
    ComponentProjectionBound,
    #[serde(rename = "component.projection_bind_failed")]
    ComponentProjectionBindFailed,
    #[serde(rename = "component.projection_released")]
    ComponentProjectionReleased,
    #[serde(rename = "component.projection_release_failed")]
    ComponentProjectionReleaseFailed,
    #[serde(rename = "component.metadata_read_failed")]
    ComponentMetadataReadFailed,
    #[serde(rename = "component.metadata_record_rejected")]
    ComponentMetadataRecordRejected,
    #[serde(rename = "component.projection_restore_failed")]
    ComponentProjectionRestoreFailed,
    #[serde(rename = "component.projection_restore_deferred")]
    ComponentProjectionRestoreDeferred,
    #[serde(rename = "component.renderer_load_failed")]
    ComponentRendererLoadFailed,
    #[serde(rename = "component.render_failed")]
    ComponentRenderFailed,
    #[serde(rename = "component.handoff_timeout")]
    ComponentHandoffTimeout,
    #[serde(rename = "component.handoff_failed")]
    ComponentHandoffFailed,
    #[serde(rename = "component.resource_dispose_failed")]
    ComponentResourceDisposeFailed,
    #[serde(rename = "component.identity_cleanup_failed")]
    ComponentIdentityCleanupFailed,
    #[serde(rename = "component.resource_capacity_exceeded")]
    ComponentResourceCapacityExceeded,
    #[serde(rename = "component.author_operation_failed")]
    ComponentAuthorOperationFailed,
    #[serde(rename = "component.status_read_failed")]
    ComponentStatusReadFailed,
    #[serde(rename = "component.status_publish_failed")]
    ComponentStatusPublishFailed,
    #[serde(rename = "component.command_pull_failed")]
    ComponentCommandPullFailed,
    #[serde(rename = "component.command_ack_failed")]
    ComponentCommandAckFailed,
    #[serde(rename = "component.content_read_failed")]
    ComponentContentReadFailed,
    #[serde(rename = "component.content_publish_failed")]
    ComponentContentPublishFailed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenDiagnosticSubsystem {
    ComponentRuntime,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenDiagnosticOperation {
    Discovery,
    Initialization,
    InstanceCreate,
    InstanceControl,
    ProjectionBind,
    ProjectionRelease,
    MetadataRead,
    MetadataValidation,
    ProjectionRestore,
    RendererLoad,
    Render,
    Handoff,
    ResourceAcquire,
    ResourceDispose,
    IdentityCleanup,
    AuthorOperation,
    StatusRead,
    StatusPublish,
    CommandPull,
    CommandAck,
    ContentRead,
    ContentPublish,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenDiagnosticPhase {
    Startup,
    Recovery,
    Runtime,
    Shutdown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum YichenDiagnosticResult {
    Succeeded,
    Failed,
    Degraded,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenDiagnosticRecord {
    pub contract_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub recorded_at_unix_ms: u64,
    pub code: YichenDiagnosticCode,
    pub severity: YichenDiagnosticSeverity,
    pub subsystem: YichenDiagnosticSubsystem,
    pub operation: YichenDiagnosticOperation,
    pub phase: YichenDiagnosticPhase,
    pub result: YichenDiagnosticResult,
    pub retryable: bool,
    pub correlation_id: String,
    pub trace_id: Option<String>,
    pub component_id: Option<String>,
    pub instance_id: Option<String>,
    pub cause_code: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenDiagnosticAppendRequest {
    pub contract_version: u16,
    pub code: YichenDiagnosticCode,
    pub correlation_id: String,
    pub trace_id: Option<String>,
    pub component_id: Option<String>,
    pub instance_id: Option<String>,
    pub cause_code: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenDiagnosticRecentRequest {
    pub contract_version: u16,
    pub limit: u16,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct YichenDiagnosticRecentResult {
    pub records: Vec<YichenDiagnosticRecord>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YichenDiagnosticDisposition {
    pub severity: YichenDiagnosticSeverity,
    pub operation: YichenDiagnosticOperation,
    pub phase: YichenDiagnosticPhase,
    pub result: YichenDiagnosticResult,
    pub retryable: bool,
}

impl YichenDiagnosticCode {
    #[must_use]
    pub const fn disposition(self) -> YichenDiagnosticDisposition {
        use YichenDiagnosticCode as Code;
        match self {
            Code::ComponentDiscoveryCompleted => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::Discovery,
                YichenDiagnosticPhase::Startup,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentDiscoveryFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::Discovery,
                YichenDiagnosticPhase::Startup,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentInitializationCompleted => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::Initialization,
                YichenDiagnosticPhase::Startup,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentInitializationFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::Initialization,
                YichenDiagnosticPhase::Startup,
                YichenDiagnosticResult::Failed,
                false,
            ),
            Code::ComponentInstanceCreated => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::InstanceCreate,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentInstanceCreateFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::InstanceCreate,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentInstanceControlled => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::InstanceControl,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentInstanceControlFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::InstanceControl,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentProjectionBound => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::ProjectionBind,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentProjectionBindFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::ProjectionBind,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentProjectionReleased => disposition(
                YichenDiagnosticSeverity::Info,
                YichenDiagnosticOperation::ProjectionRelease,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Succeeded,
                false,
            ),
            Code::ComponentProjectionReleaseFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::ProjectionRelease,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Degraded,
                true,
            ),
            Code::ComponentMetadataReadFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::MetadataRead,
                YichenDiagnosticPhase::Recovery,
                YichenDiagnosticResult::Degraded,
                true,
            ),
            Code::ComponentMetadataRecordRejected => disposition(
                YichenDiagnosticSeverity::Warning,
                YichenDiagnosticOperation::MetadataValidation,
                YichenDiagnosticPhase::Recovery,
                YichenDiagnosticResult::Degraded,
                true,
            ),
            Code::ComponentProjectionRestoreFailed => disposition(
                YichenDiagnosticSeverity::Warning,
                YichenDiagnosticOperation::ProjectionRestore,
                YichenDiagnosticPhase::Recovery,
                YichenDiagnosticResult::Failed,
                false,
            ),
            Code::ComponentProjectionRestoreDeferred => disposition(
                YichenDiagnosticSeverity::Warning,
                YichenDiagnosticOperation::ProjectionRestore,
                YichenDiagnosticPhase::Recovery,
                YichenDiagnosticResult::Degraded,
                true,
            ),
            Code::ComponentRendererLoadFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::RendererLoad,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentRenderFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::Render,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentHandoffTimeout | Code::ComponentHandoffFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::Handoff,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentResourceDisposeFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::ResourceDispose,
                YichenDiagnosticPhase::Shutdown,
                YichenDiagnosticResult::Degraded,
                false,
            ),
            Code::ComponentIdentityCleanupFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::IdentityCleanup,
                YichenDiagnosticPhase::Shutdown,
                YichenDiagnosticResult::Failed,
                false,
            ),
            Code::ComponentResourceCapacityExceeded => disposition(
                YichenDiagnosticSeverity::Warning,
                YichenDiagnosticOperation::ResourceAcquire,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentAuthorOperationFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::AuthorOperation,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentStatusReadFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::StatusRead,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentStatusPublishFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::StatusPublish,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentCommandPullFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::CommandPull,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentCommandAckFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::CommandAck,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentContentReadFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::ContentRead,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
            Code::ComponentContentPublishFailed => disposition(
                YichenDiagnosticSeverity::Error,
                YichenDiagnosticOperation::ContentPublish,
                YichenDiagnosticPhase::Runtime,
                YichenDiagnosticResult::Failed,
                true,
            ),
        }
    }
}

impl YichenDiagnosticAppendRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_hex_id("correlation_id", &self.correlation_id, 32)?;
        if let Some(trace_id) = self.trace_id.as_deref() {
            validate_hex_id("trace_id", trace_id, 32)?;
        }
        if let Some(component_id) = self.component_id.as_deref() {
            validate_namespace("component_id", component_id)?;
        }
        if let Some(instance_id) = self.instance_id.as_deref() {
            validate_diagnostic_instance_id(instance_id)?;
        }
        if let Some(cause_code) = self.cause_code.as_deref() {
            validate_namespace("cause_code", cause_code)?;
        }
        Ok(())
    }
}

impl YichenDiagnosticRecentRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        if self.limit == 0 || self.limit > YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS {
            return Err(ContractValidationError::new(
                "limit",
                "must be within the diagnostic read bound",
            ));
        }
        Ok(())
    }
}

impl YichenDiagnosticRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        if self.sequence == 0 || self.recorded_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "record",
                "must contain non-zero sequence and time",
            ));
        }
        validate_hex_id("correlation_id", &self.correlation_id, 32)?;
        if let Some(trace_id) = self.trace_id.as_deref() {
            validate_hex_id("trace_id", trace_id, 32)?;
        }
        if let Some(component_id) = self.component_id.as_deref() {
            validate_namespace("component_id", component_id)?;
        }
        if let Some(instance_id) = self.instance_id.as_deref() {
            validate_diagnostic_instance_id(instance_id)?;
        }
        if let Some(cause_code) = self.cause_code.as_deref() {
            validate_namespace("cause_code", cause_code)?;
        }
        let expected = self.code.disposition();
        if self.severity != expected.severity
            || self.operation != expected.operation
            || self.phase != expected.phase
            || self.result != expected.result
            || self.retryable != expected.retryable
            || self.subsystem != YichenDiagnosticSubsystem::ComponentRuntime
        {
            return Err(ContractValidationError::new(
                "record",
                "must match the stable diagnostic code disposition",
            ));
        }
        let encoded = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("record", "must be serializable"))?;
        if encoded.len() > YICHEN_DIAGNOSTIC_MAX_RECORD_BYTES {
            return Err(ContractValidationError::new(
                "record",
                "exceeds the diagnostic record bound",
            ));
        }
        Ok(())
    }
}

impl YichenDiagnosticRecentResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.records.len() > usize::from(YICHEN_DIAGNOSTIC_MAX_RECENT_RECORDS) {
            return Err(ContractValidationError::new(
                "records",
                "exceeds the diagnostic read bound",
            ));
        }
        let mut sequences = BTreeSet::new();
        let mut previous = None;
        for record in &self.records {
            record.validate()?;
            if !sequences.insert(record.sequence)
                || previous.is_some_and(|value| value <= record.sequence)
            {
                return Err(ContractValidationError::new(
                    "records",
                    "must be unique and newest first",
                ));
            }
            previous = Some(record.sequence);
        }
        Ok(())
    }
}

const fn disposition(
    severity: YichenDiagnosticSeverity,
    operation: YichenDiagnosticOperation,
    phase: YichenDiagnosticPhase,
    result: YichenDiagnosticResult,
    retryable: bool,
) -> YichenDiagnosticDisposition {
    YichenDiagnosticDisposition {
        severity,
        operation,
        phase,
        result,
        retryable,
    }
}

fn validate_contract_version(value: u16) -> Result<(), ContractValidationError> {
    if value != YICHEN_DIAGNOSTIC_CONTRACT_VERSION {
        return Err(ContractValidationError::new(
            "contract_version",
            "is unsupported",
        ));
    }
    Ok(())
}

fn validate_hex_id(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ContractValidationError::new(
            field,
            "must be a fixed-length hexadecimal id",
        ));
    }
    Ok(())
}

fn validate_diagnostic_instance_id(value: &str) -> Result<(), ContractValidationError> {
    if value.len() < 3 || value.len() > 128 {
        return Err(ContractValidationError::new(
            "instance_id",
            "must be within the stable instance id bound",
        ));
    }
    if !value.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
    }) {
        return Err(ContractValidationError::new(
            "instance_id",
            "must use stable lowercase identifier characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_request_has_no_free_form_diagnostic_fields() {
        for forbidden in ["message", "path", "secret", "error", "content"] {
            let mut value = serde_json::json!({
                "contract_version": 1,
                "code": "component.render_failed",
                "correlation_id": "a".repeat(32),
                "trace_id": null,
                "component_id": "yichen.journal"
            });
            value
                .as_object_mut()
                .expect("object")
                .insert(forbidden.to_owned(), serde_json::json!("not-safe"));
            assert!(
                serde_json::from_value::<YichenDiagnosticAppendRequest>(value).is_err(),
                "forbidden field {forbidden}"
            );
        }
    }

    #[test]
    fn record_disposition_is_derived_from_the_stable_code() {
        let code = YichenDiagnosticCode::ComponentProjectionRestoreFailed;
        let disposition = code.disposition();
        let record = YichenDiagnosticRecord {
            contract_version: YICHEN_DIAGNOSTIC_CONTRACT_VERSION,
            sequence: 1,
            recorded_at_unix_ms: 1,
            code,
            severity: disposition.severity,
            subsystem: YichenDiagnosticSubsystem::ComponentRuntime,
            operation: disposition.operation,
            phase: disposition.phase,
            result: disposition.result,
            retryable: disposition.retryable,
            correlation_id: "b".repeat(32),
            trace_id: None,
            component_id: Some("yichen.journal".to_owned()),
            instance_id: Some("instance-01".to_owned()),
            cause_code: Some("component.metadata_write_failed".to_owned()),
        };
        assert!(record.validate().is_ok());

        let mut inconsistent = record;
        inconsistent.result = YichenDiagnosticResult::Succeeded;
        assert!(inconsistent.validate().is_err());
    }

    #[test]
    fn identity_cleanup_has_shutdown_failure_semantics() {
        let disposition = YichenDiagnosticCode::ComponentIdentityCleanupFailed.disposition();
        assert_eq!(
            disposition.operation,
            YichenDiagnosticOperation::IdentityCleanup
        );
        assert_eq!(disposition.phase, YichenDiagnosticPhase::Shutdown);
        assert_eq!(disposition.result, YichenDiagnosticResult::Failed);
        assert_eq!(disposition.severity, YichenDiagnosticSeverity::Error);
        assert!(!disposition.retryable);
    }

    #[test]
    fn instance_and_cause_context_are_bounded_stable_identifiers() {
        let request = YichenDiagnosticAppendRequest {
            contract_version: YICHEN_DIAGNOSTIC_CONTRACT_VERSION,
            code: YichenDiagnosticCode::ComponentRenderFailed,
            correlation_id: "c".repeat(32),
            trace_id: None,
            component_id: Some("yichen.journal".to_owned()),
            instance_id: Some("instance-01".to_owned()),
            cause_code: Some("yichen.journal.document_import_failed".to_owned()),
        };
        assert!(request.validate().is_ok());

        let mut private_path = request.clone();
        private_path.instance_id = Some("C:\\private\\journal.txt".to_owned());
        assert!(private_path.validate().is_err());

        let mut private_cause = request.clone();
        private_cause.cause_code = Some("C:\\private\\journal.txt".to_owned());
        assert!(private_cause.validate().is_err());

        let mut oversized = request;
        oversized.instance_id = Some(format!("instance-{}", "a".repeat(128)));
        assert!(oversized.validate().is_err());
    }
}
