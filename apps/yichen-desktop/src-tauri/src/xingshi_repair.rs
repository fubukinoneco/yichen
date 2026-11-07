//! Small native adapters to existing owners. Proposals are frozen locally;
//! only the original local UI can confirm them. Model tools never carry a
//! password, approval boolean, executable SQL, file path, or replacement row.
use std::path::PathBuf;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_xingshi_runtime::{
    FormalMemoryMaintenanceAction, FormalMemoryMaintenanceRequest, FormalMemoryZones,
    HardPermission, ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX, VerifiedXingshiReferenceRow,
    XINGSHI_REFERENCE_ROW_REPAIR_TABLES, XingshiFormalErrorKind,
    XingshiReferenceRowRestoreProvenance, XingshiReferenceRowRestoreRequest,
    XingshiRowRestoreExpectedCurrent, XingshiRowRestoreRequest,
    formal_memory_maintenance_candidate_sha256,
    FormalMemoryRepairRequest, formal_memory_repair_candidate_sha256,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::ipc;
use crate::postgres::DesktopPostgresState;
use crate::xingshi_backup_reader::{DesktopBackupReaderState, ReferenceEvidence, local_scope};
use crate::xingshi_formal::{DesktopXingshiFormalState, external_access};

const MAX_PROPOSAL_BYTES: usize = 384 * 1024;
const LIFETIME_MS: u64 = 3_600_000;
#[cfg(test)]
#[path = "xingshi_repair_native_confirmation_tests.rs"]
mod native_confirmation_tests;
#[cfg(test)]
#[path = "xingshi_memory_reconfirmation_tests.rs"]
mod memory_reconfirmation_tests;
#[cfg(test)]
#[path = "xingshi_repair_storage_initialization_tests.rs"]
mod storage_initialization_tests;
pub(crate) const REFERENCE_CAPABILITIES: [&str; 4] = ["list", "describe", "read_page", "close"];
pub(crate) const REPAIR_CAPABILITIES: [&str; 13] = [
    "catalog",
    "probe",
    "current_memory",
    "current_row",
    "maintenance_propose",
    "proposal_status",
    "restore_propose",
    "restore_status",
    "inspect_structure",
    "structure_propose",
    "memory_inspect",
    "memory_restore_propose",
    "memory_restore_status",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RestoreSource {
    RegisteredBackup {
        backup_id: String,
    },
    EncryptedReference {
        reference_id: String,
        material_id: String,
        sha256: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum RepairRequest {
    Catalog {},
    Authorize {
        capability_id: String,
        execution_id: String,
        arguments_sha256: String,
        arguments: Value,
        arguments_json: String,
    },
    Probe {},
    CurrentMemory {
        canonical_memory_id: String,
    },
    MemoryInspect {
        canonical_memory_id: String,
    },
    MemoryRestorePropose {
        reference_id: String,
        canonical_memory_id: String,
        expected_physical_sha256: String,
        reason: String,
    },
    MemoryRestoreStatus {
        repair_attempt_id: String,
    },
    CurrentRow {
        table_name: String,
        target_key: Value,
    },
    MaintenancePropose {
        canonical_memory_id: String,
        expected_revision: u64,
        maintenance_action: FormalMemoryMaintenanceAction,
        zones: Option<FormalMemoryZones>,
        reason: String,
        source_refs: Vec<ReferenceEvidence>,
    },
    ProposalStatus {
        proposal_id: String,
    },
    RestorePropose {
        source: RestoreSource,
        table_name: String,
        target_key: Value,
        expected_current: XingshiRowRestoreExpectedCurrent,
        reason: String,
    },
    RestoreStatus {
        restore_attempt_id: String,
    },
    InspectStructure {
        structure_id: String,
    },
    StructurePropose {
        structure_id: String,
        expected_inspection_sha256: String,
        reason: String,
    },
}

pub(crate) struct DesktopRepairState {
    path: PathBuf,
    store: Mutex<Option<Connection>>,
    #[cfg(test)]
    owner_effect_calls: std::sync::atomic::AtomicU64,
}
#[derive(Clone)]
struct Proposal {
    id: String,
    kind: String,
    hash: String,
    state: String,
    payload: Value,
    metadata: Value,
    receipt: Option<Value>,
    error: Option<String>,
    attempt: Option<String>,
}

#[derive(Clone, Debug)]
struct MemoryAttemptSnapshot {
    proposal_id: String,
    owner_id: String,
    workspace_id: String,
    native_epoch: String,
    kind: String,
    candidate_sha256: String,
    state: String,
    repair_attempt_id: String,
    expires_at: u64,
    receipt_present: bool,
}

impl MemoryAttemptSnapshot {
    fn matches(&self, owner: &str, workspace: &str, hash: &str) -> bool {
        self.kind == "memory_restore" && self.owner_id == owner && self.workspace_id == workspace
            && self.candidate_sha256 == hash
    }

    fn may_reconfirm(&self, epoch: &str, now: u64) -> bool {
        !self.receipt_present && (matches!(self.state.as_str(), "expired" | "source_closed")
            || (self.state == "awaiting_confirmation" && (self.native_epoch != epoch || now >= self.expires_at)))
    }
}

impl DesktopRepairState {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            store: Mutex::new(None),
            #[cfg(test)]
            owner_effect_calls: std::sync::atomic::AtomicU64::new(0),
        }
    }
    fn mark_owner_effect_started(&self, started: &mut bool) {
        *started = true;
        #[cfg(test)]
        self.owner_effect_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn with_store<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let mut store = self.store.lock().map_err(storage)?;
        if store.is_none() {
            // Authentication cleanup can be the first use of this local store.
            if let Some(parent) = self.path.parent().filter(|path| !path.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(storage)?;
                let metadata = std::fs::symlink_metadata(parent).map_err(storage)?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err("xingshi.repair.storage_unavailable");
                }
                #[cfg(windows)]
                if std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 0x400 != 0 {
                    return Err("xingshi.repair.storage_unavailable");
                }
            }
            let connection = Connection::open(&self.path).map_err(storage)?;
            connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
                CREATE TABLE IF NOT EXISTS repair_proposals(
                  proposal_id TEXT PRIMARY KEY,owner_id TEXT NOT NULL,workspace_id TEXT NOT NULL,native_epoch TEXT NOT NULL,
                  kind TEXT NOT NULL,candidate_sha256 TEXT NOT NULL,state TEXT NOT NULL,payload_json TEXT,
                  metadata_json TEXT NOT NULL,receipt_json TEXT,error_code TEXT,attempt_id TEXT UNIQUE,created_at INTEGER NOT NULL,expires_at INTEGER NOT NULL);
                UPDATE repair_proposals SET state='expired',payload_json=NULL,error_code='xingshi.repair.session_ended' WHERE state='awaiting_confirmation';
                UPDATE repair_proposals SET state='unknown',payload_json=NULL,error_code='xingshi.repair.response_unknown' WHERE state='applying';")
                .map_err(storage)?;
            *store = Some(connection);
        }
        action(store.as_ref().ok_or("xingshi.repair.storage_unavailable")?)
    }
    fn freeze(
        &self,
        app: &AppHandle,
        kind: &str,
        hash: &str,
        payload: Value,
        metadata: Value,
        attempt: Option<String>,
    ) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        let now = ipc::unix_time_ms()?;
        let encoded = serde_json::to_string(&payload).map_err(storage)?;
        if encoded.len() > MAX_PROPOSAL_BYTES {
            return Err("xingshi.repair.candidate_too_large");
        }
        let id = format!(
            "repair-{}",
            &digest(&json!({"epoch":scope.epoch,"kind":kind,"candidate":hash}))?[..40]
        );
        self.with_store(|store|{
            store.execute("INSERT INTO repair_proposals(proposal_id,owner_id,workspace_id,native_epoch,kind,candidate_sha256,state,
                payload_json,metadata_json,attempt_id,created_at,expires_at) VALUES(?1,?2,?3,?4,?5,?6,'awaiting_confirmation',?7,?8,?9,?10,?11)
                ON CONFLICT(proposal_id) DO NOTHING",params![id,scope.native.owner_person_id,scope.native.personal_workspace_id,scope.epoch,kind,hash,encoded,
                    serde_json::to_string(&metadata).map_err(storage)?,attempt,now,now+LIFETIME_MS]).map_err(storage)?;Ok(())
        })?;
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)?;
        self.proposal_status(app, &id)
    }
    fn memory_attempt(&self, attempt: &str) -> Result<Option<MemoryAttemptSnapshot>, &'static str> {
        self.with_store(|store| store.query_row(
            "SELECT proposal_id,owner_id,workspace_id,native_epoch,kind,candidate_sha256,state,attempt_id,expires_at,receipt_json IS NOT NULL
             FROM repair_proposals WHERE attempt_id=?1", [attempt], |row| Ok(MemoryAttemptSnapshot {
                proposal_id:row.get(0)?,owner_id:row.get(1)?,workspace_id:row.get(2)?,native_epoch:row.get(3)?,
                kind:row.get(4)?,candidate_sha256:row.get(5)?,state:row.get(6)?,repair_attempt_id:row.get(7)?,
                expires_at:row.get(8)?,receipt_present:row.get(9)?,
            })).optional().map_err(storage))
    }

    /// A new confirmation generation retains the original owner attempt. Its
    /// new proposal ID makes a slow old-password request fail its old-ID CAS.
    fn rebind_memory_confirmation(&self, before:&MemoryAttemptSnapshot, owner:&str, workspace:&str,
        epoch:&str, hash:&str, new_proposal_id:&str, payload:&Value, metadata:&Value,
        owner_receipt_present:bool, now:u64) -> Result<(), &'static str> {
        if owner_receipt_present || !before.matches(owner,workspace,hash) || !before.may_reconfirm(epoch,now)
            || new_proposal_id==before.proposal_id {
            return Err("xingshi.repair.conflict");
        }
        let encoded=serde_json::to_string(payload).map_err(storage)?;
        if encoded.len()>MAX_PROPOSAL_BYTES {return Err("xingshi.repair.candidate_too_large");}
        let mut metadata=metadata.clone();
        metadata.as_object_mut().ok_or("xingshi.repair.invalid_candidate")?.remove("native_confirmation");
        self.with_store(|store| {
            let changed=store.execute("UPDATE repair_proposals SET proposal_id=?1,native_epoch=?2,
                state='awaiting_confirmation',payload_json=?3,metadata_json=?4,receipt_json=NULL,error_code=NULL,expires_at=?5
                WHERE proposal_id=?6 AND kind='memory_restore' AND candidate_sha256=?7 AND attempt_id=?8
                  AND owner_id=?9 AND workspace_id=?10 AND state=?11 AND native_epoch=?12 AND expires_at=?13
                  AND receipt_json IS NULL",
                params![new_proposal_id,epoch,encoded,serde_json::to_string(&metadata).map_err(storage)?,now+LIFETIME_MS,
                    before.proposal_id,hash,before.repair_attempt_id,owner,workspace,before.state,before.native_epoch,before.expires_at])
                .map_err(storage)?;
            if changed!=1 {return Err("xingshi.repair.conflict");}
            Ok(())
        })
    }
    fn load(&self, app: &AppHandle, id: &str, by_attempt: bool) -> Result<Proposal, &'static str> {
        let scope = local_scope(app)?;
        self.with_store(|store|{
            let field=if by_attempt{"attempt_id"}else{"proposal_id"};
            let row=store.query_row(&format!("SELECT proposal_id,kind,candidate_sha256,state,payload_json,metadata_json,receipt_json,error_code,attempt_id,
                native_epoch,expires_at FROM repair_proposals WHERE {field}=?1 AND owner_id=?2 AND workspace_id=?3"),
                params![id,scope.native.owner_person_id,scope.native.personal_workspace_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
                    row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,String>(5)?,row.get::<_,Option<String>>(6)?,row.get::<_,Option<String>>(7)?,
                    row.get::<_,Option<String>>(8)?,row.get::<_,String>(9)?,row.get::<_,u64>(10)?))).optional().map_err(storage)?
                .ok_or("xingshi.repair.proposal_unavailable")?;
            let (id,kind,hash,mut state,payload,metadata,receipt,error,attempt,epoch,expires)=row;
            if state=="awaiting_confirmation" && (epoch!=scope.epoch || ipc::unix_time_ms()?>=expires){
                store.execute("UPDATE repair_proposals SET state='expired',payload_json=NULL,error_code='xingshi.repair.session_ended' WHERE proposal_id=?1",[&id]).map_err(storage)?;
                state="expired".to_owned();
            }
            Ok(Proposal{id,kind,hash,state:state.clone(),payload:if state=="awaiting_confirmation"{payload.map(|value|serde_json::from_str(&value).map_err(storage)).transpose()?.unwrap_or(Value::Null)}else{Value::Null},
                metadata:serde_json::from_str(&metadata).map_err(storage)?,receipt:receipt.map(|value|serde_json::from_str(&value).map_err(storage)).transpose()?,error,attempt})
        })
    }
    fn finish(
        &self,
        id: &str,
        state: &str,
        receipt: Option<&Value>,
        error: Option<&str>,
    ) -> Result<(), &'static str> {
        self.with_store(|store|{
            store.execute("UPDATE repair_proposals SET state=?2,payload_json=NULL,receipt_json=?3,error_code=?4 WHERE proposal_id=?1",
                params![id,state,receipt.map(serde_json::to_string).transpose().map_err(storage)?,error]).map_err(storage)?;Ok(())
        })
    }
    pub fn clear_pending(&self) -> Result<(), &'static str> {
        self.with_store(|store|{
            store.execute("UPDATE repair_proposals SET state='expired',payload_json=NULL,error_code='xingshi.repair.session_ended' WHERE state='awaiting_confirmation'",[]).map_err(storage)?;Ok(())
        })
    }
    pub fn invalidate_reference(&self, reference: &str) -> Result<(), &'static str> {
        self.with_store(|store|{
            let mut query=store.prepare("SELECT proposal_id,metadata_json FROM repair_proposals WHERE state='awaiting_confirmation'").map_err(storage)?;
            let rows=query.query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).map_err(storage)?.collect::<Result<Vec<_>,_>>().map_err(storage)?;
            for (id,metadata) in rows{
                let metadata:Value=serde_json::from_str(&metadata).map_err(storage)?;
                if metadata["reference_ids"].as_array().is_some_and(|values|values.iter().any(|value|value.as_str()==Some(reference))){
                    store.execute("UPDATE repair_proposals SET state='source_closed',payload_json=NULL,error_code='xingshi.backup.reference_unavailable' WHERE proposal_id=?1",[id]).map_err(storage)?;
                }
            }Ok(())
        })
    }
    pub fn dispatch(
        &self,
        app: &AppHandle,
        actor: &str,
        workspace: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        if scope.native.owner_person_id != actor || scope.native.personal_workspace_id != workspace
        {
            return Err("xingshi.repair.scope_mismatch");
        }
        if serde_json::to_vec(&payload).map_err(storage)?.len() > MAX_PROPOSAL_BYTES {
            return Err("xingshi.repair.invalid_request");
        }
        let request: RepairRequest =
            serde_json::from_value(payload).map_err(|_| "xingshi.repair.invalid_request")?;
        let result = match request {
            RepairRequest::Catalog {} => catalog(app),
            RepairRequest::Authorize {
                capability_id,
                execution_id,
                arguments_sha256,
                arguments,
                arguments_json,
            } => authorize(
                app,
                &capability_id,
                &execution_id,
                &arguments_sha256,
                arguments,
                &arguments_json,
            ),
            RepairRequest::Probe {} => Ok(
                json!({"schema_version":1,"reference_reader":"available","normal_owner":owner_availability(app),
                "repair_mode":app.state::<DesktopBeichenState>().local_repair_mode(actor)?,"arbitrary_sql":false,"arbitrary_schema_repair":false}),
            ),
            RepairRequest::CurrentMemory {
                canonical_memory_id,
            } => with_owner(app, |postgres, database| {
                serde_json::to_value(
                    postgres
                        .xingshi_formal()?
                        .formal_memory_maintenance_target(database, &canonical_memory_id)
                        .map_err(owner_error)?,
                )
                .map_err(storage)
            }),
            RepairRequest::MemoryInspect { canonical_memory_id } => with_owner(app, |postgres, database| {
                serde_json::to_value(postgres.xingshi_formal()?.inspect_formal_memory_repair(database,&canonical_memory_id)
                    .map_err(owner_error)?).map_err(storage)
            }),
            RepairRequest::MemoryRestorePropose {reference_id,canonical_memory_id,expected_physical_sha256,reason} => {
                require_reason(&reason)?;
                require_maintenance_permission(app)?;
                let (owner_request,summary,owner_receipt_present)=with_owner(app,|postgres,database| {
                    let source=app.state::<DesktopBackupReaderState>().formal_memory_source(app,&reference_id,database,&canonical_memory_id)?;
                    let actor_person_id=crate::governance_credentials::authenticated_core_admin_person_id(
                        &app.state::<DesktopIdentityState>(),postgres).map_err(|_|"xingshi.repair.governance_unavailable")?;
                    let attempt=digest(&json!({"kind":"formal_memory_compound","workspace_id":database,
                        "canonical_memory_id":canonical_memory_id,"expected_physical_sha256":expected_physical_sha256,
                        "source":source.provenance(),"reason":reason,"actor_person_id":actor_person_id}))?;
                    let request=FormalMemoryRepairRequest {repair_attempt_id:format!("memrepair-{}",&attempt[..48]),
                        workspace_id:database.to_owned(),canonical_memory_id,expected_physical_sha256,
                        source:source.provenance().clone(),reason,actor_person_id,now_unix_ms:ipc::unix_time_ms()?};
                    let owner_receipt_present=postgres.xingshi_formal()?.formal_memory_repair_status(&request).map_err(owner_error)?.is_some();
                    Ok((request,source.summary(),owner_receipt_present))
                })?;
                let hash=formal_memory_repair_candidate_sha256(&owner_request).map_err(owner_error)?;
                let metadata=json!({"owner_request":owner_request,"reference_id":reference_id,"reference_ids":[reference_id]});
                let prior=self.memory_attempt(&owner_request.repair_attempt_id)?;
                let now=ipc::unix_time_ms()?;
                if let Some(prior)=&prior {
                    if !prior.matches(&scope.native.owner_person_id,&scope.native.personal_workspace_id,&hash) {
                        return Err("xingshi.repair.conflict");
                    }
                    if owner_receipt_present || !prior.may_reconfirm(&scope.epoch,now) {
                        return self.proposal_status(app,&prior.proposal_id);
                    }
                } else if owner_receipt_present {
                    return Err("xingshi.repair.attempt_already_completed");
                }
                // Status recovery above is independent of the changed target.
                // Only a provably pre-effect reconfirmation needs a fresh CAS.
                let inspection=with_owner(app,|postgres,database|postgres.xingshi_formal()?
                    .inspect_formal_memory_repair(database,&owner_request.canonical_memory_id).map_err(owner_error))?;
                if inspection.physical_sha256!=owner_request.expected_physical_sha256 {return Err("xingshi.repair.conflict");}
                if inspection.issues.is_empty() {return Err("xingshi.repair.target_healthy");}
                let payload=json!({"owner_request":owner_request,"inspection":inspection,
                    "source_summary":summary,"reference_id":reference_id,"data_not_authority":true});
                if let Some(prior)=prior {
                    let id=format!("repair-{}",ipc::random_hex(20)?);
                    self.rebind_memory_confirmation(&prior,&scope.native.owner_person_id,&scope.native.personal_workspace_id,
                        &scope.epoch,&hash,&id,&payload,&metadata,owner_receipt_present,now)?;
                    self.proposal_status(app,&id)
                } else {
                    self.freeze(app,"memory_restore",&hash,payload,metadata,Some(owner_request.repair_attempt_id.clone()))
                }
            },
            RepairRequest::MemoryRestoreStatus {repair_attempt_id} => {
                let proposal=self.load(app,&repair_attempt_id,true)?;
                if proposal.kind!="memory_restore" {return Err("xingshi.repair.invalid_candidate");}
                self.proposal_status(app,&proposal.id)
            },
            RepairRequest::CurrentRow {
                table_name,
                target_key,
            } => {
                if !XINGSHI_REFERENCE_ROW_REPAIR_TABLES.contains(&table_name.as_str()) {
                    return Err("xingshi.repair.unsupported_owner_adapter");
                }
                let database = scope.profile.workspace_database_key();
                with_backup(app, |backup| {
                    backup
                        .row_restore_current_row(database, &table_name, &target_key)
                        .map_err(owner_error)
                })
            }
            RepairRequest::MaintenancePropose {
                canonical_memory_id,
                expected_revision,
                maintenance_action,
                zones,
                reason,
                source_refs,
            } => {
                require_reason(&reason)?;
                require_maintenance_permission(app)?;
                if source_refs.len() > 8 {
                    return Err("xingshi.repair.invalid_request");
                }
                let reader = app.state::<DesktopBackupReaderState>();
                for evidence in &source_refs {
                    reader.validate_evidence(app, evidence)?;
                }
                let (maintenance, before) = with_owner(app, |postgres, database| {
                    let target = postgres
                        .xingshi_formal()?
                        .formal_memory_maintenance_target(database, &canonical_memory_id)
                        .map_err(owner_error)?;
                    if target.revision != expected_revision {
                        return Err("xingshi.repair.conflict");
                    }
                    let actor_person_id =
                        crate::governance_credentials::authenticated_core_admin_person_id(
                            &app.state::<DesktopIdentityState>(),
                            postgres,
                        )
                        .map_err(|_| "xingshi.repair.governance_unavailable")?;
                    Ok((
                        FormalMemoryMaintenanceRequest {
                            workspace_id: database.to_owned(),
                            canonical_memory_id,
                            expected_revision,
                            action: maintenance_action,
                            zones,
                            reason,
                            actor_person_id,
                            now_unix_ms: ipc::unix_time_ms()?,
                        },
                        target.zones,
                    ))
                })?;
                let hash = formal_memory_maintenance_candidate_sha256(&maintenance)
                    .map_err(owner_error)?;
                let metadata = json!({"lookup":{"workspace_id":maintenance.workspace_id,"canonical_memory_id":maintenance.canonical_memory_id,"expected_revision":maintenance.expected_revision},
                    "source_refs":source_refs,"reference_ids":source_refs.iter().map(|source|&source.reference_id).collect::<Vec<_>>()});
                self.freeze(app,"maintenance",&hash,json!({"owner_request":maintenance,"before":before,"source_refs":source_refs,
                    "diff":{"before":before,"after":maintenance.zones,"action":maintenance.action},"data_not_authority":true}),metadata,None)
            }
            RepairRequest::ProposalStatus { proposal_id } => {
                self.proposal_status(app, &proposal_id)
            }
            RepairRequest::RestoreStatus { restore_attempt_id } => {
                let proposal = self.load(app, &restore_attempt_id, true)?;
                self.proposal_status(app, &proposal.id)
            }
            RepairRequest::RestorePropose {
                source,
                table_name,
                target_key,
                expected_current,
                reason,
            } => self.restore_propose(
                app,
                source,
                table_name,
                target_key,
                expected_current,
                reason,
            ),
            RepairRequest::InspectStructure { structure_id } => with_owner(app, |postgres, _| {
                postgres
                    .xingshi_formal()?
                    .inspect_known_repair_structure(&structure_id)
                    .map_err(owner_error)
            }),
            RepairRequest::StructurePropose {
                structure_id,
                expected_inspection_sha256,
                reason,
            } => {
                require_reason(&reason)?;
                require_maintenance_permission(app)?;
                let inspection = with_owner(app, |postgres, _| {
                    postgres
                        .xingshi_formal()?
                        .inspect_known_repair_structure(&structure_id)
                        .map_err(owner_error)
                })?;
                if inspection["inspection_sha256"].as_str()
                    != Some(expected_inspection_sha256.as_str())
                    || inspection["present"] != false
                    || inspection["dependencies_ready"] != true
                {
                    return Err("xingshi.repair.conflict");
                }
                let metadata = json!({"structure_id":structure_id,"expected_inspection_sha256":expected_inspection_sha256,"reference_ids":[]});
                let hash = digest(&json!({"candidate":metadata,"reason":reason}))?;
                self.freeze(app,"structure",&hash,json!({"structure_id":structure_id,"inspection":inspection,"reason":reason,"definition_is_data":true}),metadata,None)
            }
        }?;
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)?;
        Ok(result)
    }
    fn restore_propose(
        &self,
        app: &AppHandle,
        source: RestoreSource,
        table_name: String,
        target_key: Value,
        expected_current: XingshiRowRestoreExpectedCurrent,
        reason: String,
    ) -> Result<Value, &'static str> {
        require_reason(&reason)?;
        require_maintenance_permission(app)?;
        if !XINGSHI_REFERENCE_ROW_REPAIR_TABLES.contains(&table_name.as_str()) {
            return Err("xingshi.repair.unsupported_owner_adapter");
        }
        let database = crate::authenticated_workspace_database_key_for_person(
            app,
            &local_scope(app)?.native.owner_person_id,
        )?;
        let now = ipc::unix_time_ms()?;
        let intent_hash = digest(
            &json!({"source":source,"table_name":table_name,"target_key":target_key,"expected_current":expected_current,"reason":reason}),
        )?;
        let preview_attempt = format!(
            "row-restore-{}",
            &digest(&json!({"epoch":local_scope(app)?.epoch,"candidate":intent_hash}))?[..40]
        );
        let (mut owner_request, evidence, review) = match &source {
            RestoreSource::RegisteredBackup { backup_id } => {
                let (request, review) = with_backup(app, |backup| {
                    let registered = backup
                        .registered_backup_request(&database, backup_id)
                        .map_err(owner_error)?
                        .ok_or("xingshi.repair.source_not_found")?;
                    let request = XingshiRowRestoreRequest {
                        restore_attempt_id: preview_attempt.clone(),
                        backup: registered,
                        table_name: table_name.clone(),
                        target_key: target_key.clone(),
                        expected_current: expected_current.clone(),
                        restored_at_unix_ms: now,
                    };
                    let review = backup
                        .review_registered_backup_row(&request)
                        .map_err(owner_error)?;
                    Ok((request, review))
                })?;
                (
                    serde_json::to_value(request).map_err(storage)?,
                    None,
                    review,
                )
            }
            RestoreSource::EncryptedReference {
                reference_id,
                material_id,
                sha256,
            } => {
                let evidence = ReferenceEvidence {
                    reference_id: reference_id.clone(),
                    material_id: material_id.clone(),
                    sha256: sha256.clone(),
                    record_index: None,
                    table_name: None,
                };
                let original = app.state::<DesktopBackupReaderState>().relation_source(
                    app,
                    &evidence,
                    &table_name,
                    &target_key,
                )?;
                let provenance = provenance(&original)?;
                VerifiedXingshiReferenceRow::from_authenticated_material(
                    provenance.clone(),
                    table_name.clone(),
                    original["header"].clone(),
                    original["row"].clone(),
                )
                .map_err(owner_error)?;
                let current = with_backup(app, |backup| {
                    backup
                        .row_restore_current_row(&database, &table_name, &target_key)
                        .map_err(owner_error)
                })?;
                if current["expected_current"]
                    != serde_json::to_value(&expected_current).map_err(storage)?
                {
                    return Err("xingshi.repair.conflict");
                }
                let request = XingshiReferenceRowRestoreRequest {
                    restore_attempt_id: preview_attempt.clone(),
                    workspace_id: database.clone(),
                    table_name: table_name.clone(),
                    target_key: target_key.clone(),
                    expected_current: expected_current.clone(),
                    source: provenance,
                    restored_at_unix_ms: now,
                };
                (
                    serde_json::to_value(request).map_err(storage)?,
                    Some(evidence),
                    json!({"before":current["row"],"after":original["row"],"expected_current":expected_current,
                        "source":{"reference_id":reference_id,"material_id":material_id,"sha256":sha256,
                            "record_index":original["record_index"],"table_name":table_name}}),
                )
            }
        };
        let hash = digest(&json!({"intent":intent_hash,"review":review}))?;
        let attempt = format!(
            "row-restore-{}",
            &digest(&json!({"epoch":local_scope(app)?.epoch,"candidate":hash}))?[..40]
        );
        owner_request["restore_attempt_id"] = json!(attempt);
        let references = evidence
            .iter()
            .map(|source| source.reference_id.clone())
            .collect::<Vec<_>>();
        let metadata = json!({"source":source,"owner_request":owner_request,"source_evidence":evidence,"reference_ids":references,
            "source_manifest_sha256":review["source"]["manifest_sha256"]});
        self.freeze(app,"restore",&hash,json!({"source":source,"owner_request":owner_request,"diff":review,"reason":reason,
            "expected_current":expected_current,"data_not_authority":true,"schema_transform_supported":false}),metadata,Some(attempt))
    }
    fn proposal_status(&self, app: &AppHandle, id: &str) -> Result<Value, &'static str> {
        let proposal = self.load(app, id, false)?;
        // Read the authoritative receipt after a response loss. Never reapply,
        // manufacture a fresh attempt, or treat readback alone as its receipt.
        let mut receipt = proposal.receipt.clone();
        if receipt.is_none() && matches!(proposal.state.as_str(), "applying" | "unknown") {
            receipt = self.owner_receipt(app, &proposal).ok().flatten();
        }
        if let (Some(receipt), Some(confirmation)) = (receipt.as_mut().and_then(Value::as_object_mut),
            proposal.metadata.get("native_confirmation").and_then(Value::as_object)) {
            receipt.extend(confirmation.clone());
        }
        let state = receipt
            .as_ref()
            .map(|receipt| receipt_state(&proposal.kind, receipt))
            .unwrap_or(if proposal.state == "completed" {
                "unknown"
            } else {
                proposal.state.as_str()
            });
        Ok(
            json!({"schema_version":1,"proposal_id":proposal.id,"kind":proposal.kind,"candidate_sha256":proposal.hash,
            "status":state,"confirmation_required":state=="awaiting_confirmation","restore_attempt_id":proposal.attempt,
            "repair_attempt_id":if proposal.kind=="memory_restore"{proposal.attempt.as_ref()}else{None},
            "candidate":if state=="awaiting_confirmation"{proposal.payload}else{Value::Null},"receipt":receipt,"error_code":proposal.error,
            "completion_scope":if proposal.kind=="restore"{"one_physical_content_row"}else if proposal.kind=="memory_restore"{"one_canonical_memory_complete_closure"}else{"owner_logical_object"},
            "source_closed_invalidates_unconfirmed":true,"data_not_authority":true}),
        )
    }
    pub fn list_for_ui(&self, app: &AppHandle) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        let ids=self.with_store(|store|{
            let mut query=store.prepare("SELECT proposal_id FROM repair_proposals WHERE owner_id=?1 AND workspace_id=?2 ORDER BY created_at DESC LIMIT 20").map_err(storage)?;
            query.query_map(params![scope.native.owner_person_id,scope.native.personal_workspace_id],|row|row.get::<_,String>(0)).map_err(storage)?
                .collect::<Result<Vec<_>,_>>().map_err(storage)
        })?;
        let proposals=ids.iter().map(|id|{
            let value=self.proposal_status(app,id)?;
            Ok(json!({"proposal_id":value["proposal_id"],"kind":value["kind"],"candidate_sha256":value["candidate_sha256"],
                "status":value["status"],"confirmation_required":value["confirmation_required"],"restore_attempt_id":value["restore_attempt_id"],"error_code":value["error_code"]}))
        }).collect::<Result<Vec<_>,&'static str>>()?;
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)?;
        Ok(json!({"schema_version":1,"proposals":proposals}))
    }
    fn owner_receipt(
        &self,
        app: &AppHandle,
        proposal: &Proposal,
    ) -> Result<Option<Value>, &'static str> {
        match proposal.kind.as_str() {
            "maintenance" => {
                let lookup = &proposal.metadata["lookup"];
                with_owner(app, |postgres, _| {
                    postgres
                        .xingshi_formal()?
                        .formal_memory_maintenance_receipt(
                            lookup["workspace_id"]
                                .as_str()
                                .ok_or("xingshi.repair.invalid_candidate")?,
                            lookup["canonical_memory_id"]
                                .as_str()
                                .ok_or("xingshi.repair.invalid_candidate")?,
                            lookup["expected_revision"]
                                .as_u64()
                                .ok_or("xingshi.repair.invalid_candidate")?,
                            &proposal.hash,
                        )
                        .map_err(owner_error)?
                        .map(serde_json::to_value)
                        .transpose()
                        .map_err(storage)
                })
            }
            "restore" => with_backup(app, |backup| {
                if proposal.metadata["source"]["kind"] == "registered_backup" {
                    let request: XingshiRowRestoreRequest =
                        serde_json::from_value(proposal.metadata["owner_request"].clone())
                            .map_err(storage)?;
                    backup
                        .row_restore_status(&request)
                        .map_err(owner_error)?
                        .map(serde_json::to_value)
                        .transpose()
                        .map_err(storage)
                } else {
                    let request: XingshiReferenceRowRestoreRequest =
                        serde_json::from_value(proposal.metadata["owner_request"].clone())
                            .map_err(storage)?;
                    backup
                        .reference_row_restore_status(&request)
                        .map_err(owner_error)?
                        .map(serde_json::to_value)
                        .transpose()
                        .map_err(storage)
                }
            }),
            "memory_restore" => with_owner(app,|postgres,_| {
                let request:FormalMemoryRepairRequest=serde_json::from_value(proposal.metadata["owner_request"].clone()).map_err(storage)?;
                postgres.xingshi_formal()?.formal_memory_repair_status(&request).map_err(owner_error)?
                    .map(serde_json::to_value).transpose().map_err(storage)
            }),
            _ => Ok(None),
        }
    }
    pub fn confirm(
        &self,
        app: &AppHandle,
        request: &mut ConfirmProposal,
    ) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        let proposal = self.load(app, &request.proposal_id, false)?;
        if proposal.hash != request.candidate_sha256 {
            return Err("xingshi.repair.candidate_changed");
        }
        if proposal.state != "awaiting_confirmation" {
            return self.proposal_status(app, &proposal.id);
        }
        validate_frozen_candidate(&proposal)?;
        if matches!(proposal.kind.as_str(),"maintenance"|"memory_restore")
            && request.actor_person_id.as_deref() != proposal.payload["owner_request"]["actor_person_id"].as_str() {
            return Err("xingshi.repair.confirmation_actor_changed");
        }
        require_maintenance_permission(app)?;
        let evidence = proposal
            .metadata
            .get("source_refs")
            .cloned()
            .unwrap_or(json!([]));
        for evidence in
            serde_json::from_value::<Vec<ReferenceEvidence>>(evidence).map_err(storage)?
        {
            app.state::<DesktopBackupReaderState>()
                .validate_evidence(app, &evidence)?;
        }
        // A failed or empty password never consumes the frozen candidate and
        // never reaches an owner. Every kind uses this same confirmation gate.
        let confirmation = crate::governance_credentials::issue_repair_confirmation(
            &app.state::<DesktopIdentityState>(), &app.state::<DesktopPostgresState>(),
            &proposal.kind, &proposal.id, &proposal.hash, std::mem::take(&mut request.password),
        ).map_err(|_| "xingshi.repair.reauthentication_failed")?;
        let recheck = || -> Result<(), &'static str> {
            app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
            confirmation.validate_for(&app.state::<DesktopIdentityState>(), &app.state::<DesktopPostgresState>(),
                &proposal.kind, &proposal.id, &proposal.hash)
                .map_err(|_| "xingshi.repair.reauthentication_failed")
        };
        recheck()?;
        let mut confirmed_metadata = proposal.metadata.clone();
        confirmed_metadata["native_confirmation"] = confirmation.metadata();
        // Consume the local confirmation once, before crossing an owner effect
        // boundary. An ambiguous error thereafter is status-only.
        self.with_store(|store|{
            let count=store.execute("UPDATE repair_proposals SET state='applying',metadata_json=?7 WHERE proposal_id=?1 AND state='awaiting_confirmation'
                AND candidate_sha256=?2 AND native_epoch=?3 AND owner_id=?4 AND workspace_id=?5 AND expires_at>?6",
                params![proposal.id,proposal.hash,scope.epoch,scope.native.owner_person_id,scope.native.personal_workspace_id,ipc::unix_time_ms()?,
                    serde_json::to_string(&confirmed_metadata).map_err(storage)?]).map_err(storage)?;
            if count!=1{return Err("xingshi.repair.conflict");}Ok(())
        })?;
        let mut owner_effect_started = false;
        let result = (|| match proposal.kind.as_str() {
            "maintenance" => with_owner(app, |postgres, _| {
                let mut maintenance: FormalMemoryMaintenanceRequest =
                    serde_json::from_value(proposal.payload["owner_request"].clone())
                        .map_err(storage)?;
                if request.actor_person_id.as_deref() != Some(maintenance.actor_person_id.as_str())
                {
                    return Err("xingshi.repair.confirmation_actor_changed");
                }
                maintenance.now_unix_ms = ipc::unix_time_ms()?;
                if formal_memory_maintenance_candidate_sha256(&maintenance).map_err(owner_error)?
                    != proposal.hash
                {
                    return Err("xingshi.repair.candidate_changed");
                }
                let reauth = confirmation.memory_maintenance_receipt(&maintenance.actor_person_id)
                .map_err(|_| "xingshi.formal_memory_maintenance_reauth_failed")?;
                let owner = postgres.xingshi_formal()?;
                recheck()?;
                self.mark_owner_effect_started(&mut owner_effect_started);
                let result = owner.maintain_formal_memory(&maintenance, &reauth)
                    .map_err(owner_error)?;
                app.state::<DesktopXingshiFormalState>().wake();
                serde_json::to_value(result.receipt).map_err(storage)
            }),
            "memory_restore" => with_owner(app,|postgres,database| {
                let mut owner_request:FormalMemoryRepairRequest=serde_json::from_value(proposal.payload["owner_request"].clone()).map_err(storage)?;
                if owner_request.workspace_id!=database || request.actor_person_id.as_deref()!=Some(owner_request.actor_person_id.as_str()) {
                    return Err("xingshi.repair.confirmation_actor_changed");
                }
                let reference_id=proposal.metadata["reference_id"].as_str().ok_or("xingshi.repair.invalid_candidate")?;
                let source=app.state::<DesktopBackupReaderState>().formal_memory_source(app,reference_id,database,&owner_request.canonical_memory_id)?;
                if source.provenance()!=&owner_request.source {return Err("xingshi.repair.candidate_changed");}
                owner_request.now_unix_ms=ipc::unix_time_ms()?;
                if formal_memory_repair_candidate_sha256(&owner_request).map_err(owner_error)?!=proposal.hash {
                    return Err("xingshi.repair.candidate_changed");
                }
                let reauth=confirmation.memory_repair_receipt(&owner_request.actor_person_id)
                    .map_err(|_|"xingshi.formal_memory_maintenance_reauth_failed")?;
                let owner=postgres.xingshi_formal()?;
                recheck()?;
                self.mark_owner_effect_started(&mut owner_effect_started);
                serde_json::to_value(owner.repair_formal_memory(&owner_request,&source,&reauth).map_err(owner_error)?).map_err(storage)
            }),
            "restore" => {
                let actual = if let Some(evidence) = proposal
                    .metadata
                    .get("source_evidence")
                    .filter(|value| !value.is_null())
                {
                    let evidence: ReferenceEvidence =
                        serde_json::from_value(evidence.clone()).map_err(storage)?;
                    let table = proposal.metadata["owner_request"]["table_name"]
                        .as_str()
                        .ok_or("xingshi.repair.invalid_candidate")?;
                    Some(app.state::<DesktopBackupReaderState>().relation_source(
                        app,
                        &evidence,
                        table,
                        &proposal.metadata["owner_request"]["target_key"],
                    )?)
                } else {
                    None
                };
                with_backup(app, |backup| {
                    if let Some(original) = actual {
                        let owner: XingshiReferenceRowRestoreRequest =
                            serde_json::from_value(proposal.metadata["owner_request"].clone())
                                .map_err(storage)?;
                        let source = VerifiedXingshiReferenceRow::from_authenticated_material(
                            provenance(&original)?,
                            owner.table_name.clone(),
                            original["header"].clone(),
                            original["row"].clone(),
                        )
                        .map_err(owner_error)?;
                        recheck()?;
                        self.mark_owner_effect_started(&mut owner_effect_started);
                        serde_json::to_value(
                            backup
                                .restore_reference_row(&owner, &source)
                                .map_err(owner_error)?,
                        )
                        .map_err(storage)
                    } else {
                        let owner: XingshiRowRestoreRequest =
                            serde_json::from_value(proposal.metadata["owner_request"].clone())
                                .map_err(storage)?;
                        let source_hash = proposal.metadata["source_manifest_sha256"]
                            .as_str()
                            .ok_or("xingshi.repair.invalid_candidate")?;
                        recheck()?;
                        self.mark_owner_effect_started(&mut owner_effect_started);
                        serde_json::to_value(
                            backup
                                .restore_frozen_backup_row(owner, source_hash)
                                .map_err(owner_error)?,
                        )
                        .map_err(storage)
                    }
                })
            }
            "structure" => with_owner(app, |postgres, _| {
                let id = proposal.metadata["structure_id"]
                    .as_str()
                    .ok_or("xingshi.repair.invalid_candidate")?;
                let expected = proposal.metadata["expected_inspection_sha256"]
                    .as_str()
                    .ok_or("xingshi.repair.invalid_candidate")?;
                let owner = postgres.xingshi_formal()?;
                recheck()?;
                self.mark_owner_effect_started(&mut owner_effect_started);
                owner.repair_known_structure(id, expected)
                    .map_err(owner_error)
            }),
            _ => Err("xingshi.repair.invalid_candidate"),
        })();
        match result {
            Ok(mut receipt) => {
                if let (Some(receipt), Some(metadata)) = (receipt.as_object_mut(), confirmation.metadata().as_object()) {
                    receipt.extend(metadata.clone());
                }
                self.finish(&proposal.id, receipt_state(&proposal.kind, &receipt), Some(&receipt), None)?;
            }
            Err(error) => {
                if !owner_effect_started {
                    // No owner effect was called. Only a new explicit local
                    // password confirmation may retry this frozen candidate.
                    self.with_store(|store|{store.execute("UPDATE repair_proposals SET state='awaiting_confirmation',error_code=?2 WHERE proposal_id=?1 AND state='applying'",
                        params![proposal.id,error]).map_err(storage)?;Ok(())})?;
                } else {
                    let state = if error.starts_with("xingshi.repair.source_")
                        || error=="xingshi.repair.ingest_evidence_unavailable"
                        || error=="xingshi.repair.target_healthy"
                        || error=="xingshi.repair.historical_payload_requires_separate_repair"
                        || error=="xingshi.repair.target_closure_unrepaired"
                        || matches!(
                        error,
                        "xingshi.repair.conflict"
                            | "xingshi.repair.candidate_changed"
                            | "xingshi.repair.unsupported_schema"
                            | "xingshi.repair.unsupported_field"
                            | "xingshi.repair.unsupported_owner_adapter"
                    ) {
                        "rejected"
                    } else {
                        "unknown"
                    };
                    self.finish(&proposal.id, state, None, Some(error))?;
                }
            }
        }
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)?;
        self.proposal_status(app, &proposal.id)
    }
}

fn validate_frozen_candidate(proposal: &Proposal) -> Result<(), &'static str> {
    let actual = match proposal.kind.as_str() {
        "maintenance" => {
            let request: FormalMemoryMaintenanceRequest = serde_json::from_value(
                proposal.payload["owner_request"].clone()).map_err(storage)?;
            formal_memory_maintenance_candidate_sha256(&request).map_err(owner_error)?
        }
        "memory_restore" => {
            if proposal.metadata["owner_request"]!=proposal.payload["owner_request"]
                || proposal.metadata["reference_id"]!=proposal.payload["reference_id"] {
                return Err("xingshi.repair.candidate_changed");
            }
            let request:FormalMemoryRepairRequest=serde_json::from_value(proposal.payload["owner_request"].clone()).map_err(storage)?;
            formal_memory_repair_candidate_sha256(&request).map_err(owner_error)?
        }
        "restore" => {
            let owner = &proposal.metadata["owner_request"];
            if *owner != proposal.payload["owner_request"]
                || proposal.metadata["source"] != proposal.payload["source"]
                || owner["expected_current"] != proposal.payload["expected_current"] {
                return Err("xingshi.repair.candidate_changed");
            }
            let intent = digest(&json!({"source":proposal.payload["source"],
                "table_name":owner["table_name"],"target_key":owner["target_key"],
                "expected_current":owner["expected_current"],"reason":proposal.payload["reason"]}))?;
            digest(&json!({"intent":intent,"review":proposal.payload["diff"]}))?
        }
        "structure" => {
            if proposal.metadata["structure_id"] != proposal.payload["structure_id"] {
                return Err("xingshi.repair.candidate_changed");
            }
            let frozen = json!({"structure_id":proposal.metadata["structure_id"],
                "expected_inspection_sha256":proposal.metadata["expected_inspection_sha256"],
                "reference_ids":proposal.metadata["reference_ids"]});
            digest(&json!({"candidate":frozen,"reason":proposal.payload["reason"]}))?
        }
        _ => return Err("xingshi.repair.invalid_candidate"),
    };
    if actual != proposal.hash { return Err("xingshi.repair.candidate_changed"); }
    Ok(())
}

fn with_owner<T>(
    app: &AppHandle,
    action: impl FnOnce(&DesktopPostgresState, &str) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let scope = local_scope(app)?;
    let formal = app.state::<DesktopXingshiFormalState>();
    let _operation = formal.begin_online_operation()?;
    let database =
        crate::authenticated_workspace_database_key_for_person(app, &scope.native.owner_person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    if postgres.active_workspace_database_key()?.as_deref() != Some(database.as_str()) {
        return Err("xingshi.repair.owner_unavailable");
    }
    let repair = app
        .state::<DesktopBeichenState>()
        .local_repair_mode(&scope.native.owner_person_id)?;
    let access = if repair {
        None
    } else {
        Some(external_access::require(
            app,
            &scope.native.owner_person_id,
            &database,
        )?)
    };
    let result = action(&postgres, &database)?;
    if let Some(access) = access {
        access.recheck(app)?;
    }
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(&scope)?;
    Ok(result)
}
fn with_backup<T>(
    app: &AppHandle,
    action: impl FnOnce(&yichen_xingshi_runtime::XingshiJsonlBackupService) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    with_owner(app, |postgres, database| {
        postgres
            .with_active_xingshi_formal_backup(database, |backup| action(backup))
            .map_err(|_| "xingshi.repair.owner_unavailable")?
    })
}
fn require_maintenance_permission(app: &AppHandle) -> Result<(), &'static str> {
    let postgres = app.state::<DesktopPostgresState>();
    let decision = postgres
        .governance()
        .map_err(|_| "xingshi.repair.governance_unavailable")?
        .authorize_beichen_effect(HardPermission::SystemMaintenance)
        .map_err(|_| "xingshi.repair.governance_unavailable")?;
    if decision.allowed {
        Ok(())
    } else {
        Err("xingshi.repair.permission_denied")
    }
}
fn owner_availability(app: &AppHandle) -> Value {
    let scope = match local_scope(app) {
        Ok(scope) => scope,
        Err(code) => return json!({"available":false,"reason":code}),
    };
    let database = scope.profile.workspace_database_key();
    let postgres = app.state::<DesktopPostgresState>();
    match postgres.active_workspace_database_key() {
        Ok(Some(active)) if active == database => match postgres.xingshi_formal() {
            Ok(_) => json!({"available":true}),
            Err(code) => json!({"available":false,"reason":code}),
        },
        _ => json!({"available":false,"reason":"xingshi.repair.owner_unavailable"}),
    }
}
fn catalog(app: &AppHandle) -> Result<Value, &'static str> {
    let scope = local_scope(app)?;
    let owner = owner_availability(app);
    let available = owner["available"] == true;
    let permission = require_maintenance_permission(app);
    let mut tools = Vec::new();
    for action in REFERENCE_CAPABILITIES {
        tools.push(json!({"capability_id":format!("beichen.xingshi.backup_reference.{action}"),"available":true}));
    }
    for action in REPAIR_CAPABILITIES {
        let reads_independent = matches!(
            action,
            "catalog" | "probe" | "proposal_status" | "restore_status" | "memory_restore_status"
        );
        let writes = action.ends_with("_propose");
        let reason = if !reads_independent && !available {
            Some("xingshi.repair.owner_unavailable")
        } else if writes {
            permission.as_ref().err().copied()
        } else {
            None
        };
        tools.push(json!({"capability_id":format!("beichen.xingshi.repair.{action}"),"available":reason.is_none(),"reason":reason}));
    }
    Ok(
        json!({"schema_version":1,"tools":tools,"scope":{"identity_kind":"native_authenticated","local":true,"workspace_scope":"personal",
        "repair_mode":app.state::<DesktopBeichenState>().local_repair_mode(&scope.native.owner_person_id)?},
        "known_structure_ids":[ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX],"supported_row_tables":XINGSHI_REFERENCE_ROW_REPAIR_TABLES,
        "arbitrary_sql":false,"old_schema_row_transform":false,"compound_memory_row_restore":false,
        "compound_memory_repair":{"available":available && permission.is_ok(),"scope":"one_canonical_memory",
            "source_codecs":["formal-memory-v4-inline","formal-memory-v5-v6-physical"],"aggregate_cas":true,
            "logical_readback_required":true,"reprocess":false}}),
    )
}
fn authorize(
    app: &AppHandle,
    capability: &str,
    execution: &str,
    expected: &str,
    arguments: Value,
    arguments_json: &str,
) -> Result<Value, &'static str> {
    if execution.is_empty()
        || execution.len() > 160
        || arguments_json.len() > 65_536
        || serde_json::from_str::<Value>(arguments_json)
            .map_err(|_| "xingshi.repair.authorization_binding_invalid")?
            != arguments
        || hex::encode(Sha256::digest(arguments_json.as_bytes())) != expected
    {
        return Err("xingshi.repair.authorization_binding_invalid");
    }
    let scope = local_scope(app)?;
    let action = if let Some(action) = capability
        .strip_prefix("beichen.xingshi.backup_reference.")
        .filter(|action| REFERENCE_CAPABILITIES.contains(action))
    {
        let mut request = arguments
            .clone()
            .as_object()
            .cloned()
            .ok_or("xingshi.repair.invalid_request")?;
        if request.insert("action".to_owned(), json!(action)).is_some() {
            return Err("xingshi.repair.invalid_request");
        }
        serde_json::from_value::<crate::xingshi_backup_reader::ReferenceRequest>(Value::Object(
            request,
        ))
        .map_err(|_| "xingshi.repair.invalid_request")?;
        action
    } else if let Some(action) = capability
        .strip_prefix("beichen.xingshi.repair.")
        .filter(|action| REPAIR_CAPABILITIES.contains(action))
    {
        let mut request = arguments
            .as_object()
            .cloned()
            .ok_or("xingshi.repair.invalid_request")?;
        if request.insert("action".to_owned(), json!(action)).is_some() {
            return Err("xingshi.repair.invalid_request");
        }
        serde_json::from_value::<RepairRequest>(Value::Object(request))
            .map_err(|_| "xingshi.repair.invalid_request")?;
        action
    } else {
        return Err("xingshi.repair.capability_denied");
    };
    let permission = if action.ends_with("_propose") {
        require_maintenance_permission(app)
    } else {
        Ok(())
    };
    let hash = digest(
        &json!({"epoch":scope.epoch,"owner":scope.native.owner_person_id,"workspace":scope.native.personal_workspace_id}),
    )?;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(&scope)?;
    Ok(
        json!({"allowed":permission.is_ok(),"capability_id":capability,"execution_id":execution,"arguments_sha256":expected,"scope_sha256":hash,"reason":permission.err()}),
    )
}
fn provenance(original: &Value) -> Result<XingshiReferenceRowRestoreProvenance, &'static str> {
    serde_json::from_value(json!({"package_id":original["package_id"],"inventory_sha256":original["inventory_sha256"],"material_id":original["material_id"],
        "material_sha256":original["material_sha256"],"captured_at_unix_ms":original["captured_at_unix_ms"],"record_index":original["record_index"]})).map_err(storage)
}
fn require_reason(reason: &str) -> Result<(), &'static str> {
    if reason.trim().is_empty() || reason.len() > 8192 {
        Err("xingshi.repair.invalid_request")
    } else {
        Ok(())
    }
}
pub(crate) fn digest(value: &Value) -> Result<String, &'static str> {
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(value).map_err(storage)?,
    )))
}
fn receipt_state(kind: &str, receipt: &Value) -> &'static str {
    if kind != "restore" {
        return "completed";
    }
    let receipt = receipt.get("receipt").unwrap_or(receipt);
    match receipt["disposition"].as_str() {
        Some("restored" | "existing") => "completed",
        Some("row_error") => "row_error",
        Some("rebuild_required") => "rebuild_required",
        _ => "unknown",
    }
}
fn storage<T>(_: T) -> &'static str {
    "xingshi.repair.storage_unavailable"
}
fn owner_error(error: yichen_xingshi_runtime::XingshiFormalError) -> &'static str {
    if error.diagnostic_code().starts_with("xingshi.repair.") {
        return error.diagnostic_code();
    }
    match error.kind() {
        XingshiFormalErrorKind::Conflict | XingshiFormalErrorKind::InvalidTransition => {
            "xingshi.repair.conflict"
        }
        XingshiFormalErrorKind::InvalidRequest => "xingshi.repair.unsupported_schema",
        XingshiFormalErrorKind::NotFound => "xingshi.repair.object_not_found",
        _ => "xingshi.repair.owner_unavailable",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmProposal {
    proposal_id: String,
    candidate_sha256: String,
    actor_person_id: Option<String>,
    #[serde(default)]
    password: String,
}
impl Drop for ConfirmProposal {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.password);
    }
}
#[tauri::command]
pub(crate) fn xingshi_repair_proposals(
    app: AppHandle,
    request: CommandEnvelope<crate::xingshi_backup_reader::EmptyRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request.validate().map_err(storage)?;
    if request.command != "xingshi.repair.proposals" {
        return Err("desktop.invalid_command_name");
    }
    let result = app.state::<DesktopRepairState>().list_for_ui(&app)?;
    CommandResponseEnvelope::succeeded(request.trace, request.command_id, result).map_err(storage)
}
#[tauri::command]
pub(crate) fn xingshi_repair_owner(
    app: AppHandle,
    request: CommandEnvelope<Value>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request.validate().map_err(storage)?;
    if request.command != "xingshi.repair.owner" {
        return Err("desktop.invalid_command_name");
    }
    let scope = local_scope(&app)?;
    let result = app.state::<DesktopRepairState>().dispatch(
        &app,
        &scope.native.owner_person_id,
        &scope.native.personal_workspace_id,
        request.payload,
    )?;
    CommandResponseEnvelope::succeeded(request.trace, request.command_id, result).map_err(storage)
}
#[tauri::command]
pub(crate) async fn xingshi_repair_confirm(
    app: AppHandle,
    mut request: CommandEnvelope<ConfirmProposal>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request.validate().map_err(storage)?;
    if request.command != "xingshi.repair.confirm" {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopRepairState>()
            .confirm(&app, &mut request.payload)?;
        CommandResponseEnvelope::succeeded(request.trace, request.command_id, result)
            .map_err(storage)
    })
    .await
    .map_err(storage)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_producer_fixture_matches_every_strict_native_repair_consumer() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/backup_repair_native_contract_v1.json"
        ))
        .unwrap();
        serde_json::from_value::<RepairRequest>(fixture["authorization"].clone()).unwrap();
        assert_eq!(
            digest(&fixture["authorization"]["arguments"]).unwrap(),
            fixture["authorization"]["arguments_sha256"]
        );
        for name in ["authorization", "canonical_float_vector"] {
            let raw = fixture[name]["arguments_json"].as_str().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(raw).unwrap(),
                fixture[name]["arguments"]
            );
            assert_eq!(
                hex::encode(Sha256::digest(raw.as_bytes())),
                fixture[name]["arguments_sha256"]
            );
        }
        assert_eq!(
            digest(&fixture["canonical_hash_vector"]["arguments"]).unwrap(),
            fixture["canonical_hash_vector"]["arguments_sha256"]
        );
        for example in fixture["requests"].as_array().unwrap() {
            let operation = example["operation"].as_str().unwrap();
            let mut request = example["arguments"].as_object().unwrap().clone();
            let action = example["capability_id"]
                .as_str()
                .unwrap()
                .rsplit('.')
                .next()
                .unwrap();
            request.insert("action".to_owned(), json!(action));
            assert_eq!(Value::Object(request.clone()), example["request"]);
            if operation == "xingshi.backup.reference" {
                serde_json::from_value::<crate::xingshi_backup_reader::ReferenceRequest>(
                    Value::Object(request.clone()),
                )
                .unwrap();
            } else {
                serde_json::from_value::<RepairRequest>(Value::Object(request.clone())).unwrap();
            }
            for forbidden in [
                "password",
                "approved",
                "owner_id",
                "workspace_id",
                "incident_id",
                "worker_generation",
                "sql",
                "path",
            ] {
                request.insert(forbidden.to_owned(), json!("forged"));
                let rejected = if operation == "xingshi.backup.reference" {
                    serde_json::from_value::<crate::xingshi_backup_reader::ReferenceRequest>(
                        Value::Object(request.clone()),
                    )
                    .is_err()
                } else {
                    serde_json::from_value::<RepairRequest>(Value::Object(request.clone())).is_err()
                };
                assert!(rejected, "{operation}.{action} accepts {forbidden}");
                request.remove(forbidden);
            }
        }
    }
    #[test]
    fn frozen_proposal_cleanup_retains_non_body_receipts_and_never_replays_unknown() {
        let root = std::env::temp_dir().join(format!(
            "yichen-repair-proposal-{}",
            ipc::random_hex(16).unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = DesktopRepairState::new(root.join("proposals.sqlite3"));
        let frozen = json!({"diff":{"before":{"summary":"damaged synthetic row"},"after":{"summary":"original synthetic row"}},
            "expected_current":{"kind":"row_sha256","row_sha256":"a".repeat(64)}});
        state.with_store(|store|{
            store.execute("INSERT INTO repair_proposals VALUES('proposal','owner','workspace','epoch','restore','hash','awaiting_confirmation',
                ?1,'{\"reference_ids\":[\"ref\"]}',NULL,NULL,'stable-attempt',1,2)",[serde_json::to_string(&frozen).unwrap()]).unwrap();
            let saved:String=store.query_row("SELECT payload_json FROM repair_proposals WHERE proposal_id='proposal'",[],|row|row.get(0)).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(),frozen);
            Ok(())
        }).unwrap();
        state.invalidate_reference("ref").unwrap();
        state
            .with_store(|store| {
                let row: (String, Option<String>) = store
                    .query_row(
                        "SELECT state,payload_json FROM repair_proposals",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(row, ("source_closed".to_owned(), None));
                Ok(())
            })
            .unwrap();
        state.with_store(|store|{
            store.execute("INSERT INTO repair_proposals VALUES('uncertain','owner','workspace','epoch','restore','hash','applying',
                ?1,'{\"reference_ids\":[]}',NULL,NULL,'uncertain-attempt',1,2)",[serde_json::to_string(&frozen).unwrap()]).unwrap();
            store.execute("INSERT INTO repair_proposals VALUES('complete','owner','workspace','epoch','restore','hash','completed',
                NULL,'{\"reference_ids\":[]}','{\"disposition\":\"restored\"}',NULL,'completed-attempt',1,2)",[]).unwrap();
            Ok(())
        }).unwrap();
        drop(state);
        let recovered = DesktopRepairState::new(root.join("proposals.sqlite3"));
        recovered.with_store(|store|{
            let state:(String,Option<String>,String)=store.query_row("SELECT state,payload_json,attempt_id FROM repair_proposals WHERE proposal_id='uncertain'",[],
                |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
            assert_eq!(state,("unknown".to_owned(),None,"uncertain-attempt".to_owned()));
            let receipt:String=store.query_row("SELECT receipt_json FROM repair_proposals WHERE proposal_id='complete'",[],|row|row.get(0)).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&receipt).unwrap(),json!({"disposition":"restored"}));
            Ok(())
        }).unwrap();
        drop(recovered);
        std::fs::remove_dir_all(root).unwrap();
    }
}
