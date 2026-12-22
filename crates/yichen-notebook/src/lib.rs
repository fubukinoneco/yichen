//! Host-owned notebook persistence. A projection has no authority to close this store.

mod migration;
mod office_document;
mod receipt_storage;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    NOTEBOOK_MAX_DOCUMENT_BYTES, NOTEBOOK_MAX_PAGE_SIZE, NotebookCheckpoint,
    NotebookCheckpointClearRequest, NotebookCheckpointClearResult, NotebookCheckpointPutRequest,
    NotebookCommitReceipt, NotebookCommitRequest, NotebookCommitResult, NotebookDocumentSummary,
    NotebookListResult, NotebookRecoveryIntent, NotebookScopeToken, NotebookTemplateCommitRequest,
    NotebookTemplateDeleteRequest, NotebookTemplateRecord,
};

pub use migration::NotebookMigrationFilesystem;

pub const STORE_VERSION: u16 = 3;
const DATABASE_NAME: &str = "notebook.sqlite3";
const MAX_REVISION: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotebookError {
    pub code: &'static str,
    pub expected_revision: Option<u64>,
    pub actual_revision: Option<u64>,
}

impl NotebookError {
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            expected_revision: None,
            actual_revision: None,
        }
    }

    fn conflict(expected: Option<u64>, actual: Option<u64>) -> Self {
        Self {
            code: "notebook.revision_conflict",
            expected_revision: expected,
            actual_revision: actual,
        }
    }
}

type Result<T> = std::result::Result<T, NotebookError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotebookScope {
    owner_person_id: String,
    workspace_id: String,
}

impl NotebookScope {
    pub fn new(
        owner_person_id: impl Into<String>,
        workspace_id: impl Into<String>,
    ) -> Result<Self> {
        let scope = Self {
            owner_person_id: owner_person_id.into(),
            workspace_id: workspace_id.into(),
        };
        validate_path_identity(&scope.owner_person_id, 64)?;
        validate_path_identity(&scope.workspace_id, 32)?;
        Ok(scope)
    }

    fn check(&self, token: &NotebookScopeToken) -> Result<()> {
        if token.owner_person_id != self.owner_person_id || token.workspace_id != self.workspace_id
        {
            return Err(NotebookError::new("notebook.scope_mismatch"));
        }
        validate_key(&token.auth_epoch)
    }
}

#[derive(Clone)]
pub struct NotebookStore {
    identities_root: PathBuf,
}

impl NotebookStore {
    pub fn new(identities_root: PathBuf) -> Result<Self> {
        if !identities_root.is_absolute() {
            return Err(NotebookError::new("notebook.root_invalid"));
        }
        Ok(Self { identities_root })
    }

    fn workspace_directory(&self, scope: &NotebookScope) -> PathBuf {
        self.identities_root
            .join(&scope.owner_person_id)
            .join("modules")
            .join("notebook")
            .join(&scope.workspace_id)
    }

    fn open(&self, scope: &NotebookScope) -> Result<Connection> {
        let directory = self.workspace_directory(scope);
        ensure_private_directory(&self.identities_root, &directory)?;
        let path = database_path(&directory)?;
        let version = validate_existing_owner_before_write(&path, scope)?;
        if matches!(version, Some(1 | 2)) {
            return Err(migration::migration_required());
        }
        let mut connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(storage)?;
        connection
            .busy_timeout(Duration::from_secs(3))
            .map_err(storage)?;
        if version.is_none() {
            initialize_store(&mut connection, scope)?;
        } else if existing_store_version(&connection, scope)? != Some(STORE_VERSION) {
            return Err(corrupt());
        }
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
            )
            .map_err(storage)?;
        Ok(connection)
    }

    pub fn inspect(&self, scope: &NotebookScope) -> Result<()> {
        self.open(scope).map(|_| ())
    }

    /// Only a trusted local host can admit an incompatible legacy conversion.
    pub fn inspect_guarded<F: NotebookMigrationFilesystem, G>(
        &self,
        scope: &NotebookScope,
        files: &F,
        check_current: impl Fn() -> Result<()>,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<()> {
        check_current()?;
        let directory = self.workspace_directory(scope);
        let path = database_path(&directory)?;
        if matches!(
            validate_existing_owner_before_write(&path, scope)?,
            Some(1 | 2)
        ) {
            return migration::migrate_legacy(&directory, scope, files, check_current, admit);
        }
        self.inspect(scope)
    }

    pub fn list(
        &self,
        scope: &NotebookScope,
        after: Option<&str>,
        limit: u16,
    ) -> Result<NotebookListResult> {
        if limit == 0 || limit > NOTEBOOK_MAX_PAGE_SIZE {
            return Err(invalid());
        }
        if let Some(id) = after {
            validate_key(id)?;
        }
        let connection = self.open(scope)?;
        let mut statement = connection.prepare(
            "SELECT id,title,kind,revision,updated_at FROM documents_v3 WHERE (?1 IS NULL OR id>?1) ORDER BY id LIMIT ?2"
        ).map_err(storage)?;
        let mut documents = statement
            .query_map(params![after, u32::from(limit) + 1], |row| {
                Ok(NotebookDocumentSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    kind: row.get(2)?,
                    revision: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            })
            .map_err(storage)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage)?;
        let more = documents.len() > usize::from(limit);
        documents.truncate(usize::from(limit));
        let next_after_id = if more {
            documents.last().map(|row| row.id.clone())
        } else {
            None
        };
        Ok(NotebookListResult {
            documents,
            next_after_id,
        })
    }

    pub fn get(&self, scope: &NotebookScope, id: &str) -> Result<Option<Value>> {
        validate_key(id)?;
        let connection = self.open(scope)?;
        let payload: Option<String> = connection
            .query_row(
                "SELECT payload FROM documents_v3 WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        payload
            .map(|value| {
                let document = parse(&value)?;
                validate_document(id, &document)?;
                Ok(document)
            })
            .transpose()
    }

    pub fn operation(&self, scope: &NotebookScope, id: &str) -> Result<Option<Value>> {
        validate_key(id)?;
        let connection = self.open(scope)?;
        Ok(receipt_storage::lookup(&connection, id, None)?.map(|receipt| receipt.result))
    }

    pub fn commit(
        &self,
        scope: &NotebookScope,
        request: NotebookCommitRequest,
        now_ms: u64,
    ) -> Result<NotebookCommitResult> {
        self.commit_guarded(scope, request, now_ms, || Ok(()))
    }

    /// Admission is acquired after bounded SQL preparation and held only across durable commit.
    pub fn commit_guarded<G>(
        &self,
        scope: &NotebookScope,
        request: NotebookCommitRequest,
        now_ms: u64,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<NotebookCommitResult> {
        scope.check(&request.scope_token)?;
        validate_key(&request.operation_id)?;
        validate_document(&request.document_id, &request.document)?;
        validate_revision(request.expected_revision)?;
        if request.draft_id.is_some() != request.draft_generation.is_some() {
            return Err(invalid());
        }
        if let Some(id) = &request.draft_id {
            validate_key(id)?;
        }
        validate_revision(request.draft_generation)?;
        let fingerprint = commit_fingerprint(&request)?;
        let mut connection = self.open(scope)?;
        let mut tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if let Some(value) = replay(&tx, &request.operation_id, &fingerprint)? {
            return serde_json::from_value(value).map_err(|_| corrupt());
        }
        let actual = validate_existing_document(&tx, &request.document_id)?;
        let checkpoint = request
            .draft_id
            .as_deref()
            .map(|draft| load_checkpoint(&tx, draft))
            .transpose()?
            .flatten();
        if let Some(intent) = checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.recovery_intent.as_ref())
            .filter(|intent| intent.operation_id == request.operation_id)
        {
            if intent.document_id != request.document_id
                || intent.expected_revision != request.expected_revision
                || intent.document != request.document
                || Some(intent.generation) != request.draft_generation
            {
                return Err(NotebookError::new("notebook.operation_mismatch"));
            }
        }
        let revision = next_revision(actual, request.expected_revision)?;
        let updated_at =
            chrono::DateTime::from_timestamp_millis(i64::try_from(now_ms).map_err(|_| invalid())?)
                .ok_or_else(invalid)?
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut document = request.document;
        let object = document.as_object_mut().ok_or_else(invalid)?;
        object.insert("revision".into(), json!(revision));
        object.insert("updatedAt".into(), json!(updated_at));
        let result = NotebookCommitResult {
            document,
            receipt: NotebookCommitReceipt {
                operation_id: request.operation_id.clone(),
                document_id: request.document_id.clone(),
                revision,
                updated_at: updated_at.clone(),
            },
        };
        let payload = bounded_json(&result.document)?;
        tx.execute("INSERT INTO documents_v3(id,title,kind,revision,updated_at,payload) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET title=excluded.title,kind=excluded.kind,revision=excluded.revision,updated_at=excluded.updated_at,payload=excluded.payload",
            params![request.document_id,result.document["title"].as_str().ok_or_else(invalid)?,result.document["kind"].as_str().unwrap_or("paged"),revision,updated_at,payload]).map_err(storage)?;
        if let (Some(draft), Some(generation)) = (&request.draft_id, request.draft_generation) {
            let same_operation = checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.recovery_intent.as_ref())
                .is_none_or(|intent| intent.operation_id == request.operation_id);
            if same_operation {
                tx.execute("DELETE FROM checkpoints_v3 WHERE draft_id=?1 AND document_id=?2 AND generation=?3",params![draft,request.document_id,generation]).map_err(storage)?;
            }
        }
        receipt_storage::record(&mut tx, &request.operation_id, &fingerprint, &result)?;
        let _admission = admit()?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn checkpoints(
        &self,
        scope: &NotebookScope,
        instance_id: &str,
    ) -> Result<Vec<NotebookCheckpoint>> {
        validate_key(instance_id)?;
        let connection = self.open(scope)?;
        let (count, bytes):(u64,u64)=connection.query_row("SELECT COUNT(*),COALESCE(SUM(length(CAST(payload AS BLOB))+COALESCE(length(CAST(recovery_intent AS BLOB)),0)),0) FROM checkpoints_v3 WHERE instance_id=?1",[instance_id],|row|Ok((row.get(0)?,row.get(1)?))).map_err(storage)?;
        if count > 32 || bytes > 64 * 1024 * 1024 {
            return Err(NotebookError::new("notebook.recovery_budget_exceeded"));
        }
        let mut statement = connection.prepare("SELECT draft_id,document_id,revision,base_revision,generation,payload,recovery_intent FROM checkpoints_v3 WHERE instance_id=?1 ORDER BY rowid DESC").map_err(storage)?;
        let rows = statement
            .query_map([instance_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, Option<u64>>(3)?,
                    row.get::<_, u64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(storage)?;
        let mut result = Vec::new();
        for row in rows {
            let (
                draft_id,
                document_id,
                revision,
                base_revision,
                generation,
                payload,
                recovery_intent,
            ) = row.map_err(storage)?;
            let checkpoint = NotebookCheckpoint {
                instance_id: instance_id.into(),
                draft_id,
                document_id,
                revision,
                base_revision,
                generation,
                document: parse(&payload)?,
                recovery_intent: decode_recovery_intent(recovery_intent.as_deref())?,
            };
            validate_checkpoint(&checkpoint)?;
            result.push(checkpoint);
        }
        Ok(result)
    }

    pub fn checkpoint_guarded<G>(
        &self,
        scope: &NotebookScope,
        request: NotebookCheckpointPutRequest,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<NotebookCheckpoint> {
        scope.check(&request.scope_token)?;
        validate_key(&request.instance_id)?;
        validate_key(&request.draft_id)?;
        validate_document(&request.document_id, &request.document)?;
        validate_revision(request.expected_checkpoint_revision)?;
        validate_revision(request.base_revision)?;
        validate_revision(Some(request.generation))?;
        if let Some(intent) = &request.recovery_intent {
            validate_recovery_intent(
                intent,
                &request.draft_id,
                &request.document_id,
                request.generation,
            )?;
        }
        let payload = bounded_json(&request.document)?;
        let recovery_intent = request
            .recovery_intent
            .as_ref()
            .map(|intent| serde_json::to_string(intent).map_err(|_| invalid()))
            .transpose()?;
        let mut connection = self.open(scope)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        validate_existing_document(&tx, &request.document_id)?;
        let current = load_checkpoint(&tx, &request.draft_id)?;
        if let Some(current) = &current {
            if current.instance_id != request.instance_id
                || current.document_id != request.document_id
            {
                return Err(NotebookError::new("notebook.checkpoint_owner_mismatch"));
            }
            if current.generation > request.generation {
                return Err(NotebookError::new("notebook.stale_checkpoint"));
            }
            if let (Some(previous), Some(next)) =
                (&current.recovery_intent, &request.recovery_intent)
            {
                if previous.operation_id == next.operation_id && previous != next {
                    return Err(NotebookError::new("notebook.operation_mismatch"));
                }
            }
        }
        let revision = next_revision(
            current.map(|value| value.revision),
            request.expected_checkpoint_revision,
        )?;
        let (other_count,other_bytes):(u64,u64)=tx.query_row("SELECT COUNT(*),COALESCE(SUM(length(CAST(payload AS BLOB))+COALESCE(length(CAST(recovery_intent AS BLOB)),0)),0) FROM checkpoints_v3 WHERE instance_id=?1 AND draft_id<>?2",params![request.instance_id,request.draft_id],|row|Ok((row.get(0)?,row.get(1)?))).map_err(storage)?;
        if other_count >= 32
            || other_bytes
                + payload.len() as u64
                + recovery_intent
                    .as_ref()
                    .map_or(0, |value| value.len() as u64)
                > 64 * 1024 * 1024
        {
            return Err(NotebookError::new("notebook.recovery_budget_exceeded"));
        }
        tx.execute("INSERT INTO checkpoints_v3(draft_id,instance_id,document_id,revision,base_revision,generation,payload,recovery_intent) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(draft_id) DO UPDATE SET revision=excluded.revision,base_revision=excluded.base_revision,generation=excluded.generation,payload=excluded.payload,recovery_intent=excluded.recovery_intent",
            params![request.draft_id,request.instance_id,request.document_id,revision,request.base_revision,request.generation,payload,recovery_intent]).map_err(storage)?;
        let _admission = admit()?;
        tx.commit().map_err(storage)?;
        Ok(NotebookCheckpoint {
            instance_id: request.instance_id,
            draft_id: request.draft_id,
            document_id: request.document_id,
            revision,
            base_revision: request.base_revision,
            generation: request.generation,
            document: request.document,
            recovery_intent: request.recovery_intent,
        })
    }

    pub fn checkpoint_clear_guarded<G>(
        &self,
        scope: &NotebookScope,
        request: NotebookCheckpointClearRequest,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<NotebookCheckpointClearResult> {
        scope.check(&request.scope_token)?;
        for key in [
            &request.operation_id,
            &request.instance_id,
            &request.draft_id,
            &request.document_id,
        ] {
            validate_key(key)?;
        }
        validate_revision(Some(request.expected_checkpoint_revision))?;
        validate_revision(Some(request.through_generation))?;
        let mut connection = self.open(scope)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        validate_existing_document(&tx, &request.document_id)?;
        let checkpoint = load_checkpoint(&tx, &request.draft_id)?;
        let confirmed_receipt = receipt_storage::lookup(&tx, &request.operation_id, None)?
            .ok_or_else(|| NotebookError::new("notebook.operation_unconfirmed"))?;
        let confirmed_fingerprint = confirmed_receipt.fingerprint;
        let result = confirmed_receipt.result;
        let confirmed: NotebookCommitResult = serde_json::from_value(result)
            .map_err(|_| NotebookError::new("notebook.operation_mismatch"))?;
        if confirmed.receipt.document_id != request.document_id {
            return Err(NotebookError::new("notebook.operation_mismatch"));
        }
        let eligible = if let Some(checkpoint) = checkpoint {
            if checkpoint.instance_id != request.instance_id
                || checkpoint.document_id != request.document_id
                || checkpoint.revision != request.expected_checkpoint_revision
                || checkpoint.generation > request.through_generation
            {
                false
            } else if let Some(intent) = checkpoint.recovery_intent {
                if intent.operation_id != request.operation_id
                    || checkpoint.generation != intent.generation
                    || checkpoint.document != intent.document
                {
                    false
                } else {
                    let expected_fingerprint = office_commit_fingerprint(
                        &intent.operation_id,
                        &intent.document_id,
                        intent.expected_revision,
                        &intent.document,
                        Some(&intent.draft_id),
                        Some(intent.generation),
                    )?;
                    let mut expected_document = intent.document;
                    expected_document["revision"] = json!(confirmed.receipt.revision);
                    expected_document["updatedAt"] = json!(confirmed.receipt.updated_at);
                    if confirmed_fingerprint != expected_fingerprint
                        || confirmed.receipt.revision != intent.expected_revision.unwrap_or(0) + 1
                        || expected_document != confirmed.document
                    {
                        return Err(NotebookError::new("notebook.operation_mismatch"));
                    }
                    true
                }
            } else {
                false
            }
        } else {
            false
        };
        let cleared = eligible && tx.execute("DELETE FROM checkpoints_v3 WHERE draft_id=?1 AND instance_id=?2 AND document_id=?3 AND revision=?4 AND generation<=?5",params![request.draft_id,request.instance_id,request.document_id,request.expected_checkpoint_revision,request.through_generation]).map_err(storage)? == 1;
        let _admission = admit()?;
        tx.commit().map_err(storage)?;
        Ok(NotebookCheckpointClearResult { cleared })
    }

    pub fn templates(&self, scope: &NotebookScope) -> Result<Vec<NotebookTemplateRecord>> {
        let connection = self.open(scope)?;
        let mut statement = connection
            .prepare("SELECT id,revision,payload FROM templates_v3 ORDER BY id")
            .map_err(storage)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(storage)?;
        let mut result = Vec::new();
        for row in rows {
            let (id, revision, payload) = row.map_err(storage)?;
            result.push(NotebookTemplateRecord {
                id,
                revision,
                template: parse(&payload)?,
            });
        }
        Ok(result)
    }

    pub fn template_commit_guarded<G>(
        &self,
        scope: &NotebookScope,
        request: NotebookTemplateCommitRequest,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<NotebookTemplateRecord> {
        scope.check(&request.scope_token)?;
        validate_key(&request.operation_id)?;
        validate_key(&request.template_id)?;
        if request.template["id"].as_str() != Some(request.template_id.as_str())
            || !request.template["name"].is_string()
            || !request.template["content"].is_object()
        {
            return Err(invalid());
        }
        let payload = bounded_json(&request.template)?;
        let fingerprint = fingerprint(&request)?;
        let mut connection = self.open(scope)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if let Some(value) = replay(&tx, &request.operation_id, &fingerprint)? {
            return serde_json::from_value(value).map_err(|_| corrupt());
        }
        let actual = tx
            .query_row(
                "SELECT revision FROM templates_v3 WHERE id=?1",
                [&request.template_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        let revision = next_revision(actual, request.expected_revision)?;
        tx.execute("INSERT INTO templates_v3(id,revision,payload) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,payload=excluded.payload",params![request.template_id,revision,payload]).map_err(storage)?;
        let result = NotebookTemplateRecord {
            id: request.template_id,
            revision,
            template: request.template,
        };
        record_operation(
            &tx,
            &request.operation_id,
            &fingerprint,
            &serde_json::to_value(&result).map_err(|_| invalid())?,
        )?;
        let _admission = admit()?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn template_delete_guarded<G>(
        &self,
        scope: &NotebookScope,
        request: NotebookTemplateDeleteRequest,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<()> {
        scope.check(&request.scope_token)?;
        validate_key(&request.operation_id)?;
        validate_key(&request.template_id)?;
        let fingerprint = fingerprint(&request)?;
        let mut connection = self.open(scope)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if replay(&tx, &request.operation_id, &fingerprint)?.is_some() {
            return Ok(());
        }
        let actual = tx
            .query_row(
                "SELECT revision FROM templates_v3 WHERE id=?1",
                [&request.template_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        next_revision(actual, Some(request.expected_revision))?;
        tx.execute(
            "DELETE FROM templates_v3 WHERE id=?1",
            [&request.template_id],
        )
        .map_err(storage)?;
        record_operation(
            &tx,
            &request.operation_id,
            &fingerprint,
            &json!({"deleted":true,"id":request.template_id}),
        )?;
        let _admission = admit()?;
        tx.commit().map_err(storage)?;
        Ok(())
    }
}

fn database_path(directory: &Path) -> Result<PathBuf> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        reject_link(&directory.join(format!("{DATABASE_NAME}{suffix}")))?;
    }
    Ok(directory.join(DATABASE_NAME))
}

fn validate_existing_owner_before_write(path: &Path, scope: &NotebookScope) -> Result<Option<u16>> {
    if !path
        .try_exists()
        .map_err(|_| NotebookError::new("notebook.storage_unavailable"))?
    {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(storage)?;
    connection
        .busy_timeout(Duration::from_secs(3))
        .map_err(storage)?;
    existing_store_version(&connection, scope)
}

fn existing_store_version(connection: &Connection, scope: &NotebookScope) -> Result<Option<u16>> {
    let has_owner: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='owner')",
            [],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if !has_owner {
        let tables: u32 = connection.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |row| row.get(0)).map_err(storage)?;
        return if tables == 0 {
            Ok(None)
        } else {
            Err(corrupt())
        };
    }
    let actual: (String, String, u16) = connection
        .query_row(
            "SELECT person,workspace,version FROM owner WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(storage)?;
    if actual.0 != scope.owner_person_id || actual.1 != scope.workspace_id {
        return Err(NotebookError::new("notebook.store_owner_mismatch"));
    }
    if !matches!(actual.2, 1 | 2 | STORE_VERSION) {
        return Err(NotebookError::new("notebook.store_version_unsupported"));
    }
    Ok(Some(actual.2))
}

fn initialize_store(connection: &mut Connection, scope: &NotebookScope) -> Result<()> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    // Recheck after acquiring the write lock; another opener may have initialized it.
    match existing_store_version(&tx, scope)? {
        None => {
            tx.execute_batch(
                "CREATE TABLE owner (singleton INTEGER PRIMARY KEY CHECK(singleton=1), person TEXT NOT NULL, workspace TEXT NOT NULL, version INTEGER NOT NULL);
                 CREATE TABLE documents_v3 (id TEXT PRIMARY KEY, title TEXT NOT NULL, kind TEXT NOT NULL, revision INTEGER NOT NULL CHECK(revision>0), updated_at TEXT NOT NULL, payload TEXT NOT NULL);
                 CREATE TABLE operations_v3 (id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, result TEXT NOT NULL);
                 CREATE TABLE templates_v3 (id TEXT PRIMARY KEY, revision INTEGER NOT NULL CHECK(revision>0), payload TEXT NOT NULL);
                 CREATE TABLE checkpoints_v3 (draft_id TEXT PRIMARY KEY, instance_id TEXT NOT NULL, document_id TEXT NOT NULL, revision INTEGER NOT NULL CHECK(revision>0), base_revision INTEGER, generation INTEGER NOT NULL, payload TEXT NOT NULL, recovery_intent TEXT);
                 CREATE INDEX checkpoints_instance ON checkpoints_v3(instance_id);"
            ).map_err(storage)?;
            tx.execute(receipt_storage::CREATE_CHUNKS, [])
                .map_err(storage)?;
            tx.execute(
                "INSERT INTO owner(singleton,person,workspace,version) VALUES(1,?1,?2,?3)",
                params![scope.owner_person_id, scope.workspace_id, STORE_VERSION],
            )
            .map_err(storage)?;
        }
        Some(1 | 2) => return Err(migration::migration_required()),
        Some(STORE_VERSION) => {}
        _ => return Err(NotebookError::new("notebook.store_version_unsupported")),
    }
    tx.commit().map_err(storage)
}

fn validate_stored_payloads(
    connection: &Connection,
    version: u16,
    check_current: &impl Fn() -> Result<()>,
) -> Result<()> {
    let mut documents = connection
        .prepare("SELECT id,kind,payload FROM documents")
        .map_err(storage)?;
    let rows = documents
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(storage)?;
    for row in rows {
        check_current()?;
        let (id, kind, payload) = row.map_err(storage)?;
        let document = parse(&payload)?;
        validate_document(&id, &document)?;
        if document["kind"].as_str().unwrap_or("paged") != kind {
            return Err(corrupt());
        }
    }
    let mut templates = connection
        .prepare("SELECT id,payload FROM templates")
        .map_err(storage)?;
    let rows = templates
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage)?;
    for row in rows {
        check_current()?;
        let (id, payload) = row.map_err(storage)?;
        let template = parse(&payload)?;
        if template["id"] != id || !template["name"].is_string() || !template["content"].is_object()
        {
            return Err(corrupt());
        }
        bounded_json(&template)?;
    }
    let mut operations = connection
        .prepare("SELECT id,result FROM operations")
        .map_err(storage)?;
    let rows = operations
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage)?;
    for row in rows {
        check_current()?;
        let (id, payload) = row.map_err(storage)?;
        let result = parse(&payload)?;
        validate_operation_result(&id, &result)?;
    }
    let query = if version == 1 {
        "SELECT draft_id,document_id,generation,payload,NULL FROM checkpoints"
    } else {
        "SELECT draft_id,document_id,generation,payload,recovery_intent FROM checkpoints"
    };
    let mut checkpoints = connection.prepare(query).map_err(storage)?;
    let rows = checkpoints
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(storage)?;
    for row in rows {
        check_current()?;
        let (draft_id, document_id, generation, payload, intent) = row.map_err(storage)?;
        validate_document(&document_id, &parse(&payload)?)?;
        if let Some(intent) = decode_recovery_intent(intent.as_deref())? {
            validate_recovery_intent(&intent, &draft_id, &document_id, generation)?;
        }
    }
    Ok(())
}

fn decode_recovery_intent(value: Option<&str>) -> Result<Option<NotebookRecoveryIntent>> {
    value
        .map(|value| serde_json::from_str(value).map_err(|_| corrupt()))
        .transpose()
}

fn validate_existing_document(connection: &Connection, id: &str) -> Result<Option<u64>> {
    let current: Option<(u64, String)> = connection
        .query_row(
            "SELECT revision,payload FROM documents_v3 WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    current
        .map(|(revision, payload)| {
            validate_document(id, &parse(&payload)?)?;
            Ok(revision)
        })
        .transpose()
}

fn validate_operation_document(result: &Value) -> Result<()> {
    if let Some(document) = result.get("document") {
        let id = document["id"].as_str().ok_or_else(corrupt)?;
        validate_document(id, document)?;
        let receipt: NotebookCommitReceipt =
            serde_json::from_value(result["receipt"].clone()).map_err(|_| corrupt())?;
        validate_key(&receipt.operation_id)?;
        validate_revision(Some(receipt.revision))?;
        if receipt.document_id != id
            || receipt.revision == 0
            || document["revision"] != receipt.revision
            || document["updatedAt"] != receipt.updated_at
        {
            return Err(corrupt());
        }
    }
    Ok(())
}

fn validate_operation_result(id: &str, result: &Value) -> Result<()> {
    validate_operation_document(result)?;
    if result.get("document").is_some() && result["receipt"]["operation_id"] != id {
        return Err(corrupt());
    }
    Ok(())
}

fn load_checkpoint(connection: &Connection, id: &str) -> Result<Option<NotebookCheckpoint>> {
    let current: Option<(String,String,u64,Option<u64>,u64,String,Option<String>)> = connection.query_row("SELECT instance_id,document_id,revision,base_revision,generation,payload,recovery_intent FROM checkpoints_v3 WHERE draft_id=?1", [id], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?))).optional().map_err(storage)?;
    current
        .map(
            |(instance_id, document_id, revision, base_revision, generation, payload, intent)| {
                let checkpoint = NotebookCheckpoint {
                    instance_id,
                    draft_id: id.into(),
                    document_id,
                    revision,
                    base_revision,
                    generation,
                    document: parse(&payload)?,
                    recovery_intent: decode_recovery_intent(intent.as_deref())?,
                };
                validate_checkpoint(&checkpoint)?;
                Ok(checkpoint)
            },
        )
        .transpose()
}

fn validate_checkpoint(checkpoint: &NotebookCheckpoint) -> Result<()> {
    validate_document(&checkpoint.document_id, &checkpoint.document)?;
    validate_revision(Some(checkpoint.revision))?;
    validate_revision(checkpoint.base_revision)?;
    validate_revision(Some(checkpoint.generation))?;
    if let Some(intent) = &checkpoint.recovery_intent {
        validate_recovery_intent(
            intent,
            &checkpoint.draft_id,
            &checkpoint.document_id,
            checkpoint.generation,
        )?;
    }
    Ok(())
}

fn validate_recovery_intent(
    intent: &NotebookRecoveryIntent,
    draft_id: &str,
    document_id: &str,
    generation: u64,
) -> Result<()> {
    if intent.version != 1 {
        return Err(NotebookError::new("notebook.recovery_version_unsupported"));
    }
    if !office_document::is_office_record(&intent.document) {
        return Err(invalid());
    }
    validate_key(&intent.operation_id)?;
    validate_key(&intent.draft_id)?;
    validate_document(&intent.document_id, &intent.document)?;
    validate_revision(intent.expected_revision)?;
    validate_revision(Some(intent.generation))?;
    if intent.draft_id != draft_id
        || intent.document_id != document_id
        || intent.generation > generation
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_key(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 160
        || !value
            .bytes()
            .all(|value| value.is_ascii_alphanumeric() || b"_.:-".contains(&value))
        || value == "."
        || value == ".."
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_path_identity(value: &str, length: usize) -> Result<()> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_revision(value: Option<u64>) -> Result<()> {
    if value.is_some_and(|value| value > MAX_REVISION) {
        return Err(invalid());
    }
    Ok(())
}

fn next_revision(actual: Option<u64>, expected: Option<u64>) -> Result<u64> {
    validate_revision(actual)?;
    validate_revision(expected)?;
    if actual != expected {
        return Err(NotebookError::conflict(expected, actual));
    }
    match actual {
        Some(value) if value >= MAX_REVISION => {
            Err(NotebookError::new("notebook.revision_exhausted"))
        }
        Some(value) => Ok(value + 1),
        None => Ok(1),
    }
}

fn validate_document(id: &str, value: &Value) -> Result<()> {
    validate_key(id)?;
    if office_document::is_office_record(value) {
        office_document::validate_office_record(id, value)?;
        return bounded_json(value).map(|_| ());
    }
    if !value.is_object()
        || value["id"].as_str() != Some(id)
        || value["title"]
            .as_str()
            .is_none_or(|title| title.len() > 4096)
        || !value["page"].is_object()
        || !value["content"].is_object()
        || !value["leaves"].is_array()
        || value["revision"]
            .as_u64()
            .is_none_or(|revision| revision > MAX_REVISION)
    {
        return Err(invalid());
    }
    for section in ["header", "main", "footer"] {
        if !value["content"][section].is_array() {
            return Err(invalid());
        }
    }
    if let Some(kind) = value.get("kind") {
        if !matches!(kind.as_str(), Some("paged" | "canvas")) {
            return Err(invalid());
        }
    }
    bounded_json(value).map(|_| ())
}

fn bounded_json(value: &Value) -> Result<String> {
    let value = serde_json::to_string(value).map_err(|_| invalid())?;
    if value.len() > NOTEBOOK_MAX_DOCUMENT_BYTES {
        return Err(NotebookError::new("notebook.document_too_large"));
    }
    Ok(value)
}

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid())?;
    let digest = Sha256::digest(bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn commit_fingerprint(request: &NotebookCommitRequest) -> Result<String> {
    if office_document::is_office_record(&request.document) {
        office_commit_fingerprint(
            &request.operation_id,
            &request.document_id,
            request.expected_revision,
            &request.document,
            request.draft_id.as_deref(),
            request.draft_generation,
        )
    } else {
        fingerprint(request)
    }
}

fn office_commit_fingerprint(
    operation_id: &str,
    document_id: &str,
    expected_revision: Option<u64>,
    document: &Value,
    draft_id: Option<&str>,
    draft_generation: Option<u64>,
) -> Result<String> {
    // Authorization is current admission, not the identity of a retryable Office write.
    // The database owner/workspace scope already isolates the operation namespace.
    fingerprint(
        &json!({"domain":"yichen.notebook.office.commit","fingerprintVersion":1,
        "operation_id":operation_id,"document_id":document_id,"expected_revision":expected_revision,
        "document":document,"draft_id":draft_id,"draft_generation":draft_generation}),
    )
}

fn replay(tx: &Transaction<'_>, id: &str, fingerprint: &str) -> Result<Option<Value>> {
    Ok(receipt_storage::lookup(tx, id, Some(fingerprint))?.map(|receipt| receipt.result))
}

fn record_operation(
    tx: &Transaction<'_>,
    id: &str,
    fingerprint: &str,
    value: &Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO operations_v3(id,fingerprint,result) VALUES(?1,?2,?3)",
        params![
            id,
            fingerprint,
            serde_json::to_string(value).map_err(|_| invalid())?
        ],
    )
    .map_err(storage)?;
    Ok(())
}

fn parse(value: &str) -> Result<Value> {
    serde_json::from_str(value).map_err(|_| corrupt())
}
fn invalid() -> NotebookError {
    NotebookError::new("notebook.invalid_input")
}
fn corrupt() -> NotebookError {
    NotebookError::new("notebook.store_corrupt")
}
fn storage(error: rusqlite::Error) -> NotebookError {
    #[cfg(test)]
    eprintln!("notebook isolated SQLite diagnostic: {error:?}");
    #[cfg(not(test))]
    let _ = error;
    NotebookError::new("notebook.storage_unavailable")
}

fn reject_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata_is_reparse(&metadata) => {
            Err(NotebookError::new("notebook.path_unsafe"))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(NotebookError::new("notebook.storage_unavailable")),
    }
}

fn metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn ensure_private_directory(root: &Path, directory: &Path) -> Result<()> {
    if !directory.starts_with(root) {
        return Err(NotebookError::new("notebook.path_unsafe"));
    }
    for ancestor in root.ancestors() {
        reject_link(ancestor)?;
    }
    fs::create_dir_all(root).map_err(|_| NotebookError::new("notebook.storage_unavailable"))?;
    let mut current = root.to_path_buf();
    for part in directory
        .strip_prefix(root)
        .map_err(|_| invalid())?
        .components()
    {
        if !matches!(part, std::path::Component::Normal(_)) {
            return Err(NotebookError::new("notebook.path_unsafe"));
        }
        current.push(part);
        reject_link(&current)?;
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(NotebookError::new("notebook.storage_unavailable")),
        }
        if !fs::metadata(&current)
            .map_err(|_| NotebookError::new("notebook.storage_unavailable"))?
            .is_dir()
        {
            return Err(NotebookError::new("notebook.path_unsafe"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Fixture {
        root: PathBuf,
        base: PathBuf,
        store: NotebookStore,
        scope: NotebookScope,
        token: NotebookScopeToken,
    }
    impl Fixture {
        fn new() -> Self {
            let (base, root) = if std::env::var_os("YICHEN_ARTIFACT_OUTPUT").is_some() {
                (PathBuf::new(), migration::tests::fixture_root("store"))
            } else {
                let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../.notebook-build/notebook-store-tests");
                let root = base.join(format!(
                    "isolated-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                (base, root)
            };
            let scope = NotebookScope::new("a".repeat(64), "b".repeat(32)).unwrap();
            let token = NotebookScopeToken {
                owner_person_id: "a".repeat(64),
                workspace_id: "b".repeat(32),
                auth_epoch: "epoch-a".into(),
            };
            Self {
                store: NotebookStore::new(root.clone()).unwrap(),
                root,
                base,
                scope,
                token,
            }
        }
        fn request(&self, id: &str, expected: Option<u64>) -> NotebookCommitRequest {
            NotebookCommitRequest {
                scope_token: self.token.clone(),
                operation_id: id.into(),
                document_id: "document-a".into(),
                expected_revision: expected,
                document: json!({"id":"document-a","title":"A","revision":expected.unwrap_or(0),"updatedAt":"","page":{},"content":{"header":[],"main":[{"value":"first","extension":{"future":[1,2,3]}}],"footer":[]},"leaves":[],"future":{"raw":"preserved"}}),
                draft_id: None,
                draft_generation: None,
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.base.as_os_str().is_empty() {
                return; // Retain the declared managed test output for acceptance evidence.
            }
            if let (Ok(base), Ok(root)) =
                (fs::canonicalize(&self.base), fs::canonicalize(&self.root))
            {
                if root != base && root.starts_with(base) {
                    let _ = fs::remove_dir_all(root);
                }
            }
        }
    }

    #[test]
    fn cas_receipt_reopen_and_scope_are_one_contract() {
        let fixture = Fixture::new();
        let request = fixture.request("operation-a", None);
        let saved = fixture
            .store
            .commit(&fixture.scope, request.clone(), 1_700_000_000_000)
            .unwrap();
        assert_eq!(saved.receipt.revision, 1);
        assert_eq!(saved.document["future"]["raw"], "preserved");
        let reopened = NotebookStore::new(fixture.root.clone()).unwrap();
        assert_eq!(
            reopened
                .commit(&fixture.scope, request.clone(), 1_800_000_000_000)
                .unwrap()
                .document,
            saved.document
        );
        assert!(
            reopened
                .operation(&fixture.scope, "operation-a")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            reopened
                .commit(&fixture.scope, fixture.request("conflict", None), 1)
                .unwrap_err()
                .code,
            "notebook.revision_conflict"
        );
        let mut changed = request;
        changed.document["title"] = json!("different");
        assert_eq!(
            reopened
                .commit(&fixture.scope, changed, 2)
                .unwrap_err()
                .code,
            "notebook.operation_mismatch"
        );
        let other = NotebookScope::new("c".repeat(64), "b".repeat(32)).unwrap();
        assert!(reopened.get(&other, "document-a").unwrap().is_none());
        assert_eq!(
            reopened
                .commit(&other, fixture.request("cross-owner", None), 1)
                .unwrap_err()
                .code,
            "notebook.scope_mismatch"
        );
        assert!(NotebookScope::new("..", "workspace-a").is_err());
        assert!(NotebookScope::new("C:", "b".repeat(32)).is_err());
    }

    #[test]
    fn concurrent_same_baseline_has_exactly_one_winner() {
        let fixture = Fixture::new();
        fixture
            .store
            .commit(&fixture.scope, fixture.request("create", None), 1)
            .unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let mut threads = Vec::new();
        for id in ["save-one", "save-two"] {
            let store = fixture.store.clone();
            let scope = fixture.scope.clone();
            let request = fixture.request(id, Some(1));
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                store.commit(&scope, request, 2)
            }));
        }
        barrier.wait();
        let results = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| result
                    .as_ref()
                    .is_err_and(|error| error.code == "notebook.revision_conflict"))
                .count(),
            1
        );
        assert_eq!(
            fixture
                .store
                .get(&fixture.scope, "document-a")
                .unwrap()
                .unwrap()["revision"],
            2
        );
    }

    #[test]
    fn failed_admission_rolls_back_but_preserves_recoverable_draft() {
        let fixture = Fixture::new();
        let saved = fixture
            .store
            .commit(&fixture.scope, fixture.request("create", None), 1)
            .unwrap();
        let mut draft = saved.document.clone();
        draft["title"] = json!("recover me");
        let checkpoint = NotebookCheckpointPutRequest {
            scope_token: fixture.token.clone(),
            instance_id: "instance-a".into(),
            draft_id: "draft-a".into(),
            document_id: "document-a".into(),
            expected_checkpoint_revision: None,
            base_revision: Some(1),
            generation: 2,
            document: draft,
            recovery_intent: None,
        };
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
            .unwrap();
        let mut request = fixture.request("save", Some(1));
        request.document = checkpoint.document.clone();
        request.draft_id = Some("draft-a".into());
        request.draft_generation = Some(2);
        assert_eq!(
            fixture
                .store
                .commit_guarded(&fixture.scope, request.clone(), 2, || Err::<(), _>(
                    NotebookError::new("identity.changed")
                ))
                .unwrap_err()
                .code,
            "identity.changed"
        );
        assert_eq!(
            fixture
                .store
                .get(&fixture.scope, "document-a")
                .unwrap()
                .unwrap(),
            saved.document
        );
        assert!(
            fixture
                .store
                .operation(&fixture.scope, "save")
                .unwrap()
                .is_none()
        );
        let checkpoints = fixture
            .store
            .checkpoints(&fixture.scope, "instance-a")
            .unwrap();
        assert_eq!(checkpoints.len(), 1);
        assert_eq!(checkpoints[0].document["title"], "recover me");
        fixture.store.commit(&fixture.scope, request, 2).unwrap();
        assert!(
            fixture
                .store
                .checkpoints(&fixture.scope, "instance-a")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn checkpoint_cas_and_new_generation_survive_older_save() {
        let fixture = Fixture::new();
        let mut checkpoint = NotebookCheckpointPutRequest {
            scope_token: fixture.token.clone(),
            instance_id: "instance-a".into(),
            draft_id: "draft-a".into(),
            document_id: "document-a".into(),
            expected_checkpoint_revision: None,
            base_revision: None,
            generation: 2,
            document: fixture.request("unused", None).document,
            recovery_intent: None,
        };
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
            .unwrap();
        assert_eq!(
            fixture
                .store
                .checkpoint_guarded(&fixture.scope, checkpoint.clone(), || Ok(()))
                .unwrap_err()
                .code,
            "notebook.revision_conflict"
        );
        checkpoint.expected_checkpoint_revision = Some(1);
        checkpoint.generation = 3;
        fixture
            .store
            .checkpoint_guarded(&fixture.scope, checkpoint, || Ok(()))
            .unwrap();
        let mut save = fixture.request("older-save", None);
        save.draft_id = Some("draft-a".into());
        save.draft_generation = Some(2);
        fixture.store.commit(&fixture.scope, save, 1).unwrap();
        assert_eq!(
            fixture
                .store
                .checkpoints(&fixture.scope, "instance-a")
                .unwrap()[0]
                .generation,
            3
        );
    }

    #[test]
    fn unknown_future_store_is_rejected_read_only_before_any_schema_or_file_change() {
        let fixture = Fixture::new();
        let directory = fixture
            .root
            .join(&fixture.scope.owner_person_id)
            .join("modules/notebook")
            .join(&fixture.scope.workspace_id);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("notebook.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE owner(singleton INTEGER PRIMARY KEY,person TEXT,workspace TEXT,version INTEGER); CREATE TABLE future_only(secret TEXT); INSERT INTO future_only VALUES('preserve exact unknown bytes');").unwrap();
        connection
            .execute(
                "INSERT INTO owner VALUES(1,?1,?2,99)",
                params![fixture.scope.owner_person_id, fixture.scope.workspace_id],
            )
            .unwrap();
        drop(connection);
        let before = fs::read(&path).unwrap();
        assert_eq!(
            fixture.store.inspect(&fixture.scope).unwrap_err().code,
            "notebook.store_version_unsupported"
        );
        assert_eq!(
            fixture
                .store
                .commit(&fixture.scope, fixture.request("must-not-write", None), 1)
                .unwrap_err()
                .code,
            "notebook.store_version_unsupported"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            1,
            "no WAL/SHM/journal or replacement is created"
        );
        let connection =
            Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let tables: u32 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            tables, 2,
            "the current schema must not be created inside an unknown future store"
        );
    }

    include!("office_tests.rs");
}
