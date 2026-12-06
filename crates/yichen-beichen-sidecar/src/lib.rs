#![forbid(unsafe_code)]

//! Beichen Python sidecar process ownership and authenticated stdio client.

mod process;

pub use process::{
    BEICHEN_BOOTSTRAP_CONTRACT, BEICHEN_BOOTSTRAP_CONTROL_CONTRACT, BEICHEN_BOOTSTRAP_PROTOCOL,
    BEICHEN_PROCESS_ID, BEICHEN_SESSION_TOKEN_ENVIRONMENT, BEICHEN_SUPERVISED_BOOTSTRAP_CONTRACT,
    BeichenBootstrapControlAck, BeichenHealthSnapshot, BeichenMaintenanceOutcome, BeichenReadiness,
    BeichenSidecarConfig, BeichenSidecarError, BeichenSidecarErrorKind, BeichenSidecarHealth,
    BeichenSidecarManager, BeichenStartOutcome, BeichenStopOutcome, BeichenStreamEvent,
    BeichenSupervisionSnapshot,
};
