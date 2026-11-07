use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::identity::{
    BrowserServiceArtifactRef, BrowserServiceCallerAuthorityRef, BrowserServiceLeaseRef,
    BrowserServiceReceiptRef,
};
use super::lifecycle::{
    BrowserServiceAcquireIntent, BrowserServiceCleanupDisposition, BrowserServiceCleanupReceipt,
    BrowserServiceDisposition, BrowserServiceLeaseSnapshot, BrowserServiceReleaseReason,
};
use super::validation::{MAX_BROWSER_SERVICE_ARTIFACT_REFS, validate_schema_version};
use super::{
    BROWSER_SERVICE_ACQUIRE_OPERATION, BROWSER_SERVICE_RELEASE_OPERATION,
    BROWSER_SERVICE_SCHEMA_VERSION,
};
use crate::{CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ContractValidationError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceRequestContext {
    pub schema_version: u16,
    pub caller: BrowserServiceCallerAuthorityRef,
}

impl BrowserServiceRequestContext {
    pub fn current(caller: BrowserServiceCallerAuthorityRef) -> Self {
        Self {
            schema_version: BROWSER_SERVICE_SCHEMA_VERSION,
            caller,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema_version(self.schema_version)?;
        self.caller.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceResultContext {
    pub schema_version: u16,
    pub disposition: BrowserServiceDisposition,
    pub outcome_known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_ref: Option<BrowserServiceReceiptRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_refs: Vec<BrowserServiceArtifactRef>,
}

impl BrowserServiceResultContext {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema_version(self.schema_version)?;
        if self.outcome_known == (self.disposition == BrowserServiceDisposition::OutcomeUnknown) {
            return Err(ContractValidationError::new(
                "outcome_known",
                "must agree with disposition",
            ));
        }
        self.receipt_ref
            .as_ref()
            .ok_or_else(|| {
                ContractValidationError::new(
                    "receipt_ref",
                    "is required for every typed domain outcome",
                )
            })?
            .validate()?;
        if self.artifact_refs.len() > MAX_BROWSER_SERVICE_ARTIFACT_REFS {
            return Err(ContractValidationError::new(
                "artifact_refs",
                "has too many entries",
            ));
        }
        let mut unique = BTreeSet::new();
        for artifact_ref in &self.artifact_refs {
            artifact_ref.validate()?;
            if !unique.insert(artifact_ref) {
                return Err(ContractValidationError::new(
                    "artifact_refs",
                    "contains duplicates",
                ));
            }
        }
        Ok(())
    }
}

pub trait BrowserServiceCommandPayload {
    const OPERATION: &'static str;
    const REQUIRES_IDEMPOTENCY: bool;

    fn validate_payload(&self) -> Result<(), ContractValidationError>;
}

pub trait BrowserServiceCommandResult<Request: BrowserServiceCommandPayload> {
    fn validate_for_request(&self, request: &Request) -> Result<(), ContractValidationError>;
}

pub fn validate_browser_service_command<T: BrowserServiceCommandPayload>(
    command: &CommandEnvelope<T>,
) -> Result<(), ContractValidationError> {
    command.validate()?;
    if command.command != T::OPERATION {
        return Err(ContractValidationError::new(
            "command",
            "does not match the BrowserService payload",
        ));
    }
    if T::REQUIRES_IDEMPOTENCY && command.idempotency.is_none() {
        return Err(ContractValidationError::new(
            "idempotency",
            "is required for this BrowserService operation",
        ));
    }
    // The shared contract proves presence, syntax, and operation scope. The
    // authenticated host must recompute and bind the payload fingerprint.
    command.payload.validate_payload()
}

pub fn validate_browser_service_response<Request, Response>(
    request: &CommandEnvelope<Request>,
    response: &CommandResponseEnvelope<Response>,
) -> Result<(), ContractValidationError>
where
    Request: BrowserServiceCommandPayload,
    Response: BrowserServiceCommandResult<Request>,
{
    validate_browser_service_command(request)?;
    response.validate()?;
    if response.command_id != request.command_id {
        return Err(ContractValidationError::new(
            "command_id",
            "must match the BrowserService request",
        ));
    }
    if response.trace.trace_id != request.trace.trace_id {
        return Err(ContractValidationError::new(
            "trace.trace_id",
            "must match the BrowserService request",
        ));
    }
    match (&request.idempotency, &response.idempotency) {
        (Some(request_context), Some(result)) if request_context.key == result.key => {}
        (None, None) => {}
        (Some(_), Some(_)) => {
            return Err(ContractValidationError::new(
                "idempotency.key",
                "must match the BrowserService request",
            ));
        }
        (Some(_), None) => {
            return Err(ContractValidationError::new(
                "idempotency",
                "result is required for an idempotent BrowserService request",
            ));
        }
        (None, Some(_)) => {
            return Err(ContractValidationError::new(
                "idempotency",
                "result must be absent when the request has no idempotency context",
            ));
        }
    }
    if let CommandOutcome::Succeeded { data } = &response.outcome {
        data.validate_for_request(&request.payload)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceAcquireRequest {
    pub context: BrowserServiceRequestContext,
    pub intent: BrowserServiceAcquireIntent,
}

impl BrowserServiceCommandPayload for BrowserServiceAcquireRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_ACQUIRE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceReleaseRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub reason: BrowserServiceReleaseReason,
}

impl BrowserServiceCommandPayload for BrowserServiceReleaseRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_RELEASE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceAcquireResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<BrowserServiceLeaseSnapshot>,
}

impl BrowserServiceAcquireResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lease_result(&self.context, self.lease.as_ref())
    }
}

impl BrowserServiceCommandResult<BrowserServiceAcquireRequest> for BrowserServiceAcquireResult {
    fn validate_for_request(
        &self,
        _request: &BrowserServiceAcquireRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceReleaseResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<BrowserServiceCleanupReceipt>,
}

impl BrowserServiceReleaseResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        match (self.context.disposition, self.cleanup.as_ref()) {
            (BrowserServiceDisposition::Succeeded, Some(cleanup))
                if cleanup.disposition != BrowserServiceCleanupDisposition::OutcomeUnknown =>
            {
                cleanup.validate()
            }
            (BrowserServiceDisposition::OutcomeUnknown, Some(cleanup))
                if cleanup.disposition == BrowserServiceCleanupDisposition::OutcomeUnknown =>
            {
                cleanup.validate()
            }
            (
                BrowserServiceDisposition::Succeeded | BrowserServiceDisposition::OutcomeUnknown,
                _,
            ) => Err(ContractValidationError::new(
                "cleanup",
                "must agree with disposition",
            )),
            (_, None) => Ok(()),
            (_, Some(_)) => Err(ContractValidationError::new(
                "cleanup",
                "is only valid for a completed release outcome",
            )),
        }
    }
}

impl BrowserServiceCommandResult<BrowserServiceReleaseRequest> for BrowserServiceReleaseResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceReleaseRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self
            .cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.lease != request.lease)
        {
            return Err(ContractValidationError::new(
                "cleanup.lease",
                "must match the BrowserService release request",
            ));
        }
        Ok(())
    }
}

fn validate_lease_result(
    context: &BrowserServiceResultContext,
    lease: Option<&BrowserServiceLeaseSnapshot>,
) -> Result<(), ContractValidationError> {
    context.validate()?;
    match (context.disposition, lease) {
        (BrowserServiceDisposition::Succeeded, Some(lease)) => lease.validate(),
        (BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
            "lease",
            "is required for a successful outcome",
        )),
        (_, None) => Ok(()),
        (_, Some(_)) => Err(ContractValidationError::new(
            "lease",
            "is only valid for a successful outcome",
        )),
    }
}
