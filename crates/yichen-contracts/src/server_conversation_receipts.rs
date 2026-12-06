use serde::{Deserialize, Serialize};
use crate::ContractValidationError;
use super::{ServerConversationMessageSendResult, ServerConversationSessionRequest,
    validate_lower_hex, validate_now};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessageReceiptRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub request_fingerprint: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationMessageReceiptRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_lower_hex("request_fingerprint", &self.request_fingerprint, 64)?;
        validate_now(self.now_unix_ms)
    }
}

/// No result means unknown, never evidence that the original send had no effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessageReceipt {
    pub mutation_id: String,
    pub request_fingerprint: String,
    pub result: Option<ServerConversationMessageSendResult>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

impl ServerConversationMessageReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_lower_hex("request_fingerprint", &self.request_fingerprint, 64)?;
        if self.result.is_some() != self.expires_at_unix_ms.is_some() {
            return Err(ContractValidationError::new("result", "must have an exact receipt expiry"));
        }
        if let Some(result) = &self.result { result.validate()?; }
        if let Some(expires) = self.expires_at_unix_ms { validate_now(expires)?; }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_receipt_is_unknown_and_cannot_claim_a_result_expiry() {
        let mut receipt = ServerConversationMessageReceipt { mutation_id: "a".repeat(32),
            request_fingerprint: "b".repeat(64), result: None, expires_at_unix_ms: None };
        assert!(receipt.validate().is_ok());
        receipt.expires_at_unix_ms = Some(100);
        assert!(receipt.validate().is_err());
        receipt.expires_at_unix_ms = None;
        receipt.request_fingerprint = "not-a-digest".into();
        assert!(receipt.validate().is_err());
    }
}
