#![forbid(unsafe_code)]

//! Runtime composition and lifecycle contracts.
//!
//! Feature business rules and platform process handles do not belong here.

mod data_root;
mod mode;
mod model_assets;
mod supervisor;
mod upgrade;

pub use data_root::{
    DataDirectory, DataRootError, DataRootErrorKind, DataRootLayout, DataRootLocation,
    DataRootMigrationPlan, MigrationStrategy,
};
pub use mode::{
    RuntimeMode, RuntimeModeCapabilities, RuntimeModeChange, RuntimeModeController,
    RuntimeModeError, RuntimeModeErrorKind, RuntimeModeSnapshot,
};
pub use model_assets::{builtin_model_storage_relpath, BUILTIN_MODEL_DIRECTORY};

pub use supervisor::{
    DesiredProcessState, ExitCause, ExitObservation, HealthObservation, ManagedProcessId,
    ManagedProcessSnapshot, ProcessHealth, ProcessPhase, ProcessSupervisorPort, RestartBudget,
    RestartDecision, RestartPolicy, StopReason, SupervisorContractError,
};
pub use upgrade::{
    BackupEvidence, BackupScopeEvidence, DataRootDescriptor, DataRootLocationDescriptor,
    ModuleMigrationStep, ModuleSchemaState, ModuleSchemaSupport, ReleaseFileEntry, ReleaseManifest,
    UpgradeAssessment, UpgradeBlockReason, UpgradeMode, UpgradePlan, UpgradeWriteAuthorization,
};
