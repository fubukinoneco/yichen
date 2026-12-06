use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, ProtocolVersion, TraceContext};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct EventEnvelope<T> {
    pub protocol_version: ProtocolVersion,
    pub trace: TraceContext,
    pub event_id: String,
    pub event: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub emitted_at_unix_ms: u64,
    pub payload: T,
}

impl<T> EventEnvelope<T> {
    pub fn new(
        trace: TraceContext,
        event_id: impl Into<String>,
        event: impl Into<String>,
        sequence: u64,
        emitted_at_unix_ms: u64,
        payload: T,
    ) -> Result<Self, ContractValidationError> {
        let event_id = event_id.into();
        let event = event.into();
        let envelope = Self {
            protocol_version: crate::CURRENT_PROTOCOL_VERSION,
            trace,
            event_id,
            event,
            sequence,
            emitted_at_unix_ms,
            payload,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_version.validate_current()?;
        self.trace.validate()?;
        validate_identifier("event_id", &self.event_id)?;
        validate_namespace("event", &self.event)
    }
}
