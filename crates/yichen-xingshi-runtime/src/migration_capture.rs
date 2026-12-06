use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use postgres::{Client, GenericClient, IsolationLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SOURCE_SCHEMA: &str = "yichen_xingshi";
const MAX_RELATIONS: usize = 1024;
const LIVE_CONTROL_RELATIONS: [&str; 4] = [
    "organizer_maintenance_leases", "organizer_workspace_leases", "organizer_write_leases",
    "reading_increment_fences",
];
const LIVE_CONTROL_FIELDS: [&str; 10] = [
    "lease_id", "holder_id", "maintenance_kind", "acquired_at_unix_ms", "expires_at_unix_ms",
    "released_at_unix_ms", "revision", "scope", "fence_id", "workspace_id",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationRelationSource {
    pub source_id: String,
    pub schema_name: String,
    pub relation_name: String,
    pub schema_sha256: String,
    pub schema: Value,
    pub capture_policy: String,
    pub row_scope: String,
    pub projected_columns: Vec<String>,
}

#[derive(Clone, Copy)]
pub struct MigrationCaptureBudget {
    pub maximum_bytes: u64,
    pub deadline: Duration,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationSourceCaptureReceipt {
    pub schema_version: u8,
    pub source_id: String,
    pub schema_sha256: String,
    pub snapshot: String,
    pub captured_at_unix_ms: u64,
    pub bytes: u64,
    pub rows: u64,
    pub sha256: String,
    pub capture_policy: String,
    pub cross_store_atomic: bool,
}

/// A dedicated captured personal-database connection, not the formal worker's
/// mutex/lease. Native source IDs are selected from the actual owned catalog;
/// callers never supply a SQL statement, host path or another schema.
pub struct PostgresXingshiMigrationCapture {
    client: Mutex<Client>,
    workspace_id: String,
}

impl PostgresXingshiMigrationCapture {
    pub fn new(client: Client, workspace_id: String) -> Result<Self, &'static str> {
        if workspace_id.is_empty() || workspace_id.len() > 160 || workspace_id.chars().any(char::is_control) {
            return Err("xingshi.migration.source_scope_invalid");
        }
        Ok(Self { client: Mutex::new(client), workspace_id })
    }

    pub fn catalog(&self) -> Result<Vec<MigrationRelationSource>, &'static str> {
        let mut client = self.client.lock().map_err(|_| "xingshi.migration.source_unavailable")?;
        let mut transaction = client.build_transaction().isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true).start().map_err(|_| "xingshi.migration.source_unavailable")?;
        transaction.batch_execute("SET LOCAL statement_timeout='5000ms'; SET LOCAL lock_timeout='1000ms'")
            .map_err(|_| "xingshi.migration.source_unavailable")?;
        let sources = catalog(&mut transaction)?;
        transaction.commit().map_err(|_| "xingshi.migration.source_unavailable")?;
        Ok(sources)
    }

    pub fn capture<W: Write>(
        &self, expected: &MigrationRelationSource, output: &mut W,
        budget: MigrationCaptureBudget, captured_at_unix_ms: u64,
        check_scope: &mut impl FnMut() -> Result<(), &'static str>,
    ) -> Result<MigrationSourceCaptureReceipt, &'static str> {
        if budget.maximum_bytes == 0 || budget.maximum_bytes > 2_147_483_647
            || budget.deadline.is_zero() || budget.deadline > Duration::from_secs(180) || captured_at_unix_ms == 0
        { return Err("xingshi.migration.budget_invalid"); }
        check_scope()?;
        let deadline = Instant::now() + budget.deadline;
        let mut client = self.client.lock().map_err(|_| "xingshi.migration.source_unavailable")?;
        let mut transaction = client.build_transaction().isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true).start().map_err(|_| "xingshi.migration.source_unavailable")?;
        transaction.query_one(
            "SELECT set_config('statement_timeout',$1,true),set_config('lock_timeout','1000ms',true),
                    set_config('yichen.migration.workspace',$2,true)",
            &[&format!("{}ms", budget.deadline.as_millis()), &self.workspace_id],
        ).map_err(|_| "xingshi.migration.source_unavailable")?;
        let current = catalog(&mut transaction)?.into_iter().find(|source| source.source_id == expected.source_id)
            .ok_or("xingshi.migration.source_changed")?;
        if &current != expected { return Err("xingshi.migration.source_changed"); }
        let snapshot: String = transaction.query_one("SELECT txid_current_snapshot()::text", &[])
            .map_err(|_| "xingshi.migration.source_unavailable")?.get(0);
        let header = json!({
            "format": "yichen.xingshi.readonly_relation.v1", "source": current,
            "snapshot": snapshot, "captured_at_unix_ms": captured_at_unix_ms,
            "historical_material_only": true, "execute_schema": false, "cross_store_atomic": false,
        });
        let mut bytes = 0u64;
        let mut rows = 0u64;
        let mut digest = Sha256::new();
        let mut header_bytes = serde_json::to_vec(&header).map_err(|_| "xingshi.migration.source_invalid")?;
        header_bytes.push(b'\n');
        write_chunk(output, &header_bytes, &mut bytes, &mut digest, budget.maximum_bytes)?;
        if matches!(current.capture_policy.as_str(), "rows" | "custom_control_rows") {
            let relation = format!("{}.{}", quote_identifier(SOURCE_SCHEMA), quote_identifier(&current.relation_name));
            let predicate = if current.row_scope == "workspace" {
                " WHERE material.workspace_id=current_setting('yichen.migration.workspace')"
            } else { "" };
            // COPY text escapes its row JSON once more, so use a CSV one-column
            // record. The format explicitly declares that standard encoding.
            let projection = if current.capture_policy == "custom_control_rows" {
                format!("SELECT {} FROM {relation} AS material{predicate}", current.projected_columns.iter()
                    .map(|column| format!("material.{}", quote_identifier(column))).collect::<Vec<_>>().join(","))
            } else { format!("SELECT material.* FROM {relation} AS material{predicate}") };
            let sql = format!("COPY (SELECT row_to_json(captured)::text FROM ({projection}) AS captured) TO STDOUT WITH (FORMAT csv)");
            let mut stream = transaction.copy_out(&sql).map_err(|_| "xingshi.migration.capture_failed")?;
            let mut buffer = zeroize::Zeroizing::new([0u8; 65_536]);
            loop {
                if Instant::now() >= deadline { return Err("xingshi.migration.capture_timeout"); }
                check_scope()?;
                let count = stream.read(&mut buffer[..]).map_err(|_| "xingshi.migration.capture_failed")?;
                if count == 0 { break; }
                rows = rows.checked_add(buffer[..count].iter().filter(|byte| **byte == b'\n').count() as u64)
                    .ok_or("xingshi.migration.capture_budget_exceeded")?;
                write_chunk(output, &buffer[..count], &mut bytes, &mut digest, budget.maximum_bytes)?;
            }
        }
        check_scope()?;
        if Instant::now() >= deadline { return Err("xingshi.migration.capture_timeout"); }
        transaction.commit().map_err(|_| "xingshi.migration.capture_failed")?;
        output.flush().map_err(|_| "xingshi.migration.io_failed")?;
        check_scope()?;
        Ok(MigrationSourceCaptureReceipt {
            schema_version: 1, source_id: current.source_id, schema_sha256: current.schema_sha256,
            snapshot, captured_at_unix_ms, bytes, rows, sha256: format!("{:x}", digest.finalize()),
            capture_policy: current.capture_policy, cross_store_atomic: false,
        })
    }
}

fn catalog(client: &mut impl GenericClient) -> Result<Vec<MigrationRelationSource>, &'static str> {
    let relations = client.query(
        "SELECT class.oid::bigint AS relation_oid,class.relname
         FROM pg_catalog.pg_class AS class JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid=class.relnamespace
         WHERE namespace.nspname=$1 AND class.relkind IN ('r','p') AND NOT class.relispartition
         ORDER BY class.relname LIMIT 1025", &[&SOURCE_SCHEMA],
    ).map_err(|_| "xingshi.migration.source_unavailable")?;
    if relations.len() > MAX_RELATIONS { return Err("xingshi.migration.source_catalog_budget_exceeded"); }
    let mut sources = Vec::with_capacity(relations.len());
    let mut catalog_bytes = 0usize;
    for relation in relations {
        let oid: i64 = relation.get("relation_oid");
        let relation_name: String = relation.get("relname");
        let columns = client.query(
            "SELECT attribute.attname,pg_catalog.format_type(attribute.atttypid,attribute.atttypmod) AS data_type,
                    attribute.attnotnull,attribute.attidentity::text,attribute.attgenerated::text,
                    pg_catalog.pg_get_expr(default_value.adbin,default_value.adrelid) AS default_expression
             FROM pg_catalog.pg_attribute AS attribute
             LEFT JOIN pg_catalog.pg_attrdef AS default_value ON default_value.adrelid=attribute.attrelid AND default_value.adnum=attribute.attnum
             WHERE attribute.attrelid::bigint=$1 AND attribute.attnum>0 AND NOT attribute.attisdropped
             ORDER BY attribute.attnum LIMIT 1601", &[&oid],
        ).map_err(|_| "xingshi.migration.source_unavailable")?;
        if columns.len() > 1600 { return Err("xingshi.migration.source_catalog_budget_exceeded"); }
        let workspace_scoped = columns.iter().any(|column| column.get::<_, String>("attname") == "workspace_id"
            && column.get::<_, String>("data_type") == "text");
        let live_control = LIVE_CONTROL_RELATIONS.contains(&relation_name.as_str());
        let custom_columns = columns.iter().map(|column| column.get::<_, String>("attname"))
            .filter(|column| live_control && !LIVE_CONTROL_FIELDS.contains(&column.as_str())).collect::<Vec<_>>();
        let projected_columns = if custom_columns.is_empty() { Vec::new() } else {
            let mut projected = custom_columns;
            if workspace_scoped { projected.insert(0, "workspace_id".to_owned()); }
            projected
        };
        let columns = columns.into_iter().map(|column| json!({
            "name": column.get::<_, String>("attname"), "type": column.get::<_, String>("data_type"),
            "not_null": column.get::<_, bool>("attnotnull"), "identity": column.get::<_, String>("attidentity"),
            "generated": column.get::<_, String>("attgenerated"), "default_expression": column.get::<_, Option<String>>("default_expression"),
        })).collect::<Vec<_>>();
        let constraints = client.query(
            "SELECT conname,pg_catalog.pg_get_constraintdef(oid,true) AS definition
             FROM pg_catalog.pg_constraint WHERE conrelid::bigint=$1 ORDER BY conname LIMIT 1025", &[&oid],
        ).map_err(|_| "xingshi.migration.source_unavailable")?;
        if constraints.len() > 1024 { return Err("xingshi.migration.source_catalog_budget_exceeded"); }
        let schema = json!({
            "schema_name": SOURCE_SCHEMA, "relation_name": relation_name, "columns": columns,
            "constraints": constraints.into_iter().map(|constraint| json!({
                "name": constraint.get::<_, String>("conname"), "definition": constraint.get::<_, String>("definition"),
            })).collect::<Vec<_>>(), "row_encoding": "postgresql_copy_csv_single_json_column",
            "executable": false,
            "live_control_fields_excluded": if live_control { LIVE_CONTROL_FIELDS.to_vec() } else { Vec::new() },
            "custom_control_capture_columns": projected_columns,
        });
        let encoded = serde_json::to_vec(&schema).map_err(|_| "xingshi.migration.source_invalid")?;
        if encoded.len() > 1_048_576 { return Err("xingshi.migration.source_catalog_budget_exceeded"); }
        catalog_bytes = catalog_bytes.checked_add(encoded.len())
            .filter(|total| *total <= 4_194_304)
            .ok_or("xingshi.migration.source_catalog_budget_exceeded")?;
        let schema_sha256 = format!("{:x}", Sha256::digest(&encoded));
        let source_id = format!("{:x}", Sha256::digest(format!("yichen.xingshi.migration.relation.v1\0{schema_sha256}")));
        sources.push(MigrationRelationSource {
            source_id, schema_name: SOURCE_SCHEMA.to_owned(), relation_name: relation_name.clone(), schema_sha256, schema,
            capture_policy: if !live_control { "rows" } else if projected_columns.is_empty() { "metadata_only" } else { "custom_control_rows" }.to_owned(),
            row_scope: if workspace_scoped { "workspace" } else { "captured_personal_database" }.to_owned(),
            projected_columns,
        });
    }
    Ok(sources)
}

fn quote_identifier(value: &str) -> String { format!("\"{}\"", value.replace('"', "\"\"")) }
fn write_chunk(
    output: &mut impl Write, chunk: &[u8], bytes: &mut u64, digest: &mut Sha256, maximum: u64,
) -> Result<(), &'static str> {
    let next = bytes.checked_add(chunk.len() as u64).filter(|next| *next <= maximum)
        .ok_or("xingshi.migration.capture_budget_exceeded")?;
    output.write_all(chunk).map_err(|_| "xingshi.migration.io_failed")?;
    digest.update(chunk);
    *bytes = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_catalog_identifiers_and_output_budget_do_not_become_sql_or_partial_success() {
        assert_eq!(quote_identifier("custom\"; DROP SCHEMA other;--"), "\"custom\"\"; DROP SCHEMA other;--\"");
        let mut output = Vec::new();
        let mut bytes = 0;
        let mut digest = Sha256::new();
        write_chunk(&mut output, b"custom", &mut bytes, &mut digest, 6).unwrap();
        assert_eq!(write_chunk(&mut output, b"x", &mut bytes, &mut digest, 6), Err("xingshi.migration.capture_budget_exceeded"));
        assert_eq!(output, b"custom");
        assert_eq!(bytes, 6);
    }
}
