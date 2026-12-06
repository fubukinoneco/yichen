//! A single canonical memory, not a general relation restore or SQL mapper.
//! The authenticated reader supplies physical materials. Their relational and
//! payload closure is independently checked because relation captures are not
//! a cross-relation snapshot. Repairs preserve the original logical revision.
use std::collections::{BTreeMap, BTreeSet};

use postgres::{GenericClient, IsolationLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::canonical::canonical_sha256;
use crate::formal_memory_maintenance::{
    FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE, PrivilegedReauthAuthenticationSource,
    VerifiedFormalMemoryMaintenanceReauth,
};
use crate::model::{to_i64, validate_hash, validate_identifier, validate_text};
use crate::organizer::{
    FormalMemoryInitialRevision, FormalMemorySourceReceipt, FormalMemoryZones,
    organizer_advisory_lock, organizer_input_from_storage, render_formal_memory_zones,
    validate_canonical_memory_id,
};
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

pub const FORMAL_MEMORY_REPAIR_RELATIONS: &[&str] = &[
    "formal_memory_identity_registry",
    "formal_memory_records",
    "formal_memory_source_receipts",
    "formal_memory_revisions",
    "formal_memory_organizer_inputs",
    "formal_memory_payload_segments",
    "formal_memory_identity_aliases",
];

pub fn formal_memory_repair_migration_set() -> Result<MigrationSet, &'static str> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.memoryrepair")
            .map_err(|_| "xingshi.repair.schema_invalid")?,
        vec![
            MigrationDefinition::new(1, include_str!("formal_memory_repair_receipts_v1.sql"))
                .map_err(|_| "xingshi.repair.schema_invalid")?,
        ],
    )
    .map_err(|_| "xingshi.repair.schema_invalid")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRepairMaterialProvenance {
    pub relation_name: String,
    pub material_id: String,
    pub material_sha256: String,
    pub captured_at_unix_ms: u64,
    pub schema_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRepairSourceProvenance {
    pub package_id: String,
    pub inventory_sha256: String,
    pub owner_person_id: String,
    pub workspace_id: String,
    pub materials: Vec<FormalMemoryRepairMaterialProvenance>,
    pub codec: String,
    pub logical_sha256: String,
}

/// Native-issuer input, intentionally not deserializable from a model request.
pub struct AuthenticatedFormalMemoryMaterial {
    pub provenance: FormalMemoryRepairMaterialProvenance,
    pub header: Value,
    pub rows: Vec<Value>,
}

pub struct VerifiedFormalMemoryRepairSource {
    provenance: FormalMemoryRepairSourceProvenance,
    closure: MemoryClosure,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRepairRequest {
    pub repair_attempt_id: String,
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub expected_physical_sha256: String,
    pub source: FormalMemoryRepairSourceProvenance,
    pub reason: String,
    pub actor_person_id: String,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRepairInspection {
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub physical_sha256: String,
    pub row_counts: BTreeMap<String, u64>,
    pub issues: Vec<String>,
    pub current_revision: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalMemoryRepairDisposition {
    Repaired,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRepairReceipt {
    pub receipt_schema_version: u32,
    pub disposition: FormalMemoryRepairDisposition,
    pub repair_attempt_id: String,
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub candidate_sha256: String,
    pub source: FormalMemoryRepairSourceProvenance,
    pub before_physical_sha256: String,
    pub after_physical_sha256: String,
    pub logical_readback_sha256: String,
    pub revision: u64,
    pub organizer_input_revision: u64,
    pub organizer_input_seq: u64,
    pub reauth_receipt_id: String,
    pub authentication_source: PrivilegedReauthAuthenticationSource,
    pub repaired_at_unix_ms: u64,
    pub repair_scope: String,
}

#[derive(Clone, Serialize)]
struct MemoryClosure {
    registry: Value,
    record: Value,
    source_receipt: Value,
    revision: Value,
    input: Value,
    aliases: Vec<Value>,
}

impl VerifiedFormalMemoryRepairSource {
    pub fn from_authenticated_materials(
        package_id: String,
        inventory_sha256: String,
        owner_person_id: String,
        workspace_id: String,
        canonical_memory_id: &str,
        materials: Vec<AuthenticatedFormalMemoryMaterial>,
    ) -> Result<Self, XingshiFormalError> {
        validate_hash(&package_id)?;
        validate_hash(&inventory_sha256)?;
        validate_identifier(&owner_person_id)?;
        validate_identifier(&workspace_id)?;
        validate_canonical_memory_id(canonical_memory_id)?;
        let mut rows = BTreeMap::new();
        let mut provenance = Vec::new();
        let mut legacy = None;
        for material in materials {
            let name = material.provenance.relation_name.as_str();
            if !FORMAL_MEMORY_REPAIR_RELATIONS.contains(&name) || rows.contains_key(name) {
                return Err(invalid("xingshi.repair.source_relation_invalid"));
            }
            validate_material_schema(&material)?;
            let old = material.header["source"]["schema"]["columns"]
                .as_array()
                .ok_or_else(|| invalid("xingshi.repair.unsupported_schema"))?
                .iter()
                .all(|column| column["name"] != "payload_storage");
            if matches!(
                name,
                "formal_memory_records" | "formal_memory_organizer_inputs"
            ) {
                if legacy.is_some_and(|expected| expected != old) {
                    return Err(invalid("xingshi.repair.source_inconsistent"));
                }
                legacy = Some(old);
            }
            for row in &material.rows {
                if row["workspace_id"] != workspace_id
                    || row["canonical_memory_id"] != canonical_memory_id
                {
                    return Err(invalid("xingshi.repair.source_scope_mismatch"));
                }
                validate_row_shape(name, row, old)?;
            }
            rows.insert(name.to_owned(), material.rows);
            provenance.push(material.provenance);
        }
        for name in &FORMAL_MEMORY_REPAIR_RELATIONS[..5] {
            if !rows.contains_key(*name) {
                return Err(invalid("xingshi.repair.source_missing_relation"));
            }
        }
        let closure = closure_from_rows(&rows, legacy == Some(true))?;
        validate_closure(&closure, &workspace_id, canonical_memory_id)?;
        provenance.sort_by(|left, right| left.relation_name.cmp(&right.relation_name));
        let logical_sha256 = canonical_sha256(&closure)?;
        Ok(Self {
            provenance: FormalMemoryRepairSourceProvenance {
                package_id,
                inventory_sha256,
                owner_person_id,
                workspace_id,
                materials: provenance,
                codec: if legacy == Some(true) {
                    "formal-memory-v4-inline"
                } else {
                    "formal-memory-v5-v6-physical"
                }
                .to_owned(),
                logical_sha256,
            },
            closure,
        })
    }

    pub fn provenance(&self) -> &FormalMemoryRepairSourceProvenance {
        &self.provenance
    }

    pub fn summary(&self) -> Value {
        json!({"source":self.provenance,"canonical_memory_id":self.closure.record["canonical_memory_id"],
            "revision":self.closure.record["revision"],"organizer_input_revision":self.closure.input["input_revision"],
            "organizer_input_seq":self.closure.input["organizer_input_seq"],
            "content_bytes":self.closure.record["content"].as_str().map(str::len),
            "repair_scope":"physical_reconstitution_original_revision","reprocess":false,"data_not_authority":true})
    }
}

pub fn formal_memory_repair_candidate_sha256(
    request: &FormalMemoryRepairRequest,
) -> Result<String, XingshiFormalError> {
    validate_request(request)?;
    let mut value = serde_json::to_value(request).map_err(|_| integrity())?;
    value
        .as_object_mut()
        .ok_or_else(integrity)?
        .remove("now_unix_ms");
    canonical_sha256(
        &json!({"schema_version":1,"kind":"formal_memory_compound_repair","request":value}),
    )
}

impl PostgresXingshiFormalStore {
    /// Physical only: malformed manifests or absent parents cannot prevent CAS.
    pub fn inspect_formal_memory_repair(
        &self,
        workspace: &str,
        memory: &str,
    ) -> Result<FormalMemoryRepairInspection, XingshiFormalError> {
        validate_identifier(workspace)?;
        validate_canonical_memory_id(memory)?;
        let mut client = self.client_for_read()?;
        let mut tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(database)?;
        let rows = physical_rows(&mut tx, workspace, memory)?;
        let result = inspection(workspace, memory, &rows)?;
        tx.commit().map_err(database)?;
        Ok(result)
    }

    pub fn formal_memory_repair_status(
        &self,
        request: &FormalMemoryRepairRequest,
    ) -> Result<Option<FormalMemoryRepairReceipt>, XingshiFormalError> {
        let hash = formal_memory_repair_candidate_sha256(request)?;
        let mut client = self.client_for_read()?;
        existing_receipt(&mut *client, request, &hash)
    }

    pub fn repair_formal_memory(
        &self,
        request: &FormalMemoryRepairRequest,
        source: &VerifiedFormalMemoryRepairSource,
        reauth: &VerifiedFormalMemoryMaintenanceReauth,
    ) -> Result<FormalMemoryRepairReceipt, XingshiFormalError> {
        let hash = formal_memory_repair_candidate_sha256(request)?;
        validate_reauth(request, reauth, &hash)?;
        if request.source != source.provenance
            || source.closure.record["canonical_memory_id"] != request.canonical_memory_id
        {
            return Err(invalid("xingshi.repair.source_changed"));
        }
        validate_closure(
            &source.closure,
            &request.workspace_id,
            &request.canonical_memory_id,
        )?;
        let mut client = self.client()?;
        let mut tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::Serializable)
            .start()
            .map_err(database)?;
        organizer_advisory_lock(&mut tx, &request.workspace_id)?;
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[&format!(
                "formal-memory-repair-attempt:{}",
                request.repair_attempt_id
            )],
        )
        .map_err(database)?;
        if let Some(receipt) = existing_receipt(&mut tx, request, &hash)? {
            tx.commit().map_err(database)?;
            return Ok(receipt);
        }
        let now = to_i64(request.now_unix_ms)?;
        if tx
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.reading_increment_fences WHERE workspace_id=$1
            AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2",
                &[&request.workspace_id, &now],
            )
            .map_err(database)?
            .is_some()
        {
            return Err(conflict());
        }
        let before = physical_rows(&mut tx, &request.workspace_id, &request.canonical_memory_id)?;
        if physical_hash(&before)? != request.expected_physical_sha256 {
            return Err(conflict());
        }
        if inspection(&request.workspace_id, &request.canonical_memory_id, &before)?
            .issues
            .is_empty()
        {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::Conflict,
                "xingshi.repair.target_healthy",
            ));
        }
        validate_target_context(&mut tx, request, &before, &source.closure)?;
        // Every write is fixed by this owner. Complete logical write intent
        // deliberately bypasses decoding damaged OLD segments in the writer.
        apply_closure(&mut tx, &source.closure)?;
        let readback =
            logical_readback(&mut tx, &request.workspace_id, &request.canonical_memory_id)?;
        validate_closure(
            &readback,
            &request.workspace_id,
            &request.canonical_memory_id,
        )?;
        let readback_hash = canonical_sha256(&readback)?;
        if readback_hash != source.provenance.logical_sha256 {
            return Err(integrity());
        }
        tx.query_one(
            "SELECT yichen_xingshi.assert_current_formal_memory_payload($1,$2)",
            &[&request.workspace_id, &request.canonical_memory_id],
        )
        .map_err(database)?;
        let after = physical_rows(&mut tx, &request.workspace_id, &request.canonical_memory_id)?;
        if !inspection(&request.workspace_id, &request.canonical_memory_id, &after)?
            .issues
            .is_empty()
        {
            return Err(invalid("xingshi.repair.target_closure_unrepaired"));
        }
        let receipt = FormalMemoryRepairReceipt {
            receipt_schema_version: 1,
            disposition: FormalMemoryRepairDisposition::Repaired,
            repair_attempt_id: request.repair_attempt_id.clone(),
            workspace_id: request.workspace_id.clone(),
            canonical_memory_id: request.canonical_memory_id.clone(),
            candidate_sha256: hash.clone(),
            source: request.source.clone(),
            before_physical_sha256: request.expected_physical_sha256.clone(),
            after_physical_sha256: physical_hash(&after)?,
            logical_readback_sha256: readback_hash,
            revision: number(&source.closure.record, "revision")?,
            organizer_input_revision: number(&source.closure.input, "input_revision")?,
            organizer_input_seq: number(&source.closure.input, "organizer_input_seq")?,
            reauth_receipt_id: reauth.receipt_id.clone(),
            authentication_source: reauth.authentication_source.clone(),
            repaired_at_unix_ms: request.now_unix_ms,
            repair_scope: "physical_reconstitution_original_revision".to_owned(),
        };
        let value = serde_json::to_value(&receipt).map_err(|_| integrity())?;
        tx.execute("INSERT INTO yichen_xingshi_repair.formal_memory_receipts
            (repair_attempt_id,workspace_id,canonical_memory_id,request_sha256,source_sha256,before_sha256,
             after_sha256,receipt_json,repaired_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            &[&request.repair_attempt_id,&request.workspace_id,&request.canonical_memory_id,&hash,
              &request.source.logical_sha256,&receipt.before_physical_sha256,&receipt.after_physical_sha256,&value,&now])
            .map_err(database)?;
        tx.commit().map_err(database)?;
        Ok(receipt)
    }
}

fn validate_request(request: &FormalMemoryRepairRequest) -> Result<(), XingshiFormalError> {
    for identifier in [
        &request.repair_attempt_id,
        &request.workspace_id,
        &request.actor_person_id,
    ] {
        validate_identifier(identifier)?;
    }
    validate_canonical_memory_id(&request.canonical_memory_id)?;
    validate_hash(&request.expected_physical_sha256)?;
    validate_hash(&request.source.package_id)?;
    validate_hash(&request.source.inventory_sha256)?;
    validate_hash(&request.source.logical_sha256)?;
    validate_text(&request.reason, false, 2048)?;
    validate_identifier(&request.source.owner_person_id)?;
    if request.now_unix_ms == 0
        || request.source.workspace_id != request.workspace_id
        || request.source.materials.len() > 7
    {
        return Err(invalid("xingshi.repair.source_scope_mismatch"));
    }
    Ok(())
}

fn validate_reauth(
    request: &FormalMemoryRepairRequest,
    reauth: &VerifiedFormalMemoryMaintenanceReauth,
    hash: &str,
) -> Result<(), XingshiFormalError> {
    reauth.authentication_source.validate_for(
        &request.workspace_id,
        reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms,
        request.now_unix_ms,
    )?;
    if let PrivilegedReauthAuthenticationSource::NativeIdentityLoginV1 {
        formal_identity_person_id,
        ..
    } = &reauth.authentication_source
    {
        if formal_identity_person_id != &request.source.owner_person_id {
            return Err(invalid("xingshi.repair.source_scope_mismatch"));
        }
    }
    validate_identifier(&reauth.receipt_id)?;
    if reauth.actor_person_id != request.actor_person_id
        || reauth.candidate_sha256 != hash
        || reauth.proposal_id != format!("memrepair:{}", &hash[..32])
        || reauth.purpose != FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE
        || reauth.decision != "yes"
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > request.now_unix_ms
        || request.now_unix_ms >= reauth.expires_at_unix_ms
        || reauth.expires_at_unix_ms - reauth.issued_at_unix_ms > 300_000
    {
        return Err(invalid("xingshi.repair.reauthentication_invalid"));
    }
    Ok(())
}

fn existing_receipt(
    client: &mut impl GenericClient,
    request: &FormalMemoryRepairRequest,
    hash: &str,
) -> Result<Option<FormalMemoryRepairReceipt>, XingshiFormalError> {
    let row = client
        .query_opt(
            "SELECT request_sha256,receipt_json FROM yichen_xingshi_repair.formal_memory_receipts
        WHERE repair_attempt_id=$1",
            &[&request.repair_attempt_id],
        )
        .map_err(database)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.get::<_, String>(0) != hash {
        return Err(conflict());
    }
    let mut receipt: FormalMemoryRepairReceipt =
        serde_json::from_value(row.get(1)).map_err(|_| integrity())?;
    if receipt.workspace_id != request.workspace_id
        || receipt.canonical_memory_id != request.canonical_memory_id
        || receipt.source != request.source
        || receipt.candidate_sha256 != hash
    {
        return Err(integrity());
    }
    receipt.disposition = FormalMemoryRepairDisposition::Existing;
    Ok(Some(receipt))
}

// Fixed projections, including empty arrays, are the CAS domain. Historical
// rows and orphaned record/input segments for this identity are included too.
fn physical_rows(
    client: &mut impl GenericClient,
    workspace: &str,
    memory: &str,
) -> Result<BTreeMap<String, Vec<Value>>, XingshiFormalError> {
    let queries = [
        (
            "formal_memory_identity_registry",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_identity_registry m WHERE workspace_id=$1 AND (canonical_memory_id=$2 OR physical_memory_id=$2) ORDER BY canonical_memory_id",
        ),
        (
            "formal_memory_records",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_records m WHERE workspace_id=$1 AND (canonical_memory_id=$2 OR memory_id=$2) ORDER BY experienced_at_unix_ms,memory_id",
        ),
        (
            "formal_memory_source_receipts",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_source_receipts m WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY canonical_memory_id",
        ),
        (
            "formal_memory_revisions",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_revisions m WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY revision",
        ),
        (
            "formal_memory_organizer_inputs",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_organizer_inputs m WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY input_revision",
        ),
        (
            "formal_memory_payload_segments",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_payload_segments m WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind IN ('record','input') ORDER BY payload_kind,payload_revision,segment_index",
        ),
        (
            "formal_memory_identity_aliases",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_identity_aliases m WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY alias_id",
        ),
        (
            "formal_memory_m01_origins",
            "SELECT to_jsonb(m) FROM yichen_xingshi.formal_memory_m01_origins m WHERE workspace_id=$1 AND (memory_id=$2 OR destination_id=$2) ORDER BY origin_m01_seq",
        ),
    ];
    queries
        .into_iter()
        .map(|(name, sql)| {
            let rows = client
                .query(sql, &[&workspace, &memory])
                .map_err(database)?;
            Ok((
                name.to_owned(),
                rows.into_iter().map(|row| row.get(0)).collect(),
            ))
        })
        .collect()
}

fn physical_hash(rows: &BTreeMap<String, Vec<Value>>) -> Result<String, XingshiFormalError> {
    canonical_sha256(&json!({"domain":"yichen.formal-memory.physical-cas.v1","relations":rows}))
}

fn inspection(
    workspace: &str,
    memory: &str,
    rows: &BTreeMap<String, Vec<Value>>,
) -> Result<FormalMemoryRepairInspection, XingshiFormalError> {
    let mut issues = Vec::new();
    for (relation, issue) in [
        ("formal_memory_identity_registry", "missing_registry"),
        ("formal_memory_records", "missing_record"),
        ("formal_memory_source_receipts", "missing_source_receipt"),
        ("formal_memory_revisions", "missing_revision"),
        ("formal_memory_organizer_inputs", "missing_input"),
        ("formal_memory_m01_origins", "missing_m01_origin"),
    ] {
        if rows.get(relation).is_none_or(Vec::is_empty) {
            issues.push(issue.to_owned());
        }
    }
    for (relation, kind, revision_field) in [
        ("formal_memory_records", "record", "revision"),
        ("formal_memory_organizer_inputs", "input", "input_revision"),
    ] {
        for row in rows.get(relation).into_iter().flatten() {
            if decode_payload(
                row,
                kind,
                revision_field,
                rows.get("formal_memory_payload_segments")
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                false,
            )
            .is_err()
            {
                issues.push(format!("{kind}_payload_invalid"));
            }
        }
    }
    if let Some(origin) = rows
        .get("formal_memory_records")
        .and_then(|records| records.first())
        .and_then(|record| record["origin_m01_seq"].as_u64())
    {
        let alias = format!("m01:{origin}");
        if !rows
            .get("formal_memory_identity_aliases")
            .into_iter()
            .flatten()
            .any(|row| row["alias_id"] == alias && row["alias_kind"] == "m01_sequence")
        {
            issues.push("missing_origin_alias".to_owned());
        }
    }
    if !rows.get("formal_memory_records").is_none_or(Vec::is_empty)
        && closure_from_rows(rows, false)
            .and_then(|closure| validate_closure(&closure, workspace, memory))
            .is_err()
    {
        issues.push("current_closure_invalid".to_owned());
    }
    issues.sort();
    issues.dedup();
    Ok(FormalMemoryRepairInspection {
        workspace_id: workspace.to_owned(),
        canonical_memory_id: memory.to_owned(),
        physical_sha256: physical_hash(rows)?,
        row_counts: rows
            .iter()
            .map(|(name, rows)| (name.clone(), rows.len() as u64))
            .collect(),
        issues,
        current_revision: rows
            .get("formal_memory_records")
            .and_then(|rows| rows.first())
            .and_then(|row| row["revision"].as_u64()),
    })
}

fn closure_from_rows(
    rows: &BTreeMap<String, Vec<Value>>,
    legacy: bool,
) -> Result<MemoryClosure, XingshiFormalError> {
    let one = |name: &str| -> Result<Value, XingshiFormalError> {
        let rows = rows
            .get(name)
            .ok_or_else(|| invalid("xingshi.repair.source_missing_relation"))?;
        if rows.len() != 1 {
            return Err(invalid("xingshi.repair.source_not_unique"));
        }
        Ok(rows[0].clone())
    };
    let registry = one("formal_memory_identity_registry")?;
    let source_receipt = one("formal_memory_source_receipts")?;
    let physical = one("formal_memory_records")?;
    let segments = rows
        .get("formal_memory_payload_segments")
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let record = decode_payload(&physical, "record", "revision", segments, legacy)?;
    let revisions = rows
        .get("formal_memory_revisions")
        .ok_or_else(|| invalid("xingshi.repair.source_missing_revision"))?;
    let mut matches = revisions
        .iter()
        .filter(|row| row["revision"] == record["revision"]);
    let revision = matches
        .next()
        .ok_or_else(|| invalid("xingshi.repair.source_missing_revision"))?
        .clone();
    if matches.next().is_some() {
        return Err(invalid("xingshi.repair.source_not_unique"));
    }
    let inputs = rows
        .get("formal_memory_organizer_inputs")
        .ok_or_else(|| invalid("xingshi.repair.source_missing_input"))?;
    let mut matches = inputs
        .iter()
        .filter(|row| row["input_revision"] == revision["organizer_input_revision"]);
    let input = matches
        .next()
        .ok_or_else(|| invalid("xingshi.repair.source_missing_input"))?;
    let input = decode_payload(input, "input", "input_revision", segments, legacy)?;
    if matches.next().is_some() {
        return Err(invalid("xingshi.repair.source_not_unique"));
    }
    let mut aliases = rows
        .get("formal_memory_identity_aliases")
        .cloned()
        .unwrap_or_default();
    aliases.sort_by(|a, b| a["alias_id"].as_str().cmp(&b["alias_id"].as_str()));
    Ok(MemoryClosure {
        registry,
        record,
        source_receipt,
        revision,
        input,
        aliases,
    })
}

fn decode_payload(
    physical: &Value,
    kind: &str,
    revision_field: &str,
    segments: &[Value],
    legacy: bool,
) -> Result<Value, XingshiFormalError> {
    let mut logical = physical.clone();
    let storage = physical.get("payload_storage");
    if legacy && storage.is_none() {
        if physical.get("payload_manifest_json").is_some()
            || physical.get("payload_write_fields").is_some()
        {
            return Err(integrity());
        }
    } else if storage == Some(&json!("segmented")) {
        let manifest = &physical["payload_manifest_json"];
        let revision = number(physical, revision_field)?;
        let memory = string(physical, "canonical_memory_id")?;
        let expected_bytes = number(manifest, "total_bytes")?;
        let count = number(manifest, "segment_count")?;
        if manifest["schema_version"] != 1
            || manifest["codec"] != "postgres-jsonb-text.utf8.v1"
            || manifest["payload_kind"] != kind
            || manifest["canonical_memory_id"] != memory
            || manifest["payload_revision"] != revision
            || expected_bytes == 0
            || expected_bytes > 67_108_864
            || count != expected_bytes.div_ceil(65_536)
        {
            return Err(invalid("xingshi.repair.source_payload_manifest_invalid"));
        }
        validate_hash(string(manifest, "sha256")?)?;
        let mut pieces = segments
            .iter()
            .filter(|row| row["payload_kind"] == kind && row["payload_revision"] == revision)
            .collect::<Vec<_>>();
        pieces.sort_by_key(|row| row["segment_index"].as_u64());
        let mut assembled = Vec::with_capacity(expected_bytes as usize);
        if pieces.len() as u64 != count {
            return Err(invalid("xingshi.repair.source_payload_incomplete"));
        }
        for (index, piece) in pieces.into_iter().enumerate() {
            if piece["workspace_id"] != physical["workspace_id"]
                || piece["canonical_memory_id"] != memory
                || number(piece, "segment_index")? != index as u64
                || number(piece, "byte_offset")? != assembled.len() as u64
            {
                return Err(invalid("xingshi.repair.source_payload_segment_invalid"));
            }
            let bytes = decode_bytea(string(piece, "payload")?)?;
            if bytes.is_empty()
                || bytes.len() > 65_536
                || assembled.len() + bytes.len() > expected_bytes as usize
                || digest(&bytes) != string(piece, "payload_sha256")?
            {
                return Err(invalid("xingshi.repair.source_payload_segment_invalid"));
            }
            assembled.extend_from_slice(&bytes);
        }
        if assembled.len() != expected_bytes as usize
            || digest(&assembled) != string(manifest, "sha256")?
        {
            return Err(invalid("xingshi.repair.source_payload_incomplete"));
        }
        let payload: Value = serde_json::from_str(
            std::str::from_utf8(&assembled)
                .map_err(|_| invalid("xingshi.repair.source_payload_utf8_invalid"))?,
        )
        .map_err(|_| invalid("xingshi.repair.source_payload_json_invalid"))?;
        let fields = if kind == "record" {
            RECORD_PAYLOAD_FIELDS
        } else {
            INPUT_PAYLOAD_FIELDS
        };
        exact_keys(&payload, fields)?;
        for field in fields {
            logical[*field] = payload[*field].clone();
        }
    } else if storage != Some(&json!("inline")) || !physical["payload_manifest_json"].is_null() {
        return Err(invalid("xingshi.repair.unsupported_schema"));
    }
    let object = logical.as_object_mut().ok_or_else(integrity)?;
    object.remove("payload_storage");
    object.remove("payload_manifest_json");
    object.remove("payload_write_fields");
    Ok(logical)
}

fn validate_closure(
    c: &MemoryClosure,
    workspace: &str,
    memory: &str,
) -> Result<(), XingshiFormalError> {
    for row in [
        &c.registry,
        &c.record,
        &c.source_receipt,
        &c.revision,
        &c.input,
    ]
    .into_iter()
    .chain(c.aliases.iter())
    {
        if row["workspace_id"] != workspace || row["canonical_memory_id"] != memory {
            return Err(invalid("xingshi.repair.source_scope_mismatch"));
        }
    }
    let record = &c.record;
    let zones = zones_from_record(record)?;
    zones.validate()?;
    let receipt: FormalMemorySourceReceipt =
        serde_json::from_value(c.source_receipt["receipt_json"].clone())
            .map_err(|_| integrity())?;
    let revision: FormalMemoryInitialRevision =
        serde_json::from_value(c.revision["revision_json"].clone()).map_err(|_| integrity())?;
    let input = organizer_input_from_storage(
        c.input["organizer_input_json"].clone(),
        record["final_standard_information_json"].clone(),
    )?;
    let info = &record["final_standard_information_json"];
    let revision_number = number(record, "revision")?;
    let receipt_hash = hash_without(&receipt, "receipt_sha256")?;
    let input_hash = hash_without(&input, "input_sha256")?;
    let zones_hash = canonical_sha256(&zones)?;
    let renderer = if revision.maintenance.is_some() {
        render_formal_memory_zones(&zones)?
    } else {
        crate::organizer::m01_complete_content(info.as_object().ok_or_else(integrity)?)?
    };
    if c.registry["identity_kind"] != "current"
        || c.registry["physical_memory_id"] != memory
        || record["memory_id"] != memory
        || c.registry["experienced_at_unix_ms"] != record["experienced_at_unix_ms"]
        || c.registry["origin_m01_information_id"] != record["origin_m01_information_id"]
        || c.registry["origin_m01_final_hash"] != record["origin_m01_final_hash"]
        || record["content"] != renderer
        || revision_number == 0
        || input.input_schema_version != 1
        || receipt.receipt_schema_version != 1
        || revision.revision_schema_version != 1
        || input.canonical_memory_id != memory
        || receipt.canonical_memory_id != memory
        || receipt.workspace_id != workspace
        || revision.canonical_memory_id != memory
        || revision.revision != revision_number
        || c.revision["revision"] != revision_number
        || c.input["memory_revision"] != revision_number
        || input.input_revision != number(&c.input, "input_revision")?
        || input.input_revision != revision.organizer_input_revision
        || c.revision["organizer_input_revision"] != input.input_revision
        || input.input_sha256 != input_hash
        || c.input["organizer_input_sha256"] != input_hash
        || revision.organizer_input_sha256 != input_hash
        || c.revision["organizer_input_sha256"] != input_hash
        || revision.zones_sha256 != zones_hash
        || c.revision["zones_sha256"] != zones_hash
        || input.zones != zones
        || receipt.receipt_sha256 != receipt_hash
        || c.source_receipt["receipt_sha256"] != receipt_hash
        || receipt.origin_m01_seq != number(record, "origin_m01_seq")?
        || input.origin_m01_seq != receipt.origin_m01_seq
        || receipt.information_id != string(record, "origin_m01_information_id")?
        || input.information_id != receipt.information_id
        || receipt.final_hash != string(record, "origin_m01_final_hash")?
        || input.final_hash != receipt.final_hash
        || receipt.journal_content_hash != string(record, "origin_m01_journal_content_hash")?
        || input.journal_content_hash != receipt.journal_content_hash
        || c.source_receipt["origin_m01_seq"] != receipt.origin_m01_seq
        || c.source_receipt["information_id"] != receipt.information_id
        || c.source_receipt["final_hash"] != receipt.final_hash
        || c.source_receipt["journal_content_hash"] != receipt.journal_content_hash
        || c.source_receipt["received_at_unix_ms"] != receipt.received_at_unix_ms
        || c.revision["created_at_unix_ms"] != revision.created_at_unix_ms
        || info["schema_name"] != "beichen.final_standard_information"
        || info["schema_version"] != "1.0"
        || info["information_id"] != receipt.information_id
        || info["final_hash"] != receipt.final_hash
        || input.renderer_version != crate::FORMAL_MEMORY_RENDERER_VERSION
        || input.projection_version != crate::FORMAL_MEMORY_PROJECTION_VERSION
        || number(&c.input, "organizer_input_seq")? == 0
    {
        return Err(invalid("xingshi.repair.source_inconsistent"));
    }
    let initial = c.input["origin_kind"] == "initial";
    if initial != !c.input["origin_m01_seq"].is_null()
        || (initial && c.input["origin_m01_seq"] != receipt.origin_m01_seq)
        || !["initial", "human_revision", "recovery", "error_replacement"]
            .iter()
            .any(|kind| c.input["origin_kind"] == *kind)
    {
        return Err(invalid("xingshi.repair.source_inconsistent"));
    }
    let mut aliases = BTreeSet::new();
    for alias in &c.aliases {
        if alias["alias_kind"] != "m01_sequence" || !aliases.insert(string(alias, "alias_id")?) {
            return Err(integrity());
        }
    }
    if !aliases.contains(format!("m01:{}", receipt.origin_m01_seq).as_str()) {
        return Err(invalid("xingshi.repair.source_missing_origin_alias"));
    }
    Ok(())
}

fn zones_from_record(row: &Value) -> Result<FormalMemoryZones, XingshiFormalError> {
    serde_json::from_value(json!({"zone_schema_version":row["zone_schema_version"],
        "canonical_memory_id":row["canonical_memory_id"],"path":row["path_json"],"memory_type":row["memory_type"],
        "source_identity":row["source_identity_json"],"body_parts":row["body_parts_json"],"relations":row["relations_json"],
        "memory_status":{"state":row["memory_status"],"objective_report":row["status_report_json"]}})).map_err(|_|integrity())
}

fn validate_target_context(
    client: &mut impl GenericClient,
    request: &FormalMemoryRepairRequest,
    before: &BTreeMap<String, Vec<Value>>,
    source: &MemoryClosure,
) -> Result<(), XingshiFormalError> {
    let expected_seq = number(&source.input, "organizer_input_seq")? as i64;
    let origin_seq = number(&source.record, "origin_m01_seq")? as i64;
    // A repair is not ingestion. Existing contiguous owner evidence must still
    // cover the original source and input; no cursor, head or lease is restored.
    let head=client.query_opt("SELECT highest_contiguous_organizer_input_seq FROM yichen_xingshi.formal_memory_organizer_commit_heads WHERE workspace_id=$1",&[&request.workspace_id]).map_err(database)?;
    let watermark=client.query_opt("SELECT highest_contiguous_origin_m01_seq FROM yichen_xingshi.formal_memory_m01_watermarks WHERE workspace_id=$1",&[&request.workspace_id]).map_err(database)?;
    if head.is_none_or(|row| row.get::<_, i64>(0) < expected_seq)
        || watermark.is_none_or(|row| row.get::<_, i64>(0) < origin_seq)
    {
        return Err(invalid("xingshi.repair.ingest_evidence_unavailable"));
    }
    let origins = before
        .get("formal_memory_m01_origins")
        .ok_or_else(integrity)?;
    if origins.len() != 1
        || origins[0]["origin_m01_seq"] != source.record["origin_m01_seq"]
        || origins[0]["information_id"] != source.record["origin_m01_information_id"]
        || origins[0]["final_hash"] != source.record["origin_m01_final_hash"]
        || origins[0]["journal_content_hash"] != source.record["origin_m01_journal_content_hash"]
        || origins[0]["destination_kind"] != "formal_memory"
        || origins[0]["memory_id"] != request.canonical_memory_id
        || origins[0]["destination_id"] != request.canonical_memory_id
        || origins[0]["experienced_at_unix_ms"] != source.record["experienced_at_unix_ms"]
    {
        return Err(invalid("xingshi.repair.ingest_evidence_unavailable"));
    }
    for (name, expected) in [
        ("formal_memory_identity_registry", &source.registry),
        ("formal_memory_source_receipts", &source.source_receipt),
    ] {
        let current = &before[name];
        if current.len() > 1 || current.first().is_some_and(|row| row != expected) {
            return Err(conflict());
        }
    }
    for row in &before["formal_memory_records"] {
        for field in [
            "workspace_id",
            "canonical_memory_id",
            "memory_id",
            "experienced_at_unix_ms",
            "revision",
            "origin_m01_seq",
            "origin_m01_information_id",
            "origin_m01_final_hash",
            "origin_m01_journal_content_hash",
            "history_generation",
        ] {
            if row[field] != source.record[field] {
                return Err(conflict());
            }
        }
    }
    if before["formal_memory_records"].len() > 1 {
        return Err(conflict());
    }
    for row in &before["formal_memory_revisions"] {
        if number(row, "revision")? > number(&source.record, "revision")? {
            return Err(conflict());
        }
        if row["revision"] == source.revision["revision"] && row != &source.revision {
            return Err(conflict());
        }
    }
    for row in &before["formal_memory_organizer_inputs"] {
        if number(row, "input_revision")? > number(&source.input, "input_revision")? {
            return Err(conflict());
        }
        if row["input_revision"] == source.input["input_revision"] {
            for field in INPUT_COLUMNS.iter().map(|(name, _)| *name).filter(|field| {
                !matches!(
                    *field,
                    "organizer_input_json"
                        | "payload_storage"
                        | "payload_manifest_json"
                        | "payload_write_fields"
                )
            }) {
                if row[field] != source.input[field] {
                    return Err(conflict());
                }
            }
        } else if decode_payload(
            row,
            "input",
            "input_revision",
            before["formal_memory_payload_segments"].as_slice(),
            false,
        )
        .is_err()
        {
            return Err(invalid(
                "xingshi.repair.historical_payload_requires_separate_repair",
            ));
        }
    }
    Ok(())
}

fn apply_closure(
    client: &mut impl GenericClient,
    c: &MemoryClosure,
) -> Result<(), XingshiFormalError> {
    client.execute("INSERT INTO yichen_xingshi.formal_memory_identity_registry SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_identity_registry,$1)).* ON CONFLICT(workspace_id,canonical_memory_id) DO NOTHING",&[&c.registry]).map_err(database)?;
    client.execute("INSERT INTO yichen_xingshi.formal_memory_source_receipts SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_source_receipts,$1)).* ON CONFLICT(workspace_id,canonical_memory_id) DO NOTHING",&[&c.source_receipt]).map_err(database)?;
    let mut input = c.input.clone();
    input["payload_storage"] = json!("inline");
    input["payload_manifest_json"] = Value::Null;
    input["payload_write_fields"] = json!(INPUT_PAYLOAD_FIELDS);
    let updated=client.execute("UPDATE yichen_xingshi.formal_memory_organizer_inputs target
        SET organizer_input_json=source.organizer_input_json,payload_storage='inline',payload_manifest_json=NULL,
        payload_write_fields=ARRAY['organizer_input_json']::text[]
        FROM jsonb_populate_record(NULL::yichen_xingshi.formal_memory_organizer_inputs,$1) source
        WHERE target.workspace_id=source.workspace_id AND target.canonical_memory_id=source.canonical_memory_id
          AND target.input_revision=source.input_revision",&[&input]).map_err(database)?;
    if updated == 0 {
        client.execute("INSERT INTO yichen_xingshi.formal_memory_organizer_inputs SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_organizer_inputs,$1)).*",&[&input]).map_err(database)?;
    }
    client.execute("INSERT INTO yichen_xingshi.formal_memory_revisions SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_revisions,$1)).* ON CONFLICT(workspace_id,canonical_memory_id,revision) DO NOTHING",&[&c.revision]).map_err(database)?;
    let mut record = c.record.clone();
    record["payload_storage"] = json!("inline");
    record["payload_manifest_json"] = Value::Null;
    record["payload_write_fields"] = json!(RECORD_PAYLOAD_FIELDS);
    let updated=client.execute("UPDATE yichen_xingshi.formal_memory_records target SET
        memory_channel_scope_id=source.memory_channel_scope_id,memory_kind=source.memory_kind,
        content=source.content,context_json=source.context_json,source_refs_json=source.source_refs_json,
        importance=source.importance,is_core=source.is_core,source_thread_id=source.source_thread_id,
        source_run_id=source.source_run_id,source_event_id=source.source_event_id,write_lease_id=source.write_lease_id,
        revision=source.revision,created_at_unix_ms=source.created_at_unix_ms,updated_at_unix_ms=source.updated_at_unix_ms,
        origin_m01_seq=source.origin_m01_seq,origin_m01_information_id=source.origin_m01_information_id,
        origin_m01_final_hash=source.origin_m01_final_hash,origin_m01_journal_content_hash=source.origin_m01_journal_content_hash,
        final_standard_information_json=source.final_standard_information_json,canonical_memory_id=source.canonical_memory_id,
        zone_schema_version=source.zone_schema_version,path_json=source.path_json,memory_type=source.memory_type,
        source_identity_json=source.source_identity_json,body_parts_json=source.body_parts_json,
        relations_json=source.relations_json,memory_status=source.memory_status,status_report_json=source.status_report_json,
        history_generation=source.history_generation,payload_storage='inline',payload_manifest_json=NULL,
        payload_write_fields=ARRAY['content','context_json','source_refs_json','final_standard_information_json','path_json',
            'source_identity_json','body_parts_json','relations_json','status_report_json','source_thread_id','source_run_id','source_event_id']::text[]
        FROM jsonb_populate_record(NULL::yichen_xingshi.formal_memory_records,$1) source
        WHERE target.workspace_id=source.workspace_id AND target.experienced_at_unix_ms=source.experienced_at_unix_ms
          AND target.memory_id=source.memory_id",&[&record]).map_err(database)?;
    if updated == 0 {
        client.execute("INSERT INTO yichen_xingshi.formal_memory_records SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_records,$1)).*",&[&record]).map_err(database)?;
    }
    for alias in &c.aliases {
        client.execute("INSERT INTO yichen_xingshi.formal_memory_identity_aliases SELECT (jsonb_populate_record(NULL::yichen_xingshi.formal_memory_identity_aliases,$1)).* ON CONFLICT(workspace_id,alias_id) DO NOTHING",&[alias]).map_err(database)?;
    }
    Ok(())
}

fn logical_readback(
    client: &mut impl GenericClient,
    workspace: &str,
    memory: &str,
) -> Result<MemoryClosure, XingshiFormalError> {
    let mut rows = physical_rows(client, workspace, memory)?;
    let record=client.query_one("SELECT to_jsonb(m)-ARRAY['payload_storage','payload_manifest_json','payload_write_fields'] FROM yichen_xingshi.formal_memory_records_logical m WHERE workspace_id=$1 AND canonical_memory_id=$2",&[&workspace,&memory]).map_err(database)?.get::<_,Value>(0);
    let revision = number(&record, "revision")? as i64;
    let input=client.query_one("SELECT to_jsonb(i)-ARRAY['payload_storage','payload_manifest_json','payload_write_fields']
        FROM yichen_xingshi.formal_memory_revisions r JOIN yichen_xingshi.formal_memory_organizer_inputs_logical i
        ON i.workspace_id=r.workspace_id AND i.canonical_memory_id=r.canonical_memory_id AND i.input_revision=r.organizer_input_revision
        WHERE r.workspace_id=$1 AND r.canonical_memory_id=$2 AND r.revision=$3",&[&workspace,&memory,&revision]).map_err(database)?.get::<_,Value>(0);
    let registry = rows
        .remove("formal_memory_identity_registry")
        .and_then(|rows| {
            if rows.len() == 1 {
                rows.into_iter().next()
            } else {
                None
            }
        })
        .ok_or_else(integrity)?;
    let source_receipt = rows
        .remove("formal_memory_source_receipts")
        .and_then(|rows| {
            if rows.len() == 1 {
                rows.into_iter().next()
            } else {
                None
            }
        })
        .ok_or_else(integrity)?;
    let revision = rows["formal_memory_revisions"]
        .iter()
        .find(|row| row["revision"] == record["revision"])
        .cloned()
        .ok_or_else(integrity)?;
    let mut closure = MemoryClosure {
        registry,
        record,
        source_receipt,
        revision,
        input,
        aliases: rows
            .remove("formal_memory_identity_aliases")
            .unwrap_or_default(),
    };
    closure
        .aliases
        .sort_by(|a, b| a["alias_id"].as_str().cmp(&b["alias_id"].as_str()));
    Ok(closure)
}

const RECORD_PAYLOAD_FIELDS: &[&str] = &[
    "content",
    "context_json",
    "source_refs_json",
    "final_standard_information_json",
    "path_json",
    "source_identity_json",
    "body_parts_json",
    "relations_json",
    "status_report_json",
    "source_thread_id",
    "source_run_id",
    "source_event_id",
];
const INPUT_PAYLOAD_FIELDS: &[&str] = &["organizer_input_json"];
const RECORD_COLUMNS: &[(&str, &str)] = &[
    ("workspace_id", "text"),
    ("experienced_at_unix_ms", "bigint"),
    ("memory_id", "text"),
    ("memory_channel_scope_id", "text"),
    ("memory_kind", "text"),
    ("content", "text"),
    ("context_json", "jsonb"),
    ("source_refs_json", "jsonb"),
    ("importance", "smallint"),
    ("is_core", "boolean"),
    ("source_thread_id", "text"),
    ("source_run_id", "text"),
    ("source_event_id", "text"),
    ("write_lease_id", "text"),
    ("revision", "bigint"),
    ("created_at_unix_ms", "bigint"),
    ("updated_at_unix_ms", "bigint"),
    ("origin_m01_seq", "bigint"),
    ("origin_m01_information_id", "text"),
    ("origin_m01_final_hash", "text"),
    ("origin_m01_journal_content_hash", "text"),
    ("final_standard_information_json", "jsonb"),
    ("canonical_memory_id", "text"),
    ("zone_schema_version", "integer"),
    ("path_json", "jsonb"),
    ("memory_type", "text"),
    ("source_identity_json", "jsonb"),
    ("body_parts_json", "jsonb"),
    ("relations_json", "jsonb"),
    ("memory_status", "text"),
    ("status_report_json", "jsonb"),
    ("history_generation", "bigint"),
    ("payload_storage", "text"),
    ("payload_manifest_json", "jsonb"),
    ("payload_write_fields", "text[]"),
];
const INPUT_COLUMNS: &[(&str, &str)] = &[
    ("workspace_id", "text"),
    ("canonical_memory_id", "text"),
    ("input_revision", "bigint"),
    ("organizer_input_json", "jsonb"),
    ("organizer_input_sha256", "text"),
    ("created_at_unix_ms", "bigint"),
    ("organizer_input_seq", "bigint"),
    ("origin_kind", "text"),
    ("origin_m01_seq", "bigint"),
    ("memory_revision", "bigint"),
    ("payload_storage", "text"),
    ("payload_manifest_json", "jsonb"),
    ("payload_write_fields", "text[]"),
];
fn columns(name: &str) -> Result<&'static [(&'static str, &'static str)], XingshiFormalError> {
    Ok(match name {
        "formal_memory_records" => RECORD_COLUMNS,
        "formal_memory_organizer_inputs" => INPUT_COLUMNS,
        "formal_memory_identity_registry" => &[
            ("workspace_id", "text"),
            ("canonical_memory_id", "text"),
            ("identity_kind", "text"),
            ("physical_memory_id", "text"),
            ("experienced_at_unix_ms", "bigint"),
            ("workspace_local_date", "text"),
            ("local_date_ordinal", "bigint"),
            ("origin_m01_information_id", "text"),
            ("origin_m01_final_hash", "text"),
            ("created_at_unix_ms", "bigint"),
        ],
        "formal_memory_source_receipts" => &[
            ("workspace_id", "text"),
            ("canonical_memory_id", "text"),
            ("origin_m01_seq", "bigint"),
            ("information_id", "text"),
            ("final_hash", "text"),
            ("journal_content_hash", "text"),
            ("receipt_json", "jsonb"),
            ("receipt_sha256", "text"),
            ("received_at_unix_ms", "bigint"),
        ],
        "formal_memory_revisions" => &[
            ("workspace_id", "text"),
            ("canonical_memory_id", "text"),
            ("revision", "bigint"),
            ("organizer_input_revision", "bigint"),
            ("organizer_input_sha256", "text"),
            ("zones_sha256", "text"),
            ("revision_json", "jsonb"),
            ("created_at_unix_ms", "bigint"),
        ],
        "formal_memory_payload_segments" => &[
            ("workspace_id", "text"),
            ("canonical_memory_id", "text"),
            ("payload_kind", "text"),
            ("payload_revision", "bigint"),
            ("segment_index", "integer"),
            ("byte_offset", "bigint"),
            ("payload", "bytea"),
            ("payload_sha256", "text"),
        ],
        "formal_memory_identity_aliases" => &[
            ("workspace_id", "text"),
            ("alias_id", "text"),
            ("canonical_memory_id", "text"),
            ("alias_kind", "text"),
            ("created_at_unix_ms", "bigint"),
        ],
        _ => return Err(invalid("xingshi.repair.unsupported_schema")),
    })
}

fn validate_material_schema(
    material: &AuthenticatedFormalMemoryMaterial,
) -> Result<(), XingshiFormalError> {
    let p = &material.provenance;
    let h = &material.header;
    for hash in [&p.material_id, &p.material_sha256, &p.schema_sha256] {
        validate_hash(hash)?;
    }
    let name = p.relation_name.as_str();
    if p.captured_at_unix_ms == 0
        || h["format"] != "yichen.xingshi.readonly_relation.v1"
        || h["source"]["schema_name"] != "yichen_xingshi"
        || h["source"]["relation_name"] != name
        || h["source"]["capture_policy"] != "rows"
        || h["source"]["row_scope"] != "workspace"
        || h["source"]["source_id"]
            != digest(
                format!("yichen.xingshi.migration.relation.v1\0{}", p.schema_sha256).as_bytes(),
            )
        || h["source"]["schema_sha256"] != p.schema_sha256
        || h["captured_at_unix_ms"] != p.captured_at_unix_ms
        || h["cross_store_atomic"] != false
        || h["source"]["schema"]["row_encoding"] != "postgresql_copy_csv_single_json_column"
    {
        return Err(invalid("xingshi.repair.unsupported_schema"));
    }
    let actual = h["source"]["schema"]["columns"]
        .as_array()
        .ok_or_else(|| invalid("xingshi.repair.unsupported_schema"))?;
    let old = actual
        .iter()
        .all(|column| column["name"] != "payload_storage");
    let expected = columns(name)?
        .iter()
        .filter(|(field, _)| {
            !(old
                && matches!(
                    *field,
                    "payload_storage" | "payload_manifest_json" | "payload_write_fields"
                ))
        })
        .map(|(field, ty)| (field.to_string(), ty.to_string()))
        .collect::<BTreeMap<_, _>>();
    let actual_map = actual
        .iter()
        .map(|column| {
            Ok((
                string(column, "name")?.to_owned(),
                string(column, "type")?.to_owned(),
            ))
        })
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    if actual_map.len() != actual.len() || actual_map != expected {
        return Err(invalid("xingshi.repair.unsupported_schema"));
    }
    let schema_hash = digest(&serde_json::to_vec(&h["source"]["schema"]).map_err(|_| integrity())?);
    if schema_hash != p.schema_sha256 {
        return Err(invalid("xingshi.repair.source_schema_hash_invalid"));
    }
    Ok(())
}

fn validate_row_shape(name: &str, row: &Value, legacy: bool) -> Result<(), XingshiFormalError> {
    let expected = columns(name)?
        .iter()
        .filter(|(field, _)| {
            !(legacy
                && matches!(
                    *field,
                    "payload_storage" | "payload_manifest_json" | "payload_write_fields"
                ))
        })
        .map(|(field, _)| *field)
        .collect::<Vec<_>>();
    exact_keys(row, &expected)?;
    for (field, ty) in columns(name)? {
        let Some(value) = row.get(*field) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let valid = match *ty {
            "text" | "bytea" => value.is_string(),
            "bigint" | "integer" | "smallint" => value.is_i64(),
            "boolean" => value.is_boolean(),
            "jsonb" => true,
            "text[]" => value
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_string)),
            _ => false,
        };
        if !valid {
            return Err(invalid("xingshi.repair.unsupported_schema"));
        }
    }
    Ok(())
}

fn exact_keys(row: &Value, fields: &[&str]) -> Result<(), XingshiFormalError> {
    let object = row.as_object().ok_or_else(integrity)?;
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) {
        return Err(invalid("xingshi.repair.unsupported_schema"));
    }
    Ok(())
}
fn number(row: &Value, field: &str) -> Result<u64, XingshiFormalError> {
    row[field].as_u64().ok_or_else(integrity)
}
fn string<'a>(row: &'a Value, field: &str) -> Result<&'a str, XingshiFormalError> {
    row[field].as_str().ok_or_else(integrity)
}
fn hash_without(value: &impl Serialize, field: &str) -> Result<String, XingshiFormalError> {
    let mut value = serde_json::to_value(value).map_err(|_| integrity())?;
    value
        .as_object_mut()
        .ok_or_else(integrity)?
        .remove(field)
        .ok_or_else(integrity)?;
    canonical_sha256(&value)
}
fn decode_bytea(value: &str) -> Result<Vec<u8>, XingshiFormalError> {
    let encoded = value.strip_prefix("\\x").ok_or_else(integrity)?;
    if encoded.len() % 2 != 0 {
        return Err(integrity());
    }
    encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                _ => None,
            };
            Ok(
                digit(pair[0]).ok_or_else(integrity)? * 16
                    + digit(pair[1]).ok_or_else(integrity)?,
            )
        })
        .collect()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn invalid(code: &'static str) -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest, code)
}
fn integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}
fn conflict() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
}
fn database(error: postgres::Error) -> XingshiFormalError {
    if error
        .code()
        .is_some_and(|code| matches!(code.code(), "40001" | "40P01" | "23505"))
    {
        conflict()
    } else {
        XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
    }
}

#[cfg(test)]
#[path = "formal_memory_repair_tests.rs"]
mod tests;
