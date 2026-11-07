use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    EventEnvelope, Retryability,
};
use yichen_kernel::{KERNEL_CRATE_NAME, KERNEL_VERSION};

pub const DESKTOP_HEALTH_COMMAND: &str = "desktop.bootstrap_health";
pub const DESKTOP_RUNTIME_READY_EVENT: &str = "desktop.runtime_ready";
pub const DESKTOP_RUNTIME_READY_CHANNEL: &str = "desktop:runtime-ready";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopBootstrapHealthRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopBootstrapHealth {
    pub status: String,
    pub kernel_name: String,
    pub kernel_version: String,
    pub webview2_version: String,
}

impl DesktopBootstrapHealth {
    pub fn ready(webview2_version: String) -> Self {
        Self {
            status: "ready".into(),
            kernel_name: KERNEL_CRATE_NAME.into(),
            kernel_version: KERNEL_VERSION.into(),
            webview2_version,
        }
    }
}

pub struct DesktopHealthExchange {
    pub response: CommandResponseEnvelope<DesktopBootstrapHealth>,
    pub event: Option<EventEnvelope<DesktopBootstrapHealth>>,
}

pub struct DesktopRuntimeState {
    health: DesktopBootstrapHealth,
    event_sequence: AtomicU64,
}

impl DesktopRuntimeState {
    pub fn new(health: DesktopBootstrapHealth) -> Self {
        Self {
            health,
            event_sequence: AtomicU64::new(0),
        }
    }

    pub fn handle_health(
        &self,
        request: CommandEnvelope<DesktopBootstrapHealthRequest>,
    ) -> Result<DesktopHealthExchange, &'static str> {
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        let response_trace = request
            .trace
            .child(random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;

        if request.command != DESKTOP_HEALTH_COMMAND {
            let error = ErrorEnvelope::new(
                "ipc.unknown_command",
                ErrorCategory::Validation,
                "error.ipc.unknown_command",
                Retryability::Never,
                ErrorSeverity::Warning,
                response_trace.trace_id.clone(),
            )
            .map_err(|_| "desktop.error_envelope_unavailable")?;
            let response =
                CommandResponseEnvelope::failed(response_trace, request.command_id, error)
                    .map_err(|_| "desktop.response_envelope_unavailable")?;
            return Ok(DesktopHealthExchange {
                response,
                event: None,
            });
        }

        let response = CommandResponseEnvelope::succeeded(
            response_trace.clone(),
            request.command_id,
            self.health.clone(),
        )
        .map_err(|_| "desktop.response_envelope_unavailable")?;
        let sequence = self.event_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let event = EventEnvelope::new(
            response_trace,
            random_hex(16)?,
            DESKTOP_RUNTIME_READY_EVENT,
            sequence,
            unix_time_ms()?,
            self.health.clone(),
        )
        .map_err(|_| "desktop.event_envelope_unavailable")?;

        Ok(DesktopHealthExchange {
            response,
            event: Some(event),
        })
    }
}

pub(crate) fn random_hex(byte_length: usize) -> Result<String, &'static str> {
    let mut bytes = vec![0_u8; byte_length];
    getrandom::fill(&mut bytes).map_err(|_| "desktop.random_unavailable")?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err("desktop.random_unavailable");
    }
    let mut value = String::with_capacity(byte_length * 2);
    for byte in bytes {
        use std::fmt::Write;
        write!(&mut value, "{byte:02x}").map_err(|_| "desktop.random_unavailable")?;
    }
    Ok(value)
}

pub(crate) fn unix_time_ms() -> Result<u64, &'static str> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "desktop.clock_unavailable")?;
    u64::try_from(elapsed.as_millis()).map_err(|_| "desktop.clock_unavailable")
}

pub(crate) fn fresh_trace() -> Result<yichen_contracts::TraceContext, &'static str> {
    yichen_contracts::TraceContext::root(random_hex(16)?, random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{CommandEnvelope, CommandOutcome};

    use super::{
        DESKTOP_HEALTH_COMMAND, DesktopBootstrapHealth, DesktopBootstrapHealthRequest,
        DesktopRuntimeState, fresh_trace,
    };

    fn state() -> DesktopRuntimeState {
        DesktopRuntimeState::new(DesktopBootstrapHealth::ready("150.0.0.0".into()))
    }

    #[test]
    fn health_command_returns_typed_response_and_runtime_event() {
        let request = CommandEnvelope::new(
            fresh_trace().expect("fresh trace"),
            "command-01",
            DESKTOP_HEALTH_COMMAND,
            DesktopBootstrapHealthRequest {},
        )
        .expect("valid request");
        let exchange = state().handle_health(request).expect("health exchange");

        assert!(matches!(
            exchange.response.outcome,
            CommandOutcome::Succeeded { .. }
        ));
        let event = exchange.event.expect("runtime event");
        assert_eq!(event.event, "desktop.runtime_ready");
        assert_eq!(event.sequence, 1);
        assert_eq!(event.trace.trace_id, exchange.response.trace.trace_id);
    }

    #[test]
    fn unknown_command_uses_unified_error_without_ready_event() {
        let request = CommandEnvelope::new(
            fresh_trace().expect("fresh trace"),
            "command-02",
            "desktop.unknown",
            DesktopBootstrapHealthRequest {},
        )
        .expect("valid request");
        let exchange = state().handle_health(request).expect("error exchange");

        let CommandOutcome::Failed { error } = exchange.response.outcome else {
            panic!("unknown command must fail");
        };
        assert_eq!(error.code, "ipc.unknown_command");
        assert!(exchange.event.is_none());
    }
}
