#![forbid(unsafe_code)]

//! Profile-driven ownership and authenticated stdio transport for Python sidecars.

mod process;

pub use process::{
    beichen_ordinary_diagnostic_operation_allowed,
    MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT, MANAGED_SIDECAR_BOOTSTRAP_CONTROL_OPERATION,
    MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE, MANAGED_SIDECAR_CHANNEL_STATE_OPERATION, MANAGED_SIDECAR_REQUEST_TIMEOUT,
    MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE, MANAGED_SIDECAR_FURNACE_HOST_ROUTE, MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES,
    ManagedSidecarFurnaceError, ManagedSidecarFurnaceOperation, ManagedSidecarFurnacePort,
    ManagedSidecarBackgroundHostRequestDrain,
    ManagedSidecarBootstrapControlAck, ManagedSidecarBootstrapMode, ManagedSidecarChannelStatePort, ManagedSidecarConfig,
    ManagedSidecarEndedProof, ManagedSidecarError, ManagedSidecarErrorKind,
    ManagedSidecarFailureObservation, ManagedSidecarHealth, ManagedSidecarHealthSnapshot,
    ManagedSidecarInterruptedProof, ManagedSidecarLibraryRequest, ManagedSidecarMaintenanceOutcome,
    ManagedSidecarManager, ManagedSidecarProcessDiagnostic, ManagedSidecarProfile,
    ManagedSidecarReadiness, ManagedSidecarRecoveryEnvelopeDiagnostic,
    ManagedSidecarSequenceError, ManagedSidecarSequenceGatePort, ManagedSidecarSequenceOperation, ManagedSidecarSequencePort,
    ManagedSidecarRuntimeSubscription, ManagedSidecarRuntimeWitness, ManagedSidecarStallState,
    ManagedSidecarStartOutcome, ManagedSidecarStopOutcome, ManagedSidecarStreamEvent,
    ManagedSidecarSupervisionPolicy, ManagedSidecarSupervisionSnapshot,
};
