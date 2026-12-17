//! Test-feature-only ordinary member. Requires `--config PATH --stage NAME --workspace CHECKOUT`.
//! Live stages also need the original local validation controllers and `YICHEN_PLAYWRIGHT_PACKAGE`.
//! No shell, alternate authentication or injected secret store.
#[cfg(not(all(windows, feature = "owned-consumer-fixture")))]
fn main() {
    eprintln!("joint_member.windows_owned_consumer_fixture_required");
    std::process::exit(2);
}

#[cfg(all(windows, feature = "owned-consumer-fixture"))]
mod fixture {
    use std::{cell::Cell, ffi::OsString, fs::{self, OpenOptions}, io::{BufRead, Write}, ops::Deref, path::{Path, PathBuf}, process::Command};
    use base64ct::{Base64UrlUnpadded, Encoding};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use yichen_contracts::{RemoteRegistrationPolicyGet, RemoteRegistrationSecret, RemoteRegistrationSubmit,
        RemoteWireRequest, RemoteWireResponse, ServerAccountRegistration, ServerLicense, ServerMemberCard,
        ServerMemberRole, ServerMemberStatus, ServerConversationDirectoryPage, ServerConversationThreadPage, ServerRegistrationAnswer, ServerRegistrationApplication,
        ServerRegistrationApplicationClaims, ServerRegistrationDeviceType, ServerRegistrationPolicy,
        SERVER_REGISTRATION_SCHEMA_VERSION, SERVER_ROLE_MEMBER_ID, WorkspaceInvitation};
    use yichen_identity::{DeviceRegistrationService, FormalIdentityPackageService, RegisteredDevice, SecretInput,
        SignatureDomain, UnlockedFormalIdentity};
    #[cfg(test)]
    use yichen_identity::{ProtectedSecretRef, ProtectedSecretStore, SecretBytes};
    use yichen_interconnect::{RemoteTlsClient, RemoteTransportTimeouts, decode_invitation_code, verify_server_license};
    use yichen_interconnect::client::{exchange, random_hex, unix_time_ms, verify_member_card};
    #[cfg(test)]
    use yichen_interconnect::client::AccountGrantStore;
    use yichen_platform_credentials::SystemProtectedSecretStore;
    use yichen_remote_client::{ConnectionStatus, ConversationMutation, ConversationRead, RemoteClient, SourceSelection};

    type Result<T> = std::result::Result<T, &'static str>;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Config {
        schema_version: u16, test_only: bool, synthetic_identity_only: bool,
        host_handoff: PathBuf, host_descriptor: PathBuf, credentials_path: PathBuf,
        root: PathBuf, display_name: String, registration_answers: Vec<ServerRegistrationAnswer>,
        node_executable: PathBuf, host_guard_proof: Option<PathBuf>,
        #[serde(default)] origin_handoff: Option<PathBuf>,
        #[serde(default)] continuation: Option<Continuation>,
        #[serde(default)] uncommitted_local_inspection_only: bool,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Continuation {
        id: String, inspect_path: PathBuf, inspect_sha256: String,
        original_prepare_claim_sha256: String, original_identity_sha256: String,
        #[serde(default)] local_repair: Option<LocalRepair>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LocalRepair {
        intent_id: String, intent_path: PathBuf, intent_sha256: String, execution_claim_path: PathBuf,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RegistrationFile { path: PathBuf, sha256: String }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RegistrationAttempt {
        id: String, previous_claim: RegistrationFile, previous_receipt: RegistrationFile, observation: RegistrationFile,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credentials {
        new_synthetic_identity: bool, identity_account: String, identity_passphrase: String,
        server_account: String, server_password: String, join_password: Option<String>,
    }
    struct Bound {
        config: Config, config_path: PathBuf, credentials: Credentials, handoff: Value, license: ServerLicense, invitation: String,
        host_control: HostControl,
    }
    const HOST_SCENE: &str = ".validation/pdi-20261017";
    const PLAYWRIGHT_PACKAGE: &str = "YICHEN_PLAYWRIGHT_PACKAGE";
    enum HostBroker { Admission, SyntheticGuard }
    struct HostControl { workspace: PathBuf, playwright: Option<OsString> }
    impl HostControl {
        fn from_workspace(workspace: &Path) -> Result<Self> {
            let expected = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)
                .ok_or("joint_member.explicit_compiled_workspace_required")?;
            let ordinary_key = |path: &Path| key(path).trim_end_matches('\\').to_owned();
            need(workspace.is_absolute() && ordinary_key(workspace) == ordinary_key(expected),
                "joint_member.explicit_compiled_workspace_required")?;
            let canonical = fs::canonicalize(workspace).map_err(|_| "joint_member.explicit_compiled_workspace_required")?;
            need(canonical.is_dir() && ordinary_key(&canonical) == ordinary_key(workspace),
                "joint_member.explicit_compiled_workspace_required")?;
            Ok(Self { workspace: expected.to_path_buf(), playwright: std::env::var_os(PLAYWRIGHT_PACKAGE) })
        }
        fn owns_session(&self, root: &Path) -> bool {
            root.parent().is_some_and(|parent| key(parent) == key(&self.workspace.join(HOST_SCENE).join("android-host-sessions")))
        }
        fn command(&self, node: &Path, broker: HostBroker) -> Result<Command> {
            let playwright = self.playwright.as_deref().filter(|value| !value.is_empty())
                .ok_or("joint_member.explicit_YICHEN_PLAYWRIGHT_PACKAGE_required")?;
            need(node.is_absolute(), "joint_member.explicit_node_executable_required")?;
            let name = match broker {
                HostBroker::Admission => "descriptor-control-admission.mjs",
                HostBroker::SyntheticGuard => "descriptor-synthetic-host.mjs",
            };
            let script = self.workspace.join(HOST_SCENE).join(name);
            let canonical = fs::canonicalize(&script).map_err(|_| "joint_member.local_host_controller_unavailable")?;
            need(canonical.is_file() && key(&canonical) == key(&script), "joint_member.local_host_controller_unavailable")?;
            let mut command = Command::new(node);
            command.current_dir(&self.workspace).env(PLAYWRIGHT_PACKAGE, playwright).arg(script);
            Ok(command)
        }
    }
    struct ScopedClient { client: RemoteClient, shutdown_attempted: Cell<bool> }
    impl ScopedClient {
        fn open(root: &Path) -> Result<Self> { Ok(Self { client: RemoteClient::open(root)?, shutdown_attempted: Cell::new(false) }) }
        fn shutdown_once(&self) -> Result<()> { self.shutdown_attempted.set(true); self.client.shutdown() }
    }
    impl Deref for ScopedClient { type Target = RemoteClient; fn deref(&self) -> &RemoteClient { &self.client } }
    impl Drop for ScopedClient {
        fn drop(&mut self) { if !self.shutdown_attempted.replace(true) && self.client.shutdown().is_err() {
            eprintln!("joint_member.native_shutdown_unknown_preserved");
        } }
    }
    fn need(ok: bool, code: &'static str) -> Result<()> { if ok { Ok(()) } else { Err(code) } }
    fn key(path: &Path) -> String { path.to_string_lossy().trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase() }
    fn bounded_file(path: &Path, minimum: u64, maximum: u64) -> Result<Vec<u8>> {
        let metadata = fs::symlink_metadata(path).map_err(|_| "joint_member.input_unavailable")?;
        need(metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() >= minimum && metadata.len() <= maximum,
            "joint_member.ordinary_bounded_file_required")?;
        need(key(&fs::canonicalize(path).map_err(|_| "joint_member.input_unavailable")?) == key(path),
            "joint_member.redirected_input_refused")?;
        let bytes = fs::read(path).map_err(|_| "joint_member.input_unavailable")?;
        need(bytes.len() as u64 >= minimum && bytes.len() as u64 <= maximum, "joint_member.ordinary_bounded_file_required")?;
        Ok(bytes)
    }
    fn owned_file(path: &Path) -> Result<Vec<u8>> { bounded_file(path, 1, 2 * 1024 * 1024) }
    fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
        let bytes = owned_file(path)?;
        serde_json::from_slice(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes))
            .map_err(|_| "joint_member.input_schema_invalid")
    }
    fn create(path: &Path, value: &Value) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| "joint_member.evidence_invalid")?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)
            .map_err(|_| "joint_member.claim_exists_or_storage_unavailable_no_replay")?;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| "joint_member.evidence_unknown_no_replay")
    }
    fn field<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
        value.pointer(pointer).and_then(Value::as_str).ok_or("joint_member.host_binding_missing")
    }
    fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }
    fn bound(path: &Path, stage: &str, host_control: HostControl) -> Result<Bound> {
        let config: Config = read(path)?;
        let has_repair = config.continuation.as_ref().is_some_and(|continuation| continuation.local_repair.is_some());
        let repairing = has_repair && stage == "continue-local";
        need(!has_repair || repairing || ["policy", "register", "run", "resume-run"].contains(&stage),
            "joint_member.local_repair_is_not_remote_authority")?;
        need(!config.uncommitted_local_inspection_only || stage == "inspect", "joint_member.uncommitted_inspection_is_not_execution_authority")?;
        let require_current_host = stage != "inspect" && !repairing;
        need([1, 2].contains(&config.schema_version) && config.test_only && config.synthetic_identity_only,
            "joint_member.explicit_synthetic_config_required")?;
        let handoff: Value = read(&config.host_handoff)?;
        let host_root = PathBuf::from(field(&handoff, "/root")?);
        let origin_path = config.origin_handoff.as_ref().unwrap_or(&config.host_handoff);
        let origin: Value = read(origin_path)?;
        let origin_root = PathBuf::from(field(&origin, "/root")?);
        need(handoff["start_mode"] == "descriptor_normal_lifecycle" && key(&config.root) == key(&origin_root.join("third-member"))
            && host_control.owns_session(&host_root)
            && host_root.file_name().is_some_and(|name| name.to_string_lossy().starts_with("run-"))
            && key(&config.host_handoff) == key(&host_root.join("android-handoff.json"))
            && origin["start_mode"] == "descriptor_normal_lifecycle"
            && host_control.owns_session(&origin_root)
            && key(origin_path) == key(&origin_root.join("android-handoff.json"))
            && config.credentials_path.parent().is_some_and(|parent| key(parent) == key(&origin_root))
            && config.credentials_path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("third-member-")),
            "joint_member.stable_fixture_and_current_control_binding_required")?;
        for pointer in ["/identity/person_id", "/server_snapshot/server_id", "/server_snapshot/workspace_id", "/server_snapshot/listener/tls_fingerprint"] {
            need(field(&origin, pointer)? == field(&handoff, pointer)?, "joint_member.original_source_security_binding_changed")?;
        }
        let descriptor: Value = read(&config.host_descriptor)?;
        need(handoff["build_id"] == descriptor["build_id"] && handoff["manifest_sha256"] == descriptor["manifest_sha256"]
            && handoff["candidate"] == descriptor["candidate"] && descriptor["test_only"] == true,
            "joint_member.current_descriptor_binding_changed")?;
        let credentials: Credentials = read(&config.credentials_path)?;
        need(credentials.new_synthetic_identity && credentials.identity_account.starts_with("joint-third-")
            && credentials.server_account.starts_with("joint-third-"), "joint_member.new_identity_credentials_required")?;
        let invitation = field(&handoff, "/server_snapshot/invitation_code")?.to_owned();
        let WorkspaceInvitation::Server { server_license: license } = decode_invitation_code(&invitation)
            .map_err(|_| "joint_member.invitation_invalid")? else { return Err("joint_member.server_invitation_required"); };
        if require_current_host { let _ = verify_server_license(&license, unix_time_ms()?).map_err(|_| "joint_member.original_tls_license_invalid")?; }
        need(license.claims.server_id == field(&handoff, "/server_snapshot/server_id")?
            && license.claims.workspace_id == field(&handoff, "/server_snapshot/workspace_id")?
            && license.claims.tls_certificate_sha256 == field(&handoff, "/server_snapshot/listener/tls_fingerprint")?,
            "joint_member.original_server_tls_scope_changed")?;
        if require_current_host {
            let result = host_control.command(&config.node_executable, HostBroker::Admission)?
                .arg("--descriptor").arg(&config.host_descriptor).arg("--session-root").arg(&host_root)
                .args(["--action", "server_snapshot"]).output()
                .map_err(|_| "joint_member.current_host_admission_unavailable")?;
            need(result.status.success(), "joint_member.current_host_admission_failed_before_operation")?;
            let accepted: Value = serde_json::from_slice(&result.stdout).map_err(|_| "joint_member.host_admission_invalid")?;
            need(accepted["admitted"] == true && accepted["original_process"] == handoff["original_process"], "joint_member.original_host_process_changed")?;
        }
        let bound = Bound { config, config_path: path.to_path_buf(), credentials, handoff, license, invitation, host_control };
        if has_repair && !repairing { validate_completed_local_repair(&bound)?; }
        Ok(bound)
    }
    fn identity(bound: &Bound) -> Result<UnlockedFormalIdentity> {
        FormalIdentityPackageService::new().unlock_path(&bound.config.root.join("new-member.yid"),
            &bound.credentials.identity_account, &SecretInput::from_utf8(bound.credentials.identity_passphrase.clone())
                .map_err(|_| "joint_member.synthetic_secret_invalid")?)
            .map_err(|_| "joint_member.synthetic_identity_unlock_failed")
    }
    fn claim(bound: &Bound, name: &str) -> Result<()> {
        need(!name.is_empty() && name.len() <= 96 && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "joint_member.bounded_claim_id_required")?;
        create(&bound.config.root.join(format!("attempt-{name}.json")), &json!({"schema_version":1,"operation":name,
            "host_process":bound.handoff["original_process"],"workspace_id":bound.license.claims.workspace_id,
            "attempted_at_unix_ms":unix_time_ms()?,"outcome":"unknown_no_replay"}))
    }
    #[derive(Clone, Copy)]
    enum LocalIdentityPhase { Import, Unlock }
    fn local_failure_feedback_path(root: &Path, id: &str, phase: LocalIdentityPhase) -> Result<PathBuf> {
        need(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "joint_member.fixed_local_feedback_id_required")?;
        let phase = match phase { LocalIdentityPhase::Import => "import", LocalIdentityPhase::Unlock => "unlock" };
        Ok(root.join(format!("continuation-{id}-{phase}-failure-feedback.json")))
    }
    fn preserve_local_failure_feedback(result: Result<()>, root: &Path, id: &str, phase: LocalIdentityPhase,
        export: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        if let Err(original) = result {
            // The normal bounded feedback already contains the real static device kind; never replace the original failure.
            if local_failure_feedback_path(root, id, phase).and_then(|path| export(&path)).is_ok() {
                eprintln!("joint_member.normal_local_failure_feedback_saved");
            } else { eprintln!("joint_member.normal_local_failure_feedback_unavailable"); }
            return Err(original);
        }
        Ok(())
    }
    fn open(bound: &Bound) -> Result<ScopedClient> {
        let client = ScopedClient::open(&bound.config.root.join("client-data"))?;
        let identity = identity(bound)?;
        client.unlock_identity(&client.snapshot()?.scope_epoch, identity.identity().person_id().as_str(),
            SecretInput::from_utf8(bound.credentials.identity_passphrase.clone()).map_err(|_| "joint_member.synthetic_secret_invalid")?)?;
        Ok(client)
    }
    fn selection(client: &RemoteClient, workspace: &str) -> Result<SourceSelection> {
        let snapshot = client.snapshot()?;
        let source = snapshot.sources.iter().find(|source| source.workspace_id == workspace).ok_or("joint_member.source_missing")?;
        Ok(SourceSelection { scope_epoch: snapshot.scope_epoch, workspace_id: workspace.into(), source_revision: source.source_revision.clone() })
    }
    fn registered_device(bound: &Bound, identity: &UnlockedFormalIdentity) -> Result<RegisteredDevice> {
        DeviceRegistrationService::new(&SystemProtectedSecretStore::new()).load_registered_device(
            &bound.config.root.join("client-data/identities").join(identity.identity().person_id().as_str()).join("current.ydevice"), identity.identity())
            .map_err(|_| "joint_member.original_device_registration_unavailable")
    }
    fn inventory(root: &Path, directory: &Path, rows: &mut Vec<Value>, directories: &mut Vec<String>, depth: usize) -> Result<()> {
        need(depth <= 8 && rows.len() <= 256 && directories.len() <= 256, "joint_member.inspect_inventory_limit")?;
        let mut paths = fs::read_dir(directory).map_err(|_| "joint_member.inspect_directory_unavailable")?
            .map(|entry| entry.map(|entry| entry.path()).map_err(|_| "joint_member.inspect_directory_unavailable"))
            .collect::<Result<Vec<_>>>()?;
        paths.sort();
        for path in paths {
            let meta = fs::symlink_metadata(&path).map_err(|_| "joint_member.inspect_directory_unavailable")?;
            need(!meta.file_type().is_symlink() && key(&fs::canonicalize(&path).map_err(|_| "joint_member.inspect_directory_unavailable")?) == key(&path),
                "joint_member.inspect_redirected_path_refused")?;
            if meta.is_dir() {
                need(directories.len() < 256, "joint_member.inspect_inventory_limit")?;
                directories.push(path.strip_prefix(root).map_err(|_| "joint_member.inspect_path_invalid")?.to_string_lossy().replace('\\', "/"));
                inventory(root, &path, rows, directories, depth + 1)?;
            }
            else {
                need(meta.is_file() && meta.len() <= 2 * 1024 * 1024 && rows.len() < 256, "joint_member.inspect_inventory_limit")?;
                let bytes = fs::read(&path).map_err(|_| "joint_member.inspect_file_unavailable")?;
                rows.push(json!({"path":path.strip_prefix(root).map_err(|_| "joint_member.inspect_path_invalid")?.to_string_lossy().replace('\\', "/"),
                    "bytes":bytes.len(),"sha256":hex(&Sha256::digest(&bytes))}));
            }
        }
        Ok(())
    }
    fn inspect_committed_device<T>(uncommitted_only: bool, material_present: bool, load: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
        need(!uncommitted_only || !material_present, "joint_member.public_commit_refuses_uncommitted_only_inspection")?;
        if material_present { load().map(Some) } else { Ok(None) }
    }
    fn inspect(bound: &Bound) -> Result<Value> {
        // Never RemoteClient::open/snapshot or RegistryService::load: those can create, lock or recover files.
        let meta = fs::symlink_metadata(&bound.config.root).map_err(|_| "joint_member.inspect_directory_unavailable")?;
        need(meta.is_dir() && !meta.file_type().is_symlink()
            && key(&fs::canonicalize(&bound.config.root).map_err(|_| "joint_member.inspect_directory_unavailable")?) == key(&bound.config.root),
            "joint_member.inspect_redirected_path_refused")?;
        let bytes = owned_file(&bound.config.root.join("new-member.yid"))?;
        need(owned_file(&bound.config.root.join("new-member-backup.yid"))? == bytes, "joint_member.original_backup_mismatch")?;
        let original = identity(bound)?;
        let person = original.identity().person_id().as_str();
        need(person != field(&bound.handoff, "/identity/person_id")?, "joint_member.host_identity_reuse_refused")?;
        let directory = bound.config.root.join("client-data/identities").join(person);
        let catalog_path = bound.config.root.join("client-data/identities/catalog.json");
        let previous_path = bound.config.root.join("client-data/identities/catalog.json.previous");
        let mut rows = Vec::new(); let mut directories = Vec::new();
        inventory(&bound.config.root, &bound.config.root, &mut rows, &mut directories, 0)?;
        let catalog = if catalog_path.exists() { Some(read::<Value>(&catalog_path)?) } else { None };
        need(!previous_path.exists(), "joint_member.original_catalog_recovery_requires_separate_review")?;
        let formal = directory.join("formal.yid"); let device_path = directory.join("current.ydevice");
        let material_present = formal.exists() || device_path.exists() || catalog.is_some();
        if !material_present {
            need(!directory.exists() && !bound.config.root.join("prepare-result.json").exists(), "joint_member.partial_local_material_hold")?;
        }
        let uncommitted_only = bound.config.uncommitted_local_inspection_only
            || bound.config.continuation.as_ref().is_some_and(|continuation| continuation.local_repair.is_some());
        let device_id = inspect_committed_device(uncommitted_only, material_present, || {
            need(formal.is_file() && device_path.is_file() && catalog.is_some(), "joint_member.partial_local_material_hold")?;
            let installed = FormalIdentityPackageService::new().unlock_path(&formal, &bound.credentials.identity_account,
                &SecretInput::from_utf8(bound.credentials.identity_passphrase.clone()).map_err(|_| "joint_member.synthetic_secret_invalid")?)
                .map_err(|_| "joint_member.original_installed_identity_invalid")?;
            need(installed.identity().person_id() == original.identity().person_id()
                && installed.identity().identity_public_key().as_bytes() == original.identity().identity_public_key().as_bytes(), "joint_member.original_identity_material_changed")?;
            let value = catalog.as_ref().ok_or("joint_member.original_registry_missing")?;
            let records = value["identities"].as_array().ok_or("joint_member.original_registry_invalid")?;
            need(value["registry_version"] == 1 && records.len() == 1 && records[0]["person_id"] == person
                && records[0]["account_name"] == bound.credentials.identity_account
                && key(Path::new(field(&records[0], "/package_path")?)) == key(&formal)
                && records[0]["backup_confirmed"] == true, "joint_member.original_registry_binding_changed")?;
            let device = registered_device(bound, &installed)?;
            let device_id = device.license().device_id().as_str().to_owned();
            need(device_id != field(&bound.handoff, "/identity/device_id")?, "joint_member.host_device_reuse_refused")?;
            Ok(device_id)
        })?;
        let local_stage = if material_present { "original_identity_registry_and_device_secure_store_consistent" }
            else { "original_package_only_normal_import_not_committed" };
        let attempts = rows.iter().filter_map(|row| row["path"].as_str())
            .filter(|name| name.starts_with("attempt-") && name.ends_with(".json")).collect::<Vec<_>>();
        let remote_attempted = attempts.iter().any(|name| *name != "attempt-prepare.json" && !name.starts_with("attempt-continue-")
            && *name != "attempt-local-repair.json")
            || rows.iter().any(|row| row["path"].as_str().is_some_and(|name| name.starts_with("registration-")));
        let source = if material_present {
            let mut slots = Vec::new();
            for name in ["client-sources-a.json", "client-sources-b.json"] {
                let path = directory.join(name); if path.exists() { slots.push(read::<Value>(&path)?); }
            }
            slots.sort_by_key(|slot| slot["revision"].as_u64().unwrap_or(0));
            if let Some(slot) = slots.last() {
                need(slot["schema_version"] == 1, "joint_member.original_source_metadata_invalid")?;
                let records = slot["records"].as_array().ok_or("joint_member.original_source_metadata_invalid")?;
                need(records.len() <= 1 && records.iter().all(|record| record["license"]["claims"]["workspace_id"] == bound.license.claims.workspace_id
                    && record["license"]["claims"]["server_id"] == bound.license.claims.server_id
                    && record["license"]["claims"]["tls_certificate_sha256"] == bound.license.claims.tls_certificate_sha256),
                    "joint_member.original_source_security_binding_changed")?;
                if records.is_empty() { "missing" } else { "original_source_present" }
            } else { "missing" }
        } else { "missing" };
        Ok(json!({"schema_version":1,"kind":"strict_read_only_original_fixture_inspection","fixture_root":bound.config.root,
            "person_id":person,"identity_sha256":hex(&Sha256::digest(&bytes)),"identity_account":bound.credentials.identity_account,
            "prepare_claim_sha256":hex(&Sha256::digest(owned_file(&bound.config.root.join("attempt-prepare.json"))?)),
            "device_id":device_id,"local_stage":local_stage,"source_stage":source,"remote_attempt_observed":remote_attempted,
            "missing_device_secure_store":"not_enumerable_without_original_public_device_material_not_claimed_absent",
            "remote_status":"not_queried_no_inference_from_empty_directories","files":rows,"directories":directories,
            "inventory_complete":true,"ordinary_root_confirmed":true,
            "protected_store_accessed":material_present,
            "remote_client_opened":false,"registry_recovered_or_locked":false,"files_created_or_changed":false}))
    }
    fn repair_ref_bytes(reference: &Value, empty: bool) -> Result<Vec<u8>> {
        need(reference.as_object().is_some_and(|object| object.len() == 2 && object.contains_key("path") && object.contains_key("sha256")),
            "joint_member.fixed_repair_reference_required")?;
        let path = Path::new(field(reference, "/path")?);
        need(path.is_absolute(), "joint_member.fixed_repair_reference_required")?;
        let bytes = bounded_file(path, if empty { 0 } else { 1 }, 2 * 1024 * 1024)?;
        need(hex(&Sha256::digest(&bytes)) == field(reference, "/sha256")?, "joint_member.local_repair_reference_changed")?;
        Ok(bytes)
    }
    fn repair_ref(reference: &Value) -> Result<Value> {
        serde_json::from_slice(&repair_ref_bytes(reference, false)?).map_err(|_| "joint_member.local_repair_material_invalid")
    }
    fn validate_repair_inventory(current: &Value, previous: &Value, previous_id: &str, predecessor: &Value) -> Result<()> {
        need(current["inventory_complete"] == true && current["ordinary_root_confirmed"] == true
            && current["remote_client_opened"] == false && current["registry_recovered_or_locked"] == false
            && current["files_created_or_changed"] == false && current["remote_attempt_observed"] == false
            && current["protected_store_accessed"] == false
            && current["local_stage"] == "original_package_only_normal_import_not_committed" && current["device_id"].is_null()
            && current["source_stage"] == "missing"
            && current["missing_device_secure_store"] == "not_enumerable_without_original_public_device_material_not_claimed_absent"
            && current["directories"] == json!(["client-data", "client-data/identities", "client-data/workspaces"]),
            "joint_member.complete_uncommitted_repair_inventory_required")?;
        for name in ["fixture_root", "person_id", "identity_account", "identity_sha256", "prepare_claim_sha256"] {
            need(current[name].is_string() && current[name] == previous[name], "joint_member.original_repair_identity_changed")?;
        }
        let mut expected = std::collections::BTreeMap::new();
        for file in previous["files"].as_array().ok_or("joint_member.complete_uncommitted_repair_inventory_required")? {
            need(expected.insert(field(file, "/path")?.to_owned(), field(file, "/sha256")?.to_owned()).is_none(),
                "joint_member.original_repair_inventory_changed")?;
        }
        let empty_hash = hex(&Sha256::digest(b""));
        for (name, hash) in [("new-member.yid", field(current, "/identity_sha256")?),
            ("new-member-backup.yid", field(current, "/identity_sha256")?),
            ("attempt-prepare.json", field(current, "/prepare_claim_sha256")?),
            ("client-data/identities/catalog.json.mutation.lock", empty_hash.as_str())] {
            need(expected.get(name).map(String::as_str) == Some(hash), "joint_member.original_repair_inventory_changed")?;
        }
        for (name, reference) in [(format!("attempt-continue-{previous_id}.json"), &predecessor["fixture_claim"]),
            (format!("continuation-{previous_id}.json"), &predecessor["continuation_record"]),
            (format!("continuation-{previous_id}-import-failure-feedback.json"), &predecessor["feedback"]),
            ("attempt-local-repair.json".to_owned(), &predecessor["legacy_repair_claim"])] {
            if !reference.is_null() {
                let hash = field(reference, "/sha256")?;
                need(expected.get(&name).map_or(true, |previous| previous == hash), "joint_member.referenced_predecessor_inventory_changed")?;
                expected.insert(name, hash.to_owned());
            }
        }
        let files = current["files"].as_array().ok_or("joint_member.complete_uncommitted_repair_inventory_required")?;
        need(files.len() == expected.len(), "joint_member.only_referenced_failed_local_inventory_allowed")?;
        for file in files {
            let name = field(file, "/path")?; let bytes = file["bytes"].as_u64().ok_or("joint_member.inspect_inventory_limit")?;
            need(expected.remove(name).as_deref() == Some(field(file, "/sha256")?)
                && bytes <= 2 * 1024 * 1024 && if name.ends_with(".mutation.lock") { bytes == 0 } else { bytes > 0 },
                "joint_member.only_referenced_failed_local_inventory_allowed")?;
        }
        need(expected.is_empty(), "joint_member.complete_uncommitted_repair_inventory_required")
    }
    struct RepairDeadline { unix_ms: u64, remaining: std::time::Duration, started: std::time::Instant }
    impl RepairDeadline {
        fn check(&self) -> Result<()> {
            need(unix_time_ms()? < self.unix_ms && self.started.elapsed() < self.remaining,
                "joint_member.local_repair_deadline_reached_no_new_phase")
        }
    }
    fn validate_local_repair(bound: &Bound, continuation: &Continuation, current: &Value) -> Result<Option<RepairDeadline>> {
        let Some(binding) = &continuation.local_repair else {
            need(!current["files"].as_array().is_some_and(|files| files.iter().any(|file| file["path"].as_str()
                .is_some_and(|name| name.starts_with("attempt-continue-") || name == "attempt-local-repair.json"))),
                "joint_member.previous_local_attempt_requires_separate_repair_intent")?;
            return Ok(None);
        };
        need(binding.intent_id == continuation.id, "joint_member.local_repair_intent_binding_changed")?;
        let intent_bytes = owned_file(&binding.intent_path)?;
        need(hex(&Sha256::digest(&intent_bytes)) == binding.intent_sha256, "joint_member.local_repair_intent_binding_changed")?;
        let intent: Value = serde_json::from_slice(&intent_bytes).map_err(|_| "joint_member.local_repair_material_invalid")?;
        need(intent["schema_version"] == 1 && intent["kind"] == "original_third_uncommitted_local_repair_intent_v1"
            && intent["intent_id"] == binding.intent_id && intent["maximum_duration_ms"] == 120000
            && intent["execution_clock_started"] == false && intent["previous_attempt_failed_not_reclassified"] == true
            && intent["old_fifteen_minute_deadline_extended"] == false && intent["remote_stages_authorized"] == false
            && intent["automatic_retry_authorized"] == false
            && intent["possible_protected_store_orphan"] == "unknown_retained_not_enumerated_or_deleted"
            && intent["import_phase"] == "previously_attempted_failed_public_transaction_not_committed"
            && intent["unissued_local_phases"] == json!(["normal_add_source"])
            && intent["normal_shutdown_policy"] == "normal_cleanup_of_this_new_local_client",
            "joint_member.explicit_once_local_repair_intent_required")?;
        let predecessor = &intent["predecessor"];
        let old_config = repair_ref(&predecessor["config"])?;
        let previous_id = field(&old_config, "/continuation/id")?;
        need(old_config["root"] == current["fixture_root"]
            && key(Path::new(field(&old_config, "/credentials_path")?)) == key(&bound.config.credentials_path)
            && previous_id.len() == 32 && previous_id != continuation.id,
            "joint_member.closed_local_predecessor_required")?;
        let old_plan = repair_ref(&predecessor["plan"])?; let old_claim = repair_ref(&predecessor["execution_claim"])?;
        let old_report = repair_ref(&predecessor["execution_report"])?;
        need(old_plan["timeout_ms"] == 120000 && old_plan["commands"].is_null()
            && old_claim["stage"] == "continue-local" && old_claim["outcome"] == "unknown_no_replay"
            && old_plan["config_sha256"] == predecessor["config"]["sha256"] && old_claim["config_sha256"] == old_plan["config_sha256"]
            && old_claim["executable_sha256"] == old_plan["executable_sha256"] && old_report["stage"] == "continue-local"
            && old_report["exit_code"] == 2 && old_report["signal"].is_null() && old_report["spawn_error"].is_null()
            && old_report["capture_error"].is_null() && old_report["commands_submitted"] == 0
            && old_report["pending_command_id"].is_null() && old_report["disconnect_requested"] == true
            && old_report["deadline_reached"] == false && old_report["outcome"] == "failed_or_unknown_no_replay"
            && old_report["original_failure_recovered"] == false
            && (old_report["safe_static_codes"] == json!(["client.device_unavailable"])
                || old_report["safe_static_codes"] == json!(["joint_member.normal_local_failure_feedback_saved", "client.device_unavailable"])),
            "joint_member.real_closed_local_failure_required")?;
        let feedback_saved = old_report["safe_static_codes"] == json!(["joint_member.normal_local_failure_feedback_saved", "client.device_unavailable"]);
        let stderr = repair_ref_bytes(&predecessor["stderr"], false)?;
        need(repair_ref_bytes(&predecessor["stdout"], true)?.is_empty()
            && if feedback_saved { matches!(stderr.as_slice(), b"joint_member.normal_local_failure_feedback_saved\nclient.device_unavailable\n"
                | b"joint_member.normal_local_failure_feedback_saved\r\nclient.device_unavailable\r\n") }
                else { matches!(stderr.as_slice(), b"client.device_unavailable\n" | b"client.device_unavailable\r\n") },
            "joint_member.original_raw_local_failure_required")?;
        let summary = &predecessor["summary"];
        let previous_started = summary["attempted_at_unix_ms"].as_u64().ok_or("joint_member.original_failure_clock_required")?;
        let prior_repair = &old_config["continuation"]["local_repair"];
        let previous_deadline = if prior_repair.is_null() { previous_started.checked_add(15 * 60000) } else {
            let binding = &old_claim["local_repair"];
            need(prior_repair["intent_id"] == previous_id && old_plan["local_repair"]["intent_id"] == previous_id
                && old_plan["local_repair"]["intent_sha256"] == prior_repair["intent_sha256"]
                && old_claim["attempted_at_unix_ms"] == previous_started && binding["intent_id"] == previous_id
                && binding["intent_sha256"] == prior_repair["intent_sha256"] && binding["remote_stages_authorized"] == false
                && binding["maximum_duration_ms"] == 120000 && binding["deadline_unix_ms"].as_u64() == previous_started.checked_add(120000)
                && old_report["local_repair"]["intent_id"] == previous_id
                && old_report["local_repair"]["deadline_unix_ms"] == binding["deadline_unix_ms"],
                "joint_member.original_closed_repair_deadline_required")?;
            binding["deadline_unix_ms"].as_u64()
        };
        need(summary["attempted_at"] == old_claim["attempted_at"] && summary["finished_at"] == old_report["finished_at"]
            && summary["failed_pid"] == old_report["owned_pid"] && summary["continuation_id"] == previous_id
            && predecessor["original_deadline_unix_ms"].as_u64() == previous_deadline,
            "joint_member.original_failure_clock_required")?;
        let previous = repair_ref(&predecessor["initial_inspection"])?;
        let prior_claim = repair_ref(&predecessor["fixture_claim"])?; let prior_record = repair_ref(&predecessor["continuation_record"])?;
        need(key(Path::new(field(predecessor, "/fixture_claim/path")?)) == key(&bound.config.root.join(format!("attempt-continue-{previous_id}.json")))
            && key(Path::new(field(predecessor, "/continuation_record/path")?)) == key(&bound.config.root.join(format!("continuation-{previous_id}.json")))
            && prior_claim["operation"] == format!("continue-{previous_id}") && prior_claim["outcome"] == "unknown_no_replay"
            && predecessor["initial_inspection"]["sha256"] == old_config["continuation"]["inspect_sha256"]
            && prior_record["inspect_sha256"] == old_config["continuation"]["inspect_sha256"]
            && prior_record["historical_unknown_reclassified"] == false && prior_record["remote_registration_or_login_issued"] == false,
            "joint_member.original_durable_import_failure_binding_changed")?;
        need(feedback_saved == !predecessor["feedback"].is_null(), "joint_member.original_failure_feedback_required")?;
        if feedback_saved {
            need(key(Path::new(field(predecessor, "/feedback/path")?)) == key(&bound.config.root.join(format!("continuation-{previous_id}-import-failure-feedback.json"))),
                "joint_member.original_failure_feedback_required")?;
            let feedback = repair_ref(&predecessor["feedback"])?;
            let last = feedback["events"].as_array().and_then(|events| events.last()).ok_or("joint_member.original_failure_feedback_required")?;
            need(feedback["secret_backend"] == "windows_credential_manager" && feedback["plaintext_fallback"] == false
                && last["stage"] == "protected_secret_write" && last["outcome"] == "device.secret_store_resource_exhausted",
                "joint_member.original_protected_store_failure_required")?;
        }
        if !predecessor["legacy_repair_claim"].is_null() {
            need(key(Path::new(field(predecessor, "/legacy_repair_claim/path")?)) == key(&bound.config.root.join("attempt-local-repair.json")),
                "joint_member.legacy_local_claim_changed")?;
            let legacy = repair_ref(&predecessor["legacy_repair_claim"])?;
            need(legacy["intent_id"] == previous_id && legacy["kind"] == "once_original_uncommitted_local_repair"
                && legacy["outcome"] == "unknown_no_replay" && legacy["remote_stages_authorized"] == false
                && legacy["execution_claim_path"] == predecessor["execution_claim"]["path"], "joint_member.legacy_local_claim_changed")?;
        }
        validate_repair_inventory(current, &previous, previous_id, predecessor)?;
        let inspected = repair_ref(&intent["inspection"]["document"])?;
        need(inspected == *current && intent["inspection"]["document"]["sha256"] == continuation.inspect_sha256,
            "joint_member.original_inspected_material_changed")?;
        let source = &intent["normal_source"];
        let descriptor = repair_ref(&source["next_descriptor"])?;
        let report = repair_ref(&source["completed_report"])?; let capture = repair_ref(&source["completed_capture"])?;
        let handoff = repair_ref(&source["completed_handoff"])?;
        let current_ref = &source["current_handoff"];
        let current_handoff = repair_ref(current_ref)?;
        need(key(Path::new(field(source, "/next_descriptor/path")?)) == key(&bound.config.host_descriptor)
            && key(Path::new(field(current_ref, "/path")?)) == key(&bound.config.host_handoff) && current_handoff == bound.handoff
            && descriptor["build_id"] == current_handoff["build_id"] && descriptor["manifest_sha256"] == current_handoff["manifest_sha256"]
            && descriptor["identity"]["person_id"] == current_handoff["identity"]["person_id"]
            && key(Path::new(field(&descriptor, "/previous_exit_path")?)) == key(Path::new(field(source, "/completed_report/path")?))
            && key(Path::new(field(&descriptor, "/baseline_path")?)) == key(Path::new(field(source, "/completed_capture/path")?))
            && descriptor["identity"]["person_id"] == handoff["identity"]["person_id"]
            && report["state"] == "exited_normally" && report["process"]["exit"]["code"] == 0
            && report["exit_acknowledgement"]["accepted"] == true && report["normal_close"]["normal_exit_dispatched"] == true
            && report["controller_terminal"]["normal_exit_proven"] == true
            && report["controller_terminal"]["child_exit"]["code"] == 0
            && report["controller_terminal"]["child_exit"]["signal"].is_null()
            && capture["kind"] == "descriptor_control_capture" && capture["state"] == "captured"
            && key(Path::new(field(&capture, "/controller_report_path")?)) == key(Path::new(field(source, "/completed_report/path")?))
            && capture["original_process"] == report["original_process"] && capture["identity"] == descriptor["identity"],
            "joint_member.completed_local_source_lineage_required_not_live_authority")?;
        let claim: Value = read(&binding.execution_claim_path)?;
        need(claim["stage"] == "continue-local" && claim["outcome"] == "unknown_no_replay"
            && claim["config_sha256"] == hex(&Sha256::digest(owned_file(&bound.config_path)?))
            && claim["executable_sha256"] == intent["fixture"]["executable"]["sha256"]
            && claim["local_repair"]["intent_id"] == binding.intent_id && claim["local_repair"]["intent_sha256"] == binding.intent_sha256
            && claim["local_repair"]["maximum_duration_ms"] == 120000 && claim["local_repair"]["remote_stages_authorized"] == false
            && claim["local_repair"]["predecessor_execution_report"] == predecessor["execution_report"]
            && claim["local_repair"]["predecessor_deadline_unix_ms"] == predecessor["original_deadline_unix_ms"],
            "joint_member.actual_once_local_execution_claim_required")?;
        let started = claim["attempted_at_unix_ms"].as_u64().ok_or("joint_member.actual_once_local_execution_claim_required")?;
        let deadline = claim["local_repair"]["deadline_unix_ms"].as_u64().ok_or("joint_member.actual_once_local_execution_claim_required")?;
        let now = unix_time_ms()?;
        need(started.checked_add(120000) == Some(deadline) && started <= now && now < deadline,
            "joint_member.local_repair_deadline_reached_no_new_phase")?;
        Ok(Some(RepairDeadline { unix_ms: deadline, remaining: std::time::Duration::from_millis(deadline - now),
            started: std::time::Instant::now() }))
    }
    fn validate_completed_local_repair(bound: &Bound) -> Result<()> {
        let continuation = bound.config.continuation.as_ref().ok_or("joint_member.completed_local_repair_required")?;
        let binding = continuation.local_repair.as_ref().ok_or("joint_member.completed_local_repair_required")?;
        let claim: Value = read(&binding.execution_claim_path)?;
        let report: Value = read(&binding.execution_claim_path.with_file_name("execution-report.json"))?;
        let result: Value = read(&bound.config.root.join(format!("continuation-{}-result.json", continuation.id)))?;
        let inspection_bytes = owned_file(&continuation.inspect_path)?;
        let inspection: Value = serde_json::from_slice(&inspection_bytes).map_err(|_| "joint_member.original_inspection_invalid")?;
        let current_bytes = owned_file(&bound.config_path)?;
        let root = binding.execution_claim_path.parent().and_then(Path::parent).ok_or("joint_member.original_config_unavailable")?;
        let original_bytes = owned_file(&root.join("continuation-config.json"))?;
        let mut original: Value = serde_json::from_slice(&original_bytes).map_err(|_| "joint_member.original_config_unavailable")?;
        let mut current: Value = serde_json::from_slice(&current_bytes).map_err(|_| "joint_member.original_config_unavailable")?;
        for name in ["host_handoff", "host_descriptor", "host_guard_proof"] {
            original.as_object_mut().ok_or("joint_member.original_config_unavailable")?.remove(name);
            current.as_object_mut().ok_or("joint_member.original_config_unavailable")?.remove(name);
        }
        need(original == current, "joint_member.normal_host_rebind_must_preserve_original_member_config")?;
        let config_sha256 = hex(&Sha256::digest(&original_bytes));
        let original = identity(bound)?; let device = registered_device(bound, &original)?;
        let started = claim["attempted_at_unix_ms"].as_u64().ok_or("joint_member.completed_local_repair_required")?;
        let deadline = claim["local_repair"]["deadline_unix_ms"].as_u64().ok_or("joint_member.completed_local_repair_required")?;
        need(continuation.id == binding.intent_id && hex(&Sha256::digest(&inspection_bytes)) == continuation.inspect_sha256
            && inspection["identity_sha256"] == continuation.original_identity_sha256
            && inspection["prepare_claim_sha256"] == continuation.original_prepare_claim_sha256
            && claim["stage"] == "continue-local" && claim["outcome"] == "unknown_no_replay"
            && claim["config_sha256"] == config_sha256
            && claim["local_repair"]["intent_id"] == continuation.id && claim["local_repair"]["intent_sha256"] == binding.intent_sha256
            && claim["local_repair"]["remote_stages_authorized"] == false && started.checked_add(120000) == Some(deadline)
            && report["stage"] == "continue-local" && report["outcome"] == "succeeded" && report["exit_code"] == 0
            && report["signal"].is_null() && report["spawn_error"].is_null() && report["capture_error"].is_null()
            && report["commands_submitted"] == 0 && report["pending_command_id"].is_null()
            && report["disconnect_requested"] == true && report["deadline_reached"] == false
            && report["local_repair"]["intent_id"] == continuation.id && report["local_repair"]["deadline_unix_ms"] == deadline
            && result["state"] == "missing_local_stages_completed_original_identity_preserved"
            && result["original_prepare_unknown_preserved"] == true && result["registration_or_login_issued"] == false
            && result["separate_local_repair"] == true && result["person_id"] == inspection["person_id"]
            && result["person_id"] == original.identity().person_id().as_str()
            && result["device_id"] == device.license().device_id().as_str() && result["workspace_id"] == bound.license.claims.workspace_id
            && key(Path::new(field(&result, "/local_repair_execution_claim_path")?)) == key(&binding.execution_claim_path)
            && result["local_repair_deadline_unix_ms"] == deadline
            && result["completed_at_unix_ms"].as_u64().is_some_and(|time| started <= time && time <= deadline),
            "joint_member.completed_local_repair_required_before_normal_remote_stage")
    }
    fn continue_local(bound: &Bound) -> Result<()> {
        let continuation = bound.config.continuation.as_ref().ok_or("joint_member.explicit_continuation_proof_required")?;
        let bytes = owned_file(&continuation.inspect_path)?;
        need(hex(&Sha256::digest(&bytes)) == continuation.inspect_sha256, "joint_member.original_inspection_hash_changed")?;
        let saved: Value = serde_json::from_slice(&bytes).map_err(|_| "joint_member.original_inspection_invalid")?;
        let current = inspect(bound)?;
        need(current == saved && current["identity_sha256"] == continuation.original_identity_sha256
            && current["prepare_claim_sha256"] == continuation.original_prepare_claim_sha256,
            "joint_member.original_inspected_material_changed")?;
        need(current["remote_attempt_observed"] == false, "joint_member.remote_attempt_requires_original_status_or_receipt_not_continue")?;
        let stage = field(&current, "/local_stage")?;
        let source_missing = current["source_stage"] == "missing";
        need(stage == "original_package_only_normal_import_not_committed" || source_missing,
            "joint_member.no_missing_local_stage_to_continue")?;
        let repair_deadline = validate_local_repair(bound, continuation, &current)?;
        if let Some(deadline) = &repair_deadline { deadline.check()?; }
        claim(bound, &format!("continue-{}", continuation.id))?;
        create(&bound.config.root.join(format!("continuation-{}.json", continuation.id)), &json!({"schema_version":1,
            "kind":"local_only_continuation_of_original_unknown","original_inspect_path":continuation.inspect_path,
            "inspect_sha256":continuation.inspect_sha256,"original_prepare_claim_sha256":continuation.original_prepare_claim_sha256,
            "original_identity_sha256":continuation.original_identity_sha256,"historical_unknown_reclassified":false,
            "remote_registration_or_login_issued":false,"separate_local_repair":continuation.local_repair.is_some()}))?;
        if let Some(deadline) = &repair_deadline { deadline.check()?; }
        let client = ScopedClient::open(&bound.config.root.join("client-data"))?;
        let secret = SecretInput::from_utf8(bound.credentials.identity_passphrase.clone()).map_err(|_| "joint_member.synthetic_secret_invalid")?;
        let scope_epoch = client.snapshot()?.scope_epoch;
        if let Some(deadline) = &repair_deadline { deadline.check()?; }
        let (result, phase) = if stage == "original_package_only_normal_import_not_committed" {
            (client.import_identity(&scope_epoch, &bound.config.root.join("new-member.yid"),
                &bound.credentials.identity_account, secret, "Synthetic ordinary third member"), LocalIdentityPhase::Import)
        } else {
            (client.unlock_identity(&scope_epoch, field(&current, "/person_id")?, secret), LocalIdentityPhase::Unlock)
        };
        preserve_local_failure_feedback(result, &bound.config.root, &continuation.id, phase,
            |selected| client.export_feedback_to_selected_file(selected))?;
        if let Some(deadline) = &repair_deadline { deadline.check()?; }
        if source_missing {
            let scope_epoch = client.snapshot()?.scope_epoch;
            if let Some(deadline) = &repair_deadline { deadline.check()?; }
            let workspace = client.add_source(&scope_epoch, &bound.invitation)?;
            need(workspace == bound.license.claims.workspace_id, "joint_member.source_scope_changed")?;
        }
        let identity = identity(bound)?; let device = registered_device(bound, &identity)?;
        need(current["device_id"].is_null() || current["device_id"] == device.license().device_id().as_str(),
            "joint_member.original_device_changed")?;
        client.shutdown_once()?;
        if let Some(deadline) = &repair_deadline { deadline.check()?; }
        create(&bound.config.root.join(format!("continuation-{}-result.json", continuation.id)), &json!({"schema_version":1,
            "state":"missing_local_stages_completed_original_identity_preserved","person_id":identity.identity().person_id().as_str(),
            "device_id":device.license().device_id().as_str(),"workspace_id":bound.license.claims.workspace_id,
            "original_prepare_unknown_preserved":true,"registration_or_login_issued":false,
            "separate_local_repair":continuation.local_repair.is_some(),
            "local_repair_deadline_unix_ms":repair_deadline.as_ref().map(|deadline| deadline.unix_ms),
            "local_repair_execution_claim_path":continuation.local_repair.as_ref().map(|repair| &repair.execution_claim_path),
            "completed_at_unix_ms":unix_time_ms()?}))
    }
    fn prepare(bound: &Bound) -> Result<()> {
        fs::create_dir(&bound.config.root).map_err(|_| "joint_member.new_root_required")?;
        claim(bound, "prepare")?;
        let packages = FormalIdentityPackageService::new();
        let mut created = packages.create_at_path(&bound.config.root.join("new-member.yid"), &bound.credentials.identity_account,
            &bound.config.display_name, &SecretInput::from_utf8(bound.credentials.identity_passphrase.clone())
                .map_err(|_| "joint_member.synthetic_secret_invalid")?, unix_time_ms()?)
            .map_err(|_| "joint_member.normal_identity_creation_failed")?;
        let bytes = owned_file(&bound.config.root.join("new-member.yid"))?;
        let mut backup = OpenOptions::new().write(true).create_new(true).open(bound.config.root.join("new-member-backup.yid"))
            .map_err(|_| "joint_member.backup_create_failed")?;
        backup.write_all(&bytes).and_then(|()| backup.sync_all()).map_err(|_| "joint_member.backup_write_failed")?;
        need(owned_file(&bound.config.root.join("new-member-backup.yid"))? == bytes, "joint_member.backup_readback_failed")?;
        created.confirm_backup();
        need(created.identity().person_id().as_str() != field(&bound.handoff, "/identity/person_id")?, "joint_member.host_identity_reuse_refused")?;
        let client = ScopedClient::open(&bound.config.root.join("client-data"))?;
        client.import_identity(&client.snapshot()?.scope_epoch, &bound.config.root.join("new-member.yid"), &bound.credentials.identity_account,
            SecretInput::from_utf8(bound.credentials.identity_passphrase.clone()).map_err(|_| "joint_member.synthetic_secret_invalid")?,
            "Synthetic ordinary third member")?;
        let unlocked = identity(bound)?; let device = registered_device(bound, &unlocked)?;
        need(device.license().device_id().as_str() != field(&bound.handoff, "/identity/device_id")?, "joint_member.host_device_reuse_refused")?;
        let workspace = client.add_source(&client.snapshot()?.scope_epoch, &bound.invitation)?;
        need(workspace == bound.license.claims.workspace_id, "joint_member.source_scope_changed")?;
        client.shutdown_once()?;
        create(&bound.config.root.join("prepare-result.json"), &json!({"schema_version":1,"state":"prepared_normal_new_identity_and_device",
            "person_id":unlocked.identity().person_id().as_str(),"device_id":device.license().device_id().as_str(),
            "workspace_id":workspace,"copied_host_or_phone_identity":false,"protected_store":"SystemProtectedSecretStore"}))
    }
    fn policy(bound: &Bound) -> Result<ServerRegistrationPolicy> {
        let pinned = verify_server_license(&bound.license, unix_time_ms()?).map_err(|_| "joint_member.original_tls_license_invalid")?;
        let tls = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).map_err(|_| "joint_member.tls_configuration_failed")?;
        let mut connection = tls.connect_candidates(&bound.license.claims.candidate_addresses).map_err(|_| "joint_member.tls_connect_failed")?;
        let response = exchange(&mut connection, RemoteWireRequest::RegistrationPolicyGet { request: Box::new(RemoteRegistrationPolicyGet {
            server_id: bound.license.claims.server_id.clone(), workspace_id: bound.license.claims.workspace_id.clone() }) })
            .map_err(|_| "joint_member.policy_read_failed_or_unknown")?;
        let RemoteWireResponse::RegistrationPolicy { policy } = response else { return Err("joint_member.policy_response_invalid"); };
        policy.validate().map_err(|_| "joint_member.policy_response_invalid")?;
        need(policy.workspace_id == bound.license.claims.workspace_id, "joint_member.policy_scope_changed")?;
        Ok(*policy)
    }
    fn registration_file(reference: &RegistrationFile) -> Result<Value> {
        let bytes = owned_file(&reference.path)?;
        need(reference.path.is_absolute() && hex(&Sha256::digest(&bytes)) == reference.sha256,
            "joint_member.registration_observation_changed")?;
        serde_json::from_slice(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes))
            .map_err(|_| "joint_member.registration_observation_invalid")
    }
    fn latest_registration_claim(root: &Path) -> Result<PathBuf> {
        let mut paths = vec![root.join("attempt-registration-submit.json")];
        match fs::read_dir(root.join("registration-attempts")) {
            Ok(entries) => for entry in entries {
                let entry = entry.map_err(|_| "joint_member.registration_attempt_unavailable")?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let kind = entry.file_type().map_err(|_| "joint_member.registration_attempt_unavailable")?;
                need(kind.is_dir() && !kind.is_symlink() && name.len() == 32
                    && name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                    "joint_member.ordinary_registration_attempt_required")?;
                paths.push(entry.path().join("attempt-registration-submit.json"));
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err("joint_member.registration_attempt_unavailable"),
        }
        let mut latest: Option<(u64, PathBuf)> = None;
        for path in paths {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err("joint_member.registration_attempt_unavailable"), Ok(_) => {},
            }
            let value: Value = read(&path)?;
            let time = value["attempted_at_unix_ms"].as_u64().ok_or("joint_member.registration_claim_invalid")?;
            need(value["operation"] == "registration-submit" && latest.as_ref().is_none_or(|(old, _)| *old != time),
                "joint_member.registration_claim_invalid")?;
            if latest.as_ref().is_none_or(|(old, _)| time > *old) { latest = Some((time, path)); }
        }
        latest.map(|(_, path)| path).ok_or("joint_member.original_registration_claim_missing")
    }
    fn registration_root(bound: &Bound, attempt: Option<&RegistrationAttempt>) -> Result<PathBuf> {
        let Some(attempt) = attempt else { return Ok(bound.config.root.clone()); };
        need(attempt.id.len() == 32 && attempt.id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "joint_member.explicit_registration_attempt_required")?;
        let claim = registration_file(&attempt.previous_claim)?; let receipt = registration_file(&attempt.previous_receipt)?;
        let observation = registration_file(&attempt.observation)?;
        let snapshot = if observation["kind"] == "descriptor_control_capture" && observation["state"] == "captured" {
            &observation["baseline"]["server"]
        } else { &observation };
        let previous = attempt.previous_claim.path.parent().ok_or("joint_member.original_registration_claim_missing")?;
        need(key(&attempt.previous_receipt.path) == key(&previous.join("registration-receipt.json"))
            && key(&attempt.previous_claim.path) == key(&previous.join("attempt-registration-submit.json"))
            && key(&latest_registration_claim(&bound.config.root)?) == key(&attempt.previous_claim.path),
            "joint_member.latest_dispatched_registration_must_be_observed_no_replay")?;
        let observed = snapshot["refreshed_at_unix_ms"].as_u64().ok_or("joint_member.native_application_expiry_required")?;
        let attempted = claim["attempted_at_unix_ms"].as_u64().ok_or("joint_member.native_application_expiry_required")?;
        let rows: Vec<_> = snapshot["pending_applications"].as_array().ok_or("joint_member.native_application_expiry_required")?
            .iter().filter(|row| row["application_id"] == receipt["application_id"]).collect();
        need(rows.len() == 1, "joint_member.native_application_expiry_required")?;
        let submitted = rows[0]["submitted_at_unix_ms"].as_u64().ok_or("joint_member.native_application_expiry_required")?;
        let expires = rows[0]["expires_at_unix_ms"].as_u64().ok_or("joint_member.native_application_expiry_required")?;
        need(snapshot["initialized"] == true && snapshot["stale"] == false
            && snapshot["server_id"] == bound.license.claims.server_id && snapshot["workspace_id"] == bound.license.claims.workspace_id
            && claim["operation"] == "registration-submit" && claim["workspace_id"] == bound.license.claims.workspace_id
            && receipt["schema_version"] == 1 && receipt["status"] == "pending_review"
            && receipt["application_id"].as_str().is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
            && (rows[0]["status"] == "pending_review" || rows[0]["status"] == "expired")
            && submitted <= attempted && attempted <= observed && submitted < expires && expires <= observed && observed < unix_time_ms()?,
            "joint_member.native_application_expiry_required")?;
        let parent = bound.config.root.join("registration-attempts");
        fs::create_dir_all(&parent).map_err(|_| "joint_member.registration_attempt_unavailable")?;
        let metadata = fs::symlink_metadata(&parent).map_err(|_| "joint_member.registration_attempt_unavailable")?;
        need(metadata.is_dir() && !metadata.file_type().is_symlink()
            && key(&fs::canonicalize(&parent).map_err(|_| "joint_member.registration_attempt_unavailable")?) == key(&parent),
            "joint_member.ordinary_registration_attempt_required")?;
        let root = parent.join(&attempt.id);
        fs::create_dir(&root).map_err(|_| "joint_member.registration_attempt_exists_no_replay")?;
        Ok(root)
    }
    fn register(bound: &Bound, attempt: Option<&RegistrationAttempt>) -> Result<()> {
        let root = registration_root(bound, attempt)?;
        let current_policy = policy(bound)?;
        need(!current_policy.password_required || bound.credentials.join_password.is_some(), "joint_member.normal_join_password_required")?;
        let identity = identity(bound)?; let device = registered_device(bound, &identity)?; let now = unix_time_ms()?;
        let expires = now.saturating_add(15 * 60 * 1000);
        let application_nonce = match attempt { Some(value) => value.id.clone(), None => random_hex::<16>()? };
        let mut answers = bound.config.registration_answers.clone();
        answers.sort_by(|left, right| left.field_id.cmp(&right.field_id));
        let claims = ServerRegistrationApplicationClaims { schema_version: SERVER_REGISTRATION_SCHEMA_VERSION,
            application_nonce: application_nonce.clone(), server_id: bound.license.claims.server_id.clone(),
            workspace_id: bound.license.claims.workspace_id.clone(), account_name: Some(bound.credentials.server_account.clone()),
            person_id: identity.identity().person_id().as_str().into(), identity_public_key: hex(identity.identity().identity_public_key().as_bytes()),
            display_name: bound.config.display_name.clone(), device_id: device.license().device_id().as_str().into(),
            device_public_key: hex(device.license().device_public_key().as_bytes()), device_name: device.license().device_name().into(),
            device_type: ServerRegistrationDeviceType::Desktop,
            device_license_base64: Base64UrlUnpadded::encode_string(&device.license().to_bytes().map_err(|_| "joint_member.device_license_invalid")?),
            client_note: None, registration_policy_revision: Some(current_policy.revision), answers,
            submitted_at_unix_ms: now, expires_at_unix_ms: expires };
        claims.validate().map_err(|_| "joint_member.normal_registration_claims_invalid")?;
        let signature = identity.sign_root(&SignatureDomain::new("server.registration").map_err(|_| "joint_member.signature_domain_invalid")?,
            &serde_json::to_vec(&claims).map_err(|_| "joint_member.normal_registration_claims_invalid")?);
        let application = ServerRegistrationApplication { claims, signature: hex(signature.as_bytes()) };
        application.validate().map_err(|_| "joint_member.normal_registration_claims_invalid")?;
        let request = RemoteRegistrationSubmit { application,
            join_password: bound.credentials.join_password.clone().map(RemoteRegistrationSecret::new).transpose().map_err(|_| "joint_member.synthetic_secret_invalid")?,
            account: Some(ServerAccountRegistration { account_name: bound.credentials.server_account.clone(),
                password: RemoteRegistrationSecret::new(bound.credentials.server_password.clone()).map_err(|_| "joint_member.synthetic_secret_invalid")? }) };
        let pinned = verify_server_license(&bound.license, now).map_err(|_| "joint_member.original_tls_license_invalid")?;
        let tls = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).map_err(|_| "joint_member.tls_configuration_failed")?;
        let mut connection = tls.connect_candidates(&bound.license.claims.candidate_addresses).map_err(|_| "joint_member.tls_connect_failed")?;
        create(&root.join("attempt-registration-submit.json"), &json!({"schema_version":1,"operation":"registration-submit",
            "host_process":bound.handoff["original_process"],"workspace_id":bound.license.claims.workspace_id,
            "attempted_at_unix_ms":unix_time_ms()?,"submitted_at_unix_ms":now,"expires_at_unix_ms":expires,
            "application_nonce":application_nonce,"outcome":"unknown_no_replay"}))?;
        let response = exchange(&mut connection, RemoteWireRequest::RegistrationSubmit { submission: Box::new(request) })
            .map_err(|_| "joint_member.registration_unknown_or_refused_no_replay")?;
        let RemoteWireResponse::RegistrationResult { result } = response else { return Err("joint_member.registration_response_invalid_no_replay"); };
        let pending_account_id = result.account_grant.as_ref().map(|grant| grant.member_id.as_str());
        create(&root.join("registration-receipt.json"), &json!({"schema_version":1,"status":result.status,
            "application_id":result.application_id,"grant_present":result.account_grant.is_some(),
            "pending_account_id":pending_account_id,
            "submitted_at_unix_ms":now,"expires_at_unix_ms":expires,
            "grant_commit":"not_persisted_normal_password_login_after_approval"}))?;
        create(&root.join("registration-result.json"), &json!({"schema_version":1,"status":result.status,
            "application_id":result.application_id,"pending_account_id":pending_account_id,
            "submitted_at_unix_ms":now,"expires_at_unix_ms":expires,
            "immediate_grant_original_persist_succeeded":false,"pending_grant_persisted":false,
            "authentication_path":"normal_password_login_after_approval"}))
    }
    fn member_card(bound: &Bound, identity: &UnlockedFormalIdentity) -> Result<ServerMemberCard> {
        let directory = bound.config.root.join("client-data/identities").join(identity.identity().person_id().as_str());
        let mut slots = Vec::new();
        for name in ["client-sources-a.json", "client-sources-b.json"] {
            let path = directory.join(name); if !path.exists() { continue; }
            if let Ok(value) = read::<Value>(&path) { slots.push(value); }
        }
        slots.sort_by_key(|value| value["revision"].as_u64().unwrap_or(0));
        let latest = slots.last().ok_or("joint_member.original_source_metadata_missing")?;
        let record = latest["records"].as_array().and_then(|rows| rows.iter().find(|row|
            row["license"]["claims"]["workspace_id"] == bound.license.claims.workspace_id))
            .ok_or("joint_member.original_member_card_missing")?;
        let card: ServerMemberCard = serde_json::from_value(record["member_card"].clone()).map_err(|_| "joint_member.original_member_card_missing")?;
        verify_member_card(&card, &bound.license.claims.server_public_key).map_err(|_| "joint_member.original_member_card_invalid")?;
        let device = registered_device(bound, identity)?;
        need(card.claims.person_id == identity.identity().person_id().as_str() && card.claims.workspace_id == bound.license.claims.workspace_id
            && card.claims.server_id == bound.license.claims.server_id && card.claims.role == ServerMemberRole::Member
            && card.claims.primary_role_id == SERVER_ROLE_MEMBER_ID && card.claims.status == ServerMemberStatus::Active
            && card.claims.expires_at_unix_ms > unix_time_ms()? && card.claims.allowed_devices.iter().any(|claim|
                claim.device_id == device.license().device_id().as_str()
                    && claim.device_public_key == hex(device.license().device_public_key().as_bytes())), "joint_member.active_ordinary_member_only")?;
        Ok(card)
    }
    fn ids(value: &Value, output: &mut Vec<Value>, depth: usize) {
        if depth > 12 || output.len() >= 512 { return; }
        match value {
            Value::Object(fields) => for (name, value) in fields {
                if ["member_id", "message_id", "thread_id", "workspace_id", "mutation_id", "group_id", "thread_sequence", "workspace_event_sequence"].contains(&name.as_str()) {
                    output.push(json!({"field":name,"value":value}));
                } else if ["body_text", "body"].contains(&name.as_str()) && value.is_string() {
                    output.push(json!({"field":"synthetic_body_sha256","value":hex(&Sha256::digest(value.as_str().unwrap_or("").as_bytes()))}));
                } else { ids(value, output, depth + 1); }
            },
            Value::Array(rows) => for row in rows { ids(row, output, depth + 1); }, _ => {}
        }
    }
    fn guard_capture_id(proof: &Path, host_root: &Path) -> Result<Option<String>> {
        let capture = proof.parent().and_then(Path::file_name).and_then(|name| name.to_str()).ok_or("joint_member.current_no_route_proof_required")?;
        let normal = host_root.join("synthetic-host");
        let direct = proof.parent().is_some_and(|path| key(path) == key(&normal));
        let named = capture.strip_prefix("capture-").is_some_and(|suffix| !suffix.is_empty() && suffix.len() <= 32
            && suffix.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()));
        need(proof.file_name().is_some_and(|name| name == "original-binding.json") && (direct || named
            && proof.parent().and_then(Path::parent).is_some_and(|path| key(path) == key(&normal))),
            "joint_member.current_no_route_proof_required")?;
        Ok(if direct { None } else { Some(capture.to_owned()) })
    }
    fn live_guard(bound: &Bound, mutation_id: &str) -> Result<()> {
        let proof = bound.config.host_guard_proof.as_ref().ok_or("joint_member.live_host_synthetic_guard_required_before_send")?;
        let capture = guard_capture_id(proof, Path::new(field(&bound.handoff, "/root")?))?;
        let mut guard = bound.host_control.command(&bound.config.node_executable, HostBroker::SyntheticGuard)?;
        guard.args(["--assert-no-route", "--descriptor"]).arg(&bound.config.host_descriptor).arg("--handoff").arg(&bound.config.host_handoff);
        if let Some(capture) = capture { guard.arg("--capture-id").arg(capture); }
        let result = guard.arg("--original-binding-proof").arg(proof)
            .arg("--evidence-id").arg(mutation_id).arg("--execute-reviewed-synthetic-host")
            .output().map_err(|_| "joint_member.live_host_guard_unavailable")?;
        need(result.status.success(), "joint_member.live_host_guard_refused_no_send")?;
        let proof: Value = serde_json::from_slice(&result.stdout).map_err(|_| "joint_member.live_host_guard_invalid")?;
        need(proof["state"] == "no_route_guard_confirmed" && proof["evidence_class"] == "NO_HOST_MODEL_ROUTE_REAL_AUTHENTICATED_TRANSPORT",
            "joint_member.live_host_guard_invalid")
    }
    fn public_thread_projection(value: Value) -> Result<Value> {
        need(value["content_id"] == "server.conversation" && value["action"] == "conversation.threads_list",
            "joint_member.original_thread_response_binding_required")?;
        let page: ServerConversationThreadPage = serde_json::from_value(value["data"]["thread_page"].clone())
            .map_err(|_| "joint_member.original_thread_page_invalid")?;
        page.validate().map_err(|_| "joint_member.original_thread_page_invalid")?;
        Ok(json!({"threads":page.threads.iter().map(|row| json!({"thread_id":row.thread_id,"kind":row.kind,
            "peer_member_id":row.peer_member_id})).collect::<Vec<_>>(),
            "snapshot_workspace_event_sequence":page.snapshot_workspace_event_sequence,
            "next_before_workspace_event_sequence":page.next_before_workspace_event_sequence,
            "next_before_thread_id":page.next_before_thread_id,
            "complete":page.next_before_workspace_event_sequence.is_none() && page.next_before_thread_id.is_none(),
            "projection":"original_authenticated_member_threads_public_fields_no_preview"}))
    }
    fn public_directory_projection(value: Value) -> Result<Value> {
        need(value["content_id"] == "server.conversation" && value["action"] == "conversation.directory",
            "joint_member.original_directory_response_binding_required")?;
        let page: ServerConversationDirectoryPage = serde_json::from_value(value["data"]["directory"].clone())
            .map_err(|_| "joint_member.original_directory_page_invalid")?;
        page.validate().map_err(|_| "joint_member.original_directory_page_invalid")?;
        Ok(json!({"members":page.members.iter().map(|row| json!({"member_id":row.member_id,"display_name":row.display_name,
            "role_id":row.role_id,"is_self":row.is_self})).collect::<Vec<_>>(),
            "next_after_member_id":page.next_after_member_id,"public_history_visibility":page.public_history_visibility,
            "complete":page.next_after_member_id.is_none()}))
    }
    fn run(bound: &Bound, resume: bool) -> Result<()> {
        let client = open(bound)?;
        let selected = selection(&client, &bound.license.claims.workspace_id)?;
        let control = Path::new(field(&bound.handoff, "/root")?).file_name().and_then(|name| name.to_str())
            .ok_or("joint_member.current_control_binding_missing")?;
        if resume {
            need(bound.config.root.join("attempt-normal-login.json").is_file(), "joint_member.original_login_attempt_required_before_refresh")?;
            let original = identity(bound)?; let _ = member_card(bound, &original)?;
            claim(bound, &format!("normal-refresh-{control}"))?;
            client.connect(&selected).map_err(|_| "joint_member.normal_grant_refresh_failed_no_password_fallback")?;
        } else {
            claim(bound, "normal-login")?;
            client.login(&selected, bound.credentials.server_account.clone(), RemoteRegistrationSecret::new(bound.credentials.server_password.clone())
                .map_err(|_| "joint_member.synthetic_secret_invalid")?).map_err(|error| {
                    eprintln!("{}", error.code()); "joint_member.normal_login_failed_or_unknown_no_replay"
                })?;
        }
        let identity = identity(bound)?; let card = member_card(bound, &identity)?;
        let snapshot = client.snapshot()?;
        need(snapshot.sources.iter().any(|source| source.workspace_id == bound.license.claims.workspace_id
            && source.status == ConnectionStatus::Connected && source.conversation_available), "joint_member.real_connected_conversation_required")?;
        create(&bound.config.root.join(format!("normal-connection-{control}.json")), &json!({"schema_version":1,
            "state":"ordinary_member_connected_original_source","member_id":card.claims.member_id,
            "person_id":card.claims.person_id,"workspace_id":card.claims.workspace_id,
            "authentication_path":if resume {"normal_existing_grant_refresh"} else {"normal_password_login"},
            "original_password_login_replayed":false,"host_process":bound.handoff["original_process"]}))?;
        let maintenance = client.start_maintenance_without_receiver_bootstrap_for_fixture()?;
        println!("{}", json!({"state":"ordinary_member_connected","member_id":card.claims.member_id,
            "person_id":card.claims.person_id,"workspace_id":card.claims.workspace_id,"role":"member"}));
        let work = (|| {
            for line in std::io::stdin().lock().lines() {
                let line = line.map_err(|_| "joint_member.stdin_unknown")?;
                if line == "disconnect" { break; }
                let command: Value = serde_json::from_str(&line).map_err(|_| "joint_member.command_schema_invalid")?;
                let id = field(&command, "/id")?; let kind = field(&command, "/kind")?;
                need(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()), "joint_member.request_id_invalid")?;
                claim(bound, id)?;
                let selected = selection(&client, &bound.license.claims.workspace_id)?;
                let mut thread_projection = None;
                let mut directory_projection = None;
                let response = if kind == "read" {
                    let request: ConversationRead = serde_json::from_value(command["request"].clone()).map_err(|_| "joint_member.read_schema_invalid")?;
                    let threads = matches!(&request, ConversationRead::Threads { .. });
                    let directory = matches!(&request, ConversationRead::Directory { .. });
                    let response = client.conversation_read(&selected, request).map_err(|_| "joint_member.read_failed_or_unknown_no_replay")?;
                    if threads { thread_projection = Some(public_thread_projection(serde_json::to_value(&response)
                        .map_err(|_| "joint_member.response_invalid")?)?); }
                    if directory { directory_projection = Some(public_directory_projection(serde_json::to_value(&response)
                        .map_err(|_| "joint_member.response_invalid")?)?); }
                    response
                } else if kind == "mutate" {
                    let request: ConversationMutation = serde_json::from_value(command["request"].clone()).map_err(|_| "joint_member.mutation_schema_invalid")?;
                    let request_path = bound.config.root.join(format!("request-{id}.json")); create(&request_path, &command["request"])?;
                    if let ConversationMutation::Send { mutation_id, .. } = &request { live_guard(bound, mutation_id)?; }
                    client.conversation_mutate(&selected, request).map_err(|_| "joint_member.mutation_failed_or_unknown_no_replay")?
                } else { return Err("joint_member.only_typed_read_or_mutate_allowed"); };
                let mut safe_ids = Vec::new(); ids(&serde_json::to_value(response).map_err(|_| "joint_member.response_invalid")?, &mut safe_ids, 0);
                let mut receipt = json!({"id":id,"state":"succeeded","safe_correlations":safe_ids});
                let authenticated_projection = thread_projection.is_some() || directory_projection.is_some();
                if let Some(page) = thread_projection {
                    receipt["public_threads"] = page;
                }
                if let Some(page) = directory_projection { receipt["public_directory"] = page; }
                if authenticated_projection {
                    receipt["authenticated_source"] = json!({"server_id":bound.license.claims.server_id,
                        "workspace_id":card.claims.workspace_id,"member_id":card.claims.member_id,
                        "person_id":card.claims.person_id});
                }
                create(&bound.config.root.join(format!("response-{id}.json")), &receipt)?; println!("{receipt}");
            }
            Ok(())
        })();
        let disconnected = selection(&client, &bound.license.claims.workspace_id)
            .and_then(|selected| client.disconnect(&selected)).map_err(|_| "joint_member.normal_disconnect_unknown");
        maintenance.stop();
        let shutdown = client.shutdown_once();
        work?; disconnected?; shutdown?;
        create(&bound.config.root.join(format!("normal-disconnect-{control}-result.json")), &json!({"state":"disconnected_and_native_work_drained"}))
    }
    fn invocation(args: &[String]) -> Result<(&Path, &str, &Path, Option<RegistrationAttempt>)> {
        need([6, 8].contains(&args.len()) && args[0] == "--config" && args[2] == "--stage" && args[4] == "--workspace",
            "joint_member.explicit_config_stage_and_workspace_required")?;
        let stage = args[3].as_str();
        need(["prepare", "inspect", "continue-local", "policy", "register", "run", "resume-run"].contains(&stage),
            "joint_member.fixed_stage_required")?;
        let attempt = if args.len() == 8 {
            need(stage == "register" && args[6] == "--registration-attempt", "joint_member.registration_attempt_only_register")?;
            Some(serde_json::from_str(&args[7]).map_err(|_| "joint_member.explicit_registration_attempt_required")?)
        } else { None };
        Ok((Path::new(&args[1]), stage, Path::new(&args[5]), attempt))
    }
    pub fn main() -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let (config, stage, workspace, attempt) = invocation(&args)?;
        let bound = bound(config, stage, HostControl::from_workspace(workspace)?)?;
        match stage {
            "prepare" => prepare(&bound),
            "inspect" => { println!("{}", inspect(&bound)?); Ok(()) },
            "continue-local" => continue_local(&bound),
            "policy" => { let value = policy(&bound)?; create(&bound.config.root.join("normal-registration-policy.json"), &json!(value)) },
            "register" => register(&bound, attempt.as_ref()),
            "run" => run(&bound, false), "resume-run" => run(&bound, true),
            _ => Err("joint_member.fixed_stage_required"),
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn invocation_requires_workspace_before_inspection_and_keeps_registration_attempt_scoped() {
            let mut args = ["--config", "fixture.json", "--stage", "inspect"].map(str::to_owned).to_vec();
            assert_eq!(invocation(&args).err(), Some("joint_member.explicit_config_stage_and_workspace_required"));
            args.extend(["--workspace", "R:/checkout"].map(str::to_owned));
            let (config, stage, workspace, attempt) = invocation(&args).unwrap();
            assert_eq!((config, stage, workspace), (Path::new("fixture.json"), "inspect", Path::new("R:/checkout")));
            assert!(attempt.is_none());
            args.extend(["--registration-attempt", r#"{"id":"attempt","previous_claim":{"path":"claim","sha256":"value"},"previous_receipt":{"path":"receipt","sha256":"value"},"observation":{"path":"observation","sha256":"value"}}"#].map(str::to_owned));
            assert_eq!(invocation(&args).err(), Some("joint_member.registration_attempt_only_register"));
            args[3] = "register".into();
            assert_eq!(invocation(&args).unwrap().3.unwrap().id, "attempt");
        }
        #[test]
        fn workspace_binding_keeps_exact_session_parent_in_the_compiled_checkout() {
            let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
            let control = HostControl::from_workspace(checkout).unwrap();
            let sessions = checkout.join(HOST_SCENE).join("android-host-sessions");
            assert!(control.owns_session(&sessions.join("run-unit")));
            assert!(!control.owns_session(&sessions.join("nested/run-unit")));
            assert!(!control.owns_session(&checkout.join("unrelated/run-unit")));
            for other in [Path::new("relative").to_path_buf(), checkout.join("unrelated")] {
                assert_eq!(HostControl::from_workspace(&other).err(), Some("joint_member.explicit_compiled_workspace_required"));
            }
        }
        #[test]
        fn local_controller_command_never_falls_back_to_another_checkout_or_package() {
            let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
            let workspace = temp.join(format!("yichen-third-control-{}", random_hex::<16>().unwrap()));
            fs::create_dir(&workspace).unwrap();
            let scene = workspace.join(HOST_SCENE);
            fs::create_dir_all(&scene).unwrap();
            let node = workspace.join("node.exe");
            let mut control = HostControl { workspace: workspace.clone(), playwright: None };
            assert_eq!(control.command(&node, HostBroker::Admission).err(), Some("joint_member.explicit_YICHEN_PLAYWRIGHT_PACKAGE_required"));
            let playwright = workspace.join("node_modules/playwright").into_os_string();
            control.playwright = Some(playwright.clone());
            assert_eq!(control.command(&node, HostBroker::Admission).err(), Some("joint_member.local_host_controller_unavailable"));
            for (broker, file) in [(HostBroker::Admission, "descriptor-control-admission.mjs"),
                (HostBroker::SyntheticGuard, "descriptor-synthetic-host.mjs")] {
                let script = scene.join(file);
                fs::write(&script, "// Synthetic command-construction fixture; never launched.\n").unwrap();
                let command = control.command(&node, broker).unwrap();
                assert_eq!(command.get_program(), node.as_os_str());
                assert_eq!(command.get_current_dir(), Some(workspace.as_path()));
                assert_eq!(command.get_args().collect::<Vec<_>>(), vec![script.as_os_str()]);
                assert!(command.get_envs().any(|(key, value)| key == PLAYWRIGHT_PACKAGE && value == Some(playwright.as_os_str())));
                fs::remove_file(script).unwrap();
            }
            fs::remove_dir(scene).unwrap();
            fs::remove_dir(workspace.join(".validation")).unwrap();
            fs::remove_dir(workspace).unwrap();
        }
        #[test]
        fn uncommitted_only_public_device_refusal_never_calls_the_protected_store_loader() {
            let loads = Cell::new(0);
            let result = inspect_committed_device(true, true, || { loads.set(loads.get() + 1); Ok("device") });
            assert_eq!(result, Err("joint_member.public_commit_refuses_uncommitted_only_inspection"));
            assert_eq!(loads.get(), 0);
            assert_eq!(inspect_committed_device(true, false, || { loads.set(loads.get() + 1); Ok("device") }), Ok(None));
            assert_eq!(loads.get(), 0);
            assert_eq!(inspect_committed_device(false, true, || { loads.set(loads.get() + 1); Ok("device") }), Ok(Some("device")));
            assert_eq!(loads.get(), 1);
        }
        #[test]
        fn local_repair_inventory_is_complete_and_rejects_any_second_claim_feedback_or_public_commit() {
            let id = "c".repeat(32); let identity_sha = "a".repeat(64); let prepare_sha = "b".repeat(64);
            let predecessor = json!({"fixture_claim":{"sha256":"d".repeat(64)},"continuation_record":{"sha256":"e".repeat(64)}});
            let current = json!({"fixture_root":"unit-only-original","person_id":"f".repeat(64),"identity_account":"joint-third-unit",
                "identity_sha256":identity_sha,"prepare_claim_sha256":prepare_sha,
                "inventory_complete":true,"ordinary_root_confirmed":true,"remote_client_opened":false,
                "protected_store_accessed":false,
                "registry_recovered_or_locked":false,"files_created_or_changed":false,"remote_attempt_observed":false,
                "local_stage":"original_package_only_normal_import_not_committed","device_id":null,"source_stage":"missing",
                "missing_device_secure_store":"not_enumerable_without_original_public_device_material_not_claimed_absent",
                "directories":["client-data","client-data/identities","client-data/workspaces"],"files":[
                    {"path":"new-member.yid","bytes":1188,"sha256":identity_sha},
                    {"path":"new-member-backup.yid","bytes":1188,"sha256":identity_sha},
                    {"path":"attempt-prepare.json","bytes":350,"sha256":prepare_sha},
                    {"path":"client-data/identities/catalog.json.mutation.lock","bytes":0,"sha256":hex(&Sha256::digest(b""))},
                    {"path":format!("attempt-continue-{id}.json"),"bytes":384,"sha256":"d".repeat(64)},
                    {"path":format!("continuation-{id}.json"),"bytes":605,"sha256":"e".repeat(64)}]});
            assert!(validate_repair_inventory(&current, &current, &id, &predecessor).is_ok());
            for name in ["attempt-local-repair.json", "continuation-new-import-failure-feedback.json", "attempt-registration-submit.json",
                "client-data/identities/catalog.json", "client-data/identities/person/current.ydevice"] {
                let mut changed = current.clone(); changed["files"].as_array_mut().unwrap().push(json!({"path":name,"bytes":1,"sha256":"0".repeat(64)}));
                assert!(validate_repair_inventory(&changed, &current, &id, &predecessor).is_err());
            }
            let mut changed = current.clone(); changed["directories"].as_array_mut().unwrap().push(json!("client-data/identities/empty-person"));
            assert!(validate_repair_inventory(&changed, &current, &id, &predecessor).is_err());
            let mut changed = current.clone(); changed["files"][0] = changed["files"][1].clone();
            assert!(validate_repair_inventory(&changed, &current, &id, &predecessor).is_err());
        }
        #[test]
        fn local_repair_checks_both_absolute_and_monotonic_limits_before_a_new_phase() {
            let expired = RepairDeadline { unix_ms: 1, remaining: std::time::Duration::from_secs(120), started: std::time::Instant::now() };
            assert!(expired.check().is_err());
            let elapsed = RepairDeadline { unix_ms: unix_time_ms().unwrap() + 120000,
                remaining: std::time::Duration::ZERO, started: std::time::Instant::now() };
            assert!(elapsed.check().is_err());
        }
        #[test]
        fn local_feedback_output_is_closed_to_original_id_and_import_or_unlock() {
            let root = Path::new("R:/synthetic-third-feedback"); let id = "a".repeat(32);
            assert_eq!(local_failure_feedback_path(root, &id, LocalIdentityPhase::Import).unwrap(),
                root.join(format!("continuation-{id}-import-failure-feedback.json")));
            assert_eq!(local_failure_feedback_path(root, &id, LocalIdentityPhase::Unlock).unwrap(),
                root.join(format!("continuation-{id}-unlock-failure-feedback.json")));
            let uppercase = "A".repeat(32); let too_long = "a".repeat(33);
            for invalid in ["../arbitrary", "a", uppercase.as_str(), too_long.as_str()] {
                assert!(local_failure_feedback_path(root, invalid, LocalIdentityPhase::Import).is_err());
            }
        }
        #[test]
        fn local_feedback_export_never_changes_original_error_or_runs_after_success() {
            let root = Path::new("R:/synthetic-third-feedback"); let id = "a".repeat(32); let calls = Cell::new(0);
            for export_result in [Ok(()), Err("client.feedback_save_failed")] {
                assert_eq!(preserve_local_failure_feedback(Err("client.device_unavailable"), root, &id, LocalIdentityPhase::Import,
                    |path| { calls.set(calls.get() + 1); assert_eq!(path.parent(), Some(root)); export_result }), Err("client.device_unavailable"));
            }
            assert_eq!(calls.get(), 2);
            preserve_local_failure_feedback(Ok(()), root, &id, LocalIdentityPhase::Unlock,
                |_| panic!("successful local work must not export failure feedback")).unwrap();
            assert_eq!(preserve_local_failure_feedback(Err("client.device_unavailable"), root, "../outside", LocalIdentityPhase::Import,
                |_| panic!("invalid fixed path must never reach exporter")), Err("client.device_unavailable"));
        }
        #[test]
        fn real_normal_import_exports_static_device_kind_without_committing_identity_or_using_system_secrets() {
            use std::sync::Arc;
            use yichen_identity::{ProtectedSecretStoreError, ProtectedSecretStoreErrorKind as Kind};
            struct FailingDeviceStore(Kind);
            impl ProtectedSecretStore for FailingDeviceStore {
                fn store_new(&self, _: &ProtectedSecretRef, _: &SecretBytes) -> std::result::Result<(), ProtectedSecretStoreError> {
                    Err(ProtectedSecretStoreError::new(self.0))
                }
                fn load(&self, _: &ProtectedSecretRef) -> std::result::Result<SecretBytes, ProtectedSecretStoreError> {
                    panic!("failed create must not load an existing secret")
                }
                fn delete(&self, _: &ProtectedSecretRef) -> std::result::Result<(), ProtectedSecretStoreError> {
                    panic!("failed create must not delete an unknown secret")
                }
            }
            struct NoAccounts;
            impl AccountGrantStore for NoAccounts {
                fn load(&self, _: &ProtectedSecretRef) -> Result<Option<SecretBytes>> { panic!("local import has no account authentication") }
                fn replace(&self, _: &ProtectedSecretRef, _: &SecretBytes) -> Result<()> { panic!("local import has no account write") }
                fn delete(&self, _: &ProtectedSecretRef) -> Result<()> { panic!("local import has no account deletion") }
            }
            for (kind, outcome) in [(Kind::Unavailable, "device.secret_store_unavailable"),
                (Kind::ResourceExhausted, "device.secret_store_resource_exhausted")] {
                let temporary = fs::canonicalize(std::env::temp_dir()).unwrap();
                let root = temporary.join(format!("yichen-third-feedback-{}", random_hex::<16>().unwrap()));
                fs::create_dir(&root).unwrap();
                let package = root.join("unit-only.yid"); let account = "joint.feedback.unit";
                let passphrase = || SecretInput::from_utf8("UNIT-ONLY-NOT-AN-ORIGINAL-CREDENTIAL".into()).unwrap();
                let mut created = FormalIdentityPackageService::new().create_at_path(&package, account,
                    "Synthetic feedback unit only", &passphrase(), unix_time_ms().unwrap()).unwrap();
                created.confirm_backup(); let person = created.identity().person_id().as_str().to_owned(); drop(created);
                let data = root.join("client-data");
                let client = RemoteClient::with_stores(&data, Arc::new(FailingDeviceStore(kind)), Arc::new(NoAccounts)).unwrap();
                let result = client.import_identity(&client.snapshot().unwrap().scope_epoch, &package, account, passphrase(), "Synthetic feedback unit device");
                let id = "a".repeat(32);
                assert_eq!(preserve_local_failure_feedback(result, &root, &id, LocalIdentityPhase::Import,
                    |path| client.export_feedback_to_selected_file(path)), Err("client.device_unavailable"));
                let feedback = local_failure_feedback_path(&root, &id, LocalIdentityPhase::Import).unwrap();
                let before = fs::read(&feedback).unwrap(); assert!(before.len() <= 65536);
                let value: Value = serde_json::from_slice(&before).unwrap();
                assert_eq!(value["secret_backend"], "injected_store"); assert_eq!(value["plaintext_fallback"], false);
                assert!(value["events"].as_array().unwrap().iter().any(|event|
                    event["stage"] == "protected_secret_write" && event["outcome"] == outcome));
                assert!(!String::from_utf8_lossy(&before).contains("UNIT-ONLY-NOT-AN-ORIGINAL-CREDENTIAL"));
                assert!(!data.join("identities/catalog.json").exists()); assert!(!data.join("identities").join(person).exists());
                assert!(client.export_feedback_to_selected_file(&feedback).is_err()); assert_eq!(fs::read(&feedback).unwrap(), before);
                client.shutdown().unwrap(); drop(client);
                let canonical = fs::canonicalize(&root).unwrap(); assert_eq!(canonical.parent(), Some(temporary.as_path()));
                assert!(canonical.file_name().unwrap().to_string_lossy().starts_with("yichen-third-feedback-"));
                fs::remove_dir_all(canonical).unwrap();
            }
        }
        #[test]
        fn correlation_output_omits_raw_model_body_and_credentials() {
            let mut output = Vec::new();
            ids(&json!({"data":{"member_id":"a".repeat(32),"body_text":"SYNTHETIC_ONLY_BODY",
                "secret":"MUST_NOT_APPEAR","bearer":"MUST_NOT_APPEAR","headers":{"Authorization":"MUST_NOT_APPEAR"}}}), &mut output, 0);
            let text = serde_json::to_string(&output).expect("safe correlation JSON");
            assert!(text.contains("member_id")); assert!(text.contains("synthetic_body_sha256"));
            assert!(!text.contains("SYNTHETIC_ONLY_BODY")); assert!(!text.contains("MUST_NOT_APPEAR"));
        }
        #[test]
        fn typed_conversation_surface_cannot_supply_owner_or_authentication_material() {
            let request = json!({"kind":"send","mutation_id":"a".repeat(32),"target":{"kind":"public_room"},
                "reply_to_message_id":null,"body_text":"SYNTHETIC TRANSPORT"});
            assert!(serde_json::from_value::<ConversationMutation>(request.clone()).is_ok());
            let mut changed=request; changed["role"]=json!("owner");
            assert!(serde_json::from_value::<ConversationMutation>(changed).is_err());
            assert!(serde_json::from_value::<ConversationRead>(json!({"kind":"directory","after_member_id":null})).is_ok());
        }
        #[test]
        fn ordinary_windows_path_comparison_does_not_adopt_an_extended_path_as_another_root() {
            assert_eq!(key(Path::new(r"\\?\R:\checkout\test")), key(Path::new("R:/checkout/test")));
            assert_ne!(key(Path::new("R:/checkout/test")), key(Path::new("R:/checkout/other")));
        }
        fn thread_response(page: Value) -> Value {
            json!({"content_id":"server.conversation","action":"conversation.threads_list","data":{"thread_page":page}})
        }
        #[test]
        fn empty_original_threads_terminal_page_is_complete_but_not_another_members_view() {
            let page = public_thread_projection(thread_response(json!({"threads":[],"snapshot_workspace_event_sequence":0,
                "next_before_workspace_event_sequence":null,"next_before_thread_id":null}))).unwrap();
            assert_eq!(page["complete"], true); assert_eq!(page["threads"], json!([]));
            assert!(page.get("member_id").is_none()); // Only the already verified card supplies this at the call site.
            for key in ["member_id", "person_id", "server_id", "workspace_id", "owner", "source"] {
                let mut request = json!({"kind":"threads","cursor":null}); request[key] = json!("another-source");
                assert!(serde_json::from_value::<ConversationRead>(request).is_err());
            }
        }
        #[test]
        fn partial_or_unpaired_original_threads_cursor_cannot_prove_absence_of_direct() {
            let input = json!({"threads":[{"thread_id":"a".repeat(32),"kind":"group","display_name":"Synthetic group",
                "peer_member_id":null,"peer_role_id":null,"peer_role_label":null,"latest_thread_sequence":1,
                "latest_workspace_event_sequence":5,"last_read_thread_sequence":0,"unread_count":1,
                "last_message_preview":"","updated_at_unix_ms":1}],"snapshot_workspace_event_sequence":10,
                "next_before_workspace_event_sequence":5,"next_before_thread_id":"a".repeat(32)});
            let page = public_thread_projection(thread_response(input.clone())).unwrap();
            assert_eq!(page["complete"], false);
            let mut invalid = input; invalid["next_before_thread_id"] = Value::Null;
            assert!(public_thread_projection(thread_response(invalid)).is_err());
        }
        #[test]
        fn thread_public_projection_keeps_actual_kind_and_pair_but_excludes_preview_and_roles() {
            let page = public_thread_projection(thread_response(json!({"threads":[{"thread_id":"a".repeat(32),"kind":"direct",
                "display_name":"PRIVATE_DISPLAY","peer_member_id":"b".repeat(32),"peer_role_id":"member","peer_role_label":"Member",
                "latest_thread_sequence":1,"latest_workspace_event_sequence":1,"last_read_thread_sequence":0,"unread_count":1,
                "last_message_preview":"PRIVATE_BODY","updated_at_unix_ms":1}],"snapshot_workspace_event_sequence":1,
                "next_before_workspace_event_sequence":null,"next_before_thread_id":null}))).unwrap();
            assert_eq!(page["threads"][0]["kind"], "direct"); assert_eq!(page["threads"][0]["peer_member_id"], "b".repeat(32));
            let text = page.to_string(); assert!(!text.contains("PRIVATE")); assert!(!text.contains("peer_role"));
        }
        #[test]
        fn guard_uses_original_default_or_exact_same_host_named_capture_without_skipping_the_guard() {
            let root = Path::new("R:/checkout/.validation/offline-host");
            assert_eq!(guard_capture_id(&root.join("synthetic-host/original-binding.json"), root).unwrap(), None);
            assert_eq!(guard_capture_id(&root.join("synthetic-host/capture-local1/original-binding.json"), root).unwrap(), Some("capture-local1".into()));
            for path in ["synthetic-host/original-other.json", "synthetic-host/anything/original-binding.json", "different/capture-local1/original-binding.json"] {
                assert!(guard_capture_id(&root.join(path), root).is_err());
            }
            assert!(guard_capture_id(Path::new("S:/unrelated/synthetic-host/original-binding.json"), root).is_err());
        }
    }
}

#[cfg(all(windows, feature = "owned-consumer-fixture"))]
fn main() {
    if let Err(code) = fixture::main() { eprintln!("{code}"); std::process::exit(2); }
}
