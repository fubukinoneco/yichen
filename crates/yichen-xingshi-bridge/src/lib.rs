#![forbid(unsafe_code)]

use std::fmt;
use std::sync::Mutex;

use postgres::{Client, GenericClient, Row};
use yichen_contracts::{
    ResourceBoundaryKind, ResourceIndexAuthorizationBatch, ResourceIndexAuthorizationMode,
    ResourceIndexAuthorizationStatus, ResourceLocalFacts, XingshiResourceFactSubmission,
    XingshiResourceIndexClaimRequest, XingshiResourceIndexCompletion, XingshiResourceIndexRecord,
    XingshiResourceIndexStatus, XingshiResourceVirtualFolder, XingshiResourceVirtualMembership,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

mod authorization;
mod explorer;
mod knowledge;
mod knowledge_authorization;
mod knowledge_query;
mod resource_knowledge;

pub use yichen_contracts::{
    RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION, RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION,
    XingshiKnowledgeMaterialCompletion, XingshiKnowledgeMaterialCompletionProbe,
    XingshiKnowledgeMaterialEntryInput, XingshiKnowledgeMaterialEntryListRequest,
    XingshiKnowledgeMaterialEntryListResult, XingshiKnowledgeMaterialEntryRecord,
    XingshiKnowledgeMaterialIngestRequest, XingshiKnowledgeMaterialIngestResult,
    XingshiKnowledgeMaterialSourceKind, XingshiKnowledgeSearchHit, XingshiKnowledgeSearchMode,
    XingshiKnowledgeSearchRequest, XingshiKnowledgeSearchResult, XingshiKnowledgeSearchWeights,
};

pub use authorization::{
    ResourceIndexAuthorizationError, ResourceIndexAuthorizationErrorKind,
    ResourceIndexAuthorizationPlanner,
};
pub use explorer::{resource_explorer_list_definition, resource_explorer_tree_definition};
pub use knowledge::{
    PostgresXingshiKnowledgeStore, XingshiKnowledgeError, XingshiKnowledgeErrorKind,
    xingshi_knowledge_migration_set,
};
pub use knowledge_authorization::{
    AuthorizedKnowledgeReviewError, KnowledgeReviewAuthorizationError,
    KnowledgeReviewAuthorizationErrorKind, KnowledgeReviewAuthorizationGate,
    KnowledgeReviewGrantSource, KnowledgeReviewGrantSummary,
};
pub use knowledge_query::{knowledge_base_definition, pending_knowledge_definition};
pub use resource_knowledge::{XINGSHI_LOCAL_SEMANTIC_BACKEND, XINGSHI_LOCAL_VECTOR_BACKEND};

const MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_xingshi;

CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_index_entries (
    record_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id text NOT NULL,
    resource_id bigint NOT NULL CHECK (resource_id > 0),
    credential_ref text NOT NULL CHECK (length(credential_ref) = 64),
    credential_revision bigint NOT NULL CHECK (credential_revision > 0),
    display_name text NOT NULL CHECK (length(display_name) BETWEEN 1 AND 255),
    resource_kind text NOT NULL CHECK (resource_kind IN ('single_file', 'directory', 'multiple_entries', 'archive', 'virtual')),
    primary_entry_ref text NOT NULL CHECK (length(primary_entry_ref) BETWEEN 1 AND 1024),
    file_facts jsonb NOT NULL CHECK (jsonb_typeof(file_facts) = 'object'),
    effective_modified_at_unix_ms bigint,
    index_status text NOT NULL CHECK (index_status IN ('pending_index', 'indexing', 'indexed', 'update_required', 'updating', 'failed', 'unavailable')),
    indexed_at_unix_ms bigint,
    indexed_revision bigint,
    index_output_refs jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(index_output_refs) = 'array'),
    index_cache_summary jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(index_cache_summary) = 'object'),
    update_reason text,
    last_index_run_id text,
    last_error_code text,
    extensions jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(extensions) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE (workspace_id, resource_id),
    CHECK ((indexed_at_unix_ms IS NULL) = (indexed_revision IS NULL)),
    CHECK (index_status <> 'indexed' OR indexed_at_unix_ms IS NOT NULL)
);

CREATE INDEX IF NOT EXISTS resource_index_status_lookup
ON yichen_xingshi.resource_index_entries(workspace_id, index_status, resource_id);

CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_virtual_folders (
    folder_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id text NOT NULL,
    parent_folder_id bigint,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE (workspace_id, folder_id),
    FOREIGN KEY (workspace_id, parent_folder_id)
        REFERENCES yichen_xingshi.resource_virtual_folders(workspace_id, folder_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS resource_virtual_folder_sibling_name
ON yichen_xingshi.resource_virtual_folders(
    workspace_id,
    COALESCE(parent_folder_id, 0),
    lower(name)
);

CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_virtual_memberships (
    workspace_id text NOT NULL,
    resource_id bigint NOT NULL,
    folder_id bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (workspace_id, resource_id),
    FOREIGN KEY (workspace_id, resource_id)
        REFERENCES yichen_xingshi.resource_index_entries(workspace_id, resource_id),
    FOREIGN KEY (workspace_id, folder_id)
        REFERENCES yichen_xingshi.resource_virtual_folders(workspace_id, folder_id)
);
"#;

const AUTHORIZATION_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_index_authorization_batches (
    batch_id text PRIMARY KEY,
    workspace_id text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('user_confirmed_batch', 'llm_delegated_batch')),
    status text NOT NULL CHECK (status IN ('authorized', 'consuming', 'completed', 'cancelled', 'expired')),
    resource_count bigint NOT NULL CHECK (resource_count > 0 AND resource_count <= 10000),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0)
);

CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_index_authorization_items (
    batch_id text NOT NULL REFERENCES yichen_xingshi.resource_index_authorization_batches(batch_id),
    workspace_id text NOT NULL,
    resource_id bigint NOT NULL,
    consumed boolean NOT NULL DEFAULT false,
    PRIMARY KEY (batch_id, resource_id),
    FOREIGN KEY (workspace_id, resource_id)
        REFERENCES yichen_xingshi.resource_index_entries(workspace_id, resource_id)
);

CREATE INDEX IF NOT EXISTS resource_index_authorization_active
ON yichen_xingshi.resource_index_authorization_batches(workspace_id, status, expires_at_unix_ms);
"#;

pub fn xingshi_resource_migration_set() -> Result<MigrationSet, XingshiResourceError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.resource")
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?,
        vec![
            MigrationDefinition::new(1, MIGRATION_SQL)
                .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?,
            MigrationDefinition::new(2, AUTHORIZATION_MIGRATION_SQL)
                .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?,
        ],
    )
    .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))
}

pub trait XingshiResourceFactPort {
    fn submit_local_facts(
        &self,
        submission: &XingshiResourceFactSubmission,
    ) -> Result<XingshiResourceIndexRecord, XingshiResourceError>;
}

pub struct PostgresXingshiResourceStore {
    client: Mutex<Client>,
}

impl PostgresXingshiResourceStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn resource(
        &self,
        workspace_id: &str,
        resource_id: u64,
    ) -> Result<Option<XingshiResourceIndexRecord>, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        let resource_id = db_positive(resource_id)?;
        self.client()?
            .query_opt(
                &format!(
                    "{} WHERE workspace_id = $1 AND resource_id = $2",
                    resource_select()
                ),
                &[&workspace_id, &resource_id],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .map(|row| parse_resource(&row))
            .transpose()
    }

    pub fn create_folder(
        &self,
        workspace_id: &str,
        parent_folder_id: Option<u64>,
        name: &str,
        now_unix_ms: u64,
    ) -> Result<XingshiResourceVirtualFolder, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        validate_folder_name(name)?;
        let parent = optional_db_positive(parent_folder_id)?;
        let now = db_positive(now_unix_ms)?;
        let row = self
            .client()?
            .query_one(
                "INSERT INTO yichen_xingshi.resource_virtual_folders
                 (workspace_id, parent_folder_id, name, created_at_unix_ms, updated_at_unix_ms, revision)
                 VALUES ($1, $2, $3, $4, $4, 1)
                 RETURNING folder_id, workspace_id, parent_folder_id, name, revision",
                &[&workspace_id, &parent, &name, &now],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::FolderConflict))?;
        parse_folder(&row)
    }

    pub fn move_folder(
        &self,
        workspace_id: &str,
        folder_id: u64,
        expected_revision: u64,
        parent_folder_id: Option<u64>,
        now_unix_ms: u64,
    ) -> Result<XingshiResourceVirtualFolder, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        if parent_folder_id == Some(folder_id) {
            return Err(bridge_error(XingshiResourceErrorKind::FolderCycle));
        }
        let folder = db_positive(folder_id)?;
        let expected = db_positive(expected_revision)?;
        let parent = optional_db_positive(parent_folder_id)?;
        let now = db_positive(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        if let Some(parent) = parent {
            let cycle = transaction
                .query_one(
                    "WITH RECURSIVE descendants AS (
                       SELECT folder_id FROM yichen_xingshi.resource_virtual_folders
                       WHERE workspace_id = $1 AND parent_folder_id = $2
                       UNION ALL
                       SELECT child.folder_id FROM yichen_xingshi.resource_virtual_folders child
                       JOIN descendants parent_node ON child.parent_folder_id = parent_node.folder_id
                       WHERE child.workspace_id = $1
                     )
                     SELECT EXISTS(SELECT 1 FROM descendants WHERE folder_id = $3)",
                    &[&workspace_id, &folder, &parent],
                )
                .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
                .get::<_, bool>(0);
            if cycle {
                return Err(bridge_error(XingshiResourceErrorKind::FolderCycle));
            }
        }
        let row = transaction
            .query_opt(
                "UPDATE yichen_xingshi.resource_virtual_folders
                 SET parent_folder_id = $4, updated_at_unix_ms = $5, revision = revision + 1
                 WHERE workspace_id = $1 AND folder_id = $2 AND revision = $3
                 RETURNING folder_id, workspace_id, parent_folder_id, name, revision",
                &[&workspace_id, &folder, &expected, &parent, &now],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::FolderConflict))?
            .ok_or_else(|| bridge_error(XingshiResourceErrorKind::RevisionConflict))?;
        let parsed = parse_folder(&row)?;
        transaction
            .commit()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        Ok(parsed)
    }

    pub fn assign_primary_folder(
        &self,
        workspace_id: &str,
        resource_id: u64,
        folder_id: u64,
        expected_revision: Option<u64>,
        now_unix_ms: u64,
    ) -> Result<XingshiResourceVirtualMembership, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        let resource = db_positive(resource_id)?;
        let folder = db_positive(folder_id)?;
        let now = db_positive(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let row = if let Some(expected_revision) = expected_revision {
            let expected = db_positive(expected_revision)?;
            transaction
                .query_opt(
                    "UPDATE yichen_xingshi.resource_virtual_memberships
                     SET folder_id = $4, updated_at_unix_ms = $5, revision = revision + 1
                     WHERE workspace_id = $1 AND resource_id = $2 AND revision = $3
                     RETURNING workspace_id, resource_id, folder_id, revision",
                    &[&workspace_id, &resource, &expected, &folder, &now],
                )
                .map_err(|_| bridge_error(XingshiResourceErrorKind::FolderConflict))?
                .ok_or_else(|| bridge_error(XingshiResourceErrorKind::RevisionConflict))?
        } else {
            transaction
                .query_one(
                    "INSERT INTO yichen_xingshi.resource_virtual_memberships
                     (workspace_id, resource_id, folder_id, updated_at_unix_ms, revision)
                     VALUES ($1, $2, $3, $4, 1)
                     RETURNING workspace_id, resource_id, folder_id, revision",
                    &[&workspace_id, &resource, &folder, &now],
                )
                .map_err(|_| bridge_error(XingshiResourceErrorKind::FolderConflict))?
        };
        let membership = parse_membership(&row)?;
        transaction
            .commit()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        Ok(membership)
    }

    pub fn submit_local_fact_batch(
        &self,
        submissions: &[XingshiResourceFactSubmission],
    ) -> Result<Vec<XingshiResourceIndexRecord>, XingshiResourceError> {
        if submissions.is_empty()
            || submissions.len() > 10_000
            || submissions
                .windows(2)
                .any(|pair| pair[0].resource_id >= pair[1].resource_id)
            || submissions
                .iter()
                .any(|submission| submission.workspace_id != submissions[0].workspace_id)
        {
            return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
        }
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let mut records = Vec::with_capacity(submissions.len());
        for submission in submissions {
            records.push(submit_one(&mut transaction, submission)?);
        }
        transaction
            .commit()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        Ok(records)
    }

    pub fn verify_resource_ids(
        &self,
        workspace_id: &str,
        resource_ids: &[u64],
    ) -> Result<(), XingshiResourceError> {
        validate_identifier(workspace_id)?;
        if resource_ids.is_empty()
            || resource_ids.len() > 10_000
            || resource_ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
        }
        let ids = resource_ids
            .iter()
            .copied()
            .map(db_positive)
            .collect::<Result<Vec<_>, _>>()?;
        let count = self
            .client()?
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.resource_index_entries
                 WHERE workspace_id = $1 AND resource_id = ANY($2)",
                &[&workspace_id, &ids],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .get::<_, i64>(0);
        if usize::try_from(count).ok() != Some(resource_ids.len()) {
            return Err(bridge_error(XingshiResourceErrorKind::ResourceNotFound));
        }
        Ok(())
    }

    pub fn create_authorization_batch(
        &self,
        batch_id: &str,
        workspace_id: &str,
        mode: ResourceIndexAuthorizationMode,
        resource_ids: &[u64],
        created_at_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ResourceIndexAuthorizationBatch, XingshiResourceError> {
        validate_identifier(batch_id)?;
        self.verify_resource_ids(workspace_id, resource_ids)?;
        if expires_at_unix_ms <= created_at_unix_ms {
            return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
        }
        let ids = resource_ids
            .iter()
            .copied()
            .map(db_positive)
            .collect::<Result<Vec<_>, _>>()?;
        let created = db_positive(created_at_unix_ms)?;
        let expires = db_positive(expires_at_unix_ms)?;
        let count = db_positive(resource_ids.len() as u64)?;
        let mode = authorization_mode(mode);
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let row = transaction
            .query_one(
                "INSERT INTO yichen_xingshi.resource_index_authorization_batches
                 (batch_id, workspace_id, mode, status, resource_count,
                  created_at_unix_ms, expires_at_unix_ms, updated_at_unix_ms, revision)
                 VALUES ($1, $2, $3, 'authorized', $4, $5, $6, $5, 1)
                 RETURNING batch_id, workspace_id, mode, status, resource_count,
                           created_at_unix_ms, expires_at_unix_ms, revision",
                &[&batch_id, &workspace_id, &mode, &count, &created, &expires],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::AuthorizationConflict))?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.resource_index_authorization_items
                 (batch_id, workspace_id, resource_id, consumed)
                 SELECT $1, $2, resource_id, false FROM unnest($3::bigint[]) AS resource_id",
                &[&batch_id, &workspace_id, &ids],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::AuthorizationConflict))?;
        let batch = parse_authorization_batch(&row)?;
        transaction
            .commit()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        Ok(batch)
    }

    pub fn authorization_batch(
        &self,
        batch_id: &str,
        workspace_id: &str,
    ) -> Result<Option<ResourceIndexAuthorizationBatch>, XingshiResourceError> {
        validate_identifier(batch_id)?;
        validate_identifier(workspace_id)?;
        self.client()?
            .query_opt(
                "SELECT batch_id, workspace_id, mode, status, resource_count,
                        created_at_unix_ms, expires_at_unix_ms, revision
                 FROM yichen_xingshi.resource_index_authorization_batches
                 WHERE batch_id = $1 AND workspace_id = $2",
                &[&batch_id, &workspace_id],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .map(|row| parse_authorization_batch(&row))
            .transpose()
    }

    pub fn authorization_resource_ids(
        &self,
        batch_id: &str,
        workspace_id: &str,
    ) -> Result<Vec<u64>, XingshiResourceError> {
        validate_identifier(batch_id)?;
        validate_identifier(workspace_id)?;
        self.client()?
            .query(
                "SELECT resource_id
                 FROM yichen_xingshi.resource_index_authorization_items
                 WHERE batch_id = $1 AND workspace_id = $2
                 ORDER BY resource_id",
                &[&batch_id, &workspace_id],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .iter()
            .map(|row| row_u64(row, "resource_id"))
            .collect()
    }

    pub fn claim_authorized_index_resource(
        &self,
        request: &XingshiResourceIndexClaimRequest,
    ) -> Result<Option<XingshiResourceIndexRecord>, XingshiResourceError> {
        request
            .validate()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let now = db_positive(request.claimed_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let batch = transaction
            .query_opt(
                "SELECT status, expires_at_unix_ms
                 FROM yichen_xingshi.resource_index_authorization_batches
                 WHERE batch_id=$1 AND workspace_id=$2 FOR UPDATE",
                &[&request.authorization_batch_id, &request.workspace_id],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .ok_or_else(|| bridge_error(XingshiResourceErrorKind::AuthorizationConflict))?;
        let status: String = batch.get("status");
        let expires_at: i64 = batch.get("expires_at_unix_ms");
        if expires_at <= now || !matches!(status.as_str(), "authorized" | "consuming") {
            if expires_at <= now && matches!(status.as_str(), "authorized" | "consuming") {
                transaction
                    .execute(
                        "UPDATE yichen_xingshi.resource_index_authorization_batches
                         SET status='expired', updated_at_unix_ms=$3, revision=revision+1
                         WHERE batch_id=$1 AND workspace_id=$2",
                        &[&request.authorization_batch_id, &request.workspace_id, &now],
                    )
                    .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
                transaction
                    .commit()
                    .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
            }
            return Err(bridge_error(
                XingshiResourceErrorKind::AuthorizationConflict,
            ));
        }
        let item = transaction
            .query_opt(
                "SELECT item.resource_id
                 FROM yichen_xingshi.resource_index_authorization_items item
                 JOIN yichen_xingshi.resource_index_entries resource
                   ON resource.workspace_id=item.workspace_id
                  AND resource.resource_id=item.resource_id
                 WHERE item.batch_id=$1 AND item.workspace_id=$2 AND item.consumed=false
                   AND resource.index_status IN ('pending_index','update_required','failed')
                 ORDER BY item.resource_id FOR UPDATE OF item SKIP LOCKED LIMIT 1",
                &[&request.authorization_batch_id, &request.workspace_id],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let Some(item) = item else {
            transaction
                .execute(
                    "UPDATE yichen_xingshi.resource_index_authorization_batches
                     SET status='completed', updated_at_unix_ms=$3, revision=revision+1
                     WHERE batch_id=$1 AND workspace_id=$2 AND status IN ('authorized','consuming')",
                    &[&request.authorization_batch_id, &request.workspace_id, &now],
                )
                .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
            transaction
                .commit()
                .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
            return Ok(None);
        };
        let resource_id: i64 = item.get("resource_id");
        transaction
            .execute(
                "UPDATE yichen_xingshi.resource_index_authorization_items
                 SET consumed=true WHERE batch_id=$1 AND workspace_id=$2 AND resource_id=$3",
                &[
                    &request.authorization_batch_id,
                    &request.workspace_id,
                    &resource_id,
                ],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.resource_index_authorization_batches
                 SET status=CASE WHEN EXISTS(
                       SELECT 1 FROM yichen_xingshi.resource_index_authorization_items
                       WHERE batch_id=$1 AND consumed=false
                     ) THEN 'consuming' ELSE 'completed' END,
                     updated_at_unix_ms=$3, revision=revision+1
                 WHERE batch_id=$1 AND workspace_id=$2",
                &[&request.authorization_batch_id, &request.workspace_id, &now],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let row = transaction
            .query_one(
                &format!(
                    "UPDATE yichen_xingshi.resource_index_entries
                     SET index_status=CASE WHEN index_status='update_required'
                                           THEN 'updating' ELSE 'indexing' END,
                         last_index_run_id=$3, last_error_code=NULL,
                         updated_at_unix_ms=$4, revision=revision+1
                     WHERE workspace_id=$1 AND resource_id=$2
                     RETURNING {}",
                    resource_columns()
                ),
                &[&request.workspace_id, &resource_id, &request.run_id, &now],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        let record = parse_resource(&row)?;
        transaction
            .commit()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?;
        Ok(Some(record))
    }

    pub fn complete_index(
        &self,
        completion: &XingshiResourceIndexCompletion,
    ) -> Result<XingshiResourceIndexRecord, XingshiResourceError> {
        completion
            .validate()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let resource = db_positive(completion.resource_id)?;
        let expected = db_positive(completion.expected_revision)?;
        let credential_revision = db_positive(completion.credential_revision)?;
        let indexed_at = db_positive(completion.indexed_at_unix_ms)?;
        let facts = serde_json::to_string(&completion.local_facts)
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let refs = serde_json::to_string(&completion.index_output_refs)
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let summary = serde_json::to_string(&completion.index_cache_summary)
            .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
        let row = self
            .client()?
            .query_opt(
                &format!(
                    "UPDATE yichen_xingshi.resource_index_entries
                     SET credential_revision=$5, file_facts=($6::text)::jsonb,
                         effective_modified_at_unix_ms=$7,
                         index_output_refs=($8::text)::jsonb,
                         index_cache_summary=($9::text)::jsonb,
                         index_status='indexed', indexed_at_unix_ms=$10,
                         indexed_revision=$5, update_reason=NULL, last_error_code=NULL,
                         updated_at_unix_ms=$10, revision=revision+1
                     WHERE workspace_id=$1 AND resource_id=$2 AND revision=$3
                       AND index_status IN ('indexing','updating') AND last_index_run_id=$4
                       AND EXISTS(
                         SELECT 1 FROM yichen_xingshi.resource_index_authorization_items
                         WHERE batch_id=$11 AND workspace_id=$1 AND resource_id=$2 AND consumed=true
                       )
                     RETURNING {}",
                    resource_columns()
                ),
                &[
                    &completion.workspace_id,
                    &resource,
                    &expected,
                    &completion.run_id,
                    &credential_revision,
                    &facts,
                    &optional_db_positive(completion.local_facts.effective_modified_at_unix_ms)?,
                    &refs,
                    &summary,
                    &indexed_at,
                    &completion.authorization_batch_id,
                ],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .ok_or_else(|| bridge_error(XingshiResourceErrorKind::RevisionConflict))?;
        parse_resource(&row)
    }

    pub fn fail_index(
        &self,
        workspace_id: &str,
        resource_id: u64,
        expected_revision: u64,
        run_id: &str,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<XingshiResourceIndexRecord, XingshiResourceError> {
        validate_identifier(workspace_id)?;
        validate_identifier(run_id)?;
        validate_identifier(error_code)?;
        let resource = db_positive(resource_id)?;
        let expected = db_positive(expected_revision)?;
        let now = db_positive(now_unix_ms)?;
        let row = self
            .client()?
            .query_opt(
                &format!(
                    "UPDATE yichen_xingshi.resource_index_entries
                     SET index_status='failed', last_error_code=$5,
                         updated_at_unix_ms=$6, revision=revision+1
                     WHERE workspace_id=$1 AND resource_id=$2 AND revision=$3
                       AND index_status IN ('indexing','updating') AND last_index_run_id=$4
                     RETURNING {}",
                    resource_columns()
                ),
                &[
                    &workspace_id,
                    &resource,
                    &expected,
                    &run_id,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
            .ok_or_else(|| bridge_error(XingshiResourceErrorKind::RevisionConflict))?;
        parse_resource(&row)
    }

    pub fn expire_authorization_batches(
        &self,
        now_unix_ms: u64,
    ) -> Result<u64, XingshiResourceError> {
        let now = db_positive(now_unix_ms)?;
        self.client()?
            .execute(
                "UPDATE yichen_xingshi.resource_index_authorization_batches
                 SET status = 'expired', updated_at_unix_ms = $1, revision = revision + 1
                 WHERE status IN ('authorized', 'consuming') AND expires_at_unix_ms <= $1",
                &[&now],
            )
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))
    }

    fn client(&self) -> Result<std::sync::MutexGuard<'_, Client>, XingshiResourceError> {
        self.client
            .lock()
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))
    }
}

impl XingshiResourceFactPort for PostgresXingshiResourceStore {
    fn submit_local_facts(
        &self,
        submission: &XingshiResourceFactSubmission,
    ) -> Result<XingshiResourceIndexRecord, XingshiResourceError> {
        submit_one(&mut *self.client()?, submission)
    }
}

fn submit_one(
    client: &mut impl GenericClient,
    submission: &XingshiResourceFactSubmission,
) -> Result<XingshiResourceIndexRecord, XingshiResourceError> {
    submission
        .validate()
        .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
    let resource_id = db_positive(submission.resource_id)?;
    let credential_revision = db_positive(submission.credential_revision)?;
    let effective_modified =
        optional_db_positive(submission.local_facts.effective_modified_at_unix_ms)?;
    let submitted_at = db_positive(submission.submitted_at_unix_ms)?;
    let facts = serde_json::to_string(&submission.local_facts)
        .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
    let output_refs = serde_json::to_string(&submission.index_output_refs)
        .map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))?;
    let kind = boundary_kind(submission.resource_kind);
    let sql = format!(
        "INSERT INTO yichen_xingshi.resource_index_entries
         (workspace_id, resource_id, credential_ref, credential_revision, display_name,
          resource_kind, primary_entry_ref, file_facts, effective_modified_at_unix_ms,
          index_output_refs, index_status, created_at_unix_ms, updated_at_unix_ms, revision)
         VALUES ($1, $2, $3, $4, $5, $6, $7, ($8::text)::jsonb, $9,
                 ($10::text)::jsonb, 'pending_index', $11, $11, 1)
         ON CONFLICT (workspace_id, resource_id) DO UPDATE SET
          credential_ref = EXCLUDED.credential_ref,
          credential_revision = EXCLUDED.credential_revision,
          display_name = EXCLUDED.display_name,
          resource_kind = EXCLUDED.resource_kind,
          primary_entry_ref = EXCLUDED.primary_entry_ref,
          file_facts = EXCLUDED.file_facts,
          effective_modified_at_unix_ms = EXCLUDED.effective_modified_at_unix_ms,
          index_output_refs = EXCLUDED.index_output_refs,
          index_status = CASE
            WHEN yichen_xingshi.resource_index_entries.index_status = 'indexed'
             AND EXCLUDED.effective_modified_at_unix_ms > yichen_xingshi.resource_index_entries.indexed_at_unix_ms
            THEN 'update_required'
            ELSE yichen_xingshi.resource_index_entries.index_status
          END,
          update_reason = CASE
            WHEN yichen_xingshi.resource_index_entries.index_status = 'indexed'
             AND EXCLUDED.effective_modified_at_unix_ms > yichen_xingshi.resource_index_entries.indexed_at_unix_ms
            THEN 'resource_modified'
            ELSE yichen_xingshi.resource_index_entries.update_reason
          END,
          updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
          revision = yichen_xingshi.resource_index_entries.revision + 1
         WHERE EXCLUDED.credential_revision > yichen_xingshi.resource_index_entries.credential_revision
            OR (EXCLUDED.credential_revision = yichen_xingshi.resource_index_entries.credential_revision
                AND EXCLUDED.updated_at_unix_ms >= yichen_xingshi.resource_index_entries.updated_at_unix_ms)
         RETURNING {}",
        resource_columns()
    );
    let row = client
        .query_opt(
            &sql,
            &[
                &submission.workspace_id,
                &resource_id,
                &submission.credential_ref,
                &credential_revision,
                &submission.display_name,
                &kind,
                &submission.primary_entry_ref,
                &facts,
                &effective_modified,
                &output_refs,
                &submitted_at,
            ],
        )
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageUnavailable))?
        .ok_or_else(|| bridge_error(XingshiResourceErrorKind::StaleFacts))?;
    parse_resource(&row)
}

fn resource_select() -> &'static str {
    "SELECT record_id, workspace_id, resource_id, credential_ref, credential_revision,
     display_name, resource_kind, primary_entry_ref, file_facts::text AS file_facts,
     index_output_refs::text AS index_output_refs,
     effective_modified_at_unix_ms, index_status, indexed_at_unix_ms, indexed_revision,
     revision, updated_at_unix_ms FROM yichen_xingshi.resource_index_entries"
}

fn resource_columns() -> &'static str {
    "record_id, workspace_id, resource_id, credential_ref, credential_revision,
     display_name, resource_kind, primary_entry_ref, file_facts::text AS file_facts,
     index_output_refs::text AS index_output_refs,
     effective_modified_at_unix_ms, index_status, indexed_at_unix_ms, indexed_revision,
     revision, updated_at_unix_ms"
}

fn parse_resource(row: &Row) -> Result<XingshiResourceIndexRecord, XingshiResourceError> {
    let local_facts =
        serde_json::from_str::<ResourceLocalFacts>(&row.get::<_, String>("file_facts"))
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    let index_output_refs =
        serde_json::from_str::<Vec<String>>(&row.get::<_, String>("index_output_refs"))
            .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    let record = XingshiResourceIndexRecord {
        record_id: row_u64(row, "record_id")?,
        workspace_id: row.get("workspace_id"),
        credential_ref: row.get("credential_ref"),
        resource_id: row_u64(row, "resource_id")?,
        credential_revision: row_u64(row, "credential_revision")?,
        display_name: row.get("display_name"),
        resource_kind: parse_boundary_kind(&row.get::<_, String>("resource_kind"))?,
        primary_entry_ref: row.get("primary_entry_ref"),
        local_facts,
        index_output_refs,
        effective_modified_at_unix_ms: row_optional_u64(row, "effective_modified_at_unix_ms")?,
        index_status: parse_status(&row.get::<_, String>("index_status"))?,
        indexed_at_unix_ms: row_optional_u64(row, "indexed_at_unix_ms")?,
        indexed_revision: row_optional_u64(row, "indexed_revision")?,
        revision: row_u64(row, "revision")?,
        updated_at_unix_ms: row_u64(row, "updated_at_unix_ms")?,
    };
    record
        .validate()
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    Ok(record)
}

fn parse_folder(row: &Row) -> Result<XingshiResourceVirtualFolder, XingshiResourceError> {
    let folder = XingshiResourceVirtualFolder {
        folder_id: row_u64(row, "folder_id")?,
        workspace_id: row.get("workspace_id"),
        parent_folder_id: row_optional_u64(row, "parent_folder_id")?,
        name: row.get("name"),
        revision: row_u64(row, "revision")?,
    };
    folder
        .validate()
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    Ok(folder)
}

fn parse_membership(row: &Row) -> Result<XingshiResourceVirtualMembership, XingshiResourceError> {
    let membership = XingshiResourceVirtualMembership {
        workspace_id: row.get("workspace_id"),
        resource_id: row_u64(row, "resource_id")?,
        folder_id: row_u64(row, "folder_id")?,
        revision: row_u64(row, "revision")?,
    };
    membership
        .validate()
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    Ok(membership)
}

fn parse_authorization_batch(
    row: &Row,
) -> Result<ResourceIndexAuthorizationBatch, XingshiResourceError> {
    let mode = match row.get::<_, String>("mode").as_str() {
        "user_confirmed_batch" => ResourceIndexAuthorizationMode::UserConfirmedBatch,
        "llm_delegated_batch" => ResourceIndexAuthorizationMode::LlmDelegatedBatch,
        _ => return Err(bridge_error(XingshiResourceErrorKind::StorageIntegrity)),
    };
    let status = match row.get::<_, String>("status").as_str() {
        "authorized" => ResourceIndexAuthorizationStatus::Authorized,
        "consuming" => ResourceIndexAuthorizationStatus::Consuming,
        "completed" => ResourceIndexAuthorizationStatus::Completed,
        "cancelled" => ResourceIndexAuthorizationStatus::Cancelled,
        "expired" => ResourceIndexAuthorizationStatus::Expired,
        _ => return Err(bridge_error(XingshiResourceErrorKind::StorageIntegrity)),
    };
    let batch = ResourceIndexAuthorizationBatch {
        batch_id: row.get("batch_id"),
        workspace_id: row.get("workspace_id"),
        mode,
        status,
        resource_count: row_u64(row, "resource_count")?,
        created_at_unix_ms: row_u64(row, "created_at_unix_ms")?,
        expires_at_unix_ms: row_u64(row, "expires_at_unix_ms")?,
        revision: row_u64(row, "revision")?,
    };
    batch
        .validate()
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))?;
    Ok(batch)
}

const fn boundary_kind(kind: ResourceBoundaryKind) -> &'static str {
    match kind {
        ResourceBoundaryKind::SingleFile => "single_file",
        ResourceBoundaryKind::Directory => "directory",
        ResourceBoundaryKind::MultipleEntries => "multiple_entries",
        ResourceBoundaryKind::Archive => "archive",
        ResourceBoundaryKind::Virtual => "virtual",
    }
}

const fn authorization_mode(mode: ResourceIndexAuthorizationMode) -> &'static str {
    match mode {
        ResourceIndexAuthorizationMode::UserConfirmedBatch => "user_confirmed_batch",
        ResourceIndexAuthorizationMode::LlmDelegatedBatch => "llm_delegated_batch",
    }
}

fn parse_boundary_kind(value: &str) -> Result<ResourceBoundaryKind, XingshiResourceError> {
    match value {
        "single_file" => Ok(ResourceBoundaryKind::SingleFile),
        "directory" => Ok(ResourceBoundaryKind::Directory),
        "multiple_entries" => Ok(ResourceBoundaryKind::MultipleEntries),
        "archive" => Ok(ResourceBoundaryKind::Archive),
        "virtual" => Ok(ResourceBoundaryKind::Virtual),
        _ => Err(bridge_error(XingshiResourceErrorKind::StorageIntegrity)),
    }
}

fn parse_status(value: &str) -> Result<XingshiResourceIndexStatus, XingshiResourceError> {
    match value {
        "pending_index" => Ok(XingshiResourceIndexStatus::PendingIndex),
        "indexing" => Ok(XingshiResourceIndexStatus::Indexing),
        "indexed" => Ok(XingshiResourceIndexStatus::Indexed),
        "update_required" => Ok(XingshiResourceIndexStatus::UpdateRequired),
        "updating" => Ok(XingshiResourceIndexStatus::Updating),
        "failed" => Ok(XingshiResourceIndexStatus::Failed),
        "unavailable" => Ok(XingshiResourceIndexStatus::Unavailable),
        _ => Err(bridge_error(XingshiResourceErrorKind::StorageIntegrity)),
    }
}

fn validate_identifier(value: &str) -> Result<(), XingshiResourceError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_folder_name(value: &str) -> Result<(), XingshiResourceError> {
    if value.trim().is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
    }
    Ok(())
}

fn db_positive(value: u64) -> Result<i64, XingshiResourceError> {
    if value == 0 {
        return Err(bridge_error(XingshiResourceErrorKind::InvalidInput));
    }
    i64::try_from(value).map_err(|_| bridge_error(XingshiResourceErrorKind::InvalidInput))
}

fn optional_db_positive(value: Option<u64>) -> Result<Option<i64>, XingshiResourceError> {
    value.map(db_positive).transpose()
}

fn row_u64(row: &Row, field: &str) -> Result<u64, XingshiResourceError> {
    u64::try_from(row.get::<_, i64>(field))
        .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))
}

fn row_optional_u64(row: &Row, field: &str) -> Result<Option<u64>, XingshiResourceError> {
    row.get::<_, Option<i64>>(field)
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| bridge_error(XingshiResourceErrorKind::StorageIntegrity))
        })
        .transpose()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XingshiResourceErrorKind {
    InvalidInput,
    StaleFacts,
    RevisionConflict,
    FolderConflict,
    FolderCycle,
    StorageUnavailable,
    StorageIntegrity,
    QueryTooBroad,
    ResourceNotFound,
    AuthorizationConflict,
}

pub struct XingshiResourceError {
    kind: XingshiResourceErrorKind,
}

impl XingshiResourceError {
    #[must_use]
    pub const fn kind(&self) -> XingshiResourceErrorKind {
        self.kind
    }
}

impl fmt::Debug for XingshiResourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("XingshiResourceError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for XingshiResourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen Xingshi resource error: {:?}", self.kind)
    }
}

impl std::error::Error for XingshiResourceError {}

const fn bridge_error(kind: XingshiResourceErrorKind) -> XingshiResourceError {
    XingshiResourceError { kind }
}
