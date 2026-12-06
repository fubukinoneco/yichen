use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{LocalTransferRequest, RemoteDownloadRequest, TransferRecord};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::{
    RemoteDownloadCheckpoint, RemoteDownloadPrivateStore, TransferError, TransferErrorKind,
    TransferPrivateStore,
};

const MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_transfer;
CREATE TABLE IF NOT EXISTS yichen_transfer.local_requests (
    transfer_id text PRIMARY KEY,
    job_id text NOT NULL,
    step_id text NOT NULL,
    state text NOT NULL CHECK (state IN ('pending', 'completed')),
    request_json jsonb NOT NULL,
    record_json jsonb NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE (job_id, step_id),
    CHECK ((state = 'completed') = (record_json IS NOT NULL))
);
"#;

const REMOTE_CHECKPOINT_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_transfer.remote_download_requests (
    transfer_id text PRIMARY KEY,
    job_id text NOT NULL,
    step_id text NOT NULL,
    request_json jsonb NOT NULL,
    UNIQUE (job_id, step_id)
);
CREATE TABLE IF NOT EXISTS yichen_transfer.remote_checkpoints (
    transfer_id text PRIMARY KEY,
    checkpoint_json jsonb NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
"#;

const CANONICAL_TASK_MIGRATION_SQL: &str = include_str!("task_schema.sql");
const TASK_LIFECYCLE_MIGRATION_SQL: &str = include_str!("task_lifecycle.sql");
const TASK_INTAKE_MIGRATION_SQL: &str = include_str!("task_intake.sql");
const TASK_PURPOSE_MIGRATION_SQL: &str = include_str!("task_purpose.sql");
const USERDATA_FINALIZATION_MIGRATION_SQL: &str = include_str!("task_userdata_finalization.sql");
const PERSONAL_APPEARANCE_MIGRATION_SQL: &str = include_str!("task_personal_appearance.sql");
const CONVERSATION_MEDIA_MIGRATION_SQL: &str = include_str!("task_conversation_media.sql");

pub fn transfer_migration_set() -> Result<MigrationSet, TransferError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.transfer")
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
        vec![
            MigrationDefinition::new(1, MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(2, REMOTE_CHECKPOINT_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(3, CANONICAL_TASK_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(4, TASK_LIFECYCLE_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(5, TASK_INTAKE_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(6, TASK_PURPOSE_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(7, USERDATA_FINALIZATION_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(8, PERSONAL_APPEARANCE_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
            MigrationDefinition::new(9, CONVERSATION_MEDIA_MIGRATION_SQL)
                .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?,
        ],
    )
    .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))
}

pub struct PostgresTransferStore {
    pub(super) client: Mutex<Client>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRemoteCheckpoint {
    pub checkpoint: RemoteDownloadCheckpoint,
    pub revision: u64,
}

impl PostgresTransferStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn create_pending(
        &self,
        job_id: &str,
        step_id: &str,
        request: LocalTransferRequest,
    ) -> Result<(), TransferError> {
        request
            .validate()
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        validate_id(job_id)?;
        validate_id(step_id)?;
        let value = serde_json::to_value(&request)
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        self.client()?
            .execute(
                "INSERT INTO yichen_transfer.local_requests
                 (transfer_id, job_id, step_id, state, request_json, record_json, revision)
                 VALUES ($1, $2, $3, 'pending', $4, NULL, 1)",
                &[&request.transfer_id, &job_id, &step_id, &value],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        Ok(())
    }

    pub fn create_remote_download(
        &self,
        job_id: &str,
        step_id: &str,
        request: RemoteDownloadRequest,
    ) -> Result<(), TransferError> {
        request
            .validate()
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        validate_id(job_id)?;
        validate_id(step_id)?;
        let value = serde_json::to_value(&request)
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        self.client()?
            .execute(
                "INSERT INTO yichen_transfer.remote_download_requests
                 (transfer_id, job_id, step_id, request_json) VALUES ($1, $2, $3, $4)",
                &[&request.transfer_id, &job_id, &step_id, &value],
            )
            .map_err(|error| {
                if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION) {
                    TransferError::new(TransferErrorKind::CheckpointConflict)
                } else {
                    TransferError::new(TransferErrorKind::StorageUnavailable)
                }
            })?;
        Ok(())
    }

    pub fn load_remote_download(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<RemoteDownloadRequest, TransferError> {
        validate_id(job_id)?;
        validate_id(step_id)?;
        let value: serde_json::Value = self
            .client()?
            .query_opt(
                "SELECT request_json FROM yichen_transfer.remote_download_requests
                 WHERE job_id = $1 AND step_id = $2",
                &[&job_id, &step_id],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
            .ok_or_else(|| TransferError::new(TransferErrorKind::RequestNotFound))?
            .get("request_json");
        let request = serde_json::from_value::<RemoteDownloadRequest>(value)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        request
            .validate()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        Ok(request)
    }

    pub fn completed(&self, transfer_id: &str) -> Result<Option<TransferRecord>, TransferError> {
        validate_id(transfer_id)?;
        let value = self
            .client()?
            .query_opt(
                "SELECT record_json FROM yichen_transfer.local_requests
                 WHERE transfer_id = $1 AND state = 'completed'",
                &[&transfer_id],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
            .and_then(|row| row.get::<_, Option<serde_json::Value>>("record_json"));
        value.map(parse_record).transpose()
    }

    pub fn load_remote_checkpoint(
        &self,
        transfer_id: &str,
    ) -> Result<Option<StoredRemoteCheckpoint>, TransferError> {
        validate_id(transfer_id)?;
        let row = self
            .client()?
            .query_opt(
                "SELECT checkpoint_json, revision FROM yichen_transfer.remote_checkpoints
                 WHERE transfer_id = $1",
                &[&transfer_id],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        row.map(|row| {
            let checkpoint =
                serde_json::from_value::<RemoteDownloadCheckpoint>(row.get("checkpoint_json"))
                    .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
            checkpoint.validate()?;
            let revision = u64::try_from(row.get::<_, i64>("revision"))
                .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
            Ok(StoredRemoteCheckpoint {
                checkpoint,
                revision,
            })
        })
        .transpose()
    }

    pub fn save_remote_checkpoint(
        &self,
        transfer_id: &str,
        checkpoint: &RemoteDownloadCheckpoint,
        expected_revision: Option<u64>,
        now_unix_ms: u64,
    ) -> Result<u64, TransferError> {
        validate_id(transfer_id)?;
        checkpoint.validate()?;
        if now_unix_ms == 0 {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        let value = serde_json::to_value(checkpoint)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        let now = i64::try_from(now_unix_ms)
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        match expected_revision {
            None => {
                self.client()?
                    .execute(
                        "INSERT INTO yichen_transfer.remote_checkpoints
                         (transfer_id, checkpoint_json, revision, updated_at_unix_ms)
                         VALUES ($1, $2, 1, $3)",
                        &[&transfer_id, &value, &now],
                    )
                    .map_err(|error| {
                        if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION) {
                            TransferError::new(TransferErrorKind::CheckpointConflict)
                        } else {
                            TransferError::new(TransferErrorKind::StorageUnavailable)
                        }
                    })?;
                Ok(1)
            }
            Some(expected_revision) => {
                let expected = i64::try_from(expected_revision)
                    .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
                let next = expected_revision
                    .checked_add(1)
                    .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?;
                let next_db = i64::try_from(next)
                    .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
                let updated = self
                    .client()?
                    .execute(
                        "UPDATE yichen_transfer.remote_checkpoints
                         SET checkpoint_json = $2, revision = $3, updated_at_unix_ms = $4
                         WHERE transfer_id = $1 AND revision = $5",
                        &[&transfer_id, &value, &next_db, &now, &expected],
                    )
                    .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
                if updated == 1 {
                    Ok(next)
                } else {
                    Err(TransferError::new(TransferErrorKind::CheckpointConflict))
                }
            }
        }
    }

    pub fn delete_remote_checkpoint(
        &self,
        transfer_id: &str,
        expected_revision: u64,
    ) -> Result<(), TransferError> {
        validate_id(transfer_id)?;
        let expected = i64::try_from(expected_revision)
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let deleted = self
            .client()?
            .execute(
                "DELETE FROM yichen_transfer.remote_checkpoints
                 WHERE transfer_id = $1 AND revision = $2",
                &[&transfer_id, &expected],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if deleted == 1 {
            Ok(())
        } else {
            Err(TransferError::new(TransferErrorKind::CheckpointConflict))
        }
    }

    fn client(&self) -> Result<std::sync::MutexGuard<'_, Client>, TransferError> {
        self.client
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))
    }
}

impl TransferPrivateStore for PostgresTransferStore {
    fn load(&self, job_id: &str, step_id: &str) -> Result<LocalTransferRequest, TransferError> {
        validate_id(job_id)?;
        validate_id(step_id)?;
        let value: serde_json::Value = self
            .client()?
            .query_opt(
                "SELECT request_json FROM yichen_transfer.local_requests
                 WHERE job_id = $1 AND step_id = $2 AND state = 'pending'",
                &[&job_id, &step_id],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?
            .ok_or_else(|| TransferError::new(TransferErrorKind::RequestNotFound))?
            .get("request_json");
        serde_json::from_value::<LocalTransferRequest>(value)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))
    }

    fn store_completed(&self, record: &TransferRecord) -> Result<(), TransferError> {
        record
            .validate()
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let value = serde_json::to_value(record)
            .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        let updated = self
            .client()?
            .execute(
                "UPDATE yichen_transfer.local_requests SET state = 'completed',
                 record_json = $2, revision = revision + 1
                 WHERE transfer_id = $1 AND job_id = $3 AND state = 'pending'",
                &[&record.transfer_id, &value, &record.job_id],
            )
            .map_err(|_| TransferError::new(TransferErrorKind::StorageUnavailable))?;
        if updated == 1 {
            Ok(())
        } else {
            Err(TransferError::new(TransferErrorKind::StorageIntegrity))
        }
    }
}

impl RemoteDownloadPrivateStore for PostgresTransferStore {
    fn load_remote_request(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<RemoteDownloadRequest, TransferError> {
        self.load_remote_download(job_id, step_id)
    }

    fn load_remote_checkpoint(
        &self,
        transfer_id: &str,
    ) -> Result<Option<StoredRemoteCheckpoint>, TransferError> {
        PostgresTransferStore::load_remote_checkpoint(self, transfer_id)
    }

    fn save_remote_checkpoint(
        &self,
        transfer_id: &str,
        checkpoint: &RemoteDownloadCheckpoint,
        expected_revision: Option<u64>,
        now_unix_ms: u64,
    ) -> Result<u64, TransferError> {
        PostgresTransferStore::save_remote_checkpoint(
            self,
            transfer_id,
            checkpoint,
            expected_revision,
            now_unix_ms,
        )
    }

    fn delete_remote_checkpoint(
        &self,
        transfer_id: &str,
        expected_revision: u64,
    ) -> Result<(), TransferError> {
        PostgresTransferStore::delete_remote_checkpoint(self, transfer_id, expected_revision)
    }
}

fn parse_record(value: serde_json::Value) -> Result<TransferRecord, TransferError> {
    let record: TransferRecord = serde_json::from_value(value)
        .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
    record
        .validate()
        .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))?;
    Ok(record)
}

fn validate_id(value: &str) -> Result<(), TransferError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        Err(TransferError::new(TransferErrorKind::InvalidRequest))
    } else {
        Ok(())
    }
}
