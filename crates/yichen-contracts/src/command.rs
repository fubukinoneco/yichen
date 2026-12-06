use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ContractValidationError, ErrorEnvelope, IdempotencyContext, IdempotencyResult, ProtocolVersion,
    TraceContext,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct CommandEnvelope<T> {
    pub protocol_version: ProtocolVersion,
    pub trace: TraceContext,
    pub command_id: String,
    pub command: String,
    pub payload: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyContext>,
}

impl<T> CommandEnvelope<T> {
    pub fn new(
        trace: TraceContext,
        command_id: impl Into<String>,
        command: impl Into<String>,
        payload: T,
    ) -> Result<Self, ContractValidationError> {
        let command_id = command_id.into();
        let command = command.into();
        let envelope = Self {
            protocol_version: crate::CURRENT_PROTOCOL_VERSION,
            trace,
            command_id,
            command,
            payload,
            idempotency: None,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_version.validate_current()?;
        self.trace.validate()?;
        validate_identifier("command_id", &self.command_id)?;
        validate_namespace("command", &self.command)?;
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
            if idempotency.scope != self.command {
                return Err(ContractValidationError::new(
                    "idempotency.scope",
                    "must match the command namespace",
                ));
            }
        }
        Ok(())
    }

    pub fn with_idempotency(
        mut self,
        idempotency: IdempotencyContext,
    ) -> Result<Self, ContractValidationError> {
        self.idempotency = Some(idempotency);
        self.validate()?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::CommandEnvelope;
    use crate::{IdempotencyContext, TraceContext};

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const FINGERPRINT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn command_idempotency_scope_must_match_the_command() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("valid trace");
        let command =
            CommandEnvelope::new(trace, "command-01", "workspace.open", ()).expect("valid command");
        let idempotency = IdempotencyContext::new(KEY, FINGERPRINT, "workspace.close")
            .expect("valid idempotency");

        assert!(command.with_idempotency(idempotency).is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommandOutcome<T> {
    Succeeded { data: T },
    Failed { error: Box<ErrorEnvelope> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct CommandResponseEnvelope<T> {
    pub protocol_version: ProtocolVersion,
    pub trace: TraceContext,
    pub command_id: String,
    pub outcome: CommandOutcome<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyResult>,
}

impl<T> CommandResponseEnvelope<T> {
    pub fn succeeded(
        trace: TraceContext,
        command_id: impl Into<String>,
        data: T,
    ) -> Result<Self, ContractValidationError> {
        Self::new(trace, command_id, CommandOutcome::Succeeded { data })
    }

    pub fn failed(
        trace: TraceContext,
        command_id: impl Into<String>,
        error: ErrorEnvelope,
    ) -> Result<Self, ContractValidationError> {
        Self::new(
            trace,
            command_id,
            CommandOutcome::Failed {
                error: Box::new(error),
            },
        )
    }

    fn new(
        trace: TraceContext,
        command_id: impl Into<String>,
        outcome: CommandOutcome<T>,
    ) -> Result<Self, ContractValidationError> {
        let command_id = command_id.into();
        let envelope = Self {
            protocol_version: crate::CURRENT_PROTOCOL_VERSION,
            trace,
            command_id,
            outcome,
            idempotency: None,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_version.validate_current()?;
        self.trace.validate()?;
        validate_identifier("command_id", &self.command_id)?;
        if let CommandOutcome::Failed { error } = &self.outcome {
            error.validate()?;
            if error.trace_id != self.trace.trace_id {
                return Err(ContractValidationError::new(
                    "error.trace_id",
                    "must match the response trace",
                ));
            }
        }
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
        }
        Ok(())
    }

    pub fn with_idempotency(
        mut self,
        idempotency: IdempotencyResult,
    ) -> Result<Self, ContractValidationError> {
        idempotency.validate()?;
        self.idempotency = Some(idempotency);
        Ok(self)
    }
}
