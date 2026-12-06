use std::collections::BTreeSet;
use std::fmt;
use std::sync::Mutex;

use postgres::{Client, GenericClient, Row};
use serde_json::Value;
use yichen_contracts::{
    XingshiKnowledgeRecord, XingshiKnowledgeReviewAction, XingshiKnowledgeReviewBatchRequest,
    XingshiKnowledgeReviewBatchResult, XingshiKnowledgeReviewOutcome, XingshiKnowledgeSourceKind,
    XingshiKnowledgeSubmission, XingshiPendingKnowledgeRecord, XingshiPendingKnowledgeStatus,
    XingshiPendingKnowledgeSubmission,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

const KNOWLEDGE_MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_xingshi;

CREATE TABLE IF NOT EXISTS yichen_xingshi.pending_knowledge (
    pending_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id text NOT NULL,
    candidate_key text NOT NULL CHECK (length(candidate_key) BETWEEN 1 AND 256),
    title text CHECK (title IS NULL OR length(title) BETWEEN 1 AND 512),
    content_text text NOT NULL CHECK (length(content_text) BETWEEN 1 AND 1048576),
    content_payload jsonb NOT NULL CHECK (jsonb_typeof(content_payload) = 'object'),
    source_kind text NOT NULL CHECK (source_kind IN ('memory', 'resource', 'resource_index', 'resource_parse', 'user', 'network')),
    source_ref text NOT NULL CHECK (length(source_ref) BETWEEN 1 AND 256),
    source_detail jsonb NOT NULL CHECK (jsonb_typeof(source_detail) = 'object'),
    resource_id bigint,
    credential_revision bigint,
    content_anchor text CHECK (content_anchor IS NULL OR length(content_anchor) BETWEEN 1 AND 1024),
    material_refs jsonb NOT NULL CHECK (jsonb_typeof(material_refs) = 'array'),
    task_id text,
    run_id text,
    review_status text NOT NULL CHECK (review_status IN ('pending', 'approved', 'rejected')),
    extensions jsonb NOT NULL CHECK (jsonb_typeof(extensions) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE (workspace_id, candidate_key),
    CHECK ((resource_id IS NULL) = (credential_revision IS NULL)),
    CHECK ((source_kind IN ('resource', 'resource_index', 'resource_parse')) = (resource_id IS NOT NULL)),
    FOREIGN KEY (workspace_id, resource_id)
        REFERENCES yichen_xingshi.resource_index_entries(workspace_id, resource_id)
);

CREATE INDEX IF NOT EXISTS pending_knowledge_review_lookup
ON yichen_xingshi.pending_knowledge(workspace_id, review_status, pending_id);
CREATE INDEX IF NOT EXISTS pending_knowledge_resource_lookup
ON yichen_xingshi.pending_knowledge(workspace_id, resource_id, pending_id)
WHERE resource_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS yichen_xingshi.knowledge_base (
    knowledge_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id text NOT NULL,
    stable_key text NOT NULL CHECK (length(stable_key) BETWEEN 1 AND 256),
    title text NOT NULL CHECK (length(title) BETWEEN 1 AND 512),
    content_text text NOT NULL CHECK (length(content_text) BETWEEN 1 AND 1048576),
    content_payload jsonb NOT NULL CHECK (jsonb_typeof(content_payload) = 'object'),
    source_refs jsonb NOT NULL CHECK (jsonb_typeof(source_refs) = 'array'),
    tags jsonb NOT NULL CHECK (jsonb_typeof(tags) = 'array'),
    extensions jsonb NOT NULL CHECK (jsonb_typeof(extensions) = 'object'),
    version bigint NOT NULL CHECK (version > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE (workspace_id, stable_key)
);
CREATE INDEX IF NOT EXISTS knowledge_base_title_lookup
ON yichen_xingshi.knowledge_base(workspace_id, lower(title), knowledge_id);
"#;

const KNOWLEDGE_SOURCE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_xingshi.pending_knowledge
    DROP CONSTRAINT IF EXISTS pending_knowledge_source_kind_check;
ALTER TABLE yichen_xingshi.pending_knowledge
    ADD CONSTRAINT pending_knowledge_source_kind_check
    CHECK (source_kind IN ('memory', 'resource', 'resource_index', 'resource_parse', 'user', 'network'));
ALTER TABLE yichen_xingshi.pending_knowledge
    DROP CONSTRAINT IF EXISTS pending_knowledge_check1;
ALTER TABLE yichen_xingshi.pending_knowledge
    DROP CONSTRAINT IF EXISTS pending_knowledge_resource_context_check;
ALTER TABLE yichen_xingshi.pending_knowledge
    ADD CONSTRAINT pending_knowledge_resource_context_check
    CHECK ((source_kind IN ('resource', 'resource_index', 'resource_parse')) = (resource_id IS NOT NULL));
"#;

const RESOURCE_KNOWLEDGE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_xingshi.knowledge_base
    ADD COLUMN material_source_kind text,
    ADD COLUMN material_source_key text,
    ADD COLUMN material_source_revision text,
    ADD COLUMN resource_id bigint,
    ADD COLUMN item_id text,
    ADD COLUMN knowledge_version bigint,
    ADD COLUMN node_key text,
    ADD COLUMN parent_node_key text,
    ADD COLUMN ordinal bigint,
    ADD COLUMN category text,
    ADD COLUMN node_type text,
    ADD COLUMN summary text,
    ADD COLUMN attributes jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN source_locator jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN search_text text NOT NULL DEFAULT '',
    ADD COLUMN semantic_terms jsonb NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN feature_vector real[] NOT NULL DEFAULT ARRAY[]::real[],
    ADD COLUMN vector_basis text NOT NULL DEFAULT 'none';

ALTER TABLE yichen_xingshi.knowledge_base
    ADD CONSTRAINT knowledge_base_material_shape_check CHECK (
        (material_source_kind IS NULL AND material_source_key IS NULL
         AND material_source_revision IS NULL AND resource_id IS NULL AND item_id IS NULL
         AND knowledge_version IS NULL AND node_key IS NULL AND ordinal IS NULL
         AND category IS NULL AND node_type IS NULL)
        OR
        (material_source_kind IS NOT NULL
         AND material_source_kind IN ('local_resource', 'local_item', 'external_item')
         AND material_source_key IS NOT NULL
         AND length(material_source_key) BETWEEN 1 AND 256
         AND material_source_revision IS NOT NULL
         AND length(material_source_revision) BETWEEN 1 AND 256
         AND knowledge_version IS NOT NULL AND knowledge_version > 0
         AND node_key IS NOT NULL AND length(node_key) BETWEEN 1 AND 256
         AND ordinal IS NOT NULL AND ordinal >= 0
         AND category IS NOT NULL AND length(category) BETWEEN 1 AND 128
         AND node_type IS NOT NULL AND length(node_type) BETWEEN 1 AND 128
         AND array_length(feature_vector, 1) = 256
         AND vector_basis = 'local_feature_hash_256_v1'
         AND (
            (material_source_kind = 'local_resource' AND resource_id IS NOT NULL
                AND resource_id > 0 AND item_id IS NULL)
            OR (material_source_kind = 'local_item' AND resource_id IS NOT NULL
                AND resource_id > 0 AND item_id IS NOT NULL
                AND length(item_id) BETWEEN 1 AND 256)
            OR (material_source_kind = 'external_item' AND resource_id IS NULL AND item_id IS NULL)
         ))
    ),
    ADD CONSTRAINT knowledge_base_attributes_object_check
        CHECK (jsonb_typeof(attributes) = 'object'),
    ADD CONSTRAINT knowledge_base_source_locator_object_check
        CHECK (jsonb_typeof(source_locator) = 'object'),
    ADD CONSTRAINT knowledge_base_semantic_terms_array_check
        CHECK (jsonb_typeof(semantic_terms) = 'array'),
    ADD FOREIGN KEY (workspace_id, resource_id)
        REFERENCES yichen_xingshi.resource_index_entries(workspace_id, resource_id);

CREATE UNIQUE INDEX knowledge_base_material_node_version
ON yichen_xingshi.knowledge_base(
    workspace_id, material_source_key, knowledge_version, node_key
);

ALTER TABLE yichen_xingshi.knowledge_base
    ADD CONSTRAINT knowledge_base_material_parent_fk
    FOREIGN KEY (workspace_id, material_source_key, knowledge_version, parent_node_key)
    REFERENCES yichen_xingshi.knowledge_base(
        workspace_id, material_source_key, knowledge_version, node_key
    ) DEFERRABLE INITIALLY DEFERRED;

CREATE UNIQUE INDEX knowledge_base_material_sibling_order
ON yichen_xingshi.knowledge_base(
    workspace_id, material_source_key, knowledge_version,
    COALESCE(parent_node_key, ''), ordinal
)
WHERE material_source_key IS NOT NULL;

CREATE INDEX knowledge_base_material_order
ON yichen_xingshi.knowledge_base(
    workspace_id, material_source_key, knowledge_version, parent_node_key, ordinal, knowledge_id
)
WHERE material_source_key IS NOT NULL;

CREATE TABLE yichen_xingshi.knowledge_material_heads (
    workspace_id text NOT NULL,
    source_kind text NOT NULL CHECK (source_kind IN ('local_resource', 'local_item', 'external_item')),
    source_key text NOT NULL CHECK (length(source_key) BETWEEN 1 AND 256),
    source_revision text NOT NULL CHECK (length(source_revision) BETWEEN 1 AND 256),
    resource_id bigint,
    item_id text,
    credential_revision bigint,
    knowledge_version bigint NOT NULL CHECK (knowledge_version > 0),
    source_sha256 text NOT NULL CHECK (length(source_sha256) = 64),
    cleaned_copy_ref text NOT NULL CHECK (length(cleaned_copy_ref) BETWEEN 1 AND 4096),
    category text NOT NULL CHECK (length(category) BETWEEN 1 AND 128),
    ingest_id text NOT NULL CHECK (length(ingest_id) BETWEEN 1 AND 256),
    ingest_digest text NOT NULL CHECK (length(ingest_digest) = 64),
    entry_count bigint NOT NULL CHECK (entry_count > 0 AND entry_count <= 10000),
    indexed_at_unix_ms bigint NOT NULL CHECK (indexed_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, source_key),
    UNIQUE (workspace_id, ingest_id),
    CHECK (
        (source_kind = 'local_resource' AND resource_id IS NOT NULL AND resource_id > 0
         AND item_id IS NULL AND credential_revision IS NOT NULL AND credential_revision > 0)
        OR (source_kind = 'local_item' AND resource_id IS NOT NULL AND resource_id > 0
            AND item_id IS NOT NULL AND length(item_id) BETWEEN 1 AND 256
            AND credential_revision IS NOT NULL AND credential_revision > 0)
        OR (source_kind = 'external_item' AND resource_id IS NULL AND item_id IS NULL
            AND credential_revision IS NULL)
    ),
    FOREIGN KEY (workspace_id, resource_id)
        REFERENCES yichen_xingshi.resource_index_entries(workspace_id, resource_id)
);

CREATE INDEX knowledge_material_resource_projection
ON yichen_xingshi.knowledge_material_heads(workspace_id, resource_id, item_id)
WHERE resource_id IS NOT NULL;
"#;

const RESOURCE_KNOWLEDGE_SEARCH_MIGRATION_SQL: &str = r#"
CREATE INDEX knowledge_base_material_semantic_terms
ON yichen_xingshi.knowledge_base USING GIN (semantic_terms)
WHERE material_source_key IS NOT NULL;
"#;

// Resource database documents are package-owned and can exist before the
// independent fact-index projection reaches Xingshi. The disposable query
// cache therefore must not be lifecycle-coupled to resource_index_entries.
const RESOURCE_DATABASE_CACHE_INDEPENDENCE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_xingshi.knowledge_base
    DROP CONSTRAINT IF EXISTS knowledge_base_workspace_id_resource_id_fkey;
ALTER TABLE yichen_xingshi.knowledge_material_heads
    DROP CONSTRAINT IF EXISTS knowledge_material_heads_workspace_id_resource_id_fkey;
"#;

pub fn xingshi_knowledge_migration_set() -> Result<MigrationSet, XingshiKnowledgeError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.knowledge")
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
        vec![
            MigrationDefinition::new(1, KNOWLEDGE_MIGRATION_SQL)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
            MigrationDefinition::new(2, KNOWLEDGE_SOURCE_MIGRATION_SQL)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
            MigrationDefinition::new(3, RESOURCE_KNOWLEDGE_MIGRATION_SQL)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
            MigrationDefinition::new(4, RESOURCE_KNOWLEDGE_SEARCH_MIGRATION_SQL)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
            MigrationDefinition::new(5, RESOURCE_DATABASE_CACHE_INDEPENDENCE_MIGRATION_SQL)
                .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?,
        ],
    )
    .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}

pub struct PostgresXingshiKnowledgeStore {
    client: Mutex<Client>,
}

impl PostgresXingshiKnowledgeStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn submit_pending(
        &self,
        submission: &XingshiPendingKnowledgeSubmission,
    ) -> Result<XingshiPendingKnowledgeRecord, XingshiKnowledgeError> {
        submission
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let resource_id = optional_db_positive(submission.resource_id)?;
        let credential_revision = optional_db_positive(submission.credential_revision)?;
        let submitted = db_positive(submission.submitted_at_unix_ms)?;
        let source_kind = source_kind(submission.source_kind);
        let content_payload = serde_json::to_string(&submission.content_payload)
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let source_detail = serde_json::to_string(&submission.source_detail)
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let material_refs = serde_json::to_string(&submission.material_refs)
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let extensions = serde_json::to_string(&submission.extensions)
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let inserted = transaction
            .query_opt(
                "INSERT INTO yichen_xingshi.pending_knowledge
             (workspace_id, candidate_key, title, content_text, content_payload,
              source_kind, source_ref, source_detail, resource_id, credential_revision,
              content_anchor, material_refs, task_id, run_id, review_status, extensions,
              created_at_unix_ms, updated_at_unix_ms, revision)
             VALUES ($1,$2,$3,$4,($5::text)::jsonb,$6,$7,($8::text)::jsonb,$9,$10,$11,
                     ($12::text)::jsonb,$13,$14,'pending',($15::text)::jsonb,$16,$16,1)
             ON CONFLICT (workspace_id, candidate_key) DO NOTHING RETURNING
             pending_id,workspace_id,candidate_key,title,content_text,
             content_payload::text AS content_payload,source_kind,source_ref,
             source_detail::text AS source_detail,resource_id,credential_revision,content_anchor,
             material_refs::text AS material_refs,task_id,run_id,review_status,
             extensions::text AS extensions,created_at_unix_ms,updated_at_unix_ms,revision",
                &[
                    &submission.workspace_id,
                    &submission.candidate_key,
                    &submission.title,
                    &submission.content_text,
                    &content_payload,
                    &source_kind,
                    &submission.source_ref,
                    &source_detail,
                    &resource_id,
                    &credential_revision,
                    &submission.content_anchor,
                    &material_refs,
                    &submission.task_id,
                    &submission.run_id,
                    &extensions,
                    &submitted,
                ],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let record = if let Some(row) = inserted {
            parse_pending(&row)?
        } else {
            let row = transaction
                .query_one(
                    "SELECT pending_id,workspace_id,candidate_key,title,content_text,
                     content_payload::text AS content_payload,source_kind,source_ref,
                     source_detail::text AS source_detail,resource_id,credential_revision,content_anchor,
                     material_refs::text AS material_refs,task_id,run_id,review_status,
                     extensions::text AS extensions,created_at_unix_ms,updated_at_unix_ms,revision
                     FROM yichen_xingshi.pending_knowledge
                 WHERE workspace_id=$1 AND candidate_key=$2",
                    &[&submission.workspace_id, &submission.candidate_key],
                )
                .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
            let existing = parse_pending(&row)?;
            if !pending_matches(&existing, submission) {
                return Err(error(XingshiKnowledgeErrorKind::IdempotencyConflict));
            }
            existing
        };
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok(record)
    }

    pub fn pending(
        &self,
        workspace_id: &str,
        pending_id: u64,
    ) -> Result<Option<XingshiPendingKnowledgeRecord>, XingshiKnowledgeError> {
        validate_identifier(workspace_id)?;
        let pending_id = db_positive(pending_id)?;
        self.client()?
            .query_opt(
                "SELECT pending_id,workspace_id,candidate_key,title,content_text,
             content_payload::text AS content_payload,source_kind,source_ref,
             source_detail::text AS source_detail,resource_id,credential_revision,content_anchor,
             material_refs::text AS material_refs,task_id,run_id,review_status,
             extensions::text AS extensions,created_at_unix_ms,updated_at_unix_ms,revision
             FROM yichen_xingshi.pending_knowledge WHERE workspace_id=$1 AND pending_id=$2",
                &[&workspace_id, &pending_id],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .map(|row| parse_pending(&row))
            .transpose()
    }

    pub fn knowledge(
        &self,
        workspace_id: &str,
        knowledge_id: u64,
    ) -> Result<Option<XingshiKnowledgeRecord>, XingshiKnowledgeError> {
        validate_identifier(workspace_id)?;
        let knowledge_id = db_positive(knowledge_id)?;
        self.client()?
            .query_opt(
                "SELECT knowledge_id,workspace_id,stable_key,title,content_text,
             content_payload::text AS content_payload,source_refs::text AS source_refs,
             tags::text AS tags,extensions::text AS extensions,version,
             created_at_unix_ms,updated_at_unix_ms,revision
             FROM yichen_xingshi.knowledge_base WHERE workspace_id=$1 AND knowledge_id=$2",
                &[&workspace_id, &knowledge_id],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .map(|row| parse_knowledge(&row))
            .transpose()
    }

    pub fn approve_pending(
        &self,
        pending_id: u64,
        expected_revision: u64,
        submission: &XingshiKnowledgeSubmission,
        now_unix_ms: u64,
    ) -> Result<(XingshiPendingKnowledgeRecord, XingshiKnowledgeRecord), XingshiKnowledgeError>
    {
        submission
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let pending_db = db_positive(pending_id)?;
        let expected = db_positive(expected_revision)?;
        let now = db_positive(now_unix_ms)?;
        if submission.submitted_at_unix_ms != now_unix_ms
            || !submission
                .source_refs
                .contains(&format!("pending-{pending_id}"))
        {
            return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
        }
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        transaction
            .query_opt(
                "SELECT pending_id FROM yichen_xingshi.pending_knowledge
             WHERE workspace_id=$1 AND pending_id=$2 AND review_status='pending' AND revision=$3
             FOR UPDATE",
                &[&submission.workspace_id, &pending_db, &expected],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(XingshiKnowledgeErrorKind::RevisionConflict))?;
        let knowledge = insert_knowledge(&mut transaction, submission)?;
        let row = transaction
            .query_one(
                "UPDATE yichen_xingshi.pending_knowledge
             SET review_status='approved', updated_at_unix_ms=$4, revision=revision+1
             WHERE workspace_id=$1 AND pending_id=$2 AND revision=$3 RETURNING
             pending_id,workspace_id,candidate_key,title,content_text,
             content_payload::text AS content_payload,source_kind,source_ref,
             source_detail::text AS source_detail,resource_id,credential_revision,content_anchor,
             material_refs::text AS material_refs,task_id,run_id,review_status,
             extensions::text AS extensions,created_at_unix_ms,updated_at_unix_ms,revision",
                &[&submission.workspace_id, &pending_db, &expected, &now],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::RevisionConflict))?;
        let pending = parse_pending(&row)?;
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok((pending, knowledge))
    }

    pub fn reject_pending(
        &self,
        workspace_id: &str,
        pending_id: u64,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<XingshiPendingKnowledgeRecord, XingshiKnowledgeError> {
        validate_identifier(workspace_id)?;
        let row = self
            .client()?
            .query_opt(
                "UPDATE yichen_xingshi.pending_knowledge
             SET review_status='rejected', updated_at_unix_ms=$4, revision=revision+1
             WHERE workspace_id=$1 AND pending_id=$2 AND review_status='pending' AND revision=$3
             RETURNING pending_id,workspace_id,candidate_key,title,content_text,
             content_payload::text AS content_payload,source_kind,source_ref,
             source_detail::text AS source_detail,resource_id,credential_revision,content_anchor,
             material_refs::text AS material_refs,task_id,run_id,review_status,
             extensions::text AS extensions,created_at_unix_ms,updated_at_unix_ms,revision",
                &[
                    &workspace_id,
                    &db_positive(pending_id)?,
                    &db_positive(expected_revision)?,
                    &db_positive(now_unix_ms)?,
                ],
            )
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(XingshiKnowledgeErrorKind::RevisionConflict))?;
        parse_pending(&row)
    }

    pub fn review_batch(
        &self,
        request: &XingshiKnowledgeReviewBatchRequest,
    ) -> Result<XingshiKnowledgeReviewBatchResult, XingshiKnowledgeError> {
        request
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
        let now = db_positive(request.reviewed_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        let mut outcomes = Vec::with_capacity(request.items.len());
        for item in &request.items {
            let pending_id = db_positive(item.pending_id)?;
            let expected_revision = db_positive(item.expected_revision)?;
            let row = transaction
                .query_opt(
                    "SELECT pending_id,workspace_id,candidate_key,title,content_text,
                     content_payload::text AS content_payload,source_kind,source_ref,
                     source_detail::text AS source_detail,resource_id,credential_revision,
                     content_anchor,material_refs::text AS material_refs,task_id,run_id,
                     review_status,extensions::text AS extensions,created_at_unix_ms,
                     updated_at_unix_ms,revision
                     FROM yichen_xingshi.pending_knowledge
                     WHERE workspace_id=$1 AND pending_id=$2 AND review_status='pending'
                       AND revision=$3 FOR UPDATE",
                    &[&request.workspace_id, &pending_id, &expected_revision],
                )
                .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?
                .ok_or_else(|| error(XingshiKnowledgeErrorKind::RevisionConflict))?;
            let pending = parse_pending(&row)?;
            let knowledge = if item.action == XingshiKnowledgeReviewAction::Approve {
                Some(insert_knowledge(
                    &mut transaction,
                    &knowledge_from_pending(&pending, request.reviewed_at_unix_ms)?,
                )?)
            } else {
                None
            };
            let status = if knowledge.is_some() {
                XingshiPendingKnowledgeStatus::Approved
            } else {
                XingshiPendingKnowledgeStatus::Rejected
            };
            let row = transaction
                .query_one(
                    "UPDATE yichen_xingshi.pending_knowledge
                     SET review_status=$4,updated_at_unix_ms=$5,revision=revision+1
                     WHERE workspace_id=$1 AND pending_id=$2 AND revision=$3
                     RETURNING pending_id,workspace_id,candidate_key,title,content_text,
                     content_payload::text AS content_payload,source_kind,source_ref,
                     source_detail::text AS source_detail,resource_id,credential_revision,
                     content_anchor,material_refs::text AS material_refs,task_id,run_id,
                     review_status,extensions::text AS extensions,created_at_unix_ms,
                     updated_at_unix_ms,revision",
                    &[
                        &request.workspace_id,
                        &pending_id,
                        &expected_revision,
                        &review_status(status),
                        &now,
                    ],
                )
                .map_err(|_| error(XingshiKnowledgeErrorKind::RevisionConflict))?;
            let reviewed = parse_pending(&row)?;
            outcomes.push(XingshiKnowledgeReviewOutcome {
                pending_id: reviewed.pending_id,
                status: reviewed.review_status,
                pending_revision: reviewed.revision,
                knowledge_id: knowledge.as_ref().map(|record| record.knowledge_id),
                knowledge_stable_key: knowledge.map(|record| record.stable_key),
            });
        }
        let approved_count = outcomes
            .iter()
            .filter(|item| item.status == XingshiPendingKnowledgeStatus::Approved)
            .count() as u32;
        let result = XingshiKnowledgeReviewBatchResult {
            workspace_id: request.workspace_id.clone(),
            rejected_count: outcomes.len() as u32 - approved_count,
            approved_count,
            outcomes,
            reviewed_at_unix_ms: request.reviewed_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub(crate) fn client(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, Client>, XingshiKnowledgeError> {
        self.client
            .lock()
            .map_err(|_| error(XingshiKnowledgeErrorKind::StorageUnavailable))
    }
}

fn insert_knowledge(
    client: &mut impl GenericClient,
    submission: &XingshiKnowledgeSubmission,
) -> Result<XingshiKnowledgeRecord, XingshiKnowledgeError> {
    let content_payload = serde_json::to_string(&submission.content_payload)
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    let source_refs = serde_json::to_string(&submission.source_refs)
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    let tags = serde_json::to_string(&submission.tags)
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    let extensions = serde_json::to_string(&submission.extensions)
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    client
        .query_one(
            "INSERT INTO yichen_xingshi.knowledge_base
         (workspace_id,stable_key,title,content_text,content_payload,source_refs,tags,extensions,
          version,created_at_unix_ms,updated_at_unix_ms,revision)
         VALUES ($1,$2,$3,$4,($5::text)::jsonb,($6::text)::jsonb,($7::text)::jsonb,
                 ($8::text)::jsonb,1,$9,$9,1) RETURNING
         knowledge_id,workspace_id,stable_key,title,content_text,
         content_payload::text AS content_payload,source_refs::text AS source_refs,
         tags::text AS tags,extensions::text AS extensions,version,
         created_at_unix_ms,updated_at_unix_ms,revision",
            &[
                &submission.workspace_id,
                &submission.stable_key,
                &submission.title,
                &submission.content_text,
                &content_payload,
                &source_refs,
                &tags,
                &extensions,
                &db_positive(submission.submitted_at_unix_ms)?,
            ],
        )
        .map_err(|_| error(XingshiKnowledgeErrorKind::KnowledgeConflict))
        .and_then(|row| parse_knowledge(&row))
}

fn knowledge_from_pending(
    pending: &XingshiPendingKnowledgeRecord,
    reviewed_at_unix_ms: u64,
) -> Result<XingshiKnowledgeSubmission, XingshiKnowledgeError> {
    let mut source_refs = pending
        .material_refs
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    source_refs.insert(pending.source_ref.clone());
    source_refs.insert(format!("pending-{}", pending.pending_id));
    let submission = XingshiKnowledgeSubmission {
        workspace_id: pending.workspace_id.clone(),
        stable_key: pending.candidate_key.clone(),
        title: pending
            .title
            .clone()
            .unwrap_or_else(|| format!("Knowledge candidate {}", pending.pending_id)),
        content_text: pending.content_text.clone(),
        content_payload: pending.content_payload.clone(),
        source_refs: source_refs.into_iter().collect(),
        tags: Vec::new(),
        extensions: serde_json::json!({
            "reviewed_from_pending_id": pending.pending_id,
            "source_kind": source_kind(pending.source_kind),
            "resource_id": pending.resource_id,
            "credential_revision": pending.credential_revision,
        }),
        submitted_at_unix_ms: reviewed_at_unix_ms,
    };
    submission
        .validate()
        .map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))?;
    Ok(submission)
}

fn parse_pending(row: &Row) -> Result<XingshiPendingKnowledgeRecord, XingshiKnowledgeError> {
    let record = XingshiPendingKnowledgeRecord {
        pending_id: row_u64(row, "pending_id")?,
        workspace_id: row.get("workspace_id"),
        candidate_key: row.get("candidate_key"),
        title: row.get("title"),
        content_text: row.get("content_text"),
        content_payload: parse_json(row.get("content_payload"))?,
        source_kind: parse_source_kind(&row.get::<_, String>("source_kind"))?,
        source_ref: row.get("source_ref"),
        source_detail: parse_json(row.get("source_detail"))?,
        resource_id: row_optional_u64(row, "resource_id")?,
        credential_revision: row_optional_u64(row, "credential_revision")?,
        content_anchor: row.get("content_anchor"),
        material_refs: parse_array(row.get("material_refs"))?,
        task_id: row.get("task_id"),
        run_id: row.get("run_id"),
        review_status: parse_status(&row.get::<_, String>("review_status"))?,
        extensions: parse_json(row.get("extensions"))?,
        created_at_unix_ms: row_u64(row, "created_at_unix_ms")?,
        updated_at_unix_ms: row_u64(row, "updated_at_unix_ms")?,
        revision: row_u64(row, "revision")?,
    };
    record
        .validate()
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
    Ok(record)
}

fn parse_knowledge(row: &Row) -> Result<XingshiKnowledgeRecord, XingshiKnowledgeError> {
    let record = XingshiKnowledgeRecord {
        knowledge_id: row_u64(row, "knowledge_id")?,
        workspace_id: row.get("workspace_id"),
        stable_key: row.get("stable_key"),
        title: row.get("title"),
        content_text: row.get("content_text"),
        content_payload: parse_json(row.get("content_payload"))?,
        source_refs: parse_array(row.get("source_refs"))?,
        tags: parse_array(row.get("tags"))?,
        extensions: parse_json(row.get("extensions"))?,
        version: row_u64(row, "version")?,
        created_at_unix_ms: row_u64(row, "created_at_unix_ms")?,
        updated_at_unix_ms: row_u64(row, "updated_at_unix_ms")?,
        revision: row_u64(row, "revision")?,
    };
    record
        .validate()
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))?;
    Ok(record)
}

fn pending_matches(
    r: &XingshiPendingKnowledgeRecord,
    s: &XingshiPendingKnowledgeSubmission,
) -> bool {
    r.workspace_id == s.workspace_id
        && r.candidate_key == s.candidate_key
        && r.title == s.title
        && r.content_text == s.content_text
        && r.content_payload == s.content_payload
        && r.source_kind == s.source_kind
        && r.source_ref == s.source_ref
        && r.source_detail == s.source_detail
        && r.resource_id == s.resource_id
        && r.credential_revision == s.credential_revision
        && r.content_anchor == s.content_anchor
        && r.material_refs == s.material_refs
        && r.task_id == s.task_id
        && r.run_id == s.run_id
        && r.extensions == s.extensions
        && r.created_at_unix_ms == s.submitted_at_unix_ms
}

fn parse_array(value: String) -> Result<Vec<String>, XingshiKnowledgeError> {
    serde_json::from_str(&value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}

fn parse_json(value: String) -> Result<Value, XingshiKnowledgeError> {
    serde_json::from_str(&value).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}

const fn source_kind(value: XingshiKnowledgeSourceKind) -> &'static str {
    match value {
        XingshiKnowledgeSourceKind::Memory => "memory",
        XingshiKnowledgeSourceKind::Resource => "resource",
        XingshiKnowledgeSourceKind::ResourceIndex => "resource_index",
        XingshiKnowledgeSourceKind::ResourceParse => "resource_parse",
        XingshiKnowledgeSourceKind::User => "user",
        XingshiKnowledgeSourceKind::Network => "network",
    }
}

fn parse_source_kind(value: &str) -> Result<XingshiKnowledgeSourceKind, XingshiKnowledgeError> {
    match value {
        "memory" => Ok(XingshiKnowledgeSourceKind::Memory),
        "resource" => Ok(XingshiKnowledgeSourceKind::Resource),
        "resource_index" => Ok(XingshiKnowledgeSourceKind::ResourceIndex),
        "resource_parse" => Ok(XingshiKnowledgeSourceKind::ResourceParse),
        "user" => Ok(XingshiKnowledgeSourceKind::User),
        "network" => Ok(XingshiKnowledgeSourceKind::Network),
        _ => Err(error(XingshiKnowledgeErrorKind::StorageIntegrity)),
    }
}

const fn review_status(value: XingshiPendingKnowledgeStatus) -> &'static str {
    match value {
        XingshiPendingKnowledgeStatus::Pending => "pending",
        XingshiPendingKnowledgeStatus::Approved => "approved",
        XingshiPendingKnowledgeStatus::Rejected => "rejected",
    }
}

fn parse_status(value: &str) -> Result<XingshiPendingKnowledgeStatus, XingshiKnowledgeError> {
    match value {
        "pending" => Ok(XingshiPendingKnowledgeStatus::Pending),
        "approved" => Ok(XingshiPendingKnowledgeStatus::Approved),
        "rejected" => Ok(XingshiPendingKnowledgeStatus::Rejected),
        _ => Err(error(XingshiKnowledgeErrorKind::StorageIntegrity)),
    }
}

fn validate_identifier(value: &str) -> Result<(), XingshiKnowledgeError> {
    if value.is_empty()
        || value.len() > 256
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    Ok(())
}

fn db_positive(value: u64) -> Result<i64, XingshiKnowledgeError> {
    if value == 0 {
        return Err(error(XingshiKnowledgeErrorKind::InvalidInput));
    }
    i64::try_from(value).map_err(|_| error(XingshiKnowledgeErrorKind::InvalidInput))
}
fn optional_db_positive(value: Option<u64>) -> Result<Option<i64>, XingshiKnowledgeError> {
    value.map(db_positive).transpose()
}
fn row_u64(row: &Row, field: &str) -> Result<u64, XingshiKnowledgeError> {
    u64::try_from(row.get::<_, i64>(field))
        .map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity))
}
fn row_optional_u64(row: &Row, field: &str) -> Result<Option<u64>, XingshiKnowledgeError> {
    row.get::<_, Option<i64>>(field)
        .map(|v| u64::try_from(v).map_err(|_| error(XingshiKnowledgeErrorKind::StorageIntegrity)))
        .transpose()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XingshiKnowledgeErrorKind {
    InvalidInput,
    StorageUnavailable,
    StorageIntegrity,
    IdempotencyConflict,
    KnowledgeConflict,
    RevisionConflict,
    QueryTooBroad,
}
pub struct XingshiKnowledgeError {
    kind: XingshiKnowledgeErrorKind,
}
impl XingshiKnowledgeError {
    #[must_use]
    pub const fn kind(&self) -> XingshiKnowledgeErrorKind {
        self.kind
    }
}
impl fmt::Debug for XingshiKnowledgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XingshiKnowledgeError")
            .field("kind", &self.kind)
            .finish()
    }
}
impl fmt::Display for XingshiKnowledgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "YiChen Xingshi knowledge error: {:?}", self.kind)
    }
}
impl std::error::Error for XingshiKnowledgeError {}
pub(crate) const fn error(kind: XingshiKnowledgeErrorKind) -> XingshiKnowledgeError {
    XingshiKnowledgeError { kind }
}
