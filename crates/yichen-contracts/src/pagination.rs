use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ProtocolVersion};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub limit: u32,
}

impl PageRequest {
    pub fn new(cursor: Option<String>, limit: u32) -> Result<Self, ContractValidationError> {
        let request = Self { cursor, limit };
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.limit == 0 {
            return Err(ContractValidationError::new(
                "limit",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PageEnvelope<T> {
    pub protocol_version: ProtocolVersion,
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl<T> PageEnvelope<T> {
    pub fn new(items: Vec<T>, next_cursor: Option<String>) -> Self {
        Self {
            protocol_version: crate::CURRENT_PROTOCOL_VERSION,
            items,
            next_cursor,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_version.validate_current()
    }
}

#[cfg(test)]
mod tests {
    use super::{PageEnvelope, PageRequest};
    use crate::ProtocolVersion;

    #[test]
    fn zero_page_size_is_rejected() {
        assert!(PageRequest::new(None, 0).is_err());
    }

    #[test]
    fn page_envelope_rejects_an_unsupported_protocol_version() {
        let mut page = PageEnvelope::new(Vec::<String>::new(), None);
        page.protocol_version = ProtocolVersion::new(0, 2);
        assert!(page.validate().is_err());
    }
}
