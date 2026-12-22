use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

use postgres::{Client, Row, Transaction};
use serde_json::{Value, json};
use yichen_contracts::{
    ExternalIndexV2CreateWebPageRequest, ExternalIndexV2CreateWebPageResult,
    ExternalIndexV2DeleteRequest, ExternalIndexV2EffectiveContent, ExternalIndexV2Entry,
    ExternalIndexV2ImportCandidate, ExternalIndexV2ImportRequest, ExternalIndexV2ImportResult,
    ExternalIndexV2ImportSourceSummary, ExternalIndexV2ImportSourcesRequest,
    ExternalIndexV2ImportSourcesResult, ExternalIndexV2ListRequest, ExternalIndexV2ListResult,
    ExternalIndexV2MergeRequest, ExternalIndexV2ModuleStatus, ExternalIndexV2MutationResult,
    ExternalIndexV2Role, ExternalIndexV2Skipped, ExternalIndexV2SourceContent,
    ExternalIndexV2SplitRequest, ExternalIndexV2UpdateEntryRequest,
    ExternalIndexV2UpdateEntryResult, ExternalIndexV2UsagePipeline, ExternalIndexV2UserContent,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use super::index_v2::{
    EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL, EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL,
    EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL, EXTERNAL_INDEX_V2_MIGRATION_SQL,
    EXTERNAL_INDEX_V2_MODULE_ORDER, EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL,
    EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL, EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL,
    EXTERNAL_INDEX_V2_USER_CONTENT_MIGRATION_SQL, ExternalIndexV2Error, validate_module_id,
};
use super::{
    EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS, EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS,
    ExternalCollectEntryRequest, ExternalCollectEntryResult, ExternalCollectLinkRequest,
    ExternalCollectionError, ExternalCollectionErrorKind, ExternalCollectionMember,
    ExternalCollectionSnapshotRequest, ExternalCollectionSnapshotResult, ExternalEntryListFilter,
    ExternalEntryRole, ExternalModuleSettingsRecord, ExternalRefreshEntryRequest,
    ExternalRemoteStatus, ExternalResourceEntry, ExternalUsagePipeline,
    SaveExternalModuleSettingsRequest, builtin_external_module_registry, checked_u32, checked_u64,
    db_u64, immutable_remote_payload, invalid_input, resolve_external_link,
    validate_collect_entry_request, validate_id, validate_optional_text, validate_owner_id,
    validate_source_fields, validate_text, validate_time,
};

mod rebuild;
pub use rebuild::ExternalIndexV2RebuildError;

const EXTERNAL_COLLECTION_MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_resource;

CREATE TABLE IF NOT EXISTS yichen_resource.external_index_entries (
    external_resource_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (length(module_id) BETWEEN 1 AND 64),
    entry_role text NOT NULL CHECK (entry_role IN ('collection', 'item')),
    module_resource_kind text NOT NULL CHECK (length(module_resource_kind) BETWEEN 1 AND 64),
    remote_id text NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 2048),
    canonical_url text CHECK (
        canonical_url IS NULL OR length(canonical_url) BETWEEN 1 AND 2048
    ),
    user_display_name text NOT NULL CHECK (length(user_display_name) BETWEEN 1 AND 256),
    usage_pipeline_id text CHECK (
        usage_pipeline_id IS NULL OR usage_pipeline_id IN (
            'external.video', 'external.audio', 'external.web'
        )
    ),
    account_ref text CHECK (account_ref IS NULL OR length(account_ref) BETWEEN 1 AND 256),
    remote_status text NOT NULL CHECK (remote_status IN (
        'active', 'private', 'removed', 'auth_required', 'unavailable', 'unknown'
    )),
    source_fields_version bigint NOT NULL CHECK (source_fields_version > 0),
    source_fields jsonb NOT NULL CHECK (
        jsonb_typeof(source_fields) = 'object'
        AND octet_length(source_fields::text) <= 65536
    ),
    row_revision bigint NOT NULL CHECK (row_revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    last_successful_refresh_at_unix_ms bigint CHECK (
        last_successful_refresh_at_unix_ms IS NULL
        OR last_successful_refresh_at_unix_ms > 0
    ),
    last_confirmed_at_unix_ms bigint CHECK (
        last_confirmed_at_unix_ms IS NULL OR last_confirmed_at_unix_ms > 0
    ),
    UNIQUE (owner_id, module_id, module_resource_kind, remote_id),
    UNIQUE (owner_id, external_resource_id),
    CHECK (
        (entry_role = 'collection' AND usage_pipeline_id IS NULL)
        OR (entry_role = 'item' AND usage_pipeline_id IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS external_index_entries_owner_module_id
ON yichen_resource.external_index_entries(owner_id, module_id, external_resource_id);

CREATE TABLE IF NOT EXISTS yichen_resource.external_collection_memberships (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    collection_external_resource_id bigint NOT NULL,
    item_external_resource_id bigint NOT NULL,
    position bigint NOT NULL CHECK (position >= 0),
    remote_added_at_unix_ms bigint CHECK (
        remote_added_at_unix_ms IS NULL OR remote_added_at_unix_ms > 0
    ),
    last_confirmed_at_unix_ms bigint NOT NULL CHECK (last_confirmed_at_unix_ms > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (
        owner_id, collection_external_resource_id, item_external_resource_id
    ),
    FOREIGN KEY (owner_id, collection_external_resource_id)
        REFERENCES yichen_resource.external_index_entries(owner_id, external_resource_id)
        ON DELETE CASCADE,
    FOREIGN KEY (owner_id, item_external_resource_id)
        REFERENCES yichen_resource.external_index_entries(owner_id, external_resource_id)
        ON DELETE CASCADE,
    CHECK (collection_external_resource_id <> item_external_resource_id)
);

CREATE INDEX IF NOT EXISTS external_collection_memberships_item
ON yichen_resource.external_collection_memberships(
    owner_id, item_external_resource_id, collection_external_resource_id
);

CREATE TABLE IF NOT EXISTS yichen_resource.external_module_settings (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    module_id text NOT NULL CHECK (length(module_id) BETWEEN 1 AND 64),
    enabled boolean NOT NULL,
    settings_version bigint NOT NULL CHECK (settings_version > 0),
    settings jsonb NOT NULL CHECK (
        jsonb_typeof(settings) = 'object'
        AND octet_length(settings::text) <= 65536
    ),
    account_ref text CHECK (account_ref IS NULL OR length(account_ref) BETWEEN 1 AND 256),
    row_revision bigint NOT NULL CHECK (row_revision > 0),
    last_error_code text CHECK (
        last_error_code IS NULL OR length(last_error_code) BETWEEN 1 AND 128
    ),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id, module_id)
);
"#;

pub fn external_collection_migration_set() -> Result<MigrationSet, ExternalCollectionError> {
    let module = MigrationModuleId::new("yichen.resource.externalcollection")
        .map_err(|_| storage_integrity())?;
    let migration = MigrationDefinition::new(1, EXTERNAL_COLLECTION_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v2 = MigrationDefinition::new(2, EXTERNAL_INDEX_V2_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v3 = MigrationDefinition::new(3, EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v4 = MigrationDefinition::new(4, EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v5 = MigrationDefinition::new(5, EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v6 = MigrationDefinition::new(6, EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v7 = MigrationDefinition::new(7, EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v8 = MigrationDefinition::new(8, EXTERNAL_INDEX_V2_USER_CONTENT_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    let migration_v9 = MigrationDefinition::new(9, EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL)
        .map_err(|_| storage_integrity())?;
    MigrationSet::new(
        module,
        vec![
            migration,
            migration_v2,
            migration_v3,
            migration_v4,
            migration_v5,
            migration_v6,
            migration_v7,
            migration_v8,
            migration_v9,
        ],
    )
    .map_err(|_| storage_integrity())
}

/// Wraps a synchronous ``postgres::Client`` so its final drop is always
/// performed on a plain OS thread.
///
/// ``postgres::Client`` performs a blocking runtime shutdown when it is
/// dropped. Dropping the last reference from inside a Tokio worker panics
/// with ``Cannot start a runtime from within a runtime``, which previously
/// poisoned every shared PostgreSQL mutex and took the whole resource
/// manager down. The guard moves the actual client to a dedicated thread in
/// ``Drop`` so the store can be released from any async context safely.
struct ClientDropGuard(Option<Client>);

impl ClientDropGuard {
    fn new(client: Client) -> Self {
        Self(Some(client))
    }
}

impl Deref for ClientDropGuard {
    type Target = Client;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("postgres client taken before use")
    }
}

impl DerefMut for ClientDropGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("postgres client taken before use")
    }
}

impl Drop for ClientDropGuard {
    fn drop(&mut self) {
        if let Some(client) = self.0.take() {
            // If the spawn fails (process shutdown), the closure is dropped
            // immediately and the client is released on the current thread.
            let _ = std::thread::Builder::new()
                .name("yichen-postgres-client-drop".to_owned())
                .spawn(move || drop(client));
        }
    }
}

#[derive(Clone)]
pub struct PostgresExternalCollectionStore {
    client: Arc<Mutex<ClientDropGuard>>,
}

impl PostgresExternalCollectionStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Arc::new(Mutex::new(ClientDropGuard::new(client))),
        }
    }

    pub fn create_or_get_entry(
        &self,
        request: &ExternalCollectEntryRequest,
    ) -> Result<ExternalCollectEntryResult, ExternalCollectionError> {
        validate_collect_entry_request(request)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| storage_unavailable())?;
        ensure_module_enabled_in_transaction(
            &mut transaction,
            &request.owner_id,
            &request.module_id,
        )?;
        let result = create_or_get_entry_in_transaction(&mut transaction, request)?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(result)
    }

    pub fn collect_link(
        &self,
        request: &ExternalCollectLinkRequest,
    ) -> Result<ExternalCollectEntryResult, ExternalCollectionError> {
        validate_owner_id(&request.owner_id)?;
        validate_text(
            &request.display_name,
            EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS,
        )?;
        validate_optional_text(
            request.account_ref.as_deref(),
            EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS,
        )?;
        validate_time(request.now_unix_ms)?;
        let candidate = resolve_external_link(&request.raw_url)?;
        let registry = builtin_external_module_registry();
        let module = registry.module(&candidate.module_id).ok_or_else(|| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::ModuleUnavailable)
        })?;
        self.create_or_get_entry(&ExternalCollectEntryRequest {
            owner_id: request.owner_id.clone(),
            module_id: candidate.module_id,
            module_resource_kind: candidate.module_resource_kind,
            remote_id: candidate.remote_id,
            canonical_url: Some(candidate.canonical_url),
            initial_display_name: request.display_name.clone(),
            account_ref: request.account_ref.clone(),
            remote_status: ExternalRemoteStatus::Unknown,
            source_fields_version: module.source_fields_version,
            source_fields: json!({}),
            mark_refreshed: false,
            now_unix_ms: request.now_unix_ms,
        })
    }

    pub fn get_entry(
        &self,
        owner_id: &str,
        external_resource_id: u64,
    ) -> Result<Option<ExternalResourceEntry>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        let id = db_u64(external_resource_id)?;
        self.client()?
            .query_opt(
                &format!(
                    "SELECT {ENTRY_COLUMNS} FROM yichen_resource.external_index_entries
                     WHERE owner_id = $1 AND external_resource_id = $2"
                ),
                &[&owner_id, &id],
            )
            .map_err(|_| storage_unavailable())?
            .map(|row| parse_entry(&row))
            .transpose()
    }

    pub fn list_entries(
        &self,
        owner_id: &str,
        filter: &ExternalEntryListFilter,
    ) -> Result<Vec<ExternalResourceEntry>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        let registry = builtin_external_module_registry();
        if filter
            .module_id
            .as_deref()
            .is_some_and(|module_id| registry.module(module_id).is_none())
        {
            return Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::ModuleUnavailable,
            ));
        }
        let after_id = db_u64(filter.after_external_resource_id.unwrap_or(0))?;
        let limit = if filter.limit == 0 {
            100
        } else {
            filter.limit.min(500)
        };
        let limit = i64::try_from(limit).map_err(|_| invalid_input())?;
        let module_id = filter.module_id.clone();
        let role = filter.entry_role.map(|value| value.as_db().to_owned());
        let rows = self
            .client()?
            .query(
                &format!(
                    "SELECT {ENTRY_COLUMNS} FROM yichen_resource.external_index_entries
                     WHERE owner_id = $1 AND external_resource_id > $2
                       AND ($3::text IS NULL OR module_id = $3)
                       AND ($4::text IS NULL OR entry_role = $4)
                     ORDER BY external_resource_id
                     LIMIT $5"
                ),
                &[&owner_id, &after_id, &module_id, &role, &limit],
            )
            .map_err(|_| storage_unavailable())?;
        rows.iter().map(parse_entry).collect()
    }

    pub fn rename_entry(
        &self,
        owner_id: &str,
        external_resource_id: u64,
        expected_revision: u64,
        display_name: &str,
        now_unix_ms: u64,
    ) -> Result<ExternalResourceEntry, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_id(external_resource_id)?;
        validate_id(expected_revision)?;
        validate_text(display_name, EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS)?;
        validate_time(now_unix_ms)?;
        let id = db_u64(external_resource_id)?;
        let revision = db_u64(expected_revision)?;
        let now = db_u64(now_unix_ms)?;
        let row = self
            .client()?
            .query_opt(
                &format!(
                    "UPDATE yichen_resource.external_index_entries
                     SET user_display_name = $4, row_revision = row_revision + 1,
                         updated_at_unix_ms = $5
                     WHERE owner_id = $1 AND external_resource_id = $2
                       AND row_revision = $3 AND updated_at_unix_ms <= $5
                     RETURNING {ENTRY_COLUMNS}"
                ),
                &[&owner_id, &id, &revision, &display_name, &now],
            )
            .map_err(|_| storage_unavailable())?;
        match row {
            Some(row) => parse_entry(&row),
            None => Err(self.missing_or_conflict(owner_id, external_resource_id)?),
        }
    }

    /// Legacy refresh is intentionally closed: remote payload changes require
    /// deleting the indexed entry and importing it again.
    pub fn refresh_entry(
        &self,
        _request: &ExternalRefreshEntryRequest,
    ) -> Result<ExternalResourceEntry, ExternalCollectionError> {
        Err(immutable_remote_payload())
    }

    pub fn delete_entry(
        &self,
        owner_id: &str,
        external_resource_id: u64,
        expected_revision: u64,
    ) -> Result<(), ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_id(external_resource_id)?;
        validate_id(expected_revision)?;
        let id = db_u64(external_resource_id)?;
        let revision = db_u64(expected_revision)?;
        let deleted = self
            .client()?
            .execute(
                "DELETE FROM yichen_resource.external_index_entries
                 WHERE owner_id = $1 AND external_resource_id = $2
                   AND row_revision = $3",
                &[&owner_id, &id, &revision],
            )
            .map_err(|_| storage_unavailable())?;
        if deleted == 1 {
            Ok(())
        } else {
            Err(self.missing_or_conflict(owner_id, external_resource_id)?)
        }
    }

    /// Remote collection membership is source data, not user organization.
    /// Existing snapshots therefore cannot be refreshed in place.
    pub fn apply_collection_snapshot(
        &self,
        _request: &ExternalCollectionSnapshotRequest,
    ) -> Result<ExternalCollectionSnapshotResult, ExternalCollectionError> {
        Err(immutable_remote_payload())
    }

    pub fn list_collection_members(
        &self,
        owner_id: &str,
        collection_external_resource_id: u64,
    ) -> Result<Vec<ExternalCollectionMember>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_id(collection_external_resource_id)?;
        let collection = self
            .get_entry(owner_id, collection_external_resource_id)?
            .ok_or_else(|| ExternalCollectionError::new(ExternalCollectionErrorKind::NotFound))?;
        if collection.entry_role != ExternalEntryRole::Collection {
            return Err(invalid_input());
        }
        let collection_id = db_u64(collection_external_resource_id)?;
        let rows = self
            .client()?
            .query(
                &format!(
                    "SELECT {PREFIXED_ENTRY_COLUMNS},
                            m.collection_external_resource_id,
                            m.position, m.remote_added_at_unix_ms,
                            m.last_confirmed_at_unix_ms
                                AS membership_last_confirmed_at_unix_ms
                     FROM yichen_resource.external_collection_memberships m
                     JOIN yichen_resource.external_index_entries e
                       ON e.owner_id = m.owner_id
                      AND e.external_resource_id = m.item_external_resource_id
                     WHERE m.owner_id = $1
                       AND m.collection_external_resource_id = $2
                     ORDER BY m.position, m.item_external_resource_id"
                ),
                &[&owner_id, &collection_id],
            )
            .map_err(|_| storage_unavailable())?;
        rows.iter().map(parse_membership).collect()
    }

    pub fn load_module_settings(
        &self,
        owner_id: &str,
        module_id: &str,
    ) -> Result<Option<ExternalModuleSettingsRecord>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        ensure_module(module_id)?;
        self.client()?
            .query_opt(
                "SELECT owner_id, module_id, enabled, settings_version,
                        settings::text AS settings, account_ref, row_revision,
                        last_error_code, updated_at_unix_ms
                 FROM yichen_resource.external_module_settings
                 WHERE owner_id = $1 AND module_id = $2",
                &[&owner_id, &module_id],
            )
            .map_err(|_| storage_unavailable())?
            .map(|row| parse_settings(&row))
            .transpose()
    }

    pub fn save_module_settings(
        &self,
        request: &SaveExternalModuleSettingsRequest,
    ) -> Result<ExternalModuleSettingsRecord, ExternalCollectionError> {
        validate_settings_request(request)?;
        let settings_version = i64::from(request.settings_version);
        let settings = serde_json::to_string(&request.settings).map_err(|_| invalid_input())?;
        let now = db_u64(request.now_unix_ms)?;
        let mut client = self.client()?;
        let row = match request.expected_revision {
            None => client
                .query_opt(
                    "INSERT INTO yichen_resource.external_module_settings
                     (owner_id, module_id, enabled, settings_version, settings,
                      account_ref, row_revision, last_error_code,
                      created_at_unix_ms, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, ($5::text)::jsonb, $6, 1, NULL, $7, $7)
                     ON CONFLICT (owner_id, module_id) DO NOTHING
                     RETURNING owner_id, module_id, enabled, settings_version,
                               settings::text AS settings, account_ref, row_revision,
                               last_error_code, updated_at_unix_ms",
                    &[
                        &request.owner_id,
                        &request.module_id,
                        &request.enabled,
                        &settings_version,
                        &settings,
                        &request.account_ref,
                        &now,
                    ],
                )
                .map_err(|_| storage_unavailable())?,
            Some(expected_revision) => {
                let expected_revision = db_u64(expected_revision)?;
                client
                    .query_opt(
                        "UPDATE yichen_resource.external_module_settings
                         SET enabled = $4, settings_version = $5,
                             settings = ($6::text)::jsonb, account_ref = $7,
                             row_revision = row_revision + 1,
                             last_error_code = NULL, updated_at_unix_ms = $8
                         WHERE owner_id = $1 AND module_id = $2
                           AND row_revision = $3 AND updated_at_unix_ms <= $8
                         RETURNING owner_id, module_id, enabled, settings_version,
                                   settings::text AS settings, account_ref, row_revision,
                                   last_error_code, updated_at_unix_ms",
                        &[
                            &request.owner_id,
                            &request.module_id,
                            &expected_revision,
                            &request.enabled,
                            &settings_version,
                            &settings,
                            &request.account_ref,
                            &now,
                        ],
                    )
                    .map_err(|_| storage_unavailable())?
            }
        };
        match row {
            Some(row) => parse_settings(&row),
            None => Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::RevisionConflict,
            )),
        }
    }

    pub fn module_enabled(
        &self,
        owner_id: &str,
        module_id: &str,
    ) -> Result<bool, ExternalCollectionError> {
        Ok(self
            .load_module_settings(owner_id, module_id)?
            .is_none_or(|settings| settings.enabled))
    }

    fn missing_or_conflict(
        &self,
        owner_id: &str,
        external_resource_id: u64,
    ) -> Result<ExternalCollectionError, ExternalCollectionError> {
        Ok(
            if self.get_entry(owner_id, external_resource_id)?.is_some() {
                ExternalCollectionError::new(ExternalCollectionErrorKind::RevisionConflict)
            } else {
                ExternalCollectionError::new(ExternalCollectionErrorKind::NotFound)
            },
        )
    }

    fn client(&self) -> Result<MutexGuard<'_, ClientDropGuard>, ExternalCollectionError> {
        // Recover from a poisoned lock instead of bricking every external
        // index command forever: the stored client itself is still valid.
        Ok(self
            .client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    /// Cheap liveness probe for the shared single connection.
    ///
    /// The external index store keeps one ``postgres::Client`` behind a mutex;
    /// a connection that died once must be detected here so callers can force
    /// a workspace reactivation instead of failing every subsequent page.
    pub fn ping(&self) -> Result<(), ExternalCollectionError> {
        let mut client = self.client()?;
        client
            .simple_query("SELECT 1")
            .map(|_| ())
            .map_err(|_| storage_unavailable())
    }
}

const V2_ENTRY_COLUMNS: &str = "module_id, module_resource_id, role, module_resource_kind, \
    remote_provider, remote_id, canonical_url, user_display_name, mechanical_name, \
    source_fields_json::text, user_content_json::text, usage_pipeline, parent_module_id, parent_module_resource_id, \
    remote_status, row_revision, created_at_unix_ms, updated_at_unix_ms, \
    yichen_resource.external_index_cover_ref_v2(owner_id, module_id, module_resource_id) AS cover_ref";

const V2_PROJECT_KEYS_DELETE_SQL: &str = "DELETE FROM yichen_resource.external_index_aggregate_v2 \
     WHERE owner_id=$1 AND module_id=$2 AND module_resource_id = ANY($3)";

const V2_PROJECT_KEYS_READ_TAIL: &str = "FROM yichen_resource.external_index_entries_v2 \
     WHERE owner_id=$1 AND module_id=$2 AND module_resource_id = ANY($3) \
     ORDER BY module_resource_id";

const V2_INDEXED_SEARCH_PREDICATE: &str = "AND ($5::text IS NULL OR search_text LIKE $5 ESCAPE '\\' \
     OR ($6::text IS NOT NULL AND module_id=$6 AND module_resource_id=$7))";

const V2_LOCK_MODULE_PROJECTION_SQL: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended($1, 92762))";
const V2_LOCK_IMPORT_SCOPE_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 92763))";

const V2_KNOWLEDGE_PAGE_LEAF_LIMIT: usize = 512;
const V2_KNOWLEDGE_PACKAGE_LEAF_LIMIT: usize = 64;

pub struct ExternalIndexV2KnowledgeSubjects {
    pub module_id: String,
    pub module_resource_id: u64,
    /// None when the exact group cannot be resolved within the read budget.
    pub leaves: Option<Vec<(u64, Value)>>,
}

fn v2_lock_import_scope(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
) -> Result<(), ExternalCollectionError> {
    transaction
        .execute(
            V2_LOCK_IMPORT_SCOPE_SQL,
            &[&format!("v2-import:{owner_id}:{module_id}")],
        )
        .map(|_| ())
        .map_err(|_| storage_unavailable())
}

fn v2_lock_module_projection(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
) -> Result<(), ExternalCollectionError> {
    transaction
        .execute(
            V2_LOCK_MODULE_PROJECTION_SQL,
            &[&format!("v2-aggregate:{owner_id}:{module_id}")],
        )
        .map(|_| ())
        .map_err(|_| storage_unavailable())
}

// A package deletion includes its members. The revision a user selects must
// therefore cover the entire cascade, even if the package's own text is unchanged.
// Call under the module lock and project the returned keys in this transaction.
fn v2_advance_parent_revisions(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
    parents: impl IntoIterator<Item = u64>,
) -> Result<BTreeSet<u64>, ExternalCollectionError> {
    let parents = parents.into_iter().collect::<BTreeSet<_>>();
    if !parents.is_empty() {
        let ids = parents.iter().copied().map(db_u64).collect::<Result<Vec<_>, _>>()?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.external_index_entries_v2
                 SET row_revision=row_revision+1, updated_at_unix_ms=GREATEST(updated_at_unix_ms,$4)
                 WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=ANY($3::bigint[])
                   AND role='package' AND parent_module_resource_id IS NULL",
                &[&owner_id, &module_id, &ids, &db_u64(now_unix_ms()?)?],
            )
            .map_err(|_| storage_unavailable())?;
        if changed != parents.len() as u64 {
            return Err(storage_integrity());
        }
    }
    Ok(parents)
}

fn v2_role_db(role: ExternalIndexV2Role) -> &'static str {
    match role {
        ExternalIndexV2Role::Package => "package",
        ExternalIndexV2Role::Item => "item",
    }
}

fn v2_role_from_db(value: &str) -> Result<ExternalIndexV2Role, ExternalCollectionError> {
    match value {
        "package" => Ok(ExternalIndexV2Role::Package),
        "item" => Ok(ExternalIndexV2Role::Item),
        _ => Err(storage_integrity()),
    }
}

fn v2_pipeline_db(pipeline: ExternalIndexV2UsagePipeline) -> &'static str {
    pipeline.id()
}

fn v2_pipeline_from_db(
    value: Option<&str>,
) -> Result<Option<ExternalIndexV2UsagePipeline>, ExternalCollectionError> {
    match value {
        None => Ok(None),
        Some(value) => ExternalIndexV2UsagePipeline::from_id(value)
            .map(Some)
            .ok_or_else(storage_integrity),
    }
}

/// Stable content identity used by the aggregate cache and the logic
/// directory restore.  User-editable fields (display name, source fields,
/// status) are intentionally excluded so a rename never looks like the id was
/// reassigned to a different remote object.
pub fn v2_content_fingerprint(entry: &ExternalIndexV2Entry) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in [
        entry.module_id.as_str(),
        v2_role_db(entry.role),
        entry.resource_kind.as_str(),
        entry.remote_provider.as_deref().unwrap_or(""),
        entry.remote_id.as_str(),
        entry.canonical_url.as_deref().unwrap_or(""),
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0_u8]);
    }
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn v2_row_to_entry(row: &Row) -> Result<ExternalIndexV2Entry, ExternalCollectionError> {
    let source_fields_text: String = row.get("source_fields_json");
    let source_fields: Value =
        serde_json::from_str(&source_fields_text).map_err(|_| storage_integrity())?;
    let user_content_text: String = row.get("user_content_json");
    let user_content: ExternalIndexV2UserContent =
        serde_json::from_str(&user_content_text).map_err(|_| storage_integrity())?;
    validate_v2_user_content(&user_content).map_err(|_| storage_integrity())?;
    let module_id: String = row.get("module_id");
    let source_content = v2_source_content(&module_id, &source_fields);
    let effective_content = v2_effective_content(&source_content, &user_content);
    let parent_module_resource_id: Option<i64> = row.get("parent_module_resource_id");
    Ok(ExternalIndexV2Entry {
        module_id,
        module_resource_id: checked_u64(row.get::<_, i64>("module_resource_id"))?,
        role: v2_role_from_db(row.get("role"))?,
        resource_kind: row.get("module_resource_kind"),
        remote_provider: row.get("remote_provider"),
        remote_id: row.get("remote_id"),
        canonical_url: row.get("canonical_url"),
        user_display_name: row.get("user_display_name"),
        mechanical_name: row.get("mechanical_name"),
        source_fields,
        source_content,
        user_content,
        effective_content,
        content_is_preview: false,
        cover_ref: row.get("cover_ref"),
        usage_pipeline: v2_pipeline_from_db(row.get("usage_pipeline"))?,
        parent_module_resource_id: parent_module_resource_id.map(checked_u64).transpose()?,
        remote_status: row.get("remote_status"),
        row_revision: checked_u64(row.get::<_, i64>("row_revision"))?,
        created_at_unix_ms: checked_u64(row.get::<_, i64>("created_at_unix_ms"))?,
        updated_at_unix_ms: checked_u64(row.get::<_, i64>("updated_at_unix_ms"))?,
        knowledge_indexed: None,
    })
}

fn v2_source_content(module_id: &str, source_fields: &Value) -> ExternalIndexV2SourceContent {
    let field = |key: &str| {
        source_fields
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    let author = match module_id {
        "netmusic_music" => field("artist"),
        "bilibili" => field("upper"),
        "web_page" => field("author"),
        _ => None,
    };
    ExternalIndexV2SourceContent {
        author,
        description: field("description"),
    }
}

fn v2_effective_content(
    source: &ExternalIndexV2SourceContent,
    user: &ExternalIndexV2UserContent,
) -> ExternalIndexV2EffectiveContent {
    ExternalIndexV2EffectiveContent {
        author: user.author.clone().or_else(|| source.author.clone()),
        description: user
            .description
            .clone()
            .or_else(|| source.description.clone()),
        comments: user.comments.clone(),
    }
}

fn project_v2_content_preview(entry: &mut ExternalIndexV2Entry) {
    fn preview(value: &mut Option<String>, max_chars: usize) {
        if let Some(text) = value {
            *text = truncate_text(text, max_chars);
        }
    }
    preview(&mut entry.source_content.author, 256);
    preview(&mut entry.source_content.description, 512);
    preview(&mut entry.user_content.author, 256);
    preview(&mut entry.user_content.description, 512);
    preview(&mut entry.user_content.comments, 512);
    preview(&mut entry.effective_content.author, 256);
    preview(&mut entry.effective_content.description, 512);
    preview(&mut entry.effective_content.comments, 512);
    if let Some(fields) = entry.source_fields.as_object_mut() {
        // List/search rows retain compact identity and launch metadata only.
        // Full material is fetched by the detail/use boundary before it is
        // displayed, fingerprinted, indexed, or passed to a component.
        for key in [
            "description",
            "desc",
            "intro",
            "lyrics_lrc",
            "lyrics_tlrc",
            "content",
            "body",
            "text",
            "transcript",
            "subtitles",
            "article_text",
        ] {
            fields.remove(key);
        }
    }
    entry.content_is_preview = true;
}

const V2_MAX_NEW_QUARANTINE_ROWS_PER_READ: usize = 1_024;
const V2_LOGIC_SNAPSHOT_MAX_ENTRIES: usize = 50_000;

fn v2_logic_snapshot_limit_exceeded(entry_count: usize, has_more: bool, max_entries: usize) -> bool {
    entry_count > max_entries || (entry_count == max_entries && has_more)
}

fn v2_row_identity(row: &Row) -> Result<(String, i64), ExternalCollectionError> {
    let module_id = row
        .try_get::<_, String>("module_id")
        .map_err(|_| storage_integrity())?;
    let module_resource_id = row
        .try_get::<_, i64>("module_resource_id")
        .map_err(|_| storage_integrity())?;
    if module_resource_id <= 0 {
        return Err(storage_integrity());
    }
    Ok((module_id, module_resource_id))
}

fn v2_quarantine_invalid_row(
    client: &mut Client,
    owner_id: &str,
    module_id: &str,
    module_resource_id: i64,
    error: &ExternalCollectionError,
) -> Result<(), ExternalCollectionError> {
    let now = i64::try_from(now_unix_ms()?).map_err(|_| storage_integrity())?;
    client
        .execute(
            "INSERT INTO yichen_resource.external_index_quarantine_v2 \
             (owner_id, module_id, module_resource_id, error_code, \
              first_seen_at_unix_ms, last_seen_at_unix_ms, occurrence_count) \
             VALUES ($1,$2,$3,$4,$5,$5,1) \
             ON CONFLICT (owner_id, module_id, module_resource_id) DO UPDATE SET \
             error_code=EXCLUDED.error_code, \
             last_seen_at_unix_ms=EXCLUDED.last_seen_at_unix_ms, \
             occurrence_count=external_index_quarantine_v2.occurrence_count + 1",
            &[
                &owner_id,
                &module_id,
                &module_resource_id,
                &v2_storage_code(error),
                &now,
            ],
        )
        .map_err(|_| storage_unavailable())?;
    Ok(())
}

fn v2_validate_web_url(value: &str) -> Result<(), ExternalCollectionError> {
    if value.is_empty()
        || value.len() > 2048
        || !(value.starts_with("https://") || value.starts_with("http://"))
    {
        return Err(invalid_input());
    }
    Ok(())
}

fn v2_map_error(error: ExternalIndexV2Error) -> ExternalCollectionError {
    match error {
        ExternalIndexV2Error::InvalidModuleId
        | ExternalIndexV2Error::InvalidPublicKey
        | ExternalIndexV2Error::Conflict => invalid_input(),
        ExternalIndexV2Error::NotFound => {
            ExternalCollectionError::new(ExternalCollectionErrorKind::NotFound)
        }
        ExternalIndexV2Error::MergeRequiresLeafPackages
        | ExternalIndexV2Error::SplitRequiresItems
        | ExternalIndexV2Error::CrossModuleMerge => invalid_input(),
    }
}

impl PostgresExternalCollectionStore {
    pub fn external_index_v2_get(
        &self,
        owner_id: &str,
        module_id: &str,
        module_resource_id: u64,
    ) -> Result<Option<ExternalIndexV2Entry>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        let key = db_u64(module_resource_id)?;
        let mut client = self.client()?;
        let row = client
            .query_opt(
                &format!(
                    "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 \
                     WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3"
                ),
                &[&owner_id, &module_id, &key],
            )
            .map_err(|_| {
                ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
            })?;
        row.as_ref().map(v2_row_to_entry).transpose()
    }

    pub fn external_index_v2_list(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2ListRequest,
    ) -> Result<ExternalIndexV2ListResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        if let Some(module_id) = request.module_id.as_deref() {
            validate_module_id(module_id).map_err(v2_map_error)?;
        }
        let remote_provider = request
            .remote_provider
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if remote_provider.is_some_and(|value| value.len() > 64) {
            return Err(invalid_input());
        }
        let query = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if query.is_some_and(|value| value.len() > 256) {
            return Err(invalid_input());
        }
        let search_pattern = query.map(|value| {
            let escaped = value
                .to_lowercase()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{escaped}%")
        });
        let exact_target = query.and_then(|value| {
            let (module_id, resource_id) = value.split_once(':')?;
            if validate_module_id(module_id).is_err() {
                return None;
            }
            let resource_id = resource_id.parse::<u64>().ok()?;
            let resource_id = i64::try_from(resource_id).ok()?;
            Some((module_id, resource_id))
        });
        let exact_target_module = exact_target.map(|(module_id, _)| module_id);
        let exact_target_id = exact_target.map(|(_, resource_id)| resource_id);
        let limit = request
            .limit
            .clamp(1, yichen_contracts::EXTERNAL_INDEX_V2_LIST_LIMIT);
        let parent_filter = match request.parent_module_resource_id {
            Some(id) if id > 0 => Some(db_u64(id)?),
            _ => None,
        };
        let after = request.after_module_resource_id.unwrap_or(0);
        let after = db_u64(after)?;
        let mut client = self.client()?;
        let mut entries = Vec::new();
        let mut scan_after = after;
        let mut newly_quarantined = 0_usize;
        let batch_limit = i64::from(limit + 1);
        let mut exhausted = false;
        // The aggregate table contains only healthy module projections. A
        // module-less query must read it directly so one page is truly global
        // and an errored child module remains isolated.
        let source_table = if request.module_id.is_none() {
            "yichen_resource.external_index_aggregate_v2"
        } else {
            "yichen_resource.external_index_entries_v2"
        };
        while entries.len() <= limit as usize
            && !exhausted
            && newly_quarantined < V2_MAX_NEW_QUARANTINE_ROWS_PER_READ
        {
            let rows = client
                .query(
                    &format!(
                        "SELECT {V2_ENTRY_COLUMNS} FROM {source_table} e \
                         WHERE owner_id = $1 \
                         AND ($2::text IS NULL OR module_id = $2) \
                         AND ($3::bigint IS NULL AND parent_module_resource_id IS NULL \
                              OR $3::bigint IS NOT NULL AND parent_module_resource_id = $3) \
                         AND ($4::text IS NULL OR remote_provider = $4) \
                         {V2_INDEXED_SEARCH_PREDICATE} \
                         AND module_resource_id > $8 \
                         AND NOT EXISTS ( \
                             SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q \
                             WHERE q.owner_id=e.owner_id AND q.module_id=e.module_id \
                               AND q.module_resource_id=e.module_resource_id \
                         ) \
                         ORDER BY module_resource_id LIMIT $9"
                    ),
                    &[
                        &owner_id,
                        &request.module_id.as_deref(),
                        &parent_filter,
                        &remote_provider,
                        &search_pattern.as_deref(),
                        &exact_target_module,
                        &exact_target_id,
                        &scan_after,
                        &batch_limit,
                    ],
                )
                .map_err(|_| {
                    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
                })?;
            if rows.is_empty() {
                exhausted = true;
                break;
            }
            exhausted = rows.len() < batch_limit as usize;
            for (index, row) in rows.iter().enumerate() {
                let (row_module_id, row_resource_id) = v2_row_identity(row)?;
                scan_after = row_resource_id;
                match v2_row_to_entry(row) {
                    Ok(entry) => entries.push(entry),
                    Err(error) => {
                        v2_quarantine_invalid_row(
                            &mut client,
                            owner_id,
                            &row_module_id,
                            row_resource_id,
                            &error,
                        )?;
                        newly_quarantined += 1;
                    }
                }
                if entries.len() > limit as usize
                    || newly_quarantined >= V2_MAX_NEW_QUARANTINE_ROWS_PER_READ
                {
                    // A short fetch is final only if the budget allowed us to consume it.
                    exhausted &= index + 1 == rows.len();
                    break;
                }
            }
        }
        let overflowed_page = entries.len() as u32 > limit;
        let has_more = overflowed_page
            || (!exhausted && newly_quarantined >= V2_MAX_NEW_QUARANTINE_ROWS_PER_READ);
        entries.truncate(limit as usize);
        let next_after_module_resource_id = if !has_more {
            None
        } else if overflowed_page {
            entries.last().map(|entry| entry.module_resource_id)
        } else {
            // A page can contain only newly quarantined rows. Advancing by the
            // storage scan cursor prevents a permanent empty-page loop while
            // never skipping an overflow valid row.
            checked_u64(scan_after)
                .ok()
                .filter(|cursor| *cursor > after as u64)
        };
        let (total_count, source_updated_at_unix_ms) = if request.include_total.unwrap_or(false) {
            let aggregate = client
                .query_one(
                    &format!(
                        "SELECT count(*)::bigint FROM {source_table} e \
                         WHERE owner_id = $1 \
                         AND ($2::text IS NULL OR module_id = $2) \
                         AND ($3::bigint IS NULL AND parent_module_resource_id IS NULL \
                              OR $3::bigint IS NOT NULL AND parent_module_resource_id = $3) \
                         AND ($4::text IS NULL OR remote_provider = $4) \
                         {V2_INDEXED_SEARCH_PREDICATE} \
                         AND NOT EXISTS ( \
                             SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q \
                             WHERE q.owner_id=e.owner_id AND q.module_id=e.module_id \
                               AND q.module_resource_id=e.module_resource_id \
                         )"
                    ),
                    &[
                        &owner_id,
                        &request.module_id.as_deref(),
                        &parent_filter,
                        &remote_provider,
                        &search_pattern.as_deref(),
                        &exact_target_module,
                        &exact_target_id,
                    ],
                )
                .map_err(|_| storage_unavailable())?;
            let count = Some(checked_u64(aggregate.get::<_, i64>(0))?);
            let unfiltered_overview = request.module_id.is_none()
                && remote_provider.is_none()
                && parent_filter.is_none()
                && query.is_none()
                && request.after_module_resource_id.unwrap_or(0) == 0;
            let latest = if unfiltered_overview {
                client
                    .query_one(
                        "SELECT max(updated_at_unix_ms)::bigint \
                         FROM yichen_resource.external_index_entries_v2 \
                         WHERE owner_id=$1",
                        &[&owner_id],
                    )
                    .map_err(|_| storage_unavailable())?
                    .get::<_, Option<i64>>(0)
                    .map(checked_u64)
                    .transpose()?
            } else {
                None
            };
            (count, latest)
        } else {
            (None, None)
        };
        let entry_count = total_count.unwrap_or_else(|| u64::try_from(entries.len()).unwrap_or(0));
        let quarantined_count: i64 = if request.include_total.unwrap_or(false) {
            client
                .query_one(
                    "SELECT count(*)::bigint \
                     FROM yichen_resource.external_index_quarantine_v2 \
                     WHERE owner_id=$1 AND ($2::text IS NULL OR module_id=$2)",
                    &[&owner_id, &request.module_id.as_deref()],
                )
                .map_err(|_| storage_unavailable())?
                .get(0)
        } else {
            0
        };
        let degraded = quarantined_count > 0;
        let module_status = request.include_total.unwrap_or(false).then(|| {
            vec![ExternalIndexV2ModuleStatus {
                module_id: request
                    .module_id
                    .clone()
                    .unwrap_or_else(|| "all".to_owned()),
                status: if degraded { "degraded" } else { "healthy" }.to_owned(),
                error_code: degraded.then(|| "resource.external_index.rows_quarantined".to_owned()),
                error_message: degraded
                    .then(|| format!("{quarantined_count} invalid resource row(s) isolated")),
                entry_count,
                last_aggregate_sync_at_unix_ms: None,
            }]
        });
        for entry in &mut entries {
            project_v2_content_preview(entry);
        }
        Ok(ExternalIndexV2ListResult {
            entries,
            has_more,
            next_after_module_resource_id,
            total_count,
            source_updated_at_unix_ms,
            module_status: module_status.unwrap_or_default(),
        })
    }

    /// Resilient aggregate view.  When ``module_id`` is omitted the known
    /// sub-module tables are queried in module order; a failing sub-table is
    /// marked ``error``/hidden and its rows are skipped so the remaining
    /// modules keep serving data.
    pub fn external_index_v2_list_view(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2ListRequest,
    ) -> Result<ExternalIndexV2ListResult, ExternalCollectionError> {
        let mut result = self.external_index_v2_list(owner_id, request)?;
        // Status lookup is diagnostic metadata, not a reason to take the
        // already-readable page down. Global pages expose every child status;
        // module pages expose their persisted error/degraded state.
        if request.include_total.unwrap_or(false) {
            if let Ok(statuses) = self.external_index_v2_module_states(owner_id) {
                if request.module_id.is_none() && !statuses.is_empty() {
                    result.module_status = statuses;
                } else if let Some(module_id) = request.module_id.as_deref() {
                    if let Some(status) = statuses
                        .into_iter()
                        .find(|status| status.module_id == module_id)
                    {
                        result.module_status = vec![status];
                    }
                }
            } else {
                for status in &mut result.module_status {
                    if status.status == "healthy" {
                        status.status = "unknown".to_owned();
                        status.error_code = Some("resource.external_index.state_unavailable".to_owned());
                    }
                }
            }
        }
        Ok(result)
    }

    /// Read exact current page anchors and only their bounded immediate leaves.
    /// This advisory query never quarantines rows or affects the list result.
    pub fn external_index_v2_knowledge_subjects(
        &self, owner_id: &str, entries: &[ExternalIndexV2Entry],
    ) -> Result<Vec<ExternalIndexV2KnowledgeSubjects>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        if entries.len() > yichen_contracts::EXTERNAL_INDEX_V2_LIST_LIMIT as usize {
            return Err(invalid_input());
        }
        let modules = entries.iter().map(|entry| entry.module_id.as_str()).collect::<Vec<_>>();
        let ids = entries.iter().map(|entry| db_u64(entry.module_resource_id)).collect::<Result<Vec<_>, _>>()?;
        let births = entries.iter().map(|entry| db_u64(entry.created_at_unix_ms)).collect::<Result<Vec<_>, _>>()?;
        let revisions = entries.iter().map(|entry| db_u64(entry.row_revision)).collect::<Result<Vec<_>, _>>()?;
        let remote_ids = entries.iter().map(|entry| entry.remote_id.as_str()).collect::<Vec<_>>();
        let rows = {
            let mut client = self.client()?;
            let mut transaction = client.transaction().map_err(|_| storage_unavailable())?;
            transaction.batch_execute("SET LOCAL statement_timeout='1500ms'").map_err(|_| storage_unavailable())?;
            let rows = transaction.query(
                "SELECT a.module_id, a.module_resource_id, c.id AS leaf_id,
                        CASE WHEN octet_length(c.fields) <= $9 THEN c.fields END AS fields
                 FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::bigint[], $6::text[])
                        AS k(module_id, id, birth, revision, remote_id)
                 JOIN LATERAL (
                     SELECT a.* FROM yichen_resource.external_index_entries_v2 a WHERE a.owner_id=$1
                       AND a.module_id=k.module_id AND a.module_resource_id=k.id
                       AND a.created_at_unix_ms=k.birth AND a.row_revision=k.revision AND a.remote_id=k.remote_id
                     LIMIT 1
                 ) a ON true
                 LEFT JOIN LATERAL (
                     SELECT a.module_resource_id AS id, a.source_fields_json::text AS fields WHERE a.role='item'
                     UNION ALL
                     (SELECT e.module_resource_id,
                        CASE WHEN NOT EXISTS (SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q
                            WHERE q.owner_id=e.owner_id AND q.module_id=e.module_id AND q.module_resource_id=e.module_resource_id)
                        THEN e.source_fields_json::text END
                      FROM yichen_resource.external_index_entries_v2 e
                      WHERE a.role='package' AND e.owner_id=$1 AND e.module_id=a.module_id AND e.role='item'
                        AND e.parent_module_id=a.module_id AND e.parent_module_resource_id=a.module_resource_id
                      ORDER BY e.module_resource_id LIMIT $7)
                 ) c ON true
                 WHERE NOT EXISTS (SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q
                     WHERE q.owner_id=a.owner_id AND q.module_id=a.module_id AND q.module_resource_id=a.module_resource_id)
                 LIMIT $8",
                &[&owner_id, &modules, &ids, &births, &revisions, &remote_ids,
                    &((V2_KNOWLEDGE_PACKAGE_LEAF_LIMIT + 1) as i64), &((V2_KNOWLEDGE_PAGE_LEAF_LIMIT + 1) as i64),
                    &(super::EXTERNAL_COLLECTION_MAX_SOURCE_FIELDS_BYTES as i32)],
            ).map_err(|_| storage_unavailable())?;
            transaction.commit().map_err(|_| storage_unavailable())?;
            rows
        };
        if rows.len() > V2_KNOWLEDGE_PAGE_LEAF_LIMIT {
            return Err(ExternalCollectionError::new(ExternalCollectionErrorKind::ResultTooLarge));
        }
        let mut subjects = std::collections::BTreeMap::<_, Option<Vec<_>>>::new();
        for row in rows {
            let key = (row.get::<_, String>("module_id"), checked_u64(row.get("module_resource_id"))?);
            let leaves = subjects.entry(key).or_insert_with(|| Some(Vec::new()));
            let Some(id) = row.get::<_, Option<i64>>("leaf_id") else { continue };
            let Some(current) = leaves.as_mut() else { continue };
            let value = row.get::<_, Option<String>>("fields").and_then(|fields| serde_json::from_str::<Value>(&fields).ok());
            match value {
                Some(value) if current.len() < V2_KNOWLEDGE_PACKAGE_LEAF_LIMIT && validate_source_fields(&value).is_ok() => {
                    current.push((checked_u64(id)?, value));
                }
                _ => *leaves = None,
            }
        }
        Ok(subjects.into_iter().map(|((module_id, module_resource_id), leaves)| ExternalIndexV2KnowledgeSubjects {
            module_id, module_resource_id, leaves,
        }).collect())
    }

    /// Reads every row (packages and their member items) of one module for the
    /// resource logic page. This is a bounded read-only helper: it pages over
    /// the sub-table without the top-level-only parent filter so merged
    /// packages can show their members in both the logic tree and the desktop
    /// tiles. Callers must run it on a blocking thread (sync postgres client).
    pub fn external_index_v2_list_all_for_logic(
        &self,
        owner_id: &str,
        module_id: &str,
    ) -> Result<Vec<yichen_contracts::ExternalIndexV2Entry>, ExternalCollectionError> {
        self.external_index_v2_read_module_snapshot(owner_id, module_id, V2_LOGIC_SNAPSHOT_MAX_ENTRIES, true)
    }

    /// Observes a bounded source snapshot without quarantining or changing rows.
    pub fn external_index_v2_observe_module_sources(
        &self,
        owner_id: &str,
        module_id: &str,
        max_entries: usize,
    ) -> Result<Vec<ExternalIndexV2Entry>, ExternalCollectionError> {
        self.external_index_v2_read_module_snapshot(owner_id, module_id, max_entries, false)
    }

    fn external_index_v2_read_module_snapshot(
        &self,
        owner_id: &str,
        module_id: &str,
        max_entries: usize,
        quarantine_invalid: bool,
    ) -> Result<Vec<ExternalIndexV2Entry>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        if max_entries == 0 || max_entries > V2_LOGIC_SNAPSHOT_MAX_ENTRIES {
            return Err(invalid_input());
        }
        let limit = yichen_contracts::EXTERNAL_INDEX_V2_LIST_LIMIT.min(max_entries as u32);
        let mut client = self.client()?;
        let mut entries = Vec::new();
        let mut after = 0_i64;
        let mut newly_quarantined = 0_usize;
        loop {
            let rows = client
                .query(
                    &format!(
                        "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 e \
                         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id > $3 \
                         AND NOT EXISTS ( \
                             SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q \
                             WHERE q.owner_id=e.owner_id AND q.module_id=e.module_id \
                               AND q.module_resource_id=e.module_resource_id \
                         ) \
                         ORDER BY module_resource_id LIMIT $4"
                    ),
                    &[
                        &owner_id,
                        &module_id,
                        &after,
                        &(i64::from(limit) + 1),
                    ],
                )
                .map_err(|_| {
                    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
                })?;
            let has_more = rows.len() as u32 > limit;
            for row in rows.iter().take(limit as usize) {
                let (row_module_id, row_resource_id) = v2_row_identity(row)?;
                after = row_resource_id;
                match v2_row_to_entry(row) {
                    Ok(entry) => entries.push(entry),
                    Err(error) if !quarantine_invalid => return Err(error),
                    Err(_) if newly_quarantined >= V2_MAX_NEW_QUARANTINE_ROWS_PER_READ => {
                        return Err(storage_integrity());
                    }
                    Err(error) => {
                        v2_quarantine_invalid_row(
                            &mut client,
                            owner_id,
                            &row_module_id,
                            row_resource_id,
                            &error,
                        )?;
                        newly_quarantined += 1;
                    }
                }
            }
            if v2_logic_snapshot_limit_exceeded(entries.len(), has_more, max_entries) {
                return Err(ExternalCollectionError::new(
                    ExternalCollectionErrorKind::ResultTooLarge,
                ));
            }
            if !has_more {
                break;
            }
        }
        Ok(entries)
    }

    pub fn external_index_v2_module_states(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ExternalIndexV2ModuleStatus>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        let rows = self
            .client()?
            .query(
                "SELECT s.module_id, s.status, s.error_code, s.error_message, \
                        s.last_aggregate_sync_at_unix_ms, \
                        (SELECT count(*)::bigint FROM yichen_resource.external_index_aggregate_v2 a \
                         WHERE a.owner_id = s.owner_id AND a.module_id = s.module_id) AS entry_count, \
                        EXISTS (SELECT 1 FROM yichen_resource.external_index_quarantine_v2 q \
                                WHERE q.owner_id=s.owner_id AND q.module_id=s.module_id) AS has_quarantine \
                 FROM yichen_resource.external_index_module_state_v2 s \
                 WHERE s.owner_id = $1 ORDER BY s.module_order",
                &[&owner_id],
            )
            .map_err(|_| storage_unavailable())?;
        rows.iter()
            .map(|row| {
                let persisted_status: String = row.get("status");
                let degraded = persisted_status == "healthy" && row.get("has_quarantine");
                Ok(ExternalIndexV2ModuleStatus {
                    module_id: row.get("module_id"),
                    status: if degraded {
                        "degraded".to_owned()
                    } else {
                        persisted_status
                    },
                    error_code: if degraded {
                        Some("resource.external_index.rows_quarantined".to_owned())
                    } else {
                        row.get("error_code")
                    },
                    error_message: if degraded {
                        Some("One or more invalid resource rows were isolated".to_owned())
                    } else {
                        row.get("error_message")
                    },
                    entry_count: checked_u64(row.get::<_, i64>("entry_count"))?,
                    last_aggregate_sync_at_unix_ms: row
                        .get::<_, Option<i64>>("last_aggregate_sync_at_unix_ms")
                        .map(checked_u64)
                        .transpose()?,
                })
            })
            .collect()
    }

    pub fn external_index_v2_retired_ids(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(String, u64)>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        let rows = self
            .client()?
            .query(
                "SELECT module_id, module_resource_id \
                 FROM yichen_resource.external_index_retired_ids_v2 \
                 WHERE owner_id = $1",
                &[&owner_id],
            )
            .map_err(|_| storage_unavailable())?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.get("module_id"),
                    checked_u64(row.get::<_, i64>("module_resource_id"))?,
                ))
            })
            .collect()
    }

    /// Full repair for one sub-module. Normal writes project their bounded
    /// changed row set directly; this O(module size) reconciliation is kept
    /// for explicit repair after corruption or an aggregate projection error.
    /// On failure the module is marked ``error`` and its aggregate rows are
    /// hidden, while other modules stay untouched.
    pub fn external_index_v2_sync_module(
        &self,
        owner_id: &str,
        module_id: &str,
        now_unix_ms: u64,
    ) -> Result<ExternalIndexV2ModuleStatus, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        let module_order = EXTERNAL_INDEX_V2_MODULE_ORDER
            .iter()
            .position(|candidate| *candidate == module_id)
            .ok_or_else(invalid_input)? as i64;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| storage_unavailable())?;
        v2_lock_module_projection(&mut transaction, owner_id, module_id)?;
        let outcome = (|| {
            let sub_rows = transaction
                .query(
                    &format!(
                        "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 \
                         WHERE owner_id=$1 AND module_id=$2 ORDER BY module_resource_id"
                    ),
                    &[&owner_id, &module_id],
                )
                .map_err(|_| storage_unavailable())?;
            let aggregate_rows = transaction
                .query(
                    &format!(
                        "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_aggregate_v2 \
                         WHERE owner_id=$1 AND module_id=$2 ORDER BY module_resource_id"
                    ),
                    &[&owner_id, &module_id],
                )
                .map_err(|_| storage_unavailable())?;
            let mut sub_entries = std::collections::BTreeMap::new();
            for row in &sub_rows {
                let entry = v2_row_to_entry(row)?;
                sub_entries.insert(entry.module_resource_id, entry);
            }
            let mut aggregate_entries = std::collections::BTreeMap::new();
            for row in &aggregate_rows {
                let entry = v2_row_to_entry(row)?;
                aggregate_entries.insert(entry.module_resource_id, entry);
            }
            for (id, entry) in &sub_entries {
                let changed = aggregate_entries
                    .get(id)
                    .is_none_or(|existing| existing != entry);
                if changed {
                    v2_aggregate_replace_in_transaction(&mut transaction, owner_id, entry)?;
                }
            }
            for id in aggregate_entries.keys() {
                if !sub_entries.contains_key(id) {
                    v2_aggregate_delete_in_transaction(&mut transaction, owner_id, module_id, *id)?;
                }
            }
            let revision: i64 = transaction
                .query_opt(
                    "SELECT sync_revision FROM yichen_resource.external_index_module_state_v2 \
                     WHERE owner_id=$1 AND module_id=$2 FOR UPDATE",
                    &[&owner_id, &module_id],
                )
                .map_err(|_| storage_unavailable())?
                .map(|row| row.get(0))
                .unwrap_or(0);
            let revision = revision.saturating_add(1);
            transaction
                .execute(
                    "INSERT INTO yichen_resource.external_index_module_state_v2 \
                     (owner_id, module_id, module_order, status, error_code, error_message, \
                      last_aggregate_sync_at_unix_ms, sync_revision, updated_at_unix_ms) \
                     VALUES ($1,$2,$3,'healthy',NULL,NULL,$4,$5,$6) \
                     ON CONFLICT (owner_id, module_id) DO UPDATE SET \
                     status='healthy', error_code=NULL, error_message=NULL, \
                     last_aggregate_sync_at_unix_ms=EXCLUDED.last_aggregate_sync_at_unix_ms, \
                     sync_revision=EXCLUDED.sync_revision, updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                    &[
                        &owner_id,
                        &module_id,
                        &module_order,
                        &(now_unix_ms as i64),
                        &revision,
                        &(now_unix_ms as i64),
                    ],
                )
                .map_err(|_| storage_unavailable())?;
            let entry_count = u64::try_from(sub_entries.len()).unwrap_or(0);
            Ok(ExternalIndexV2ModuleStatus {
                module_id: module_id.to_owned(),
                status: "healthy".to_owned(),
                error_code: None,
                error_message: None,
                entry_count,
                last_aggregate_sync_at_unix_ms: Some(now_unix_ms),
            })
        })();
        match outcome {
            Ok(status) => {
                transaction.commit().map_err(|_| storage_unavailable())?;
                Ok(status)
            }
            Err(error) => {
                drop(transaction);
                // Error projection reacquires this store's non-reentrant
                // client mutex. Release the failed import guard first.
                drop(client);
                let _ = self.external_index_v2_mark_module_error(owner_id, module_id, &error);
                Err(error)
            }
        }
    }

    fn external_index_v2_mark_module_error(
        &self,
        owner_id: &str,
        module_id: &str,
        error: &ExternalCollectionError,
    ) -> Result<(), ExternalCollectionError> {
        let module_order = EXTERNAL_INDEX_V2_MODULE_ORDER
            .iter()
            .position(|candidate| *candidate == module_id)
            .unwrap_or(usize::MAX) as i64;
        let now = now_unix_ms()?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| storage_unavailable())?;
        v2_lock_module_projection(&mut transaction, owner_id, module_id)?;
        transaction
            .execute(
                "DELETE FROM yichen_resource.external_index_aggregate_v2 \
                 WHERE owner_id=$1 AND module_id=$2",
                &[&owner_id, &module_id],
            )
            .map_err(|_| storage_unavailable())?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.external_index_module_state_v2 \
                 (owner_id, module_id, module_order, status, error_code, error_message, \
                  last_aggregate_sync_at_unix_ms, sync_revision, updated_at_unix_ms) \
                 VALUES ($1,$2,$3,'error',$4,$5,NULL,1,$6) \
                 ON CONFLICT (owner_id, module_id) DO UPDATE SET \
                 status='error', error_code=EXCLUDED.error_code, \
                 error_message=EXCLUDED.error_message, \
                 last_aggregate_sync_at_unix_ms=EXCLUDED.last_aggregate_sync_at_unix_ms, \
                 sync_revision=external_index_module_state_v2.sync_revision + 1, \
                 updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                &[
                    &owner_id,
                    &module_id,
                    &module_order,
                    &v2_storage_code(error),
                    &error.to_string(),
                    &(now as i64),
                ],
            )
            .map_err(|_| storage_unavailable())?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(())
    }

    fn external_index_v2_project_keys(
        transaction: &mut Transaction<'_>,
        owner_id: &str,
        module_id: &str,
        module_resource_ids: &[u64],
    ) -> Result<(), ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        if module_resource_ids.is_empty() {
            return Ok(());
        }
        let module_resource_ids = module_resource_ids
            .iter()
            .copied()
            .map(db_u64)
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?
            .into_iter()
            .collect::<Vec<_>>();
        let module_order = EXTERNAL_INDEX_V2_MODULE_ORDER
            .iter()
            .position(|candidate| *candidate == module_id)
            .ok_or_else(invalid_input)? as i64;
        let now = now_unix_ms()?;
        let current_status = transaction
            .query_opt(
                "SELECT status FROM yichen_resource.external_index_module_state_v2 \
                 WHERE owner_id=$1 AND module_id=$2 FOR UPDATE",
                &[&owner_id, &module_id],
            )
            .map_err(|_| storage_unavailable())?
            .map(|row| row.get::<_, String>(0));
        if current_status.as_deref() == Some("error") {
            // An errored module stays hidden until the explicit full repair
            // reconciles all prior rows; a partial batch must not mark it good.
            return Ok(());
        }
        // Projection payloads are keys, never caller snapshots. Deleting the
        // affected cache rows and re-reading authoritative raw rows in the
        // same transaction publishes only the completed source change.
        transaction
            .execute(
                V2_PROJECT_KEYS_DELETE_SQL,
                &[&owner_id, &module_id, &module_resource_ids],
            )
            .map_err(|_| storage_unavailable())?;
        let rows = transaction
            .query(
                &format!("SELECT {V2_ENTRY_COLUMNS} {V2_PROJECT_KEYS_READ_TAIL}"),
                &[&owner_id, &module_id, &module_resource_ids],
            )
            .map_err(|_| storage_unavailable())?;
        for row in &rows {
            let entry = v2_row_to_entry(row)?;
            v2_aggregate_replace_in_transaction(transaction, owner_id, &entry)?;
        }
        transaction
            .execute(
                "INSERT INTO yichen_resource.external_index_module_state_v2 \
                 (owner_id, module_id, module_order, status, error_code, error_message, \
                  last_aggregate_sync_at_unix_ms, sync_revision, updated_at_unix_ms) \
                 VALUES ($1,$2,$3,'healthy',NULL,NULL,$4,1,$4) \
                 ON CONFLICT (owner_id, module_id) DO UPDATE SET \
                 status='healthy', error_code=NULL, error_message=NULL, \
                 last_aggregate_sync_at_unix_ms=EXCLUDED.last_aggregate_sync_at_unix_ms, \
                 sync_revision=external_index_module_state_v2.sync_revision + 1, \
                 updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                &[&owner_id, &module_id, &module_order, &db_u64(now)?],
            )
            .map_err(|_| storage_unavailable())?;
        Ok(())
    }

    fn external_index_v2_project_package_delete(
        transaction: &mut Transaction<'_>,
        owner_id: &str,
        module_id: &str,
        package_resource_id: i64,
    ) -> Result<(), ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        let module_order = EXTERNAL_INDEX_V2_MODULE_ORDER
            .iter()
            .position(|candidate| *candidate == module_id)
            .ok_or_else(invalid_input)? as i64;
        let now = now_unix_ms()?;
        let current_status = transaction
            .query_opt(
                "SELECT status FROM yichen_resource.external_index_module_state_v2 \
                 WHERE owner_id=$1 AND module_id=$2 FOR UPDATE",
                &[&owner_id, &module_id],
            )
            .map_err(|_| storage_unavailable())?
            .map(|row| row.get::<_, String>(0));
        if current_status.as_deref() == Some("error") {
            return Ok(());
        }
        transaction
            .execute(
                "DELETE FROM yichen_resource.external_index_aggregate_v2 \
                 WHERE owner_id=$1 AND module_id=$2 \
                   AND (module_resource_id=$3 OR \
                        (parent_module_id=$2 AND parent_module_resource_id=$3))",
                &[&owner_id, &module_id, &package_resource_id],
            )
            .map_err(|_| storage_unavailable())?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.external_index_module_state_v2 \
                 (owner_id, module_id, module_order, status, error_code, error_message, \
                  last_aggregate_sync_at_unix_ms, sync_revision, updated_at_unix_ms) \
                 VALUES ($1,$2,$3,'healthy',NULL,NULL,$4,1,$4) \
                 ON CONFLICT (owner_id, module_id) DO UPDATE SET \
                 status='healthy', error_code=NULL, error_message=NULL, \
                 last_aggregate_sync_at_unix_ms=EXCLUDED.last_aggregate_sync_at_unix_ms, \
                 sync_revision=external_index_module_state_v2.sync_revision + 1, \
                 updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                &[&owner_id, &module_id, &module_order, &db_u64(now)?],
            )
            .map_err(|_| storage_unavailable())?;
        Ok(())
    }

    pub fn external_index_v2_import(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2ImportRequest,
    ) -> Result<ExternalIndexV2ImportResult, ExternalCollectionError> {
        self.external_index_v2_import_impl(owner_id, request)
    }

    fn external_index_v2_import_impl(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2ImportRequest,
    ) -> Result<ExternalIndexV2ImportResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        if request.candidates.len() > yichen_contracts::EXTERNAL_INDEX_V2_MAX_CANDIDATES {
            return Err(invalid_input());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        v2_lock_import_scope(&mut transaction, owner_id, &request.module_id)?;
        v2_lock_module_projection(&mut transaction, owner_id, &request.module_id)?;
        let mut result = ExternalIndexV2ImportResult {
            created: Vec::new(),
            existing: Vec::new(),
            skipped: Vec::new(),
        };
        for candidate in &request.candidates {
            if candidate.remote_id.trim().is_empty() {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "empty remote id".to_owned(),
                });
                continue;
            }
            if matches!(candidate.remote_status.as_str(), "removed" | "unavailable") {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "remote resource is not available".to_owned(),
                });
                continue;
            }
            if validate_source_fields(&candidate.source_fields).is_err() {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "invalid source fields".to_owned(),
                });
                continue;
            }
            let Some(canonical_url) = candidate.canonical_url.as_deref() else {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "empty canonical url".to_owned(),
                });
                continue;
            };
            if canonical_url.is_empty()
                || canonical_url.len() > 2_048
                || canonical_url.contains('\0')
            {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "invalid canonical url".to_owned(),
                });
                continue;
            }
            let canonical_matches = v2_find_canonical_in_transaction(
                &mut transaction,
                owner_id,
                &request.module_id,
                canonical_url,
            )?;
            if canonical_matches.len() > 1 {
                result.skipped.push(ExternalIndexV2Skipped {
                    remote_id: candidate.remote_id.clone(),
                    reason: "同一网址已对应多个既有资源，无法自动覆写；请先人工处理重复项"
                        .to_owned(),
                });
                continue;
            }
            if let Some(existing) = canonical_matches.into_iter().next() {
                if let Some(reason) = v2_reimport_conflict_reason(&existing, candidate) {
                    result.skipped.push(ExternalIndexV2Skipped {
                        remote_id: candidate.remote_id.clone(),
                        reason: reason.to_owned(),
                    });
                    continue;
                }
                let replaced = v2_replace_source_in_transaction(
                    &mut transaction,
                    owner_id,
                    &existing,
                    candidate,
                    now_unix_ms()?,
                )?;
                result.existing.push(replaced);
                continue;
            }
            let id = v2_allocate_id_in_transaction(&mut transaction, owner_id)?;
            let created_at_unix_ms = now_unix_ms()?;
            let source_content = v2_source_content(&request.module_id, &candidate.source_fields);
            let user_content = ExternalIndexV2UserContent::default();
            let effective_content = v2_effective_content(&source_content, &user_content);
            let entry = ExternalIndexV2Entry {
                module_id: request.module_id.clone(),
                module_resource_id: id,
                role: ExternalIndexV2Role::Package,
                resource_kind: candidate.resource_kind.clone(),
                remote_provider: candidate.remote_provider.clone(),
                remote_id: candidate.remote_id.clone(),
                canonical_url: candidate.canonical_url.clone(),
                user_display_name: None,
                mechanical_name: candidate.mechanical_name.clone(),
                source_fields: candidate.source_fields.clone(),
                source_content,
                user_content,
                effective_content,
                content_is_preview: false,
                cover_ref: None,
                usage_pipeline: Some(candidate.usage_pipeline),
                parent_module_resource_id: None,
                remote_status: candidate.remote_status.clone(),
                row_revision: 1,
                created_at_unix_ms,
                updated_at_unix_ms: created_at_unix_ms,
                knowledge_indexed: None,
            };
            v2_insert_entry_in_transaction(&mut transaction, owner_id, &entry)?;
            result.created.push(entry);
        }
        if !result.created.is_empty() || !result.existing.is_empty() {
            // Normal imports project only rows written by this batch.
            // Full module reconciliation remains a repair path rather than an
            // O(total module size) tax on every successful import.
            let parents = v2_advance_parent_revisions(
                &mut transaction,
                owner_id,
                &request.module_id,
                result.existing.iter().filter_map(|entry| entry.parent_module_resource_id),
            )?;
            let changed_ids = result
                .created
                .iter()
                .chain(&result.existing)
                .map(|entry| entry.module_resource_id)
                .chain(parents)
                .collect::<Vec<_>>();
            Self::external_index_v2_project_keys(&mut transaction, owner_id, &request.module_id, &changed_ids)?;
        }
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(result)
    }

    /// Binds cover blobs produced by the immediately preceding explicit
    /// import. The row revision fence prevents a slower, older download from
    /// replacing artwork written by a newer import or user edit.
    pub fn external_index_v2_replace_cover_refs(
        &self,
        owner_id: &str,
        module_id: &str,
        attachments: &[(u64, u64, Option<String>, String, String)],
    ) -> Result<Vec<u64>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        if attachments.len() > yichen_contracts::EXTERNAL_INDEX_V2_MAX_CANDIDATES {
            return Err(invalid_input());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| storage_unavailable())?;
        let now = now_unix_ms()?;
        let mut attached_ids = Vec::new();
        for (module_resource_id, row_revision, remote_provider, remote_id, cover_ref) in attachments
        {
            let cache_provider =
                validate_cover_attachment(module_id, remote_provider.as_deref(), cover_ref)?;
            let key = db_u64(*module_resource_id)?;
            let inserted = transaction
                .query_opt(
                    "INSERT INTO yichen_resource.external_index_cover_refs_v2 \
                     (owner_id, module_id, module_resource_id, cache_provider, remote_provider, \
                      remote_id, cover_ref, created_at_unix_ms) \
                     SELECT e.owner_id, e.module_id, e.module_resource_id, $7, e.remote_provider, \
                            e.remote_id, $8, $9 \
                     FROM yichen_resource.external_index_entries_v2 e \
                     WHERE e.owner_id=$1 AND e.module_id=$2 AND e.module_resource_id=$3 \
                       AND e.row_revision=$4 \
                       AND e.remote_provider IS NOT DISTINCT FROM $5 AND e.remote_id=$6 \
                     ON CONFLICT (owner_id, module_id, module_resource_id) DO UPDATE SET \
                       cache_provider=EXCLUDED.cache_provider, \
                       remote_provider=EXCLUDED.remote_provider, remote_id=EXCLUDED.remote_id, \
                       cover_ref=EXCLUDED.cover_ref, created_at_unix_ms=EXCLUDED.created_at_unix_ms \
                     RETURNING module_resource_id",
                    &[
                        &owner_id,
                        &module_id,
                        &key,
                        &db_u64(*row_revision)?,
                        remote_provider,
                        remote_id,
                        &cache_provider,
                        cover_ref,
                        &db_u64(now)?,
                    ],
                )
                .map_err(|_| storage_unavailable())?;
            if inserted.is_some() {
                attached_ids.push(*module_resource_id);
            }
        }
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(attached_ids)
    }

    /// Returns every live raw-index reference for one physical provider
    /// directory. No module-status or quarantine filter is applied.
    pub fn external_index_v2_cover_refs(
        &self,
        owner_id: &str,
        cache_provider: &str,
    ) -> Result<BTreeSet<String>, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_cache_provider(cache_provider)?;
        let mut client = self.client()?;
        let rows = client
            .query(
                "SELECT DISTINCT c.cover_ref \
                 FROM yichen_resource.external_index_cover_refs_v2 c \
                 INNER JOIN yichen_resource.external_index_entries_v2 e \
                   ON e.owner_id=c.owner_id AND e.module_id=c.module_id \
                  AND e.module_resource_id=c.module_resource_id \
                 WHERE c.owner_id=$1 AND c.cache_provider=$2",
                &[&owner_id, &cache_provider],
            )
            .map_err(|_| storage_unavailable())?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<_, String>("cover_ref"))
            .collect())
    }

    pub fn external_index_v2_merge(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2MergeRequest,
    ) -> Result<ExternalIndexV2MutationResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        if request.new_name.trim().is_empty()
            || request.package_ids.len() < 2
            || request.package_ids.iter().collect::<BTreeSet<_>>().len() != request.package_ids.len()
        {
            return Err(invalid_input());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        v2_lock_module_projection(&mut transaction, owner_id, &request.module_id)?;
        let mut members = Vec::new();
        for package_id in &request.package_ids {
            let key = db_u64(*package_id)?;
            let package =
                v2_get_entry_in_transaction(&mut transaction, owner_id, &request.module_id, key)?
                    .ok_or_else(invalid_input)?;
            if package.role != ExternalIndexV2Role::Package
                || package.parent_module_resource_id.is_some()
            {
                return Err(invalid_input());
            }
            let has_members = transaction
                .query_opt(
                    "SELECT 1 FROM yichen_resource.external_index_entries_v2 \
                     WHERE owner_id=$1 AND parent_module_id=$2 AND parent_module_resource_id=$3 \
                     LIMIT 1",
                    &[&owner_id, &request.module_id, &key],
                )
                .map_err(|_| {
                    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
                })?
                .is_some();
            if has_members {
                return Err(invalid_input());
            }
            members.push(package);
        }
        let new_id = v2_allocate_id_in_transaction(&mut transaction, owner_id)?;
        let now = now_unix_ms()?;
        let source_content = ExternalIndexV2SourceContent::default();
        let user_content = ExternalIndexV2UserContent::default();
        let effective_content = v2_effective_content(&source_content, &user_content);
        let new_package = ExternalIndexV2Entry {
            module_id: request.module_id.clone(),
            module_resource_id: new_id,
            role: ExternalIndexV2Role::Package,
            resource_kind: "package".to_owned(),
            remote_provider: None,
            remote_id: format!("local:{}:{}", request.module_id, new_id),
            canonical_url: None,
            user_display_name: Some(request.new_name.trim().to_owned()),
            mechanical_name: request.new_name.trim().to_owned(),
            source_fields: json!({}),
            source_content,
            user_content,
            effective_content,
            content_is_preview: false,
            cover_ref: None,
            usage_pipeline: None,
            parent_module_resource_id: None,
            remote_status: "active".to_owned(),
            row_revision: 1,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            knowledge_indexed: None,
        };
        v2_insert_entry_in_transaction(&mut transaction, owner_id, &new_package)?;
        let mut entries = vec![new_package];
        for mut member in members {
            member.role = ExternalIndexV2Role::Item;
            member.parent_module_resource_id = Some(new_id);
            member.row_revision += 1;
            member.updated_at_unix_ms = now;
            v2_update_entry_in_transaction(&mut transaction, owner_id, &member)?;
            entries.push(member);
        }
        let changed_ids = entries
            .iter()
            .map(|entry| entry.module_resource_id)
            .collect::<Vec<_>>();
        Self::external_index_v2_project_keys(&mut transaction, owner_id, &request.module_id, &changed_ids)?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(ExternalIndexV2MutationResult { entries })
    }

    pub fn external_index_v2_split(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2SplitRequest,
    ) -> Result<ExternalIndexV2MutationResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        if request.item_ids.is_empty() {
            return Err(invalid_input());
        }
        let package_key = db_u64(request.package_module_resource_id)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        v2_lock_module_projection(&mut transaction, owner_id, &request.module_id)?;
        let package = v2_get_entry_in_transaction(
            &mut transaction,
            owner_id,
            &request.module_id,
            package_key,
        )?
        .ok_or_else(invalid_input)?;
        if package.role != ExternalIndexV2Role::Package {
            return Err(invalid_input());
        }
        let now = now_unix_ms()?;
        let mut entries = vec![package];
        for item_id in &request.item_ids {
            let key = db_u64(*item_id)?;
            let mut item =
                v2_get_entry_in_transaction(&mut transaction, owner_id, &request.module_id, key)?
                    .ok_or_else(invalid_input)?;
            if item.role != ExternalIndexV2Role::Item
                || item.parent_module_resource_id != Some(request.package_module_resource_id)
            {
                return Err(invalid_input());
            }
            item.role = ExternalIndexV2Role::Package;
            item.parent_module_resource_id = None;
            item.row_revision += 1;
            item.updated_at_unix_ms = now;
            v2_update_entry_in_transaction(&mut transaction, owner_id, &item)?;
            entries.push(item);
        }
        v2_advance_parent_revisions(
            &mut transaction, owner_id, &request.module_id, [request.package_module_resource_id],
        )?;
        entries[0] = v2_get_entry_in_transaction(
            &mut transaction, owner_id, &request.module_id, package_key,
        )?.ok_or_else(storage_integrity)?;
        let changed_ids = entries
            .iter()
            .map(|entry| entry.module_resource_id)
            .collect::<Vec<_>>();
        Self::external_index_v2_project_keys(&mut transaction, owner_id, &request.module_id, &changed_ids)?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(ExternalIndexV2MutationResult { entries })
    }

    pub fn external_index_v2_delete(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2DeleteRequest,
    ) -> Result<usize, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        let package_key = db_u64(request.module_resource_id)?;
        let expected_birth = db_u64(request.expected_created_at_unix_ms)?;
        let expected_revision = db_u64(request.expected_row_revision)?;
        if package_key == 0 || expected_birth == 0 || expected_revision == 0
            || request.expected_remote_id.is_empty() || request.expected_remote_id.chars().count() > 2_048
        {
            return Err(invalid_input());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        v2_lock_module_projection(&mut transaction, owner_id, &request.module_id)?;
        let package = transaction.query_opt(
            "SELECT role, remote_id, created_at_unix_ms, row_revision \
             FROM yichen_resource.external_index_entries_v2 \
             WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3 FOR UPDATE",
            &[&owner_id, &request.module_id, &package_key],
        ).map_err(|_| storage_unavailable())?
            .ok_or_else(|| ExternalCollectionError::new(ExternalCollectionErrorKind::NotFound))?;
        if package.get::<_, &str>("role") != "package"
            || package.get::<_, &str>("remote_id") != request.expected_remote_id
            || package.get::<_, i64>("created_at_unix_ms") != expected_birth
            || package.get::<_, i64>("row_revision") != expected_revision
        {
            return Err(ExternalCollectionError::new(ExternalCollectionErrorKind::RevisionConflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_resource.external_index_retired_ids_v2 \
                 (owner_id, module_id, module_resource_id) \
                 SELECT owner_id, module_id, module_resource_id \
                 FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND parent_module_id=$2 AND parent_module_resource_id=$3 \
                 ON CONFLICT DO NOTHING",
                &[&owner_id, &request.module_id, &package_key],
            )
            .map_err(|_| storage_unavailable())?;
        let member_count = transaction
            .execute(
                "DELETE FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND parent_module_id=$2 AND parent_module_resource_id=$3",
                &[&owner_id, &request.module_id, &package_key],
            )
            .map_err(|_| {
                ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
            })?;
        let package_count = transaction
            .execute(
                "DELETE FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
                &[&owner_id, &request.module_id, &package_key],
            )
            .map_err(|_| {
                ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
            })?;
        if package_count != 1 {
            return Err(ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity));
        }
        Self::external_index_v2_project_package_delete(&mut transaction, owner_id, &request.module_id, package_key)?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(usize::try_from(member_count)
            .unwrap_or(usize::MAX)
            .saturating_add(1))
    }

    pub fn external_index_v2_create_web_page(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2CreateWebPageRequest,
    ) -> Result<ExternalIndexV2CreateWebPageResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        v2_validate_web_url(&request.url)?;
        let import = self.external_index_v2_import(
            owner_id,
            &ExternalIndexV2ImportRequest {
                module_id: "web_page".to_owned(),
                candidates: vec![ExternalIndexV2ImportCandidate {
                    resource_kind: "web_page".to_owned(),
                    remote_provider: None,
                    remote_id: request.url.clone(),
                    canonical_url: Some(request.url.clone()),
                    mechanical_name: request
                        .display_name
                        .clone()
                        .unwrap_or_else(|| truncate_text(&request.url, 256)),
                    source_fields: json!({}),
                    usage_pipeline: ExternalIndexV2UsagePipeline::Web,
                    remote_status: "active".to_owned(),
                }],
            },
        )?;
        let entry = import
            .created
            .into_iter()
            .chain(import.existing)
            .next()
            .ok_or_else(invalid_input)?;
        Ok(ExternalIndexV2CreateWebPageResult { entry })
    }

    pub fn external_index_v2_update(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2UpdateEntryRequest,
    ) -> Result<ExternalIndexV2UpdateEntryResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        let key = db_u64(request.module_resource_id)?;
        validate_v2_user_update_request(request)?;
        let expected_revision = db_u64(request.expected_row_revision)?;
        let update_display_name = request.user_display_name.is_some();
        let user_display_name = request.user_display_name.as_deref().and_then(|value| {
            let value = value.trim();
            (!value.is_empty()).then(|| truncate_text(value, 256))
        });
        let update_user_content = request.user_content.is_some();
        let user_content = request
            .user_content
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| invalid_input())?;
        let updated_at = db_u64(now_unix_ms()?)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        v2_lock_module_projection(&mut transaction, owner_id, &request.module_id)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.external_index_entries_v2 \
                 SET user_display_name=CASE WHEN $4 THEN $5 ELSE user_display_name END, \
                     user_content_json=CASE WHEN $6 THEN ($7::text)::jsonb ELSE user_content_json END, \
                     row_revision=row_revision + 1, updated_at_unix_ms=$8 \
                 WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3 \
                   AND row_revision=$9",
                &[
                    &owner_id,
                    &request.module_id,
                    &key,
                    &update_display_name,
                    &user_display_name,
                    &update_user_content,
                    &user_content,
                    &updated_at,
                    &expected_revision,
                ],
            )
            .map_err(|_| storage_unavailable())?;
        if changed == 0 {
            let exists = transaction
                .query_opt(
                    "SELECT 1 FROM yichen_resource.external_index_entries_v2 \
                     WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
                    &[&owner_id, &request.module_id, &key],
                )
                .map_err(|_| storage_unavailable())?
                .is_some();
            return Err(ExternalCollectionError::new(if exists {
                ExternalCollectionErrorKind::RevisionConflict
            } else {
                ExternalCollectionErrorKind::NotFound
            }));
        }
        let entry =
            v2_get_entry_in_transaction(&mut transaction, owner_id, &request.module_id, key)?
                .ok_or_else(storage_integrity)?;
        let mut changed_ids = v2_advance_parent_revisions(
            &mut transaction,
            owner_id,
            &request.module_id,
            entry.parent_module_resource_id,
        )?;
        changed_ids.insert(entry.module_resource_id);
        Self::external_index_v2_project_keys(
            &mut transaction, owner_id, &request.module_id, &changed_ids.into_iter().collect::<Vec<_>>(),
        )?;
        transaction.commit().map_err(|_| storage_unavailable())?;
        Ok(ExternalIndexV2UpdateEntryResult { entry })
    }

    pub fn external_index_v2_list_import_sources(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2ImportSourcesRequest,
    ) -> Result<ExternalIndexV2ImportSourcesResult, ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(&request.module_id).map_err(v2_map_error)?;
        let mut client = self.client()?;
        let rows = client
            .query(
                "SELECT source_kind, remote_source_id, title, last_synced_at_unix_ms, reported_count \
                 FROM yichen_resource.external_import_sources_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND ($3::text IS NULL OR source_kind=$3) \
                 ORDER BY source_kind, remote_source_id",
                &[&owner_id, &request.module_id, &request.provider],
            )
            .map_err(|_| {
                ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
            })?;
        let sources = rows
            .into_iter()
            .map(|row| {
                Ok(ExternalIndexV2ImportSourceSummary {
                    source_kind: row.get("source_kind"),
                    remote_source_id: row.get("remote_source_id"),
                    title: row.get("title"),
                    last_synced_at_unix_ms: row
                        .get::<_, Option<i64>>("last_synced_at_unix_ms")
                        .map(checked_u64)
                        .transpose()?,
                    reported_count: checked_u64(row.get::<_, i64>("reported_count"))?,
                })
            })
            .collect::<Result<Vec<_>, ExternalCollectionError>>()?;
        Ok(ExternalIndexV2ImportSourcesResult {
            sources,
            imported: Vec::new(),
            skipped: Vec::new(),
        })
    }

    /// Records the playlists/folders read by one explicit import. Re-importing
    /// the same source updates its local import receipt; this never initiates a
    /// provider request by itself.
    pub fn external_index_v2_record_import_sources(
        &self,
        owner_id: &str,
        module_id: &str,
        sources: &[ExternalIndexV2ImportSourceSummary],
    ) -> Result<(), ExternalCollectionError> {
        validate_owner_id(owner_id)?;
        validate_module_id(module_id).map_err(v2_map_error)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        for source in sources {
            transaction
                .execute(
                    "INSERT INTO yichen_resource.external_import_sources_v2 \
                     (owner_id, module_id, source_kind, remote_source_id, title, last_synced_at_unix_ms, reported_count) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7) \
                     ON CONFLICT (owner_id, module_id, source_kind, remote_source_id) \
                     DO UPDATE SET title=EXCLUDED.title, \
                       last_synced_at_unix_ms=EXCLUDED.last_synced_at_unix_ms, \
                       reported_count=EXCLUDED.reported_count",
                    &[
                        &owner_id,
                        &module_id,
                        &source.source_kind,
                        &source.remote_source_id,
                        &source.title,
                        &db_u64(source.last_synced_at_unix_ms.ok_or_else(invalid_input)?)?,
                        &db_u64(source.reported_count)?,
                    ],
                )
                .map_err(|_| {
                    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
                })?;
        }
        transaction.commit().map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
        Ok(())
    }
}

fn validate_v2_user_update_request(
    request: &ExternalIndexV2UpdateEntryRequest,
) -> Result<(), ExternalCollectionError> {
    if request.expected_row_revision == 0
        || (request.user_display_name.is_none() && request.user_content.is_none())
        || request
            .user_display_name
            .as_deref()
            .is_some_and(|value| value.chars().count() > 256 || value.contains('\0'))
    {
        return Err(invalid_input());
    }
    if let Some(content) = &request.user_content {
        validate_v2_user_content(content)?;
    }
    Ok(())
}

fn validate_v2_user_content(
    content: &ExternalIndexV2UserContent,
) -> Result<(), ExternalCollectionError> {
    for (value, max_chars) in [
        (content.author.as_deref(), 1_024_usize),
        (content.description.as_deref(), 32_768_usize),
        (content.comments.as_deref(), 32_768_usize),
    ] {
        if value.is_some_and(|value| value.chars().count() > max_chars || value.contains('\0')) {
            return Err(invalid_input());
        }
    }
    let encoded = serde_json::to_vec(content).map_err(|_| invalid_input())?;
    if encoded.len() > 65_536 {
        return Err(invalid_input());
    }
    Ok(())
}

fn v2_get_entry_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
    module_resource_id: i64,
) -> Result<Option<ExternalIndexV2Entry>, ExternalCollectionError> {
    let row = transaction
        .query_opt(
            &format!(
                "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3"
            ),
            &[&owner_id, &module_id, &module_resource_id],
        )
        .map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
    row.as_ref().map(v2_row_to_entry).transpose()
}

fn v2_find_canonical_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
    canonical_url: &str,
) -> Result<Vec<ExternalIndexV2Entry>, ExternalCollectionError> {
    transaction
        .query(
            &format!(
                "SELECT {V2_ENTRY_COLUMNS} FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1 AND module_id=$2 AND canonical_url=$3 \
                 ORDER BY module_resource_id LIMIT 2 FOR UPDATE"
            ),
            &[&owner_id, &module_id, &canonical_url],
        )
        .map_err(|_| storage_unavailable())?
        .iter()
        .map(v2_row_to_entry)
        .collect()
}

fn v2_reimport_conflict_reason(
    existing: &ExternalIndexV2Entry,
    candidate: &ExternalIndexV2ImportCandidate,
) -> Option<&'static str> {
    if existing.resource_kind != candidate.resource_kind
        || existing.usage_pipeline != Some(candidate.usage_pipeline)
    {
        return Some("同一网址已属于其他资源类型，不能通过引入改变资源类型");
    }
    None
}

fn v2_replace_source_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    existing: &ExternalIndexV2Entry,
    candidate: &ExternalIndexV2ImportCandidate,
    updated_at_unix_ms: u64,
) -> Result<ExternalIndexV2Entry, ExternalCollectionError> {
    let key = db_u64(existing.module_resource_id)?;
    let expected_revision = db_u64(existing.row_revision)?;
    let changed = transaction
        .execute(
            "UPDATE yichen_resource.external_index_entries_v2 \
             SET remote_provider=$4, remote_id=$5, user_display_name=NULL, mechanical_name=$6, \
                 source_fields_json=($7::text)::jsonb, user_content_json='{}'::jsonb, \
                 remote_status=$8, row_revision=row_revision + 1, updated_at_unix_ms=$9 \
             WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3 AND row_revision=$10",
            &[
                &owner_id,
                &existing.module_id,
                &key,
                &candidate.remote_provider,
                &candidate.remote_id,
                &candidate.mechanical_name,
                &candidate.source_fields.to_string(),
                &candidate.remote_status,
                &db_u64(updated_at_unix_ms)?,
                &expected_revision,
            ],
        )
        .map_err(|_| storage_unavailable())?;
    if changed != 1 {
        return Err(ExternalCollectionError::new(
            ExternalCollectionErrorKind::RevisionConflict,
        ));
    }
    // The source payload was fully replaced. Keeping the old artwork while a
    // new cover downloads would expose mixed revisions; the blob itself is
    // left for the explicit cache cleaner.
    transaction
        .execute(
            "DELETE FROM yichen_resource.external_index_cover_refs_v2 \
             WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
            &[&owner_id, &existing.module_id, &key],
        )
        .map_err(|_| storage_unavailable())?;
    let replaced = v2_get_entry_in_transaction(transaction, owner_id, &existing.module_id, key)?
        .ok_or_else(storage_integrity)?;
    v2_repoint_logic_location_fingerprint_in_transaction(
        transaction,
        owner_id,
        existing,
        &replaced,
        updated_at_unix_ms,
    )?;
    Ok(replaced)
}

fn v2_repoint_logic_location_fingerprint_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    existing: &ExternalIndexV2Entry,
    replaced: &ExternalIndexV2Entry,
    updated_at_unix_ms: u64,
) -> Result<(), ExternalCollectionError> {
    let old_fingerprint = v2_content_fingerprint(existing);
    let new_fingerprint = v2_content_fingerprint(replaced);
    if old_fingerprint == new_fingerprint {
        return Ok(());
    }
    let location_table_exists = transaction
        .query_one(
            "SELECT to_regclass(\
                'yichen_resource.resource_logic_external_package_locations'\
             ) IS NOT NULL AS present",
            &[],
        )
        .map_err(|_| storage_unavailable())?
        .get::<_, bool>("present");
    if !location_table_exists {
        return Ok(());
    }
    crate::storage::lock_resource_logic_owner(transaction, owner_id)
        .map_err(|_| storage_unavailable())?;
    transaction
        .execute(
            "UPDATE yichen_resource.resource_logic_external_package_locations \
             SET content_fingerprint=$5, updated_at_unix_ms=$6 \
             WHERE owner_id=$1 AND external_resource_id=$2 \
               AND (module_id=$3 OR module_id IS NULL) AND content_fingerprint=$4",
            &[
                &owner_id,
                &db_u64(existing.module_resource_id)?,
                &existing.module_id,
                &old_fingerprint,
                &new_fingerprint,
                &db_u64(updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| storage_unavailable())?;
    Ok(())
}

fn v2_insert_entry_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    entry: &ExternalIndexV2Entry,
) -> Result<(), ExternalCollectionError> {
    let parent_module_id: Option<&str> = entry
        .parent_module_resource_id
        .as_ref()
        .map(|_| entry.module_id.as_str());
    transaction
        .execute(
            "INSERT INTO yichen_resource.external_index_entries_v2 \
             (owner_id, module_id, module_resource_id, role, module_resource_kind, remote_provider, \
              remote_id, canonical_url, user_display_name, mechanical_name, source_fields_json, \
              user_content_json, usage_pipeline, parent_module_id, parent_module_resource_id, remote_status, row_revision, \
              created_at_unix_ms, updated_at_unix_ms) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,($11::text)::jsonb,($12::text)::jsonb,$13,$14,$15,$16,$17,$18,$19)",
            &[
                &owner_id,
                &entry.module_id.as_str(),
                &db_u64(entry.module_resource_id)?,
                &v2_role_db(entry.role),
                &entry.resource_kind,
                &entry.remote_provider,
                &entry.remote_id,
                &entry.canonical_url,
                &entry.user_display_name,
                &entry.mechanical_name,
                &entry.source_fields.to_string(),
                &serde_json::to_string(&entry.user_content).map_err(|_| invalid_input())?,
                &entry.usage_pipeline.map(v2_pipeline_db),
                &parent_module_id,
                &entry
                    .parent_module_resource_id
                    .map(db_u64)
                    .transpose()?,
                &entry.remote_status,
                &db_u64(entry.row_revision)?,
                &db_u64(entry.created_at_unix_ms)?,
                &db_u64(entry.updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
    Ok(())
}

fn v2_aggregate_delete_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
    module_resource_id: u64,
) -> Result<(), ExternalCollectionError> {
    transaction
        .execute(
            "DELETE FROM yichen_resource.external_index_aggregate_v2 \
             WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
            &[&owner_id, &module_id, &db_u64(module_resource_id)?],
        )
        .map_err(|_| storage_unavailable())?;
    Ok(())
}

fn v2_aggregate_replace_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    entry: &ExternalIndexV2Entry,
) -> Result<(), ExternalCollectionError> {
    v2_aggregate_delete_in_transaction(
        transaction,
        owner_id,
        &entry.module_id,
        entry.module_resource_id,
    )?;
    let parent_module_id: Option<&str> = entry
        .parent_module_resource_id
        .as_ref()
        .map(|_| entry.module_id.as_str());
    transaction
        .execute(
            "INSERT INTO yichen_resource.external_index_aggregate_v2 \
             (owner_id, module_id, module_resource_id, role, module_resource_kind, remote_provider, \
              remote_id, canonical_url, user_display_name, mechanical_name, source_fields_json, \
              user_content_json, usage_pipeline, parent_module_id, parent_module_resource_id, remote_status, row_revision, \
              created_at_unix_ms, updated_at_unix_ms, content_fingerprint) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,($11::text)::jsonb,($12::text)::jsonb,$13,$14,$15,$16,$17,$18,$19,$20)",
            &[
                &owner_id,
                &entry.module_id.as_str(),
                &db_u64(entry.module_resource_id)?,
                &v2_role_db(entry.role),
                &entry.resource_kind,
                &entry.remote_provider,
                &entry.remote_id,
                &entry.canonical_url,
                &entry.user_display_name,
                &entry.mechanical_name,
                &entry.source_fields.to_string(),
                &serde_json::to_string(&entry.user_content).map_err(|_| invalid_input())?,
                &entry.usage_pipeline.map(v2_pipeline_db),
                &parent_module_id,
                &entry
                    .parent_module_resource_id
                    .map(db_u64)
                    .transpose()?,
                &entry.remote_status,
                &db_u64(entry.row_revision)?,
                &db_u64(entry.created_at_unix_ms)?,
                &db_u64(entry.updated_at_unix_ms)?,
                &v2_content_fingerprint(entry),
            ],
        )
        .map_err(|_| storage_unavailable())?;
    Ok(())
}

fn v2_storage_code(error: &ExternalCollectionError) -> &'static str {
    use ExternalCollectionErrorKind as Kind;
    match error.kind() {
        Kind::InvalidInput
        | Kind::ModuleUnavailable
        | Kind::ResourceKindUnsupported
        | Kind::ImmutableRemotePayload
        | Kind::RevisionConflict => "resource.external_index.request_invalid",
        Kind::NotFound => "resource.external_index.not_found",
        Kind::ResultTooLarge => "resource.external_index.result_too_large",
        Kind::StorageIntegrity => "resource.external_index.row_corrupt",
        Kind::StorageUnavailable => "resource.external_index.storage_failed",
        Kind::NetworkUnavailable
        | Kind::NetworkTimeout
        | Kind::NetworkResponseInvalid
        | Kind::NetworkPolicyViolation => "resource.external_index.network_failed",
    }
}

fn validate_cache_provider(value: &str) -> Result<(), ExternalCollectionError> {
    if matches!(value, "netease" | "qq" | "kugou" | "bilibili") {
        Ok(())
    } else {
        Err(invalid_input())
    }
}

fn validate_cover_attachment<'a>(
    module_id: &str,
    remote_provider: Option<&str>,
    cover_ref: &'a str,
) -> Result<&'a str, ExternalCollectionError> {
    let (cache_provider, digest) = cover_ref.split_once(':').ok_or_else(invalid_input)?;
    validate_cache_provider(cache_provider)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid_input());
    }
    let expected_provider = match (module_id, remote_provider) {
        ("netmusic_music", Some(provider @ ("netease" | "qq" | "kugou"))) => provider,
        ("bilibili", Some("bilibili") | None) => "bilibili",
        _ => return Err(invalid_input()),
    };
    if cache_provider == expected_provider {
        Ok(cache_provider)
    } else {
        Err(invalid_input())
    }
}

fn v2_update_entry_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    entry: &ExternalIndexV2Entry,
) -> Result<(), ExternalCollectionError> {
    let parent_module_id: Option<&str> = entry
        .parent_module_resource_id
        .as_ref()
        .map(|_| entry.module_id.as_str());
    transaction
        .execute(
            "UPDATE yichen_resource.external_index_entries_v2 SET \
             role=$4, remote_provider=$5, remote_id=$6, canonical_url=$7, user_display_name=$8, \
             mechanical_name=$9, source_fields_json=($10::text)::jsonb, user_content_json=($11::text)::jsonb, usage_pipeline=$12, \
             parent_module_id=$13, parent_module_resource_id=$14, remote_status=$15, \
             row_revision=$16, updated_at_unix_ms=$17 \
             WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
            &[
                &owner_id,
                &entry.module_id.as_str(),
                &db_u64(entry.module_resource_id)?,
                &v2_role_db(entry.role),
                &entry.remote_provider,
                &entry.remote_id,
                &entry.canonical_url,
                &entry.user_display_name,
                &entry.mechanical_name,
                &entry.source_fields.to_string(),
                &serde_json::to_string(&entry.user_content).map_err(|_| invalid_input())?,
                &entry.usage_pipeline.map(v2_pipeline_db),
                &parent_module_id,
                &entry.parent_module_resource_id.map(db_u64).transpose()?,
                &entry.remote_status,
                &db_u64(entry.row_revision)?,
                &db_u64(entry.updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
    Ok(())
}

const V2_INITIALIZE_OWNER_ID_POOL_SQL: &str = "UPDATE yichen_resource.external_owner_id_pools_v2 SET next_id = \
     GREATEST( \
       COALESCE((SELECT MAX(module_resource_id) + 1 \
                 FROM yichen_resource.external_index_entries_v2 \
                 WHERE owner_id=$1), 1), \
       COALESCE((SELECT MAX(module_resource_id) + 1 \
                 FROM yichen_resource.external_index_retired_ids_v2 \
                 WHERE owner_id=$1), 1) \
     ) WHERE owner_id=$1";

const V2_ALLOCATE_OWNER_ID_SQL: &str = "UPDATE yichen_resource.external_owner_id_pools_v2 \
     SET next_id = next_id + 1 WHERE owner_id=$1 \
     RETURNING next_id - 1";

fn v2_allocate_id_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
) -> Result<u64, ExternalCollectionError> {
    // Serialize allocations across modules for the same owner. The durable
    // high-water row makes normal allocation O(1); the advisory lock also
    // protects the one-time upgrade initialization.
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 92761))",
            &[&format!("v2-global-ids:{owner_id}")],
        )
        .map_err(|_| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
        })?;
    let inserted = transaction
        .query_opt(
            "INSERT INTO yichen_resource.external_owner_id_pools_v2 (owner_id, next_id) \
             VALUES ($1, 1) ON CONFLICT (owner_id) DO NOTHING RETURNING next_id",
            &[&owner_id],
        )
        .map_err(|_| storage_unavailable())?
        .is_some();
    if inserted {
        // This runs once for a new or upgraded owner. Both MAX lookups use
        // owner/id indexes and return one scalar instead of materializing the
        // full active+retired ID set in Rust.
        transaction
            .execute(V2_INITIALIZE_OWNER_ID_POOL_SQL, &[&owner_id])
            .map_err(|_| storage_unavailable())?;
    }
    let allocated: i64 = transaction
        .query_one(V2_ALLOCATE_OWNER_ID_SQL, &[&owner_id])
        .map_err(|_| storage_unavailable())?
        .get(0);
    checked_u64(allocated)
}

fn now_unix_ms() -> Result<u64, ExternalCollectionError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(0))
        .map_err(|_| ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable))
}

fn truncate_text(value: &str, max_chars: usize) -> String {
    let mut output: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        output.push('…');
    }
    output
}

#[cfg(test)]
mod v2_tests {
    use super::*;

    #[test]
    fn bilibili_multiline_description_passes_import_validation_without_losing_content() {
        let description = "First line\nSecond line\nThird line";
        let source_fields = json!({
            "bvid": "BV1aonH6KEG6",
            "title": "Example video",
            "upper": "Example creator",
            "description": description,
            "duration_seconds": 120,
            "cid": 123456,
            "pub_time_unix_ms": 1_700_000_000_000_u64,
            "cover_url": "https://i0.hdslb.com/bfs/archive/example.jpg",
        });
        validate_source_fields(&source_fields).expect("valid source fields at import gate");
        let persisted: Value = serde_json::from_slice(&serde_json::to_vec(&source_fields).unwrap()).unwrap();
        validate_source_fields(&persisted).expect("valid persisted source fields at readback gate");
        let source = v2_source_content("bilibili", &persisted);
        let effective = v2_effective_content(&source, &ExternalIndexV2UserContent::default());
        assert_eq!(source.description.as_deref(), Some(description));
        assert_eq!(effective.description.as_deref(), Some(description));
    }

    #[test]
    fn source_content_is_exact_resource_only_and_user_blank_wins() {
        let source = v2_source_content(
            "bilibili",
            &json!({"upper": "UP主", "description": "视频简介", "album_intro": "专辑简介"}),
        );
        assert_eq!(source.author.as_deref(), Some("UP主"));
        assert_eq!(source.description.as_deref(), Some("视频简介"));
        let effective = v2_effective_content(
            &source,
            &ExternalIndexV2UserContent {
                author: None,
                description: Some(String::new()),
                comments: Some("人工评论".to_owned()),
            },
        );
        assert_eq!(effective.author.as_deref(), Some("UP主"));
        assert_eq!(effective.description.as_deref(), Some(""));
        assert_eq!(effective.comments.as_deref(), Some("人工评论"));
    }

    #[test]
    fn list_content_projection_is_bounded_and_explicitly_marked() {
        let long = "说明".repeat(400);
        let source_content = ExternalIndexV2SourceContent {
            author: Some(long.clone()),
            description: Some(long.clone()),
        };
        let user_content = ExternalIndexV2UserContent {
            author: None,
            description: None,
            comments: Some(long.clone()),
        };
        let mut entry = ExternalIndexV2Entry {
            module_id: "bilibili".to_owned(),
            module_resource_id: 1,
            role: ExternalIndexV2Role::Package,
            resource_kind: "video".to_owned(),
            remote_provider: None,
            remote_id: "BV1".to_owned(),
            canonical_url: None,
            user_display_name: None,
            mechanical_name: "video".to_owned(),
            source_fields: json!({
                "description": long,
                "lyrics_lrc": "[00:00]完整歌词",
                "lyrics_tlrc": "[00:00]完整翻译歌词",
                "content": "完整文章",
                "song_id": 42,
                "media_mid": "media-1",
                "duration_seconds": 180,
                "pay_play": 0,
            }),
            effective_content: v2_effective_content(&source_content, &user_content),
            source_content,
            user_content,
            content_is_preview: false,
            cover_ref: None,
            usage_pipeline: Some(ExternalIndexV2UsagePipeline::Video),
            parent_module_resource_id: None,
            remote_status: "active".to_owned(),
            row_revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            knowledge_indexed: None,
        };
        let detail = entry.clone();
        project_v2_content_preview(&mut entry);
        assert!(entry.content_is_preview);
        assert!(
            entry
                .effective_content
                .comments
                .expect("preview projection retains comment content")
                .chars()
                .count()
                <= 513
        );
        assert_eq!(detail.source_fields["lyrics_lrc"], "[00:00]完整歌词");
        for key in ["description", "lyrics_lrc", "lyrics_tlrc", "content"] {
            assert!(entry.source_fields.get(key).is_none());
        }
        assert_eq!(entry.source_fields["song_id"], 42);
        assert_eq!(entry.source_fields["media_mid"], "media-1");
        assert_eq!(entry.source_fields["duration_seconds"], 180);
        assert_eq!(entry.source_fields["pay_play"], 0);
    }

    #[test]
    fn v2_logic_snapshot_limit_never_returns_a_truncated_success() {
        assert!(!v2_logic_snapshot_limit_exceeded(
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES,
            false,
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES,
        ));
        assert!(v2_logic_snapshot_limit_exceeded(
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES,
            true,
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES,
        ));
        assert!(v2_logic_snapshot_limit_exceeded(
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES + 1,
            false,
            V2_LOGIC_SNAPSHOT_MAX_ENTRIES,
        ));
    }

    #[test]
    fn owner_id_allocator_uses_one_time_indexed_max_then_constant_time_increment() {
        assert!(V2_INITIALIZE_OWNER_ID_POOL_SQL.contains("SELECT MAX(module_resource_id) + 1"));
        assert!(!V2_INITIALIZE_OWNER_ID_POOL_SQL.contains("UNION"));
        assert!(!V2_INITIALIZE_OWNER_ID_POOL_SQL.contains("ORDER BY"));
        assert!(V2_ALLOCATE_OWNER_ID_SQL.contains("SET next_id = next_id + 1"));
        assert!(V2_ALLOCATE_OWNER_ID_SQL.contains("RETURNING next_id - 1"));
        assert!(!V2_ALLOCATE_OWNER_ID_SQL.contains("external_index_entries_v2"));
        assert!(!V2_ALLOCATE_OWNER_ID_SQL.contains("external_index_retired_ids_v2"));
    }

    #[test]
    fn aggregate_projection_reloads_raw_rows_by_key_instead_of_trusting_snapshots() {
        assert!(V2_LOCK_MODULE_PROJECTION_SQL.contains("pg_advisory_xact_lock"));
        assert!(V2_PROJECT_KEYS_DELETE_SQL.contains("module_resource_id = ANY($3)"));
        assert!(V2_PROJECT_KEYS_READ_TAIL.contains("external_index_entries_v2"));
        assert!(V2_PROJECT_KEYS_READ_TAIL.contains("module_resource_id = ANY($3)"));
        assert!(!V2_PROJECT_KEYS_READ_TAIL.contains("external_index_aggregate_v2"));
    }

    #[test]
    fn external_search_uses_the_indexed_projection_not_arbitrary_json_scans() {
        assert!(V2_INDEXED_SEARCH_PREDICATE.contains("search_text LIKE"));
        assert!(!V2_INDEXED_SEARCH_PREDICATE.contains("source_fields_json"));
        assert!(!V2_INDEXED_SEARCH_PREDICATE.contains("::text ILIKE"));
    }

    #[test]
    fn v2_role_and_pipeline_mapping_round_trip() {
        assert_eq!(v2_role_db(ExternalIndexV2Role::Package), "package");
        assert_eq!(
            v2_role_from_db("item").expect("item"),
            ExternalIndexV2Role::Item
        );
        assert!(v2_role_from_db("collection").is_err());
        assert_eq!(
            v2_pipeline_db(ExternalIndexV2UsagePipeline::Audio),
            "external.audio"
        );
        assert_eq!(
            v2_pipeline_from_db(Some("external.video")).expect("video"),
            Some(ExternalIndexV2UsagePipeline::Video)
        );
        assert!(v2_pipeline_from_db(Some("bad")).is_err());
    }

    #[test]
    fn v2_web_url_validation_accepts_only_http_https() {
        assert!(v2_validate_web_url("https://example.com/a").is_ok());
        assert!(v2_validate_web_url("http://example.com").is_ok());
        assert!(v2_validate_web_url("ftp://example.com").is_err());
        assert!(v2_validate_web_url("example.com").is_err());
    }

    #[test]
    fn v2_content_fingerprint_ignores_user_edits_and_tracks_remote_identity() {
        let base = ExternalIndexV2Entry {
            module_id: "bilibili".to_owned(),
            module_resource_id: 7,
            role: ExternalIndexV2Role::Package,
            resource_kind: "video".to_owned(),
            remote_provider: None,
            remote_id: "BV1xx".to_owned(),
            canonical_url: Some("https://www.bilibili.com/video/BV1xx".to_owned()),
            user_display_name: Some("旧名称".to_owned()),
            mechanical_name: "旧名称".to_owned(),
            source_fields: json!({"title": "旧标题"}),
            source_content: ExternalIndexV2SourceContent::default(),
            user_content: ExternalIndexV2UserContent::default(),
            effective_content: ExternalIndexV2EffectiveContent::default(),
            content_is_preview: false,
            cover_ref: None,
            usage_pipeline: Some(ExternalIndexV2UsagePipeline::Video),
            parent_module_resource_id: None,
            remote_status: "active".to_owned(),
            row_revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            knowledge_indexed: None,
        };
        let renamed = ExternalIndexV2Entry {
            user_display_name: Some("新名称".to_owned()),
            mechanical_name: "新名称".to_owned(),
            source_fields: json!({"title": "新标题"}),
            remote_status: "private".to_owned(),
            row_revision: 5,
            updated_at_unix_ms: 9,
            ..base.clone()
        };
        assert_eq!(
            v2_content_fingerprint(&base),
            v2_content_fingerprint(&renamed),
            "rename / source fields / status must not change the content identity"
        );
        let reassigned = ExternalIndexV2Entry {
            remote_id: "BV2yy".to_owned(),
            canonical_url: Some("https://www.bilibili.com/video/BV2yy".to_owned()),
            ..base.clone()
        };
        assert_ne!(
            v2_content_fingerprint(&base),
            v2_content_fingerprint(&reassigned),
            "a reused id with a different remote object must change the fingerprint"
        );
    }

    #[test]
    fn public_v2_update_requires_a_change_but_rename_need_not_replace_content() {
        let empty = ExternalIndexV2UpdateEntryRequest {
            module_id: "bilibili".to_owned(),
            module_resource_id: 7,
            expected_row_revision: 1,
            user_display_name: None,
            user_content: None,
        };
        assert!(validate_v2_user_update_request(&empty).is_err());

        let rename = ExternalIndexV2UpdateEntryRequest {
            module_id: "bilibili".to_owned(),
            module_resource_id: 7,
            expected_row_revision: 1,
            user_display_name: Some("用户命名".to_owned()),
            user_content: None,
        };
        assert!(validate_v2_user_update_request(&rename).is_ok());
    }
}

const ENTRY_COLUMNS: &str = "external_resource_id, owner_id, module_id, entry_role,
    module_resource_kind, remote_id, canonical_url, user_display_name,
    usage_pipeline_id, account_ref, remote_status, source_fields_version,
    source_fields::text AS source_fields, row_revision, created_at_unix_ms,
    updated_at_unix_ms, last_successful_refresh_at_unix_ms,
    last_confirmed_at_unix_ms";

const PREFIXED_ENTRY_COLUMNS: &str = "e.external_resource_id, e.owner_id, e.module_id,
    e.entry_role, e.module_resource_kind, e.remote_id, e.canonical_url,
    e.user_display_name, e.usage_pipeline_id, e.account_ref, e.remote_status,
    e.source_fields_version, e.source_fields::text AS source_fields,
    e.row_revision, e.created_at_unix_ms, e.updated_at_unix_ms,
    e.last_successful_refresh_at_unix_ms, e.last_confirmed_at_unix_ms";

fn create_or_get_entry_in_transaction(
    transaction: &mut Transaction<'_>,
    request: &ExternalCollectEntryRequest,
) -> Result<ExternalCollectEntryResult, ExternalCollectionError> {
    validate_collect_entry_request(request)?;
    let registry = builtin_external_module_registry();
    let descriptor = registry
        .resource_kind(&request.module_id, &request.module_resource_kind)
        .ok_or_else(|| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::ResourceKindUnsupported)
        })?;
    let role = descriptor.role.as_db();
    let pipeline = descriptor.usage_pipeline.map(ExternalUsagePipeline::id);
    let source_fields_version = i64::from(request.source_fields_version);
    let source_fields =
        serde_json::to_string(&request.source_fields).map_err(|_| invalid_input())?;
    let now = db_u64(request.now_unix_ms)?;
    let remote_status = request.remote_status.as_db();
    let refreshed_at = request.mark_refreshed.then_some(now);
    let inserted = transaction
        .query_opt(
            &format!(
                "INSERT INTO yichen_resource.external_index_entries
                 (owner_id, module_id, entry_role, module_resource_kind, remote_id,
                  canonical_url, user_display_name, usage_pipeline_id, account_ref,
                  remote_status, source_fields_version, source_fields, row_revision,
                  created_at_unix_ms, updated_at_unix_ms,
                  last_successful_refresh_at_unix_ms, last_confirmed_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                         ($12::text)::jsonb, 1, $13, $13, $14, $13)
                 ON CONFLICT (owner_id, module_id, module_resource_kind, remote_id)
                 DO NOTHING
                 RETURNING {ENTRY_COLUMNS}"
            ),
            &[
                &request.owner_id,
                &request.module_id,
                &role,
                &request.module_resource_kind,
                &request.remote_id,
                &request.canonical_url,
                &request.initial_display_name,
                &pipeline,
                &request.account_ref,
                &remote_status,
                &source_fields_version,
                &source_fields,
                &now,
                &refreshed_at,
            ],
        )
        .map_err(|_| storage_unavailable())?;
    if let Some(row) = inserted {
        return Ok(ExternalCollectEntryResult {
            entry: parse_entry(&row)?,
            created: true,
        });
    }
    let row = transaction
        .query_one(
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM yichen_resource.external_index_entries
                 WHERE owner_id = $1 AND module_id = $2
                   AND module_resource_kind = $3 AND remote_id = $4
                 FOR UPDATE"
            ),
            &[
                &request.owner_id,
                &request.module_id,
                &request.module_resource_kind,
                &request.remote_id,
            ],
        )
        .map_err(|_| storage_unavailable())?;
    let entry = parse_entry(&row)?;
    if entry.entry_role != descriptor.role || entry.usage_pipeline != descriptor.usage_pipeline {
        return Err(storage_integrity());
    }
    Ok(ExternalCollectEntryResult {
        entry,
        created: false,
    })
}

fn validate_settings_request(
    request: &SaveExternalModuleSettingsRequest,
) -> Result<(), ExternalCollectionError> {
    validate_owner_id(&request.owner_id)?;
    let module = ensure_module(&request.module_id)?;
    validate_time(request.now_unix_ms)?;
    validate_optional_text(
        request.account_ref.as_deref(),
        EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS,
    )?;
    validate_source_fields(&request.settings)?;
    if request.settings_version != module.settings_version {
        return Err(invalid_input());
    }
    validate_registered_settings(module, &request.settings)?;
    if request.expected_revision == Some(0) {
        return Err(invalid_input());
    }
    Ok(())
}

fn validate_registered_settings(
    module: &super::ExternalModuleDescriptor,
    value: &Value,
) -> Result<(), ExternalCollectionError> {
    let settings = value.as_object().ok_or_else(invalid_input)?;
    for (key, value) in settings {
        if !module.setting_keys.contains(&key.as_str()) {
            return Err(invalid_input());
        }
        let valid = match key.as_str() {
            "danmaku_enabled" | "lyrics_enabled" => value.is_boolean(),
            "preferred_quality" => value
                .as_str()
                .is_some_and(|value| validate_text(value, 64).is_ok()),
            _ => false,
        };
        if !valid {
            return Err(invalid_input());
        }
    }
    Ok(())
}

fn ensure_module(
    module_id: &str,
) -> Result<&'static super::ExternalModuleDescriptor, ExternalCollectionError> {
    validate_text(module_id, 64)?;
    builtin_external_module_registry()
        .module(module_id)
        .ok_or_else(|| ExternalCollectionError::new(ExternalCollectionErrorKind::ModuleUnavailable))
}

fn ensure_module_enabled_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    module_id: &str,
) -> Result<(), ExternalCollectionError> {
    let row = transaction
        .query_opt(
            "SELECT enabled FROM yichen_resource.external_module_settings
             WHERE owner_id = $1 AND module_id = $2
             FOR SHARE",
            &[&owner_id, &module_id],
        )
        .map_err(|_| storage_unavailable())?;
    if let Some(row) = row {
        let enabled = row
            .try_get::<_, bool>("enabled")
            .map_err(|_| storage_integrity())?;
        if !enabled {
            return Err(ExternalCollectionError::new(
                ExternalCollectionErrorKind::ModuleUnavailable,
            ));
        }
    }
    Ok(())
}

fn parse_entry(row: &Row) -> Result<ExternalResourceEntry, ExternalCollectionError> {
    let role_value = row
        .try_get::<_, String>("entry_role")
        .map_err(|_| storage_integrity())?;
    let role = ExternalEntryRole::from_db(&role_value)?;
    let pipeline_value = row
        .try_get::<_, Option<String>>("usage_pipeline_id")
        .map_err(|_| storage_integrity())?;
    let pipeline = pipeline_value
        .as_deref()
        .map(ExternalUsagePipeline::from_db)
        .transpose()?;
    if (role == ExternalEntryRole::Collection) != pipeline.is_none() {
        return Err(storage_integrity());
    }
    let source_fields_text = row
        .try_get::<_, String>("source_fields")
        .map_err(|_| storage_integrity())?;
    let source_fields =
        serde_json::from_str::<Value>(&source_fields_text).map_err(|_| storage_integrity())?;
    validate_source_fields(&source_fields).map_err(|_| storage_integrity())?;
    let entry = ExternalResourceEntry {
        external_resource_id: checked_u64(
            row.try_get("external_resource_id")
                .map_err(|_| storage_integrity())?,
        )?,
        owner_id: row.try_get("owner_id").map_err(|_| storage_integrity())?,
        module_id: row.try_get("module_id").map_err(|_| storage_integrity())?,
        entry_role: role,
        module_resource_kind: row
            .try_get("module_resource_kind")
            .map_err(|_| storage_integrity())?,
        remote_id: row.try_get("remote_id").map_err(|_| storage_integrity())?,
        canonical_url: row
            .try_get("canonical_url")
            .map_err(|_| storage_integrity())?,
        user_display_name: row
            .try_get("user_display_name")
            .map_err(|_| storage_integrity())?,
        usage_pipeline: pipeline,
        account_ref: row
            .try_get("account_ref")
            .map_err(|_| storage_integrity())?,
        remote_status: ExternalRemoteStatus::from_db(
            &row.try_get::<_, String>("remote_status")
                .map_err(|_| storage_integrity())?,
        )?,
        source_fields_version: checked_u32(
            row.try_get("source_fields_version")
                .map_err(|_| storage_integrity())?,
        )?,
        source_fields,
        row_revision: checked_u64(
            row.try_get("row_revision")
                .map_err(|_| storage_integrity())?,
        )?,
        created_at_unix_ms: checked_u64(
            row.try_get("created_at_unix_ms")
                .map_err(|_| storage_integrity())?,
        )?,
        updated_at_unix_ms: checked_u64(
            row.try_get("updated_at_unix_ms")
                .map_err(|_| storage_integrity())?,
        )?,
        last_successful_refresh_at_unix_ms: row
            .try_get::<_, Option<i64>>("last_successful_refresh_at_unix_ms")
            .map_err(|_| storage_integrity())?
            .map(checked_u64)
            .transpose()?,
        last_confirmed_at_unix_ms: row
            .try_get::<_, Option<i64>>("last_confirmed_at_unix_ms")
            .map_err(|_| storage_integrity())?
            .map(checked_u64)
            .transpose()?,
    };
    validate_persisted_entry(&entry)?;
    Ok(entry)
}

fn validate_persisted_entry(entry: &ExternalResourceEntry) -> Result<(), ExternalCollectionError> {
    validate_collect_entry_request(&ExternalCollectEntryRequest {
        owner_id: entry.owner_id.clone(),
        module_id: entry.module_id.clone(),
        module_resource_kind: entry.module_resource_kind.clone(),
        remote_id: entry.remote_id.clone(),
        canonical_url: entry.canonical_url.clone(),
        initial_display_name: entry.user_display_name.clone(),
        account_ref: entry.account_ref.clone(),
        remote_status: entry.remote_status,
        source_fields_version: entry.source_fields_version,
        source_fields: entry.source_fields.clone(),
        mark_refreshed: entry.last_successful_refresh_at_unix_ms.is_some(),
        now_unix_ms: entry.updated_at_unix_ms,
    })
    .map_err(|_| storage_integrity())?;
    validate_id(entry.external_resource_id).map_err(|_| storage_integrity())?;
    validate_id(entry.row_revision).map_err(|_| storage_integrity())?;
    validate_time(entry.created_at_unix_ms).map_err(|_| storage_integrity())?;
    if entry.updated_at_unix_ms < entry.created_at_unix_ms {
        return Err(storage_integrity());
    }
    for timestamp in [
        entry.last_successful_refresh_at_unix_ms,
        entry.last_confirmed_at_unix_ms,
    ]
    .into_iter()
    .flatten()
    {
        validate_time(timestamp).map_err(|_| storage_integrity())?;
        if timestamp > entry.updated_at_unix_ms {
            return Err(storage_integrity());
        }
    }
    let descriptor = builtin_external_module_registry()
        .resource_kind(&entry.module_id, &entry.module_resource_kind)
        .ok_or_else(storage_integrity)?;
    if descriptor.role != entry.entry_role || descriptor.usage_pipeline != entry.usage_pipeline {
        return Err(storage_integrity());
    }
    Ok(())
}

fn parse_membership(row: &Row) -> Result<ExternalCollectionMember, ExternalCollectionError> {
    Ok(ExternalCollectionMember {
        collection_external_resource_id: checked_u64(
            row.try_get("collection_external_resource_id")
                .map_err(|_| storage_integrity())?,
        )?,
        item: parse_entry(row)?,
        position: checked_u64(row.try_get("position").map_err(|_| storage_integrity())?)?,
        remote_added_at_unix_ms: row
            .try_get::<_, Option<i64>>("remote_added_at_unix_ms")
            .map_err(|_| storage_integrity())?
            .map(checked_u64)
            .transpose()?,
        last_confirmed_at_unix_ms: checked_u64(
            row.try_get("membership_last_confirmed_at_unix_ms")
                .map_err(|_| storage_integrity())?,
        )?,
    })
}

fn parse_settings(row: &Row) -> Result<ExternalModuleSettingsRecord, ExternalCollectionError> {
    let settings_text = row
        .try_get::<_, String>("settings")
        .map_err(|_| storage_integrity())?;
    let settings =
        serde_json::from_str::<Value>(&settings_text).map_err(|_| storage_integrity())?;
    validate_source_fields(&settings).map_err(|_| storage_integrity())?;
    let value = ExternalModuleSettingsRecord {
        owner_id: row.try_get("owner_id").map_err(|_| storage_integrity())?,
        module_id: row.try_get("module_id").map_err(|_| storage_integrity())?,
        enabled: row.try_get("enabled").map_err(|_| storage_integrity())?,
        settings_version: checked_u32(
            row.try_get("settings_version")
                .map_err(|_| storage_integrity())?,
        )?,
        settings,
        account_ref: row
            .try_get("account_ref")
            .map_err(|_| storage_integrity())?,
        row_revision: checked_u64(
            row.try_get("row_revision")
                .map_err(|_| storage_integrity())?,
        )?,
        last_error_code: row
            .try_get("last_error_code")
            .map_err(|_| storage_integrity())?,
        updated_at_unix_ms: checked_u64(
            row.try_get("updated_at_unix_ms")
                .map_err(|_| storage_integrity())?,
        )?,
    };
    validate_owner_id(&value.owner_id).map_err(|_| storage_integrity())?;
    validate_optional_text(
        value.account_ref.as_deref(),
        EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS,
    )
    .map_err(|_| storage_integrity())?;
    validate_optional_text(value.last_error_code.as_deref(), 128)
        .map_err(|_| storage_integrity())?;
    validate_id(value.row_revision).map_err(|_| storage_integrity())?;
    validate_time(value.updated_at_unix_ms).map_err(|_| storage_integrity())?;
    let module = ensure_module(&value.module_id).map_err(|_| storage_integrity())?;
    if value.settings_version != module.settings_version {
        return Err(storage_integrity());
    }
    validate_registered_settings(module, &value.settings).map_err(|_| storage_integrity())?;
    Ok(value)
}

fn storage_unavailable() -> ExternalCollectionError {
    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageUnavailable)
}

fn storage_integrity() -> ExternalCollectionError {
    ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_set_is_independent_from_local_catalog_and_uses_simple_identity() {
        let migrations = external_collection_migration_set().expect("migration set");
        assert_eq!(
            migrations.module().as_str(),
            "yichen.resource.externalcollection"
        );
        assert_eq!(migrations.migrations().len(), 9);
        assert!(
            EXTERNAL_COLLECTION_MIGRATION_SQL
                .contains("external_resource_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY")
        );
        assert!(
            EXTERNAL_COLLECTION_MIGRATION_SQL
                .contains("UNIQUE (owner_id, module_id, module_resource_kind, remote_id)")
        );
        assert!(!EXTERNAL_COLLECTION_MIGRATION_SQL.contains("yichen_resource.identities"));
        assert!(!EXTERNAL_COLLECTION_MIGRATION_SQL.contains("yichen_resource.catalogs"));
        assert!(!EXTERNAL_COLLECTION_MIGRATION_SQL.contains("sha256"));
        assert!(
            EXTERNAL_INDEX_V2_MIGRATION_SQL.contains("yichen_resource.external_index_entries_v2")
        );
        assert!(
            EXTERNAL_INDEX_V2_MIGRATION_SQL.contains("yichen_resource.external_import_sources_v2")
        );
        assert!(!EXTERNAL_INDEX_V2_MIGRATION_SQL.contains("yichen_resource.identities"));
        assert!(!EXTERNAL_INDEX_V2_MIGRATION_SQL.contains("yichen_resource.catalogs"));
        assert!(EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL.contains("_yichen_v2_global_ids"));
        assert!(EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL.contains("external_index_entries_v2"));
        assert!(
            EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL
                .contains("yichen_resource.external_index_module_state_v2")
        );
        assert!(
            EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL
                .contains("yichen_resource.external_index_aggregate_v2")
        );
        assert!(
            EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL
                .contains("yichen_resource.external_index_quarantine_v2")
        );
        assert!(
            EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL
                .contains("external_index_entries_v2_clear_quarantine")
        );
        assert!(EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL.contains("external_owner_id_pools_v2"));
        assert!(
            EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL
                .contains("external_index_entries_v2_owner_global_id")
        );
        assert!(
            EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL
                .contains("CREATE EXTENSION IF NOT EXISTS pg_trgm")
        );
        assert!(EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL.contains("gin_trgm_ops"));
        assert!(EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL.contains("'folder_path'"));
        assert!(
            EXTERNAL_INDEX_V2_SCALE_MIGRATION_SQL
                .contains("external_index_aggregate_v2_owner_global_id")
        );
        assert!(EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL.contains("external_index_cover_refs_v2"));
        assert!(
            EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL
                .contains("external_index_cover_refs_v2_insert_only")
        );
        assert!(
            EXTERNAL_INDEX_V2_COVER_REF_MIGRATION_SQL
                .contains("external_index_entries_v2_remote_payload_immutable")
        );
        assert!(EXTERNAL_INDEX_V2_USER_CONTENT_MIGRATION_SQL.contains("user_content_json jsonb"));
        assert!(
            EXTERNAL_INDEX_V2_USER_CONTENT_MIGRATION_SQL
                .contains("external_index_entries_v2_user_content_shape")
        );
        assert!(EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL.contains(
            "DROP INDEX IF EXISTS yichen_resource.external_index_entries_v2_remote_identity"
        ));
        assert!(
            EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL
                .contains("external_index_entries_v2_canonical_url")
        );
        assert!(
            EXTERNAL_INDEX_V2_REIMPORT_MIGRATION_SQL.contains(
                "DROP TRIGGER IF EXISTS external_index_entries_v2_remote_payload_immutable"
            )
        );
        assert!(V2_LOCK_IMPORT_SCOPE_SQL.contains("pg_advisory_xact_lock"));
        for historical_sql in [
            EXTERNAL_INDEX_V2_MIGRATION_SQL,
            EXTERNAL_INDEX_V2_GLOBAL_IDS_MIGRATION_SQL,
            EXTERNAL_INDEX_V2_AGGREGATE_MIGRATION_SQL,
            EXTERNAL_INDEX_V2_QUARANTINE_MIGRATION_SQL,
        ] {
            assert!(!historical_sql.contains("external_owner_id_pools_v2"));
            assert!(!historical_sql.contains("gin_trgm_ops"));
        }
    }

    #[test]
    fn cover_attachment_accepts_only_canonical_remote_scope() {
        let digest = "a".repeat(64);
        assert_eq!(
            validate_cover_attachment(
                "netmusic_music",
                Some("netease"),
                &format!("netease:{digest}"),
            ),
            Ok("netease")
        );
        assert_eq!(
            validate_cover_attachment("bilibili", None, &format!("bilibili:{digest}"),),
            Ok("bilibili")
        );
        assert!(
            validate_cover_attachment("netmusic_music", Some("qq"), &format!("netease:{digest}"),)
                .is_err()
        );
    }

    #[test]
    fn settings_reject_secret_material_and_unknown_modules() {
        let valid = SaveExternalModuleSettingsRequest {
            owner_id: "owner-a".to_owned(),
            module_id: "bilibili".to_owned(),
            enabled: true,
            settings_version: 1,
            settings: json!({"danmaku_enabled": true, "preferred_quality": "1080p"}),
            account_ref: Some("account-ref-a".to_owned()),
            expected_revision: None,
            now_unix_ms: 100,
        };
        assert!(validate_settings_request(&valid).is_ok());

        let secret = SaveExternalModuleSettingsRequest {
            settings: json!({"cookie": "secret"}),
            ..valid.clone()
        };
        assert!(validate_settings_request(&secret).is_err());

        let unregistered_setting = SaveExternalModuleSettingsRequest {
            settings: json!({"future_option": true}),
            ..valid
        };
        assert!(validate_settings_request(&unregistered_setting).is_err());

        let wrong_type = SaveExternalModuleSettingsRequest {
            settings: json!({"danmaku_enabled": "yes"}),
            ..unregistered_setting.clone()
        };
        assert!(validate_settings_request(&wrong_type).is_err());

        let unknown = SaveExternalModuleSettingsRequest {
            module_id: "future_plugin".to_owned(),
            settings: json!({}),
            ..wrong_type
        };
        assert!(validate_settings_request(&unknown).is_err());
    }
}
