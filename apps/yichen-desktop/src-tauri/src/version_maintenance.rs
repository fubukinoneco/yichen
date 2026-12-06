use std::path::PathBuf;
use std::sync::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State, Webview};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_maintenance::{MaintenanceRequest, OwnerValidation, inspect_request, launch_helper,
    new_session_id, read_pending, record_validation};
use yichen_maintenance::{activation::StartupContext, manifest::PortableRelease};
use yichen_runtime::DataRootLayout;
use yichen_xingshi_runtime::FormalRuntimeHealth;
use crate::{auth::DesktopIdentityState, beichen::DesktopBeichenState, ipc, postgres::DesktopPostgresState};

pub(crate) fn startup_context(executable: &std::path::Path) -> Result<yichen_maintenance::activation::StartupContext, String> {
    let explicit = std::env::var_os("YICHEN_DATA_ROOT").map(PathBuf::from);
    yichen_maintenance::activation::resolve_startup(executable, explicit.as_deref())
}

pub(crate) fn forward_to_active(context: &yichen_maintenance::activation::StartupContext) -> Result<(), String> {
    std::process::Command::new(context.resource_root.join("yichen.exe"))
        .args(std::env::args_os().skip(1)).current_dir(&context.resource_root)
        .env("YICHEN_DATA_ROOT", &context.data_root).spawn()
        .map_err(|_| "maintenance.active_app_launch_failed")?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct BeichenPostUpgradeAttempt(Mutex<Option<StartupContext>>);

const BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE: &str = "maintenance.beichen_upgrade_attempt_unavailable";

pub(crate) struct PendingBeichenUpgradeReset {
    #[cfg(windows)]
    system: yichen_file_native::NativeDirectory,
    #[cfg(windows)]
    completion_name: String,
    #[cfg(windows)]
    completion: Vec<u8>,
}

impl PendingBeichenUpgradeReset {
    pub(crate) fn complete(&self) -> Result<(), &'static str> {
        #[cfg(windows)]
        return publish_upgrade_receipt(&self.system, &self.completion_name, &self.completion);
        #[cfg(not(windows))]
        Err(BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)
    }
}

impl BeichenPostUpgradeAttempt {
    pub(crate) fn new(startup: &StartupContext) -> Self {
        Self(Mutex::new(startup.committed_upgrade().map(|_| startup.clone())))
    }

    pub(crate) fn claim(&self, layout: &DataRootLayout) -> Result<Option<PendingBeichenUpgradeReset>, String> {
        let Some(startup) = self.0.lock().map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?.take() else {
            return Ok(None);
        };
        if startup.data_root != layout.data_root() || startup.resource_root != layout.program_root() {
            return Err("maintenance.beichen_upgrade_scope_mismatch".into());
        }
        #[cfg(windows)]
        {
            let upgrade = startup.committed_upgrade().ok_or("maintenance.upgrade_not_active")?;
            claim_beichen_upgrade_attempt(layout.data_root(), &startup.installation_root, upgrade, || {
                let executable = std::env::current_exe().map_err(|_| "maintenance.executable_unavailable")?;
                startup.verify_running_upgrade_executable(&executable)
            })
        }
        #[cfg(not(windows))]
        Ok(None)
    }
}

#[cfg(windows)]
fn claim_beichen_upgrade_attempt(
    data_root: &std::path::Path,
    installation_root: &std::path::Path,
    upgrade: &yichen_maintenance::activation::CommittedProgramUpgrade,
    verify_running_executable: impl FnOnce() -> Result<(), String>,
) -> Result<Option<PendingBeichenUpgradeReset>, String> {
    use std::ffi::OsStr;
    use sha2::{Digest, Sha256};
    use yichen_file_native::NativeDirectory;

    let system = NativeDirectory::open_trusted(data_root)
        .and_then(|directory| directory.open_directory(OsStr::new(yichen_runtime::DataDirectory::System.relative_path())))
        .map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    let witness = serde_json::to_vec(&json!({
        "schema_version": 1,
        "installation_digest": yichen_maintenance::installation_digest(installation_root),
        "session_id": upgrade.session_id,
        "build_id": upgrade.build_id,
    })).map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    let attempt_sha256 = format!("{:x}", Sha256::digest(&witness));
    let name = format!("beichen-post-upgrade-{attempt_sha256}.json");
    let completion_name = format!("beichen-post-upgrade-{attempt_sha256}-reset-complete.json");
    let completion = serde_json::to_vec(&json!({
        "schema_version": 1,
        "attempt_sha256": attempt_sha256,
    })).map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    let pending = upgrade_receipt_exists(&system, &name, &witness)?;
    if upgrade_receipt_exists(&system, &completion_name, &completion)? {
        return if pending { Ok(None) } else { Err(BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE.into()) };
    }
    verify_running_executable()?;
    if !pending {
        publish_upgrade_receipt(&system, &name, &witness)?;
    }
    // A durable claim alone never consumes the reset. It can be reopened after
    // a crash until the caller records that the native ingress has been cleared.
    Ok(Some(PendingBeichenUpgradeReset { system, completion_name, completion }))
}

#[cfg(windows)]
fn upgrade_receipt_exists(
    system: &yichen_file_native::NativeDirectory,
    name: &str,
    expected: &[u8],
) -> Result<bool, &'static str> {
    use std::ffi::OsStr;
    use yichen_file_native::NativeError;

    let mut file = match system.open_file(OsStr::new(name), false) {
        Ok(file) => file,
        Err(NativeError::NotFound) => return Ok(false),
        Err(_) => return Err(BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE),
    };
    let snapshot = file.snapshot().map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    if snapshot.length != expected.len() as u64
        || file.read_range(snapshot, 0, expected.len() as u32)
            .map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)? != expected
    {
        return Err(BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE);
    }
    Ok(true)
}

#[cfg(windows)]
fn publish_upgrade_receipt(
    system: &yichen_file_native::NativeDirectory,
    name: &str,
    bytes: &[u8],
) -> Result<(), &'static str> {
    use std::ffi::OsStr;
    use yichen_file_native::NativeError;

    let random = crate::ipc::random_hex(16).map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    let temporary_name = format!("beichen-upgrade-{random}.tmp");
    let mut file = system.create_file(&temporary_name).map_err(|_| BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE)?;
    let result = file.write_range(0, bytes)
        .and_then(|()| file.rename_to(system, name))
        .and_then(|_| file.sync());
    if result.is_err() {
        let temporary = file.snapshot().ok();
        drop(file);
        if let Some(temporary) = temporary {
            let _ = system.remove_owned_child(OsStr::new(&temporary_name), temporary);
        }
    }
    match result {
        Ok(()) => Ok(()),
        Err(NativeError::Conflict) if upgrade_receipt_exists(system, name, bytes)? => Ok(()),
        Err(_) => Err(BEICHEN_UPGRADE_ATTEMPT_UNAVAILABLE),
    }
}

#[derive(Default)]
pub(crate) struct DesktopMaintenanceState(Mutex<Selection>);
#[derive(Default)]
struct Selection { person_id: String, candidate: Option<PathBuf>, backup: Option<PathBuf>, launched: bool }

fn release_projection(release: &PortableRelease) -> Value {
    json!({ "schema_version": release.schema_version, "version": release.version,
        "build_id": release.build_id, "built_at_utc": release.built_at_utc,
        "model_assets": release.model_assets,
        "activation": release.activation,
        "postgres_major_version": release.maintenance.as_ref().map(|support| support.postgres_major_version) })
}

fn validate_formal_owner_read(workspace: &str, health: &FormalRuntimeHealth) -> Result<(), String> {
    if health.workspace_id != workspace {
        return Err("maintenance.owner_scope_mismatch".into());
    }
    if !health.settings_revision.is_some_and(|revision| revision >= 1) {
        return Err("maintenance.xingshi_owner_read_incomplete".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MaintenanceCommand { operation: MaintenanceOperation }

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaintenanceOperation { Status, SelectPackage, SelectBackup, Prepare, Validate, Rollback }

#[tauri::command]
pub(crate) fn desktop_version_maintenance(
    app: AppHandle, webview: Webview,
    identity: State<'_, DesktopIdentityState>, state: State<'_, DesktopMaintenanceState>,
    request: CommandEnvelope<MaintenanceCommand>,
) -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.version_maintenance" { return Err("desktop.invalid_command_name".into()); }
    crate::standard_tasks::require_local_owner_webview(&webview, "maintenance.local_surface_unavailable")?;
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    let executable = std::env::current_exe().map_err(|_| "maintenance.program_root_unavailable")?;
    let program = executable.parent().ok_or("maintenance.program_root_unavailable")?.to_path_buf();
    let beichen = app.state::<DesktopBeichenState>();
    let data = beichen.data_root().data_root();
    let startup = yichen_maintenance::activation::resolve_startup(&executable, Some(data))?;
    let installation = startup.installation_root;
    let mut selection = state.0.lock().map_err(|_| "maintenance.selection_unavailable")?;
    if selection.person_id != person_id {
        *selection = Selection { person_id: person_id.clone(), ..Selection::default() };
    }
    let result = match request.payload.operation {
        MaintenanceOperation::Status => json!({ "release": PortableRelease::read(&program).ok().as_ref().map(release_projection),
            "program_root": program, "data_root": data, "candidate_root": selection.candidate,
            "backup_root": selection.backup, "installation_root": installation,
            "update_scope": "whole_release_program_only_no_data_migration",
            "pending": read_pending(&installation, data)? }),
        MaintenanceOperation::SelectPackage => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            if let Some(folder) = app.dialog().file().set_title("选择安装器准备的完整本地发行载荷").blocking_pick_folder() {
                let path = folder.into_path().map_err(|_| "maintenance.package_path_invalid")?;
                let release = PortableRelease::read(&path)?; release.validate_update_package()?;
                selection.candidate = Some(path.clone()); json!({ "path": path, "release": release_projection(&release) })
            } else { json!({ "cancelled": true }) }
        }
        MaintenanceOperation::SelectBackup => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            if let Some(folder) = app.dialog().file().set_title("选择程序与数据冷备份的存放目录").blocking_pick_folder() {
                let path = folder.into_path().map_err(|_| "maintenance.backup_path_invalid")?;
                selection.backup = Some(path.clone()); json!({ "path": path })
            } else { json!({ "cancelled": true }) }
        }
        MaintenanceOperation::Prepare => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            let candidate = selection.candidate.clone().ok_or("maintenance.package_required")?;
            let release = PortableRelease::read(&candidate)?;
            let update = MaintenanceRequest { program_root: program, data_root: data.to_path_buf(), candidate_root: candidate,
                installation_root: Some(installation.clone()),
                backup_root: selection.backup.clone().ok_or("maintenance.backup_required")?, session_id: new_session_id(),
                expected_build_id: release.build_id.ok_or("maintenance.package_support_declaration_missing")? };
            let preview = inspect_request(&update)?;
            if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
            let launched = launch_helper(&preview.request, false)?;
            selection.launched = true;
            json!({ "waiting_for_controlled_exit": true, "helper": launched })
        }
        MaintenanceOperation::Validate => {
            if read_pending(&installation, data)?.is_none() { return Err("maintenance.no_pending_update".into()); }
            let postgres = app.state::<DesktopPostgresState>();
            if postgres.active_workspace_database_key()?.as_deref() != Some(workspace.as_str()) || !postgres.is_healthy() {
                return Err("maintenance.postgres_owner_not_ready".into());
            }
            let now = ipc::unix_time_ms()?;
            let formal = postgres.xingshi_formal_if_initialized()?;
            let health = formal.runtime_health(&workspace, now).map_err(|_| "maintenance.xingshi_owner_read_failed")?;
            validate_formal_owner_read(&workspace, &health)?;
            beichen.ensure_person_ready(&person_id)?;
            let notebook = beichen.settings_operation(&person_id, "settings.notebook.read", json!({}), &trace)
                .map_err(|_| "maintenance.beichen_owner_read_failed")?;
            if !notebook["rows"].as_array().is_some_and(|rows| rows.len() == 6)
                || notebook["total"] != 6 { return Err("maintenance.beichen_owner_read_incomplete".into()); }
            // Recheck authentication after owner reads; no content or credential is journaled.
            if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
                || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace {
                return Err("maintenance.owner_scope_mismatch".into());
            }
            json!({ "journal": record_validation(&program, data, OwnerValidation { person_id,
                workspace_database_key: workspace, postgres_read_ok: true, xingshi_formal_read_ok: true,
                beichen_notebook_read_ok: true, checked_at_ms: now })? })
        }
        MaintenanceOperation::Rollback => {
            let journal = read_pending(&installation, data)?.ok_or("maintenance.no_pending_update")?;
            json!({ "waiting_for_controlled_exit": true, "helper": launch_helper(&journal.request, true)? })
        }
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::{MaintenanceCommand, validate_formal_owner_read};
    use serde_json::json;
    use yichen_xingshi_runtime::FormalRuntimeHealth;

    #[cfg(windows)]
    #[test]
    fn post_upgrade_claim_is_durable_and_scoped_to_installation_session_and_build() {
        use super::claim_beichen_upgrade_attempt;
        use std::{cell::Cell, fs};
        use yichen_maintenance::activation::CommittedProgramUpgrade;

        let temporary = std::env::temp_dir().canonicalize().unwrap();
        let root = temporary.join(format!("yichen-beichen-upgrade-{}", crate::ipc::random_hex(16).unwrap()));
        let data = root.join("data");
        fs::create_dir_all(data.join("system")).unwrap();
        let installation = root.join("install");
        let upgrade = CommittedProgramUpgrade { session_id: "a".repeat(64), build_id: "b".repeat(64) };
        let verified = Cell::new(0);
        let verify = || {
            verified.set(verified.get() + 1);
            Ok(())
        };
        assert_eq!(claim_beichen_upgrade_attempt(&data, &installation, &upgrade,
            || Err("test.running_build_mismatch".into())).err().as_deref(), Some("test.running_build_mismatch"));
        assert_eq!(fs::read_dir(data.join("system")).unwrap().count(), 0);
        let pending = claim_beichen_upgrade_attempt(&data, &installation, &upgrade, verify).unwrap().unwrap();
        drop(pending);
        let resumed = claim_beichen_upgrade_attempt(&data, &installation, &upgrade, verify).unwrap()
            .expect("a crash after the claim must not consume the reset");
        resumed.complete().unwrap();
        resumed.complete().unwrap();
        drop(resumed);
        assert!(claim_beichen_upgrade_attempt(&data, &installation, &upgrade, verify).unwrap().is_none());
        assert_eq!(verified.get(), 2, "only pending attempts verify the running build");
        let other_build = CommittedProgramUpgrade { build_id: "c".repeat(64), ..upgrade.clone() };
        let other_session = CommittedProgramUpgrade { session_id: "d".repeat(64), ..upgrade.clone() };
        assert!(claim_beichen_upgrade_attempt(&data, &installation, &other_build, verify).unwrap().is_some());
        assert!(claim_beichen_upgrade_attempt(&data, &installation, &other_session, verify).unwrap().is_some());
        assert!(claim_beichen_upgrade_attempt(&data, &root.join("different-install"), &upgrade, verify).unwrap().is_some());
        assert_eq!(verified.get(), 5);
        assert_eq!(fs::read_dir(data.join("system")).unwrap().count(), 5);
        for file in fs::read_dir(data.join("system")).unwrap() {
            let file = file.unwrap();
            let witness: serde_json::Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
            assert_eq!(witness["schema_version"], 1);
            if file.file_name().to_string_lossy().ends_with("-reset-complete.json") {
                assert_eq!(witness["attempt_sha256"].as_str().unwrap().len(), 64);
                continue;
            }
            assert_eq!(witness["session_id"].as_str().unwrap().len(), 64);
            assert_eq!(witness["build_id"].as_str().unwrap().len(), 64);
        }

        let owned = root.canonicalize().unwrap();
        assert_eq!(owned.parent(), Some(temporary.as_path()));
        assert_eq!(owned.file_name(), root.file_name());
        fs::remove_dir_all(owned).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn post_upgrade_normal_attempt_recovers_stale_incident_or_retains_real_fault() {
        use super::{DesktopBeichenState, claim_beichen_upgrade_attempt};
        use crate::beichen_conversation_inbox::ConversationTerminalInbox;
        use crate::beichen_conversation_queue::DurableConversationRecord;
        use crate::beichen_recovery::{BeichenIncidentState, BeichenRecoveryCoordinator};
        use serde_json::Value;
        use std::{fs, path::Path, process::Command, sync::Arc};
        use yichen_maintenance::activation::CommittedProgramUpgrade;
        use yichen_runtime::DataRootLayout;

        let temporary = std::env::temp_dir().canonicalize().unwrap();
        let root = temporary.join(format!("yichen-beichen-upgrade-{}", crate::ipc::random_hex(16).unwrap()));
        let runtime = root.join("runtime");
        fs::create_dir_all(runtime.join("_internal")).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../crates/yichen-managed-sidecar/tests/fixtures/managed_sidecar_protocol_fixture.rs");
        assert!(Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition=2021", "-o"]).arg(runtime.join("beichen-sidecar.exe"))
            .arg(fixture).status().unwrap().success());

        let installation = root.join("installation");
        let executable = std::env::current_exe().unwrap();
        let upgrade = CommittedProgramUpgrade { session_id: "a".repeat(64), build_id: "b".repeat(64) };
        let person = "a".repeat(64);
        for (plan, healthy) in [("post-upgrade-ready", true), ("post-upgrade-fault", false)] {
            let layout = DataRootLayout::initialize(&executable, Some(&root.join(plan))).unwrap();
            let recovery = BeichenRecoveryCoordinator::new(&layout, &person).unwrap();
            fs::create_dir_all(recovery.canonical_root()).unwrap();
            let profile = recovery.canonical_root().join("owner.bin");
            fs::write(&profile, b"original owner data").unwrap();
            let old = recovery.record_framework_failure("beichen.not_ready", Some("connector_ingress_host"), None).unwrap();

            let ingress_root = layout.data_root().join("runtime_state").join("beichen_hub");
            fs::create_dir_all(&ingress_root).unwrap();
            let ledger = ingress_root.join("desktop_conversation_ingress.json");
            let mut record = DurableConversationRecord {
                request_id: "conversation-pre-upgrade".to_owned(),
                person_id: person.clone(), identity_epoch: 1, worker_generation: 1, repair_mode: false,
                trace: crate::ipc::fresh_trace().unwrap(), created_at_unix_ms: 1,
                payload: json!({"session_id": "upgrade-session", "actor_id": person, "text": "old native request"}),
            };
            fs::write(&ledger, serde_json::to_vec(&json!({
                "schema_version": 1, "records": [
                    {"person_id": person, "repair_mode": false, "request_id": "conversation-bad"}, record,
                ],
            })).unwrap()).unwrap();
            let inbox = Arc::new(ConversationTerminalInbox::new(ingress_root.join("terminal.json")));

            // Simulate the previous Desktop dying with only the attempt on disk.
            drop(claim_beichen_upgrade_attempt(layout.data_root(), &installation, &upgrade, || Ok(())).unwrap().unwrap());
            let state = DesktopBeichenState::new_with_runtime_root(layout.clone(), runtime.clone())
                .with_dependency_snapshot(Some(plan.into()));
            let reset_inbox = inbox.clone();
            state.attach_native_conversation_reset_sink(move |record| {
                reset_inbox.store_reload_cancellation(record, 2).map(|_| ())
            }).unwrap();
            let reset = claim_beichen_upgrade_attempt(layout.data_root(), &installation, &upgrade, || Ok(())).unwrap()
                .expect("pending upgrade reset survives Desktop restart");
            let mut shared_generations = Vec::new();
            state.activate_person_with_shared_ready(&person, Some(&|| {
                let retired: Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
                assert!(retired["records"].as_array().unwrap().is_empty());
                assert_eq!(retired["quarantined"].as_array().unwrap().len(), 2);
                let terminals = inbox.pending_for_person(&person).unwrap();
                assert_eq!(terminals.len(), 1);
                assert_eq!(terminals[0].delivery_id, record.request_id);
                reset.complete()
            }), &mut |generation| {
                assert!(state.ensure_person_ready(&person).is_err(), "shared-ready must precede normal-ready");
                shared_generations.push(generation);
            }).unwrap();
            let status = state.runtime_status_for_person(&person).unwrap();
            assert_eq!(fs::read(&profile).unwrap(), b"original owner data");
            let pending = claim_beichen_upgrade_attempt(layout.data_root(), &installation, &upgrade, || Ok(())).unwrap();
            assert!(pending.is_none(), "a completed queue reset consumes the transaction after success or a real worker fault");

            if healthy {
                assert_eq!(status.phase, "normal_ready");
                assert_eq!(status.worker_mode, "normal");
                assert_eq!(shared_generations, [status.worker_generation.unwrap()]);
                assert!(status.incident.is_none());
                assert!(recovery.current_incident().unwrap().is_none());
                state.shutdown();

                record.request_id = "conversation-pre-cold-start".to_owned();
                fs::write(&ledger, serde_json::to_vec(&json!({
                    "schema_version": 1, "records": [record],
                })).unwrap()).unwrap();
                let restarted = DesktopBeichenState::new_with_runtime_root(layout, runtime.clone())
                    .with_dependency_snapshot(Some(plan.into()));
                let cold_inbox = inbox.clone();
                restarted.attach_native_conversation_reset_sink(move |record| {
                    cold_inbox.store_reload_cancellation(record, 3).map(|_| ())
                }).unwrap();
                restarted.activate_person_with_shared_ready(&person, None, &mut |_| {
                    let retired: Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
                    assert!(retired["records"].as_array().unwrap().is_empty());
                    assert!(retired.get("pending_native_reset_owners").is_none());
                }).unwrap();
                assert_eq!(restarted.runtime_status_for_person(&person).unwrap().phase, "normal_ready");
                assert!(inbox.pending_for_person(&person).unwrap().iter().any(|terminal| terminal.delivery_id == record.request_id));
                restarted.shutdown();
            } else {
                assert_eq!(status.phase, "repair_ready");
                assert_eq!(status.worker_mode, "repair");
                assert!(shared_generations.is_empty());
                let incident = status.incident.unwrap();
                assert_ne!(incident.incident_id, old.incident_id);
                assert_eq!(incident.state, BeichenIncidentState::RepairReady);
                assert_eq!(incident.diagnostic_code, "beichen.fixture_profile_fault");
                state.shutdown();

                // An ordinary restart keeps the incident even after the underlying fault is gone.
                let restarted = DesktopBeichenState::new_with_runtime_root(layout, runtime.clone())
                    .with_dependency_snapshot(Some("post-upgrade-ready".into()));
                restarted.activate_person_with_shared_ready(&person, None, &mut |_| {
                    panic!("ordinary restart must not bypass the active incident");
                }).unwrap();
                let status = restarted.runtime_status_for_person(&person).unwrap();
                assert_eq!(status.phase, "repair_ready");
                let retained = status.incident.unwrap();
                assert_eq!(retained.incident_id, incident.incident_id);
                assert_eq!(retained.diagnostic_code, incident.diagnostic_code);
                restarted.restart_for_person(&person).unwrap();
                assert_eq!(restarted.runtime_status_for_person(&person).unwrap().phase, "normal_ready");
                assert_eq!(fs::read(&profile).unwrap(), b"original owner data");
                restarted.shutdown();
            }
        }

        let owned = root.canonicalize().unwrap();
        assert_eq!(owned.parent(), Some(temporary.as_path()));
        assert_eq!(owned.file_name(), root.file_name());
        fs::remove_dir_all(owned).unwrap();
    }

    #[test]
    fn maintenance_facade_accepts_only_finite_operations_without_frontend_paths() {
        for operation in ["status", "select_package", "select_backup", "prepare", "validate", "rollback"] {
            assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":operation})).is_ok());
            assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":operation, "data_root":"C:/arbitrary"})).is_err());
        }
        assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":"download"})).is_err());
    }

    #[test]
    fn maintenance_validation_requires_initialized_settings_from_the_authenticated_owner_read() {
        let mut health = FormalRuntimeHealth {
            workspace_id: "owner-workspace".into(), settings_revision: None,
            pending_runs: 0, running_runs: 0, blocked_runs: 0, failed_runs: 0,
            oldest_active_updated_at_unix_ms: None, observed_at_unix_ms: 1,
        };
        assert_eq!(validate_formal_owner_read("owner-workspace", &health),
            Err("maintenance.xingshi_owner_read_incomplete".into()));
        health.settings_revision = Some(0);
        assert!(validate_formal_owner_read("owner-workspace", &health).is_err());
        health.settings_revision = Some(1);
        assert!(validate_formal_owner_read("owner-workspace", &health).is_ok());
        assert_eq!(validate_formal_owner_read("other-workspace", &health),
            Err("maintenance.owner_scope_mismatch".into()));
    }
}
