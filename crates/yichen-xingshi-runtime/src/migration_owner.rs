use std::sync::Mutex;

use postgres::{Client, Row};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

pub const XINGSHI_MIGRATION_DATABASE_VERSION: u32 = 1;

// $3 is always the artifact role, never caller-supplied operation state. Native
// import admission precedes AUTH_BIND and only prepares private material files.
const ARTIFACT_WRITE_PHASE_SQL: &str = "(phase IN ('drafting','sealing') OR
    (phase='registered' AND COALESCE(request_json->>'kind','')='import' AND run_id IS NULL AND $3='material'))";

pub fn xingshi_migration_migration_set() -> Result<MigrationSet, &'static str> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.migration")
            .map_err(|_| "xingshi.migration.schema_invalid")?,
        vec![MigrationDefinition::new(1, include_str!("migration_owner_v1.sql"))
            .map_err(|_| "xingshi.migration.schema_invalid")?],
    )
    .map_err(|_| "xingshi.migration.schema_invalid")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationLedgerOperation {
    pub operation_id: String,
    pub workspace_id: String,
    pub owner_id: String,
    pub principal_id: String,
    pub device_id: String,
    pub click_key: String,
    pub captured_scope_sha256: String,
    pub request: Value,
    pub phase: String,
    pub revision: u64,
    pub run_id: Option<String>,
    pub state: Value,
    pub error_code: Option<String>,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationLedgerArtifact {
    pub operation_id: String,
    pub artifact_id: String,
    pub role: String,
    pub entity: Value,
    pub descriptor: Value,
    pub status: String,
    pub bytes: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationExportReceipt {
    pub schema_version: u8,
    pub operation_id: String,
    pub package_id: String,
    pub artifact_id: String,
    pub captured_scope_sha256: String,
    pub inventory_sha256: String,
    pub encrypted_sha256: String,
    pub archive_bytes: u64,
    pub encrypted_bytes: u64,
    pub created_at_unix_ms: u64,
}

/// A separate workflow ledger. No method here mutates source business rows,
/// source cursors, identity qualification, formal memory or an imported DDL.
pub struct PostgresXingshiMigrationStore {
    client: Mutex<Client>,
}

impl PostgresXingshiMigrationStore {
    pub fn new(client: Client) -> Self {
        Self { client: Mutex::new(client) }
    }

    pub fn reserve(&self, operation: &MigrationLedgerOperation) -> Result<MigrationLedgerOperation, &'static str> {
        validate_registered(operation)?;
        let mut client = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let mut transaction = client.transaction().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        transaction.execute(
            "INSERT INTO yichen_xingshi_migration.operations
             (operation_id, workspace_id, owner_id, principal_id, device_id, click_key,
              captured_scope_sha256, request_json, phase, revision, state_json,
              created_at_unix_ms, expires_at_unix_ms, updated_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'registered',1,$9,$10,$11,$10)
             ON CONFLICT (workspace_id, owner_id, principal_id, device_id, click_key) DO NOTHING",
            &[&operation.operation_id, &operation.workspace_id, &operation.owner_id,
              &operation.principal_id, &operation.device_id, &operation.click_key,
              &operation.captured_scope_sha256, &operation.request, &operation.state,
              &number(operation.created_at_unix_ms)?, &number(operation.expires_at_unix_ms)?],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let row = transaction.query_one(
            "SELECT * FROM yichen_xingshi_migration.operations
             WHERE workspace_id=$1 AND owner_id=$2 AND principal_id=$3 AND device_id=$4 AND click_key=$5",
            &[&operation.workspace_id, &operation.owner_id, &operation.principal_id, &operation.device_id, &operation.click_key],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let retained = decode_operation(&row)?;
        if retained.operation_id != operation.operation_id
            || retained.captured_scope_sha256 != operation.captured_scope_sha256
            || retained.request != operation.request
        {
            return Err("xingshi.migration.request_conflict");
        }
        transaction.commit().map_err(|_| "xingshi.migration.ledger_commit_uncertain")?;
        Ok(retained)
    }

    pub fn operation(
        &self, operation_id: &str, workspace_id: &str, owner_id: &str, principal_id: &str, device_id: &str,
    ) -> Result<Option<MigrationLedgerOperation>, &'static str> {
        check_hex(operation_id, 64)?;
        self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?
            .query_opt(
                "SELECT * FROM yichen_xingshi_migration.operations WHERE operation_id=$1 AND workspace_id=$2
                 AND owner_id=$3 AND principal_id=$4 AND device_id=$5",
                &[&operation_id, &workspace_id, &owner_id, &principal_id, &device_id],
            ).map_err(|_| "xingshi.migration.ledger_unavailable")?
            .as_ref().map(decode_operation).transpose()
    }

    pub fn operation_for_click(
        &self, workspace_id: &str, owner_id: &str, principal_id: &str, device_id: &str, click_key: &str,
    ) -> Result<Option<MigrationLedgerOperation>, &'static str> {
        if click_key.is_empty() || click_key.len() > 160 || click_key.chars().any(char::is_control) {
            return Err("xingshi.migration.request_invalid");
        }
        self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.query_opt(
            "SELECT * FROM yichen_xingshi_migration.operations WHERE workspace_id=$1 AND owner_id=$2
             AND principal_id=$3 AND device_id=$4 AND click_key=$5",
            &[&workspace_id, &owner_id, &principal_id, &device_id, &click_key],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?.as_ref().map(decode_operation).transpose()
    }

    /// CAS on the native-frozen scope. Restart does not recreate a run or grant.
    pub fn advance(
        &self, operation_id: &str, scope_sha256: &str, revision: u64,
        next_phase: &str, run_id: Option<&str>, state: &Value, now_ms: u64,
    ) -> Result<u64, &'static str> {
        check_hex(operation_id, 64)?;
        check_hex(scope_sha256, 64)?;
        check_json(state, 65_536)?;
        if !matches!(next_phase, "drafting" | "sealing")
            || run_id.is_none_or(|run| run.is_empty() || run.len() > 160 || run.chars().any(char::is_control))
        {
            return Err("xingshi.migration.request_invalid");
        }
        let row = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?
            .query_opt(
                "UPDATE yichen_xingshi_migration.operations
                 SET phase=$4, run_id=$5,
                     state_json=CASE WHEN request_json->>'kind'='import' THEN state_json || $6 ELSE $6 END,
                     revision=revision+1, updated_at_unix_ms=$7
                 WHERE operation_id=$1 AND captured_scope_sha256=$2 AND revision=$3
                   AND created_at_unix_ms<=$7 AND expires_at_unix_ms>$7
                   AND (run_id IS NULL OR run_id=$5)
                   AND ((phase='registered' AND $4='drafting')
                     OR (phase='drafting' AND $4 IN ('drafting','sealing')))
                 RETURNING revision",
                &[&operation_id, &scope_sha256, &number(revision)?, &next_phase, &run_id, &state, &number(now_ms)?],
            ).map_err(|_| "xingshi.migration.ledger_commit_uncertain")?
            .ok_or("xingshi.migration.stage_changed")?;
        positive(row.get(0))
    }

    /// Bind original owner metadata, not authority, to one already admitted
    /// import. Readback completion may outlive the task's staging expiry.
    pub fn record_import_owner_state(&self, operation_id: &str, scope_sha256: &str,
        key: &str, value: &Value) -> Result<(), &'static str> {
        check_hex(operation_id,64)?; check_hex(scope_sha256,64)?;
        validate_import_owner_state(key,value)?;
        let mut client=self.client.lock().map_err(|_|"xingshi.migration.ledger_unavailable")?;
        let mut transaction=client.transaction().map_err(|_|"xingshi.migration.ledger_unavailable")?;
        let row=transaction.query_opt("SELECT request_json,state_json FROM yichen_xingshi_migration.operations
            WHERE operation_id=$1 AND captured_scope_sha256=$2 FOR UPDATE", &[&operation_id,&scope_sha256])
            .map_err(|_|"xingshi.migration.ledger_unavailable")?.ok_or("xingshi.migration.scope_changed")?;
        let request:Value=row.get(0); let mut state:Value=row.get(1);
        if request["kind"]!="import" { return Err("xingshi.migration.operation_unknown"); }
        if let Some(previous)=state.get(key) { require_same_import_owner_state(key,previous,value)?; }
        state[key]=value.clone();
        check_json(&state,65_536)?;
        transaction.execute("UPDATE yichen_xingshi_migration.operations SET state_json=$3
            WHERE operation_id=$1 AND captured_scope_sha256=$2", &[&operation_id,&scope_sha256,&state])
            .map_err(|_|"xingshi.migration.ledger_unavailable")?;
        transaction.commit().map_err(|_|"xingshi.migration.ledger_commit_uncertain")
    }

    pub fn record_artifact(&self, scope_sha256: &str, artifact: &MigrationLedgerArtifact) -> Result<(), &'static str> {
        check_hex(scope_sha256, 64)?;
        check_hex(&artifact.operation_id, 64)?;
        check_hex(&artifact.artifact_id, 64)?;
        check_json(&artifact.entity, 4096)?;
        check_json(&artifact.descriptor, 65_536)?;
        if !matches!(artifact.role.as_str(), "material" | "guide" | "archive" | "encrypted_package")
            || artifact.status != "pending" || artifact.bytes != 0 || artifact.sha256.is_some()
        {
            return Err("xingshi.migration.request_invalid");
        }
        let mut client = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let mut transaction = client.transaction().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let operation = transaction.query_opt(
            &format!("SELECT {ARTIFACT_WRITE_PHASE_SQL} FROM yichen_xingshi_migration.operations
                WHERE operation_id=$1 AND captured_scope_sha256=$2 FOR UPDATE"),
            &[&artifact.operation_id, &scope_sha256, &artifact.role],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?
            .ok_or("xingshi.migration.scope_changed")?;
        if !operation.get::<_, bool>(0) {
            return Err("xingshi.migration.stage_changed");
        }
        let count: i64 = transaction.query_one(
            "SELECT count(*) FROM yichen_xingshi_migration.artifacts WHERE operation_id=$1", &[&artifact.operation_id],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?.get(0);
        if count >= 4104 {
            return Err("xingshi.migration.artifact_limit_exceeded");
        }
        transaction.execute(
            "INSERT INTO yichen_xingshi_migration.artifacts
             (operation_id, artifact_id, role, entity_json, descriptor_json, status, bytes)
             VALUES ($1,$2,$3,$4,$5,'pending',0)",
            &[&artifact.operation_id, &artifact.artifact_id, &artifact.role, &artifact.entity, &artifact.descriptor],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?;
        transaction.commit().map_err(|_| "xingshi.migration.ledger_commit_uncertain")
    }

    pub fn seal_artifact(
        &self, scope_sha256: &str, artifact: &MigrationLedgerArtifact,
    ) -> Result<(), &'static str> {
        check_hex(scope_sha256, 64)?;
        check_json(&artifact.entity, 4096)?;
        check_json(&artifact.descriptor, 65_536)?;
        check_hex(artifact.sha256.as_deref().ok_or("xingshi.migration.request_invalid")?, 64)?;
        if artifact.status != "sealed" || artifact.bytes > 2_147_600_000 {
            return Err("xingshi.migration.request_invalid");
        }
        let changed = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.execute(
            &format!("UPDATE yichen_xingshi_migration.artifacts SET status='sealed', bytes=$5, sha256=$6, descriptor_json=$7
             WHERE operation_id=$1 AND artifact_id=$2 AND role=$3
               AND entity_json=$4 AND status='pending'
               AND EXISTS (SELECT 1 FROM yichen_xingshi_migration.operations
                 WHERE operation_id=$1 AND captured_scope_sha256=$8 AND {ARTIFACT_WRITE_PHASE_SQL})"),
            &[&artifact.operation_id, &artifact.artifact_id, &artifact.role, &artifact.entity,
              &number(artifact.bytes)?, &artifact.sha256, &artifact.descriptor, &scope_sha256],
        ).map_err(|_| "xingshi.migration.ledger_commit_uncertain")?;
        if changed != 1 { return Err("xingshi.migration.artifact_changed"); }
        Ok(())
    }

    /// This records an already-created native entity, including after a phase
    /// change. It neither reserves a new file nor authorizes material writes.
    pub fn bind_artifact_entity(
        &self, scope_sha256: &str, operation_id: &str, artifact_id: &str, role: &str, entity: &Value,
    ) -> Result<(), &'static str> {
        check_hex(scope_sha256, 64)?;
        check_hex(operation_id, 64)?;
        check_hex(artifact_id, 64)?;
        check_json(entity, 4096)?;
        if entity.get("volume").and_then(Value::as_u64).is_none()
            || entity.get("file_id").and_then(Value::as_str).is_none_or(|id| check_hex(id, 32).is_err())
        { return Err("xingshi.migration.request_invalid"); }
        let changed = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.execute(
            "UPDATE yichen_xingshi_migration.artifacts SET entity_json=$5
             WHERE operation_id=$1 AND artifact_id=$2 AND role=$3 AND status='pending'
               AND ((entity_json->>'creation_intent')='true' OR entity_json=$5)
               AND EXISTS (SELECT 1 FROM yichen_xingshi_migration.operations
                 WHERE operation_id=$1 AND captured_scope_sha256=$4)",
            &[&operation_id, &artifact_id, &role, &scope_sha256, &entity],
        ).map_err(|_| "xingshi.migration.ledger_commit_uncertain")?;
        if changed != 1 { return Err("xingshi.migration.artifact_changed"); }
        Ok(())
    }

    pub fn artifacts(&self, operation_id: &str) -> Result<Vec<MigrationLedgerArtifact>, &'static str> {
        check_hex(operation_id, 64)?;
        self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.query(
            "SELECT * FROM yichen_xingshi_migration.artifacts WHERE operation_id=$1 ORDER BY artifact_id LIMIT 4105",
            &[&operation_id],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?.iter().map(decode_artifact).collect()
    }

    pub fn record_cleanup(
        &self, operation_id: &str, artifact_id: &str, entity: &Value, retired: bool,
    ) -> Result<(), &'static str> {
        check_hex(operation_id, 64)?;
        check_hex(artifact_id, 64)?;
        check_json(entity, 4096)?;
        let status = if retired { "retired" } else { "cleanup_unresolved" };
        let changed = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.execute(
            "UPDATE yichen_xingshi_migration.artifacts SET status=$4
             WHERE operation_id=$1 AND artifact_id=$2 AND entity_json=$3
               AND (status<>'retired' OR $4='retired')",
            &[&operation_id, &artifact_id, &entity, &status],
        ).map_err(|_| "xingshi.migration.ledger_commit_uncertain")?;
        if changed != 1 { return Err("xingshi.migration.cleanup_receipt_unresolved"); }
        Ok(())
    }

    pub fn mark_uncertain(
        &self, operation_id: &str, scope_sha256: &str, revision: u64, error_code: &str, now_ms: u64,
    ) -> Result<(), &'static str> {
        check_hex(operation_id, 64)?;
        check_hex(scope_sha256, 64)?;
        if !error_code.starts_with("xingshi.migration.") || error_code.len() > 160 || error_code.chars().any(char::is_control) {
            return Err("xingshi.migration.request_invalid");
        }
        let changed = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.execute(
            "UPDATE yichen_xingshi_migration.operations SET phase='uncertain',error_code=$4,
             revision=revision+1,updated_at_unix_ms=$5
             WHERE operation_id=$1 AND captured_scope_sha256=$2 AND revision=$3
               AND phase IN ('registered','drafting','sealing')",
            &[&operation_id, &scope_sha256, &number(revision)?, &error_code, &number(now_ms)?],
        ).map_err(|_| "xingshi.migration.ledger_commit_uncertain")?;
        if changed != 1 { return Err("xingshi.migration.stage_changed"); }
        Ok(())
    }

    pub fn export_receipt(&self, operation_id: &str) -> Result<Option<MigrationExportReceipt>, &'static str> {
        check_hex(operation_id, 64)?;
        self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?.query_opt(
            "SELECT receipt_json FROM yichen_xingshi_migration.export_receipts WHERE operation_id=$1", &[&operation_id],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?
            .map(|row| serde_json::from_value(row.get(0)).map_err(|_| "xingshi.migration.ledger_invalid")).transpose()
    }

    /// Commit receipt and phase in the ledger's one transaction. This proves an
    /// export artifact, not target reconstruction or a cross-store transaction.
    pub fn publish_export(&self, revision: u64, receipt: &MigrationExportReceipt) -> Result<(), &'static str> {
        if receipt.schema_version != 1 || receipt.archive_bytes > 2_147_483_647 || receipt.encrypted_bytes == 0 {
            return Err("xingshi.migration.request_invalid");
        }
        for value in [&receipt.operation_id, &receipt.artifact_id, &receipt.captured_scope_sha256,
            &receipt.inventory_sha256, &receipt.encrypted_sha256] { check_hex(value, 64)?; }
        check_hex(&receipt.package_id, 64)?;
        let mut client = self.client.lock().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let mut transaction = client.transaction().map_err(|_| "xingshi.migration.ledger_unavailable")?;
        let operation = transaction.query_opt(
            "SELECT phase, revision, captured_scope_sha256, state_json FROM yichen_xingshi_migration.operations
             WHERE operation_id=$1 FOR UPDATE", &[&receipt.operation_id],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?.ok_or("xingshi.migration.request_unregistered")?;
        let state: Value = operation.get(3);
        if operation.get::<_, String>(0) != "sealing" || positive(operation.get(1))? != revision
            || operation.get::<_, String>(2) != receipt.captured_scope_sha256
            || state.get("inventory_sha256").and_then(Value::as_str) != Some(receipt.inventory_sha256.as_str())
        { return Err("xingshi.migration.stage_changed"); }
        let artifact = transaction.query_opt(
            "SELECT role,status,bytes,sha256 FROM yichen_xingshi_migration.artifacts WHERE operation_id=$1 AND artifact_id=$2",
            &[&receipt.operation_id, &receipt.artifact_id],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?.ok_or("xingshi.migration.artifact_unavailable")?;
        if artifact.get::<_, String>(0) != "encrypted_package" || artifact.get::<_, String>(1) != "sealed"
            || positive(artifact.get(2))? != receipt.encrypted_bytes
            || artifact.get::<_, Option<String>>(3).as_deref() != Some(receipt.encrypted_sha256.as_str())
        { return Err("xingshi.migration.artifact_changed"); }
        transaction.execute(
            "INSERT INTO yichen_xingshi_migration.export_receipts (operation_id,package_id,artifact_id,receipt_json,created_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5)",
            &[&receipt.operation_id, &receipt.package_id, &receipt.artifact_id,
              &serde_json::to_value(receipt).map_err(|_| "xingshi.migration.ledger_invalid")?, &number(receipt.created_at_unix_ms)?],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?;
        transaction.execute(
            "UPDATE yichen_xingshi_migration.operations SET phase='exported',revision=revision+1,
             state_json=$2,updated_at_unix_ms=$3 WHERE operation_id=$1",
            &[&receipt.operation_id, &json!({"inventory_sha256": receipt.inventory_sha256, "package_id": receipt.package_id}),
              &number(receipt.created_at_unix_ms)?],
        ).map_err(|_| "xingshi.migration.ledger_unavailable")?;
        transaction.commit().map_err(|_| "xingshi.migration.ledger_commit_uncertain")
    }
}

fn validate_import_owner_state(key:&str,value:&Value)->Result<(),&'static str> {
    check_json(value,32_768)?;
    let allowed:&[&str]=match key {
        "import_requirements"=>&["schema_version","package_id","inventory_sha256","persona_required","persona_material_id","persona_material_sha256"],
        "import_memory_preparation"=>&["material_id","material_sha256","prepared_at_unix_ms"],
        "import_persona_pending"=>&["material_id","material_sha256","error_code"],
        "import_persona"=>&["material_id","material_sha256","frozen","target_static_sha256","proposal_creation_attempted","proposal_id","readback"],
        _=>return Err("xingshi.migration.required_owner_invalid"),
    };
    if value.as_object().is_none_or(|object|object.keys().any(|key|!allowed.contains(&key.as_str()))) {
        return Err("xingshi.migration.required_owner_invalid");
    }
    let hash=|field:&str| value.get(field).and_then(Value::as_str)
        .ok_or("xingshi.migration.required_owner_invalid").and_then(|value|check_hex(value,64));
    match key {
        "import_requirements"=>{
            if value["schema_version"]!=1 || !value["persona_required"].is_boolean() {
                return Err("xingshi.migration.required_owner_invalid");
            }
            hash("package_id")?; hash("inventory_sha256")?;
            if value.as_object().map(|object|object.len())!=Some(if value["persona_required"]==true {6}else{4}) {
                return Err("xingshi.migration.required_owner_invalid");
            }
            if value["persona_required"]==true { hash("persona_material_id")?; hash("persona_material_sha256")?; }
        }
        "import_memory_preparation"=>{
            hash("material_id")?; hash("material_sha256")?;
            if value["prepared_at_unix_ms"].as_u64().is_none_or(|value|value==0) {
                return Err("xingshi.migration.required_owner_invalid");
            }
        }
        "import_persona_pending"=>{
            hash("material_id")?; hash("material_sha256")?;
            if value["error_code"].as_str().is_none_or(|value| !value.starts_with("xingshi.migration.")
                || value.len()>160 || value.chars().any(char::is_control)) {
                return Err("xingshi.migration.required_owner_invalid");
            }
        }
        "import_persona"=>{
            hash("material_id")?; hash("material_sha256")?; hash("target_static_sha256")?;
            if value["proposal_creation_attempted"]!=true {return Err("xingshi.migration.required_owner_invalid");}
            let frozen=&value["frozen"];
            if frozen.as_object().is_none_or(|object|object.len()!=4 || object.keys().any(|key|
                !["candidate_ref","candidate_sha256","candidate_byte_length","base_revision"].contains(&key.as_str()))) {
                return Err("xingshi.migration.required_owner_invalid");
            }
            for field in ["candidate_sha256","base_revision"] {
                check_hex(frozen.get(field).and_then(Value::as_str).ok_or("xingshi.migration.required_owner_invalid")?,64)?;
            }
            if frozen["candidate_ref"].as_str().is_none_or(|value|value.is_empty()||value.len()>1024)
                || frozen["candidate_byte_length"].as_u64().is_none_or(|value|value==0||value>4*1024*1024) {
                return Err("xingshi.migration.required_owner_invalid");
            }
            if let Some(proposal)=value.get("proposal_id") {
                if proposal.as_str().is_none_or(|value|value.is_empty()||value.len()>160||value.chars().any(char::is_control)) {
                    return Err("xingshi.migration.required_owner_invalid");
                }
            }
            if let Some(readback)=value.get("readback") {
                if readback.as_object().is_none_or(|object|object.len()!=6 || object.keys().any(|key|
                    !["proposal_id","owner_receipt_sha256","owner_revision","target_static_sha256","matched","confirmed_at_unix_ms"].contains(&key.as_str()))) {
                    return Err("xingshi.migration.required_owner_invalid");
                }
                if readback["matched"]!=true || readback["owner_revision"]!=value["target_static_sha256"]
                    || readback["target_static_sha256"]!=value["target_static_sha256"]
                    || readback["proposal_id"]!=value["proposal_id"]
                    || readback["confirmed_at_unix_ms"].as_u64().is_none_or(|value|value==0) {
                    return Err("xingshi.migration.required_owner_invalid");
                }
                check_hex(readback.get("owner_receipt_sha256").and_then(Value::as_str)
                    .ok_or("xingshi.migration.required_owner_invalid")?,64)?;
            }
        }
        _=>return Err("xingshi.migration.required_owner_invalid"),
    }
    Ok(())
}

#[cfg(test)]
mod required_owner_tests {
    use super::*;

    fn binding()->Value {
        serde_json::json!({"material_id":"a".repeat(64),"material_sha256":"b".repeat(64),
            "target_static_sha256":"c".repeat(64),"proposal_creation_attempted":true,
            "frozen":{"candidate_ref":"governance/candidates/native.json","candidate_sha256":"d".repeat(64),
                "candidate_byte_length":1024,"base_revision":"e".repeat(64)}})
    }

    #[test]
    fn required_owner_metadata_rejects_body_fields_missing_hash_and_false_confirmation() {
        let valid=binding(); assert!(validate_import_owner_state("import_persona",&valid).is_ok());
        let mut body=valid.clone();body["private_body"]=serde_json::json!("not allowed");
        assert!(validate_import_owner_state("import_persona",&body).is_err());
        let mut changed=valid.clone();changed["material_sha256"]=serde_json::json!(null);
        assert!(validate_import_owner_state("import_persona",&changed).is_err());
        let mut false_read=valid.clone();false_read["proposal_id"]=serde_json::json!("original-proposal");
        false_read["readback"]=serde_json::json!({"proposal_id":"original-proposal","matched":false,
            "owner_revision":"c".repeat(64),"target_static_sha256":"c".repeat(64),
            "owner_receipt_sha256":"f".repeat(64),"confirmed_at_unix_ms":1});
        assert!(validate_import_owner_state("import_persona",&false_read).is_err());
    }

    #[test]
    fn required_owner_association_allows_only_original_proposal_and_once_confirmed_readback() {
        let intent=binding(); let mut proposed=intent.clone();proposed["proposal_id"]=serde_json::json!("original-proposal");
        assert!(require_same_import_owner_state("import_persona",&intent,&proposed).is_ok());
        let mut confirmed=proposed.clone();confirmed["readback"]=serde_json::json!({"proposal_id":"original-proposal","matched":true,
            "owner_revision":"c".repeat(64),"target_static_sha256":"c".repeat(64),
            "owner_receipt_sha256":"f".repeat(64),"confirmed_at_unix_ms":1});
        assert!(validate_import_owner_state("import_persona",&confirmed).is_ok());
        assert!(require_same_import_owner_state("import_persona",&proposed,&confirmed).is_ok());
        assert!(require_same_import_owner_state("import_persona",&confirmed,&confirmed).is_ok());
        assert!(require_same_import_owner_state("import_persona",&confirmed,&proposed).is_err());
        let mut foreign=confirmed.clone();foreign["proposal_id"]=serde_json::json!("another-proposal");
        assert!(require_same_import_owner_state("import_persona",&confirmed,&foreign).is_err());
        let required=serde_json::json!({"schema_version":1,"package_id":"a".repeat(64),"inventory_sha256":"b".repeat(64),
            "persona_required":true,"persona_material_id":"c".repeat(64),"persona_material_sha256":"d".repeat(64)});
        let memory_only=serde_json::json!({"schema_version":1,"package_id":"a".repeat(64),"inventory_sha256":"b".repeat(64),"persona_required":false});
        assert!(require_same_import_owner_state("import_requirements",&required,&memory_only).is_err());
    }
}

fn require_same_import_owner_state(key:&str,old:&Value,new:&Value)->Result<(),&'static str> {
    if key=="import_persona_pending" {
        return if old["material_id"]==new["material_id"] && old["material_sha256"]==new["material_sha256"] {
            Ok(())
        } else {Err("xingshi.migration.required_owner_changed")};
    }
    if key!="import_persona" { return if old==new {Ok(())} else {Err("xingshi.migration.required_owner_changed")}; }
    for field in ["material_id","material_sha256","frozen","target_static_sha256"] {
        if old[field]!=new[field] { return Err("xingshi.migration.required_owner_changed"); }
    }
    for field in ["proposal_id","readback"] {
        if old.get(field).is_some_and(|previous|new.get(field)!=Some(previous)) {
            return Err("xingshi.migration.required_owner_changed");
        }
    }
    Ok(())
}

fn validate_registered(value: &MigrationLedgerOperation) -> Result<(), &'static str> {
    check_hex(&value.operation_id, 64)?;
    check_hex(&value.captured_scope_sha256, 64)?;
    for text in [&value.workspace_id, &value.owner_id, &value.principal_id, &value.device_id, &value.click_key] {
        if text.is_empty() || text.len() > 160 || text.chars().any(char::is_control) {
            return Err("xingshi.migration.request_invalid");
        }
    }
    check_json(&value.request, 65_536)?;
    check_json(&value.state, 65_536)?;
    if value.phase != "registered" || value.revision != 1 || value.run_id.is_some() || value.error_code.is_some()
        || value.created_at_unix_ms == 0 || value.updated_at_unix_ms != value.created_at_unix_ms
        || value.expires_at_unix_ms <= value.created_at_unix_ms
        || value.expires_at_unix_ms - value.created_at_unix_ms > 3_600_000
    { return Err("xingshi.migration.request_invalid"); }
    Ok(())
}

fn decode_operation(row: &Row) -> Result<MigrationLedgerOperation, &'static str> {
    Ok(MigrationLedgerOperation {
        operation_id: row.get("operation_id"), workspace_id: row.get("workspace_id"),
        owner_id: row.get("owner_id"), principal_id: row.get("principal_id"), device_id: row.get("device_id"),
        click_key: row.get("click_key"), captured_scope_sha256: row.get("captured_scope_sha256"),
        request: row.get("request_json"), phase: row.get("phase"), revision: positive(row.get("revision"))?,
        run_id: row.get("run_id"), state: row.get("state_json"), error_code: row.get("error_code"),
        created_at_unix_ms: positive(row.get("created_at_unix_ms"))?,
        expires_at_unix_ms: positive(row.get("expires_at_unix_ms"))?,
        updated_at_unix_ms: positive(row.get("updated_at_unix_ms"))?,
    })
}

fn decode_artifact(row: &Row) -> Result<MigrationLedgerArtifact, &'static str> {
    Ok(MigrationLedgerArtifact {
        operation_id: row.get("operation_id"), artifact_id: row.get("artifact_id"), role: row.get("role"),
        entity: row.get("entity_json"), descriptor: row.get("descriptor_json"), status: row.get("status"),
        bytes: positive(row.get("bytes"))?, sha256: row.get("sha256"),
    })
}

fn check_hex(value: &str, length: usize) -> Result<(), &'static str> {
    if value.len() != length || !value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        Err("xingshi.migration.request_invalid")
    } else { Ok(()) }
}
fn check_json(value: &Value, maximum: usize) -> Result<(), &'static str> {
    if !value.is_object() || serde_json::to_vec(value).map_err(|_| "xingshi.migration.request_invalid")?.len() > maximum {
        Err("xingshi.migration.request_invalid")
    } else { Ok(()) }
}
fn number(value: u64) -> Result<i64, &'static str> { i64::try_from(value).map_err(|_| "xingshi.migration.request_invalid") }
fn positive(value: i64) -> Result<u64, &'static str> { u64::try_from(value).map_err(|_| "xingshi.migration.ledger_invalid") }
