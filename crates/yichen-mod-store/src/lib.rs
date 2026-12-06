#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::{Client, GenericClient, Transaction};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    MOD_OFFICIAL_REPOSITORY_ID, MOD_REPOSITORY_BACKUP_MAX_PACKAGES, MOD_REPOSITORY_DEFAULT_QUOTA_BYTES,
    MOD_REPOSITORY_SCHEMA_VERSION, ModInstallCompleteRequest, ModInstallCompleteResult,
    ModInstallFailureRollbackReport, ModInstallHandbook, ModInstallHandbookListResult,
    ModInstallPlanDraft, ModInstallPlanDraftRequest, ModInstalledPackageRecord, ModPackageKind,
    ModPackageManifest, ModPendingInstallRecord, ModPendingInstallStatus, ModPendingListResult,
    ModRepositoryBackupManifest, ModRepositoryBackupPackage, ModRepositoryDeleteRequest,
    ModRepositoryDeleteResult, ModRepositoryDiagnostics, ModRepositoryDownloadRequest,
    ModRepositoryDownloadResult, ModRepositoryEntry, ModRepositoryKind,
    ModRepositoryMaintenanceRequest, ModRepositoryPackageListRequest,
    ModRepositoryPackageListResult, ModRepositoryPackageSummary, ModRepositoryRestoreDrillResult,
    ModUninstallRequest, ModUninstallResult,
};
use yichen_postgres_runtime::{
    MigrationDefinition, MigrationModuleId, MigrationSet, PostgresRuntimeError,
};

mod component_runtime;
pub use component_runtime::*;
pub mod distribution;
mod owned_delivery;
pub use owned_delivery::*;

const MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_mod_store;
CREATE TABLE IF NOT EXISTS yichen_mod_store.repositories (
    repository_id text PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('official', 'joined_server', 'local_import')),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    enabled boolean NOT NULL,
    workspace_id text
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.pending_installs (
    pending_id text PRIMARY KEY,
    package_manifest_json text NOT NULL,
    zip_reference_id text NOT NULL,
    status text NOT NULL CHECK (status IN (
        'downloaded', 'needs_llm_review', 'awaiting_user_confirmation',
        'installing', 'installed', 'rejected', 'failed'
    )),
    imported_at_unix_ms bigint NOT NULL CHECK (imported_at_unix_ms > 0),
    llm_install_notes text
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.install_handbooks (
    package_kind text PRIMARY KEY,
    handbook_ref text NOT NULL,
    requires_llm_review boolean NOT NULL,
    requires_user_confirmation boolean NOT NULL
);
"#;

const PACKAGE_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_mod_store.repository_packages (
    repository_id text NOT NULL REFERENCES yichen_mod_store.repositories(repository_id)
        ON DELETE CASCADE,
    package_id text NOT NULL,
    package_kind text NOT NULL CHECK (package_kind IN (
        'component', 'component_view_style', 'beichen_capability_protocol',
        'xingshi_graph_design', 'sequencer_protocol',
        'resource_index_data', 'resource_associated_info'
    )),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    version_label text NOT NULL,
    package_manifest_json text NOT NULL,
    search_text text NOT NULL,
    zip_sha256 text NOT NULL CHECK (char_length(zip_sha256) = 64),
    zip_size_bytes bigint NOT NULL CHECK (zip_size_bytes > 0),
    published_at_unix_ms bigint NOT NULL CHECK (published_at_unix_ms > 0),
    deleted_at_unix_ms bigint,
    PRIMARY KEY (repository_id, package_id)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.repository_package_blobs (
    repository_id text NOT NULL,
    package_id text NOT NULL,
    zip_sha256 text NOT NULL CHECK (char_length(zip_sha256) = 64),
    zip_size_bytes bigint NOT NULL CHECK (zip_size_bytes > 0),
    zip_bytes bytea NOT NULL,
    PRIMARY KEY (repository_id, package_id),
    FOREIGN KEY (repository_id, package_id)
        REFERENCES yichen_mod_store.repository_packages(repository_id, package_id)
        ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS repository_packages_visible_idx
    ON yichen_mod_store.repository_packages(repository_id, package_kind, published_at_unix_ms DESC)
    WHERE deleted_at_unix_ms IS NULL;
"#;

const INSTALL_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_mod_store.installed_packages (
    installed_id text PRIMARY KEY,
    package_id text NOT NULL,
    package_kind text NOT NULL,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    display_name_unique text NOT NULL UNIQUE,
    display_name_was_renamed boolean NOT NULL,
    package_manifest_json text NOT NULL,
    installed_at_unix_ms bigint NOT NULL CHECK (installed_at_unix_ms > 0),
    active boolean NOT NULL
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.install_transactions (
    transaction_id text PRIMARY KEY,
    pending_id text NOT NULL,
    installed_id text,
    status text NOT NULL CHECK (status IN ('installed', 'failed_rolled_back', 'uninstalled')),
    rollback_report_json text,
    recorded_at_unix_ms bigint NOT NULL CHECK (recorded_at_unix_ms > 0)
);
"#;

const CONVERSATION_PLUGIN_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_mod_store.repository_packages
    DROP CONSTRAINT repository_packages_package_kind_check;
ALTER TABLE yichen_mod_store.repository_packages
    ADD CONSTRAINT repository_packages_package_kind_check CHECK (package_kind IN (
        'component', 'conversation_plugin', 'component_view_style', 'beichen_capability_protocol',
        'xingshi_graph_design', 'sequencer_protocol',
        'resource_index_data', 'resource_associated_info'
    ));
"#;

pub fn mod_store_migration_set() -> Result<MigrationSet, PostgresRuntimeError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.modstore")?,
        vec![
            MigrationDefinition::new(1, MIGRATION_SQL)?,
            MigrationDefinition::new(2, PACKAGE_MIGRATION_SQL)?,
            MigrationDefinition::new(3, INSTALL_MIGRATION_SQL)?,
            MigrationDefinition::new(4, component_runtime::RUNTIME_MIGRATION_SQL)?,
            MigrationDefinition::new(5, CONVERSATION_PLUGIN_MIGRATION_SQL)?,
            MigrationDefinition::new(6, owned_delivery::OWNED_DELIVERY_MIGRATION_SQL)?,
        ],
    )
}

pub struct PostgresModStore {
    client: Mutex<Client>,
}

impl PostgresModStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn ensure_default_handbooks(&self) -> Result<(), ModStoreError> {
        let mut client = self.lock_client()?;
        for handbook in default_handbooks() {
            handbook
                .validate()
                .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
            client
                .execute(
                    "INSERT INTO yichen_mod_store.install_handbooks (
                        package_kind, handbook_ref, requires_llm_review,
                        requires_user_confirmation
                     ) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (package_kind) DO UPDATE
                     SET handbook_ref = EXCLUDED.handbook_ref,
                         requires_llm_review = EXCLUDED.requires_llm_review,
                         requires_user_confirmation = EXCLUDED.requires_user_confirmation",
                    &[
                        &package_kind_as_str(handbook.package_kind),
                        &handbook.handbook_ref,
                        &handbook.requires_llm_review,
                        &handbook.requires_user_confirmation,
                    ],
                )
                .map_err(|_| ModStoreError::database())?;
        }
        Ok(())
    }

    /// Bootstrap the fixed official source, leaving an existing owner's preferences intact.
    pub fn ensure_default_repositories(&self) -> Result<(), ModStoreError> {
        let mut client = self.lock_client()?;
        let mut transaction = client.transaction().map_err(|_| ModStoreError::database())?;
        for repository in default_repositories() {
            let kind = repository_kind_as_str(repository.kind);
            transaction.execute(
                "INSERT INTO yichen_mod_store.repositories (
                     repository_id, kind, display_name, enabled, workspace_id
                 ) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (repository_id) DO NOTHING",
                &[&repository.repository_id, &kind, &repository.display_name,
                  &repository.enabled, &repository.workspace_id],
            ).map_err(|_| ModStoreError::database())?;
            let current = transaction.query_one(
                "SELECT kind, display_name, enabled, workspace_id
                   FROM yichen_mod_store.repositories WHERE repository_id = $1 FOR SHARE",
                &[&repository.repository_id],
            ).map_err(|_| ModStoreError::database())?;
            let workspace_id: Option<String> = current.get(3);
            if current.get::<_, &str>(0) != kind || workspace_id != repository.workspace_id {
                return Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord));
            }
            ModRepositoryEntry {
                display_name: current.get(1),
                enabled: current.get(2),
                workspace_id,
                ..repository
            }.validate().map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        }
        transaction.commit().map_err(|_| ModStoreError::database())
    }

    pub fn replace_repositories(
        &self,
        repositories: &[ModRepositoryEntry],
    ) -> Result<(), ModStoreError> {
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        for repository in repositories {
            repository
                .validate()
                .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
            transaction
                .execute(
                    "INSERT INTO yichen_mod_store.repositories (
                        repository_id, kind, display_name, enabled, workspace_id
                     ) VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (repository_id) DO UPDATE
                     SET kind = EXCLUDED.kind,
                         display_name = EXCLUDED.display_name,
                         enabled = EXCLUDED.enabled,
                         workspace_id = EXCLUDED.workspace_id",
                    &[
                        &repository.repository_id,
                        &repository_kind_as_str(repository.kind),
                        &repository.display_name,
                        &repository.enabled,
                        &repository.workspace_id,
                    ],
                )
                .map_err(|_| ModStoreError::database())?;
        }
        transaction.commit().map_err(|_| ModStoreError::database())
    }

    pub fn upsert_repository_package(
        &self,
        repository_id: &str,
        package: &ModPackageManifest,
        zip_bytes: &[u8],
        published_at_unix_ms: u64,
    ) -> Result<(), ModStoreError> {
        validate_identifier(repository_id)?;
        package
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if published_at_unix_ms == 0 {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let zip_hash = sha256_hex(zip_bytes);
        if zip_hash != package.zip_sha256 {
            return Err(ModStoreError::new(ModStoreErrorKind::IntegrityMismatch));
        }
        let zip_len = u64::try_from(zip_bytes.len())
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if zip_len != package.zip_size_bytes {
            return Err(ModStoreError::new(ModStoreErrorKind::IntegrityMismatch));
        }
        let manifest = serde_json::to_string(package)
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let search_text = package_search_text(package);
        let mut client = self.lock_client()?;
        let exists = client
            .query_opt(
                "SELECT repository_id
                 FROM yichen_mod_store.repositories
                 WHERE repository_id = $1 AND enabled = true",
                &[&repository_id],
            )
            .map_err(|_| ModStoreError::database())?
            .is_some();
        if !exists {
            return Err(ModStoreError::new(ModStoreErrorKind::NotFound));
        }
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.repository_packages (
                    repository_id, package_id, package_kind, display_name, version_label,
                    package_manifest_json, search_text, zip_sha256, zip_size_bytes,
                    published_at_unix_ms, deleted_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, NULL)
                 ON CONFLICT (repository_id, package_id) DO UPDATE
                 SET package_kind = EXCLUDED.package_kind,
                     display_name = EXCLUDED.display_name,
                     version_label = EXCLUDED.version_label,
                     package_manifest_json = EXCLUDED.package_manifest_json,
                     search_text = EXCLUDED.search_text,
                     zip_sha256 = EXCLUDED.zip_sha256,
                     zip_size_bytes = EXCLUDED.zip_size_bytes,
                     published_at_unix_ms = EXCLUDED.published_at_unix_ms,
                     deleted_at_unix_ms = NULL",
                &[
                    &repository_id,
                    &package.package_id,
                    &package_kind_as_str(package.package_kind),
                    &package.display_name,
                    &package.version_label,
                    &manifest,
                    &search_text,
                    &package.zip_sha256,
                    &to_i64(package.zip_size_bytes)?,
                    &to_i64(published_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.repository_package_blobs (
                    repository_id, package_id, zip_sha256, zip_size_bytes, zip_bytes
                 ) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (repository_id, package_id) DO UPDATE
                 SET zip_sha256 = EXCLUDED.zip_sha256,
                     zip_size_bytes = EXCLUDED.zip_size_bytes,
                     zip_bytes = EXCLUDED.zip_bytes",
                &[
                    &repository_id,
                    &package.package_id,
                    &package.zip_sha256,
                    &to_i64(package.zip_size_bytes)?,
                    &zip_bytes,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction.commit().map_err(|_| ModStoreError::database())
    }

    pub fn list_repository_packages(
        &self,
        request: &ModRepositoryPackageListRequest,
    ) -> Result<ModRepositoryPackageListResult, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let repository_id = request.repository_id.clone();
        let package_kind = request
            .package_kind
            .map(package_kind_as_str)
            .map(str::to_owned);
        let search_text = request
            .search_text
            .as_ref()
            .map(|value| format!("%{}%", value.to_lowercase()));
        let limit = i64::from(request.limit);
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT repository_id, package_manifest_json, published_at_unix_ms
                 FROM yichen_mod_store.repository_packages
                 WHERE deleted_at_unix_ms IS NULL
                   AND ($1::text IS NULL OR repository_id = $1)
                   AND ($2::text IS NULL OR package_kind = $2)
                   AND ($3::text IS NULL OR search_text LIKE $3)
                 ORDER BY published_at_unix_ms DESC, package_id ASC
                 LIMIT $4",
                &[&repository_id, &package_kind, &search_text, &limit],
            )
            .map_err(|_| ModStoreError::database())?;
        let packages = rows
            .into_iter()
            .map(row_to_package_summary)
            .collect::<Result<Vec<_>, _>>()?;
        let result = ModRepositoryPackageListResult { packages };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn download_repository_package(
        &self,
        request: &ModRepositoryDownloadRequest,
        pending_id: String,
        zip_reference_id: String,
        imported_at_unix_ms: u64,
    ) -> Result<ModRepositoryDownloadResult, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        validate_pending_id(&pending_id)?;
        validate_identifier(&zip_reference_id)?;
        if imported_at_unix_ms == 0 {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT package.package_manifest_json, blob.zip_sha256,
                        blob.zip_size_bytes, blob.zip_bytes
                 FROM yichen_mod_store.repository_packages package
                 JOIN yichen_mod_store.repository_package_blobs blob
                   ON package.repository_id = blob.repository_id
                  AND package.package_id = blob.package_id
                 WHERE package.repository_id = $1
                   AND package.package_id = $2
                   AND package.deleted_at_unix_ms IS NULL",
                &[&request.repository_id, &request.package_id],
            )
            .map_err(|_| ModStoreError::database())?
            .ok_or_else(|| ModStoreError::new(ModStoreErrorKind::NotFound))?;
        let package: ModPackageManifest = serde_json::from_str(row.get(0))
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        package
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        let stored_hash: String = row.get(1);
        let stored_size = from_i64(row.get(2))?;
        let zip_bytes: Vec<u8> = row.get(3);
        let actual_hash = sha256_hex(&zip_bytes);
        let actual_size = u64::try_from(zip_bytes.len())
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        if package.zip_sha256 != request.expected_zip_sha256
            || stored_hash != request.expected_zip_sha256
            || actual_hash != request.expected_zip_sha256
            || stored_size != package.zip_size_bytes
            || actual_size != package.zip_size_bytes
        {
            return Err(ModStoreError::new(ModStoreErrorKind::IntegrityMismatch));
        }
        let record = ModPendingInstallRecord {
            pending_id,
            package,
            zip_reference_id,
            status: ModPendingInstallStatus::NeedsLlmReview,
            imported_at_unix_ms,
            llm_install_notes: Some(
                "下载完整性已校验；安装前必须由 LLM 阅读手册并等待用户确认。".to_owned(),
            ),
        };
        insert_pending_install(&mut client, &record)?;
        let result = ModRepositoryDownloadResult {
            pending_record: record,
            integrity_verified: true,
        };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn delete_repository_package(
        &self,
        request: &ModRepositoryDeleteRequest,
        owner_can_delete: bool,
        deleted_at_unix_ms: u64,
    ) -> Result<ModRepositoryDeleteResult, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if !owner_can_delete {
            return Err(ModStoreError::new(ModStoreErrorKind::Unauthorized));
        }
        if deleted_at_unix_ms == 0 {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_mod_store.repository_package_blobs
                 WHERE repository_id = $1 AND package_id = $2",
                &[&request.repository_id, &request.package_id],
            )
            .map_err(|_| ModStoreError::database())?;
        let updated = transaction
            .execute(
                "UPDATE yichen_mod_store.repository_packages
                 SET deleted_at_unix_ms = $3
                 WHERE repository_id = $1
                   AND package_id = $2
                   AND deleted_at_unix_ms IS NULL",
                &[
                    &request.repository_id,
                    &request.package_id,
                    &to_i64(deleted_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        if updated != 1 {
            return Err(ModStoreError::new(ModStoreErrorKind::NotFound));
        }
        transaction
            .commit()
            .map_err(|_| ModStoreError::database())?;
        let result = ModRepositoryDeleteResult { deleted: true };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn repository_backup_manifest(
        &self,
        request: &ModRepositoryMaintenanceRequest,
        generated_at_unix_ms: u64,
    ) -> Result<ModRepositoryBackupManifest, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if generated_at_unix_ms == 0 {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT package_id, zip_sha256, zip_size_bytes,
                        deleted_at_unix_ms IS NOT NULL AS deleted
                 FROM yichen_mod_store.repository_packages
                 WHERE repository_id = $1
                 ORDER BY package_id ASC
                 LIMIT $2",
                &[
                    &request.repository_id,
                    &(i64::try_from(MOD_REPOSITORY_BACKUP_MAX_PACKAGES)
                        .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?),
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        let packages = rows
            .into_iter()
            .map(|row| {
                Ok(ModRepositoryBackupPackage {
                    package_id: row.get(0),
                    zip_sha256: row.get(1),
                    zip_size_bytes: from_i64(row.get(2))?,
                    deleted: row.get(3),
                })
            })
            .collect::<Result<Vec<_>, ModStoreError>>()?;
        let total_zip_size_bytes = packages
            .iter()
            .filter(|package| !package.deleted)
            .map(|package| package.zip_size_bytes)
            .sum();
        let manifest = ModRepositoryBackupManifest {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: request.repository_id.clone(),
            packages,
            total_zip_size_bytes,
            generated_at_unix_ms,
        };
        manifest
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(manifest)
    }

    pub fn repository_diagnostics(
        &self,
        request: &ModRepositoryMaintenanceRequest,
        generated_at_unix_ms: u64,
    ) -> Result<ModRepositoryDiagnostics, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if generated_at_unix_ms == 0 {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        let counts = client
            .query_one(
                "SELECT
                    COUNT(*)::bigint AS package_count,
                    COUNT(*) FILTER (WHERE deleted_at_unix_ms IS NULL)::bigint
                        AS visible_package_count,
                    COALESCE(SUM(zip_size_bytes) FILTER
                        (WHERE deleted_at_unix_ms IS NULL), 0)::bigint AS quota_used_bytes
                 FROM yichen_mod_store.repository_packages
                 WHERE repository_id = $1",
                &[&request.repository_id],
            )
            .map_err(|_| ModStoreError::database())?;
        let blob_count = client
            .query_one(
                "SELECT COUNT(*)::bigint
                 FROM yichen_mod_store.repository_package_blobs
                 WHERE repository_id = $1",
                &[&request.repository_id],
            )
            .map_err(|_| ModStoreError::database())?;
        let missing_blob_count = client
            .query_one(
                "SELECT COUNT(*)::bigint
                 FROM yichen_mod_store.repository_packages package
                 LEFT JOIN yichen_mod_store.repository_package_blobs blob
                   ON package.repository_id = blob.repository_id
                  AND package.package_id = blob.package_id
                 WHERE package.repository_id = $1
                   AND package.deleted_at_unix_ms IS NULL
                   AND blob.package_id IS NULL",
                &[&request.repository_id],
            )
            .map_err(|_| ModStoreError::database())?;
        let quota_used_bytes = from_i64(counts.get(2))?;
        let diagnostics = ModRepositoryDiagnostics {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: request.repository_id.clone(),
            quota_limit_bytes: MOD_REPOSITORY_DEFAULT_QUOTA_BYTES,
            quota_used_bytes,
            package_count: to_u32_count(counts.get(0))?,
            visible_package_count: to_u32_count(counts.get(1))?,
            blob_count: to_u32_count(blob_count.get(0))?,
            missing_blob_count: to_u32_count(missing_blob_count.get(0))?,
            quota_exceeded: quota_used_bytes > MOD_REPOSITORY_DEFAULT_QUOTA_BYTES,
            generated_at_unix_ms,
        };
        diagnostics
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(diagnostics)
    }

    pub fn repository_restore_drill(
        &self,
        manifest: &ModRepositoryBackupManifest,
        generated_at_unix_ms: u64,
    ) -> Result<ModRepositoryRestoreDrillResult, ModStoreError> {
        manifest
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let request = ModRepositoryMaintenanceRequest {
            repository_id: manifest.repository_id.clone(),
        };
        let current = self.repository_backup_manifest(&request, generated_at_unix_ms)?;
        let matched = current.packages == manifest.packages
            && current.total_zip_size_bytes == manifest.total_zip_size_bytes;
        let result = ModRepositoryRestoreDrillResult {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: manifest.repository_id.clone(),
            matched,
            manifest_package_count: u32::try_from(manifest.packages.len())
                .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?,
            current_package_count: u32::try_from(current.packages.len())
                .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?,
            generated_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn add_pending_install(
        &self,
        record: &ModPendingInstallRecord,
    ) -> Result<(), ModStoreError> {
        record
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        if !matches!(
            record.status,
            ModPendingInstallStatus::Downloaded | ModPendingInstallStatus::NeedsLlmReview
        ) {
            return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
        }
        let mut client = self.lock_client()?;
        insert_pending_install(&mut client, record)
    }

    pub fn list_pending(&self) -> Result<ModPendingListResult, ModStoreError> {
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT pending_id, package_manifest_json, zip_reference_id, status,
                        imported_at_unix_ms, llm_install_notes
                 FROM yichen_mod_store.pending_installs
                 ORDER BY imported_at_unix_ms DESC, pending_id ASC
                 LIMIT 512",
                &[],
            )
            .map_err(|_| ModStoreError::database())?;
        let records = rows
            .into_iter()
            .map(row_to_pending)
            .collect::<Result<Vec<_>, _>>()?;
        let result = ModPendingListResult { records };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn list_handbooks(&self) -> Result<ModInstallHandbookListResult, ModStoreError> {
        self.ensure_default_handbooks()?;
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT package_kind, handbook_ref, requires_llm_review,
                        requires_user_confirmation
                 FROM yichen_mod_store.install_handbooks
                 ORDER BY package_kind ASC",
                &[],
            )
            .map_err(|_| ModStoreError::database())?;
        let handbooks = rows
            .into_iter()
            .map(|row| {
                Ok(ModInstallHandbook {
                    package_kind: parse_package_kind(row.get(0))?,
                    handbook_ref: row.get(1),
                    requires_llm_review: row.get(2),
                    requires_user_confirmation: row.get(3),
                })
            })
            .collect::<Result<Vec<_>, ModStoreError>>()?;
        let result = ModInstallHandbookListResult { handbooks };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn install_plan_draft(
        &self,
        request: &ModInstallPlanDraftRequest,
    ) -> Result<ModInstallPlanDraft, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        self.ensure_default_handbooks()?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT pending_id, package_manifest_json, zip_reference_id, status,
                        imported_at_unix_ms, llm_install_notes
                 FROM yichen_mod_store.pending_installs
                 WHERE pending_id = $1",
                &[&request.pending_id],
            )
            .map_err(|_| ModStoreError::database())?
            .ok_or_else(|| ModStoreError::new(ModStoreErrorKind::NotFound))?;
        let record = row_to_pending(row)?;
        let handbook = client
            .query_opt(
                "SELECT handbook_ref, requires_llm_review, requires_user_confirmation
                 FROM yichen_mod_store.install_handbooks
                 WHERE package_kind = $1",
                &[&package_kind_as_str(record.package.package_kind)],
            )
            .map_err(|_| ModStoreError::database())?
            .ok_or_else(|| ModStoreError::new(ModStoreErrorKind::NotFound))?;
        if !handbook.get::<_, bool>(1) || !handbook.get::<_, bool>(2) {
            return Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord));
        }
        let handbook_ref: String = handbook.get(0);
        let draft = ModInstallPlanDraft {
            pending_id: record.pending_id,
            package_id: record.package.package_id,
            package_kind: record.package.package_kind,
            handbook_ref: handbook_ref.clone(),
            instruction_text: format!(
                "请读取待安装包 `{}`、ZIP 引用 `{}` 和安装手册 `{}`，检查结构、风险和需要的工具。形成安装方案后，必须再次请求用户确认，确认前不得写入正式系统目录。",
                record.package.display_name, record.zip_reference_id, handbook_ref
            ),
            requires_user_confirmation: true,
        };
        draft
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        Ok(draft)
    }

    pub fn mark_after_user_decision(
        &self,
        pending_id: &str,
        accepted: bool,
    ) -> Result<(), ModStoreError> {
        validate_pending_id(pending_id)?;
        let status = if accepted { "installing" } else { "rejected" };
        let mut client = self.lock_client()?;
        let updated = client
            .execute(
                "UPDATE yichen_mod_store.pending_installs
                 SET status = $2
                 WHERE pending_id = $1 AND status = 'awaiting_user_confirmation'",
                &[&pending_id, &status],
            )
            .map_err(|_| ModStoreError::database())?;
        if updated == 1 {
            Ok(())
        } else {
            Err(ModStoreError::new(ModStoreErrorKind::StateConflict))
        }
    }

    pub fn complete_install(
        &self,
        request: &ModInstallCompleteRequest,
    ) -> Result<ModInstallCompleteResult, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        let row = transaction
            .query_opt(
                "SELECT pending_id, package_manifest_json, zip_reference_id, status,
                        imported_at_unix_ms, llm_install_notes
                 FROM yichen_mod_store.pending_installs
                 WHERE pending_id = $1 AND status = 'installing'",
                &[&request.pending_id],
            )
            .map_err(|_| ModStoreError::database())?
            .ok_or_else(|| ModStoreError::new(ModStoreErrorKind::StateConflict))?;
        let pending = row_to_pending(row)?;
        if matches!(pending.package.package_kind, ModPackageKind::ConversationPlugin | ModPackageKind::BeichenCapabilityProtocol) {
            return Err(ModStoreError::new(ModStoreErrorKind::Unauthorized));
        }
        let unique_display_name =
            allocate_unique_display_name(&mut transaction, &pending.package.display_name)?;
        let display_name_was_renamed = unique_display_name != pending.package.display_name;
        let package_manifest_json = serde_json::to_string(&pending.package)
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.installed_packages (
                    installed_id, package_id, package_kind, display_name,
                    display_name_unique, display_name_was_renamed,
                    package_manifest_json, installed_at_unix_ms, active
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE)",
                &[
                    &request.installed_id,
                    &pending.package.package_id,
                    &package_kind_as_str(pending.package.package_kind),
                    &pending.package.display_name,
                    &unique_display_name,
                    &display_name_was_renamed,
                    &package_manifest_json,
                    &to_i64(request.completed_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.install_transactions (
                    transaction_id, pending_id, installed_id, status,
                    rollback_report_json, recorded_at_unix_ms
                 ) VALUES ($1, $2, $3, 'installed', NULL, $4)",
                &[
                    &format!("install.{}", request.installed_id),
                    &request.pending_id,
                    &request.installed_id,
                    &to_i64(request.completed_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction
            .execute(
                "DELETE FROM yichen_mod_store.pending_installs
                 WHERE pending_id = $1",
                &[&request.pending_id],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction
            .commit()
            .map_err(|_| ModStoreError::database())?;
        let result = ModInstallCompleteResult {
            installed_record: ModInstalledPackageRecord {
                installed_id: request.installed_id.clone(),
                package: pending.package,
                display_name: unique_display_name,
                display_name_was_renamed,
                installed_at_unix_ms: request.completed_at_unix_ms,
                active: true,
            },
            pending_zip_cleaned: true,
        };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    pub fn fail_install_and_rollback(
        &self,
        report: &ModInstallFailureRollbackReport,
    ) -> Result<(), ModStoreError> {
        report
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let rollback_report_json = serde_json::to_string(report)
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        let updated = transaction
            .execute(
                "UPDATE yichen_mod_store.pending_installs
                 SET status = 'failed', llm_install_notes = $2
                 WHERE pending_id = $1 AND status = 'installing'",
                &[&report.pending_id, &report.failure_code],
            )
            .map_err(|_| ModStoreError::database())?;
        if updated != 1 {
            return Err(ModStoreError::new(ModStoreErrorKind::StateConflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.install_transactions (
                    transaction_id, pending_id, installed_id, status,
                    rollback_report_json, recorded_at_unix_ms
                 ) VALUES ($1, $2, NULL, 'failed_rolled_back', $3, $4)",
                &[
                    &format!(
                        "rollback.{}.{}",
                        report.pending_id, report.failed_at_unix_ms
                    ),
                    &report.pending_id,
                    &rollback_report_json,
                    &to_i64(report.failed_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction.commit().map_err(|_| ModStoreError::database())
    }

    pub fn uninstall_package(
        &self,
        request: &ModUninstallRequest,
    ) -> Result<ModUninstallResult, ModStoreError> {
        request
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ModStoreError::database())?;
        let updated = transaction
            .execute(
                "UPDATE yichen_mod_store.installed_packages
                 SET active = FALSE
                 WHERE installed_id = $1 AND active = TRUE",
                &[&request.installed_id],
            )
            .map_err(|_| ModStoreError::database())?;
        if updated != 1 {
            return Err(ModStoreError::new(ModStoreErrorKind::StateConflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_mod_store.install_transactions (
                    transaction_id, pending_id, installed_id, status,
                    rollback_report_json, recorded_at_unix_ms
                 ) VALUES ($1, $2, $3, 'uninstalled', NULL, $4)",
                &[
                    &format!(
                        "uninstall.{}.{}",
                        request.installed_id, request.requested_at_unix_ms
                    ),
                    &format!("uninstall.{}", request.installed_id),
                    &request.installed_id,
                    &to_i64(request.requested_at_unix_ms)?,
                ],
            )
            .map_err(|_| ModStoreError::database())?;
        transaction
            .commit()
            .map_err(|_| ModStoreError::database())?;
        let result = ModUninstallResult {
            installed_id: request.installed_id.clone(),
            uninstalled_at_unix_ms: request.requested_at_unix_ms,
            original_zip_required: false,
        };
        result
            .validate()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
        Ok(result)
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ModStoreError> {
        self.client
            .lock()
            .map_err(|_| ModStoreError::new(ModStoreErrorKind::Unavailable))
    }
}

fn insert_pending_install(
    client: &mut Client,
    record: &ModPendingInstallRecord,
) -> Result<(), ModStoreError> {
    if insert_pending_install_if_missing(client, record)? {
        Ok(())
    } else {
        Err(ModStoreError::database())
    }
}

fn insert_pending_install_if_missing(
    client: &mut impl GenericClient,
    record: &ModPendingInstallRecord,
) -> Result<bool, ModStoreError> {
    let manifest = serde_json::to_string(&record.package)
        .map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))?;
    let inserted = client
        .execute(
            "INSERT INTO yichen_mod_store.pending_installs (
                pending_id, package_manifest_json, zip_reference_id, status,
                imported_at_unix_ms, llm_install_notes
             ) VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (pending_id) DO NOTHING",
            &[
                &record.pending_id,
                &manifest,
                &record.zip_reference_id,
                &pending_status_as_str(record.status),
                &to_i64(record.imported_at_unix_ms)?,
                &record.llm_install_notes,
            ],
        )
        .map_err(|_| ModStoreError::database())?;
    Ok(inserted == 1)
}

fn row_to_package_summary(
    row: postgres::Row,
) -> Result<ModRepositoryPackageSummary, ModStoreError> {
    let package: ModPackageManifest = serde_json::from_str(row.get(1))
        .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
    let summary = ModRepositoryPackageSummary {
        repository_id: row.get(0),
        package,
        published_at_unix_ms: from_i64(row.get(2))?,
    };
    summary
        .validate()
        .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
    Ok(summary)
}

fn allocate_unique_display_name(
    transaction: &mut Transaction<'_>,
    display_name: &str,
) -> Result<String, ModStoreError> {
    for suffix in 0..1000 {
        let candidate = if suffix == 0 {
            display_name.to_owned()
        } else {
            format!("{display_name} ({suffix})")
        };
        let existing = transaction
            .query_opt(
                "SELECT installed_id
                 FROM yichen_mod_store.installed_packages
                 WHERE display_name_unique = $1
                 LIMIT 1",
                &[&candidate],
            )
            .map_err(|_| ModStoreError::database())?;
        if existing.is_none() {
            return Ok(candidate);
        }
    }
    Err(ModStoreError::new(ModStoreErrorKind::StateConflict))
}

fn row_to_pending(row: postgres::Row) -> Result<ModPendingInstallRecord, ModStoreError> {
    let package: ModPackageManifest = serde_json::from_str(row.get(1))
        .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
    let record = ModPendingInstallRecord {
        pending_id: row.get(0),
        package,
        zip_reference_id: row.get(2),
        status: parse_pending_status(row.get(3))?,
        imported_at_unix_ms: from_i64(row.get(4))?,
        llm_install_notes: row.get(5),
    };
    record
        .validate()
        .map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))?;
    Ok(record)
}

#[must_use]
pub fn default_repositories() -> Vec<ModRepositoryEntry> {
    vec![ModRepositoryEntry {
        repository_id: MOD_OFFICIAL_REPOSITORY_ID.to_owned(),
        kind: ModRepositoryKind::Official,
        display_name: "易辰官方仓库".to_owned(),
        enabled: true,
        workspace_id: None,
    }]
}

#[must_use]
pub fn default_handbooks() -> Vec<ModInstallHandbook> {
    vec![
        handbook(ModPackageKind::Component, "handbooks/component_install.md"),
        handbook(ModPackageKind::ConversationPlugin, "handbooks/conversation_plugin_install.md"),
        handbook(
            ModPackageKind::ComponentViewStyle,
            "handbooks/component_view_style_install.md",
        ),
        handbook(
            ModPackageKind::BeichenCapabilityProtocol,
            "handbooks/beichen_capability_protocol_install.md",
        ),
        handbook(
            ModPackageKind::XingshiGraphDesign,
            "handbooks/xingshi_graph_design_install.md",
        ),
        handbook(
            ModPackageKind::SequencerProtocol,
            "handbooks/sequencer_protocol_install.md",
        ),
        handbook(
            ModPackageKind::ResourceIndexData,
            "handbooks/resource_index_data_install.md",
        ),
        handbook(
            ModPackageKind::ResourceAssociatedInfo,
            "handbooks/resource_associated_info_install.md",
        ),
    ]
}

fn handbook(package_kind: ModPackageKind, handbook_ref: &str) -> ModInstallHandbook {
    ModInstallHandbook {
        package_kind,
        handbook_ref: handbook_ref.to_owned(),
        requires_llm_review: true,
        requires_user_confirmation: true,
    }
}

fn repository_kind_as_str(value: ModRepositoryKind) -> &'static str {
    match value {
        ModRepositoryKind::Official => "official",
        ModRepositoryKind::JoinedServer => "joined_server",
        ModRepositoryKind::LocalImport => "local_import",
    }
}

fn package_kind_as_str(value: ModPackageKind) -> &'static str {
    match value {
        ModPackageKind::Component => "component",
        ModPackageKind::ConversationPlugin => "conversation_plugin",
        ModPackageKind::ComponentViewStyle => "component_view_style",
        ModPackageKind::BeichenCapabilityProtocol => "beichen_capability_protocol",
        ModPackageKind::XingshiGraphDesign => "xingshi_graph_design",
        ModPackageKind::SequencerProtocol => "sequencer_protocol",
        ModPackageKind::ResourceIndexData => "resource_index_data",
        ModPackageKind::ResourceAssociatedInfo => "resource_associated_info",
    }
}

fn parse_package_kind(value: &str) -> Result<ModPackageKind, ModStoreError> {
    match value {
        "component" => Ok(ModPackageKind::Component),
        "conversation_plugin" => Ok(ModPackageKind::ConversationPlugin),
        "component_view_style" => Ok(ModPackageKind::ComponentViewStyle),
        "beichen_capability_protocol" => Ok(ModPackageKind::BeichenCapabilityProtocol),
        "xingshi_graph_design" => Ok(ModPackageKind::XingshiGraphDesign),
        "sequencer_protocol" => Ok(ModPackageKind::SequencerProtocol),
        "resource_index_data" => Ok(ModPackageKind::ResourceIndexData),
        "resource_associated_info" => Ok(ModPackageKind::ResourceAssociatedInfo),
        _ => Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord)),
    }
}

fn pending_status_as_str(value: ModPendingInstallStatus) -> &'static str {
    match value {
        ModPendingInstallStatus::Downloaded => "downloaded",
        ModPendingInstallStatus::NeedsLlmReview => "needs_llm_review",
        ModPendingInstallStatus::AwaitingUserConfirmation => "awaiting_user_confirmation",
        ModPendingInstallStatus::Installing => "installing",
        ModPendingInstallStatus::Installed => "installed",
        ModPendingInstallStatus::Rejected => "rejected",
        ModPendingInstallStatus::Failed => "failed",
    }
}

fn parse_pending_status(value: &str) -> Result<ModPendingInstallStatus, ModStoreError> {
    match value {
        "downloaded" => Ok(ModPendingInstallStatus::Downloaded),
        "needs_llm_review" => Ok(ModPendingInstallStatus::NeedsLlmReview),
        "awaiting_user_confirmation" => Ok(ModPendingInstallStatus::AwaitingUserConfirmation),
        "installing" => Ok(ModPendingInstallStatus::Installing),
        "installed" => Ok(ModPendingInstallStatus::Installed),
        "rejected" => Ok(ModPendingInstallStatus::Rejected),
        "failed" => Ok(ModPendingInstallStatus::Failed),
        _ => Err(ModStoreError::new(ModStoreErrorKind::CorruptRecord)),
    }
}

fn validate_pending_id(value: &str) -> Result<(), ModStoreError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), ModStoreError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.bytes().any(|byte| {
            !(byte.is_ascii_lowercase()
                || byte.is_ascii_uppercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.'
                || byte == b'/')
        })
    {
        return Err(ModStoreError::new(ModStoreErrorKind::InvalidInput));
    }
    Ok(())
}

fn package_search_text(package: &ModPackageManifest) -> String {
    format!(
        "{} {} {} {}",
        package.package_id, package.display_name, package.version_label, package.description
    )
    .to_lowercase()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn to_i64(value: u64) -> Result<i64, ModStoreError> {
    i64::try_from(value).map_err(|_| ModStoreError::new(ModStoreErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ModStoreError> {
    u64::try_from(value).map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))
}

fn to_u32_count(value: i64) -> Result<u32, ModStoreError> {
    u32::try_from(value).map_err(|_| ModStoreError::new(ModStoreErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModStoreErrorKind {
    InvalidInput,
    Unauthorized,
    Unavailable,
    DatabaseFailure,
    IntegrityMismatch,
    StateConflict,
    NotFound,
    CorruptRecord,
    /// A commit may have reached PostgreSQL. Reconcile its original identifier;
    /// do not treat this as permission to repeat the operation with a new one.
    EffectUncertain,
}

#[derive(Debug)]
pub struct ModStoreError {
    kind: ModStoreErrorKind,
}

impl ModStoreError {
    const fn new(kind: ModStoreErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ModStoreErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ModStoreErrorKind {
        self.kind
    }
}

impl fmt::Display for ModStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen mod store error: {:?}", self.kind)
    }
}

impl Error for ModStoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_set_is_contiguous_and_valid() {
        assert!(MigrationDefinition::new(1, MIGRATION_SQL).is_ok());
        assert!(MigrationDefinition::new(2, PACKAGE_MIGRATION_SQL).is_ok());
        assert!(MigrationDefinition::new(3, INSTALL_MIGRATION_SQL).is_ok());
        assert!(MigrationDefinition::new(4, component_runtime::RUNTIME_MIGRATION_SQL).is_ok());
        let migration = mod_store_migration_set().expect("mod store migration set");
        assert_eq!(migration.module().as_str(), "yichen.modstore");
        assert_eq!(migration.migrations().len(), 6);
    }
    use yichen_contracts::MOD_REPOSITORY_SCHEMA_VERSION;

    #[test]
    fn default_handbooks_force_llm_review_and_user_confirmation() {
        for handbook in default_handbooks() {
            handbook.validate().expect("valid handbook");
            assert!(handbook.requires_llm_review);
            assert!(handbook.requires_user_confirmation);
        }
    }

    #[test]
    fn conversation_plugins_keep_a_distinct_owner_and_install_handbook() {
        let kind = ModPackageKind::ConversationPlugin;
        assert_eq!(package_kind_as_str(kind), "conversation_plugin");
        assert_eq!(parse_package_kind("conversation_plugin").unwrap(), kind);
        let handbooks = default_handbooks();
        let handbook = handbooks.iter().find(|entry| entry.package_kind == kind).unwrap();
        assert_eq!(handbook.handbook_ref, "handbooks/conversation_plugin_install.md");
        assert!(handbook.requires_llm_review && handbook.requires_user_confirmation);
        assert!(!PACKAGE_MIGRATION_SQL.contains("conversation_plugin"));
        assert!(CONVERSATION_PLUGIN_MIGRATION_SQL.contains("'conversation_plugin'"));
    }

    #[test]
    fn official_repository_is_available_without_joined_server() {
        let repositories = default_repositories();
        assert_eq!(repositories[0].kind, ModRepositoryKind::Official);
        assert!(repositories[0].workspace_id.is_none());
        assert_eq!(MOD_REPOSITORY_SCHEMA_VERSION, 1);
    }
}
