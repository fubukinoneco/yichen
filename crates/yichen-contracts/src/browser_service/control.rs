use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::identity::{
    BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef, BrowserServiceReceiptRef,
};
use super::lifecycle::{BrowserServiceDisposition, BrowserServiceLeaseSnapshot};
use super::port::{
    BrowserServiceCommandPayload, BrowserServiceCommandResult, BrowserServiceRequestContext,
    BrowserServiceResultContext,
};
use super::validation::MAX_BROWSER_SERVICE_OPERATIONS;
use super::{
    BROWSER_SERVICE_CANCEL_OPERATION, BROWSER_SERVICE_RECONCILE_OPERATION,
    BROWSER_SERVICE_STATUS_OPERATION,
};
use crate::ContractValidationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceOperationState {
    Running,
    Settled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceOperationSnapshot {
    pub operation: BrowserServiceOperationCorrelationRef,
    pub state: BrowserServiceOperationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<BrowserServiceDisposition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_ref: Option<BrowserServiceReceiptRef>,
}

impl BrowserServiceOperationSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.operation.validate()?;
        match (self.state, self.disposition, self.receipt_ref.as_ref()) {
            (BrowserServiceOperationState::Running, None, None) => Ok(()),
            (BrowserServiceOperationState::Settled, Some(_), Some(receipt_ref)) => {
                receipt_ref.validate()
            }
            _ => Err(ContractValidationError::new(
                "operation",
                "running operations omit closure fields and settled operations require them",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceStatusRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
}

impl BrowserServiceCommandPayload for BrowserServiceStatusRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_STATUS_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = false;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceStatusResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<BrowserServiceLeaseSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<BrowserServiceOperationSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceStatusRequest> for BrowserServiceStatusResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceStatusRequest,
    ) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        ensure_no_artifacts(&self.context)?;
        match (self.context.disposition, self.lease.as_ref()) {
            (BrowserServiceDisposition::Succeeded, Some(lease)) => {
                lease.validate()?;
                if lease.lease != request.lease {
                    return Err(ContractValidationError::new(
                        "lease",
                        "must match the BrowserService status request",
                    ));
                }
                validate_operations(&self.operations)
            }
            (BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
                "lease",
                "is required for a successful status result",
            )),
            (_, None) if self.operations.is_empty() => Ok(()),
            _ => Err(ContractValidationError::new(
                "status",
                "lease and operations must be absent for a non-success outcome",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceReconcileRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub operation: BrowserServiceOperationCorrelationRef,
}

impl BrowserServiceCommandPayload for BrowserServiceReconcileRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_RECONCILE_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.operation.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceReconcileResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<BrowserServiceOperationSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceReconcileRequest> for BrowserServiceReconcileResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceReconcileRequest,
    ) -> Result<(), ContractValidationError> {
        validate_operation_result(&self.context, self.operation.as_ref(), &request.operation)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCancelRequest {
    pub context: BrowserServiceRequestContext,
    pub lease: BrowserServiceLeaseRef,
    pub operation: BrowserServiceOperationCorrelationRef,
}

impl BrowserServiceCommandPayload for BrowserServiceCancelRequest {
    const OPERATION: &'static str = BROWSER_SERVICE_CANCEL_OPERATION;
    const REQUIRES_IDEMPOTENCY: bool = true;

    fn validate_payload(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        self.lease.validate()?;
        self.operation.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCancelResult {
    pub context: BrowserServiceResultContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<BrowserServiceOperationSnapshot>,
}

impl BrowserServiceCommandResult<BrowserServiceCancelRequest> for BrowserServiceCancelResult {
    fn validate_for_request(
        &self,
        request: &BrowserServiceCancelRequest,
    ) -> Result<(), ContractValidationError> {
        validate_operation_result(&self.context, self.operation.as_ref(), &request.operation)
    }
}

pub type BrowserServiceLeaseStatusRequest = BrowserServiceStatusRequest;
pub type BrowserServiceLeaseStatusResult = BrowserServiceStatusResult;

fn validate_operation_result(
    context: &BrowserServiceResultContext,
    operation: Option<&BrowserServiceOperationSnapshot>,
    requested_operation: &BrowserServiceOperationCorrelationRef,
) -> Result<(), ContractValidationError> {
    context.validate()?;
    ensure_no_artifacts(context)?;
    match (context.disposition, operation) {
        (BrowserServiceDisposition::Succeeded, Some(operation)) => {
            operation.validate()?;
            if &operation.operation != requested_operation
                || operation.disposition == Some(BrowserServiceDisposition::OutcomeUnknown)
            {
                return Err(ContractValidationError::new(
                    "operation",
                    "must match the request and not hide an outcome_unknown closure",
                ));
            }
            Ok(())
        }
        (BrowserServiceDisposition::Succeeded, None) => Err(ContractValidationError::new(
            "operation",
            "is required for a successful result",
        )),
        (BrowserServiceDisposition::OutcomeUnknown, Some(operation)) => {
            operation.validate()?;
            if &operation.operation != requested_operation
                || operation.state != BrowserServiceOperationState::Settled
                || operation.disposition != Some(BrowserServiceDisposition::OutcomeUnknown)
            {
                return Err(ContractValidationError::new(
                    "operation",
                    "must close the requested operation as outcome_unknown",
                ));
            }
            Ok(())
        }
        (BrowserServiceDisposition::OutcomeUnknown, None) => Err(ContractValidationError::new(
            "operation",
            "is required for an outcome_unknown result",
        )),
        (_, None) => Ok(()),
        _ => Err(ContractValidationError::new(
            "operation",
            "must be absent for this non-success outcome",
        )),
    }
}

fn validate_operations(
    operations: &[BrowserServiceOperationSnapshot],
) -> Result<(), ContractValidationError> {
    if operations.len() > MAX_BROWSER_SERVICE_OPERATIONS {
        return Err(ContractValidationError::new(
            "operations",
            "has too many entries",
        ));
    }
    let mut unique = BTreeSet::new();
    for operation in operations {
        operation.validate()?;
        if !unique.insert(&operation.operation) {
            return Err(ContractValidationError::new(
                "operations",
                "contains duplicate operation correlations",
            ));
        }
    }
    Ok(())
}

fn ensure_no_artifacts(
    context: &BrowserServiceResultContext,
) -> Result<(), ContractValidationError> {
    if !context.artifact_refs.is_empty() {
        return Err(ContractValidationError::new(
            "artifact_refs",
            "must be empty for this result",
        ));
    }
    Ok(())
}
