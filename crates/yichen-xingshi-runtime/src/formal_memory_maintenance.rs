use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical::canonical_sha256;
use crate::model::{to_i64, to_u64, validate_hash, validate_identifier, validate_text};
use crate::organizer::{
    FormalMemoryInitialRevision, FormalMemoryMaintenanceMetadata, FormalMemoryOrganizerInput,
    FormalMemoryPathZone, FormalMemorySourceIdentityZone, FormalMemoryStatusState,
    FormalMemoryStatusZone, FormalMemoryZones, organizer_advisory_lock,
    organizer_input_from_storage, organizer_input_storage_value, render_formal_memory_zones,
    validate_canonical_memory_id,
};
use crate::store::next_content_revision_token;
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

pub const FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE: &str = "memory_privileged_maintain";
const FORMAL_MEMORY_MAINTENANCE_PROPOSAL_PREFIX: &str = "memmaint:";

/// The revision on a native-login receipt remains the real governance
/// eligibility snapshot, not a revision of the formal identity password.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PrivilegedReauthAuthenticationSource {
    GovernancePasswordV1 {},
    NativeIdentityLoginV1 {
        formal_identity_person_id: String,
        native_principal_id: String,
        device_id: String,
        identity_public_key: String,
        native_epoch: String,
        database_workspace_id: String,
    },
}

impl Default for PrivilegedReauthAuthenticationSource {
    fn default() -> Self { Self::GovernancePasswordV1 {} }
}

impl PrivilegedReauthAuthenticationSource {
    pub fn validate_for(
        &self, workspace: &str, issued_at: u64, expires_at: u64, now: u64,
    ) -> Result<(), XingshiFormalError> {
        if let Self::NativeIdentityLoginV1 {
            formal_identity_person_id, native_principal_id, device_id,
            identity_public_key, native_epoch, database_workspace_id,
        } = self {
            use sha2::{Digest, Sha256};
            validate_identifier(formal_identity_person_id)?;
            validate_identifier(device_id)?;
            validate_hash(native_principal_id)?;
            validate_hash(identity_public_key)?;
            validate_identifier(database_workspace_id)?;
            let mut digest = Sha256::new();
            digest.update(b"yichen.native-device-principal.v1\0");
            digest.update(formal_identity_person_id.as_bytes());
            digest.update(b"\0");
            digest.update(device_id.as_bytes());
            if *native_principal_id != format!("{:x}", digest.finalize())
                || database_workspace_id != workspace
                || native_epoch.len() != 32
                || !native_epoch.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || issued_at == 0 || issued_at > now || now >= expires_at
                || expires_at <= issued_at || expires_at - issued_at > 5 * 60 * 1_000
            {
                return Err(invalid_request());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalMemoryMaintenanceAction {
    Update,
    Tombstone,
}

impl FormalMemoryMaintenanceAction {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Tombstone => "tombstone",
        }
    }

    const fn origin_kind(self) -> &'static str {
        match self {
            Self::Update => "human_revision",
            Self::Tombstone => "error_replacement",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryMaintenanceRequest {
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub expected_revision: u64,
    pub action: FormalMemoryMaintenanceAction,
    pub zones: Option<FormalMemoryZones>,
    pub reason: String,
    pub actor_person_id: String,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedFormalMemoryMaintenanceReauth {
    pub receipt_id: String,
    pub actor_person_id: String,
    pub proposal_id: String,
    pub candidate_sha256: String,
    pub purpose: String,
    pub decision: String,
    pub credential_revision: u64,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    #[serde(default)]
    pub authentication_source: PrivilegedReauthAuthenticationSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryMaintenanceTarget {
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub revision: u64,
    pub zones: FormalMemoryZones,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryMaintenanceReceipt {
    pub receipt_schema_version: u32,
    pub workspace_id: String,
    pub canonical_memory_id: String,
    pub action: FormalMemoryMaintenanceAction,
    pub prior_revision: u64,
    pub revision: u64,
    pub organizer_input_revision: u64,
    pub organizer_input_seq: u64,
    pub origin_kind: String,
    pub actor_person_id: String,
    pub reauth_receipt_id: String,
    pub candidate_sha256: String,
    pub maintained_at_unix_ms: u64,
    #[serde(default)]
    pub authentication_source: PrivilegedReauthAuthenticationSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryMaintenanceResult {
    pub target: FormalMemoryMaintenanceTarget,
    pub receipt: FormalMemoryMaintenanceReceipt,
}

pub fn formal_memory_maintenance_candidate_sha256(
    request: &FormalMemoryMaintenanceRequest,
) -> Result<String, XingshiFormalError> {
    validate_request(request)?;
    canonical_sha256(&json!({
        "schema_version": 1,
        "workspace_id": request.workspace_id,
        "canonical_memory_id": request.canonical_memory_id,
        "expected_revision": request.expected_revision,
        "action": request.action,
        "zones": request.zones,
        "reason": request.reason,
        "actor_person_id": request.actor_person_id,
    }))
}

impl PostgresXingshiFormalStore {
    /// Lookup only: a lost response cannot authorize a second maintenance.
    pub fn formal_memory_maintenance_receipt(&self,workspace_id:&str,canonical_memory_id:&str,
        expected_revision:u64,candidate_sha256:&str)->Result<Option<FormalMemoryMaintenanceReceipt>,XingshiFormalError>{
        validate_identifier(workspace_id)?;validate_canonical_memory_id(canonical_memory_id)?;validate_hash(candidate_sha256)?;
        let row=self.client_for_read()?.query_opt(
            "SELECT revision.revision,revision.organizer_input_revision,revision.revision_json,
                    input.organizer_input_seq,input.origin_kind,revision.created_at_unix_ms
             FROM yichen_xingshi.formal_memory_revisions AS revision
             JOIN yichen_xingshi.formal_memory_organizer_inputs AS input
               ON input.workspace_id=revision.workspace_id AND input.canonical_memory_id=revision.canonical_memory_id
              AND input.input_revision=revision.organizer_input_revision
             WHERE revision.workspace_id=$1 AND revision.canonical_memory_id=$2
               AND revision.revision_json->'maintenance'->>'candidate_sha256'=$3
             ORDER BY revision.revision LIMIT 2",&[&workspace_id,&canonical_memory_id,&candidate_sha256]).map_err(storage)?;
        let Some(row)=row else{return Ok(None);};
        let revision:FormalMemoryInitialRevision=serde_json::from_value(row.get("revision_json")).map_err(|_|integrity())?;
        let metadata=revision.maintenance.ok_or_else(integrity)?;
        if metadata.candidate_sha256!=candidate_sha256 || revision.revision<=expected_revision{return Err(integrity());}
        let action=match metadata.action.as_str(){"update"=>FormalMemoryMaintenanceAction::Update,"tombstone"=>FormalMemoryMaintenanceAction::Tombstone,_=>return Err(integrity())};
        Ok(Some(FormalMemoryMaintenanceReceipt{receipt_schema_version:1,workspace_id:workspace_id.to_owned(),canonical_memory_id:canonical_memory_id.to_owned(),
            action,prior_revision:expected_revision,revision:revision.revision,organizer_input_revision:to_u64(row.get("organizer_input_revision"))?,
            organizer_input_seq:to_u64(row.get("organizer_input_seq"))?,origin_kind:row.get("origin_kind"),actor_person_id:metadata.actor_person_id,
            reauth_receipt_id:metadata.reauth_receipt_id,candidate_sha256:candidate_sha256.to_owned(),maintained_at_unix_ms:to_u64(row.get("created_at_unix_ms"))?,
            authentication_source:metadata.authentication_source}))
    }

    pub fn formal_memory_maintenance_target(
        &self,
        workspace_id: &str,
        canonical_memory_id: &str,
    ) -> Result<FormalMemoryMaintenanceTarget, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_canonical_memory_id(canonical_memory_id)?;
        let row = self
            .client_for_read()?
            .query_opt(
                "SELECT memory.revision, memory.created_at_unix_ms,
                        memory.updated_at_unix_ms, memory.zone_schema_version,
                        memory.path_json, memory.memory_type,
                        memory.source_identity_json, memory.body_parts_json,
                        memory.relations_json, memory.memory_status,
                        memory.status_report_json
                 FROM yichen_xingshi.formal_memory_records_logical AS memory
                 JOIN yichen_xingshi.formal_memory_identity_registry AS identity
                   ON identity.workspace_id = memory.workspace_id
                  AND identity.canonical_memory_id = memory.canonical_memory_id
                  AND identity.identity_kind = 'current'
                 WHERE memory.workspace_id = $1 AND memory.canonical_memory_id = $2",
                &[&workspace_id, &canonical_memory_id],
            )
            .map_err(storage)?
            .ok_or_else(not_found)?;
        target_from_row(workspace_id, canonical_memory_id, &row)
    }

    pub fn maintain_formal_memory(
        &self,
        request: &FormalMemoryMaintenanceRequest,
        reauth: &VerifiedFormalMemoryMaintenanceReauth,
    ) -> Result<FormalMemoryMaintenanceResult, XingshiFormalError> {
        validate_request(request)?;
        let candidate_sha256 = formal_memory_maintenance_candidate_sha256(request)?;
        validate_reauth(request, reauth, &candidate_sha256)?;
        let now = to_i64(request.now_unix_ms)?;
        let expected_revision = to_i64(request.expected_revision)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let reading_active = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.reading_increment_fences
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2",
                &[&request.workspace_id, &now],
            )
            .map_err(storage)?
            .is_some();
        if reading_active {
            return Err(conflict());
        }
        transaction
            .query_opt(
                "SELECT revision FROM yichen_xingshi.formal_memory_records
                 WHERE workspace_id = $1 AND canonical_memory_id = $2 FOR UPDATE",
                &[&request.workspace_id, &request.canonical_memory_id],
            )
            .map_err(storage)?
            .ok_or_else(not_found)?;
        let row = transaction
            .query_opt(
                "SELECT memory.revision, memory.created_at_unix_ms,
                        memory.updated_at_unix_ms, memory.zone_schema_version,
                        memory.path_json, memory.memory_type,
                        memory.source_identity_json, memory.body_parts_json,
                        memory.relations_json, memory.memory_status,
                        memory.status_report_json,
                        memory.final_standard_information_json,
                        input.organizer_input_json
                 FROM yichen_xingshi.formal_memory_records_logical AS memory
                 JOIN yichen_xingshi.formal_memory_identity_registry AS identity
                   ON identity.workspace_id = memory.workspace_id
                  AND identity.canonical_memory_id = memory.canonical_memory_id
                  AND identity.identity_kind = 'current'
                 JOIN yichen_xingshi.formal_memory_revisions AS revision
                   ON revision.workspace_id = memory.workspace_id
                  AND revision.canonical_memory_id = memory.canonical_memory_id
                  AND revision.revision = memory.revision
                 JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
                   ON input.workspace_id = revision.workspace_id
                  AND input.canonical_memory_id = revision.canonical_memory_id
                  AND input.input_revision = revision.organizer_input_revision
                 WHERE memory.workspace_id = $1 AND memory.canonical_memory_id = $2",
                &[&request.workspace_id, &request.canonical_memory_id],
            )
            .map_err(storage)?
            .ok_or_else(not_found)?;
        let current_revision = to_u64(row.get::<_, i64>("revision"))?;
        if current_revision != request.expected_revision {
            return Err(conflict());
        }
        let current_target =
            target_from_row(&request.workspace_id, &request.canonical_memory_id, &row)?;
        let zones = match request.action {
            FormalMemoryMaintenanceAction::Update => {
                request.zones.clone().ok_or_else(invalid_request)?
            }
            FormalMemoryMaintenanceAction::Tombstone => {
                tombstone_zones(request, &current_target.zones)
            }
        };
        zones.validate()?;
        let rendered = render_formal_memory_zones(&zones)?;
        let next_revision_i64 = next_content_revision_token(
            now,
            row.get::<_, i64>("updated_at_unix_ms"),
            to_i64(current_revision)?,
        )?;
        let next_revision = to_u64(next_revision_i64)?;
        let mut organizer_input: FormalMemoryOrganizerInput = organizer_input_from_storage(
            row.get("organizer_input_json"),
            row.get("final_standard_information_json"),
        )?;
        if organizer_input.input_revision != current_revision
            || organizer_input.canonical_memory_id != request.canonical_memory_id
        {
            return Err(integrity());
        }
        organizer_input.input_revision = next_revision;
        organizer_input.zones = zones.clone();
        organizer_input.input_sha256.clear();
        organizer_input.input_sha256 = sha256_without_field(&organizer_input, "input_sha256")?;

        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_memory_organizer_commit_heads
                    (workspace_id, highest_contiguous_organizer_input_seq, updated_at_unix_ms)
                 VALUES ($1, 0, $2) ON CONFLICT (workspace_id) DO NOTHING",
                &[&request.workspace_id, &now],
            )
            .map_err(database)?;
        let head = transaction
            .query_one(
                "SELECT highest_contiguous_organizer_input_seq
                 FROM yichen_xingshi.formal_memory_organizer_commit_heads
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        let organizer_input_seq = to_u64(head.get::<_, i64>(0))?
            .checked_add(1)
            .ok_or_else(integrity)?;
        let organizer_input_json =
            serde_json::to_string(&organizer_input_storage_value(&organizer_input)?)
                .map_err(|_| integrity())?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_memory_organizer_inputs
                    (workspace_id, canonical_memory_id, input_revision,
                     organizer_input_seq, origin_kind, origin_m01_seq, memory_revision,
                     organizer_input_json, organizer_input_sha256, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, NULL, $3, ($6::text)::jsonb, $7, $8)",
                &[
                    &request.workspace_id,
                    &request.canonical_memory_id,
                    &next_revision_i64,
                    &to_i64(organizer_input_seq)?,
                    &request.action.origin_kind(),
                    &organizer_input_json,
                    &organizer_input.input_sha256,
                    &next_revision_i64,
                ],
            )
            .map_err(database)?;
        let revision = FormalMemoryInitialRevision {
            revision_schema_version: 1,
            canonical_memory_id: request.canonical_memory_id.clone(),
            revision: next_revision,
            organizer_input_revision: next_revision,
            organizer_input_sha256: organizer_input.input_sha256.clone(),
            zones_sha256: canonical_sha256(&zones)?,
            created_at_unix_ms: next_revision,
            maintenance: Some(FormalMemoryMaintenanceMetadata {
                action: request.action.as_str().to_owned(),
                actor_person_id: request.actor_person_id.clone(),
                reason: request.reason.clone(),
                reauth_receipt_id: reauth.receipt_id.clone(),
                reauth_purpose: reauth.purpose.clone(),
                credential_revision: reauth.credential_revision,
                candidate_sha256: candidate_sha256.clone(),
                authentication_source: reauth.authentication_source.clone(),
            }),
        };
        let revision_json = serde_json::to_string(&revision).map_err(|_| integrity())?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_memory_revisions
                    (workspace_id, canonical_memory_id, revision,
                     organizer_input_revision, organizer_input_sha256,
                     zones_sha256, revision_json, created_at_unix_ms)
                 VALUES ($1, $2, $3, $3, $4, $5, ($6::text)::jsonb, $7)",
                &[
                    &request.workspace_id,
                    &request.canonical_memory_id,
                    &next_revision_i64,
                    &organizer_input.input_sha256,
                    &revision.zones_sha256,
                    &revision_json,
                    &next_revision_i64,
                ],
            )
            .map_err(database)?;
        let path_json = serde_json::to_string(&zones.path).map_err(|_| integrity())?;
        let source_identity_json =
            serde_json::to_string(&zones.source_identity).map_err(|_| integrity())?;
        let body_parts_json = serde_json::to_string(&zones.body_parts).map_err(|_| integrity())?;
        let relations_json = serde_json::to_string(&zones.relations).map_err(|_| integrity())?;
        let report_json = zones
            .memory_status
            .objective_report
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| integrity())?;
        let updated = transaction
            .execute(
                "UPDATE yichen_xingshi.formal_memory_records
                 SET content = $4, zone_schema_version = $5,
                     path_json = ($6::text)::jsonb, memory_type = $7,
                     source_identity_json = ($8::text)::jsonb,
                     body_parts_json = ($9::text)::jsonb,
                     relations_json = ($10::text)::jsonb,
                     memory_status = $11, status_report_json = ($12::text)::jsonb,
                     revision = $3, updated_at_unix_ms = $13,
                     payload_write_fields = ARRAY['content', 'path_json', 'source_identity_json',
                         'body_parts_json', 'relations_json', 'status_report_json']::text[]
                 WHERE workspace_id = $1 AND canonical_memory_id = $2 AND revision = $14",
                &[
                    &request.workspace_id,
                    &request.canonical_memory_id,
                    &next_revision_i64,
                    &rendered,
                    &(zones.zone_schema_version as i32),
                    &path_json,
                    &zones.memory_type,
                    &source_identity_json,
                    &body_parts_json,
                    &relations_json,
                    &zones.memory_status.state.as_str(),
                    &report_json,
                    &next_revision_i64,
                    &expected_revision,
                ],
            )
            .map_err(database)?;
        if updated != 1 {
            return Err(conflict());
        }
        transaction
            .execute(
                "UPDATE yichen_xingshi.formal_memory_organizer_commit_heads
                 SET highest_contiguous_organizer_input_seq = $2,
                     updated_at_unix_ms = $3 WHERE workspace_id = $1",
                &[&request.workspace_id, &to_i64(organizer_input_seq)?, &now],
            )
            .map_err(database)?;
        transaction.commit().map_err(storage)?;

        Ok(FormalMemoryMaintenanceResult {
            target: FormalMemoryMaintenanceTarget {
                workspace_id: request.workspace_id.clone(),
                canonical_memory_id: request.canonical_memory_id.clone(),
                revision: next_revision,
                zones,
                created_at_unix_ms: current_target.created_at_unix_ms,
                updated_at_unix_ms: next_revision,
            },
            receipt: FormalMemoryMaintenanceReceipt {
                receipt_schema_version: 1,
                workspace_id: request.workspace_id.clone(),
                canonical_memory_id: request.canonical_memory_id.clone(),
                action: request.action,
                prior_revision: current_revision,
                revision: next_revision,
                organizer_input_revision: next_revision,
                organizer_input_seq,
                origin_kind: request.action.origin_kind().to_owned(),
                actor_person_id: request.actor_person_id.clone(),
                reauth_receipt_id: reauth.receipt_id.clone(),
                candidate_sha256,
                maintained_at_unix_ms: next_revision,
                authentication_source: reauth.authentication_source.clone(),
            },
        })
    }
}

fn validate_request(request: &FormalMemoryMaintenanceRequest) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.workspace_id)?;
    validate_canonical_memory_id(&request.canonical_memory_id)?;
    validate_identifier(&request.actor_person_id)?;
    validate_text(&request.reason, false, 4_096)?;
    if request.expected_revision == 0 || request.now_unix_ms == 0 {
        return Err(invalid_request());
    }
    match (request.action, request.zones.as_ref()) {
        (FormalMemoryMaintenanceAction::Update, Some(zones)) => {
            zones.validate()?;
            if zones.canonical_memory_id != request.canonical_memory_id {
                return Err(invalid_request());
            }
        }
        (FormalMemoryMaintenanceAction::Tombstone, None) => {}
        _ => return Err(invalid_request()),
    }
    Ok(())
}

fn validate_reauth(
    request: &FormalMemoryMaintenanceRequest,
    reauth: &VerifiedFormalMemoryMaintenanceReauth,
    candidate_sha256: &str,
) -> Result<(), XingshiFormalError> {
    reauth.authentication_source.validate_for(&request.workspace_id,
        reauth.issued_at_unix_ms, reauth.expires_at_unix_ms, request.now_unix_ms)?;
    validate_identifier(&reauth.receipt_id)?;
    validate_identifier(&reauth.actor_person_id)?;
    validate_identifier(&reauth.proposal_id)?;
    validate_hash(&reauth.candidate_sha256)?;
    let expected_proposal = format!(
        "{FORMAL_MEMORY_MAINTENANCE_PROPOSAL_PREFIX}{}",
        &candidate_sha256[..32]
    );
    if reauth.actor_person_id != request.actor_person_id
        || reauth.candidate_sha256 != candidate_sha256
        || reauth.proposal_id != expected_proposal
        || reauth.purpose != FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE
        || reauth.decision != "yes"
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > request.now_unix_ms
        || reauth.expires_at_unix_ms < request.now_unix_ms
        || reauth.expires_at_unix_ms <= reauth.issued_at_unix_ms
    {
        return Err(invalid_request());
    }
    Ok(())
}

fn target_from_row(
    workspace_id: &str,
    canonical_memory_id: &str,
    row: &postgres::Row,
) -> Result<FormalMemoryMaintenanceTarget, XingshiFormalError> {
    let zones = FormalMemoryZones {
        zone_schema_version: u32::try_from(row.get::<_, i32>("zone_schema_version"))
            .map_err(|_| integrity())?,
        canonical_memory_id: canonical_memory_id.to_owned(),
        path: serde_json::from_value::<FormalMemoryPathZone>(row.get("path_json"))
            .map_err(|_| integrity())?,
        memory_type: row.get("memory_type"),
        source_identity: serde_json::from_value::<FormalMemorySourceIdentityZone>(
            row.get("source_identity_json"),
        )
        .map_err(|_| integrity())?,
        body_parts: row
            .get::<_, Value>("body_parts_json")
            .as_array()
            .cloned()
            .ok_or_else(integrity)?,
        relations: row
            .get::<_, Value>("relations_json")
            .as_array()
            .cloned()
            .ok_or_else(integrity)?,
        memory_status: FormalMemoryStatusZone {
            state: FormalMemoryStatusState::parse(row.get("memory_status"))?,
            objective_report: row.get("status_report_json"),
        },
    };
    zones.validate()?;
    Ok(FormalMemoryMaintenanceTarget {
        workspace_id: workspace_id.to_owned(),
        canonical_memory_id: canonical_memory_id.to_owned(),
        revision: to_u64(row.get::<_, i64>("revision"))?,
        zones,
        created_at_unix_ms: to_u64(row.get::<_, i64>("created_at_unix_ms"))?,
        updated_at_unix_ms: to_u64(row.get::<_, i64>("updated_at_unix_ms"))?,
    })
}

fn tombstone_zones(
    request: &FormalMemoryMaintenanceRequest,
    current: &FormalMemoryZones,
) -> FormalMemoryZones {
    FormalMemoryZones {
        zone_schema_version: current.zone_schema_version,
        canonical_memory_id: current.canonical_memory_id.clone(),
        path: current.path.clone(),
        memory_type: current.memory_type.clone(),
        source_identity: current.source_identity.clone(),
        body_parts: vec![json!({
            "kind": "human_maintenance_tombstone",
            "message": "This memory was logically deleted by a human core administrator.",
            "reason": request.reason,
            "replaced_revision": request.expected_revision,
        })],
        relations: Vec::new(),
        memory_status: FormalMemoryStatusZone {
            state: FormalMemoryStatusState::Damaged,
            objective_report: Some(json!({
                "kind": "human_error_replacement",
                "reason": request.reason,
                "replaced_revision": request.expected_revision,
            })),
        },
    }
}

fn sha256_without_field<T: Serialize>(
    value: &T,
    field: &str,
) -> Result<String, XingshiFormalError> {
    let mut value = serde_json::to_value(value).map_err(|_| integrity())?;
    value
        .as_object_mut()
        .ok_or_else(integrity)?
        .remove(field)
        .ok_or_else(integrity)?;
    canonical_sha256(&value)
}

fn invalid_request() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

fn not_found() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
}

fn conflict() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
}

fn integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
    crate::model::formal_payload_storage_error(&error)
        .unwrap_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))
}

fn database(error: postgres::Error) -> XingshiFormalError {
    if error.code().is_some_and(|code| {
        matches!(
            code.code(),
            "23502" | "23503" | "23505" | "23514" | "40001" | "40P01"
        )
    }) {
        conflict()
    } else {
        storage(error)
    }
}

#[cfg(test)]
mod reauth_source_tests {
    use super::*;

    fn native_source() -> PrivilegedReauthAuthenticationSource {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"yichen.native-device-principal.v1\0formal-person\0registered-device");
        PrivilegedReauthAuthenticationSource::NativeIdentityLoginV1 {
            formal_identity_person_id: "formal-person".to_owned(),
            native_principal_id: format!("{:x}", digest.finalize()),
            device_id: "registered-device".to_owned(), identity_public_key: "a".repeat(64),
            native_epoch: "b".repeat(32), database_workspace_id: "synthetic-workspace".to_owned(),
        }
    }

    #[test]
    fn native_reauth_source_is_closed_versioned_and_scope_time_bound() {
        let source = native_source();
        source.validate_for("synthetic-workspace", 100, 300_100, 150).unwrap();
        assert!(source.validate_for("foreign-workspace", 100, 300_100, 150).is_err());
        assert!(source.validate_for("synthetic-workspace", 100, 300_101, 150).is_err());
        assert!(source.validate_for("synthetic-workspace", 100, 200, 200).is_err());
        for key in ["formal_identity_person_id", "native_principal_id", "device_id", "identity_public_key", "native_epoch"] {
            let mut changed = serde_json::to_value(&source).unwrap();
            changed[key] = json!("forged-value");
            let changed: PrivilegedReauthAuthenticationSource = serde_json::from_value(changed).unwrap();
            assert!(changed.validate_for("synthetic-workspace", 100, 200, 150).is_err(), "{key}");
        }
        let mut unknown = serde_json::to_value(source).unwrap();
        unknown["kind"] = json!("native_identity_login_v2");
        assert!(serde_json::from_value::<PrivilegedReauthAuthenticationSource>(unknown).is_err());
        assert!(serde_json::from_value::<PrivilegedReauthAuthenticationSource>(json!({"kind":"governance_password_v1","approved":true})).is_err());
    }

    #[test]
    fn historical_reauth_without_source_is_only_governance_password_v1() {
        let receipt: VerifiedFormalMemoryMaintenanceReauth = serde_json::from_value(json!({
            "receipt_id":"old-receipt","actor_person_id":"PID_OLD","proposal_id":"memmaint:old",
            "candidate_sha256":"a".repeat(64),"purpose":FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE,
            "decision":"yes","credential_revision":7,"issued_at_unix_ms":100,"expires_at_unix_ms":200,
        })).unwrap();
        assert_eq!(receipt.authentication_source, PrivilegedReauthAuthenticationSource::GovernancePasswordV1 {});
    }
}
