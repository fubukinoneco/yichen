use crate::{FileError, PostgresLocalFileStore, storage::{db, operation_namespace_lock}};
use serde_json::Value;

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.native_source_preparations
 ADD COLUMN transfer_request_json jsonb NULL CHECK(transfer_request_json IS NULL OR jsonb_typeof(transfer_request_json)='object'),
 ADD COLUMN transfer_descriptor_json jsonb NULL CHECK(transfer_descriptor_json IS NULL OR jsonb_typeof(transfer_descriptor_json)='object'),
 ADD CONSTRAINT native_source_transfer_descriptor_requires_request CHECK(transfer_descriptor_json IS NULL OR transfer_request_json IS NOT NULL);
ALTER TABLE yichen_local_files.staging
 ADD COLUMN transfer_request_json jsonb NULL CHECK(transfer_request_json IS NULL OR jsonb_typeof(transfer_request_json)='object'),
 ADD COLUMN transfer_descriptor_json jsonb NULL CHECK(transfer_descriptor_json IS NULL OR jsonb_typeof(transfer_descriptor_json)='object'),
 ADD CONSTRAINT staging_transfer_descriptor_requires_request CHECK(transfer_descriptor_json IS NULL OR transfer_request_json IS NOT NULL);
"#;

pub(crate) const FINISH_SQL: &str = r#"
ALTER TABLE yichen_local_files.native_source_preparations
 ADD COLUMN transfer_finish_json jsonb NULL CHECK(transfer_finish_json IS NULL OR jsonb_typeof(transfer_finish_json)='object'),
 ADD CONSTRAINT native_source_finish_requires_binding CHECK(transfer_finish_json IS NULL OR (transfer_request_json IS NOT NULL AND transfer_descriptor_json IS NOT NULL));
"#;

#[derive(Clone, Copy)]
pub(crate) enum NativeTransferRecord { Source, Receiver }
impl NativeTransferRecord {
    fn table(self) -> &'static str {
        match self { Self::Source => "native_source_preparations", Self::Receiver => "staging" }
    }
}
impl PostgresLocalFileStore {
    /// Restart discovery only. Current native composition supplies the owner;
    /// these IDs confer no task, source or file capability. An empty store does
    /// not acquire a native lease or initialize a file worker.
    #[cfg(windows)]
    pub fn native_transfer_operation_ids_for_owner(&self, owner: &crate::TrustedFileActor,
        after: Option<&str>, limit: u16) -> Result<Vec<String>, FileError> {
        let crate::TrustedFileActor::LocalOwner { owner_id, personal_workspace_id, device_id } = owner
            else { return Err(FileError::Denied); };
        if owner_id.is_empty() || personal_workspace_id.is_empty() || device_id.is_empty() {
            return Err(FileError::Denied);
        }
        if limit == 0 || limit > 256 { return Err(FileError::LimitExceeded); }
        if let Some(after) = after { crate::domain::validate_operation(after)?; }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let Some(row) = tx.query_opt("SELECT binding_json FROM yichen_local_files.host_binding WHERE singleton=true", &[])
            .map_err(db)? else { return Ok(Vec::new()); };
        let host: crate::LocalFileHostBinding = serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)?;
        host.validate().map_err(|_| FileError::StorageIntegrity)?;
        if host.owner_person_id != *owner_id || host.personal_workspace_id != *personal_workspace_id {
            return Err(FileError::Denied);
        }
        let operations = tx.query("SELECT operation_id FROM (SELECT operation_id FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND transfer_request_json IS NOT NULL UNION ALL SELECT operation_id FROM yichen_local_files.staging WHERE actor_binding=$1 AND transfer_request_json IS NOT NULL) requests WHERE operation_id COLLATE \"C\">$2 ORDER BY operation_id COLLATE \"C\" LIMIT $3",
            &[&owner.task_owner(), &after.unwrap_or_default(), &i64::from(limit)]).map_err(db)?
            .into_iter().map(|row| row.get(0)).collect();
        tx.commit().map_err(db)?;
        Ok(operations)
    }
    pub(crate) fn native_transfer_request(&self, actor: &str, operation: &str, record: NativeTransferRecord)
        -> Result<Option<(Value, Option<Value>)>, FileError> {
        self.client()?.query_opt(&format!("SELECT transfer_request_json,transfer_descriptor_json FROM yichen_local_files.{} WHERE actor_binding=$1 AND operation_id=$2", record.table()),
            &[&actor, &operation]).map_err(db)?.map(|row| {
                let request: Option<Value> = row.get(0); let descriptor = row.get(1);
                request.map(|request| (request, descriptor))
            }).ok_or(FileError::NotFound)
    }
    pub(crate) fn bind_native_transfer_request(&self, actor: &str, operation: &str, record: NativeTransferRecord,
        request: &Value, descriptor: Option<&Value>) -> Result<(), FileError> {
        let mut client = self.client()?; let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, actor)?;
        let state = match record { NativeTransferRecord::Source => "NULL::text", NativeTransferRecord::Receiver => "preparation_state" };
        let row = tx.query_opt(&format!("SELECT transfer_request_json,transfer_descriptor_json,{state} FROM yichen_local_files.{} WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE", record.table()),
            &[&actor, &operation]).map_err(db)?.ok_or(FileError::NotFound)?;
        if matches!(record, NativeTransferRecord::Receiver)
            && !matches!(row.get::<_, Option<String>>(2).as_deref(), Some("prepared" | "bound")) {
            return Err(FileError::Conflict);
        }
        let stored: Option<Value> = row.get(0); let bound: Option<Value> = row.get(1);
        if stored.as_ref().is_some_and(|stored| stored != request) || (descriptor.is_some() && stored.is_none())
            || bound.as_ref().is_some_and(|bound| descriptor.is_some_and(|descriptor| bound != descriptor)) {
            return Err(FileError::Conflict);
        }
        tx.execute(&format!("UPDATE yichen_local_files.{} SET transfer_request_json=COALESCE(transfer_request_json,$3),transfer_descriptor_json=COALESCE(transfer_descriptor_json,$4) WHERE actor_binding=$1 AND operation_id=$2", record.table()),
            &[&actor, &operation, request, &descriptor]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }
    pub(crate) fn native_upload_finish(&self, actor: &str, operation: &str) -> Result<Option<Value>, FileError> {
        self.client()?.query_opt("SELECT transfer_finish_json FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2",
            &[&actor, &operation]).map_err(db)?.map(|row| row.get(0)).ok_or(FileError::NotFound)
    }
    pub(crate) fn reserve_native_upload_finish(&self, actor: &str, operation: &str,
        request: &Value, descriptor: &Value, finish: &Value) -> Result<(), FileError> {
        let mut client = self.client()?; let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, actor)?;
        let row = tx.query_opt("SELECT transfer_request_json,transfer_descriptor_json,transfer_finish_json FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&actor, &operation]).map_err(db)?.ok_or(FileError::NotFound)?;
        let stored_request: Option<Value> = row.get(0);
        let stored_descriptor: Option<Value> = row.get(1);
        let stored_finish: Option<Value> = row.get(2);
        if stored_request.as_ref() != Some(request) || stored_descriptor.as_ref() != Some(descriptor)
            || stored_finish.as_ref().is_some_and(|stored| stored != finish) {
            return Err(FileError::Conflict);
        }
        if stored_finish.is_none() {
            tx.execute("UPDATE yichen_local_files.native_source_preparations SET transfer_finish_json=$3 WHERE actor_binding=$1 AND operation_id=$2",
                &[&actor, &operation, finish]).map_err(db)?;
        }
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }
}
