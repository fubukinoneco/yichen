use super::*;
use crate::{
    dependencies::{DEPENDENCY_CATALOG, DependencyCatalog},
    managed::{ManagedContext, deps, read_bytes},
    manifest::{HELPER_PATH, RELEASE_MANIFEST},
    updates::{CONFIG_FILE, UpdateConfig, package},
};
use serde_json::{Value, json};

struct Source {
    program: &'static str,
    delivery: &'static str,
    history: &'static str,
    session: &'static str,
    inventory: &'static str,
}

const SOURCES: [Source; 2] = [
    Source {
        program: "build/p23-a03/build/program-a03", delivery: "delivery-a03", history: ".validation/r7u-r01",
        session: "bcfab095a1675127a754a6769a9cabc90015d81f50bd605eea99f37c33b4f9e3",
        inventory: "6f89a6a05eeb3d76764b9148938b116bbcffe017c8e49ce885c58e864220663f",
    },
    Source {
        program: "build/p24s/build/program-a04", delivery: "delivery-a04", history: ".validation/r7u-s01",
        session: "4b94ef1623135c5f9a56c69b5b69327d743ef394e2a7c5e4b16967f898435270",
        inventory: "c2ab1c6100a8103f7eb7f2b1485a660812531a96ad1c88859d57fba2ee708c47",
    },
];

fn copy_sealed(release: &PortableRelease, src: &Path, dest: &Path, relative: &str) -> Vec<u8> {
    assert!(crate::manifest::valid_program_path(relative));
    let sealed = release.program_files.iter().find(|entry| entry.path == relative).unwrap();
    let bytes = read_bytes(&src.join(relative), 64 * 1024 * 1024).unwrap();
    assert_eq!(sealed.size_bytes, bytes.len() as u64);
    assert_eq!(sealed.sha256, format!("{:x}", Sha256::digest(&bytes)));
    let path = dest.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

fn old_cache(origin: &Path, release: &PortableRelease, install: &Path) -> (ManagedContext, Value) {
    let catalog = copy_sealed(release, origin, install, DEPENDENCY_CATALOG);
    let catalog: DependencyCatalog = serde_json::from_slice(&catalog).unwrap();
    for source in &catalog.sources { copy_sealed(release, origin, install, &source.path); }
    for name in [deps::LOCK_FILE, CONFIG_FILE, HELPER_PATH] { copy_sealed(release, origin, install, name); }
    // The sealed reader observes a deliberately incomplete, private program fixture.
    // No Setup, product application, dependency installation or network command is run.
    let output = Command::new(install.join(HELPER_PATH)).arg("check-deps").arg(install)
        .current_dir(install).env_remove("YICHEN_DATA_ROOT").stdin(Stdio::null()).output().unwrap();
    assert!(output.status.success(), "archived helper: {} {}", String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr));
    let original: Value = serde_json::from_slice(&output.stdout).unwrap();
    let context = ManagedContext::open(install).unwrap();
    let path = context.state_root.join("dependency-check.json");
    let original_bytes = fs::read(&path).unwrap();
    let view = deps::read_cache(&context).unwrap();
    assert!(view.last_error.is_none() && !view.stale);
    let success = view.last_success.as_ref().unwrap();
    assert_eq!(success.build_id, context.build_id);
    assert!(!success.report.core_ready && !success.report.automatic_install && !success.report.inference_tested);
    assert!(!success.report.artifacts.is_empty() && !success.managed.is_empty());
    assert_eq!(serde_json::to_value(&view).unwrap(), original);
    assert_eq!(fs::read(&path).unwrap(), original_bytes);
    let observed = json!({"old_helper_cache_sha256":format!("{:x}", Sha256::digest(original_bytes)),
        "observed_artifacts":success.report.artifacts.len(), "observed_managed_families":success.managed.len(),
        "core_ready":false});
    (context, observed)
}

fn old_backup(root: &Path, source: &Source, original: &PortableRelease) -> Value {
    let session = tree::canonical_root(&root.join(source.history).join("w/b")
        .join(format!("yichen-upgrade-{}", source.session))).unwrap();
    let journal = read_journal(&session.join(JOURNAL_FILE)).unwrap();
    assert_eq!(journal.schema_version, SHORT_JOURNAL);
    assert_eq!(journal.request.session_id, source.session);
    assert_eq!(journal.inventory_sha256.as_deref(), Some(source.inventory));
    assert_eq!(journal.previous_version, "0.1.8");
    assert_eq!(journal.candidate_version, "0.1.9");
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.error_code.is_none());
    let activation = journal.activation.as_ref().unwrap();
    assert_eq!(Some(&activation.previous.base_build_id), original.build_id.as_ref());
    assert_eq!(activation.candidate.active_build_id.as_deref(),
        Some("cd831e3000edb347933a56bf2c5ecc85e871c4b78e2875666509d31078cb5c58"));
    validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward).unwrap();
    assert_eq!(require_rollback_available(&journal).unwrap_err(), "maintenance.rollback_not_available");
    let inventory = read_verified_inventory(&session, &journal).unwrap();
    assert_eq!(inventory.data_scope, BackupDataScope::IdentityBrowserModuleV2RetainedV1);
    let pg = inventory.data.iter().find(|entry| entry.path == "postgres/cluster/PG_VERSION").unwrap();
    let raw = read_bytes(&session.join("old-data").join(&pg.path), 32).unwrap();
    assert_eq!(raw.len() as u64, pg.size_bytes);
    assert_eq!(pg.sha256, format!("{:x}", Sha256::digest(&raw)));
    assert_eq!(std::str::from_utf8(&raw).unwrap().trim(), "17");
    let retained = journal.program_only_validation.as_ref().unwrap().legacy_browser_cleanup.as_ref().unwrap();
    assert!(retained.retained_profile_roots > 0 && retained.retained_service_roots > 0 && retained.removed_roots == 0);
    json!({"session":source.session, "inventory_sha256":source.inventory, "data_members":inventory.data.len(),
        "scope":inventory.data_scope, "sample_read":"postgres/cluster/PG_VERSION",
        "retained_profile_roots":retained.retained_profile_roots, "retained_service_roots":retained.retained_service_roots,
        "terminal_rollback_refused":true})
}

#[test]
#[ignore = "requires the two original 0.1.8 archives and their retained R7 transaction records; managed scratch only"]
fn retained_018_helpers_notes_caches_and_backup_controls_read_back() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed scratch"));
    let evidence = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_EVIDENCE").expect("managed evidence"));
    let registry: Value = serde_json::from_str(include_str!("../../../../architecture/reviewed_browser_module_v2_upgrade_sources.json")).unwrap();
    let mut rows = Vec::new();
    for (index, source) in SOURCES.iter().enumerate() {
        let origin = root.join(source.program);
        let manifest = fs::read(origin.join(RELEASE_MANIFEST)).unwrap();
        let release = PortableRelease::decode_manifest(&manifest).unwrap();
        let registered = &registry["sources"][index];
        assert_eq!(release.manifest_sha256(), registered["manifest_sha256"].as_str());
        assert_eq!(release.build_id.as_deref(), registered["build_id"].as_str());
        assert_eq!(release.version, "0.1.8");
        release.validate_previous_package().unwrap();
        let install = scratch.join(format!("source-{index}"));
        fs::create_dir(&install).unwrap();
        fs::write(install.join(RELEASE_MANIFEST), manifest).unwrap();
        let (context, cache) = old_cache(&origin, &release, &install);
        let delivery = origin.parent().unwrap().join(source.delivery);
        let raw = read_bytes(&delivery.join("update.json"), package::MAX_NOTE).unwrap();
        let signature = read_bytes(&delivery.join("update.json.minisig"), 4096).unwrap();
        let note = package::verify_note(&UpdateConfig::read(&context).unwrap(), &raw, &signature).unwrap();
        assert_eq!(note.version, release.version);
        assert_eq!(Some(&note.build_id), release.build_id.as_ref());
        assert_eq!(Some(note.manifest_sha256.as_str()), release.manifest_sha256());
        assert!(note.source_manifest_sha256.is_none());
        let backup = old_backup(root, source, &release);
        rows.push(json!({"source":source.program, "build_id":note.build_id, "manifest_sha256":note.manifest_sha256,
            "signed_note_sha256":format!("{:x}", Sha256::digest(raw)), "cache":cache, "historical_backup":backup}));
    }
    tree::write_json(&evidence.join("retained-018-maintenance-readback.json"), &json!({
        "schema_version":1, "sources":rows, "target_setup_executed":false, "browser_private_payload_opened":false
    })).unwrap();
}
