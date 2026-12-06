//! One current, registered structure repair. Historical package SQL is data;
//! it is never accepted as an executable definition.
use crate::canonical::canonical_sha256;
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};
use postgres::GenericClient;
use serde_json::{Value, json};

pub const ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX: &str = "row_restore_receipts_workspace_index";
const INDEX_NAME: &str = "xingshi_row_restore_receipts_workspace_idx";
const INDEX_SQL: &str = "CREATE INDEX xingshi_row_restore_receipts_workspace_idx ON yichen_xingshi.row_restore_receipts USING btree (workspace_id, restored_at_unix_ms, restore_attempt_id)";

impl PostgresXingshiFormalStore {
    pub fn inspect_known_repair_structure(
        &self,
        structure_id: &str,
    ) -> Result<Value, XingshiFormalError> {
        validate_structure(structure_id)?;
        let mut client = self.client_for_read()?;
        inspect(&mut *client)
    }
    pub fn repair_known_structure(
        &self,
        structure_id: &str,
        expected_inspection_sha256: &str,
    ) -> Result<Value, XingshiFormalError> {
        validate_structure(structure_id)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL lock_timeout='1000ms'; SET LOCAL statement_timeout='10000ms'")
            .map_err(storage)?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
                &[&"xingshi-owner-repair:row-restore-receipts-workspace-index"],
            )
            .map_err(storage)?;
        let before = inspect(&mut transaction)?;
        if before["inspection_sha256"].as_str() != Some(expected_inspection_sha256)
            || before["present"] != false
            || before["dependencies_ready"] != true
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        transaction.batch_execute(INDEX_SQL).map_err(storage)?;
        let after = inspect(&mut transaction)?;
        if after["compatible"] != true {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            ));
        }
        transaction.commit().map_err(storage)?;
        Ok(json!({"structure_id":structure_id,"disposition":"repaired","owner_readback":after}))
    }
}
fn inspect(client: &mut impl GenericClient) -> Result<Value, XingshiFormalError> {
    let dependency=client.query_one("SELECT count(*)::bigint AS matches FROM pg_catalog.pg_attribute
        WHERE attrelid=to_regclass('yichen_xingshi.row_restore_receipts') AND attnum>0 AND NOT attisdropped
        AND ((attname='workspace_id' AND atttypid='text'::regtype) OR (attname='restored_at_unix_ms' AND atttypid='bigint'::regtype)
          OR (attname='restore_attempt_id' AND atttypid='text'::regtype))",&[]).map_err(storage)?;
    let index=client.query_opt("SELECT pg_get_indexdef(index.oid) AS definition,pg_index.indisvalid
        FROM pg_catalog.pg_class AS index JOIN pg_catalog.pg_namespace AS schema ON schema.oid=index.relnamespace
        LEFT JOIN pg_catalog.pg_index ON pg_index.indexrelid=index.oid WHERE schema.nspname='yichen_xingshi' AND index.relname=$1",&[&INDEX_NAME]).map_err(storage)?;
    let current = index
        .as_ref()
        .map(|row| row.get::<_, Option<String>>("definition"))
        .flatten();
    let compatible = current.as_deref() == Some(INDEX_SQL)
        && index
            .as_ref()
            .and_then(|row| row.get::<_, Option<bool>>("indisvalid"))
            .unwrap_or(false);
    let mut value = json!({"structure_id":ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX,"object_kind":"index","present":index.is_some(),
        "compatible":compatible,"dependencies_ready":dependency.get::<_,i64>("matches")==3,
        "current_definition":current,"registered_definition":INDEX_SQL,"definition_is_data":true});
    value["inspection_sha256"] = json!(canonical_sha256(&value)?);
    Ok(value)
}
fn validate_structure(id: &str) -> Result<(), XingshiFormalError> {
    if id == ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ))
    }
}
fn storage(_: postgres::Error) -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structure_owner_is_one_current_fixed_definition_not_package_ddl() {
        assert!(validate_structure(ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX).is_ok());
        for id in [
            "event_records",
            "DROP TABLE yichen_xingshi.event_records",
            "../schema.sql",
        ] {
            assert!(validate_structure(id).is_err());
        }
        assert!(include_str!("fresh_schema.sql").contains(INDEX_SQL));
    }
}
