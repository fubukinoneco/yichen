use super::*;

#[test]
fn automatic_backup_real_precommit_failure_restores_only_when_live_data_is_unchanged() {
    for changed in [false, true] {
        let fixture = Fixture::new();
        let mut request = outer_request(&fixture);
        request.backup_root = request.installation_root().join(crate::automatic_backup::DIRECTORY);
        let request = request.normalize().unwrap();
        let owner = request.data_root.join("unknown-owner/material.bin");
        let before = fs::read(&owner).unwrap();
        let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
            apply_cold_with_precommit(path, journal, timeout, inert_inspection, |_| Ok(()), |scope| {
                if changed { fs::write(scope.data_root.join("unknown-owner/material.bin"), b"unexpected external write").unwrap(); }
                Err("maintenance.synthetic_precommit_failure".into())
            }, remove_pending_update, |_| panic!("failed transaction must never launch an App"))
        });
        let retained = read_journal(&request.journal_path()).unwrap();
        assert!(request.journal_path().parent().unwrap().join("old-data/unknown-owner/material.bin").exists());
        if changed {
            assert!(result.unwrap_err().contains("rollback_incomplete=maintenance.data_changed_during_program_only_update"));
            assert_eq!(retained.phase, MaintenancePhase::ReplacingProgram);
            assert!(request.data_root.join(PENDING_FILE).exists());
            assert_eq!(fs::read(&owner).unwrap(), b"unexpected external write");
            assert_eq!(activation::read_active_release(request.installation_root()).unwrap().unwrap().active_build_id.as_deref(),
                Some(request.expected_build_id.as_str()));
        } else {
            assert_eq!(result.unwrap().phase, MaintenancePhase::RolledBack);
            assert_eq!(retained.phase, MaintenancePhase::RolledBack);
            assert!(!request.data_root.join(PENDING_FILE).exists());
            assert_eq!(fs::read(&owner).unwrap(), before);
            assert!(activation::read_active_release(request.installation_root()).unwrap().unwrap().active_build_id.is_none());
        }
    }
}

struct Fixture(PathBuf);
impl Fixture {
    fn short_package(&self, name: &str, content: &[u8], from: Vec<String>) -> PortableRelease {
        self.package(name, content, Vec::new());
        let root = self.0.join(name);
        for script in activation::ROOT_SCRIPTS {
            fs::write(root.join(script), script.as_bytes()).unwrap();
        }
        PortableRelease::seal_with_startup_protocol(&root, "2026-11-06T00:00:00Z".into(), None, from,
            activation::SHORT_STARTUP_PROTOCOL).expect("sealed short-slot fixture")
    }

    fn internal_package(&self, name: &str, content: &[u8], from: Vec<String>, role: &str) -> PortableRelease {
        self.package(name, content, Vec::new());
        let root = self.0.join(name);
        let mut release = PortableRelease::read(&root).expect("fixture manifest");
        release.version = "0.2.0".into();
        release.distribution = "portable-release".into();
        release.package_profile = Some("internal".into());
        release.release_channel = Some("internal".into());
        release.release_role = Some(role.into());
        tree::write_json(&root.join("release-source-inputs.json"), &serde_json::json!({
            "schema_version": 1, "fixture_only": true, "not_a_real_source_snapshot": true
        })).expect("synthetic source binding");
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &release).expect("fixture header");
        PortableRelease::seal_with_compatibility(&root, "2026-10-26T00:00:00Z".into(), None, from).expect("internal fixture seal")
    }

    fn new() -> Self {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
        let root = boundary.join(format!(".program-activation-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
        fs::create_dir(&root).expect("exclusive synthetic fixture");
        Self(root)
    }

    fn package(&self, name: &str, content: &[u8], from: Vec<String>) -> PortableRelease {
        let root = self.0.join(name);
        for file in ["yichen.exe", crate::manifest::HELPER_PATH,
            "runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
            "runtime/file-worker/yichen-file-worker.exe", "runtime/postgresql/bin/postgres.exe"] {
            let path = root.join(file); fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            fs::write(path, content).expect("inert fixture bytes, never executable");
        }
        tree::write_json(&root.join(crate::manifest::RELEASE_MANIFEST), &serde_json::json!({
            "schema_version":1,"product":"\u{6613}\u{8fb0}","version":"0.1.0","platform":"windows-x86_64",
            "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate"
        })).expect("fixture header");
        PortableRelease::seal_with_compatibility(&root, "2026-10-16T00:00:00Z".into(), None, from).expect("seal fixture")
    }

    fn request(&self) -> (MaintenanceRequest, MaintenanceJournal) {
        let previous = self.package("program", b"inert old payload", Vec::new());
        let next = self.package("candidate", b"inert new payload", vec![previous.build_id.expect("old build")]);
        fs::create_dir_all(self.0.join("program/data/system")).expect("system");
        fs::create_dir_all(self.0.join("program/data/unknown-owner/empty")).expect("unknown owner");
        fs::write(self.0.join("program/data/unknown-owner/material.bin"), b"keep unknown encrypted owner bytes").expect("owner");
        fs::create_dir(self.0.join("backup")).expect("backup");
        let request = MaintenanceRequest { program_root: self.0.join("program"), installation_root: None,
            data_root: self.0.join("program/data"), candidate_root: self.0.join("candidate"), backup_root: self.0.join("backup"),
            session_id: "e".repeat(64), expected_build_id: next.build_id.expect("new build") }.normalize().expect("scope");
        let preview = inspect_request(&request).expect("explicit approved whole release combination");
        let journal = MaintenanceJournal { schema_version:2, request:request.clone(), phase:MaintenancePhase::Prepared,
            updated_at_ms:1, previous_version:preview.current_release.version, candidate_version:preview.candidate_release.version,
            inventory_sha256:None, read_only_inspection:None, owner_validation:None, error_code:None,
            activation:None, program_only_validation:None, root_handoff:None };
        fs::create_dir(request.journal_path().parent().expect("session")).expect("session");
        (request, journal)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("boundary");
        assert!(self.0.starts_with(boundary));
        fs::remove_dir_all(&self.0).expect("only owned synthetic fixture cleanup");
    }
}

fn inert_inspection(_: &Path, _: &Path, _: ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value> {
    Ok(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"fixture_only":true,
        "database_validation":"not_performed_synthetic_inert_payload"}))
}

fn short_request(fixture: &Fixture) -> MaintenanceRequest {
    let old = fixture.short_package("program", b"inert baseline", Vec::new());
    let next = fixture.short_package("candidate", b"inert next", vec![old.build_id.unwrap()]);
    let installation = fixture.0.join("program");
    let data = installation.join("data");
    fs::create_dir_all(data.join("system")).unwrap();
    fs::write(data.join("opaque.bin"), b"original owner bytes").unwrap();
    fs::create_dir_all(installation.join("resource-data")).unwrap();
    fs::write(installation.join("resource-data/opaque.bin"), b"original external library").unwrap();
    MaintenanceRequest { program_root: installation.clone(), installation_root: Some(installation.clone()),
        data_root: data, candidate_root: fixture.0.join("candidate"), backup_root: installation.join(".yu"),
        session_id: "1".repeat(64), expected_build_id: next.build_id.unwrap() }.normalize().unwrap()
}

fn activate_inert(request: &MaintenanceRequest) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with(request, Duration::ZERO, |path, journal, timeout|
        apply_cold_with(path, journal, timeout, inert_inspection, |_| Ok(()), |_| Ok(())))
}

#[test]
fn short_fresh_first_and_second_update_use_stable_entrypoints_and_full_build_ids() {
    let fixture = Fixture::new();
    let mut request = short_request(&fixture);
    let installation = request.installation_root().to_path_buf();
    let exe = installation.join("yichen.exe");
    let startup = activation::resolve_startup(&exe, None).unwrap();
    assert_eq!(startup.resource_root, installation);
    assert!(!startup.forward_to_active);
    let old_entrypoints = std::iter::once("yichen.exe").chain(activation::ROOT_SCRIPTS)
        .map(|name| (name, fs::read(installation.join(name)).unwrap())).collect::<Vec<_>>();
    let base = PortableRelease::read(&installation).unwrap().build_id.unwrap();

    let first = activate_inert(&request).unwrap();
    assert_eq!(first.schema_version, SHORT_JOURNAL);
    assert!(first.root_handoff.is_none());
    assert_eq!(first.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    let first_build = request.expected_build_id.clone();
    let first_root = installation.join(".r").join(&first_build[..16]);
    assert_eq!(activation::resolve_startup(&exe, None).unwrap().resource_root, first_root);
    let active = activation::read_active_release(&installation).unwrap().unwrap();
    assert_eq!(active.schema_version, 2);
    assert_eq!(active.base_build_id, base);
    assert_eq!(active.active_build_id.as_ref(), Some(&first_build));
    assert!(active.previous_build_id.is_none());
    let colliding = format!("{}{}", &first_build[..16], if first_build.ends_with('f') { "a".repeat(48) } else { "f".repeat(48) });
    assert_eq!(activation::inspect_short_slot(&installation, &colliding, Some(&active)),
        Err("maintenance.release_slot_already_exists".into()));
    let mut alias = active.clone();
    alias.active_build_id = Some(colliding);
    activation::write_active_release(&installation, &alias).unwrap();
    assert_eq!(activation::resolve_startup(&exe, None).unwrap_err(), "maintenance.activation_build_changed");
    activation::write_active_release(&installation, &active).unwrap();

    let next = fixture.short_package("candidate2", b"inert subsequent", vec![first_build.clone()]);
    request.program_root = first_root.clone();
    request.candidate_root = fixture.0.join("candidate2");
    request.expected_build_id = next.build_id.unwrap();
    request.session_id = "2".repeat(64);
    let second = activate_inert(&request).unwrap();
    assert!(second.root_handoff.is_none());
    let active = activation::read_active_release(&installation).unwrap().unwrap();
    let second_root = installation.join(".r").join(&request.expected_build_id[..16]);
    assert_eq!(active.previous_build_id.as_ref(), Some(&first_build));
    let startup = activation::resolve_startup(&exe, Some(&request.data_root)).unwrap();
    assert!(startup.forward_to_active);
    assert_eq!(startup.resource_root, second_root);
    assert_eq!(startup.data_root, request.data_root);
    assert!(!activation::resolve_startup(&second_root.join("yichen.exe"), None).unwrap().forward_to_active);
    assert_eq!(activation::resolve_startup(&first_root.join("yichen.exe"), None).unwrap_err(),
        "maintenance.inactive_release_startup_blocked");
    assert_eq!(crate::managed::ManagedContext::open(&installation).unwrap().resource_root, second_root);
    assert_eq!(read_journal(&request.journal_path()).unwrap().request.program_root, first_root);
    assert!(!installation.join("releases").exists());
    assert_eq!(activation::inspect_short_slot(&installation, &"f".repeat(64), Some(&active)),
        Err("maintenance.release_retention_action_required".into()));
    for (name, original) in old_entrypoints { assert_eq!(fs::read(installation.join(name)).unwrap(), original); }
    assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
    assert_eq!(fs::read(installation.join("resource-data/opaque.bin")).unwrap(), b"original external library");
}

#[test]
fn short_slot_preflight_blocks_unowned_controls_and_protocol_downgrade() {
    let fixture = Fixture::new();
    let mut request = short_request(&fixture);
    let installation = request.installation_root().to_path_buf();
    let unexpected = installation.join(".r");
    fs::create_dir(&unexpected).unwrap();
    assert_eq!(activation::resolve_startup(&installation.join("yichen.exe"), None).unwrap_err(),
        "maintenance.activation_descriptor_required");
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.unowned_activation_material_requires_preservation");
    fs::remove_dir(&unexpected).unwrap();
    let old = PortableRelease::read(&installation).unwrap().build_id.unwrap();
    let downgraded = fixture.package("downgrade", b"inert v1", vec![old]);
    request.candidate_root = fixture.0.join("downgrade");
    request.expected_build_id = downgraded.build_id.unwrap();
    assert_eq!(inspect_request(&request).unwrap_err(), "maintenance.startup_protocol_transition_not_approved");
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(!installation.join(activation::ACTIVE_RELEASE_FILE).exists());

    let impostor = fixture.package("impostor", b"not archived a09", Vec::new());
    let not_admitted = fixture.short_package("v2-on-impostor", b"not a migration", vec![impostor.build_id.clone().unwrap()]);
    assert_eq!(not_admitted.classify_program_only_transition(&impostor),
        Err("maintenance.startup_protocol_transition_not_approved".into()));
}

#[test]
#[ignore = "requires the original local a07/a08/a09 sealed metadata and the reviewed target catalog pin"]
fn short_archived_a09_flat_and_managed_preview_uses_exact_original_metadata_only() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let manifest = crate::manifest::RELEASE_MANIFEST;
    let old_base = workspace.join("build/yichen-internal-0.1.0-20261101-a07").join(manifest);
    let old_previous = workspace.join("build/yichen-internal-0.1.1-20261103-a08").join(manifest);
    let old_current = workspace.join("build/yichen-internal-0.1.1-20261103-a09").join(manifest);
    let a09 = crate::manifest::short_reviewed::SOURCE_BUILD;
    let a08 = crate::manifest::a08_reviewed_20261104::SOURCE_BUILD;
    for managed in [false, true] {
        let fixture = Fixture::new();
        let root = fixture.0.join("old-install");
        fs::create_dir(&root).unwrap();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let program = if managed {
            fs::copy(&old_base, root.join(manifest)).unwrap();
            let older = root.join("releases").join(a08);
            let current = root.join("releases").join(a09);
            fs::create_dir_all(&older).unwrap();
            fs::create_dir_all(&current).unwrap();
            fs::copy(&old_previous, older.join(manifest)).unwrap();
            fs::copy(&old_current, current.join(manifest)).unwrap();
            activation::write_active_release(&root, &ActiveRelease {
                schema_version: 1, installation_root: root.clone(), data_root: data.clone(),
                base_build_id: crate::manifest::A07_BUILD_ID.into(), active_build_id: Some(a09.into()),
                previous_build_id: Some(a08.into()), session_id: "a".repeat(64),
            }).unwrap();
            current
        } else {
            fs::copy(&old_current, root.join(manifest)).unwrap();
            root.clone()
        };
        let release = fixture.short_package("candidate", b"only synthetic target metadata", vec![a09.into()]);
        let request = MaintenanceRequest {
            program_root: program.clone(), installation_root: Some(root.clone()), data_root: data.clone(),
            backup_root: root.join(".yu"), candidate_root: fixture.0.join("candidate"), session_id: "d".repeat(64),
            expected_build_id: release.build_id.unwrap(),
        }.normalize().unwrap();
        let preview = inspect_request(&request).unwrap();
        assert_eq!(preview.current_release.build_id.as_deref(), Some(a09));
        assert_eq!(preview.candidate_release.classify_program_only_transition(&preview.current_release).unwrap(),
            ProgramOnlyTransition::ReviewedA09ShortSlots);
        assert!(preview.pending.is_none());
        assert!(!root.join(".r").exists());
        assert!(!root.join(".yu").exists());

        let mut changed = fs::read(program.join(manifest)).unwrap();
        changed.push(b'\n');
        fs::write(program.join(manifest), changed).unwrap();
        assert!(inspect_request(&request).is_err(), "same build id with different raw source manifest must be refused");
        assert!(!root.join(".r").exists());
        assert!(!data.join(PENDING_FILE).exists());
    }
}

#[test]
fn short_precommit_rollback_and_terminal_cleanup_require_the_owned_pending() {
    for fail_at in ["precommit", "foreign", "cleanup"] {
        let fixture = Fixture::new();
        let request = short_request(&fixture);
        let installation = request.installation_root();
        let executable = installation.join("yichen.exe");
        let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
            apply_cold_with_precommit(path, journal, timeout, inert_inspection, |_| Ok(()), |request| {
                assert_eq!(activation::resolve_startup(&executable, None).unwrap_err(),
                    "maintenance.pending_startup_blocked_use_independent_helper");
                if fail_at == "foreign" {
                    let mut foreign: PendingUpdate = serde_json::from_slice(
                        &fs::read(request.data_root.join(PENDING_FILE)).unwrap()).unwrap();
                    foreign.session_id = "f".repeat(64);
                    tree::durable_write_json(&request.data_root.join(PENDING_FILE), &foreign).unwrap();
                }
                if fail_at != "cleanup" { return Err("maintenance.synthetic_short_failure".into()); }
                Ok(())
            }, |_| Err("maintenance.synthetic_cleanup_failure".into()), |_| panic!("fixture never launches"))
        });
        let path = request.journal_path();
        let slot = activation::slot_path(installation, 2, &request.expected_build_id).unwrap();
        assert!(slot.exists());
        assert_eq!(fs::read(request.data_root.join("opaque.bin")).unwrap(), b"original owner bytes");
        match fail_at {
            "precommit" => {
                assert_eq!(result.unwrap().phase, MaintenancePhase::RolledBack);
                assert!(!request.data_root.join(PENDING_FILE).exists());
                assert!(activation::read_active_release(installation).unwrap().unwrap().active_build_id.is_none());
                assert_eq!(activation::resolve_startup(&executable, None).unwrap().resource_root, installation);
            }
            "foreign" => {
                assert!(result.unwrap_err().contains("rollback_incomplete=maintenance.pending_scope_mismatch"));
                assert!(request.data_root.join(PENDING_FILE).exists());
                assert_eq!(activation::read_active_release(installation).unwrap().unwrap().active_build_id.as_ref(),
                    Some(&request.expected_build_id));
            }
            "cleanup" => {
                assert!(result.unwrap_err().contains("maintenance.committed_pending_cleanup_failed"));
                assert_eq!(rollback_update(&path, Duration::ZERO).unwrap_err(), "maintenance.rollback_not_available");
                let completed = complete_program_only_update(&path, Duration::ZERO).unwrap();
                assert_eq!(completed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
                assert!(!request.data_root.join(PENDING_FILE).exists());
                assert_eq!(activation::resolve_startup(&executable, None).unwrap().resource_root, slot);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn short_handoff_protects_original_root_bytes_acl_and_selector_on_partial_failure() {
    for scenario in ["launcher", "after_selector", "unknown_file"] {
        let fixture = Fixture::new();
        let base = fixture.package("old", b"inert legacy launcher", Vec::new());
        let candidate = fixture.short_package("next", b"inert protocol 2 launcher", vec![base.build_id.clone().unwrap()]);
        let root = fixture.0.join("install");
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join("old"), target_root: root.clone() }).unwrap();
        let root = tree::canonical_root(&root).unwrap();
        let slot = activation::slot_path(&root, 2, candidate.build_id.as_ref().unwrap()).unwrap();
        fs::create_dir(slot.parent().unwrap()).unwrap();
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join("next"), target_root: slot.clone() }).unwrap();
        let session = fixture.0.join("retained");
        fs::create_dir(&session).unwrap();
        let pointer = root.join(activation::ACTIVE_RELEASE_FILE);
        let original = b"original pointer bytes retained without reserialization\n";
        fs::write(&pointer, original).unwrap();
        let proof = handoff::stage(&root, &slot, &session, &base, &candidate, Some(original)).unwrap();
        assert_eq!(fs::read(session.join("old-root/yichen.exe")).unwrap(), b"inert legacy launcher");
        assert_eq!(fs::read(session.join("old-root/active-release.json")).unwrap(), original);
        if scenario == "launcher" { handoff::FAIL_AFTER_LAUNCHER.with(|flag| flag.set(true)); }
        let publication = handoff::publish(&root, &slot, &base, &candidate, &proof);
        if scenario == "launcher" {
            assert_eq!(publication, Err("maintenance.synthetic_root_handoff_failure".into()));
        } else {
            publication.unwrap();
            candidate.verify_program(&slot).unwrap();
            tree::durable_write_bytes(&pointer, b"candidate pointer").unwrap();
        }
        if scenario == "unknown_file" {
            fs::write(root.join("update.bat"), b"user file not from the seal").unwrap();
            assert!(handoff::restore(&root, &slot, &session, &base, &candidate, &proof, || {
                panic!("unknown root entry must block before restoring the pointer")
            }).is_err());
            assert_eq!(fs::read(root.join("update.bat")).unwrap(), b"user file not from the seal");
            assert_eq!(fs::read(pointer).unwrap(), b"candidate pointer");
            continue;
        }
        handoff::restore(&root, &slot, &session, &base, &candidate, &proof, || {
            assert_eq!(fs::read(root.join("yichen.exe")).unwrap(), b"inert protocol 2 launcher");
            tree::durable_write_bytes(&pointer, original)
        }).unwrap();
        assert_eq!(fs::read(pointer).unwrap(), original);
        assert_eq!(fs::read(root.join("yichen.exe")).unwrap(), b"inert legacy launcher");
        assert!(activation::ROOT_SCRIPTS.iter().all(|name| !root.join(name).exists()));
        assert!(slot.exists());
    }
}

#[test]
fn program_only_receipts_keep_their_wire_shape_and_cannot_claim_unchanged_owners_for_deferred_initialization() {
    let fixture = Fixture::new();
    let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: PROGRAM_ONLY_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: true, authenticated_owner_readback_performed: false });
    assert_eq!(serde_json::to_value(journal.program_only_validation.as_ref().unwrap()).unwrap().as_object().unwrap().len(), 4);
    validate_program_only_receipt(&journal, ProgramOnlyTransition::SameContract).unwrap();
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
    journal.program_only_validation.as_mut().unwrap().scope = DEFERRED_EMPTY_MEME_PROGRAM_SCOPE.into();
    journal.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = false;
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err(), "generic supported is not the narrow proof");
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[],
        "deferred_empty_meme_initialization":{"schema_version":1,"scope":crate::manifest::DEFERRED_EMPTY_MEME_SCOPE,
            "source_build_id":crate::manifest::A07_BUILD_ID,"source_schema_version":0,"target_schema_version":1,
            "identity_catalog":{"path":"identities/catalog.json","size_bytes":32,"sha256":"a".repeat(64)},
            "libraries":[],"supported":true,"block_reasons":[]}}));
    // Shape/scope validation only. The real cold and cleanup paths separately verify actual backup SQLite and identities.
    validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).unwrap();
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::SameContract).is_err());
    journal.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true;
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::DeferredEmptyMemeInitialization).is_err());
}

#[test]
fn reviewed_a08_receipt_requires_readonly_inspection_and_unchanged_data_without_claiming_equal_catalogs() {
    let fixture = Fixture::new(); let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: REVIEWED_A08_PROGRAM_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: false, authenticated_owner_readback_performed: false });
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).is_err());
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[]}));
    validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).unwrap();
    assert!(deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref().unwrap(), ProgramOnlyTransition::ReviewedA08CatalogDeclaration).unwrap().is_none());
    for field in ["data", "owner", "readback", "scope", "inspection", "block"] {
        let mut changed = journal.clone();
        match field {
            "data" => changed.program_only_validation.as_mut().unwrap().data_snapshot_unchanged = false,
            "owner" => changed.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true,
            "readback" => changed.program_only_validation.as_mut().unwrap().authenticated_owner_readback_performed = true,
            "scope" => changed.program_only_validation.as_mut().unwrap().scope = PROGRAM_ONLY_SCOPE.into(),
            "inspection" => changed.read_only_inspection.as_mut().unwrap()["read_only"] = serde_json::json!(false),
            "block" => changed.read_only_inspection.as_mut().unwrap()["block_reasons"] = serde_json::json!(["unproved owner"]),
            _ => unreachable!(),
        }
        assert!(validate_program_only_receipt(&changed, ProgramOnlyTransition::ReviewedA08CatalogDeclaration).is_err(), "{field}");
    }
}

#[test]
fn reviewed_managed_receipt_requires_its_own_scope_and_unchanged_data_without_equal_catalog_claim() {
    let fixture = Fixture::new(); let (_, mut journal) = fixture.request();
    journal.program_only_validation = Some(ProgramOnlyValidation { scope: REVIEWED_MANAGED_PROGRAM_SCOPE.into(),
        data_snapshot_unchanged: true, owner_contracts_unchanged: false, authenticated_owner_readback_performed: false });
    assert!(validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedManagedStateDeclaration).is_err());
    journal.read_only_inspection = Some(serde_json::json!({"schema_version":1,"read_only":true,"supported":true,"block_reasons":[]}));
    validate_program_only_receipt(&journal, ProgramOnlyTransition::ReviewedManagedStateDeclaration).unwrap();
    for field in ["data", "equal", "readback", "scope", "readonly", "blocked"] {
        let mut changed = journal.clone();
        match field {
            "data" => changed.program_only_validation.as_mut().unwrap().data_snapshot_unchanged = false,
            "equal" => changed.program_only_validation.as_mut().unwrap().owner_contracts_unchanged = true,
            "readback" => changed.program_only_validation.as_mut().unwrap().authenticated_owner_readback_performed = true,
            "scope" => changed.program_only_validation.as_mut().unwrap().scope = REVIEWED_A08_PROGRAM_SCOPE.into(),
            "readonly" => changed.read_only_inspection.as_mut().unwrap()["read_only"] = false.into(),
            "blocked" => changed.read_only_inspection.as_mut().unwrap()["block_reasons"] = serde_json::json!(["unverified store"]),
            _ => unreachable!(),
        }
        assert!(validate_program_only_receipt(&changed, ProgramOnlyTransition::ReviewedManagedStateDeclaration).is_err(), "{field}");
    }
}

#[test]
fn reviewed_managed_sibling_state_is_not_read_backed_up_or_modified_by_program_activation() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let context = crate::managed::ManagedContext::open(request.installation_root()).unwrap();
    context.initialize().unwrap();
    for (folder, name, bytes) in [
        ("deps", "cpu.json", br#"{"schema_version":1,"active":null,"pending":null}"#.as_slice()),
        ("deps", "shared-gpu.next.json", b"retained pending pointer, not auto-promoted".as_slice()),
        ("cache/fixture", "wheel.fixture.part", b"retained incomplete download".as_slice()),
        ("update/u-fixture", "prepared.json", b"retained prepared update responsibility".as_slice()),
    ] {
        fs::write(context.directory(folder).unwrap().join(name), bytes).unwrap();
    }
    fs::write(context.state_root.join("auth-refresh.json"), br#"{"schema_version":1,"started_at_ms":1}"#).unwrap();
    let before = hash_snapshot(&context.state_root, false).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(context.state_root.join("owner.json")).unwrap();
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        inert_inspection, |_| Ok(()), |_| Ok(())).unwrap();
    drop(held);
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(hash_snapshot(&context.state_root, false).unwrap().iter().map(|row| (&row.path, &row.sha256)).collect::<Vec<_>>(),
        before.iter().map(|row| (&row.path, &row.sha256)).collect::<Vec<_>>());
    assert!(context.state_root.starts_with(&fixture.0));
    assert!(!context.state_root.starts_with(&request.data_root));
    for snapshot in ["old-data", "old-program", "new-program"] {
        assert!(!request.journal_path().parent().unwrap().join(snapshot).join(context.state_root.file_name().unwrap()).exists());
    }
}

#[test]
fn resource_data_injected_candidate_and_fresh_target_are_rejected_without_writes() {
    let fixture = Fixture::new(); let release = fixture.package("candidate", b"inert payload", Vec::new());
    let source = fixture.0.join("candidate");
    for (name, file) in [("resource-data", false), ("ReSoUrCe-DaTa", true)] {
        let resource = source.join(name);
        if file { fs::write(&resource, b"ordinary user file").unwrap(); }
        else { fs::create_dir(&resource).unwrap(); }
        let target = fixture.0.join("fresh-target");
        assert_eq!(crate::install_fresh(&crate::FreshInstallRequest { source_root: source.clone(), target_root: target.clone() })
            .expect_err("fresh rejects protected payload before copying"), "maintenance.package_contains_user_resources");
        assert!(!target.exists());
        release.verify_installed_program(&source).expect("installed user resources are distinct from a pure candidate");
        if file { fs::remove_file(resource).unwrap(); } else { fs::remove_dir(resource).unwrap(); }
    }
    let resources = fixture.0.join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir(&resources).unwrap();
    fs::write(resources.join("ordinary.pdf"), b"keep exported content").unwrap();
    let target = resources.join("new-installation");
    assert_eq!(crate::install_fresh(&crate::FreshInstallRequest { source_root: source, target_root: target.clone() })
        .expect_err("fresh cannot install within a user-resource root"), "installer.data_target_not_allowed");
    assert!(!target.exists());
    assert_eq!(fs::read(resources.join("ordinary.pdf")).unwrap(), b"keep exported content");
}

#[test]
fn resource_data_update_payload_is_rejected_before_backup_or_activation() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    fs::create_dir(request.candidate_root.join("RESOURCE-DATA")).expect("injected empty resource root");
    assert_eq!(inspect_request(&request).expect_err("preview refuses ignored user-resource injection"),
        "maintenance.package_contains_user_resources");
    assert_eq!(apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        |_, _, _| panic!("owner inspection must not start"), |_| panic!("dependencies must not start"),
        |_| panic!("application must not start")).expect_err("cold recheck also refuses post-preview injection"),
        "maintenance.package_contains_user_resources");
    assert_eq!(journal.phase, MaintenancePhase::Prepared);
    assert!(!request.installation_root().join("releases").exists());
    assert!(!request.journal_path().parent().unwrap().join("old-program").exists());
    assert!(!request.journal_path().parent().unwrap().join("new-program").exists());
    assert!(activation::read_active_release(request.installation_root()).unwrap().is_none());
}

#[test]
fn resource_data_is_not_snapshotted_or_touched_by_program_only_update() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let resources = request.installation_root().join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir_all(resources.join("empty")).expect("user resource directory");
    let export = resources.join("ordinary.xlsx");
    fs::write(&export, b"user workbook bytes, not a database").expect("ordinary resource file");
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&export)
        .expect("resource bytes must not even be read by program backup");
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO,
        inert_inspection, |_| Ok(()), |_| Ok(())).expect("real synthetic activation with locked user resource");
    drop(held);
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(fs::read(export).expect("resource unchanged"), b"user workbook bytes, not a database");
    assert!(resources.join("empty").is_dir());
    let session = request.journal_path().parent().unwrap().to_path_buf();
    for root in [session.join("old-program"), session.join("old-data"), session.join("new-program"),
        request.installation_root().join("releases").join(&request.expected_build_id)] {
        assert!(!root.join(tree::RESOURCE_DATA_DIRECTORY).exists(), "{} must not snapshot user resources", root.display());
    }
}

#[test]
fn internal_baseline_is_fresh_only_and_exact_probe_preserves_nonempty_owner_material() {
    let fixture = Fixture::new();
    let baseline = fixture.internal_package("program", b"internal baseline inert binary", Vec::new(), "baseline");
    let base_id = baseline.build_id.clone().expect("baseline build");
    let probe = fixture.internal_package("candidate", b"internal successor inert binary", vec![base_id], "upgrade_probe");
    assert_eq!(baseline.validate_program_only_transition(&probe).expect_err("baseline never adopts old data"),
        "maintenance.release_channel_not_supported");
    let data = fixture.0.join("program/data");
    for (name, bytes) in [
        ("xingshi/formal-owner.bin", b"synthetic nonempty formal-memory owner bytes".as_slice()),
        ("beichen-sidecar/sequence-package.bin", b"synthetic pinned sequence package bytes".as_slice()),
        ("unknown-owner/retained.bin", b"unknown owner bytes must not be lost".as_slice()),
    ] {
        fs::create_dir_all(data.join(name).parent().unwrap()).expect("owner parent");
        fs::write(data.join(name), bytes).expect("synthetic opaque owner material");
    }
    fs::create_dir_all(data.join("system")).expect("system");
    fs::create_dir_all(data.join("unknown-owner/empty")).expect("empty retained directory");
    let before = hash_snapshot(&data, true).expect("cold nonempty snapshot");
    let request = MaintenanceRequest { program_root:fixture.0.join("program"), installation_root:None,
        data_root:data.clone(), candidate_root:fixture.0.join("candidate"), backup_root:fixture.0.join("backup"),
        session_id:"c".repeat(64), expected_build_id:probe.build_id.unwrap() };
    fs::create_dir(&request.backup_root).expect("backup parent");
    let result = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection, |_| Ok(()), |_| Ok(()))
    }).expect("real synthetic cold backup and atomic activation");
    assert_eq!(result.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(hash_snapshot(&data, true).unwrap().iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>(),
        before.iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>());
    assert_eq!(hash_snapshot(&request.journal_path().parent().unwrap().join("old-data"), true).unwrap().iter()
        .map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>(), before.iter().map(|row| (row.path.clone(), row.sha256.clone())).collect::<Vec<_>>());
    assert!(data.join("unknown-owner/empty").is_dir());
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "committed data is never downgraded");
}

#[test]
fn internal_release_rejects_test_sources_probe_sources_and_schema_changes_even_if_allowlisted() {
    let fixture = Fixture::new();
    let old_test = fixture.package("old-test", b"old test", Vec::new());
    let baseline = fixture.internal_package("baseline", b"baseline", Vec::new(), "baseline");
    let candidate = fixture.internal_package("candidate", b"probe", vec![old_test.build_id.clone().unwrap(), baseline.build_id.clone().unwrap()], "upgrade_probe");
    assert_eq!(candidate.validate_program_only_transition(&old_test).unwrap_err(), "maintenance.release_channel_not_supported");
    candidate.validate_program_only_transition(&baseline).expect("only exact internal baseline");
    let mut changed = baseline.clone();
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version += 1;
    assert_eq!(candidate.validate_program_only_transition(&changed).unwrap_err(), "maintenance.owner_migration_requires_supported_validator");
    let mut invalid = baseline.clone();
    invalid.activation.as_mut().unwrap().validated_from_build_ids.push("a".repeat(64));
    assert_eq!(invalid.validate_update_package().unwrap_err(), "maintenance.internal_release_role_invalid");
    let mut wrong_source = baseline;
    wrong_source.release_role = Some("upgrade_probe".into());
    assert_eq!(candidate.validate_program_only_transition(&wrong_source).unwrap_err(), "maintenance.release_channel_not_supported");
}

#[test]
fn internal_interrupted_activation_recovers_the_previous_pointer_without_restoring_or_erasing_data() {
    let fixture = Fixture::new(); let (mut request, mut journal) = fixture.request();
    let baseline = fixture.internal_package("program", b"internal baseline", Vec::new(), "baseline");
    let base_id = baseline.build_id.unwrap();
    let candidate = fixture.internal_package("candidate", b"dedicated successor", vec![base_id.clone()], "upgrade_probe");
    request.expected_build_id = candidate.build_id.unwrap();
    journal.request = request.clone();
    journal.previous_version = "0.2.0".into(); journal.candidate_version = "0.2.0".into();
    let before = sha256_file(&request.data_root.join("unknown-owner/material.bin")).unwrap();
    let descriptor = ActiveRelease { schema_version:1, installation_root:request.program_root.clone(),
        data_root:request.data_root.clone(), base_build_id:base_id, active_build_id:None,
        previous_build_id:None, session_id:request.session_id.clone() };
    activation::write_active_release(&request.program_root, &descriptor).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new().read(true).share_mode(1)
        .open(request.program_root.join(activation::ACTIVE_RELEASE_FILE)).unwrap();
    let failure = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection,
        |_| Ok(()), |_| panic!("interrupted update must not launch any owner")).unwrap_err();
    assert!(failure.starts_with("maintenance.journal_write_failed:atomic_replace:"));
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    drop(held);
    let recovered = rollback_update(&request.journal_path(), Duration::ZERO).expect("same-schema explicit interrupted recovery");
    assert_eq!(recovered.phase, MaintenancePhase::RolledBack);
    assert_eq!(activation::read_active_release(&request.program_root).unwrap(), Some(descriptor));
    assert_eq!(sha256_file(&request.data_root.join("unknown-owner/material.bin")).unwrap(), before);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert!(request.journal_path().parent().unwrap().join("failed-next-activation.json").is_file());
}

#[test]
fn fresh_private_packages_with_atomically_rewritten_sealed_manifest_activate_with_exact_security() {
    use yichen_file_native::NativeDirectory;
    let fixture = Fixture::new();
    let previous = fixture.package("base-payload", b"inert stable release", Vec::new());
    let base_id = previous.build_id.expect("baseline build");
    fixture.package("next-payload", b"inert next release", vec![base_id.clone()]);
    for (source, target) in [("base-payload", "program"), ("next-payload", "candidate")] {
        crate::install_fresh(&crate::FreshInstallRequest { source_root: fixture.0.join(source), target_root: fixture.0.join(target) })
            .expect("real private fresh materialization, never execute inert payload");
    }
    let candidate_root = fixture.0.join("candidate");
    let manifest_path = candidate_root.join(crate::manifest::RELEASE_MANIFEST);
    let mut edited = PortableRelease::read(&candidate_root).expect("private candidate manifest");
    edited.version = "0.1.1-r13-test-next".into();
    tree::atomic_write_json(&manifest_path, &edited).expect("actual structured atomic editor replacement under private parent");
    let candidate = PortableRelease::seal_with_compatibility(&candidate_root, "2026-10-16T01:00:00Z".into(), None, vec![base_id])
        .expect("real seal preserves the editor-created manifest security");
    let native = NativeDirectory::open_trusted(&candidate_root).expect("candidate raw security anchor");
    let manifest_security = native.capture_child_copy_security(std::ffi::OsStr::new(crate::manifest::RELEASE_MANIFEST), false)
        .expect("raw atomic-manifest evidence").dacl_fingerprint();
    drop(native);
    let data_root = fixture.0.join("program/data");
    fs::create_dir_all(data_root.join("system")).expect("synthetic data system");
    fs::create_dir_all(data_root.join("unknown-owner/empty")).expect("unknown data directory");
    fs::write(data_root.join("unknown-owner/owner.bin"), b"synthetic retained data").expect("ordinary unprotected data");
    let data_digest = sha256_file(&data_root.join("unknown-owner/owner.bin")).expect("source data digest");
    fs::create_dir(fixture.0.join("backup")).expect("ordinary independent backup parent");
    let request = MaintenanceRequest { program_root: fixture.0.join("program"), installation_root: None, data_root,
        candidate_root, backup_root: fixture.0.join("backup"), session_id: "8".repeat(64),
        expected_build_id: candidate.build_id.expect("resealed next build") }.normalize().expect("real scope");
    let preview = inspect_request(&request).expect("same owner contracts and explicitly approved build");
    let mut journal = MaintenanceJournal { schema_version:2, request:request.clone(), phase:MaintenancePhase::Prepared,
        updated_at_ms:1, previous_version:preview.current_release.version, candidate_version:preview.candidate_release.version,
        inventory_sha256:None, read_only_inspection:None, owner_validation:None, error_code:None,
        activation:None, program_only_validation:None, root_handoff:None };
    fs::create_dir(request.journal_path().parent().expect("session")).expect("exclusive session");
    apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection, |_| Ok(()), |_| Ok(()))
        .expect("full real DAT plus exact S staging/backups/slot and pointer activation");
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.owner_validation.is_none(), "no real identity or authenticated owner was created");
    let slot = request.installation_root().join("releases").join(&request.expected_build_id);
    let native = NativeDirectory::open_trusted(&slot).expect("active raw security anchor");
    assert_eq!(native.capture_child_copy_security(std::ffi::OsStr::new(crate::manifest::RELEASE_MANIFEST), false)
        .expect("exact active manifest security").dacl_fingerprint(), manifest_security);
    assert_eq!(sha256_file(&request.data_root.join("unknown-owner/owner.bin")).expect("live data retained"), data_digest);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert_eq!(fs::read(request.journal_path().parent().expect("session").join("old-data/unknown-owner/owner.bin"))
        .expect("real full cold data copy"), b"synthetic retained data");
}

#[test]
fn approved_program_only_activation_keeps_data_authority_and_stable_installation_without_owner_claims() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let baseline = PortableRelease::read(&request.program_root).expect("new baseline");
    let next = PortableRelease::read(&request.candidate_root).expect("same-schema next release");
    let support = baseline.maintenance.as_ref().expect("explicit owner contracts");
    assert_eq!(support.schema_version, 3);
    assert!(support.persistent_owner_catalog.is_some());
    let matrix = support.sidecar_schema_matrix.as_ref().expect("complete persistent families");
    assert_eq!(matrix.schema_version, 2);
    assert_eq!(matrix.families.len(), 9);
    for family in &matrix.families {
        assert_eq!(family.target_version, match family.owner.as_str() {
            "beichen.runtime_state" => 29,
            "yichen.component_instance_metadata" => 2,
            "yichen.notebook" => 2,
            "yichen.personal_pixel_room" => 6,
            "yichen.research_reader" | "yichen.transfer.conversation_submitted_media" => 3,
            "yichen.component_user_data.document" | "yichen.multimedia"
                | "yichen.transfer.conversation_receive_cache" => 1,
            _ => panic!("unexpected persistent family: {}", family.owner),
        }, "{}", family.owner);
    }
    assert_eq!(support.sidecar_schema_matrix, next.maintenance.as_ref().expect("next contracts").sidecar_schema_matrix);
    let original = fs::read(request.program_root.join("yichen.exe")).expect("original launcher");
    let owner = request.data_root.join("unknown-owner/material.bin");
    let owner_digest = sha256_file(&owner).expect("owner digest");
    let result = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection, |_| Ok(()), |scope| {
        let launcher = activation::resolve_startup(&scope.installation_root().join("yichen.exe"), None)?;
        assert!(launcher.forward_to_active);
        assert_eq!(launcher.installation_root, scope.installation_root());
        assert_eq!(launcher.data_root, scope.data_root);
        let active = activation::resolve_startup(&launcher.resource_root.join("yichen.exe"), Some(&scope.data_root))?;
        assert!(!active.forward_to_active);
        assert_eq!(crate::installation_digest(&launcher.installation_root), crate::installation_digest(&active.installation_root));
        assert!(crate::DataWriterLease::acquire(&scope.data_root).is_ok(), "helper releases the original authority before launch");
        Ok(())
    });
    if result.as_ref().is_err_and(|error| error == "maintenance.available_space_unproved") {
        for (name, path) in [("installation", request.installation_root()), ("backup", request.backup_root.as_path())] {
            let capacity = yichen_file_native::NativeDirectory::open_trusted(path)
                .and_then(|directory| directory.available_to_caller_space());
            eprintln!("owned fixture {name} capacity proof: {capacity:?}");
        }
    }
    result.expect("real cold snapshot, slot and pointer activation; no process launched");
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert!(journal.owner_validation.is_none());
    assert!(!journal.program_only_validation.as_ref().expect("scoped receipt").authenticated_owner_readback_performed);
    assert_eq!(sha256_file(&owner).expect("owner unchanged"), owner_digest);
    assert_eq!(fs::read(request.program_root.join("yichen.exe")).expect("stable launcher"), original);
    assert!(request.data_root.join("unknown-owner/empty").is_dir());
    assert!(request.journal_path().parent().expect("session").join("old-data/unknown-owner/material.bin").is_file());
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "committed normal work is not rolled back to an old snapshot");
    tree::atomic_write_json(&request.data_root.join(PENDING_FILE), &PendingUpdate { schema_version:1,
        journal:request.journal_path(), session_id:request.session_id.clone(), build_id:request.expected_build_id.clone() })
        .expect("simulate committed journal with interrupted pending cleanup");
    assert!(rollback_update(&request.journal_path(), Duration::ZERO).is_err(), "residual pending cannot authorize a terminal downgrade");
    complete_program_only_update(&request.journal_path(), Duration::ZERO).expect("cold completion only clears this same committed pending");
    assert_eq!(sha256_file(&owner).expect("unchanged after cleanup completion"), owner_digest);
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).expect("same active version reopened").forward_to_active);
}

#[test]
fn interrupted_pointer_replacement_fences_all_startup_and_recovers_without_replacing_data() {
    let fixture = Fixture::new(); let (request, mut journal) = fixture.request();
    let resources = request.installation_root().join(tree::RESOURCE_DATA_DIRECTORY);
    fs::create_dir_all(resources.join("empty")).expect("user resource directory");
    fs::write(resources.join("ordinary.pptx"), b"independent user resource").expect("user file");
    let base = PortableRelease::read(&request.program_root).expect("base").build_id.expect("sealed");
    let descriptor = ActiveRelease { schema_version:1, installation_root:request.program_root.clone(), data_root:request.data_root.clone(),
        base_build_id:base, active_build_id:None, previous_build_id:None, session_id:request.session_id.clone() };
    activation::write_active_release(&request.program_root, &descriptor).expect("prior pointer");
    use std::os::windows::fs::OpenOptionsExt;
    let held_pointer = fs::OpenOptions::new().read(true).share_mode(1)
        .open(request.program_root.join(activation::ACTIVE_RELEASE_FILE)).expect("deny pointer replacement but allow reads");
    let owner = request.data_root.join("unknown-owner/material.bin"); let before = sha256_file(&owner).expect("before");
    let error = apply_cold_with(&request.journal_path(), &mut journal, Duration::ZERO, inert_inspection,
        |_| Ok(()), |_| panic!("interrupted update must not launch any program")).expect_err("OS sharing violation refuses pointer activation");
    assert!(error.starts_with("maintenance.journal_write_failed:atomic_replace:"), "{error}");
    assert_eq!(activation::read_active_release(&request.program_root).expect("old pointer"), Some(descriptor));
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    assert_eq!(sha256_file(&owner).expect("unchanged"), before);
    drop(held_pointer);
    let restored = rollback_update(&request.journal_path(), Duration::ZERO).expect("explicit offline recovery");
    assert_eq!(restored.phase, MaintenancePhase::RolledBack);
    let failed: ActiveRelease = serde_json::from_slice(&fs::read(request.journal_path().parent().expect("session")
        .join("failed-next-activation.json")).expect("failed pointer retained")).expect("complete candidate pointer");
    assert_eq!(failed.active_build_id.as_deref(), Some(request.expected_build_id.as_str()));
    assert_eq!(sha256_file(&owner).expect("unchanged after recovery"), before);
    assert_eq!(fs::read(resources.join("ordinary.pptx")).expect("resource survives failed activation and recovery"),
        b"independent user resource");
    assert!(resources.join("empty").is_dir());
    assert!(!request.journal_path().parent().unwrap().join("old-program/resource-data").exists());
    assert!(!activation::resolve_startup(&request.program_root.join("yichen.exe"), None).expect("old base restored").forward_to_active);
}

#[test]
fn unsupported_builds_schema_changes_and_manifest_compatibility_tampering_are_rejected() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).expect("current");
    let candidate = PortableRelease::read(&request.candidate_root).expect("candidate");
    let mut old = current.clone(); old.activation = None;
    assert_eq!(candidate.validate_program_only_transition(&old).expect_err("old flat has no dispatcher"),
        "maintenance.legacy_layout_requires_installer_conversion");
    let mut changed = candidate.clone();
    changed.activation.as_mut().expect("contract").validated_from_build_ids.clear();
    assert_eq!(changed.validate_update_package().expect_err("build binds compatibility declarations"), "maintenance.manifest_build_binding_changed");
    let mut old_schema = current;
    old_schema.maintenance.as_mut().expect("owner matrix").design_layout_version += 1;
    assert_eq!(candidate.validate_program_only_transition(&old_schema).expect_err("no migration path invented"),
        "maintenance.owner_migration_requires_supported_validator");
}

fn rebind_fixture_declaration(release: &mut PortableRelease) {
    release.build_id = None;
    release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&*release).expect("inert declaration"))));
}

#[test]
fn program_only_requires_the_exact_independent_sidecar_schema_after_build_approval() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).expect("new baseline");
    let candidate = PortableRelease::read(&request.candidate_root).expect("approved next release");
    candidate.validate_program_only_transition(&current).expect("same complete contract");
    for index in 0..candidate.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families.len() {
        let mut changed = candidate.clone();
        changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[index].target_version += 1;
        rebind_fixture_declaration(&mut changed);
        changed.validate_update_package().expect("well-formed future family, not supported transition");
        assert_eq!(changed.validate_program_only_transition(&current).unwrap_err(),
            "maintenance.owner_migration_requires_supported_validator", "family {index} cannot change without a real converter and recovery validator");
    }
    let mut legacy = current.clone();
    legacy.maintenance.as_mut().unwrap().schema_version = 1;
    legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let mut approved_legacy = candidate;
    approved_legacy.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut approved_legacy);
    assert_eq!(approved_legacy.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "an exact approved build cannot fill an unknown family");
}

#[test]
fn historical_two_family_inventory_stays_verifiable_but_never_admits_a_program_only_update() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let mut legacy = PortableRelease::read(&request.program_root).unwrap();
    legacy.maintenance.as_mut().unwrap().schema_version = 2;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    let matrix = legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap();
    matrix.schema_version = 1;
    matrix.families.retain(|family| matches!(family.owner.as_str(), "beichen.runtime_state" | "yichen.personal_pixel_room"));
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("unchanged historical sealed declaration is still readable");
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes);
    let mut current_candidate = PortableRelease::read(&request.candidate_root).unwrap();
    current_candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut current_candidate);
    assert_eq!(current_candidate.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "v1 cannot be relabeled a complete baseline");
    let mut historical_candidate = legacy.clone();
    historical_candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut historical_candidate);
    assert_eq!(historical_candidate.validate_program_only_transition(&legacy).unwrap_err(),
        "maintenance.owner_migration_requires_supported_validator", "even equal incomplete v1 matrices are not a current no-migration contract");
}

#[test]
fn legacy_missing_sidecar_declaration_stays_absent_without_changing_its_sealed_binding() {
    let fixture = Fixture::new();
    let mut legacy = fixture.package("legacy", b"inert legacy payload", Vec::new());
    legacy.maintenance.as_mut().unwrap().schema_version = 1;
    legacy.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["maintenance"].get("sidecar_schema_matrix").is_none());
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("read-only legacy inventory binding remains verifiable");
    assert!(parsed.maintenance.as_ref().unwrap().sidecar_schema_matrix.is_none());
    assert_eq!(parsed.build_id, legacy.build_id);
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes, "no default29 or null is inserted into an old seal");
}

#[test]
fn sidecar_schema_declaration_rejects_unknown_duplicate_missing_and_malformed_families() {
    let fixture = Fixture::new();
    let original = fixture.package("new-contract", b"inert next payload", Vec::new());
    for mutation in ["unknown_owner", "engine", "schema_name", "duplicate", "missing", "zero",
        "missing_pixel", "pixel_engine", "pixel_zero", "reordered"] {
        let mut changed = original.clone();
        let matrix = changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap();
        match mutation {
            "unknown_owner" => matrix.families[0].owner = "unknown.runtime_state".into(),
            "engine" => matrix.families[0].engine = "postgresql".into(),
            "schema_name" => matrix.families[0].schema_name = "other".into(),
            "duplicate" => matrix.families.push(matrix.families[0].clone()),
            "missing" => matrix.families.clear(),
            "zero" => matrix.families[0].target_version = 0,
            "missing_pixel" => matrix.families.retain(|family| family.owner != "yichen.personal_pixel_room"),
            "pixel_engine" => matrix.families.iter_mut().find(|family| family.owner == "yichen.personal_pixel_room").unwrap().engine="postgresql".into(),
            "pixel_zero" => matrix.families.iter_mut().find(|family| family.owner == "yichen.personal_pixel_room").unwrap().target_version=0,
            "reordered" => matrix.families.reverse(),
            _ => unreachable!(),
        }
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{mutation}");
    }
    for index in 0..original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families.len() {
        if matches!(original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families[index].owner.as_str(),
            "beichen.runtime_state" | "yichen.personal_pixel_room") { continue; }
        let mut changed = original.clone();
        changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families.remove(index);
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "missing new family {index}");
        if original.maintenance.as_ref().unwrap().sidecar_schema_matrix.as_ref().unwrap().families[index].owner == "yichen.component_instance_metadata" {
            assert_eq!(changed.validate_program_only_transition(&changed).unwrap_err(), "maintenance.package_support_declaration_invalid",
                "the unpublished eight-family draft cannot become a current contract even when both declarations are equal");
        }
    }
    let mut changed = original.clone();
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix = None;
    rebind_fixture_declaration(&mut changed);
    assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid");
    for mutation in ["boolean_version", "unknown_field", "unknown_family_field"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let matrix = &mut value["maintenance"]["sidecar_schema_matrix"];
        match mutation {
            "boolean_version" => matrix["families"][0]["target_version"] = serde_json::json!(true),
            "unknown_field" => matrix["unexpected"] = serde_json::json!(true),
            "unknown_family_field" => matrix["families"][0]["unexpected"] = serde_json::json!(true),
            _ => unreachable!(),
        }
        assert!(serde_json::from_value::<PortableRelease>(value).is_err(), "{mutation}");
    }
    let mut changed = original;
    changed.maintenance.as_mut().unwrap().sidecar_schema_matrix.as_mut().unwrap().families[0].target_version = 30;
    assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.manifest_build_binding_changed",
        "the independent family is part of the sealed build binding");
}

#[test]
fn every_persistent_leaf_codec_is_part_of_the_original_program_only_gate() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let current = PortableRelease::read(&request.program_root).unwrap();
    let candidate = PortableRelease::read(&request.candidate_root).unwrap();
    candidate.validate_program_only_transition(&current).expect("same complete typed contract");
    let catalog = candidate.maintenance.as_ref().unwrap().persistent_owner_catalog.as_ref().unwrap();
    for owner in &catalog.owners {
        for leaf in &owner.leaves {
            let mut changed = candidate.clone();
            let source_id = &leaf.codec_bindings[0];
            let source = changed.maintenance.as_mut().unwrap().persistent_owner_catalog.as_mut().unwrap()
                .source_bindings.iter_mut().find(|source| &source.source_id == source_id).unwrap();
            source.sha256 = if source.sha256 == "a".repeat(64) { "b".repeat(64) } else { "a".repeat(64) };
            rebind_fixture_declaration(&mut changed);
            changed.validate_update_package().expect("well-formed reviewed-source change is not a converter");
            assert_eq!(changed.validate_program_only_transition(&current).unwrap_err(),
                "maintenance.owner_migration_requires_supported_validator", "{}/{}", owner.owner, leaf.leaf_id);
        }
    }
}

#[test]
fn incomplete_or_misbound_catalog_cannot_enter_even_an_equal_program_only_pair() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let original = PortableRelease::read(&request.candidate_root).unwrap();
    for mutation in ["missing_catalog", "missing_owner", "missing_leaf", "duplicate_leaf", "reordered", "parent",
        "root", "root_path", "physical_root_template", "physical_root_sources", "preservation", "missing_secret", "selector", "source_path", "typed_unversioned", "missing_transaction_21", "admission"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        match mutation {
            "missing_catalog" => { value["maintenance"].as_object_mut().unwrap().remove("persistent_owner_catalog"); }
            "missing_owner" => { catalog["owners"].as_array_mut().unwrap().pop(); }
            "missing_leaf" => { catalog["owners"][0]["leaves"].as_array_mut().unwrap().pop(); }
            "duplicate_leaf" => {
                let duplicate = catalog["owners"][0]["leaves"][0].clone();
                catalog["owners"][0]["leaves"].as_array_mut().unwrap().push(duplicate);
            }
            "reordered" => catalog["owners"].as_array_mut().unwrap().reverse(),
            "parent" => catalog["owners"][0]["leaves"][0]["parent"] = serde_json::json!("missing"),
            "root" => catalog["owners"][0]["leaves"][0]["root_binding"]["root_id"] = serde_json::json!("DATA"),
            "root_path" => catalog["owners"][0]["leaves"][0]["root_binding"]["paths"] = serde_json::json!(["other.json"]),
            "physical_root_template" => catalog["roots"][0]["path_template"] = serde_json::json!("other-controlled-root"),
            "physical_root_sources" => {
                let first = catalog["roots"][0]["construction_sources"].clone();
                let second = catalog["roots"][1]["construction_sources"].clone();
                assert_ne!(first, second);
                catalog["roots"][0]["construction_sources"] = second;
                catalog["roots"][1]["construction_sources"] = first;
            }
            "preservation" => catalog["owners"][0]["leaves"][0]["preservation"] = serde_json::json!("historical_readonly"),
            "missing_secret" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.identity").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "formal-package").unwrap();
                leaf["dependencies"] = serde_json::json!([]);
            }
            "selector" => catalog["source_bindings"][0]["selector"] = serde_json::json!("rust:guess:SCHEMA"),
            "source_path" => catalog["source_bindings"][0]["path"] = serde_json::json!("data/private.json"),
            "typed_unversioned" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "beichen.memes").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "catalog-and-json").unwrap();
                leaf["format_descriptor"] = serde_json::json!({"kind":"integer","read_versions":[1],"write_versions":[1],"source_bindings":leaf["codec_bindings"].clone()});
            }
            "missing_transaction_21" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.llm_workbench").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "transactions").unwrap();
                leaf["format_descriptor"]["read_versions"] = serde_json::json!(["2.0"]);
                leaf["format_descriptor"]["write_versions"] = serde_json::json!(["2.0"]);
            }
            "admission" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "beichen.settings").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "vision").unwrap();
                leaf["admission_status"] = serde_json::json!("same_contract_only");
            }
            _ => unreachable!(),
        }
        let mut changed: PortableRelease = serde_json::from_value(value).expect("structurally typed negative fixture");
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{mutation}");
        assert!(changed.validate_program_only_transition(&changed).is_err(), "{mutation} cannot be accepted merely because both sides match");
    }
}

#[test]
fn catalog_rejects_cross_leaf_source_swaps_even_in_an_equal_program_only_pair() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let original = PortableRelease::read(&request.candidate_root).unwrap();
    for binding in ["writer_bindings", "reader_bindings", "codec_bindings", "probe_readers", "integer_format", "literal_format", "nested_format"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        let sources = catalog["source_bindings"].clone();
        let pointer = |owner: &str, identifier: &str, suffix: &str| {
            let owner_index = catalog["owners"].as_array().unwrap().iter().position(|entry| entry["owner"] == owner).unwrap();
            let leaf_index = catalog["owners"][owner_index]["leaves"].as_array().unwrap().iter()
                .position(|leaf| leaf["leaf_id"] == identifier).unwrap();
            format!("/owners/{owner_index}/leaves/{leaf_index}{suffix}")
        };
        let (first, second) = match binding {
            "literal_format" => (pointer("beichen.experience", "shutdown-proof", "/format_descriptor/source_bindings"),
                pointer("beichen.settings", "napcat", "/format_descriptor/source_bindings")),
            "nested_format" => (pointer("yichen.notebook", "body-codecs", "/format_descriptor/fields/0/descriptor/source_bindings"),
                pointer("beichen.formal_artifact", "tool-results", "/format_descriptor/source_bindings")),
            _ => {
                let suffix = match binding {
                    "probe_readers" => "/probe_binding/reader_bindings".into(),
                    "integer_format" => "/format_descriptor/source_bindings".into(),
                    _ => format!("/{binding}"),
                };
                (pointer("beichen.formal_artifact", "lifecycle", &suffix), pointer("beichen.formal_artifact", "tool-results", &suffix))
            }
        };
        let first_refs = catalog.pointer(&first).unwrap().clone();
        let second_refs = catalog.pointer(&second).unwrap().clone();
        assert_ne!(first_refs, second_refs, "{binding}");
        *catalog.pointer_mut(&first).unwrap() = second_refs;
        *catalog.pointer_mut(&second).unwrap() = first_refs;
        assert_eq!(catalog["source_bindings"], sources, "the source inventory is unchanged");
        let mut changed: PortableRelease = serde_json::from_value(value).expect("legal typed references with wrong leaf ownership");
        rebind_fixture_declaration(&mut changed);
        assert_eq!(changed.validate_update_package().unwrap_err(), "maintenance.package_support_declaration_invalid", "{binding}");
        assert!(changed.validate_program_only_transition(&changed).is_err(), "{binding} cannot pass merely because both sides match");
    }
}

#[test]
fn typed_catalog_rejects_unknown_fields_wrong_scalar_types_and_malformed_nested_codecs() {
    let fixture = Fixture::new();
    let original = fixture.package("typed-catalog-negative", b"inert typed contract", Vec::new());
    for mutation in ["unknown_catalog", "unknown_leaf", "unknown_source", "boolean_schema", "integer_for_string", "unknown_kind", "missing_parent"] {
        let mut value = serde_json::to_value(&original).unwrap();
        let catalog = &mut value["maintenance"]["persistent_owner_catalog"];
        match mutation {
            "unknown_catalog" => catalog["unexpected"] = serde_json::json!(true),
            "unknown_leaf" => catalog["owners"][0]["leaves"][0]["unexpected"] = serde_json::json!(true),
            "unknown_source" => catalog["source_bindings"][0]["unexpected"] = serde_json::json!(true),
            "boolean_schema" => catalog["schema_version"] = serde_json::json!(true),
            "integer_for_string" => {
                let owner = catalog["owners"].as_array_mut().unwrap().iter_mut().find(|owner| owner["owner"] == "yichen.llm_workbench").unwrap();
                let leaf = owner["leaves"].as_array_mut().unwrap().iter_mut().find(|leaf| leaf["leaf_id"] == "transactions").unwrap();
                leaf["format_descriptor"]["read_versions"] = serde_json::json!([20, 21]);
            }
            "unknown_kind" => catalog["owners"][0]["leaves"][0]["format_descriptor"]["kind"] = serde_json::json!("guess_one"),
            "missing_parent" => { catalog["owners"][0]["leaves"][0].as_object_mut().unwrap().remove("parent"); }
            _ => unreachable!(),
        }
        assert!(serde_json::from_value::<PortableRelease>(value).is_err(), "{mutation}");
    }
}

#[test]
fn support_two_seal_is_read_only_and_never_inherits_the_catalog_or_new_admission() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let mut legacy = PortableRelease::read(&request.program_root).unwrap();
    legacy.maintenance.as_mut().unwrap().schema_version = 2;
    legacy.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    rebind_fixture_declaration(&mut legacy);
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let parsed: PortableRelease = serde_json::from_slice(&bytes).unwrap();
    parsed.validate_update_package().expect("historical inventory validation, not admission");
    assert_eq!(serde_json::to_vec(&parsed).unwrap(), bytes);
    assert!(parsed.maintenance.as_ref().unwrap().persistent_owner_catalog.is_none());
    let mut candidate = PortableRelease::read(&request.candidate_root).unwrap();
    candidate.activation.as_mut().unwrap().validated_from_build_ids = vec![legacy.build_id.clone().unwrap()];
    rebind_fixture_declaration(&mut candidate);
    assert_eq!(candidate.validate_program_only_transition(&parsed).unwrap_err(), "maintenance.owner_migration_requires_supported_validator");
}

#[test]
fn support_three_catalog_refuses_tool_local_user_state_before_sealing_or_activation() {
    let fixture = Fixture::new();
    let original = fixture.package("uncomposed-vision", b"inert next payload", Vec::new());
    let root = fixture.0.join("uncomposed-vision");
    let directory = root.join("runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime");
    fs::create_dir_all(&directory).unwrap();
    assert_eq!(original.verify_program(&root).unwrap_err(), "maintenance.unadmitted_tool_local_state", "even an empty prospective user-state root is not a program payload");
    fs::write(directory.join("settings.json"), b"synthetic original tool-local settings").unwrap();
    let before = fs::read(root.join(crate::manifest::RELEASE_MANIFEST)).unwrap();
    assert_eq!(PortableRelease::seal(&root, "2026-10-26T00:00:00Z".into(), None).unwrap_err(), "maintenance.unadmitted_tool_local_state");
    assert_eq!(fs::read(root.join(crate::manifest::RELEASE_MANIFEST)).unwrap(), before);
    assert_eq!(fs::read(directory.join("settings.json")).unwrap(), b"synthetic original tool-local settings");
    let mut old = original;
    old.maintenance.as_mut().unwrap().schema_version = 2;
    old.maintenance.as_mut().unwrap().persistent_owner_catalog = None;
    old.program_files.push(crate::manifest::ReleaseFile {
        path: "runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime/settings.json".into(),
        size_bytes: fs::metadata(directory.join("settings.json")).unwrap().len(),
        sha256: sha256_file(&directory.join("settings.json")).unwrap(),
    });
    rebind_fixture_declaration(&mut old);
    old.validate_update_package().expect("old inventory declaration remains read-only; it is not a new upgrade source");
    old.verify_program(&root).expect("the original historical tree can still be verified without changing its files");
}

#[test]
fn malformed_descriptor_and_direct_inactive_release_never_fall_back_to_adjacent_data() {
    let fixture = Fixture::new(); let (request, _) = fixture.request();
    let slot = activation::prepare_release_slot(&request.program_root, 1, &request.expected_build_id).expect("inert slot");
    fs::write(slot.join("yichen.exe"), b"inert").expect("payload");
    assert_eq!(activation::resolve_startup(&slot.join("yichen.exe"), None).expect_err("direct version startup must be bound"),
        "maintenance.activation_descriptor_required");
    fs::write(request.program_root.join(activation::ACTIVE_RELEASE_FILE), b"{\"unexpected\":true}").expect("malformed descriptor");
    assert!(activation::resolve_startup(&request.program_root.join("yichen.exe"), None).is_err());
    assert!(!slot.join("data").exists());
}

fn outer_request(fixture: &Fixture) -> MaintenanceRequest {
    let (request, _) = fixture.request();
    fs::remove_dir(request.journal_path().parent().expect("empty session"))
        .expect("the real apply boundary creates its own exclusive session");
    request
}

#[test]
fn committed_pending_cleanup_failure_keeps_terminal_phase_and_allows_only_completion() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let owner = request.data_root.join("unknown-owner/material.bin");
    let original = fs::read(&owner).expect("original synthetic owner bytes");
    let launches = std::cell::Cell::new(0);
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with_finalization(path, journal, timeout, inert_inspection, |_| Ok(()), |scope| {
            let held = fs::OpenOptions::new().read(true).share_mode(1)
                .open(scope.data_root.join(PENDING_FILE)).expect("deny delete after durable activation");
            let result = remove_pending_update(scope);
            drop(held);
            result
        }, |_| {
            launches.set(launches.get() + 1);
            Ok(())
        })
    }).expect_err("post-commit cleanup failure must remain explicit");
    assert_eq!(error, format!("maintenance.committed_pending_cleanup_failed:maintenance.pending_cleanup_failed; journal={}",
        request.journal_path().display()));
    let committed = read_journal(&request.journal_path()).expect("durable committed state");
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(committed.error_code.as_deref(),
        Some("maintenance.committed_pending_cleanup_failed:maintenance.pending_cleanup_failed"));
    assert_eq!(activation::read_active_release(request.installation_root()).expect("candidate pointer"),
        Some(committed.activation.as_ref().expect("activation receipt").candidate.clone()));
    assert!(read_pending(request.installation_root(), &request.data_root).expect("same committed pending").is_some());
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("terminal cannot be rolled back"),
        "maintenance.rollback_not_available");
    assert_eq!(launches.get(), 0, "a pending fence must not dispatch launch");

    let completed = complete_program_only_update(&request.journal_path(), Duration::ZERO)
        .expect("explicit cold completion clears only the retained pending");
    assert_eq!(completed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(completed.error_code, None);
    assert_eq!(read_journal(&request.journal_path()).expect("same terminal persisted").error_code, None);
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(launches.get(), 0, "completion must not replay launch");
    assert_eq!(fs::read(owner).expect("owner remains unchanged"), original);
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("completion is still terminal"),
        "maintenance.rollback_not_available");
}

#[test]
fn committed_launch_failure_keeps_terminal_phase_without_replay_or_rollback() {
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let launches = std::cell::Cell::new(0);
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection, |_| Ok(()), |_| {
            launches.set(launches.get() + 1);
            Err("maintenance.new_app_launch_failed".into())
        })
    }).expect_err("launch failed after commit, not before replacement");
    assert_eq!(error, format!("maintenance.committed_launch_failed:maintenance.new_app_launch_failed; journal={}",
        request.journal_path().display()));
    let committed = read_journal(&request.journal_path()).expect("committed status");
    assert_eq!(committed.phase, MaintenancePhase::ActivatedWithoutDataMigration);
    assert_eq!(committed.error_code.as_deref(), Some("maintenance.committed_launch_failed:maintenance.new_app_launch_failed"));
    assert_eq!(activation::read_active_release(request.installation_root()).expect("committed candidate"),
        Some(committed.activation.as_ref().expect("receipt").candidate.clone()));
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert_eq!(rollback_update(&request.journal_path(), Duration::ZERO).expect_err("no post-commit rollback"),
        "maintenance.rollback_not_available");
    assert_eq!(complete_program_only_update(&request.journal_path(), Duration::ZERO)
        .expect_err("no pending work and no implicit relaunch"), "maintenance.no_pending_update");
    assert_eq!(launches.get(), 1);
    assert_eq!(read_journal(&request.journal_path()).expect("launch warning retained").phase,
        MaintenancePhase::ActivatedWithoutDataMigration);
}

#[test]
fn precommit_failure_still_records_blocked_without_claiming_activation() {
    let fixture = Fixture::new();
    let request = outer_request(&fixture);
    let old_program = fs::read(request.program_root.join("yichen.exe")).expect("old inert program");
    let error = apply_update_with(&request, Duration::ZERO, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, inert_inspection,
            |_| Err("maintenance.synthetic_dependency_failure".into()),
            |_| panic!("precommit failure must not launch"))
    }).expect_err("failure occurs before any activation");
    assert_eq!(error, format!("maintenance.synthetic_dependency_failure; journal={}", request.journal_path().display()));
    let blocked = read_journal(&request.journal_path()).expect("precommit failure journal");
    assert_eq!(blocked.phase, MaintenancePhase::Blocked);
    assert_eq!(blocked.error_code.as_deref(), Some("maintenance.synthetic_dependency_failure"));
    assert!(blocked.activation.is_none());
    assert!(!request.data_root.join(PENDING_FILE).exists());
    assert!(activation::read_active_release(request.installation_root()).expect("no activation written").is_none());
    assert_eq!(fs::read(request.program_root.join("yichen.exe")).expect("old program intact"), old_program);
}

#[test]
fn failed_terminal_journal_write_does_not_publish_an_in_memory_commit() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new();
    let (request, mut journal) = fixture.request();
    let path = request.journal_path();
    save_journal(&path, &mut journal, MaintenancePhase::Prepared).expect("durable precommit phase");
    let before = journal.updated_at_ms;
    let held = fs::OpenOptions::new().read(true).share_mode(1).open(&path)
        .expect("deny atomic terminal replacement, permit readback");
    let error = save_journal(&path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration)
        .expect_err("terminal persistence fails deterministically at the OS rename");
    assert!(error.starts_with("maintenance.journal_write_failed:atomic_replace:"), "{error}");
    assert_eq!(journal.phase, MaintenancePhase::Prepared);
    assert_eq!(journal.updated_at_ms, before);
    assert_eq!(read_journal(&path).expect("only the durable phase is recovered").phase, MaintenancePhase::Prepared);
    drop(held);
}
