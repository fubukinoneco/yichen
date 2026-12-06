//! Authenticated, read-only historical material. Opening a package never starts
//! a formal run, connects PostgreSQL, migrates a store, or selects a generation.
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_file_native::{NativeDirectory, ObjectIdentity};
use yichen_xingshi_runtime::{
    AuthenticatedFormalMemoryMaterial, FORMAL_MEMORY_REPAIR_RELATIONS,
    FormalMemoryRepairMaterialProvenance, VerifiedFormalMemoryRepairSource,
};
use zeroize::Zeroizing;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::ipc;
use crate::xingshi_migration::controller::SelectedPackageReader;
use crate::xingshi_migration_broker::{
    MigrationArtifactObserver, MigrationPrivateArtifacts, OperationPrivateFile, open_native_import,
};
use crate::xingshi_migration_package::{MaterialDescriptor, PackageBudget, PackageInventory};

const PAGE_BYTES: usize = 65_536;
const SESSION_LIFETIME_MS: u64 = 3_600_000;
const MAX_SESSIONS: usize = 3;
const READ_BUDGET: u64 = 536_870_912;
const PG_INDEX_STRIDE: u64 = 64;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReferenceRequest {
    List {},
    Describe {
        reference_id: String,
        material_id: Option<String>,
        offset: Option<u64>,
        limit: Option<u32>,
    },
    ReadPage {
        reference_id: String,
        material_id: String,
        view: ReferenceView,
        offset: u64,
        limit: u32,
        max_output_bytes: u32,
        table_name: Option<String>,
    },
    Close {
        reference_id: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReferenceView {
    Raw,
    PgRows,
    SqliteRows,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceEvidence {
    pub reference_id: String,
    pub material_id: String,
    pub sha256: String,
    pub record_index: Option<u64>,
    pub table_name: Option<String>,
}

struct ReferenceMaterial {
    descriptor: MaterialDescriptor,
    file: OperationPrivateFile,
    pg_index: OnceLock<PgRelationIndex>,
}
struct ReferenceSession {
    scope: AuthenticatedInterconnectScope,
    reference_id: String,
    package_id: String,
    inventory_sha256: String,
    inventory: PackageInventory,
    materials: BTreeMap<String, Arc<ReferenceMaterial>>,
    artifacts: MigrationPrivateArtifacts,
    opened_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    read_bytes: u64,
    closed: bool,
    reading: Arc<AtomicBool>,
}

struct ReferenceReadPermit(Arc<AtomicBool>);
impl Drop for ReferenceReadPermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct DesktopBackupReaderState {
    root: PathBuf,
    sessions: Mutex<BTreeMap<String, ReferenceSession>>,
    journal: Mutex<Option<Arc<ArtifactJournal>>>,
}

/// Only exact recorded native entities are eligible for restart cleanup. The
/// journal holds no historical text, password, key, or caller supplied path.
struct ArtifactJournal {
    connection: Mutex<Connection>,
    root: PathBuf,
}
struct ArtifactObserver {
    journal: Arc<ArtifactJournal>,
    reference_id: String,
}

impl ArtifactJournal {
    fn open(root: &Path) -> Result<Self, &'static str> {
        std::fs::create_dir_all(root).map_err(storage)?;
        let metadata = std::fs::symlink_metadata(root).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("xingshi.backup.storage_unavailable");
        }
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 0x400 != 0 {
            return Err("xingshi.backup.storage_unavailable");
        }
        let connection =
            Connection::open(root.join("xingshi-backup-reference.sqlite3")).map_err(storage)?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS reference_directories (
                reference_id TEXT PRIMARY KEY, leaf TEXT NOT NULL, volume TEXT NOT NULL,
                file_id TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS reference_artifacts (
                reference_id TEXT NOT NULL, object_id TEXT NOT NULL, leaf TEXT NOT NULL,
                maximum_bytes INTEGER NOT NULL, volume TEXT, file_id TEXT, birth INTEGER,
                retired INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(reference_id,object_id));",
            )
            .map_err(storage)?;
        Ok(Self {
            connection: Mutex::new(connection),
            root: root.to_owned(),
        })
    }
    fn register_directory(
        &self,
        reference_id: &str,
        leaf: &str,
        identity: ObjectIdentity,
    ) -> Result<(), &'static str> {
        let (volume, file_id) = identity
            .id128_parts()
            .ok_or("xingshi.backup.native_identity_unsupported")?;
        self.connection.lock().map_err(storage)?.execute(
            "INSERT INTO reference_directories(reference_id,leaf,volume,file_id) VALUES(?1,?2,?3,?4)",
            params![reference_id,leaf,volume.to_string(),hex::encode(file_id)]).map_err(storage)?;
        Ok(())
    }
    fn mark_closed(&self, reference_id: &str) -> Result<(), &'static str> {
        self.connection
            .lock()
            .map_err(storage)?
            .execute(
                "UPDATE reference_directories SET closed=1 WHERE reference_id=?1",
                [reference_id],
            )
            .map_err(storage)?;
        Ok(())
    }
    fn cleanup_expired_process(&self) -> Result<(), &'static str> {
        let connection = self.connection.lock().map_err(storage)?;
        let mut query = connection
            .prepare("SELECT reference_id,leaf,volume,file_id FROM reference_directories")
            .map_err(storage)?;
        let directories = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let parent = NativeDirectory::open_trusted(&self.root).map_err(storage)?;
        for (id, leaf, volume, file_id) in directories {
            let identity = recorded_identity(&volume, &file_id)?;
            let directory = match parent.open_private_directory(OsStr::new(&leaf), identity) {
                Ok(directory) => directory,
                Err(_) => continue,
            };
            let mut query = connection.prepare("SELECT object_id,leaf,maximum_bytes,volume,file_id,birth FROM reference_artifacts
                WHERE reference_id=?1 AND retired=0 AND volume IS NOT NULL AND file_id IS NOT NULL AND birth IS NOT NULL").map_err(storage)?;
            let files = query
                .query_map([&id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })
                .map_err(storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage)?;
            for (object, leaf, maximum, volume, file_id, birth) in files {
                if let Ok(mut file) = directory.open_owned_staging(
                    OsStr::new(&leaf),
                    recorded_identity(&volume, &file_id)?,
                    birth,
                    maximum,
                ) && file.remove_owned().is_ok()
                {
                    connection.execute("UPDATE reference_artifacts SET retired=1 WHERE reference_id=?1 AND object_id=?2",params![id,object]).map_err(storage)?;
                }
            }
            connection
                .execute(
                    "UPDATE reference_directories SET closed=1 WHERE reference_id=?1",
                    [&id],
                )
                .map_err(storage)?;
        }
        Ok(())
    }
}

impl MigrationArtifactObserver for ArtifactObserver {
    fn reserved(
        &self,
        object_id: &str,
        _role: &str,
        leaf: &str,
        maximum: u64,
    ) -> Result<(), &'static str> {
        self.journal.connection.lock().map_err(storage)?.execute(
            "INSERT INTO reference_artifacts(reference_id,object_id,leaf,maximum_bytes) VALUES(?1,?2,?3,?4)",
            params![self.reference_id,object_id,leaf,maximum]).map_err(storage)?;
        Ok(())
    }
    fn created(&self, object_id: &str, _role: &str, entity: &Value) -> Result<(), &'static str> {
        self.journal.connection.lock().map_err(storage)?.execute(
            "UPDATE reference_artifacts SET volume=?3,file_id=?4,birth=?5 WHERE reference_id=?1 AND object_id=?2",
            params![self.reference_id,object_id,entity["volume"].as_u64().ok_or("xingshi.backup.storage_unavailable")?.to_string(),
                entity["file_id"].as_str(),entity["creation_time"].as_i64()]).map_err(storage)?;
        Ok(())
    }
    fn cleaned(&self, object_id: &str, _entity: &Value, retired: bool) -> Result<(), &'static str> {
        self.journal
            .connection
            .lock()
            .map_err(storage)?
            .execute(
                "UPDATE reference_artifacts SET retired=?3 WHERE reference_id=?1 AND object_id=?2",
                params![self.reference_id, object_id, retired],
            )
            .map_err(storage)?;
        Ok(())
    }
}

impl DesktopBackupReaderState {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            sessions: Mutex::new(BTreeMap::new()),
            journal: Mutex::new(None),
        }
    }
    fn journal(&self) -> Result<Arc<ArtifactJournal>, &'static str> {
        let mut journal = self.journal.lock().map_err(storage)?;
        if journal.is_none() {
            let value = Arc::new(ArtifactJournal::open(&self.root)?);
            value.cleanup_expired_process()?;
            *journal = Some(value);
        }
        journal.clone().ok_or("xingshi.backup.storage_unavailable")
    }
    pub fn open_selected(&self, app: &AppHandle) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        let selected = app
            .dialog()
            .file()
            .set_title("Open encrypted reference backup")
            .add_filter("Encrypted reference backup", &["yxingshi"])
            .blocking_pick_file()
            .ok_or("xingshi.backup.selection_cancelled")?
            .into_path()
            .map_err(storage)?;
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&scope)?;
        self.open_path(app, scope, &selected)
    }
    pub(crate) fn open_path(
        &self,
        app: &AppHandle,
        scope: AuthenticatedInterconnectScope,
        selected: &Path,
    ) -> Result<Value, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&scope)?;
        let now = ipc::unix_time_ms()?;
        let mut sessions = self.sessions.lock().map_err(storage)?;
        for session in sessions.values_mut() {
            if !session.closed
                && (identity.check_interconnect_scope(&session.scope).is_err()
                    || now >= session.expires_at_unix_ms)
            {
                session.close_materials();
                let _ = session.artifacts.cleanup_owned();
            }
        }
        if sessions.values().filter(|session| !session.closed || session.reading.load(Ordering::Acquire)).count() >= MAX_SESSIONS {
            return Err("xingshi.backup.session_limit");
        }
        let reference_id = ipc::random_hex(32)?;
        let leaf = format!("xingshi-reference-{reference_id}");
        let journal = self.journal()?;
        let directory = NativeDirectory::open_trusted(&self.root)
            .map_err(storage)?
            .create_private_directory(&leaf)
            .map_err(storage)?;
        journal.register_directory(
            &reference_id,
            &leaf,
            directory.snapshot().map_err(storage)?.identity,
        )?;
        let observer = Arc::new(ArtifactObserver {
            journal: Arc::clone(&journal),
            reference_id: reference_id.clone(),
        });
        let mut artifacts = MigrationPrivateArtifacts::with_observer(
            directory,
            budget().archive_bytes * 3,
            observer,
        )?;
        let result = (|| {
            let mut input = SelectedPackageReader::open(selected, budget())?;
            let package = open_native_import(
                &identity,
                &scope,
                &mut input,
                &mut artifacts,
                budget(),
                &mut || {
                    if ipc::unix_time_ms()? >= now + SESSION_LIFETIME_MS {
                        return Err("xingshi.backup.session_expired");
                    }
                    Ok(())
                },
            )?;
            let mut entries = package.entries;
            let inventory_file = entries
                .remove("inventory.json")
                .ok_or("xingshi.backup.material_unavailable")?;
            let inventory_sha256 = file_sha256(&inventory_file)?;
            let mut materials = BTreeMap::new();
            for descriptor in &package.inventory.materials {
                let file = entries
                    .remove(&format!("materials/{}.bin", descriptor.material_id))
                    .ok_or("xingshi.backup.material_unavailable")?;
                materials.insert(
                    descriptor.material_id.clone(),
                    Arc::new(ReferenceMaterial {
                        descriptor: descriptor.clone(),
                        file,
                        pg_index: OnceLock::new(),
                    }),
                );
            }
            if let Some(file) = entries.remove("guide.md") {
                let descriptor = MaterialDescriptor {
                    material_id: "guide".to_owned(),
                    logical_name: "guide.md".to_owned(),
                    media_type: "text/markdown".to_owned(),
                    owner: "historical_guide".to_owned(),
                    revision: "unknown".to_owned(),
                    captured_at_unix_ms: 0,
                    bytes: file.snapshot()?.length,
                    sha256: file_sha256(&file)?,
                };
                materials.insert("guide".to_owned(), Arc::new(ReferenceMaterial { descriptor, file, pg_index: OnceLock::new() }));
            }
            identity.check_interconnect_scope(&scope)?;
            Ok((
                package.package_id,
                inventory_sha256,
                package.inventory,
                materials,
            ))
        })();
        let (package_id, inventory_sha256, inventory, materials) = match result {
            Ok(value) => value,
            Err(error) => {
                let _ = artifacts.cleanup_owned();
                let _ = journal.mark_closed(&reference_id);
                return Err(error);
            }
        };
        let session = ReferenceSession {
            scope,
            reference_id: reference_id.clone(),
            package_id,
            inventory_sha256,
            inventory,
            materials,
            artifacts,
            opened_at_unix_ms: now,
            expires_at_unix_ms: now + SESSION_LIFETIME_MS,
            read_bytes: 0,
            closed: false,
            reading: Arc::new(AtomicBool::new(false)),
        };
        let summary = session.summary();
        sessions.insert(reference_id, session);
        Ok(
            json!({"schema_version":1,"reference":summary,"opened_read_only":true,"target_writes":false}),
        )
    }
    pub fn clear(&self) -> Result<(), &'static str> {
        let mut incomplete = false;
        for session in self.sessions.lock().map_err(storage)?.values_mut() {
            session.close_materials();
            incomplete |= session.artifacts.cleanup_owned().is_err();
            if let Some(journal) = self.journal.lock().map_err(storage)?.as_ref() {
                journal.mark_closed(&session.reference_id)?;
            }
        }
        if incomplete {
            Err("xingshi.backup.cleanup_unresolved")
        } else {
            Ok(())
        }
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
            return Err("xingshi.backup.scope_mismatch");
        }
        let request: ReferenceRequest =
            serde_json::from_value(payload).map_err(|_| "xingshi.backup.invalid_request")?;
        let mut sessions = self.sessions.lock().map_err(storage)?;
        let identity = app.state::<DesktopIdentityState>();
        let now = ipc::unix_time_ms()?;
        for session in sessions.values_mut() {
            if !session.closed
                && (identity.check_interconnect_scope(&session.scope).is_err()
                    || now >= session.expires_at_unix_ms)
            {
                session.close_materials();
                let _ = session.artifacts.cleanup_owned();
            }
        }
        let result: Result<Value, &'static str> = match request {
            ReferenceRequest::List {} => Ok(
                json!({"schema_version":1,"references":sessions.values().filter(|session|!session.closed && session.scope.epoch==scope.epoch).map(ReferenceSession::summary).collect::<Vec<_>>()}),
            ),
            ReferenceRequest::Describe {
                reference_id,
                material_id,
                offset,
                limit,
            } => {
                let session = active_session(&mut sessions, &reference_id, &scope)?;
                let material = material_id
                    .as_deref()
                    .map(|id| {
                        session
                            .materials
                            .get(id)
                            .ok_or("xingshi.backup.material_unavailable")
                    })
                    .transpose()?;
                let reader = material
                    .map(|material| material_metadata(material))
                    .transpose()?;
                let page = reference_inventory_page(
                    &session.inventory,
                    material.is_some(),
                    offset,
                    limit,
                )?;
                Ok(
                    json!({"reference_id":reference_id,"package_id":session.package_id,"inventory_sha256":session.inventory_sha256,
                    "expires_at_unix_ms":session.expires_at_unix_ms,"data_not_authority":true,
                    "data":{"inventory":page["inventory"],"material":material.map(|m|&m.descriptor),"reader":reader,
                        "material_page":page["material_page"],
                        "capture_atomic":false,"compatibility":"raw_reference_only","guide_material_id":"guide"}}),
                )
            }
            ReferenceRequest::ReadPage {
                reference_id,
                material_id,
                view,
                offset,
                limit,
                max_output_bytes,
                table_name,
            } => {
                let session = active_session(&mut sessions, &reference_id, &scope)?;
                if limit == 0 || limit > 32 || !(2048..=65_536).contains(&max_output_bytes) {
                    return Err("xingshi.backup.invalid_page_budget");
                }
                if session.read_bytes >= READ_BUDGET {
                    return Err("xingshi.backup.read_budget_exceeded");
                }
                drop(sessions);
                return self.with_reference_read(app, &scope, &reference_id, &material_id, |material, _, _| {
                    let mut page = material_page(material, view, offset, limit, max_output_bytes as usize,
                        table_name.as_deref())?;
                    page.as_object_mut().ok_or("xingshi.backup.invalid_page")?
                        .insert("reference_id".to_owned(), json!(reference_id));
                    let bytes = serde_json::to_vec(&page).map_err(storage)?.len() as u64;
                    if bytes > u64::from(max_output_bytes) {
                        return Err("xingshi.backup.page_budget_exceeded");
                    }
                    Ok((page, bytes))
                });
            }
            ReferenceRequest::Close { reference_id } => {
                let session = sessions
                    .get_mut(&reference_id)
                    .ok_or("xingshi.backup.reference_unavailable")?;
                if session.scope.epoch != scope.epoch {
                    return Err("xingshi.backup.scope_mismatch");
                }
                app.state::<crate::xingshi_repair::DesktopRepairState>()
                    .invalidate_reference(&reference_id)?;
                session.close_materials();
                let complete = session.artifacts.cleanup_owned().is_ok();
                self.journal()?.mark_closed(&reference_id)?;
                Ok(json!({"reference_id":reference_id,"closed":true,"cleanup_complete":complete}))
            }
        };
        let result = result?;
        if serde_json::to_vec(&result).map_err(storage)?.len() > PAGE_BYTES {
            return Err("xingshi.backup.page_budget_exceeded");
        }
        identity.check_interconnect_scope(&scope)?;
        Ok(result)
    }

    fn with_reference_read<T>(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope, reference_id: &str, material_id: &str,
        read: impl FnOnce(&ReferenceMaterial, &str, &str) -> Result<(T, u64), &'static str>,
    ) -> Result<T, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(scope)?;
        let (material, package_id, inventory_sha256, _permit) = {
            let mut sessions = self.sessions.lock().map_err(storage)?;
            let session = active_session(&mut sessions, reference_id, scope)?;
            session.require_unexpired()?;
            let material = Arc::clone(session.materials.get(material_id).ok_or("xingshi.backup.material_unavailable")?);
            let permit = session.begin_read()?;
            (material, session.package_id.clone(), session.inventory_sha256.clone(), permit)
        };
        let (value, bytes) = read(&material, &package_id, &inventory_sha256)?;
        if !app.state::<crate::DesktopModeState>().personal_beichen_available()? {
            return Err("beichen.personal_mode_required");
        }
        // Close/expiry/revocation may happen while the reader holds only its
        // immutable material. Recheck the live session before publishing bytes.
        let mut sessions = self.sessions.lock().map_err(storage)?;
        let session = active_session(&mut sessions, reference_id, scope)?;
        session.require_unexpired()?;
        if !session.materials.get(material_id).is_some_and(|current| Arc::ptr_eq(current, &material)) {
            return Err("xingshi.backup.material_changed");
        }
        identity.check_interconnect_scope(scope)?;
        session.read_bytes = session.read_bytes.checked_add(bytes).filter(|used| *used <= READ_BUDGET)
            .ok_or("xingshi.backup.read_budget_exceeded")?;
        Ok(value)
    }
    pub(crate) fn validate_evidence(
        &self,
        app: &AppHandle,
        evidence: &ReferenceEvidence,
    ) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        self.with_reference_read(app, &scope, &evidence.reference_id, &evidence.material_id, |material, package_id, inventory_sha256| {
            if material.descriptor.sha256 != evidence.sha256 {
                return Err("xingshi.backup.material_changed");
            }
            let locator = match evidence.record_index {
                Some(index) => {
                    let view = if evidence.table_name.is_some() { ReferenceView::SqliteRows } else { ReferenceView::PgRows };
                    material_page(material, view, index, 1, PAGE_BYTES, evidence.table_name.as_deref())?
                }
                None => json!({"scope":"entire_material"}),
            };
            Ok((json!({"source":evidence,"package_id":package_id,"inventory_sha256":inventory_sha256,"locator":locator,"data_not_authority":true}), 0))
        })
    }
    pub(crate) fn relation_source(
        &self,
        app: &AppHandle,
        evidence: &ReferenceEvidence,
        table_name: &str,
        target_key: &Value,
    ) -> Result<Value, &'static str> {
        let scope = local_scope(app)?;
        let mut sessions = self.sessions.lock().map_err(storage)?;
        let session = active_session(&mut sessions, &evidence.reference_id, &scope)?;
        if ipc::unix_time_ms()? >= session.expires_at_unix_ms {
            return Err("xingshi.backup.session_expired");
        }
        let material = session
            .materials
            .get(&evidence.material_id)
            .ok_or("xingshi.backup.material_unavailable")?;
        if evidence.sha256 != material.descriptor.sha256 {
            return Err("xingshi.backup.material_changed");
        }
        let (header, records) = relation_rows(&material.file)?;
        if header["source"]["schema_name"] != "yichen_xingshi"
            || header["source"]["relation_name"] != table_name
            || header["source"]["capture_policy"] != "rows"
        {
            return Err("xingshi.backup.unsupported_schema");
        }
        let key = target_key
            .as_object()
            .filter(|key| !key.is_empty())
            .ok_or("xingshi.backup.invalid_request")?;
        let mut found = None;
        for (index, row) in records.into_iter().enumerate() {
            if key
                .iter()
                .all(|(field, value)| row.get(field) == Some(value))
            {
                if found.is_some() {
                    return Err("xingshi.backup.source_not_unique");
                }
                found = Some((index, row));
            }
        }
        let (index, row) = found.ok_or("xingshi.backup.source_not_found")?;
        if evidence
            .record_index
            .is_some_and(|expected| expected != index as u64)
        {
            return Err("xingshi.backup.source_changed");
        }
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(&session.scope)?;
        Ok(
            json!({"package_id":session.package_id,"inventory_sha256":session.inventory_sha256,"material_sha256":material.descriptor.sha256,
            "material_id":evidence.material_id,"captured_at_unix_ms":material.descriptor.captured_at_unix_ms,
            "header":header,"record_index":index,"row":row}),
        )
    }

    /// One native-selected package supplies all necessary physical relations.
    /// Equal package IDs alone are not a consistency proof; the runtime owner
    /// independently validates current revision, source receipt and payloads.
    pub(crate) fn formal_memory_source(
        &self,
        app: &AppHandle,
        reference_id: &str,
        workspace_id: &str,
        canonical_memory_id: &str,
    ) -> Result<VerifiedFormalMemoryRepairSource, &'static str> {
        let scope = local_scope(app)?;
        let mut sessions = self.sessions.lock().map_err(storage)?;
        let session = active_session(&mut sessions, reference_id, &scope)?;
        if ipc::unix_time_ms()? >= session.expires_at_unix_ms {
            return Err("xingshi.backup.session_expired");
        }
        let mut selected = Vec::new();
        let mut read_bytes = 0u64;
        for material in session.materials.values() {
            if material.descriptor.owner != "yichen.xingshi.formal"
                || material.descriptor.media_type != "text/csv"
            {
                continue;
            }
            let mut reader = BufReader::new(material.file.sealed_reader_at(0));
            let mut line = String::new();
            reader.by_ref().take(1_048_577).read_line(&mut line).map_err(storage)?;
            if line.len() > 1_048_576 || !line.ends_with('\n') {
                return Err("xingshi.backup.unsupported_schema");
            }
            read_bytes = read_bytes.checked_add(line.len() as u64)
                .filter(|bytes| session.read_bytes.saturating_add(*bytes) <= READ_BUDGET)
                .ok_or("xingshi.backup.read_budget_exceeded")?;
            let header: Value = serde_json::from_str(&line).map_err(storage)?;
            let Some(relation) = header["source"]["relation_name"].as_str() else { continue; };
            if !FORMAL_MEMORY_REPAIR_RELATIONS.contains(&relation) { continue; }
            read_bytes = read_bytes.checked_add(material.descriptor.bytes)
                .filter(|bytes| session.read_bytes.saturating_add(*bytes) <= READ_BUDGET)
                .ok_or("xingshi.backup.read_budget_exceeded")?;
            if file_sha256(&material.file)? != material.descriptor.sha256 {
                return Err("xingshi.backup.material_changed");
            }
            let (header, rows) = relation_rows(&material.file)?;
            let relation = relation.to_owned();
            let captured_at_unix_ms = header["captured_at_unix_ms"].as_u64()
                .ok_or("xingshi.backup.unsupported_schema")?;
            let schema_sha256 = header["source"]["schema_sha256"].as_str()
                .ok_or("xingshi.backup.unsupported_schema")?.to_owned();
            selected.push(AuthenticatedFormalMemoryMaterial {
                provenance: FormalMemoryRepairMaterialProvenance {
                    relation_name: relation, material_id: material.descriptor.material_id.clone(),
                    material_sha256: material.descriptor.sha256.clone(), captured_at_unix_ms, schema_sha256,
                },
                header,
                rows: rows.into_iter().filter(|row| row["workspace_id"] == workspace_id
                    && row["canonical_memory_id"] == canonical_memory_id
                    && (row.get("payload_kind").is_none() || row["payload_kind"] == "record" || row["payload_kind"] == "input"))
                    .collect(),
            });
        }
        session.read_bytes = session.read_bytes.checked_add(read_bytes)
            .ok_or("xingshi.backup.read_budget_exceeded")?;
        app.state::<DesktopIdentityState>().check_interconnect_scope(&session.scope)?;
        VerifiedFormalMemoryRepairSource::from_authenticated_materials(
            session.package_id.clone(), session.inventory_sha256.clone(),
            session.scope.native.owner_person_id.clone(), workspace_id.to_owned(), canonical_memory_id, selected,
        ).map_err(|error| error.diagnostic_code())
    }
}

impl ReferenceSession {
    fn require_unexpired(&self) -> Result<(), &'static str> {
        if ipc::unix_time_ms()? >= self.expires_at_unix_ms {
            return Err("xingshi.backup.session_expired");
        }
        Ok(())
    }

    fn begin_read(&self) -> Result<ReferenceReadPermit, &'static str> {
        self.reading.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "xingshi.backup.reference_busy")?;
        Ok(ReferenceReadPermit(Arc::clone(&self.reading)))
    }

    fn close_materials(&mut self) {
        self.closed = true;
        self.materials.clear();
    }

    fn summary(&self) -> Value {
        json!({"reference_id":self.reference_id,"package_id":self.package_id,"inventory_sha256":self.inventory_sha256,
        "opened_at_unix_ms":self.opened_at_unix_ms,"expires_at_unix_ms":self.expires_at_unix_ms,
        "material_count":self.inventory.materials.len(),"material_bytes":self.inventory.materials.iter().map(|m|m.bytes).sum::<u64>()})
    }
}
fn reference_inventory_page(
    inventory: &PackageInventory,
    selected_material: bool,
    offset: Option<u64>,
    limit: Option<u32>,
) -> Result<Value, &'static str> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(32);
    if limit == 0 || limit > 32 || offset > inventory.materials.len() as u64 {
        return Err("xingshi.backup.invalid_range");
    }
    let mut summary = serde_json::to_value(inventory).map_err(storage)?;
    let materials = if selected_material {
        Vec::new()
    } else {
        inventory
            .materials
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect::<Vec<_>>()
    };
    let next = offset + materials.len() as u64;
    summary["materials"] = json!(materials);
    Ok(
        json!({"inventory":summary,"material_page":{"offset_unit":"materials","offset":offset,"next_offset":next,
        "total":inventory.materials.len(),"eof":next==inventory.materials.len() as u64}}),
    )
}

fn active_session<'a>(
    sessions: &'a mut BTreeMap<String, ReferenceSession>,
    id: &str,
    scope: &AuthenticatedInterconnectScope,
) -> Result<&'a mut ReferenceSession, &'static str> {
    let session = sessions
        .get_mut(id)
        .filter(|session| !session.closed)
        .ok_or("xingshi.backup.reference_unavailable")?;
    if session.scope.epoch != scope.epoch
        || session.scope.native.owner_person_id != scope.native.owner_person_id
        || session.scope.native.personal_workspace_id != scope.native.personal_workspace_id
    {
        return Err("xingshi.backup.scope_mismatch");
    }
    Ok(session)
}
pub(crate) fn local_scope(app: &AppHandle) -> Result<AuthenticatedInterconnectScope, &'static str> {
    if !app
        .state::<crate::DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err("beichen.personal_mode_required");
    }
    app.state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")
}
fn material_metadata(material: &ReferenceMaterial) -> Result<Value, &'static str> {
    let mut file = material.file.sealed_reader_at(0);
    let mut prefix = [0; 16];
    let count = file.read(&mut prefix).map_err(storage)?;
    if count == 16 && &prefix == b"SQLite format 3\0" {
        let sqlite = passive_sqlite(&material.file)?;
        Ok(json!({"format":"sqlite_readonly_original","tables":sqlite_tables(&sqlite.db)?}))
    } else {
        let reader = BufReader::new(material.file.sealed_reader_at(0));
        let mut line = Vec::new();
        reader
            .take(1_048_577)
            .read_until(b'\n', &mut line)
            .map_err(storage)?;
        if line.len() <= 1_048_576
            && let Ok(header) = serde_json::from_slice::<Value>(&line)
            && header["format"] == "yichen.xingshi.readonly_relation.v1"
        {
            return Ok(if line.len() > 32_768 {
                json!({"format":"pg_csv_single_json_column","header_available_via_raw":true,"header_bytes":line.len()})
            } else {
                json!({"format":"pg_csv_single_json_column","header":header})
            });
        }
        Ok(json!({"format":"raw_original","typed_view":"unknown"}))
    }
}
fn material_page(
    material: &ReferenceMaterial,
    view: ReferenceView,
    offset: u64,
    limit: u32,
    maximum: usize,
    table: Option<&str>,
) -> Result<Value, &'static str> {
    let payload_budget = maximum
        .checked_sub(1024)
        .ok_or("xingshi.backup.invalid_page_budget")?;
    let mut page = json!({"material_id":material.descriptor.material_id,"sha256":material.descriptor.sha256,"view":view,
        "offset":offset,"next_offset":offset,"eof":false,"bytes":0,"data_not_authority":true,"truncated":false});
    match view {
        ReferenceView::Raw => {
            if table.is_some() || offset > material.descriptor.bytes {
                return Err("xingshi.backup.invalid_range");
            }
            let mut file = material.file.sealed_reader_at(offset);
            let count = (payload_budget / 6).min((material.descriptor.bytes - offset) as usize);
            let mut raw = Zeroizing::new(vec![0u8; count]);
            file.read_exact(&mut raw).map_err(storage)?;
            let consumed = match std::str::from_utf8(&raw) {
                Ok(text) => {
                    page["text"] = json!(text);
                    count
                }
                Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => {
                    let count = error.valid_up_to();
                    page["text"] = json!(std::str::from_utf8(&raw[..count]).map_err(storage)?);
                    count
                }
                Err(_) => {
                    page["content_hex"] = json!(hex::encode(&raw[..]));
                    count
                }
            };
            page["offset_unit"] = json!("bytes");
            page["bytes"] = json!(consumed);
            page["next_offset"] = json!(offset + consumed as u64);
            page["eof"] = json!(offset + consumed as u64 == material.descriptor.bytes);
        }
        ReferenceView::PgRows => {
            if table.is_some() {
                return Err("xingshi.backup.invalid_request");
            }
            let index = material.pg_rows_index()?;
            index.fill_page(&mut page, offset, limit, payload_budget,
                |position| material.file.sealed_reader_at(position))?;
        }
        ReferenceView::SqliteRows => {
            let sqlite = passive_sqlite(&material.file)?;
            let tables = sqlite_tables(&sqlite.db)?;
            let table = table
                .filter(|name| {
                    tables
                        .iter()
                        .any(|table| table["name"].as_str() == Some(name))
                })
                .ok_or("xingshi.backup.table_unavailable")?;
            let quoted = format!("\"{}\"", table.replace('"', "\"\""));
            let mut query = sqlite
                .db
                .prepare(&format!("SELECT * FROM {quoted} LIMIT ?1 OFFSET ?2"))
                .map_err(storage)?;
            let columns = query
                .column_names()
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            let rows = query
                .query_map(
                    params![
                        i64::from(limit) + 1,
                        i64::try_from(offset).map_err(storage)?
                    ],
                    |row| {
                        let mut value = serde_json::Map::new();
                        for (index, column) in columns.iter().enumerate() {
                            let field = match row.get_ref(index)? {
                                rusqlite::types::ValueRef::Null => Value::Null,
                                rusqlite::types::ValueRef::Integer(value) => json!(value),
                                rusqlite::types::ValueRef::Real(value) => json!(value),
                                rusqlite::types::ValueRef::Text(value) => {
                                    match std::str::from_utf8(value) {
                                        Ok(value) => json!(value),
                                        Err(_) => json!({"raw_text_hex":hex::encode(value)}),
                                    }
                                }
                                rusqlite::types::ValueRef::Blob(value) => {
                                    json!({"blob_hex":hex::encode(value)})
                                }
                            };
                            value.insert(column.clone(), field);
                        }
                        Ok(Value::Object(value))
                    },
                )
                .map_err(storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage)?;
            fill_records(&mut page, rows.into_iter().map(Ok), offset, limit, payload_budget)?;
            page["table_name"] = json!(table);
        }
    }
    Ok(page)
}
fn fill_records(
    page: &mut Value,
    mut rows: impl Iterator<Item = Result<Value, &'static str>>,
    offset: u64,
    limit: u32,
    budget: usize,
) -> Result<(), &'static str> {
    let mut values = Vec::new();
    let mut bytes = 0;
    let mut eof = true;
    for _ in 0..limit {
        let Some(row) = rows.next().transpose()? else {
            break;
        };
        let size = serde_json::to_vec(&row).map_err(storage)?.len() + 1;
        if bytes + size > budget {
            if values.is_empty() {
                return Err("xingshi.backup.record_exceeds_page_budget");
            }
            eof = false;
            break;
        }
        values.push(row);
        bytes += size;
    }
    if values.len() == limit as usize && rows.next().transpose()?.is_some() {
        eof = false;
    }
    page["offset_unit"] = json!("records");
    page["next_offset"] = json!(offset + values.len() as u64);
    page["eof"] = json!(eof);
    page["bytes"] = json!(bytes);
    page["rows"] = json!(values);
    Ok(())
}

/// Only physical record boundaries are retained, not decrypted row values.
/// CSV record positions also cover quoted fields with embedded newlines.
struct PgRelationIndex {
    record_count: u64,
    checkpoints: Vec<u32>,
}

impl ReferenceMaterial {
    fn pg_rows_index(&self) -> Result<&PgRelationIndex, &'static str> {
        let length = self.file.snapshot()?.length;
        if length != self.descriptor.bytes {
            return Err("xingshi.backup.material_changed");
        }
        if length > budget().material_bytes {
            return Err("xingshi.backup.material_budget_exceeded");
        }
        if self.pg_index.get().is_none() {
            let index = PgRelationIndex::build(self.file.sealed_reader_at(0), length)?;
            let _ = self.pg_index.set(index);
        }
        self.pg_index.get().ok_or("xingshi.backup.material_unavailable")
    }
}

impl PgRelationIndex {
    fn build(source: impl Read, length: u64) -> Result<Self, &'static str> {
        let mut input = BufReader::new(source.take(length));
        let mut header = Zeroizing::new(Vec::new());
        let body = input.read_until(b'\n', &mut header).map_err(storage)? as u64;
        if header.pop() != Some(b'\n') {
            return Err("xingshi.backup.unsupported_schema");
        }
        relation_header(&header)?;
        let mut csv = csv::ReaderBuilder::new().has_headers(false).from_reader(input);
        let mut checkpoints = Vec::new();
        let mut record_count = 0;
        let mut row = csv::StringRecord::new();
        while csv.read_record(&mut row).map_err(storage)? {
            // Validate the full original once, preserving the previous rejection
            // of malformed rows even when the first requested page is early.
            decode_relation_row(&row)?;
            if record_count % PG_INDEX_STRIDE == 0 {
                let position = row.position().ok_or("xingshi.backup.invalid_relation")?.byte();
                checkpoints.push(u32::try_from(body + position).map_err(storage)?);
            }
            record_count += 1;
        }
        if body + csv.position().byte() != length {
            return Err("xingshi.backup.material_changed");
        }
        Ok(Self { record_count, checkpoints })
    }

    fn fill_page<R: Read>(
        &self, page: &mut Value, offset: u64, limit: u32, budget: usize,
        reader_at: impl FnOnce(u64) -> R,
    ) -> Result<(), &'static str> {
        if offset >= self.record_count {
            return fill_records(page, std::iter::empty(), offset, limit, budget);
        }
        let checkpoint = self.checkpoints[(offset / PG_INDEX_STRIDE) as usize];
        let mut csv = csv::ReaderBuilder::new().has_headers(false).from_reader(reader_at(u64::from(checkpoint)));
        let mut row = csv::StringRecord::new();
        for _ in 0..offset % PG_INDEX_STRIDE {
            if !csv.read_record(&mut row).map_err(storage)? {
                return Err("xingshi.backup.material_changed");
            }
        }
        fill_records(page, csv.into_records().map(|record| decode_relation_row(&record.map_err(storage)?)),
            offset, limit, budget)
    }
}

fn relation_header(raw: &[u8]) -> Result<Value, &'static str> {
    let header: Value = serde_json::from_slice(raw).map_err(storage)?;
    if header["format"] != "yichen.xingshi.readonly_relation.v1"
        || header["source"]["schema"]["row_encoding"] != "postgresql_copy_csv_single_json_column"
    {
        return Err("xingshi.backup.unsupported_schema");
    }
    Ok(header)
}

fn decode_relation_row(record: &csv::StringRecord) -> Result<Value, &'static str> {
    if record.len() != 1 {
        return Err("xingshi.backup.invalid_relation");
    }
    let row: Value = serde_json::from_str(&record[0]).map_err(storage)?;
    if !row.is_object() {
        return Err("xingshi.backup.invalid_relation");
    }
    Ok(row)
}

pub(crate) fn relation_rows(
    file: &OperationPrivateFile,
) -> Result<(Value, Vec<Value>), &'static str> {
    let raw = read_file(file)?;
    let split = raw
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or("xingshi.backup.unsupported_schema")?;
    let header = relation_header(&raw[..split])?;
    let mut csv = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(&raw[split + 1..]);
    let mut rows = Vec::new();
    for record in csv.records() {
        rows.push(decode_relation_row(&record.map_err(storage)?)?);
    }
    Ok((header, rows))
}
struct PassiveSqlite {
    db: Connection,
}
fn passive_sqlite(file: &OperationPrivateFile) -> Result<PassiveSqlite, &'static str> {
    let bytes = read_file(file)?;
    let db = yichen_sqlite_native::open_readonly_image(&bytes, budget().material_bytes as usize)
        .map_err(storage)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(storage)?;
    Ok(PassiveSqlite { db })
}
fn sqlite_tables(db: &Connection) -> Result<Vec<Value>, &'static str> {
    let mut query=db.prepare("SELECT material.name,material.sql FROM sqlite_master AS material
        JOIN pragma_table_list() AS listed ON listed.schema='main' AND listed.name=material.name AND listed.type='table'
        WHERE material.type='table' AND material.name NOT LIKE 'sqlite_%' ORDER BY material.name LIMIT 129").map_err(storage)?;
    let tables = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    if tables.len() > 128 {
        return Err("xingshi.backup.schema_budget_exceeded");
    }
    Ok(tables
        .into_iter()
        .filter(|(_, sql)| {
            sql.split_whitespace()
                .take(2)
                .map(str::to_ascii_uppercase)
                .collect::<Vec<_>>()
                == ["CREATE", "TABLE"]
        })
        .map(|(name, sql)| json!({"name":name,"original_definition":sql,"executable":false}))
        .collect())
}
fn read_file(file: &OperationPrivateFile) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    let length = file.snapshot()?.length;
    if length > budget().material_bytes {
        return Err("xingshi.backup.material_budget_exceeded");
    }
    let reader = file.sealed_reader_at(0);
    let mut bytes = Zeroizing::new(Vec::with_capacity(length as usize));
    reader
        .take(length + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() as u64 != length {
        return Err("xingshi.backup.material_changed");
    }
    Ok(bytes)
}
fn file_sha256(file: &OperationPrivateFile) -> Result<String, &'static str> {
    Ok(hex::encode(Sha256::digest(&read_file(file)?[..])))
}
fn recorded_identity(volume: &str, file_id: &str) -> Result<ObjectIdentity, &'static str> {
    Ok(ObjectIdentity::WindowsFileId128 {
        volume: volume.parse().map_err(storage)?,
        file_id: hex::decode(file_id)
            .map_err(storage)?
            .try_into()
            .map_err(storage)?,
    })
}
fn storage<T>(_: T) -> &'static str {
    "xingshi.backup.storage_unavailable"
}
pub(crate) fn budget() -> PackageBudget {
    PackageBudget {
        archive_bytes: 268_435_456,
        material_bytes: 67_108_864,
        materials: 512,
        inventory_bytes: 1_048_576,
        guide_bytes: 1_048_576,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmptyRequest {}
#[tauri::command]
pub(crate) async fn xingshi_backup_reference_open(
    app: AppHandle,
    request: CommandEnvelope<EmptyRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "xingshi.backup.reference.open" {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<DesktopBackupReaderState>()
            .open_selected(&app)?;
        CommandResponseEnvelope::succeeded(request.trace, request.command_id, result)
            .map_err(storage)
    })
    .await
    .map_err(storage)?
}
#[tauri::command]
pub(crate) async fn xingshi_backup_reference(
    app: AppHandle,
    request: CommandEnvelope<Value>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "xingshi.backup.reference" {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let scope = local_scope(&app)?;
        let result = app.state::<DesktopBackupReaderState>().dispatch(
            &app,
            &scope.native.owner_person_id,
            &scope.native.personal_workspace_id,
            request.payload,
        )?;
        CommandResponseEnvelope::succeeded(request.trace, request.command_id, result).map_err(storage)
    }).await.map_err(storage)?
}

#[cfg(test)]
#[path = "xingshi_backup_reader_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "xingshi_backup_reader_storage_initialization_tests.rs"]
mod storage_initialization_tests;
