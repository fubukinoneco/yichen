#![forbid(unsafe_code)]

//! Profile-driven ownership and authenticated stdio transport for Python sidecars.

mod process;

pub use process::{
    MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT, MANAGED_SIDECAR_BOOTSTRAP_CONTROL_OPERATION,
    MANAGED_SIDECAR_REQUEST_TIMEOUT, ManagedSidecarBackgroundHostRequestDrain,
    ManagedSidecarBootstrapControlAck, ManagedSidecarBootstrapMode, ManagedSidecarConfig,
    ManagedSidecarEndedProof, ManagedSidecarError, ManagedSidecarErrorKind,
    ManagedSidecarFailureObservation, ManagedSidecarHealth, ManagedSidecarHealthSnapshot,
    ManagedSidecarInterruptedProof, ManagedSidecarLibraryRequest, ManagedSidecarMaintenanceOutcome,
    ManagedSidecarManager, ManagedSidecarProcessDiagnostic, ManagedSidecarProfile,
    ManagedSidecarReadiness, ManagedSidecarRecoveryEnvelopeDiagnostic,
    ManagedSidecarRuntimeSubscription, ManagedSidecarRuntimeWitness, ManagedSidecarStallState,
    ManagedSidecarStartOutcome, ManagedSidecarStopOutcome, ManagedSidecarStreamEvent,
    ManagedSidecarSupervisionPolicy, ManagedSidecarSupervisionSnapshot,
};
