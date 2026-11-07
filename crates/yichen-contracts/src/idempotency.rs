use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const IDEMPOTENCY_KEY_HEX_LENGTH: usize = 32;
pub const REQUEST_FINGERPRINT_HEX_LENGTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdempotencyContext {
    pub key: String,
    pub request_fingerprint: String,
    pub scope: String,
}

impl IdempotencyContext {
    pub fn new(
        key: impl Into<String>,
        request_fingerprint: impl Into<String>,
        scope: impl Into<String>,
    ) -> Result<Self, ContractValidationError> {
        let context = Self {
            key: key.into(),
            request_fingerprint: request_fingerprint.into(),
            scope: scope.into(),
        };
        context.validate()?;
        Ok(context)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_hex("idempotency.key", &self.key, IDEMPOTENCY_KEY_HEX_LENGTH)?;
        validate_hex(
            "idempotency.request_fingerprint",
            &self.request_fingerprint,
            REQUEST_FINGERPRINT_HEX_LENGTH,
        )?;
        crate::validation::validate_namespace("idempotency.scope", &self.scope)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyRecordState {
    InFlight,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdempotencyRecord {
    pub context: IdempotencyContext,
    pub state: IdempotencyRecordState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl IdempotencyRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.context.validate()?;
        if self.expires_at_unix_ms <= self.created_at_unix_ms {
            return Err(ContractValidationError::new(
                "idempotency.expires_at_unix_ms",
                "must be later than created_at_unix_ms",
            ));
        }
        Ok(())
    }

    pub fn decide(
        &self,
        request: &IdempotencyContext,
        now_unix_ms: u64,
    ) -> Result<IdempotencyDecision, ContractValidationError> {
        self.validate()?;
        request.validate()?;

        if now_unix_ms >= self.expires_at_unix_ms {
            return Ok(IdempotencyDecision::ExecuteAfterExpiry);
        }
        if self.context.key != request.key || self.context.scope != request.scope {
            return Ok(IdempotencyDecision::Execute);
        }
        if self.context.request_fingerprint != request.request_fingerprint {
            return Ok(IdempotencyDecision::RejectFingerprintMismatch);
        }
        Ok(match self.state {
            IdempotencyRecordState::InFlight => IdempotencyDecision::JoinInFlight,
            IdempotencyRecordState::Completed => IdempotencyDecision::ReuseCompleted,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyDecision {
    Execute,
    ExecuteAfterExpiry,
    JoinInFlight,
    ReuseCompleted,
    RejectFingerprintMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyResultOrigin {
    Executed,
    Reused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct IdempotencyResult {
    pub key: String,
    pub origin: IdempotencyResultOrigin,
}

impl IdempotencyResult {
    pub fn new(
        key: impl Into<String>,
        origin: IdempotencyResultOrigin,
    ) -> Result<Self, ContractValidationError> {
        let result = Self {
            key: key.into(),
            origin,
        };
        result.validate()?;
        Ok(result)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_hex("idempotency.key", &self.key, IDEMPOTENCY_KEY_HEX_LENGTH)
    }
}

fn validate_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length {
        return Err(ContractValidationError::new(
            field,
            "has an invalid hexadecimal length",
        ));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ContractValidationError::new(
            field,
            "must contain lowercase hexadecimal characters",
        ));
    }
    if value.bytes().all(|byte| byte == b'0') {
        return Err(ContractValidationError::new(field, "must not be all zero"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        IdempotencyContext, IdempotencyDecision, IdempotencyRecord, IdempotencyRecordState,
    };

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const FINGERPRINT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER_FINGERPRINT: &str =
        "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn context(fingerprint: &str) -> IdempotencyContext {
        IdempotencyContext::new(KEY, fingerprint, "workspace.resource_write")
            .expect("valid idempotency context")
    }

    fn record(state: IdempotencyRecordState) -> IdempotencyRecord {
        IdempotencyRecord {
            context: context(FINGERPRINT),
            state,
            created_at_unix_ms: 100,
            expires_at_unix_ms: 200,
        }
    }

    #[test]
    fn matching_in_flight_and_completed_requests_do_not_execute_again() {
        assert_eq!(
            record(IdempotencyRecordState::InFlight)
                .decide(&context(FINGERPRINT), 150)
                .expect("valid decision"),
            IdempotencyDecision::JoinInFlight
        );
        assert_eq!(
            record(IdempotencyRecordState::Completed)
                .decide(&context(FINGERPRINT), 150)
                .expect("valid decision"),
            IdempotencyDecision::ReuseCompleted
        );
    }

    #[test]
    fn same_key_with_different_request_is_a_stable_conflict() {
        assert_eq!(
            record(IdempotencyRecordState::Completed)
                .decide(&context(OTHER_FINGERPRINT), 150)
                .expect("valid decision"),
            IdempotencyDecision::RejectFingerprintMismatch
        );
    }

    #[test]
    fn expired_or_different_scope_records_do_not_block_new_execution() {
        assert_eq!(
            record(IdempotencyRecordState::Completed)
                .decide(&context(OTHER_FINGERPRINT), 200)
                .expect("valid decision"),
            IdempotencyDecision::ExecuteAfterExpiry
        );
        let different_scope = IdempotencyContext::new(KEY, FINGERPRINT, "workspace.forum_write")
            .expect("valid context");
        assert_eq!(
            record(IdempotencyRecordState::Completed)
                .decide(&different_scope, 150)
                .expect("valid decision"),
            IdempotencyDecision::Execute
        );
    }
}
