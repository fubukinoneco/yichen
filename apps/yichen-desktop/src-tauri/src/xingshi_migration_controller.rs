use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_file_native::NativeDirectory;
use tauri_plugin_dialog::DialogExt;
use yichen_xingshi_runtime::{
    MigrationCaptureBudget, MigrationExportReceipt, MigrationLedgerArtifact, MigrationLedgerOperation,
    MigrationRelationSource, PostgresXingshiMigrationCapture, PostgresXingshiMigrationStore,
    MigrationMemoryCandidate, FormalMemoryM01PageEntry, MigrationMemorySourceBinding,
    PostgresXingshiFormalStore, OrganizerWriteLeaseRequest, OrganizerWriteScope,
    ReleaseOrganizerWriteLeaseRequest, FormalMemoryM01PageRequest, migration_target_request_sha256,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::{DesktopBeichenState, NativeMigrationAuthority, XingshiMigrationHostGateway};
use crate::ipc;
use crate::postgres::DesktopPostgresState;
use crate::xingshi_migration_admission::{
    MigrationCapturedScope, MigrationHostScope, MigrationOperationPhase, MigrationOperationRegistry,
    MigrationTaskRequest, RegisteredMigrationOperation,
};
use crate::xingshi_migration_broker::{
    MigrationArtifactObserver, MigrationPrivateArtifacts, OperationPrivateFile, seal_native_export, open_native_import,
};
use crate::xingshi_migration_package::{MaterialDescriptor, PackageBudget, PreparedMaterial, inventory_sha256};

#[path = "xingshi_migration_native_admission.rs"]
mod native_admission;
pub(crate) use native_admission::SelectedPackageReader;
#[path = "xingshi_migration_memory_controller.rs"]
mod memory_controller;
#[path = "xingshi_migration_authorization.rs"]
mod authorization;
#[path = "xingshi_migration_operation_state.rs"]
mod operation_state;

#[cfg(test)]
#[path = "xingshi_migration_app_fixture.rs"]
mod app_fixture;

const CAPTURE_GAPS: [&str; 3] = [
    "M01 mutable ingest state and continuation handover outside the captured canonical journal are not captured",
    "source code and configuration files outside the registered owners are not captured",
    "databases and cognitive stores outside the captured personal PostgreSQL schema and Notebook are not captured",
];

pub(crate) struct MigrationRuntime {
    root: PathBuf,
    registry: Mutex<MigrationOperationRegistry>,
    contexts: Mutex<BTreeMap<String, Arc<OperationContext>>>,
    #[cfg(test)]
    definition_set_observations: authorization::DefinitionSetObservations,
}

struct OperationContext {
    scope: AuthenticatedInterconnectScope,
    ledger: Arc<PostgresXingshiMigrationStore>,
    source: PostgresXingshiMigrationCapture,
    memory: PostgresXingshiFormalStore,
    catalog: Mutex<BTreeMap<String, MigrationRelationSource>>,
    draft: Mutex<Option<MigrationDraft>>,
    busy: AtomicBool,
}

struct MigrationDraft {
    artifacts: MigrationPrivateArtifacts,
    materials: Vec<PreparedMaterial<OperationPrivateFile>>,
    guide: Option<OperationPrivateFile>,
    pending_capture: Option<PendingCapture>,
    read_bytes: u64,
    exported: Option<OperationPrivateFile>,
    imported: Option<ImportedDraft>,
}

struct ImportedDraft {
    package_id: String,
    inventory_sha256: String,
    candidate: Option<MigrationMemoryCandidate>,
    completion: Option<FormalMemoryM01PageEntry>,
    source_count: u64,
    pages: Vec<(u64,u64)>,
}

struct PendingCapture {
    ticket: String,
    source_id: String,
    kind: &'static str,
    file: OperationPrivateFile,
    bytes: u64,
    expected_revision: u64,
}

struct LedgerArtifacts {
    ledger: Arc<PostgresXingshiMigrationStore>,
    operation_id: String,
    scope_sha256: String,
}

impl MigrationArtifactObserver for LedgerArtifacts {
    fn reserved(&self, object_id: &str, role: &str, generated_leaf: &str, maximum_bytes: u64) -> Result<(), &'static str> {
        self.ledger.record_artifact(&self.scope_sha256, &MigrationLedgerArtifact {
            operation_id: self.operation_id.clone(), artifact_id: object_id.to_owned(), role: role.to_owned(),
            entity: json!({"creation_intent": true, "generated_leaf": generated_leaf, "maximum_bytes": maximum_bytes}),
            descriptor: json!({}), status: "pending".to_owned(), bytes: 0, sha256: None,
        })
    }

    fn created(&self, object_id: &str, role: &str, entity: &Value) -> Result<(), &'static str> {
        self.ledger.bind_artifact_entity(&self.scope_sha256, &self.operation_id, object_id, role, entity)
    }

    fn cleaned(&self, object_id: &str, entity: &Value, retired: bool) -> Result<(), &'static str> {
        self.ledger.record_cleanup(&self.operation_id, object_id, entity, retired)
    }
}

impl MigrationRuntime {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root, registry: Mutex::new(MigrationOperationRegistry::default()), contexts: Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            definition_set_observations: authorization::DefinitionSetObservations::default(),
        }
    }

    pub fn register_export(&self, app: &AppHandle, click_key: &str) -> Result<Value, &'static str> {
        self.register(app,click_key,"export")
    }

    pub fn register_import(&self, app: &AppHandle, click_key: &str) -> Result<Value, &'static str> {
        self.register(app,click_key,"import")
    }

    fn register(&self, app: &AppHandle, click_key: &str, kind: &'static str) -> Result<Value, &'static str> {
        let access = crate::xingshi_formal::external_access::require_authenticated(app)?;
        self.register_with_selection(app, click_key, kind, || {
            let selected = app.dialog().file().set_title("Import Stargraph package").add_filter("Stargraph package", &["yxingshi"])
                .blocking_pick_file().ok_or("xingshi.migration.selection_cancelled")?
                .into_path().map_err(|_| "xingshi.migration.selection_invalid")?;
            access.recheck(app)?;
            Ok(selected)
        })
    }

    fn register_with_selection(&self, app: &AppHandle, click_key: &str, kind: &'static str,
        selection: impl FnOnce() -> Result<PathBuf, &'static str>) -> Result<Value, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("xingshi.migration.local_login_required")?;
        let captured = current_scope(app, &scope)?;
        let (ledger_client, source_client) = app.state::<DesktopPostgresState>()
            .connect_xingshi_migration_clients_for_scope(&scope)?;
        identity.check_interconnect_scope(&scope)?;
        let ledger = Arc::new(PostgresXingshiMigrationStore::new(ledger_client));
        if let Some(existing) = ledger.operation_for_click(
            &scope.native.personal_workspace_id, &scope.native.owner_person_id, &scope.native.native_principal_id,
            &scope.native.device_id, click_key,
        )? {
            if existing.request.get("kind").and_then(Value::as_str)!=Some(kind) { return Err("xingshi.migration.request_conflict"); }
            // Recovery is lookup-only. Never recreate authority/handles from a
            // saved request, silently rebind a device, or submit another run.
            return self.ledger_status(&ledger, &existing, false);
        }
        let now = ipc::unix_time_ms()?;
        let request = self.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .register_kind(click_key, captured, default_budget(), now, kind)?;
        let record = MigrationLedgerOperation {
            operation_id: request.operation_id.clone(), workspace_id: scope.native.personal_workspace_id.clone(),
            owner_id: scope.native.owner_person_id.clone(), principal_id: scope.native.native_principal_id.clone(),
            device_id: scope.native.device_id.clone(), click_key: click_key.to_owned(), captured_scope_sha256: request.captured_scope_sha256.clone(),
            request: serde_json::to_value(&request).map_err(|_| "xingshi.migration.request_invalid")?,
            phase: "registered".to_owned(), revision: 1, run_id: None, state: json!({"capture_gaps": CAPTURE_GAPS}),
            error_code: None, created_at_unix_ms: request.created_at_unix_ms, expires_at_unix_ms: request.expires_at_unix_ms,
            updated_at_unix_ms: request.created_at_unix_ms,
        };
        ledger.reserve(&record)?;
        let (_,memory_client)=app.state::<DesktopPostgresState>().connect_xingshi_migration_clients_for_scope(&scope)?;
        let database_workspace_id = scope.profile.workspace_database_key().to_owned();
        let context = Arc::new(OperationContext {
            scope, ledger,
            source: PostgresXingshiMigrationCapture::new(source_client, database_workspace_id)?,
            memory: PostgresXingshiFormalStore::new(memory_client),
            catalog: Mutex::new(BTreeMap::new()), draft: Mutex::new(None), busy: AtomicBool::new(false),
        });
        self.contexts.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .insert(request.operation_id.clone(), Arc::clone(&context));
        if kind=="import" {
            let result=(|| {
                self.admit_selected_import(app, &context, &request, &selection()?)?;
                Ok(())
            })();
            if let Err(error)=result { self.quarantine(&context,&request.operation_id,error); return Err(error); }
        }
        let cancellation = AtomicBool::new(false);
        let result = app.state::<DesktopBeichenState>().submit_xingshi_migration_request(&ipc::fresh_trace()?, &request, &cancellation);
        match result {
            Ok(accepted) => Ok(json!({"operation_id": request.operation_id, "accepted": accepted, "completed": false})),
            Err(error) => {
                self.quarantine(&context, &request.operation_id, error);
                Ok(json!({"operation_id": request.operation_id, "completed": false, "error_code": error, "uncertain": true}))
            }
        }
    }

    fn admit_selected_import(&self, app: &AppHandle, context: &OperationContext, request: &MigrationTaskRequest,
        selected: &std::path::Path) -> Result<(), &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&context.scope)?;
        let mut input=SelectedPackageReader::open(selected,request.budget)?;
        let mut draft=self.new_draft(context,request)?;
        let verified=open_native_import(&identity,&context.scope,&mut input,&mut draft.artifacts,request.budget,
            &mut || { self.operation(&request.operation_id)?.check_scope(&current_scope(app,&context.scope)?,ipc::unix_time_ms()?) })?;
        let mut entries=verified.entries;
        let inventory=entries.remove("inventory.json").ok_or("xingshi.migration.inventory_invalid")?;
        let inventory_sha256=hash_private(&inventory)?;
        draft.guide=entries.remove("guide.md");
        for descriptor in verified.inventory.materials {
            let file=entries.remove(&format!("materials/{}.bin",descriptor.material_id)).ok_or("xingshi.migration.material_unavailable")?;
            self.record_sealed(context,request,&file,json!({"material":descriptor,"imported":true}))?;
            draft.materials.push(PreparedMaterial { descriptor,reader:file });
        }
        let personas=draft.materials.iter().filter(|material|material.descriptor.owner=="persona_static").collect::<Vec<_>>();
        if personas.len()>1 { return Err("xingshi.migration.persona_material_conflict"); }
        let mut requirements=json!({"schema_version":1,"package_id":verified.package_id,
            "inventory_sha256":inventory_sha256,"persona_required":!personas.is_empty()});
        if let Some(persona)=personas.first() {
            requirements["persona_material_id"]=json!(persona.descriptor.material_id);
            requirements["persona_material_sha256"]=json!(persona.descriptor.sha256);
        }
        context.ledger.record_import_owner_state(&request.operation_id,&request.captured_scope_sha256,
            "import_requirements",&requirements)?;
        draft.imported=Some(ImportedDraft { package_id:verified.package_id,inventory_sha256,candidate:None,completion:None,source_count:0,pages:Vec::new() });
        *context.draft.lock().map_err(|_|"xingshi.migration.state_unavailable")?=Some(draft);
        Ok(())
    }

    fn new_draft(&self, context: &OperationContext, request: &MigrationTaskRequest) -> Result<MigrationDraft,&'static str> {
        let directory=NativeDirectory::open_trusted(&self.root).map_err(|_|"xingshi.migration.private_storage_unavailable")?
            .create_private_directory(&format!("xingshi-migration-{}",request.operation_id))
            .map_err(|_|"xingshi.migration.private_storage_unavailable")?;
        let observer=Arc::new(LedgerArtifacts { ledger:Arc::clone(&context.ledger),operation_id:request.operation_id.clone(),scope_sha256:request.captured_scope_sha256.clone() });
        Ok(MigrationDraft { artifacts:MigrationPrivateArtifacts::with_observer(directory,request.budget.archive_bytes*4+131_072,observer)?,
            materials:Vec::new(),guide:None,pending_capture:None,read_bytes:0,exported:None,imported:None })
    }


    fn context(&self, operation_id: &str) -> Result<Arc<OperationContext>, &'static str> {
        self.contexts.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .get(operation_id).cloned().ok_or("xingshi.migration.request_unregistered")
    }

    fn operation(&self, operation_id: &str) -> Result<RegisteredMigrationOperation, &'static str> {
        self.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .operations.get(operation_id).cloned().ok_or("xingshi.migration.request_unregistered")
    }

    fn check(&self, app: &AppHandle, operation_id: &str, run_id: &str, read_only: bool) -> Result<RegisteredMigrationOperation, &'static str> {
        let context = self.context(operation_id)?;
        let current = current_scope(app, &context.scope)?;
        let operation = self.operation(operation_id)?;
        operation.authorize_tool(run_id, &current, ipc::unix_time_ms()?, read_only)?;
        Ok(operation)
    }

    fn take_draft<'a>(&self, context: &'a OperationContext) -> Result<DraftGuard<'a>, &'static str> {
        if context.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err("xingshi.migration.operation_busy");
        }
        let result = context.draft.lock().map_err(|_| "xingshi.migration.state_unavailable")
            .and_then(|mut slot| slot.take().ok_or("xingshi.migration.run_unbound"));
        match result {
            Ok(draft) => Ok(DraftGuard { context, draft: Some(draft) }),
            Err(error) => { context.busy.store(false, Ordering::Release); Err(error) }
        }
    }

    fn mutate_revision(
        &self, app: &AppHandle, context: &OperationContext, operation: &RegisteredMigrationOperation, draft: &MigrationDraft,
    ) -> Result<u64, &'static str> {
        self.check(app, &operation.request.operation_id, operation.run_id.as_deref().ok_or("xingshi.migration.run_unbound")?, false)?;
        let revision = context.ledger.advance(
            &operation.request.operation_id, &operation.request.captured_scope_sha256, operation.revision,
            "drafting", operation.run_id.as_deref(), &draft_state(draft)?, ipc::unix_time_ms()?,
        )?;
        let mut registry = self.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?;
        let active = registry.operations.get_mut(&operation.request.operation_id).ok_or("xingshi.migration.state_invalid")?;
        if active.revision != operation.revision || active.phase != MigrationOperationPhase::Drafting {
            return Err("xingshi.migration.stage_changed");
        }
        active.revision = revision;
        Ok(revision)
    }

    fn record_sealed(
        &self, context: &OperationContext, request: &MigrationTaskRequest, file: &OperationPrivateFile, descriptor: Value,
    ) -> Result<(u64, String), &'static str> {
        let bytes = file.seal_read_only()?.length;
        let sha256 = hash_private(file)?;
        context.ledger.seal_artifact(&request.captured_scope_sha256, &MigrationLedgerArtifact {
            operation_id: request.operation_id.clone(), artifact_id: file.object_id().to_owned(), role: file.role().to_owned(),
            entity: file.entity_evidence()?, descriptor, status: "sealed".to_owned(), bytes, sha256: Some(sha256.clone()),
        })?;
        Ok((bytes, sha256))
    }

    fn complete_material(
        &self, app: &AppHandle, context: &OperationContext, operation: &RegisteredMigrationOperation,
        draft: &mut MigrationDraft, file: OperationPrivateFile, logical_name: String,
        media_type: &str, owner: &str, revision: String, capture: Value,
    ) -> Result<Value, &'static str> {
        let bytes = file.seal_read_only()?.length;
        let sha256 = hash_private(&file)?;
        let descriptor = MaterialDescriptor {
            material_id: file.object_id().to_owned(), logical_name, media_type: media_type.to_owned(), owner: owner.to_owned(), revision,
            captured_at_unix_ms: ipc::unix_time_ms()?, bytes, sha256,
        };
        descriptor.validate(operation.request.budget)?;
        context.ledger.seal_artifact(&operation.request.captured_scope_sha256, &MigrationLedgerArtifact {
            operation_id: operation.request.operation_id.clone(), artifact_id: file.object_id().to_owned(), role: "material".to_owned(),
            entity: file.entity_evidence()?, descriptor: json!({"material": descriptor, "capture": capture}),
            status: "sealed".to_owned(), bytes, sha256: Some(descriptor.sha256.clone()),
        })?;
        draft.materials.push(PreparedMaterial { descriptor: descriptor.clone(), reader: file });
        let revision = self.mutate_revision(app, context, operation, draft)?;
        Ok(json!({"material": descriptor, "revision": revision, "cross_store_atomic": false}))
    }

    fn source_catalog(&self, app: &AppHandle, operation: &RegisteredMigrationOperation, context: &OperationContext) -> Result<Value, &'static str> {
        if operation.request.kind=="import" {
            let draft=context.draft.lock().map_err(|_|"xingshi.migration.state_unavailable")?;
            let draft=draft.as_ref().ok_or("xingshi.migration.run_unbound")?;
            let imported=draft.imported.as_ref().ok_or("xingshi.migration.state_invalid")?;
            return Ok(json!({"package_id":imported.package_id,"materials":draft.materials.iter().map(|material|&material.descriptor).collect::<Vec<_>>(),
                "guide_material_id":draft.guide.as_ref().map(OperationPrivateFile::object_id),"revision":operation.revision,"data_not_authority":true}));
        }
        let sources = context.source.catalog()?;
        self.check(app, &operation.request.operation_id, operation.run_id.as_deref().ok_or("xingshi.migration.run_unbound")?, true)?;
        let mut projection = sources.iter().map(|source| json!({
            "source_id": source.source_id, "kind": "postgresql_relation", "owner": "yichen.xingshi.formal",
            "schema_name": source.schema_name, "relation_name": source.relation_name,
            "schema_sha256": source.schema_sha256, "capture_policy": source.capture_policy, "row_scope": source.row_scope,
            "projected_columns": source.projected_columns,
        })).collect::<Vec<_>>();
        *context.catalog.lock().map_err(|_| "xingshi.migration.state_unavailable")? = sources.into_iter()
            .map(|source| (source.source_id.clone(), source)).collect();
        for kind in ["design_workspace", "persona_static", "notebook_sqlite", "m01_journal_sqlite"] {
            projection.push(json!({"source_id": fixed_source_id(kind), "kind": kind, "capture_policy": "owned_snapshot"}));
        }
        Ok(json!({"sources": projection, "revision": operation.revision, "capture_gaps": CAPTURE_GAPS, "cross_store_atomic": false}))
    }

    fn capture_source(
        &self, app: &AppHandle, operation: &RegisteredMigrationOperation, context: &OperationContext,
        draft: &mut MigrationDraft, source_id: &str,
    ) -> Result<Value, &'static str> {
        ensure_material_capacity(draft, operation.request.budget)?;
        if draft.pending_capture.is_some() { return Err("xingshi.migration.capture_in_progress"); }
        for kind in ["design_workspace", "persona_static"] {
            if source_id == fixed_source_id(kind) {
                let file = draft.artifacts.create(operation.request.budget.material_bytes.min(4_194_304))?;
                let ticket = random_id()?;
                draft.pending_capture = Some(PendingCapture {
                    ticket: ticket.clone(), source_id: source_id.to_owned(), kind, file, bytes: 0, expected_revision: operation.revision,
                });
                return Ok(json!({"sidecar_capture": true, "source_kind": kind, "capture_ticket": ticket}));
            }
        }
        let library_kind = ["notebook_sqlite", "m01_journal_sqlite"].into_iter().find(|kind| source_id == fixed_source_id(kind));
        if let Some(kind) = library_kind {
            let ticket = random_id()?;
            let mut receipt = None;
            let maximum = operation.request.budget.material_bytes.min(remaining_material_bytes(draft, operation.request.budget)?);
            let file = draft.artifacts.capture_library(maximum, |path| {
                let proof = json!({
                    "operation_id": operation.request.operation_id, "event_id": format!("evt_{}", operation.request.request_id),
                    "run_id": operation.run_id, "captured_scope_sha256": operation.request.captured_scope_sha256, "ticket": ticket,
                });
                let payload = json!({
                    "operation_id": operation.request.operation_id, "event_id": format!("evt_{}", operation.request.request_id),
                    "run_id": operation.run_id, "captured_scope_sha256": operation.request.captured_scope_sha256,
                    "ticket": ticket, "source_kind": kind, "destination": path.to_str().ok_or("xingshi.migration.private_storage_invalid")?,
                    "maximum_bytes": maximum, "deadline_seconds": 170,
                });
                let beichen = app.state::<DesktopBeichenState>();
                let captured_app = app.clone();
                let captured_operation = operation.request.operation_id.clone();
                let captured_run = operation.run_id.clone().ok_or("xingshi.migration.run_unbound")?;
                receipt = Some(beichen.capture_xingshi_migration_library(&context.scope.native.owner_person_id,
                    &ipc::fresh_trace()?, payload, proof, Arc::new(move || {
                        captured_app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>().runtime
                            .check(&captured_app, &captured_operation, &captured_run, false).map(|_| ())
                    }))?);
                Ok(())
            })?;
            let capture = receipt.ok_or("xingshi.migration.source_invalid")?;
            let revision = hex::encode(Sha256::digest(serde_json::to_vec(&capture).map_err(|_| "xingshi.migration.source_invalid")?));
            return self.complete_material(app, context, operation, draft, file, format!("{kind}-live.sqlite"),
                "application/vnd.sqlite3", if kind == "notebook_sqlite" { "notebook_v3" } else { "m01_experience_journal" }, revision, capture);
        }
        let expected = context.catalog.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .get(source_id).cloned().ok_or("xingshi.migration.source_unregistered")?;
        let maximum = operation.request.budget.material_bytes.min(remaining_material_bytes(draft, operation.request.budget)?);
        let mut file = draft.artifacts.create(maximum)?;
        let capture = context.source.capture(&expected, &mut file,
            MigrationCaptureBudget { maximum_bytes: maximum, deadline: Duration::from_secs(170) }, ipc::unix_time_ms()?,
            &mut || self.check(app, &operation.request.operation_id, operation.run_id.as_deref().ok_or("xingshi.migration.run_unbound")?, false).map(|_| ()))?;
        let revision = hex::encode(Sha256::digest(serde_json::to_vec(&capture).map_err(|_| "xingshi.migration.source_invalid")?));
        self.complete_material(app, context, operation, draft, file, format!("postgres-relation-{source_id}.csv"),
            "text/csv", "yichen.xingshi.formal", revision, serde_json::to_value(capture).map_err(|_| "xingshi.migration.source_invalid")?)
    }

    fn seal(&self, app: &AppHandle, operation: &RegisteredMigrationOperation, context: &OperationContext, draft: &mut MigrationDraft) -> Result<Value, &'static str> {
        if draft.pending_capture.is_some() { return Err("xingshi.migration.capture_in_progress"); }
        let guide_file = draft.guide.as_ref().ok_or("xingshi.migration.guide_required")?;
        let mut guide = zeroize::Zeroizing::new(Vec::new());
        guide_file.clone().rewind().map_err(|_| "xingshi.migration.io_failed")?;
        guide_file.clone().take(operation.request.budget.guide_bytes as u64 + 1).read_to_end(&mut guide)
            .map_err(|_| "xingshi.migration.io_failed")?;
        let descriptors = draft.materials.iter().map(|material| material.descriptor.clone()).collect::<Vec<_>>();
        let inventory = inventory_sha256(&descriptors, &guide, operation.request.budget)?;
        let mut state = draft_state(draft)?;
        state["inventory_sha256"] = Value::String(inventory.clone());
        let revision = context.ledger.advance(&operation.request.operation_id, &operation.request.captured_scope_sha256,
            operation.revision, "sealing", operation.run_id.as_deref(), &state, ipc::unix_time_ms()?)?;
        self.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?.operations
            .get_mut(&operation.request.operation_id).ok_or("xingshi.migration.state_invalid")?
            .freeze_draft(operation.revision, operation.run_id.as_deref().ok_or("xingshi.migration.run_unbound")?,
                &current_scope(app, &context.scope)?, ipc::unix_time_ms()?)?;
        for material in &mut draft.materials { material.reader.rewind().map_err(|_| "xingshi.migration.io_failed")?; }
        let mut check = || {
            let current = self.check(app, &operation.request.operation_id, operation.run_id.as_deref().ok_or("xingshi.migration.run_unbound")?, true)?;
            if current.phase != MigrationOperationPhase::Sealing || current.revision != revision {
                return Err("xingshi.migration.stage_changed");
            }
            Ok(())
        };
        let sealed = seal_native_export(&app.state::<DesktopIdentityState>(), &context.scope, &mut draft.artifacts,
            &mut draft.materials, &guide, operation.request.budget, &mut check)?;
        let (_, encrypted_sha256) = self.record_sealed(context, &operation.request, &sealed.encrypted,
            json!({"package_id": sealed.package_id, "inventory_sha256": inventory}))?;
        check()?;
        draft.exported = Some(sealed.encrypted.clone());
        let receipt = MigrationExportReceipt {
            schema_version: 1, operation_id: operation.request.operation_id.clone(), package_id: sealed.package_id,
            artifact_id: sealed.encrypted.object_id().to_owned(), captured_scope_sha256: operation.request.captured_scope_sha256.clone(),
            inventory_sha256: inventory, encrypted_sha256, archive_bytes: sealed.archive_bytes, encrypted_bytes: sealed.encrypted_bytes,
            created_at_unix_ms: ipc::unix_time_ms()?,
        };
        if let Err(error) = context.ledger.publish_export(revision, &receipt) {
            if context.ledger.export_receipt(&operation.request.operation_id)?.as_ref() != Some(&receipt) { return Err(error); }
        }
        check()?;
        let mut registry = self.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?;
        let active = registry.operations.get_mut(&operation.request.operation_id).ok_or("xingshi.migration.state_invalid")?;
        active.phase = MigrationOperationPhase::Exported;
        active.revision = revision + 1;
        Ok(json!({"receipt": receipt, "completed": true, "capture_gaps": CAPTURE_GAPS, "source_unchanged": true}))
    }

    fn quarantine(&self, context: &OperationContext, operation_id: &str, error: &'static str) {
        let durable_error = if error.starts_with("xingshi.migration.") { error } else { "xingshi.migration.scope_changed" };
        if let Ok(Some(operation)) = context.ledger.operation(operation_id, &context.scope.native.personal_workspace_id,
            &context.scope.native.owner_person_id, &context.scope.native.native_principal_id, &context.scope.native.device_id)
            && matches!(operation.phase.as_str(), "registered" | "drafting" | "sealing")
        {
            let _ = context.ledger.mark_uncertain(operation_id, &operation.captured_scope_sha256,
                operation.revision, durable_error, ipc::unix_time_ms().unwrap_or(operation.created_at_unix_ms));
        }
        if let Ok(mut registry) = self.registry.lock()
            && let Some(operation) = registry.operations.get_mut(operation_id)
            && matches!(operation.phase, MigrationOperationPhase::Registered | MigrationOperationPhase::Drafting | MigrationOperationPhase::Sealing)
        {
            operation.phase = MigrationOperationPhase::Uncertain;
            operation.error_code = Some(error);
        }
    }

    fn ledger_status(&self, ledger: &PostgresXingshiMigrationStore, operation: &MigrationLedgerOperation, file_available: bool) -> Result<Value, &'static str> {
        let receipt = ledger.export_receipt(&operation.operation_id)?;
        Ok(json!({"operation_id": operation.operation_id, "kind":operation.request.get("kind"),"phase": operation.phase, "revision": operation.revision,
            "run_id": operation.run_id, "error_code": operation.error_code, "state": operation.state,
            "artifacts": ledger.artifacts(&operation.operation_id)?, "receipt": receipt,
            "completed": operation.phase == "exported" && receipt.is_some(), "file_available": file_available,
            "source_unchanged": true, "cross_store_atomic": false}))
    }

    fn import_status(mut status: Value, memory: &PostgresXingshiFormalStore, database_workspace: &str,
        personal_workspace: &str, operation: &str)->Result<Value,&'static str> {
        if status["kind"]!="import" { return Ok(status); }
        status["completed"]=json!(false);
        let imported=status["state"]["imported"].clone();
        if let Some(imported)=imported.as_object() {
            status["candidate"]=imported.get("candidate").cloned().unwrap_or(Value::Null);
            status["source_count"]=imported.get("source_count").cloned().unwrap_or(Value::Null);
        }
        status["phase"]=serde_json::to_value(operation_state::phase("import",
            status["phase"].as_str().ok_or("xingshi.migration.state_invalid")?, &status["state"])?)
            .map_err(|_|"xingshi.migration.state_invalid")?;
        if let Some(owner)=memory.migration_memory_status(database_workspace,operation).map_err(memory_error)?
            .or(memory.migration_memory_status(personal_workspace,operation).map_err(memory_error)?) {
            status["candidate"]=owner["candidate_json"].clone();
            status["source_count"]=owner["expected_source_count"].clone();
            status["phase"]=json!(match owner["status"].as_str() {
                Some("active")=>"completed",Some("handover_pending"|"journal_committed")=>"pending_continuation",_=>"awaiting_confirmation" });
            let generation=memory.migration_memory_target_version(database_workspace).map_err(memory_error)?.generation;
            status["completed"]=json!(owner["status"]=="active" && owner["activation_receipt_json"].is_object()
                && owner["activation_receipt_json"]["generation"].as_u64()==Some(generation));
            status["receipt"]=owner["activation_receipt_json"].clone();
        }
        if status["candidate"].is_object() {
            let candidate:MigrationMemoryCandidate=serde_json::from_value(status["candidate"].clone()).map_err(|_|"xingshi.migration.candidate_required")?;
            status["candidate_sha256"]=json!(candidate.sha256()?);
            if candidate.database_workspace_id.as_deref()!=Some(database_workspace) || candidate.workspace_id!=personal_workspace {
                status["completed"]=json!(false); status["phase"]=json!("quarantined");
                status["error_code"]=json!("xingshi.migration.legacy_scope_requires_review");
                let receipt=status["receipt"].take(); let candidate=status["candidate"].take();
                status["technical_receipt"]=receipt; status["legacy_candidate"]=candidate;
            } else if status["phase"]=="completed" && status["completed"]!=true {
                status["phase"]=json!("quarantined"); status["error_code"]=json!("xingshi.migration.target_changed");
            }
        }
        Ok(status)
    }

    pub fn status_for_local_ui(&self, app: &AppHandle, operation_id: &str) -> Result<Value, &'static str> {
        let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?.ok_or("xingshi.migration.local_login_required")?;
        if let Ok(context) = self.context(operation_id) {
            let operation = context.ledger.operation(operation_id, &scope.native.personal_workspace_id,
                &scope.native.owner_person_id, &scope.native.native_principal_id, &scope.native.device_id)?
                .ok_or("xingshi.migration.request_unregistered")?;
            let available = app.state::<DesktopIdentityState>().check_interconnect_scope(&context.scope).is_ok()
                && context.draft.lock().map_err(|_| "xingshi.migration.state_unavailable")?
                .as_ref().and_then(|draft| draft.exported.as_ref()).is_some_and(|file| file.snapshot().is_ok());
            app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
            let status=Self::import_status(self.ledger_status(&context.ledger, &operation, available)?,&context.memory,
                scope.profile.workspace_database_key(),&scope.native.personal_workspace_id,operation_id)?;
            return Self::project_import_required_owners(app,&scope,&context.ledger,&operation,status);
        }
        let (client, memory_client) = app.state::<DesktopPostgresState>().connect_xingshi_migration_clients_for_scope(&scope)?;
        let ledger = PostgresXingshiMigrationStore::new(client);
        let operation = ledger.operation(operation_id, &scope.native.personal_workspace_id,
            &scope.native.owner_person_id, &scope.native.native_principal_id, &scope.native.device_id)?
            .ok_or("xingshi.migration.request_unregistered")?;
        app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
        let status=Self::import_status(self.ledger_status(&ledger, &operation, false)?,&PostgresXingshiFormalStore::new(memory_client),
            scope.profile.workspace_database_key(),&scope.native.personal_workspace_id,operation_id)?;
        let status=Self::project_cold_import_continuation(app,&scope,&operation,status)?;
        Self::project_import_required_owners(app,&scope,&ledger,&operation,status)
    }

    pub fn save_export(&self, app: &AppHandle, operation_id: &str)->Result<Value,&'static str> {
        let access=crate::xingshi_formal::external_access::require_authenticated(app)?;
        let context=self.context(operation_id)?;
        let operation=self.operation(operation_id)?;
        operation.check_scope(&current_scope(app,&context.scope)?,ipc::unix_time_ms()?)?;
        let guard=self.take_draft(&context)?;
        let draft=guard.draft.as_ref().ok_or("xingshi.migration.state_invalid")?;
        let file=draft.exported.as_ref().ok_or("xingshi.migration.package_not_ready")?;
        let receipt=context.ledger.export_receipt(operation_id)?.ok_or("xingshi.migration.package_not_ready")?;
        if file.object_id()!=receipt.artifact_id || hash_private(file)?!=receipt.encrypted_sha256 { return Err("xingshi.migration.artifact_changed"); }
        let Some(selected)=app.dialog().file().set_title("Save Stargraph package").set_file_name(format!("stargraph-{}.yxingshi",&receipt.package_id[..12]))
            .add_filter("Stargraph package",&["yxingshi"]).blocking_save_file() else { return Ok(json!({"saved":false,"cancelled":true})); };
        let selected=selected.into_path().map_err(|_|"xingshi.migration.selection_invalid")?;
        operation.check_scope(&current_scope(app,&context.scope)?,ipc::unix_time_ms()?)?;
        access.recheck(app)?;
        let parent=NativeDirectory::open_trusted(selected.parent().ok_or("xingshi.migration.selection_invalid")?).map_err(|_|"xingshi.migration.selection_unavailable")?;
        let name=selected.file_name().and_then(|name|name.to_str()).ok_or("xingshi.migration.selection_invalid")?;
        // A chosen existing file is not a replace grant. Never overwrite it.
        let mut destination=parent.create_file(name).map_err(|_|"xingshi.migration.save_target_exists_or_unavailable")?;
        let mut reader=file.clone(); reader.rewind().map_err(|_|"xingshi.migration.io_failed")?;
        let mut buffer=zeroize::Zeroizing::new([0u8;65_536]); let mut offset=0;
        while offset<receipt.encrypted_bytes {
            operation.check_scope(&current_scope(app,&context.scope)?,ipc::unix_time_ms()?)?;
            let count=(receipt.encrypted_bytes-offset).min(65_536) as usize;
            reader.read_exact(&mut buffer[..count]).map_err(|_|"xingshi.migration.save_incomplete")?;
            destination.write_range(offset,&buffer[..count]).map_err(|_|"xingshi.migration.save_incomplete")?;
            offset+=count as u64;
        }
        destination.sync().map_err(|_|"xingshi.migration.save_incomplete")?;
        let snapshot=destination.snapshot().map_err(|_|"xingshi.migration.save_incomplete")?;
        let mut digest=Sha256::new(); let mut offset=0;
        while offset<snapshot.length {
            let bytes=destination.read_range(snapshot,offset,(snapshot.length-offset).min(65_536) as u32).map_err(|_|"xingshi.migration.save_incomplete")?;
            digest.update(&bytes);offset+=bytes.len() as u64;
        }
        if snapshot.length!=receipt.encrypted_bytes || hex::encode(digest.finalize())!=receipt.encrypted_sha256 { return Err("xingshi.migration.save_incomplete"); }
        operation.check_scope(&current_scope(app,&context.scope)?,ipc::unix_time_ms()?)?;
        Ok(json!({"saved":true,"display_name":name,"bytes":snapshot.length,"receipt":receipt}))
    }
}

pub(crate) struct DesktopMigrationGateway { pub app: AppHandle }

fn original_receipt_proves_no_completion(value: &Value)->bool {
    value.get("receipt").is_some_and(|receipt| receipt.is_null()
        || receipt.as_object().is_some_and(|receipt| receipt.get("completion_receipt").is_some_and(Value::is_null)))
}

impl XingshiMigrationHostGateway for DesktopMigrationGateway {
    fn resolve_request_scope(&self, event_id: &str, source_adapter: &str, source_instance_id: &str, actor_external_id: &str, session_id: &str) -> Result<MigrationHostScope, &'static str> {
        let state = self.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
        let operation_id = state.runtime.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .by_event_mut(event_id)?.request.operation_id.clone();
        let context = state.runtime.context(&operation_id)?;
        let current = current_scope(&self.app, &context.scope)?;
        let operation = state.runtime.operation(&operation_id)?;
        operation.validate_ingress(event_id, source_adapter, source_instance_id, actor_external_id, session_id, &current, ipc::unix_time_ms()?)?;
        Ok(operation.host_scope().clone())
    }

    fn bind_task(&self, authority: &NativeMigrationAuthority) -> Result<(), &'static str> {
        let state = self.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
        let mut operation = state.runtime.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .by_event_mut(authority.event_id())?.clone();
        if operation.host_scope() != authority.scope()? { return Err("xingshi.migration.scope_changed"); }
        let context = state.runtime.context(&operation.request.operation_id)?;
        let current = current_scope(&self.app, &context.scope)?;
        let previous = operation.revision;
        operation.bind_run(authority.run_id(), &current, ipc::unix_time_ms()?)?;
        if previous == operation.revision { return Ok(()); }
        let next = context.ledger.advance(&operation.request.operation_id, &operation.request.captured_scope_sha256,
            previous, "drafting", Some(authority.run_id()), &json!({"capture_gaps": CAPTURE_GAPS}), ipc::unix_time_ms()?)?;
        if next != operation.revision { return Err("xingshi.migration.stage_changed"); }
        if context.draft.lock().map_err(|_|"xingshi.migration.state_unavailable")?.is_none() {
            let draft=state.runtime.new_draft(&context,&operation.request)?;
            *context.draft.lock().map_err(|_|"xingshi.migration.state_unavailable")?=Some(draft);
        }
        current_scope(&self.app, &context.scope)?;
        state.runtime.registry.lock().map_err(|_| "xingshi.migration.state_unavailable")?
            .operations.insert(operation.request.operation_id.clone(), operation);
        Ok(())
    }

    fn dispatch(&self, authority: &NativeMigrationAuthority, method: &str, payload: Value) -> Result<Value, &'static str> {
        let state = self.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
        let runtime = &state.runtime;
        let object = payload.as_object().ok_or("xingshi.migration.request_invalid")?;
        let operation_id = text(object, "operation_id", 64)?;
        let operation = runtime.operation(operation_id)?;
        if authority.event_id() != format!("evt_{}", operation.request.request_id) || authority.scope()? != operation.host_scope() {
            return Err("xingshi.migration.run_unbound");
        }
        let context = runtime.context(operation_id)?;
        if method == "xingshi.migration.status" {
            operation.check_scope(&current_scope(&self.app, &context.scope)?, ipc::unix_time_ms()?)?;
            if operation.run_id.as_deref() != Some(authority.run_id()) { return Err("xingshi.migration.run_unbound"); }
            return runtime.status_for_local_ui(&self.app, operation_id);
        }
        let read_only = matches!(method, "xingshi.migration.source_catalog" | "xingshi.migration.read_material");
        if method == "xingshi.migration.authorize" {
            let requested = match authorization::parse(object)? {
                authorization::AuthorizationRequest::Scalar(requested) => requested,
                authorization::AuthorizationRequest::DefinitionSet(requested) => {
                    #[cfg(test)]
                    runtime.definition_set_observations.request();
                    #[cfg(test)]
                    runtime.definition_set_observations.operation_read();
                    // The original owner releases its connection lock on return;
                    // neither that lock nor a snapshot lives into tool execution.
                    let persisted = context.ledger.operation(operation_id, &context.scope.native.personal_workspace_id,
                        &context.scope.native.owner_person_id, &context.scope.native.native_principal_id, &context.scope.native.device_id)?
                        .ok_or("xingshi.migration.request_unregistered")?;
                    let current = current_scope(&self.app, &context.scope)?;
                    let now_ms = ipc::unix_time_ms()?;
                    operation.check_scope(&current, now_ms)?;
                    let allowed = authorization::qualify_snapshot(&requested, &persisted, &operation, authority.run_id(), now_ms)?;
                    return Ok(json!({"allowed_operations":allowed}));
                }
            };
            if !authorization::kind_allows_operation(operation.request.kind, requested) { return Err("xingshi.migration.operation_unknown"); }
            if requested != "xingshi.migration.status" {
                runtime.check(&self.app, operation_id, authority.run_id(), matches!(requested, "xingshi.migration.source_catalog" | "xingshi.migration.read_material"))?;
            } else {
                operation.check_scope(&current_scope(&self.app, &context.scope)?, ipc::unix_time_ms()?)?;
                if operation.run_id.as_deref() != Some(authority.run_id()) { return Err("xingshi.migration.run_unbound"); }
            }
            return Ok(json!({"allowed": true}));
        }
        let operation = runtime.check(&self.app, operation_id, authority.run_id(), read_only)?;
        if !authorization::kind_allows_operation(operation.request.kind, method) { return Err("xingshi.migration.operation_unknown"); }
        if method == "xingshi.migration.source_catalog" {
            exact_fields(object, &["operation_id"])?;
            return runtime.source_catalog(&self.app, &operation, &context);
        }
        let mut guard = runtime.take_draft(&context)?;
        let draft = guard.draft.as_mut().ok_or("xingshi.migration.state_invalid")?;
        let result = (|| {
            if matches!(method, "xingshi.migration.capture_source" | "xingshi.migration.write_material" | "xingshi.migration.write_guide" | "xingshi.migration.seal_export") {
                if number(object, "expected_revision")? != operation.revision { return Err("xingshi.migration.inventory_changed"); }
                if draft.pending_capture.is_some() { return Err("xingshi.migration.capture_in_progress"); }
            }
            match method {
                "xingshi.migration.capture_source" => {
                    exact_fields(object, &["operation_id", "source_id", "expected_revision"])?;
                    runtime.capture_source(&self.app, &operation, &context, draft, text(object, "source_id", 64)?)
                }
                "xingshi.migration.prepare_memory" => {
                    exact_fields(object,&["operation_id","material_id","expected_revision"])?;
                    if number(object,"expected_revision")?!=operation.revision { return Err("xingshi.migration.inventory_changed"); }
                    runtime.prepare_memory(&self.app,&context,&operation,draft,text(object,"material_id",64)?)
                }
                "xingshi.migration.capture_chunk" => {
                    exact_fields(object, &["operation_id", "capture_ticket", "offset", "content_hex"])?;
                    let pending = draft.pending_capture.as_mut().ok_or("xingshi.migration.capture_unbound")?;
                    if text(object, "capture_ticket", 64)? != pending.ticket || number(object, "offset")? != pending.bytes
                        || operation.revision != pending.expected_revision { return Err("xingshi.migration.capture_changed"); }
                    let raw = zeroize::Zeroizing::new(hex::decode(text(object, "content_hex", 131_072)?).map_err(|_| "xingshi.migration.source_invalid")?);
                    if raw.is_empty() || pending.bytes + raw.len() as u64 > operation.request.budget.material_bytes.min(4_194_304) {
                        return Err("xingshi.migration.capture_budget_exceeded");
                    }
                    pending.file.write_all(&raw).map_err(|_| "xingshi.migration.io_failed")?;
                    pending.bytes += raw.len() as u64;
                    Ok(json!({"offset": pending.bytes}))
                }
                "xingshi.migration.capture_commit" => {
                    exact_fields(object, &["operation_id", "capture_ticket", "source_revision", "bytes"])?;
                    let pending = draft.pending_capture.as_ref().ok_or("xingshi.migration.capture_unbound")?;
                    if text(object, "capture_ticket", 64)? != pending.ticket || number(object, "bytes")? != pending.bytes
                        || operation.revision != pending.expected_revision { return Err("xingshi.migration.capture_changed"); }
                    let source_revision = text(object, "source_revision", 160)?.to_owned();
                    let pending = draft.pending_capture.take().ok_or("xingshi.migration.capture_unbound")?;
                    runtime.complete_material(&self.app, &context, &operation, draft, pending.file,
                        format!("{}.json", pending.kind), "application/json", pending.kind, source_revision,
                        json!({"source_id": pending.source_id, "source_kind": pending.kind, "cross_store_atomic": false}))
                }
                "xingshi.migration.capture_abort" => {
                    exact_fields(object, &["operation_id", "capture_ticket"])?;
                    let pending = draft.pending_capture.as_ref().ok_or("xingshi.migration.capture_unbound")?;
                    if text(object, "capture_ticket", 64)? != pending.ticket { return Err("xingshi.migration.capture_changed"); }
                    Err("xingshi.migration.capture_failed")
                }
                "xingshi.migration.write_material" => {
                    exact_fields(object, &["operation_id", "logical_name", "media_type", "revision", "content", "expected_revision"])?;
                    ensure_material_capacity(draft, operation.request.budget)?;
                    let content = text(object, "content", 65_536)?;
                    if content.len() as u64 > remaining_material_bytes(draft, operation.request.budget)? { return Err("xingshi.migration.capture_budget_exceeded"); }
                    let mut file = draft.artifacts.create(content.len() as u64)?;
                    file.write_all(content.as_bytes()).map_err(|_| "xingshi.migration.io_failed")?;
                    runtime.complete_material(&self.app, &context, &operation, draft, file,
                        text(object, "logical_name", 160)?.to_owned(), text(object, "media_type", 128)?, "model_prepared",
                        text(object, "revision", 160)?.to_owned(), json!({"trusted_original_source": false}))
                }
                "xingshi.migration.write_guide" => {
                    exact_fields(object, &["operation_id", "text", "expected_revision"])?;
                    let text = text(object, "text", operation.request.budget.guide_bytes)?;
                    let mut file = draft.artifacts.create_with_role("guide", text.len() as u64)?;
                    file.write_all(text.as_bytes()).map_err(|_| "xingshi.migration.io_failed")?;
                    runtime.record_sealed(&context, &operation.request, &file, json!({"logical_name": "guide.md", "data_not_authority": true}))?;
                    if let Some(previous) = draft.guide.replace(file) { previous.remove_owned()?; }
                    let revision = runtime.mutate_revision(&self.app, &context, &operation, draft)?;
                    Ok(json!({"revision": revision}))
                }
                "xingshi.migration.read_material" => {
                    exact_fields(object, &["operation_id", "material_id", "offset", "maximum_bytes"])?;
                    let id = text(object, "material_id", 64)?;
                    let offset = number(object, "offset")?;
                    let maximum = number(object, "maximum_bytes")?;
                    if maximum == 0 || maximum > 65_536 || draft.read_bytes + maximum > operation.request.budget.archive_bytes {
                        return Err("xingshi.migration.read_budget_exceeded");
                    }
                    let material = draft.materials.iter().find(|material| material.descriptor.material_id == id);
                    let (mut file,total,media_type,sha256)=if let Some(material)=material {
                        (material.reader.clone(),material.descriptor.bytes,material.descriptor.media_type.clone(),material.descriptor.sha256.clone())
                    } else if let Some(guide)=draft.guide.as_ref().filter(|guide|guide.object_id()==id) {
                        (guide.clone(),guide.snapshot()?.length,"text/markdown".to_owned(),hash_private(guide)?)
                    } else { return Err("xingshi.migration.material_unavailable"); };
                    if offset > total { return Err("xingshi.migration.material_range_invalid"); }
                    file.snapshot()?;
                    file.seek(SeekFrom::Start(offset)).map_err(|_| "xingshi.migration.io_failed")?;
                    let count = maximum.min(total - offset) as usize;
                    let mut raw = zeroize::Zeroizing::new(vec![0u8; count]);
                    file.read_exact(&mut raw).map_err(|_| "xingshi.migration.io_failed")?;
                    runtime.check(&self.app, operation_id, authority.run_id(), true)?;
                    draft.read_bytes += count as u64;
                    Ok(json!({"material_id": id, "offset": offset, "bytes": count, "content_hex": hex::encode(&raw[..]),
                        "media_type": media_type, "sha256": sha256,
                        "eof": offset + count as u64 == total, "data_not_authority": true}))
                }
                "xingshi.migration.seal_export" => {
                    exact_fields(object, &["operation_id", "expected_revision"])?;
                    runtime.seal(&self.app, &operation, &context, draft)
                }
                _ => Err("xingshi.migration.operation_unknown"),
            }
        })();
        if let Err(error) = result
            && !matches!(error, "xingshi.migration.inventory_changed" | "xingshi.migration.capture_in_progress"
                | "xingshi.migration.request_invalid" | "xingshi.migration.material_range_invalid"
                | "xingshi.migration.material_unavailable" | "xingshi.migration.read_budget_exceeded"
                | "xingshi.migration.source_unregistered" | "xingshi.migration.operation_unknown")
            && error!="xingshi.migration.target_adapter_required"
        { runtime.quarantine(&context, operation_id, error); }
        result
    }
}

struct DraftGuard<'a> { context: &'a OperationContext, draft: Option<MigrationDraft> }
impl Drop for DraftGuard<'_> {
    fn drop(&mut self) {
        // Ownership must survive all ordinary Result failures. A poisoned state
        // still retains the exact native objects instead of dropping them.
        *self.context.draft.lock().unwrap_or_else(|error| error.into_inner()) = self.draft.take();
        self.context.busy.store(false, Ordering::Release);
    }
}

fn current_scope(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Result<MigrationCapturedScope, &'static str> {
    app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
    MigrationCapturedScope::capture(scope, app.state::<DesktopBeichenState>().migration_runtime_binding(&scope.native.owner_person_id)?)
}
fn default_budget() -> PackageBudget {
    PackageBudget { archive_bytes: 268_435_456, material_bytes: 67_108_864, materials: 512, inventory_bytes: 1_048_576, guide_bytes: 1_048_576 }
}
fn fixed_source_id(kind: &str) -> String { hex::encode(Sha256::digest(format!("yichen.xingshi.migration.source.v1\0{kind}"))) }
fn random_id() -> Result<String, &'static str> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| "xingshi.migration.entropy_unavailable")?;
    Ok(hex::encode(raw))
}
fn hash_private(file: &OperationPrivateFile) -> Result<String, &'static str> {
    let expected = file.snapshot()?;
    let mut reader = file.clone();
    reader.rewind().map_err(|_| "xingshi.migration.io_failed")?;
    let mut digest = Sha256::new();
    let mut buffer = zeroize::Zeroizing::new([0u8; 65_536]);
    let mut total = 0u64;
    loop {
        let count = reader.read(&mut buffer[..]).map_err(|_| "xingshi.migration.io_failed")?;
        if count == 0 { break; }
        total += count as u64;
        digest.update(&buffer[..count]);
    }
    if total != expected.length || file.snapshot()? != expected { return Err("xingshi.migration.artifact_changed"); }
    reader.rewind().map_err(|_| "xingshi.migration.io_failed")?;
    Ok(hex::encode(digest.finalize()))
}
fn ensure_material_capacity(draft: &MigrationDraft, budget: PackageBudget) -> Result<(), &'static str> {
    if draft.materials.len() >= budget.materials { return Err("xingshi.migration.material_limit_exceeded"); }
    Ok(())
}
fn remaining_material_bytes(draft: &MigrationDraft, budget: PackageBudget) -> Result<u64, &'static str> {
    let total = draft.materials.iter().try_fold(0u64, |sum, material| sum.checked_add(material.descriptor.bytes)
        .ok_or("xingshi.migration.capture_budget_exceeded"))?;
    budget.archive_bytes.checked_sub(total).filter(|remaining| *remaining != 0).ok_or("xingshi.migration.capture_budget_exceeded")
}
fn draft_state(draft: &MigrationDraft) -> Result<Value, &'static str> {
    Ok(json!({"material_count": draft.materials.len(), "material_bytes": draft.materials.iter().map(|material| material.descriptor.bytes).sum::<u64>(),
        "guide_artifact_id": draft.guide.as_ref().map(OperationPrivateFile::object_id), "capture_gaps": CAPTURE_GAPS,
        "imported":draft.imported.as_ref().map(|imported|json!({"package_id":imported.package_id,"inventory_sha256":imported.inventory_sha256,
            "candidate":imported.candidate,"source_count":imported.source_count,"pages":imported.pages}))}))
}

fn memory_error(error: yichen_xingshi_runtime::XingshiFormalError)->&'static str { error.diagnostic_code() }
fn m01_entry(item: &Value)->Result<FormalMemoryM01PageEntry,&'static str> {
    crate::xingshi_formal::formal_memory_m01_entry_from_experience_item(item.clone())
}
fn text<'a>(object: &'a serde_json::Map<String, Value>, key: &str, maximum: usize) -> Result<&'a str, &'static str> {
    object.get(key).and_then(Value::as_str).filter(|value| !value.is_empty() && value.len() <= maximum)
        .ok_or("xingshi.migration.request_invalid")
}
fn number(object: &serde_json::Map<String, Value>, key: &str) -> Result<u64, &'static str> {
    object.get(key).and_then(Value::as_u64).ok_or("xingshi.migration.request_invalid")
}
fn exact_fields(object: &serde_json::Map<String, Value>, fields: &[&str]) -> Result<(), &'static str> {
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) { return Err("xingshi.migration.request_invalid"); }
    Ok(())
}
