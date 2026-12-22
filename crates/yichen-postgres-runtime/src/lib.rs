#![forbid(unsafe_code)]

//! Managed PostgreSQL runtime owned by YiChen.
//!
//! This crate owns cluster lifecycle infrastructure, not feature tables or
//! workspace business migrations.

mod backup;
mod cluster;
mod database;
mod migration;
mod process;
mod process_command;
mod resource;

pub use backup::{
    BackupKind, BackupManifest, DatabaseBackup, MigrationWithBackupReport, PostgresBackupService,
    RestoreValidationReport,
};
pub use cluster::{
    BootstrapCredential, ClusterInitOutcome, ClusterState, InitdbProcessExit, PostgresClusterInitializer,
    PostgresRuntimeError, PostgresRuntimeErrorKind,
};
pub use database::{
    DatabaseProvisionOutcome, DatabaseTarget, DatabaseTargetKind, PostgresDatabaseCatalog,
    WorkspaceDatabaseKey,
};
pub use migration::{
    MigrationApplyHook, MigrationApplyReport, MigrationDefinition, MigrationModuleId, MigrationSet,
    MigrationStatus,
};
pub use process::{
    PostgresHealth, PostgresInstanceGeneration, PostgresMaintenanceOutcome, PostgresProcessManager, PostgresStartOutcome,
    PostgresStopOutcome,
};
pub use resource::PostgresResourceSampler;
