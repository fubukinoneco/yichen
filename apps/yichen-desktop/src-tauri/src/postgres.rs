use std::path::PathBuf;
use std::sync::{Arc, Mutex, TryLockError};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use yichen_contracts::{ServerLicense, ServerSessionEstablished};
use yichen_identity::{
    PersonIdentity, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
    RegisteredDevice, SecretBytes, ServerRuntimeCredentialService,
};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_journal::journal_migration_set;
use yichen_local_files::local_files_migration_set;
use yichen_mod_store::{PostgresModStore, mod_store_migration_set};
use yichen_planning::{PostgresPlanningService, planning_migration_set};
use yichen_platform_windows::WindowsProtectedSecretStore;
use yichen_postgres_runtime::{
    BootstrapCredential, ClusterState, DatabaseProvisionOutcome, DatabaseTarget, MigrationSet,
    PostgresBackupService, PostgresClusterInitializer, PostgresHealth, PostgresMaintenanceOutcome,
    PostgresInstanceGeneration, PostgresProcessManager, PostgresRuntimeErrorKind, WorkspaceDatabaseKey,
};
use yichen_resource::external_collection::{
    PostgresExternalCollectionStore, external_collection_migration_set,
};
use yichen_resource::{PostgresResourceIdentityStore, resource_migration_set};
use yichen_runtime::{DataDirectory, DataRootLayout, ProcessHealth, StopReason};
use yichen_server::{
    PostgresMembershipStore, PostgresSessionStore, SERVER_RUNTIME_DESCRIPTOR_FILE,
    ServerInitializationErrorKind, ServerInitializationRequest, ServerInitializationResult,
    ServerInitializationService, server_migration_set,
};
use yichen_transfer::{PostgresTransferStore, transfer_migration_set};
use yichen_xingshi_bridge::{
    PostgresXingshiKnowledgeStore, PostgresXingshiResourceStore, xingshi_knowledge_migration_set,
    xingshi_resource_migration_set,
};
use yichen_xingshi_runtime::{
    PostgresCognitionQueryService, PostgresGovernanceStore, PostgresHostBusinessBundleService,
    PostgresXingshiFormalClientHealth, PostgresXingshiFormalStore, XingshiJsonlBackupService,
    beichen_governance_migration_set, xingshi_formal_migration_set,
};

use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::server_runtime_binding::{
    VerifiedServerOwnerBinding, authenticated_owner_binding,
    authorize_active_client_with_owner_binding, verify_active_client,
    verify_active_client_with_owner_binding, verify_recoverable_client,
};
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};
use crate::xingshi_formal::{PostgresFormalScheduleProbe, PostgresFormalSemanticSearch};

#[cfg(test)]
#[path = "postgres_supervisor_readiness_tests.rs"]
mod supervisor_shutdown_regression;

const POSTGRES_SECRET_REF: &str = "postgres.runtime";
pub(crate) const SERVER_LISTENER_DATABASE_CLIENT_COUNT: usize = 11;
const SERVER_LISTENER_ADDITIONAL_CLIENT_COUNT: usize = SERVER_LISTENER_DATABASE_CLIENT_COUNT - 1;
const LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS: u64 = 2 * 60 * 1_000;
const LOCAL_OWNER_INTERACTION_RECORD_INTERVAL_MS: u64 = 60 * 1_000;

pub(crate) struct PreparedServerListenerClients {
    clients: [postgres::Client; SERVER_LISTENER_DATABASE_CLIENT_COUNT],
    instance: Option<PostgresInstanceGeneration>,
}

impl PreparedServerListenerClients {
    #[cfg(test)]
    pub(crate) fn from_clients(clients: Vec<postgres::Client>) -> Result<Self, &'static str> {
        Self::from_bound_clients(clients, None)
    }

    fn from_bound_clients(clients: Vec<postgres::Client>, instance: Option<PostgresInstanceGeneration>) -> Result<Self, &'static str> {
        Ok(Self {
            clients: clients
                .try_into()
                .map_err(|_| "server.database_connection_failed")?,
            instance,
        })
    }

    pub(crate) fn into_parts(self) -> ([postgres::Client; SERVER_LISTENER_DATABASE_CLIENT_COUNT], Option<PostgresInstanceGeneration>) {
        (self.clients, self.instance)
    }
}

/// Identifies one published set of native workspace stores, even across a
/// same-account reactivation while the postmaster is still running.
#[derive(Clone)]
pub(crate) struct WorkspaceStorageGeneration {
    instance: PostgresInstanceGeneration,
    revision: u64,
    current: Arc<AtomicBool>,
}

impl WorkspaceStorageGeneration {
    fn new(instance: PostgresInstanceGeneration) -> Self {
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        Self { instance, revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed), current: Arc::new(AtomicBool::new(true)) }
    }

    pub(crate) fn id(&self) -> u64 {
        self.revision
    }

    pub(crate) fn instance_id(&self) -> u64 {
        self.instance.id()
    }

    pub(crate) fn is_current(&self) -> bool {
        self.current.load(Ordering::Acquire) && self.instance.is_current()
    }

    fn retire(&self) {
        self.current.store(false, Ordering::Release);
    }
}

struct WorkspaceMigrationSet {
    failure_code: &'static str,
    set: MigrationSet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PrimaryServerMigrationStamp {
    workspace_database_key: String,
    target_version: u32,
    instance_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedLocalOwnerSession {
    license_signature: String,
    instance_id: u64,
    session: ServerSessionEstablished,
    last_interaction_recorded_at_unix_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimaryServerMigrationOutcome {
    Unchanged,
    Applied,
}

pub struct DesktopPostgresState {
    data_root: DataRootLayout,
    #[cfg(test)]
    runtime_root_override: Option<PathBuf>,
    #[cfg(test)]
    bootstrap_credential_override: Option<String>,
    #[cfg(test)]
    secret_store_override: Option<Box<dyn ProtectedSecretStore>>,
    secret_store: WindowsProtectedSecretStore,
    workspace_activation: Mutex<()>,
    active_workspace_key: Mutex<Option<String>>,
    workspace_storage_generation: Mutex<Option<WorkspaceStorageGeneration>>,
    manager: Mutex<Option<PostgresProcessManager>>,
    primary_server_migration: Mutex<Option<PrimaryServerMigrationStamp>>,
    local_owner_session: Mutex<Option<CachedLocalOwnerSession>>,
    planning: Mutex<Option<Arc<PostgresPlanningService>>>,
    jobs: Mutex<Option<Arc<PostgresJobQueue>>>,
    transfers: Mutex<Option<Arc<PostgresTransferStore>>>,
    resources: Mutex<Option<Arc<PostgresResourceIdentityStore>>>,
    external_collections: Mutex<Option<Arc<PostgresExternalCollectionStore>>>,
    xingshi_resources: Mutex<Option<Arc<PostgresXingshiResourceStore>>>,
    xingshi_knowledge: Mutex<Option<Arc<PostgresXingshiKnowledgeStore>>>,
    xingshi_formal: Mutex<Option<Arc<PostgresXingshiFormalStore>>>,
    xingshi_formal_quarantine: Mutex<Option<&'static str>>,
    xingshi_cognition_query: Mutex<Option<Arc<PostgresCognitionQueryService>>>,
    xingshi_semantic_search: Mutex<Option<Arc<PostgresFormalSemanticSearch>>>,
    xingshi_schedule_probe: Mutex<Option<Arc<PostgresFormalScheduleProbe>>>,
    xingshi_business_sources: Mutex<Option<Arc<PostgresHostBusinessBundleService>>>,
    xingshi_formal_backup: Mutex<Option<Arc<XingshiJsonlBackupService>>>,
    governance: Mutex<Option<Arc<PostgresGovernanceStore>>>,
    mod_store: Mutex<Option<Arc<PostgresModStore>>>,
}

impl DesktopPostgresState {
    pub fn new(data_root: DataRootLayout) -> Self {
        Self {
            data_root,
            #[cfg(test)]
            runtime_root_override: None,
            #[cfg(test)]
            bootstrap_credential_override: None,
            #[cfg(test)]
            secret_store_override: None,
            secret_store: WindowsProtectedSecretStore::new(),
            workspace_activation: Mutex::new(()),
            active_workspace_key: Mutex::new(None),
            workspace_storage_generation: Mutex::new(None),
            manager: Mutex::new(None),
            primary_server_migration: Mutex::new(None),
            local_owner_session: Mutex::new(None),
            planning: Mutex::new(None),
            jobs: Mutex::new(None),
            transfers: Mutex::new(None),
            resources: Mutex::new(None),
            external_collections: Mutex::new(None),
            xingshi_resources: Mutex::new(None),
            xingshi_knowledge: Mutex::new(None),
            xingshi_formal: Mutex::new(None),
            xingshi_formal_quarantine: Mutex::new(None),
            xingshi_cognition_query: Mutex::new(None),
            xingshi_semantic_search: Mutex::new(None),
            xingshi_schedule_probe: Mutex::new(None),
            xingshi_business_sources: Mutex::new(None),
            xingshi_formal_backup: Mutex::new(None),
            governance: Mutex::new(None),
            mod_store: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_runtime_root(data_root: DataRootLayout, runtime_root: PathBuf) -> Self {
        let mut state = Self::new(data_root);
        state.runtime_root_override = Some(runtime_root);
        state.bootstrap_credential_override = Some("e".repeat(64));
        state
    }

    #[cfg(test)]
    pub(crate) fn new_with_runtime_and_secret_store_for_test(
        data_root: DataRootLayout,
        runtime_root: PathBuf,
        secret_store: Box<dyn ProtectedSecretStore>,
    ) -> Self {
        let mut state = Self::new_with_runtime_root(data_root, runtime_root);
        state.secret_store_override = Some(secret_store);
        state
    }

    fn protected_secrets(&self) -> DesktopProtectedSecrets<'_> {
        #[cfg(test)]
        if let Some(store) = self.secret_store_override.as_ref() {
            return DesktopProtectedSecrets(store.as_ref());
        }
        DesktopProtectedSecrets(&self.secret_store)
    }

    pub fn activate_workspace(&self, database_key: &str) -> Result<(), &'static str> {
        let workspace_key = WorkspaceDatabaseKey::new(database_key.to_owned())
            .map_err(|_| "postgres.workspace_database_key_invalid")?;
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.reset_workspace_services_inner()?;

        match self.activate_workspace_inner(workspace_key.as_str()) {
            Ok(instance) => {
                *self.workspace_storage_generation.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(WorkspaceStorageGeneration::new(instance));
                *self
                    .active_workspace_key
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(workspace_key.as_str().to_owned());
                Ok(())
            }
            Err(error) => {
                let _ = self.reset_workspace_services_inner();
                Err(error)
            }
        }
    }

    fn activate_workspace_inner(&self, database_key: &str) -> Result<PostgresInstanceGeneration, &'static str> {
        let workspace_key = WorkspaceDatabaseKey::new(database_key.to_owned())
            .map_err(|_| "postgres.workspace_database_key_invalid")?;
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if manager_slot.is_none() {
            *manager_slot = Some(self.build_manager()?);
        }
        let manager = manager_slot
            .as_mut()
            .ok_or("postgres.runtime_state_unavailable")?;
        manager
            .start()
            .map_err(|_| "postgres.runtime_start_failed")?;
        let catalog = manager
            .database_catalog()
            .map_err(|_| "postgres.runtime_unavailable")?;
        let provision = catalog
            .ensure_workspace_database(&workspace_key)
            .map_err(|_| "postgres.workspace_database_unavailable")?;
        let target = DatabaseTarget::workspace(&workspace_key);
        let migrations = workspace_migration_sets()?;
        let requires_preflight_backup = provision == DatabaseProvisionOutcome::AlreadyExists
            && migrations.iter().try_fold(false, |pending, migration| {
                let status = catalog
                    .migration_status(&target, &migration.set)
                    .map_err(|_| migration.failure_code)?;
                Ok::<_, &'static str>(pending || status.needs_migration())
            })?;
        if requires_preflight_backup {
            let backup_service = PostgresBackupService::new(
                &catalog,
                &self.data_root.directory(DataDirectory::Backups),
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|_| "postgres.workspace_migration_backup_unavailable")?;
            let backup = backup_service
                .create_backup(
                    &target,
                    yichen_postgres_runtime::BackupKind::MigrationPreflight,
                )
                .map_err(|_| "postgres.workspace_migration_backup_failed")?;
            backup_service
                .validate_restore(&backup)
                .map_err(|_| "postgres.workspace_migration_backup_invalid")?;
        }
        for migration in &migrations {
            catalog
                .apply_migrations(&target, &migration.set)
                .map_err(|_| migration.failure_code)?;
        }
        let job_client = catalog
            .connect(&target)
            .map_err(|_| "job.database_connection_failed")?;
        let job_heartbeat_client = catalog
            .connect(&target)
            .map_err(|_| "job.heartbeat_database_connection_failed")?;
        let job_observation_client = catalog.connect(&target).ok();
        let jobs = Arc::new(PostgresJobQueue::new_with_observation(
            job_client,
            job_heartbeat_client,
            job_observation_client,
        ));
        jobs.recover_startup(current_time_ms()?)
            .map_err(|_| "job.recovery_failed")?;
        let transfer_client = catalog
            .connect(&target)
            .map_err(|_| "transfer.database_connection_failed")?;
        let resource_client = catalog
            .connect(&target)
            .map_err(|_| "resource.database_connection_failed")?;
        let resource_heartbeat_client = catalog
            .connect(&target)
            .map_err(|_| "resource.heartbeat_database_connection_failed")?;
        let resource_worker_client = catalog
            .connect(&target)
            .map_err(|_| "resource.worker_database_connection_failed")?;
        let external_collection_client = catalog
            .connect(&target)
            .map_err(|_| "external_collection.database_connection_failed")?;
        let xingshi_resource_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.resource_database_connection_failed")?;
        let xingshi_knowledge_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.knowledge_database_connection_failed")?;
        let xingshi_formal_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let xingshi_cognition_query_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let xingshi_business_source_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let xingshi_semantic_search_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let xingshi_schedule_probe_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let xingshi_backup_client = catalog
            .connect(&target)
            .map_err(|_| "xingshi.formal_backup_database_connection_failed")?;
        let governance_client = catalog
            .connect(&target)
            .map_err(|_| "beichen.governance_database_connection_failed")?;
        let mod_store_client = catalog
            .connect(&target)
            .map_err(|_| "mod_store.database_connection_failed")?;
        let planning_client = catalog
            .connect(&target)
            .map_err(|_| "planning.storage_unavailable")?;
        *self
            .planning
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(PostgresPlanningService::new(planning_client)));
        *self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(jobs);
        *self
            .transfers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(PostgresTransferStore::new(transfer_client)));
        *self
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(PostgresResourceIdentityStore::new_with_worker(
                resource_client,
                resource_heartbeat_client,
                resource_worker_client,
            )));
        *self
            .external_collections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresExternalCollectionStore::new(external_collection_client),
        ));
        *self
            .xingshi_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresXingshiResourceStore::new(xingshi_resource_client),
        ));
        *self
            .xingshi_knowledge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresXingshiKnowledgeStore::new(xingshi_knowledge_client),
        ));
        *self
            .xingshi_formal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresXingshiFormalStore::new(xingshi_formal_client),
        ));
        *self
            .xingshi_formal_quarantine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_cognition_query
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresCognitionQueryService::new(xingshi_cognition_query_client),
        ));
        *self
            .xingshi_business_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresHostBusinessBundleService::new(xingshi_business_source_client),
        ));
        *self
            .xingshi_semantic_search
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresFormalSemanticSearch::new(xingshi_semantic_search_client),
        ));
        *self
            .xingshi_schedule_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(
            PostgresFormalScheduleProbe::new(xingshi_schedule_probe_client),
        ));
        let backup_root = self
            .data_root
            .directory(DataDirectory::Backups)
            .join("xingshi-formal");
        let xingshi_backup = XingshiJsonlBackupService::new(
            xingshi_backup_client,
            &backup_root,
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|_| "xingshi.formal_backup_unavailable")?;
        *self
            .xingshi_formal_backup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(xingshi_backup));
        *self
            .governance
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(PostgresGovernanceStore::new(governance_client)));
        let mod_store = Arc::new(PostgresModStore::new(mod_store_client));
        mod_store
            .ensure_default_repositories()
            .map_err(|_| "mod_store.repository_initialization_failed")?;
        mod_store
            .ensure_default_handbooks()
            .map_err(|_| "mod_store.handbook_initialization_failed")?;
        *self
            .mod_store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(mod_store);
        manager.instance_generation().ok_or("postgres.runtime_unavailable")
    }

    pub fn initialize_primary_server(
        &self,
        owner_identity: &PersonIdentity,
        owner_device: &RegisteredDevice,
        request: &ServerInitializationRequest,
    ) -> Result<ServerInitializationResult, &'static str> {
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if manager_slot.is_none() {
            *manager_slot = Some(self.build_manager()?);
        }
        let manager = manager_slot
            .as_mut()
            .ok_or("postgres.runtime_state_unavailable")?;
        manager
            .start()
            .map_err(|_| "postgres.runtime_start_failed")?;
        let catalog = manager
            .database_catalog()
            .map_err(|_| "postgres.runtime_unavailable")?;
        let root = self.primary_server_root();
        ServerInitializationService::new(&self.protected_secrets())
            .initialize(&root, &catalog, owner_identity, owner_device, request)
            .map_err(|error| map_server_initialization_error(error.kind()))
    }

    pub fn connect_primary_server_database(
        &self,
        identity: &DesktopIdentityState,
    ) -> Result<postgres::Client, &'static str> {
        let license = self.primary_server_public_license()?;
        self.connect_primary_server_database_with_license(identity, &license)
    }

    pub(crate) fn prepare_primary_server_listener_clients(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
    ) -> Result<PreparedServerListenerClients, &'static str> {
        let (clients, instance) = self.prepare_bound_primary_server_operation_clients(
            identity,
            license,
            1 + SERVER_LISTENER_ADDITIONAL_CLIENT_COUNT,
        )?;
        PreparedServerListenerClients::from_bound_clients(clients, Some(instance))
    }

    pub(crate) fn prepare_primary_server_operation_clients(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
        total_count: usize,
    ) -> Result<Vec<postgres::Client>, &'static str> {
        self.prepare_bound_primary_server_operation_clients(identity, license, total_count)
            .map(|(clients, _)| clients)
    }

    fn prepare_bound_primary_server_operation_clients(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
        total_count: usize,
    ) -> Result<(Vec<postgres::Client>, PostgresInstanceGeneration), &'static str> {
        if total_count == 0 {
            return Err("server.database_connection_failed");
        }
        let database_key = self.primary_server_database_key()?;
        let owner_binding = authenticated_owner_binding(identity)?;

        // The pre-migration read is the authorization boundary that makes it safe to
        // apply schema changes to the descriptor-selected database.
        let (preflight, preflight_instance) = self.connect_workspace_database_bound(&database_key)?;
        let preflight =
            verify_active_client_with_owner_binding(&owner_binding, preflight, license)?;

        let (verified, instance) = match self.ensure_primary_server_migrations(&database_key)? {
            PrimaryServerMigrationOutcome::Unchanged if preflight_instance.is_current() =>
                (preflight, preflight_instance),
            _ => {
                drop(preflight);
                let (postflight, instance) = self.connect_workspace_database_bound(&database_key)?;
                (verify_active_client_with_owner_binding(&owner_binding, postflight, license)?, instance)
            }
        };

        let (additional, additional_instance) =
            self.connect_workspace_database_batch_bound_if_running(&database_key, total_count - 1)?;
        if additional_instance.id() != instance.id() || !instance.is_current() {
            return Err("server.database_connection_failed");
        }
        let mut clients = Vec::with_capacity(total_count);
        clients.push(verified);
        clients.extend(additional);
        Ok((clients, instance))
    }

    /// Explicit repair may need to open the last committed `.previous` license
    /// after a process died between the two license renames. The caller must have
    /// loaded and cryptographically verified that candidate first.
    pub(crate) fn connect_primary_server_database_for_explicit_repair(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
    ) -> Result<postgres::Client, &'static str> {
        let database_key = self.primary_server_database_key()?;
        let preflight = self.connect_workspace_database(&database_key)?;
        let preflight = verify_recoverable_client(identity, preflight, license)?;
        match self.ensure_primary_server_migrations(&database_key)? {
            PrimaryServerMigrationOutcome::Unchanged => Ok(preflight),
            PrimaryServerMigrationOutcome::Applied => {
                drop(preflight);
                let migrated = self.connect_workspace_database(&database_key)?;
                verify_recoverable_client(identity, migrated, license)
            }
        }
    }

    /// Opens and verifies the descriptor-selected database without applying any
    /// schema change. Authorization gates use this before a transaction performs
    /// its first external mutation.
    pub(crate) fn connect_primary_server_database_preflight_only(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
    ) -> Result<(postgres::Client, VerifiedServerOwnerBinding), &'static str> {
        let database_key = self.primary_server_database_key()?;
        let owner_binding = authenticated_owner_binding(identity)?;
        let client = self.connect_workspace_database(&database_key)?;
        authorize_active_client_with_owner_binding(&owner_binding, client, license)
    }

    pub(crate) fn establish_cached_local_owner_session(
        &self,
        identity: &DesktopIdentityState,
        client: postgres::Client,
        license: &ServerLicense,
        now_unix_ms: u64,
    ) -> Result<(ServerSessionEstablished, postgres::Client), &'static str> {
        self.establish_cached_owner_session(identity, client, license, now_unix_ms, true)
    }

    pub(crate) fn establish_cached_existing_owner_session(
        &self,
        identity: &DesktopIdentityState,
        client: postgres::Client,
        license: &ServerLicense,
        now_unix_ms: u64,
    ) -> Result<(ServerSessionEstablished, postgres::Client), &'static str> {
        self.establish_cached_owner_session(identity, client, license, now_unix_ms, false)
    }

    fn establish_cached_owner_session(
        &self,
        identity: &DesktopIdentityState,
        client: postgres::Client,
        license: &ServerLicense,
        now_unix_ms: u64,
        repair_principal: bool,
    ) -> Result<(ServerSessionEstablished, postgres::Client), &'static str> {
        let instance = self.current_instance()?;
        let client = verify_active_client(identity, client, license)?;
        let (person_id, device_id) = identity
            .with_authenticated_owner_initialization_material(|person, device| {
                (
                    person.person_id().as_str().to_owned(),
                    device.license().device_id().as_str().to_owned(),
                )
            })?
            .ok_or("server.owner_authentication_required")?;
        let mut cached = self
            .local_owner_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = cached.as_ref()
            && cached.instance_id == instance.id() && instance.is_current()
            && reusable_local_owner_session(cached, license, &person_id, &device_id, now_unix_ms)
        {
            return Ok((cached.session.clone(), client));
        }
        *cached = None;

        let membership = PostgresMembershipStore::new(client);
        let owner = membership
            .owner(&license.claims.workspace_id)
            .map_err(|_| "server.owner_unavailable")?;
        if owner.person_id != person_id || owner.device_id != device_id {
            return Err("server.owner_authentication_required");
        }
        if repair_principal {
            membership
                .ensure_owner_principal(&license.claims.workspace_id, now_unix_ms)
                .map_err(|_| "server.owner_principal_unavailable")?;
        }
        let client = membership
            .into_client()
            .map_err(|_| "server.owner_principal_unavailable")?;
        let sessions = PostgresSessionStore::new(client);
        let session = sessions
            .establish_owner_local(
                &license.claims.workspace_id,
                &person_id,
                &device_id,
                now_unix_ms,
            )
            .map_err(|_| "server.owner_session_unavailable")?;
        let client = sessions
            .into_client()
            .map_err(|_| "server.owner_session_unavailable")?;
        if !instance.is_current() {
            return Err("server.database_connection_failed");
        }
        *cached = Some(CachedLocalOwnerSession {
            license_signature: license.signature.clone(),
            instance_id: instance.id(),
            session: session.clone(),
            last_interaction_recorded_at_unix_ms: None,
        });
        Ok((session, client))
    }

    pub(crate) fn invalidate_local_owner_session(&self, session_id: &str) {
        let mut cached = self
            .local_owner_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cached
            .as_ref()
            .is_some_and(|cached| cached.session.session_id == session_id)
        {
            *cached = None;
        }
    }

    pub(crate) fn should_record_local_owner_interaction(
        &self,
        session_id: &str,
        occurred_at_unix_ms: u64,
        force: bool,
    ) -> bool {
        let mut cached = self
            .local_owner_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(cached) = cached
            .as_mut()
            .filter(|cached| cached.session.session_id == session_id)
        else {
            return true;
        };
        if !local_owner_interaction_record_is_due(
            cached.last_interaction_recorded_at_unix_ms,
            occurred_at_unix_ms,
            force,
        ) {
            return false;
        }
        cached.last_interaction_recorded_at_unix_ms = Some(occurred_at_unix_ms);
        true
    }

    pub(crate) fn connect_primary_server_database_with_license(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
    ) -> Result<postgres::Client, &'static str> {
        let database_key = self.primary_server_database_key()?;
        let owner_binding = authenticated_owner_binding(identity)?;

        self.connect_primary_server_database_with_captured_owner_binding(
            &database_key,
            &owner_binding,
            license,
        )
    }

    pub(crate) fn connect_primary_server_database_for_authorization_scope(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        license: &ServerLicense,
    ) -> Result<postgres::Client, &'static str> {
        let database_key = self.primary_server_database_key()?;
        let binding = crate::server_runtime_binding::OwnedServerOwnerBinding::from_interconnect_scope(scope);
        self.connect_primary_server_database_with_captured_owner_binding(&database_key, &binding, license)
    }

    /// The personal file owner never uses the descriptor-selected server DB.
    /// Capture authentication before calling; the activation guard only protects
    /// this exact profile/database selection, not a global identity IO lock.
    pub(crate) fn connect_local_file_owner_clients_for_scope(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<(postgres::Client, postgres::Client), &'static str> {
        self.connect_bound_local_file_owner_clients_for_scope(scope).map(|(intent, effect, _)| (intent, effect))
    }

    pub(crate) fn connect_bound_local_file_owner_clients_for_scope(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<(postgres::Client, postgres::Client, WorkspaceStorageGeneration), &'static str> {
        let _activation = self.workspace_activation.lock().map_err(|_| "postgres.runtime_state_unavailable")?;
        let key = scope.profile.workspace_database_key();
        if self.active_workspace_database_key()?.as_deref() != Some(key) {
            return Err("remote.request_context_changed");
        }
        let key = WorkspaceDatabaseKey::new(key.to_owned()).map_err(|_| "postgres.workspace_database_key_invalid")?;
        let generation = self.current_workspace_storage()?;
        let (mut clients, instance) = self.connect_workspace_database_batch_bound_if_running(&key, 2)?;
        if instance.id() != generation.instance_id() || !generation.is_current() {
            return Err("postgres.runtime_unavailable");
        }
        let effect = clients.pop().ok_or("postgres.runtime_state_unavailable")?;
        let intent = clients.pop().ok_or("postgres.runtime_state_unavailable")?;
        Ok((intent, effect, generation))
    }

    pub(crate) fn connect_xingshi_migration_clients_for_scope(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<(postgres::Client, postgres::Client), &'static str> {
        self.connect_local_file_owner_clients_for_scope(scope)
    }

    /// Conversation authority is in the captured personal database, independent
    /// of Server enablement, descriptor selection, or a Server owner session.
    pub(crate) fn connect_local_conversation_owner_for_scope(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<postgres::Client, &'static str> {
        let _activation = self.workspace_activation.lock()
            .map_err(|_| "postgres.runtime_state_unavailable")?;
        let key = scope.profile.workspace_database_key();
        if self.active_workspace_database_key()?.as_deref() != Some(key) {
            return Err("remote.request_context_changed");
        }
        let key = WorkspaceDatabaseKey::new(key.to_owned())
            .map_err(|_| "postgres.workspace_database_key_invalid")?;
        self.connect_workspace_database_batch_if_running(&key, 1)?
            .pop().ok_or("postgres.runtime_state_unavailable")
    }

    fn connect_primary_server_database_with_captured_owner_binding(
        &self,
        database_key: &WorkspaceDatabaseKey,
        owner_binding: &crate::server_runtime_binding::OwnedServerOwnerBinding,
        license: &ServerLicense,
    ) -> Result<postgres::Client, &'static str> {

        // Never run migrations merely because a protected descriptor names a
        // database. The pre-migration read proves that the selected database is
        // the one identified by the signed server license.
        let preflight = self.connect_workspace_database(database_key)?;
        let preflight =
            verify_active_client_with_owner_binding(owner_binding, preflight, license)?;

        match self.ensure_primary_server_migrations(database_key)? {
            PrimaryServerMigrationOutcome::Unchanged => Ok(preflight),
            PrimaryServerMigrationOutcome::Applied => {
                drop(preflight);
                let migrated = self.connect_workspace_database(database_key)?;
                verify_active_client_with_owner_binding(owner_binding, migrated, license)
            }
        }
    }

    fn primary_server_database_key(&self) -> Result<WorkspaceDatabaseKey, &'static str> {
        let descriptor_path = self
            .primary_server_root()
            .join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        let active = ServerRuntimeCredentialService::new(&self.protected_secrets())
            .load_active(&descriptor_path)
            .map_err(|_| "server.runtime_credential_unavailable")?;
        let database_key = WorkspaceDatabaseKey::new(
            active
                .descriptor()
                .workspace_database_key()
                .as_str()
                .to_owned(),
        )
        .map_err(|_| "server.workspace_database_key_invalid")?;
        Ok(database_key)
    }

    pub(crate) fn primary_server_public_license(&self) -> Result<ServerLicense, &'static str> {
        let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(
            &self.primary_server_root(),
            ipc::unix_time_ms()?.max(1),
        )?;
        match inspection.condition {
            DesktopServerRootCondition::Ready => inspection
                .public_material
                .map(|material| material.license)
                .ok_or("server.runtime_material_invalid"),
            DesktopServerRootCondition::Missing | DesktopServerRootCondition::Incomplete => {
                Err("server.runtime_material_unavailable")
            }
            DesktopServerRootCondition::Invalid => Err("server.runtime_material_invalid"),
        }
    }

    fn connect_workspace_database(
        &self,
        database_key: &WorkspaceDatabaseKey,
    ) -> Result<postgres::Client, &'static str> {
        self.connect_workspace_database_bound(database_key).map(|(client, _)| client)
    }

    fn connect_workspace_database_bound(
        &self,
        database_key: &WorkspaceDatabaseKey,
    ) -> Result<(postgres::Client, PostgresInstanceGeneration), &'static str> {
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if manager_slot.is_none() {
            *manager_slot = Some(self.build_manager()?);
        }
        let manager = manager_slot
            .as_mut()
            .ok_or("postgres.runtime_state_unavailable")?;
        if manager
            .owned_process_is_running()
            .map_err(|_| "postgres.runtime_start_failed")?
            && let Ok(client) = manager
                .database_catalog()
                .and_then(|catalog| catalog.connect(&DatabaseTarget::workspace(database_key)))
        {
            return manager.instance_generation().map(|instance| (client, instance))
                .ok_or("postgres.runtime_unavailable");
        }
        manager
            .start()
            .map_err(|_| "postgres.runtime_start_failed")?;
        let client = manager
            .database_catalog()
            .and_then(|catalog| catalog.connect(&DatabaseTarget::workspace(database_key)))
            .map_err(|_| "server.database_connection_failed")?;
        let instance = manager.instance_generation().ok_or("postgres.runtime_unavailable")?;
        Ok((client, instance))
    }

    fn connect_workspace_database_batch_if_running(
        &self,
        database_key: &WorkspaceDatabaseKey,
        count: usize,
    ) -> Result<Vec<postgres::Client>, &'static str> {
        self.connect_workspace_database_batch_bound_if_running(database_key, count)
            .map(|(clients, _)| clients)
    }

    fn connect_workspace_database_batch_bound_if_running(
        &self,
        database_key: &WorkspaceDatabaseKey,
        count: usize,
    ) -> Result<(Vec<postgres::Client>, PostgresInstanceGeneration), &'static str> {
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let manager = manager_slot
            .as_mut()
            .ok_or("postgres.runtime_state_unavailable")?;
        if !manager
            .owned_process_is_running()
            .map_err(|_| "postgres.runtime_start_failed")?
        {
            return Err("server.database_connection_failed");
        }
        let catalog = manager
            .database_catalog()
            .map_err(|_| "server.database_connection_failed")?;
        let target = DatabaseTarget::workspace(database_key);
        let mut clients = Vec::with_capacity(count);
        for _ in 0..count {
            clients.push(
                catalog
                    .connect(&target)
                    .map_err(|_| "server.database_connection_failed")?,
            );
        }
        let instance = manager.instance_generation().ok_or("postgres.runtime_unavailable")?;
        Ok((clients, instance))
    }

    #[cfg(test)]
    fn connect_primary_server_database_for_migration_test(
        &self,
        database_key: &WorkspaceDatabaseKey,
    ) -> Result<postgres::Client, &'static str> {
        let _ = self.ensure_primary_server_migrations(database_key)?;
        self.connect_workspace_database(database_key)
    }

    /// Opens the primary server database only when this process already owns a running
    /// PostgreSQL instance. It never builds or starts the runtime and never applies migrations.
    pub fn try_connect_primary_server_database_if_running(
        &self,
        identity: &DesktopIdentityState,
    ) -> Result<Option<postgres::Client>, &'static str> {
        let license = self.primary_server_public_license()?;
        self.try_connect_primary_server_database_if_running_with_license(identity, &license)
    }

    pub(crate) fn try_connect_primary_server_database_if_running_with_license(
        &self,
        identity: &DesktopIdentityState,
        license: &ServerLicense,
    ) -> Result<Option<postgres::Client>, &'static str> {
        let database_key = self.primary_server_database_key()?;
        let owner_binding = authenticated_owner_binding(identity)?;
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(manager) = manager_slot.as_mut() else {
            return Ok(None);
        };
        if !manager
            .owned_process_is_running()
            .map_err(|_| "postgres.runtime_unavailable")?
        {
            return Ok(None);
        }
        let catalog = match manager.database_catalog() {
            Ok(catalog) => catalog,
            Err(error) if error.kind() == PostgresRuntimeErrorKind::DatabaseProcessNotRunning => {
                return Ok(None);
            }
            Err(_) => return Err("postgres.runtime_unavailable"),
        };
        let client = catalog
            .connect(&DatabaseTarget::workspace(&database_key))
            .map_err(|_| "server.database_connection_failed")?;
        drop(manager_slot);
        verify_active_client_with_owner_binding(&owner_binding, client, license).map(Some)
    }

    /// Applies server schema upgrades once per process and database key. The mutex is the
    /// single-flight boundary: concurrent listener/snapshot startup cannot race migrations.
    fn ensure_primary_server_migrations(
        &self,
        database_key: &WorkspaceDatabaseKey,
    ) -> Result<PrimaryServerMigrationOutcome, &'static str> {
        let migration_set = server_migration_set().map_err(|_| "server.migration_invalid")?;
        let target_version = migration_set
            .migrations()
            .last()
            .map_or(0, yichen_postgres_runtime::MigrationDefinition::version);
        if target_version == 0 {
            return Err("server.migration_invalid");
        }
        let mut stamp = self
            .primary_server_migration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if manager_slot.is_none() {
            *manager_slot = Some(self.build_manager()?);
        }
        let manager = manager_slot
            .as_mut()
            .ok_or("postgres.runtime_state_unavailable")?;
        if !manager
            .owned_process_is_running()
            .map_err(|_| "postgres.runtime_start_failed")?
        {
            manager
                .start()
                .map_err(|_| "postgres.runtime_start_failed")?;
        }
        let instance = manager.instance_generation().ok_or("postgres.runtime_unavailable")?;
        if primary_server_migration_is_current(stamp.as_ref(), database_key.as_str(), target_version)
            && stamp.as_ref().is_some_and(|stamp| stamp.instance_id == instance.id())
        {
            return Ok(PrimaryServerMigrationOutcome::Unchanged);
        }
        let catalog = manager
            .database_catalog()
            .map_err(|_| "postgres.runtime_unavailable")?;
        let target = DatabaseTarget::workspace(database_key);
        let status = catalog
            .migration_status(&target, &migration_set)
            .map_err(map_primary_server_migration_status_error)?;
        let outcome = if status.needs_migration() {
            let backup_service = PostgresBackupService::new(
                &catalog,
                &self.data_root.directory(DataDirectory::Backups),
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|_| "server.migration_backup_unavailable")?;
            let backup = backup_service
                .create_backup(
                    &target,
                    yichen_postgres_runtime::BackupKind::MigrationPreflight,
                )
                .map_err(|_| "server.migration_backup_failed")?;
            backup_service
                .validate_restore(&backup)
                .map_err(|_| "server.migration_backup_invalid")?;
            catalog
                .apply_migrations(&target, &migration_set)
                .map_err(|_| "server.migration_failed")?;
            PrimaryServerMigrationOutcome::Applied
        } else {
            PrimaryServerMigrationOutcome::Unchanged
        };
        *stamp = Some(PrimaryServerMigrationStamp {
            workspace_database_key: database_key.as_str().to_owned(),
            target_version,
            instance_id: instance.id(),
        });
        Ok(outcome)
    }

    #[must_use]
    pub fn primary_server_root(&self) -> PathBuf {
        self.data_root
            .directory(DataDirectory::Servers)
            .join("primary")
    }

    pub(crate) fn planning_for_workspace(
        &self,
        database_key: &str,
    ) -> Result<Arc<PostgresPlanningService>, &'static str> {
        fn unavailable(stage: &'static str) -> &'static str {
            eprintln!("YICHEN-PLANNING-SERVICE-UNAVAILABLE stage={stage}");
            "planning.storage_unavailable"
        }
        let _activation = self
            .workspace_activation
            .lock()
            .map_err(|_| unavailable("activation_lock"))?;
        let active = self
            .active_workspace_key
            .lock()
            .map_err(|_| unavailable("active_workspace_lock"))?;
        match active.as_deref() {
            None => return Err(unavailable("no_active_workspace")),
            Some(active) if active != database_key => {
                return Err("remote.request_context_changed");
            }
            Some(_) => {}
        }
        // Capture ownership under activation, then perform database work on this exact Arc.
        self.planning
            .lock()
            .map_err(|_| unavailable("service_lock"))?
            .clone()
            .ok_or_else(|| unavailable("service_missing"))
    }

    pub(crate) fn transfers_for_workspace(
        &self,
        database_key: &str,
    ) -> Result<Arc<PostgresTransferStore>, &'static str> {
        self.transfer_storage_for_workspace(database_key).map(|(journal, _)| journal)
    }

    pub(crate) fn transfer_storage_for_workspace(
        &self,
        database_key: &str,
    ) -> Result<(Arc<PostgresTransferStore>, WorkspaceStorageGeneration), &'static str> {
        let _activation = self.workspace_activation.lock()
            .map_err(|_| "transfer.storage_unavailable")?;
        let active = self.active_workspace_key.lock()
            .map_err(|_| "transfer.storage_unavailable")?;
        match active.as_deref() {
            None => return Err("transfer.storage_unavailable"),
            Some(active) if active != database_key => return Err("remote.request_context_changed"),
            Some(_) => {}
        }
        // This is the existing host ledger, captured once under activation.
        // No current-login fallback or second canonical store is constructed.
        let generation = self.current_workspace_storage()?;
        let journal = self.transfers.lock().map_err(|_| "transfer.storage_unavailable")?
            .clone().ok_or("transfer.storage_unavailable")?;
        Ok((journal, generation))
    }

    fn current_workspace_storage(&self) -> Result<WorkspaceStorageGeneration, &'static str> {
        self.workspace_storage_generation.lock().map_err(|_| "transfer.storage_unavailable")?
            .as_ref().filter(|binding| binding.is_current()).cloned()
            .ok_or("transfer.storage_unavailable")
    }

    pub(crate) fn current_instance(&self) -> Result<PostgresInstanceGeneration, &'static str> {
        let mut slot = self.manager.lock().map_err(|_| "postgres.runtime_unavailable")?;
        let manager = slot.as_mut().ok_or("postgres.runtime_unavailable")?;
        if !manager.owned_process_is_running().map_err(|_| "postgres.runtime_unavailable")? {
            return Err("postgres.runtime_unavailable");
        }
        manager.instance_generation().ok_or("postgres.runtime_unavailable")
    }

    #[cfg(test)]
    pub(crate) fn restart_process_without_workspace_rebind_for_test(&self) {
        let mut slot = self.manager.lock().unwrap();
        let manager = slot.as_mut().expect("fixture owns a database manager");
        manager.stop(StopReason::DependencyUnavailable).expect("stop owned fixture database");
        manager.start().expect("restart the same cluster before workspace rebind");
    }

    pub fn jobs(&self) -> Result<Arc<PostgresJobQueue>, &'static str> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("job.not_initialized")
    }

    pub(crate) fn jobs_observation(&self) -> Result<Arc<PostgresJobQueue>, &'static str> {
        self.jobs
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "system_job_status.jobs_busy",
                TryLockError::Poisoned(_) => "job.storage_unavailable",
            })?
            .clone()
            .ok_or("job.not_initialized")
    }

    pub fn xingshi_resources(&self) -> Result<Arc<PostgresXingshiResourceStore>, &'static str> {
        self.xingshi_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.resource_not_initialized")
    }

    pub fn xingshi_knowledge(&self) -> Result<Arc<PostgresXingshiKnowledgeStore>, &'static str> {
        self.xingshi_knowledge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.knowledge_not_initialized")
    }

    pub fn xingshi_formal(&self) -> Result<Arc<PostgresXingshiFormalStore>, &'static str> {
        let current = self.xingshi_formal_if_initialized()?;
        match current.client_health() {
            PostgresXingshiFormalClientHealth::Ready | PostgresXingshiFormalClientHealth::Busy => Ok(current),
            PostgresXingshiFormalClientHealth::PoisonRecovered => {
                self.mark_xingshi_formal_quarantined("xingshi.formal.storage_client_lock_poisoned");
                Err("xingshi.formal_quarantined")
            }
            PostgresXingshiFormalClientHealth::Closed => {
                self.mark_xingshi_formal_quarantined("xingshi.formal.storage_connection_closed");
                Err("xingshi.formal_quarantined")
            }
        }
    }

    /// Observe the installed owner without activating storage or changing quarantine.
    pub(crate) fn xingshi_formal_if_initialized(
        &self,
    ) -> Result<Arc<PostgresXingshiFormalStore>, &'static str> {
        if self.xingshi_formal_quarantine_reason().is_some() {
            return Err("xingshi.formal_quarantined");
        }
        self.xingshi_formal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    #[must_use]
    pub(crate) fn xingshi_formal_quarantine_reason(&self) -> Option<&'static str> {
        *self
            .xingshi_formal_quarantine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn quarantine_active_xingshi_formal(
        &self,
        expected_workspace_id: &str,
        diagnostic_code: &'static str,
    ) -> Result<(), &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let active_workspace = self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if active_workspace.as_deref() != Some(expected_workspace_id) {
            return Err("xingshi.formal_workspace_mismatch");
        }
        self.mark_xingshi_formal_quarantined(diagnostic_code);
        Ok(())
    }

    fn mark_xingshi_formal_quarantined(&self, diagnostic_code: &'static str) {
        preserve_first_quarantine_reason(&self.xingshi_formal_quarantine, diagnostic_code);
    }

    /// Replaces only the owner-local formal-memory client. Recovery callers
    /// must stop the formal supervisor first; the workspace activation gate
    /// prevents a concurrent account switch from receiving this connection.
    pub(crate) fn replace_active_xingshi_formal_connection(
        &self,
        expected_workspace_id: &str,
    ) -> Result<Arc<PostgresXingshiFormalStore>, &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let active_workspace = self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if active_workspace.as_deref() != Some(expected_workspace_id) {
            return Err("xingshi.formal_workspace_mismatch");
        }
        let workspace_key = WorkspaceDatabaseKey::new(expected_workspace_id.to_owned())
            .map_err(|_| "xingshi.formal_workspace_mismatch")?;
        let client = self
            .connect_workspace_database(&workspace_key)
            .map_err(|_| "xingshi.formal_database_connection_failed")?;
        let replacement = Arc::new(PostgresXingshiFormalStore::new(client));
        *self
            .xingshi_formal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&replacement));
        Ok(replacement)
    }

    /// Releases quarantine only after the recovery owner has verified the
    /// returned replacement with its required read/write/readback probes.
    pub(crate) fn confirm_active_xingshi_formal_connection(
        &self,
        expected_workspace_id: &str,
    ) -> Result<(), &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let active_workspace = self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if active_workspace.as_deref() != Some(expected_workspace_id) {
            return Err("xingshi.formal_workspace_mismatch");
        }
        let store = self
            .xingshi_formal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")?;
        match store.client_health() {
            PostgresXingshiFormalClientHealth::Ready => {}
            PostgresXingshiFormalClientHealth::Busy => return Err("xingshi.formal.storage_busy"),
            _ => return Err("xingshi.formal_replacement_unhealthy"),
        }
        *self
            .xingshi_formal_quarantine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        Ok(())
    }

    pub fn xingshi_cognition_query(
        &self,
    ) -> Result<Arc<PostgresCognitionQueryService>, &'static str> {
        self.xingshi_cognition_query
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    pub fn xingshi_business_sources(
        &self,
    ) -> Result<Arc<PostgresHostBusinessBundleService>, &'static str> {
        self.xingshi_business_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    pub fn xingshi_semantic_search(
        &self,
    ) -> Result<Arc<PostgresFormalSemanticSearch>, &'static str> {
        self.xingshi_semantic_search
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    pub fn xingshi_schedule_probe(&self) -> Result<Arc<PostgresFormalScheduleProbe>, &'static str> {
        self.xingshi_schedule_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    pub fn xingshi_formal_backup(&self) -> Result<Arc<XingshiJsonlBackupService>, &'static str> {
        self.xingshi_formal_backup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")
    }

    pub fn governance(&self) -> Result<Arc<PostgresGovernanceStore>, &'static str> {
        self.governance
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("beichen.governance_not_initialized")
    }

    pub(crate) fn active_workspace_database_key(&self) -> Result<Option<String>, &'static str> {
        Ok(self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone())
    }

    pub(crate) fn with_active_xingshi_formal_backup<T>(
        &self,
        expected_workspace_id: &str,
        operation: impl FnOnce(&XingshiJsonlBackupService) -> T,
    ) -> Result<T, &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let active_workspace = self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if active_workspace.as_deref() != Some(expected_workspace_id) {
            return Err("xingshi.recovery.workspace_mismatch");
        }
        let service = self
            .xingshi_formal_backup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("xingshi.formal_not_initialized")?;
        Ok(operation(service.as_ref()))
    }

    pub fn resources(&self) -> Result<Arc<PostgresResourceIdentityStore>, &'static str> {
        self.current_workspace_storage().map_err(|_| "resource.not_initialized")?;
        self.resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("resource.not_initialized")
    }

    pub(crate) fn resources_observation(&self) -> Result<Arc<PostgresResourceIdentityStore>, &'static str> {
        self.resources
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "resource.task_observation.busy",
                TryLockError::Poisoned(_) => "resource.task_observation.not_ready",
            })?
            .clone()
            .ok_or("resource.task_observation.not_ready")
    }

    pub fn external_collections(
        &self,
    ) -> Result<Arc<PostgresExternalCollectionStore>, &'static str> {
        self.external_collections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("external_collection.not_initialized")
    }

    /// Returns whether the managed PostgreSQL process is currently healthy.
    ///
    /// This is intentionally cheap: the activation gate calls it on every
    /// reusable store path so a dead/stopped database cannot silently leave
    /// stale clients behind.
    pub fn is_healthy(&self) -> bool {
        let mut manager_guard = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(manager) = manager_guard.as_mut() else {
            return false;
        };
        matches!(manager.health(), Ok(PostgresHealth::Healthy))
    }

    /// Observe the published health and owned child without probing or starting
    /// PostgreSQL. A passive supervisor must yield to activation/maintenance.
    pub(crate) fn runtime_readiness_observation(&self) -> Result<bool, &'static str> {
        let mut manager = self.manager.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "postgres.runtime_observation_busy",
            TryLockError::Poisoned(_) => "postgres.runtime_unavailable",
        })?;
        let Some(manager) = manager.as_mut() else {
            return Ok(false);
        };
        if manager.snapshot().health != ProcessHealth::Healthy {
            return Ok(false);
        }
        manager
            .owned_process_is_running()
            .map_err(|_| "postgres.runtime_unavailable")
    }

    /// Periodic maintenance for the managed PostgreSQL process.
    ///
    /// Beichen and the LLM workbench already run 500 ms maintenance loops;
    /// PostgreSQL previously had no production caller for
    /// ``PostgresProcessManager::maintain``, so an unexpected database exit
    /// left the workspace permanently unavailable. When the manager reports a
    /// restart, all cached clients are dropped so the next activation builds
    /// fresh connections.
    pub fn maintain(&self) -> Result<bool, &'static str> {
        let _activation = self.workspace_activation.lock()
            .map_err(|_| "postgres.runtime_state_unavailable")?;
        let mut manager_guard = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(manager) = manager_guard.as_mut() else {
            return Ok(false);
        };
        let outcome = manager
            .maintain()
            .map_err(|_| "postgres.maintenance_failed")?;
        drop(manager_guard);
        let retired = self.workspace_storage_generation.lock()
            .map_err(|_| "postgres.runtime_state_unavailable")?
            .as_ref().is_some_and(|binding| !binding.is_current());
        if retired {
            self.reset_workspace_services_inner()?;
        }
        Ok(retired || matches!(outcome, PostgresMaintenanceOutcome::Restarted { .. }))
    }

    pub fn mod_store(&self) -> Result<Arc<PostgresModStore>, &'static str> {
        self.mod_store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or("mod_store.not_initialized")
    }

    pub(crate) fn mod_store_for_workspace(
        &self,
        expected_database_key: &str,
    ) -> Result<Arc<PostgresModStore>, &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .map_err(|_| "mod_store.component_runtime_unavailable")?;
        let active = self
            .active_workspace_key
            .lock()
            .map_err(|_| "mod_store.component_runtime_unavailable")?;
        match active.as_deref() {
            None => return Err("mod_store.not_initialized"),
            Some(active) if active != expected_database_key => {
                return Err("remote.request_context_changed");
            }
            Some(_) => {}
        }
        // The expected key comes from the target host's captured native profile.
        // Clone its original store under the same lock as workspace replacement.
        self.mod_store
            .lock()
            .map_err(|_| "mod_store.component_runtime_unavailable")?
            .clone()
            .ok_or("mod_store.not_initialized")
    }

    pub fn deactivate_workspace(&self) -> Result<(), &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.reset_workspace_services_inner()
    }

    pub(crate) fn reset_workspace_services(&self) -> Result<(), &'static str> {
        let _activation = self
            .workspace_activation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.reset_workspace_services_inner()
    }

    fn reset_workspace_services_inner(&self) -> Result<(), &'static str> {
        if let Some(generation) = self.workspace_storage_generation.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()).take()
        {
            generation.retire();
        }
        *self.local_owner_session.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .active_workspace_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .planning
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .transfers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .external_collections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_knowledge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_formal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_formal_quarantine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_cognition_query
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_business_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_semantic_search
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_schedule_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .xingshi_formal_backup
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .governance
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .mod_store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        Ok(())
    }

    pub fn shutdown(&self) {
        let _ = self.deactivate_workspace();
        let mut manager_slot = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut manager) = manager_slot.take() {
            let _ = manager.stop(StopReason::ApplicationShutdown);
        }
    }

    fn build_manager(&self) -> Result<PostgresProcessManager, &'static str> {
        #[cfg(test)]
        let runtime_root = self
            .runtime_root_override
            .clone()
            .unwrap_or_else(|| runtime_root(&self.data_root));
        #[cfg(not(test))]
        let runtime_root = runtime_root(&self.data_root);
        let cluster_root = self
            .data_root
            .directory(DataDirectory::Postgres)
            .join("cluster");
        let initializer = PostgresClusterInitializer::new(&runtime_root, &cluster_root)
            .map_err(|_| "postgres.runtime_path_invalid")?;
        let credential = self.load_or_create_credential(initializer.inspect())?;
        initializer
            .initialize(&credential)
            .map_err(|_| "postgres.cluster_initialization_failed")?;
        PostgresProcessManager::new(runtime_root, cluster_root, credential)
            .map_err(|_| "postgres.runtime_state_unavailable")
    }

    fn load_or_create_credential(
        &self,
        cluster_state: ClusterState,
    ) -> Result<BootstrapCredential, &'static str> {
        #[cfg(test)]
        if let Some(secret) = self.bootstrap_credential_override.as_ref() {
            return BootstrapCredential::from_secret(secret.clone())
                .map_err(|_| "postgres.credential_invalid");
        }
        let reference = ProtectedSecretRef::new(POSTGRES_SECRET_REF)
            .map_err(|_| "postgres.credential_reference_invalid")?;
        match self.protected_secrets().load(&reference) {
            Ok(secret) => credential_from_secret(secret),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => {
                if cluster_state == ClusterState::Ready {
                    return Err("postgres.credential_missing");
                }
                let credential = BootstrapCredential::generate()
                    .map_err(|_| "postgres.credential_generation_failed")?;
                let secret =
                    SecretBytes::from_bytes(credential.expose_secret().as_bytes().to_vec())
                        .map_err(|_| "postgres.credential_generation_failed")?;
                self.protected_secrets()
                    .store_new(&reference, &secret)
                    .map_err(|_| "postgres.credential_store_failed")?;
                Ok(credential)
            }
            Err(_) => Err("postgres.credential_store_unavailable"),
        }
    }
}

struct DesktopProtectedSecrets<'a>(&'a dyn ProtectedSecretStore);

impl ProtectedSecretStore for DesktopProtectedSecrets<'_> {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), yichen_identity::ProtectedSecretStoreError> {
        self.0.store_new(reference, secret)
    }

    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, yichen_identity::ProtectedSecretStoreError> {
        self.0.load(reference)
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), yichen_identity::ProtectedSecretStoreError> {
        self.0.delete(reference)
    }
}

fn preserve_first_quarantine_reason(
    quarantine: &Mutex<Option<&'static str>>,
    diagnostic_code: &'static str,
) {
    let mut quarantine = quarantine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if quarantine.is_none() {
        *quarantine = Some(diagnostic_code);
    }
}

const fn map_server_initialization_error(kind: ServerInitializationErrorKind) -> &'static str {
    match kind {
        ServerInitializationErrorKind::InvalidInput => "server.initialization_request_invalid",
        ServerInitializationErrorKind::TargetExists => "server.initialization_target_exists",
        ServerInitializationErrorKind::OwnerInvalid => "server.initialization_owner_invalid",
        ServerInitializationErrorKind::RuntimeCredentialFailed => {
            "server.initialization_runtime_credential_failed"
        }
        ServerInitializationErrorKind::CryptoFailed => "server.initialization_crypto_failed",
        ServerInitializationErrorKind::LicenseInvalid => "server.initialization_license_invalid",
        ServerInitializationErrorKind::DatabaseFailed => "server.initialization_database_failed",
        ServerInitializationErrorKind::IoFailed => "server.initialization_io_failed",
    }
}

fn reusable_local_owner_session(
    cached: &CachedLocalOwnerSession,
    license: &ServerLicense,
    person_id: &str,
    device_id: &str,
    now_unix_ms: u64,
) -> bool {
    let session = &cached.session;
    now_unix_ms > 0
        && cached.license_signature == license.signature
        && session.validate().is_ok()
        && session.server_id == license.claims.server_id
        && session.workspace_id == license.claims.workspace_id
        && session.person_id == person_id
        && session.device_id == device_id
        && now_unix_ms.saturating_add(LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS)
            < session.idle_expires_at_unix_ms
        && now_unix_ms < session.expires_at_unix_ms
}

fn local_owner_interaction_record_is_due(
    last_recorded_at_unix_ms: Option<u64>,
    occurred_at_unix_ms: u64,
    force: bool,
) -> bool {
    force
        || !last_recorded_at_unix_ms.is_some_and(|recorded_at| {
            occurred_at_unix_ms >= recorded_at
                && occurred_at_unix_ms - recorded_at < LOCAL_OWNER_INTERACTION_RECORD_INTERVAL_MS
        })
}

fn primary_server_migration_is_current(
    stamp: Option<&PrimaryServerMigrationStamp>,
    workspace_database_key: &str,
    target_version: u32,
) -> bool {
    stamp.is_some_and(|stamp| {
        stamp.workspace_database_key == workspace_database_key
            && stamp.target_version == target_version
    })
}

fn map_primary_server_migration_status_error(
    error: yichen_postgres_runtime::PostgresRuntimeError,
) -> &'static str {
    match error.kind() {
        PostgresRuntimeErrorKind::MigrationHistoryMismatch => "server.migration_history_mismatch",
        PostgresRuntimeErrorKind::MigrationDatabaseAhead => "server.migration_database_ahead",
        _ => "server.migration_status_unavailable",
    }
}

fn workspace_migration_sets() -> Result<Vec<WorkspaceMigrationSet>, &'static str> {
    Ok(vec![
        WorkspaceMigrationSet {
            failure_code: "planning.migration_failed",
            set: planning_migration_set().map_err(|_| "planning.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "journal.migration_failed",
            set: journal_migration_set().map_err(|_| "journal.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "job.migration_failed",
            set: job_migration_set().map_err(|_| "job.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "transfer.migration_failed",
            set: transfer_migration_set().map_err(|_| "transfer.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "local_files.migration_failed",
            set: local_files_migration_set().map_err(|_| "local_files.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "resource.migration_failed",
            set: resource_migration_set().map_err(|_| "resource.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "resource.external_collection_migration_failed",
            set: external_collection_migration_set()
                .map_err(|_| "resource.external_collection_migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "xingshi.resource_migration_failed",
            set: xingshi_resource_migration_set()
                .map_err(|_| "xingshi.resource_migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "xingshi.knowledge_migration_failed",
            set: xingshi_knowledge_migration_set()
                .map_err(|_| "xingshi.knowledge_migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "xingshi.formal_migration_failed",
            set: xingshi_formal_migration_set().map_err(|_| "xingshi.formal_migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "xingshi.migration.schema_failed",
            set: yichen_xingshi_runtime::xingshi_migration_migration_set()?,
        },
        WorkspaceMigrationSet {
            failure_code: "xingshi.repair.schema_failed",
            set: yichen_xingshi_runtime::formal_memory_repair_migration_set()?,
        },
        WorkspaceMigrationSet {
            failure_code: "beichen.governance_migration_failed",
            set: beichen_governance_migration_set()
                .map_err(|_| "beichen.governance_migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "mod_store.migration_failed",
            set: mod_store_migration_set().map_err(|_| "mod_store.migration_invalid")?,
        },
        WorkspaceMigrationSet {
            failure_code: "server.migration_failed",
            set: server_migration_set().map_err(|_| "server.migration_invalid")?,
        },
    ])
}

fn credential_from_secret(secret: SecretBytes) -> Result<BootstrapCredential, &'static str> {
    let value =
        String::from_utf8(secret.expose().to_vec()).map_err(|_| "postgres.credential_invalid")?;
    BootstrapCredential::from_secret(value).map_err(|_| "postgres.credential_invalid")
}

fn runtime_root(data_root: &DataRootLayout) -> PathBuf {
    std::env::var_os("YICHEN_POSTGRES_RUNTIME_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_root.program_root().join("runtime").join("postgresql"))
}

fn current_time_ms() -> Result<u64, &'static str> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system.clock_invalid")?;
    u64::try_from(elapsed.as_millis()).map_err(|_| "system.clock_invalid")
}

#[cfg(test)]
#[path = "postgres_mod_store_scope_tests.rs"]
mod mod_store_scope_tests;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        CachedLocalOwnerSession, DesktopPostgresState, LOCAL_OWNER_INTERACTION_RECORD_INTERVAL_MS,
        LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS, POSTGRES_SECRET_REF, PrimaryServerMigrationStamp,
        SERVER_LISTENER_ADDITIONAL_CLIENT_COUNT, SERVER_LISTENER_DATABASE_CLIENT_COUNT,
        local_owner_interaction_record_is_due, map_server_initialization_error,
        preserve_first_quarantine_reason, primary_server_migration_is_current,
        reusable_local_owner_session, workspace_migration_sets,
    };
    use yichen_contracts::{
        SERVER_LICENSE_SCHEMA_VERSION, ServerLicense, ServerLicenseClaims,
        ServerSessionEstablished, ServerSessionState,
    };
    use yichen_identity::{
        ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
        ServerRuntimeCredentialService, ServerWorkspaceDatabaseKey, ServerWorkspaceId,
    };
    use yichen_postgres_runtime::{DatabaseTarget, MigrationSet, WorkspaceDatabaseKey};
    use yichen_runtime::{DataRootLayout, StopReason};
    use yichen_server::{
        SERVER_RUNTIME_DESCRIPTOR_FILE, ServerInitializationErrorKind, server_migration_set,
    };

    static REAL_UPGRADE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn formal_quarantine_retains_the_first_failure_category() {
        let quarantine = std::sync::Mutex::new(None);
        preserve_first_quarantine_reason(&quarantine, "xingshi.formal.storage_connection_closed");
        preserve_first_quarantine_reason(&quarantine, "xingshi.formal.storage_transport_failed");

        assert_eq!(
            *quarantine.lock().expect("quarantine"),
            Some("xingshi.formal.storage_connection_closed")
        );
    }

    #[test]
    fn prepared_listener_keeps_one_verified_and_nine_additional_clients() {
        assert_eq!(SERVER_LISTENER_DATABASE_CLIENT_COUNT, 11);
        assert_eq!(SERVER_LISTENER_ADDITIONAL_CLIENT_COUNT, 10);
        assert_eq!(
            1 + SERVER_LISTENER_ADDITIONAL_CLIENT_COUNT,
            SERVER_LISTENER_DATABASE_CLIENT_COUNT
        );
    }

    #[test]
    fn resource_task_observation_accessor_is_try_only_and_never_activates_storage() {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors().nth(3).expect("workspace root");
        let root = workspace.join(".validation/resource-task-observation-20261009")
            .join(format!("accessor-{}-{}", std::process::id(), REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join("program")).expect("isolated program directory");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"isolated test executable").expect("fixture executable");
        let state = DesktopPostgresState::new(DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("isolated data root"));
        let activation = state.workspace_activation.lock().expect("held activation");
        let resource = state.resources.lock().expect("held original resource mutex");
        assert_eq!(state.resources_observation().err(), Some("resource.task_observation.busy"));
        drop(resource);
        assert_eq!(state.resources_observation().err(), Some("resource.task_observation.not_ready"));
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _resource = state.resources.lock().expect("resource mutex before synthetic poison");
            panic!("synthetic resource observation mutex poison");
        }));
        assert!(poisoned.is_err());
        assert_eq!(state.resources_observation().err(), Some("resource.task_observation.not_ready"));
        assert!(state.manager.lock().expect("manager").is_none());
        assert!(state.active_workspace_key.lock().expect("workspace key").is_none());
        drop(activation);
        drop(state);
        fs::remove_dir_all(root).expect("remove only isolated observation accessor fixture");
    }

    #[test]
    fn planning_scoped_accessor_fences_workspace_without_activating_storage() {
        let root = std::env::temp_dir().join(format!(
            "yichen-planning-accessor-{}-{}",
            std::process::id(),
            REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let state = DesktopPostgresState::new(data_root);
        let original_key = "a".repeat(32);
        let changed_key = "b".repeat(32);
        assert_eq!(
            state.planning_for_workspace(&original_key).err(),
            Some("planning.storage_unavailable")
        );
        *state.active_workspace_key.lock().expect("workspace key") = Some(original_key.clone());
        assert_eq!(
            state.planning_for_workspace(&original_key).err(),
            Some("planning.storage_unavailable")
        );
        *state.active_workspace_key.lock().expect("workspace key") = Some(changed_key);
        assert_eq!(
            state.planning_for_workspace(&original_key).err(),
            Some("remote.request_context_changed")
        );
        state
            .reset_workspace_services()
            .expect("reset workspace services");
        assert_eq!(
            state.planning_for_workspace(&original_key).err(),
            Some("planning.storage_unavailable")
        );
        assert!(state.manager.lock().expect("manager lock").is_none());
        drop(state);
        fs::remove_dir_all(root).expect("remove isolated accessor fixture");
    }

    #[test]
    fn planning_scoped_accessor_observes_terminal_activation_state() {
        let root = std::env::temp_dir().join(format!(
            "yichen-planning-activation-{}-{}",
            std::process::id(),
            REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let state = DesktopPostgresState::new(data_root);
        let requested_key = "a".repeat(32);
        for (terminal_key, expected_error) in [
            (None, "planning.storage_unavailable"),
            (Some("b".repeat(32)), "remote.request_context_changed"),
        ] {
            let activation = state.workspace_activation.lock().expect("activation lock");
            *state.active_workspace_key.lock().expect("workspace key") = None;
            let barrier = std::sync::Barrier::new(2);
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::scope(|threads| {
                let reader = threads.spawn(|| {
                    barrier.wait();
                    sender
                        .send(state.planning_for_workspace(&requested_key).err())
                        .expect("publish accessor result");
                });
                barrier.wait();
                assert!(matches!(
                    receiver.try_recv(),
                    Err(std::sync::mpsc::TryRecvError::Empty)
                ));
                *state.active_workspace_key.lock().expect("workspace key") = terminal_key;
                drop(activation);
                assert_eq!(
                    receiver.recv().expect("accessor terminal result"),
                    Some(expected_error)
                );
                reader.join().expect("join accessor reader");
            });
        }
        assert!(state.manager.lock().expect("manager lock").is_none());
        drop(state);
        fs::remove_dir_all(root).expect("remove isolated activation fixture");
    }

    #[test]
    fn transfer_scoped_accessor_never_activates_or_substitutes_a_new_workspace() {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors().nth(3).expect("workspace root");
        let root = workspace.join(".validation/transfer-scope-20261006")
            .join(format!("accessor-{}-{}", std::process::id(), REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join("program")).expect("isolated program directory");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"isolated test executable").expect("fixture executable");
        let state = DesktopPostgresState::new(DataRootLayout::initialize(&executable, Some(&root.join("data"))).expect("isolated data root"));
        let key = "a".repeat(32);
        assert_eq!(state.transfers_for_workspace(&key).err(), Some("transfer.storage_unavailable"));
        *state.active_workspace_key.lock().expect("active key") = Some(key.clone());
        assert_eq!(state.transfers_for_workspace(&key).err(), Some("transfer.storage_unavailable"));
        for terminal in [None, Some("b".repeat(32))] {
            let activation = state.workspace_activation.lock().expect("activation");
            let (sender, receiver) = std::sync::mpsc::channel();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|threads| {
                let reader = threads.spawn(|| {
                    barrier.wait();
                    sender.send(state.transfers_for_workspace(&key).err()).expect("captured accessor result");
                });
                barrier.wait();
                *state.active_workspace_key.lock().expect("terminal key") = terminal.clone();
                drop(activation);
                assert_eq!(receiver.recv().expect("result"), Some(if terminal.is_some() { "remote.request_context_changed" } else { "transfer.storage_unavailable" }));
                reader.join().expect("reader");
            });
        }
        assert!(state.manager.lock().expect("manager").is_none());
    }

    #[test]
    fn workspace_migration_matrix_has_one_current_version_per_owned_module() {
        let matrix = workspace_migration_sets().expect("workspace migration matrix");
        let matrix_len = matrix.len();
        let versions = matrix
            .into_iter()
            .map(|migration| {
                let version = migration
                    .set
                    .migrations()
                    .last()
                    .expect("migration set must not be empty")
                    .version();
                (migration.set.module().as_str().to_owned(), version)
            })
            .collect::<BTreeMap<_, _>>();

        assert_eq!(versions.len(), matrix_len);
        let release_matrix: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../architecture/release_schema_matrix.json"
        ))
        .expect("release schema matrix");
        let declared = release_matrix["database_scopes"]["workspace"]["modules"]
            .as_array()
            .expect("workspace modules");
        let declared_versions = declared
            .iter()
            .map(|entry| {
                (
                    entry["module"].as_str().expect("module id").to_owned(),
                    u32::try_from(entry["target_version"].as_u64().expect("target version"))
                        .expect("migration version range"),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(declared_versions.len(), declared.len());
        assert_eq!(versions, declared_versions);
    }

    #[test]
    fn primary_server_migration_stamp_is_scoped_to_database_and_target() {
        let stamp = PrimaryServerMigrationStamp {
            workspace_database_key: "a".repeat(32),
            target_version: 9,
            instance_id: 1,
        };
        assert!(primary_server_migration_is_current(
            Some(&stamp),
            &"a".repeat(32),
            9,
        ));
        assert!(!primary_server_migration_is_current(
            Some(&stamp),
            &"b".repeat(32),
            9,
        ));
        assert!(!primary_server_migration_is_current(
            Some(&stamp),
            &"a".repeat(32),
            10,
        ));
    }

    #[test]
    fn local_owner_session_cache_is_identity_bound_and_renews_before_expiry() {
        let now = 1_000_000;
        let license = ServerLicense {
            claims: ServerLicenseClaims {
                schema_version: SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "1".repeat(32),
                workspace_id: "2".repeat(32),
                display_name: "Local server".to_owned(),
                server_public_key: "3".repeat(64),
                tls_server_name: "server.test".to_owned(),
                tls_certificate_der_base64: "AA".to_owned(),
                tls_certificate_sha256: "4".repeat(64),
                candidate_addresses: vec!["https://127.0.0.1:39002".to_owned()],
                registration_path: "/v1/registration".to_owned(),
                created_at_unix_ms: 1,
                expires_at_unix_ms: None,
            },
            signature: "5".repeat(128),
        };
        let session = ServerSessionEstablished {
            session_id: "6".repeat(32),
            server_id: license.claims.server_id.clone(),
            workspace_id: license.claims.workspace_id.clone(),
            member_id: "7".repeat(32),
            person_id: "8".repeat(64),
            device_id: "9".repeat(32),
            state: ServerSessionState::Active,
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: now + LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS + 10,
            expires_at_unix_ms: now + LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS + 20,
        };
        let cached = CachedLocalOwnerSession {
            license_signature: license.signature.clone(),
            instance_id: 1,
            session: session.clone(),
            last_interaction_recorded_at_unix_ms: None,
        };

        assert!(reusable_local_owner_session(
            &cached,
            &license,
            &session.person_id,
            &session.device_id,
            now,
        ));
        assert!(!reusable_local_owner_session(
            &cached,
            &license,
            &"a".repeat(64),
            &session.device_id,
            now,
        ));
        assert!(!reusable_local_owner_session(
            &cached,
            &license,
            &session.person_id,
            &session.device_id,
            session.idle_expires_at_unix_ms - LOCAL_OWNER_SESSION_RENEWAL_MARGIN_MS,
        ));
        let mut rotated_license = license.clone();
        rotated_license.signature = "a".repeat(128);
        assert!(!reusable_local_owner_session(
            &cached,
            &rotated_license,
            &session.person_id,
            &session.device_id,
            now,
        ));
    }

    #[test]
    fn local_owner_read_interactions_are_throttled_but_mutations_are_immediate() {
        let recorded_at = 1_000_000;
        assert!(!local_owner_interaction_record_is_due(
            Some(recorded_at),
            recorded_at + LOCAL_OWNER_INTERACTION_RECORD_INTERVAL_MS - 1,
            false,
        ));
        assert!(local_owner_interaction_record_is_due(
            Some(recorded_at),
            recorded_at + LOCAL_OWNER_INTERACTION_RECORD_INTERVAL_MS,
            false,
        ));
        assert!(local_owner_interaction_record_is_due(
            Some(recorded_at),
            recorded_at + 1,
            true,
        ));
        assert!(local_owner_interaction_record_is_due(
            Some(recorded_at),
            recorded_at - 1,
            false,
        ));
    }

    #[test]
    fn initialization_error_kinds_are_not_collapsed_to_a_generic_failure() {
        assert_eq!(
            map_server_initialization_error(ServerInitializationErrorKind::TargetExists),
            "server.initialization_target_exists"
        );
        assert_eq!(
            map_server_initialization_error(ServerInitializationErrorKind::DatabaseFailed),
            "server.initialization_database_failed"
        );
        assert_eq!(
            map_server_initialization_error(ServerInitializationErrorKind::RuntimeCredentialFailed),
            "server.initialization_runtime_credential_failed"
        );
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn second_activation_after_successful_first_activation_remains_healthy() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME")
                .expect("runtime environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-second-activation-{}-{}",
            std::process::id(),
            REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let root = root.canonicalize().expect("canonical test root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let state = DesktopPostgresState::new_with_runtime_root(data_root, runtime);
        let database_key = WorkspaceDatabaseKey::new("a".repeat(32)).expect("database key");
        let key = database_key.as_str().to_owned();

        state
            .activate_workspace(&key)
            .expect("first activation must succeed");
        let resources = state
            .resources()
            .expect("resource store after first activation");
        state
            .external_collections()
            .expect("external collection store after first activation")
            .ping()
            .expect("external store ping after first activation");
        let frozen = resources
            .freeze_foreign_session_index_work("owner-a", "runtime-session-a", 1_000_000)
            .expect("freeze empty ledger on first activation");
        assert_eq!(frozen, 0);

        // Second activation of the same workspace is the regression scenario
        // reported by the packaged app: every resource entry point fails with
        // resource.manager_storage_unavailable.
        state
            .activate_workspace(&key)
            .expect("second activation must stay healthy");
        state
            .external_collections()
            .expect("external collection store after second activation")
            .ping()
            .expect("external store ping after second activation");

        // The external-index repair path force-deactivates and reactivates.
        state
            .deactivate_workspace()
            .expect("deactivate after second activation");
        state
            .activate_workspace(&key)
            .expect("reactivation after force deactivation must succeed");
        state
            .external_collections()
            .expect("external collection store after reactivation")
            .ping()
            .expect("external store ping after reactivation");

        crate::resource_manager::reconcile_invalid_credentials_before_resource_runtime(
            &state
                .resources()
                .expect("resource store after reactivation"),
            "owner-a",
            1_000_001,
        )
        .expect("credential reconciliation on an empty ledger must succeed");
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn fresh_manager_adopts_an_already_running_postmaster() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME")
                .expect("runtime environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-postgres-adopt-{}-{}",
            std::process::id(),
            REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let root = root.canonicalize().expect("canonical test root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let key = WorkspaceDatabaseKey::new("b".repeat(32)).expect("database key");
        let key = key.as_str().to_owned();

        let first = DesktopPostgresState::new_with_runtime_root(data_root.clone(), runtime.clone());
        first.activate_workspace(&key).expect("first activation");
        let first_port = first
            .manager
            .lock()
            .expect("manager lock")
            .as_ref()
            .and_then(|manager| manager.port())
            .expect("first manager port");

        // A brand-new manager instance has no child handle; it must adopt the
        // live postmaster from postmaster.pid instead of spawning a duplicate.
        let second = DesktopPostgresState::new_with_runtime_root(data_root, runtime);
        second.activate_workspace(&key).expect("adopted activation");
        let second_port = second
            .manager
            .lock()
            .expect("manager lock")
            .as_ref()
            .and_then(|manager| manager.port())
            .expect("second manager port");
        assert_eq!(first_port, second_port, "adoption must reuse the live port");
        second
            .external_collections()
            .expect("external collection store after adoption")
            .ping()
            .expect("external store ping after adoption");

        let mut manager = first
            .manager
            .lock()
            .expect("manager lock")
            .take()
            .expect("first manager");
        let _ = manager.stop(StopReason::ApplicationShutdown);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn sync_postgres_from_async_context_panic_reproduction() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME")
                .expect("runtime environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-postgres-async-panic-{}-{}",
            std::process::id(),
            REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let root = root.canonicalize().expect("canonical test root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let state = DesktopPostgresState::new_with_runtime_root(data_root, runtime);
        let key = WorkspaceDatabaseKey::new("c".repeat(32)).expect("database key");
        let key = key.as_str().to_owned();
        state.activate_workspace(&key).expect("activate workspace");
        let store = state.external_collections().expect("external store");

        let store_for_blocking = store.clone();
        let blocking_result =
            tauri::async_runtime::block_on(tauri::async_runtime::spawn_blocking(move || {
                store_for_blocking.ping()
            }))
            .expect("spawn blocking");
        eprintln!("ping from spawn_blocking: {}", blocking_result.is_ok());

        let store_for_async = store.clone();
        let async_result = std::panic::catch_unwind(|| {
            tauri::async_runtime::block_on(async {
                let _ = store_for_async.ping();
            })
        });
        eprintln!(
            "ping from async block_on panicked: {}",
            async_result.is_err()
        );
        if let Err(payload) = async_result {
            if let Some(message) = payload.downcast_ref::<&str>() {
                eprintln!("async panic message: {message}");
            }
            if let Some(message) = payload.downcast_ref::<String>() {
                eprintln!("async panic message: {message}");
            }
        }

        let mut manager = state
            .manager
            .lock()
            .expect("manager lock")
            .take()
            .expect("manager");
        let _ = manager.stop(StopReason::ApplicationShutdown);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "requires a copied user data root and the prepared PostgreSQL Windows runtime"]
    fn reproduce_user_data_root_activation_failure() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME")
                .expect("runtime environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let data = PathBuf::from(
            std::env::var_os("YICHEN_USER_DATA_ROOT")
                .expect("copied user data root environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical user data root");
        let executable = data.join("program/yichen-test.exe");
        fs::create_dir_all(executable.parent().expect("program directory"))
            .expect("create test program directory");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&data))
            .expect("initialize copied user data root");
        let _ = fs::remove_file(data.join("postgres/cluster/postmaster.pid"));
        let mut state = DesktopPostgresState::new(data_root);
        state.runtime_root_override = Some(runtime);
        let key = WorkspaceDatabaseKey::new("98b42c0bed2cdc72d03fa47d44511cf0")
            .expect("copied workspace database key");
        let key = key.as_str().to_owned();
        for attempt in 1..=2 {
            match state.activate_workspace(&key) {
                Ok(()) => eprintln!("REPRO attempt {attempt}: OK"),
                Err(code) => eprintln!("REPRO attempt {attempt}: FAIL {code}"),
            }
        }
        match state.resources() {
            Ok(_) => eprintln!("REPRO resources: OK"),
            Err(code) => eprintln!("REPRO resources: FAIL {code}"),
        }
        match state.external_collections() {
            Ok(store) => match store.ping() {
                Ok(()) => eprintln!("REPRO external ping: OK"),
                Err(_) => eprintln!("REPRO external ping: FAIL"),
            },
            Err(code) => eprintln!("REPRO external: FAIL {code}"),
        }
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn production_connect_upgrades_a_real_v3_owner_server_without_a_member_projection() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME")
                .expect("runtime environment variable must be configured"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../var/test/desktop-server-v3-upgrade")
            .join(format!(
                "{}-{}",
                std::process::id(),
                REAL_UPGRADE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(root.join("program")).expect("create test program root");
        let root = root.canonicalize().expect("canonical test root");
        let executable = root.join("program/yichen-test.exe");
        fs::write(&executable, b"test executable fixture").expect("write test executable");
        let data_root = DataRootLayout::initialize(&executable, Some(&root.join("data")))
            .expect("initialize test data root");
        let state = DesktopPostgresState::new_with_runtime_root(data_root, runtime);
        let postgres_secret_ref =
            ProtectedSecretRef::new(POSTGRES_SECRET_REF).expect("PostgreSQL secret reference");
        let remove_postgres_secret = match state.secret_store.load(&postgres_secret_ref) {
            Ok(_) => false,
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => true,
            Err(error) => panic!("inspect PostgreSQL credential before test: {error:?}"),
        };

        let mut manager = state.build_manager().expect("build production manager");
        manager
            .start()
            .expect("start production PostgreSQL manager");
        let database_key = WorkspaceDatabaseKey::new("9".repeat(32)).expect("database key");
        let workspace_id = "6".repeat(32);
        let server_id = "7".repeat(32);
        let owner_person_id = "3".repeat(64);
        let owner_device_id = "8".repeat(32);
        let target = DatabaseTarget::workspace(&database_key);
        let current = server_migration_set().expect("current server migrations");
        let legacy_v3 =
            MigrationSet::new(current.module().clone(), current.migrations()[..3].to_vec())
                .expect("legacy v3 migration set");
        {
            let catalog = manager.database_catalog().expect("production catalog");
            catalog
                .ensure_workspace_database(&database_key)
                .expect("legacy workspace database");
            catalog
                .apply_migrations(&target, &legacy_v3)
                .expect("apply released v1 through v3");
            let mut legacy = catalog.connect(&target).expect("connect legacy database");
            legacy
                .execute(
                    "INSERT INTO yichen_server.workspaces (
                    workspace_id, server_id, display_name, server_public_key,
                    tls_certificate_sha256, license_expires_at_unix_ms, state,
                    created_at_unix_ms, activated_at_unix_ms
                 ) VALUES ($1, $2, 'Production v3 server', $3, $4, 100000,
                           'active', 1000, 1100)",
                    &[&workspace_id, &server_id, &"1".repeat(64), &"2".repeat(64)],
                )
                .expect("insert real legacy workspace");
            legacy
                .execute(
                    "INSERT INTO yichen_server.owners (
                    workspace_id, person_id, identity_public_key, device_id,
                    device_public_key, bound_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, 1000)",
                    &[
                        &workspace_id,
                        &owner_person_id,
                        &"4".repeat(64),
                        &owner_device_id,
                        &"5".repeat(64),
                    ],
                )
                .expect("insert real legacy owner");
        }
        let server_root = state.primary_server_root();
        fs::create_dir_all(&server_root).expect("create primary server root");
        let runtime_descriptor = server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        ServerRuntimeCredentialService::new(&state.secret_store)
            .create(
                &runtime_descriptor,
                &ServerWorkspaceId::parse(workspace_id.clone()).expect("server workspace id"),
                &ServerWorkspaceDatabaseKey::parse(database_key.as_str().to_owned())
                    .expect("server database key"),
                1_000,
            )
            .expect("create production server runtime descriptor");
        *state.manager.lock().expect("production manager slot") = Some(manager);

        let mut upgraded = state
            .connect_primary_server_database_for_migration_test(&database_key)
            .expect("production connect upgrades the legacy server");
        let version: i32 = upgraded
            .query_one(
                "SELECT max(version) FROM yichen_runtime.schema_migrations
                 WHERE module_name = 'yichen.server'",
                &[],
            )
            .expect("current server schema version")
            .get(0);
        assert_eq!(version, 17);
        let owner_projection: (i64, i64, i64) = {
            let row = upgraded
                .query_one(
                    "SELECT
                        (SELECT count(*) FROM yichen_server.members
                         WHERE workspace_id = $1 AND member_id = $1 AND role = 'owner'
                           AND status = 'active' AND primary_role_id = 'core_administrator'),
                        (SELECT count(*) FROM yichen_server.member_devices
                         WHERE workspace_id = $1 AND member_id = $1 AND device_id = $2
                           AND status = 'allowed'),
                        (SELECT count(*) FROM yichen_server.pixel_room_documents
                         WHERE workspace_id = $1)",
                    &[&workspace_id, &owner_device_id],
                )
                .expect("upgraded owner projection");
            (row.get(0), row.get(1), row.get(2))
        };
        assert_eq!(owner_projection, (1, 1, 1));
        drop(upgraded);

        let mut repeated = state
            .connect_primary_server_database_for_migration_test(&database_key)
            .expect("repeated production connect is idempotent");
        let projection_counts: (i64, i64, i64) = {
            let row = repeated
                .query_one(
                    "SELECT
                        (SELECT count(*) FROM yichen_server.members WHERE workspace_id = $1),
                        (SELECT count(*) FROM yichen_server.member_devices WHERE workspace_id = $1),
                        (SELECT count(*) FROM yichen_server.pixel_room_documents WHERE workspace_id = $1)",
                    &[&workspace_id],
                )
                .expect("idempotent projection counts");
            (row.get(0), row.get(1), row.get(2))
        };
        assert_eq!(projection_counts, (1, 1, 1));
        repeated
            .batch_execute(
                "DROP SCHEMA yichen_server CASCADE;
                 DELETE FROM yichen_runtime.schema_migrations
                 WHERE module_name = 'yichen.server';",
            )
            .expect("reset owned server schema for legacy-member fixture");
        drop(repeated);

        {
            let manager_slot = state.manager.lock().expect("production manager slot");
            let catalog = manager_slot
                .as_ref()
                .expect("running production manager")
                .database_catalog()
                .expect("production catalog for legacy-member fixture");
            catalog
                .apply_migrations(&target, &legacy_v3)
                .expect("restore released v1 through v3");
            let mut legacy = catalog
                .connect(&target)
                .expect("connect different-id owner-member fixture");
            let legacy_member_id = "a".repeat(32);
            let legacy_device_id = "b".repeat(32);
            let legacy_session_id = "c".repeat(32);
            legacy
                .execute(
                    "INSERT INTO yichen_server.workspaces (
                        workspace_id, server_id, display_name, server_public_key,
                        tls_certificate_sha256, license_expires_at_unix_ms, state,
                        created_at_unix_ms, activated_at_unix_ms
                     ) VALUES ($1, $2, 'Production v3 legacy member', $3, $4,
                               100000, 'active', 1000, 1100)",
                    &[&workspace_id, &server_id, &"1".repeat(64), &"2".repeat(64)],
                )
                .expect("insert second legacy workspace");
            legacy
                .execute(
                    "INSERT INTO yichen_server.owners (
                        workspace_id, person_id, identity_public_key, device_id,
                        device_public_key, bound_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, 1000)",
                    &[
                        &workspace_id,
                        &owner_person_id,
                        &"4".repeat(64),
                        &owner_device_id,
                        &"5".repeat(64),
                    ],
                )
                .expect("insert second legacy owner");
            legacy
                .execute(
                    "INSERT INTO yichen_server.members (
                        member_id, workspace_id, server_id, person_id, display_name,
                        role, status, group_ids_json, policy_generation,
                        created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, 'Legacy owner identity', 'member',
                               'active', '[]', 1, 1000, 1000)",
                    &[
                        &legacy_member_id,
                        &workspace_id,
                        &server_id,
                        &owner_person_id,
                    ],
                )
                .expect("insert different-id legacy owner member");
            legacy
                .execute(
                    "INSERT INTO yichen_server.member_devices (
                        workspace_id, member_id, device_id, device_public_key,
                        device_name, device_type, status, added_at_unix_ms,
                        revoked_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, 'Legacy bearer device', 'desktop',
                               'allowed', 1000, NULL)",
                    &[
                        &workspace_id,
                        &legacy_member_id,
                        &legacy_device_id,
                        &"d".repeat(64),
                    ],
                )
                .expect("insert legacy bearer device");
            legacy
                .execute(
                    "INSERT INTO yichen_server.short_sessions (
                        session_id, workspace_id, server_id, member_id, person_id,
                        device_id, policy_generation, state, created_at_unix_ms,
                        last_seen_at_unix_ms, idle_expires_at_unix_ms,
                        expires_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, 1, 'active',
                               1000, 1000, 2000, 3000)",
                    &[
                        &legacy_session_id,
                        &workspace_id,
                        &server_id,
                        &legacy_member_id,
                        &owner_person_id,
                        &legacy_device_id,
                    ],
                )
                .expect("insert legacy bearer session");
        }
        *state
            .primary_server_migration
            .lock()
            .expect("migration stamp") = None;
        let mut legacy_member_upgrade = state
            .connect_primary_server_database_for_migration_test(&database_key)
            .expect("production connect upgrades a different-id owner member");
        let legacy_member_projection: (String, i64, String, String, i64, i64) = {
            let row = legacy_member_upgrade
                .query_one(
                    "SELECT
                        (SELECT status FROM yichen_server.members
                         WHERE member_id = repeat('a', 32)),
                        (SELECT policy_generation FROM yichen_server.members
                         WHERE member_id = $1),
                        (SELECT status FROM yichen_server.member_devices
                         WHERE member_id = repeat('a', 32) AND device_id = repeat('b', 32)),
                        (SELECT state FROM yichen_server.short_sessions
                         WHERE session_id = repeat('c', 32)),
                        (SELECT count(*) FROM yichen_server.members
                         WHERE member_id = $1 AND role = 'owner' AND status = 'active'),
                        (SELECT count(*) FROM yichen_server.pixel_room_documents
                         WHERE workspace_id = $1)",
                    &[&workspace_id],
                )
                .expect("different-id owner repair projection");
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        };
        assert_eq!(
            legacy_member_projection,
            (
                "removed".to_owned(),
                2,
                "revoked".to_owned(),
                "revoked".to_owned(),
                1,
                1,
            )
        );
        drop(legacy_member_upgrade);
        assert!(
            state
                .connect_primary_server_database_for_migration_test(&database_key)
                .expect("different-id owner upgrade remains idempotent")
                .query_one(
                    "SELECT count(*) FROM yichen_server.members WHERE workspace_id = $1",
                    &[&workspace_id],
                )
                .expect("stable owner member count")
                .get::<_, i64>(0)
                == 2
        );

        ServerRuntimeCredentialService::new(&state.secret_store)
            .revoke(&runtime_descriptor)
            .expect("revoke test server runtime credential");
        state.shutdown();
        if remove_postgres_secret {
            state
                .secret_store
                .delete(&postgres_secret_ref)
                .expect("remove test PostgreSQL credential");
        }
        fs::remove_dir_all(&root).expect("remove production upgrade fixture");
    }
}
