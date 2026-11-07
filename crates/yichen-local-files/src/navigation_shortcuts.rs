use crate::{FileError, PostgresLocalFileStore};
use postgres::Transaction;
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{LOCAL_FILE_SHORTCUT_LIMIT, LocalFileShortcutView};

pub(crate) const SQL: &str = r#"
CREATE TABLE yichen_local_files.navigation_shortcuts (
 owner_binding text NOT NULL, shortcut_id text NOT NULL, display_name text NOT NULL,
 location_json jsonb NOT NULL, created_at bigint NOT NULL,
 PRIMARY KEY(owner_binding,shortcut_id)
);
CREATE TABLE yichen_local_files.navigation_shortcut_operations (
 owner_binding text NOT NULL, operation_id text NOT NULL, request_digest text NOT NULL,
 result_json jsonb NOT NULL, PRIMARY KEY(owner_binding,operation_id)
);
"#;

fn db(_: postgres::Error) -> FileError { FileError::StorageUnavailable }

fn lock_owner(tx: &mut Transaction<'_>, owner: &str) -> Result<(), FileError> {
    let digest = Sha256::digest(format!("file-navigation:{owner}").as_bytes());
    let key = i64::from_be_bytes(digest[..8].try_into().map_err(|_| FileError::StorageIntegrity)?);
    tx.query_one("SELECT pg_advisory_xact_lock($1)", &[&key]).map_err(db)?;
    Ok(())
}

fn replay(tx: &mut Transaction<'_>, owner: &str, operation: &str, digest: &str) -> Result<Option<Value>, FileError> {
    let Some(row) = tx.query_opt(
        "SELECT request_digest,result_json FROM yichen_local_files.navigation_shortcut_operations WHERE owner_binding=$1 AND operation_id=$2",
        &[&owner, &operation]).map_err(db)? else { return Ok(None); };
    if row.get::<_, String>(0) != digest { return Err(FileError::Conflict); }
    Ok(Some(row.get(1)))
}

impl PostgresLocalFileStore {
    pub(crate) fn navigation_shortcuts(&self, owner: &str) -> Result<Vec<LocalFileShortcutView>, FileError> {
        let rows = self.client()?.query(
            "SELECT shortcut_id,display_name FROM yichen_local_files.navigation_shortcuts WHERE owner_binding=$1 ORDER BY created_at,shortcut_id LIMIT $2",
            &[&owner, &(LOCAL_FILE_SHORTCUT_LIMIT as i64 + 1)]).map_err(db)?;
        if rows.len() > LOCAL_FILE_SHORTCUT_LIMIT { return Err(FileError::StorageIntegrity); }
        Ok(rows.into_iter().map(|row| LocalFileShortcutView { shortcut_id: row.get(0), display_name: row.get(1) }).collect())
    }
    pub(crate) fn navigation_shortcut(&self, owner: &str, id: &str) -> Result<Value, FileError> {
        self.client()?.query_opt(
            "SELECT location_json FROM yichen_local_files.navigation_shortcuts WHERE owner_binding=$1 AND shortcut_id=$2",
            &[&owner, &id]).map_err(db)?.map(|row| row.get(0)).ok_or(FileError::NotFound)
    }
    pub(crate) fn navigation_shortcut_replay(&self, owner: &str, operation: &str, digest: &str)
        -> Result<Option<Value>, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        replay(&mut tx, owner, operation, digest)
    }
    pub(crate) fn save_navigation_shortcut(&self, owner: &str, operation: &str, digest: &str,
        view: &LocalFileShortcutView, location: &Value, now: u64) -> Result<(LocalFileShortcutView, bool), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        lock_owner(&mut tx, owner)?;
        if let Some(value) = replay(&mut tx, owner, operation, digest)? {
            return serde_json::from_value(value).map(|view| (view, true)).map_err(|_| FileError::StorageIntegrity);
        }
        let count: i64 = tx.query_one("SELECT count(*) FROM yichen_local_files.navigation_shortcuts WHERE owner_binding=$1", &[&owner]).map_err(db)?.get(0);
        if count >= LOCAL_FILE_SHORTCUT_LIMIT as i64 { return Err(FileError::LimitExceeded); }
        tx.execute("INSERT INTO yichen_local_files.navigation_shortcuts VALUES($1,$2,$3,$4,$5)",
            &[&owner, &view.shortcut_id, &view.display_name, location,
              &i64::try_from(now).map_err(|_| FileError::InvalidRequest)?]).map_err(db)?;
        let result = serde_json::to_value(view).map_err(|_| FileError::StorageIntegrity)?;
        tx.execute("INSERT INTO yichen_local_files.navigation_shortcut_operations VALUES($1,$2,$3,$4)",
            &[&owner, &operation, &digest, &result]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        Ok((view.clone(), false))
    }
    pub(crate) fn delete_navigation_shortcut(&self, owner: &str, operation: &str, digest: &str, id: &str)
        -> Result<bool, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        lock_owner(&mut tx, owner)?;
        if let Some(value) = replay(&mut tx, owner, operation, digest)? {
            if value != serde_json::json!({ "deleted": true }) { return Err(FileError::StorageIntegrity); }
            return Ok(true);
        }
        if tx.execute("DELETE FROM yichen_local_files.navigation_shortcuts WHERE owner_binding=$1 AND shortcut_id=$2", &[&owner, &id]).map_err(db)? == 0 {
            return Err(FileError::NotFound);
        }
        tx.execute("INSERT INTO yichen_local_files.navigation_shortcut_operations VALUES($1,$2,$3,$4)",
            &[&owner, &operation, &digest, &serde_json::json!({ "deleted": true })]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        Ok(false)
    }
}
