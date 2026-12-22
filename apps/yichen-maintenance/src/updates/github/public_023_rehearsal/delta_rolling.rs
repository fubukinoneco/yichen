use super::*;
use crate::{BackupRetentionApproval, BackupRetentionOffer, MaintenanceJournal, MaintenancePhase, PriorBackupRetirement,
    activation::{self, ActiveRelease}, prior_backup_retirement,
    transaction::{seal_rolling_program, with_protected_026_setup}};
use std::path::PathBuf;
use yichen_file_native::{NativeDirectory, ObjectIdentity};

mod http;
use http::{Fault, Span};

const VOLUMES: [&str; 2] = ["delta-001.bin", "delta-002.bin"];
const CHANGED: [[&str; 2]; 2] = [["000-member-a.bin", "000-member-b.bin"], ["900-member-a.bin", "900-member-b.bin"]];
const OWNER_FILES: [(&str, &[u8]); 4] = [
    ("identities/first/notes/lesson.txt", b"opaque first teaching notebook"),
    ("identities/second/notes/lesson.txt", b"opaque second teaching notebook"),
    ("identities/second/workbench/attachments/opaque.bin", b"\x00\x1f\xff"),
    ("unregistered-owner/future.bin", b"unknown owner codec, never rewritten"),
];
const PROTECTED_FILES: [&str; 8] = ["owner.json", "maintenance-journal.json", "backup-inventory.json",
    "owned-old-data.json", "owned-previous-program.json", crate::transaction::retention::CANDIDATE_MANIFEST,
    "local-023-to-024-recovery/yichen-updater.exe", "old-data/postgres/cluster/fixture-revision"];

fn changed_bytes(name: &str, version: &str) -> Vec<u8> { format!("inert member {name} changed in {version}\n").into_bytes() }

struct Published {
    release: PortableRelease,
    objects: BTreeMap<String, Vec<u8>>,
}

impl Published {
    fn new(root: &Path, version: &str, source: &PortableRelease, config: &UpdateConfig, key: &SigningKey) -> Self {
        assert!(matches!(version, "0.2.7" | "0.2.8")); // 0.2.6 is never an online target, even here.
        fs::create_dir(root).unwrap();
        for name in CHANGED.into_iter().flatten() { fs::write(root.join(name), changed_bytes(name, version)).unwrap(); }
        let release = seal_rolling_program(root, version, vec![source.build_id.clone().unwrap()], Some(config));
        let manifest = fs::read(root.join(RELEASE_MANIFEST)).unwrap();
        let mut index_files = Vec::new();
        let mut volume_files = [Vec::new(), Vec::new()];
        let mut members = release.program_files.iter().collect::<Vec<_>>();
        members.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        for file in members {
            let index = usize::from(file.path.as_str() >= "900-kept.bin");
            let bytes = &mut volume_files[index];
            index_files.push(json!({"path":file.path,"size_bytes":file.size_bytes,"sha256":file.sha256,
                "asset":VOLUMES[index],"offset":bytes.len()}));
            bytes.extend(fs::read(root.join(&file.path)).unwrap());
        }
        let index = serde_json::to_vec(&json!({"schema_version":1,"kind":"yichen_file_delta_v1","procedure_id":null,
            "target":{"version":version,"build_id":release.build_id,"manifest_sha256":release.manifest_sha256(),
                "manifest_size_bytes":manifest.len()},"assets":VOLUMES.iter().zip(&volume_files).map(|(name, bytes)|
                    json!({"name":name,"size_bytes":bytes.len(),"sha256":sha(bytes)})).collect::<Vec<_>>(),"files":index_files})).unwrap();
        let mut note = note();
        note.version = version.into();
        note.build_id = release.build_id.clone().unwrap();
        note.supported_sources = vec![source.build_id.clone().unwrap()];
        note.source_manifest_sha256 = source.manifest_sha256().map(str::to_owned);
        note.manifest_sha256 = release.manifest_sha256().unwrap().into();
        note.dependency_lock_sha256 = sha(&fs::read(root.join(crate::managed::deps::LOCK_FILE)).unwrap());
        note.official_provider_ids.push("yichen.workbench.use_guide".into());
        note.program = archived_fixture(&root.with_extension("zip"), root, &release);
        let raw_note = serde_json::to_vec(&note).unwrap();
        // The whole archive is just a sealed descriptor in the signed note; the peer never serves it.
        let objects = BTreeMap::from([
            ("update.json".into(), raw_note.clone()), ("update.json.minisig".into(), sign(key, &raw_note)),
            (delta_plan::INDEX_NAME.into(), index.clone()), (delta_plan::SIGNATURE_NAME.into(), sign(key, &index)),
            (delta_plan::MANIFEST_NAME.into(), manifest), (VOLUMES[0].into(), std::mem::take(&mut volume_files[0])),
            (VOLUMES[1].into(), std::mem::take(&mut volume_files[1])),
        ]);
        Self { release, objects }
    }

    fn metadata(&self) -> Value {
        let assets = self.objects.iter().enumerate().map(|(i, (name, bytes))| json!({"id":i + 1,
            "name":name,"size":bytes.len(),"state":"uploaded","digest":format!("sha256:{}", sha(bytes))})).collect::<Vec<_>>();
        json!({"draft":false,"prerelease":false,"tag_name":format!("v{}", self.release.version),"assets":assets})
    }

    fn control(&self, access: &ReleaseAccess, version: &str, asset: &Asset) -> MaintenanceResult<Vec<u8>> {
        assert_eq!(version, self.release.version);
        assert!(matches!(access.asset(version, asset), GitHubAsset::Public { .. }));
        assert!(!VOLUMES.contains(&asset.name.as_str()), "control reads cannot substitute for range transfer");
        Ok(self.objects[&asset.name].clone())
    }

    fn signed(&self, config: &UpdateConfig, access: &ReleaseAccess) -> MaintenanceResult<SignedRelease> {
        read_signed_release(config, self.metadata(), true, |version, asset| self.control(access, version, asset))
    }

    fn delta(&self, config: &UpdateConfig, access: &ReleaseAccess, signed: &SignedRelease) -> MaintenanceResult<SignedDelta> {
        SignedDelta::read_from(config, signed, |asset| self.control(access, &signed.note.version, asset))
    }

    fn prepare(&self, source: &ManagedContext, signed: &SignedRelease, delta: &SignedDelta,
        fault: Fault) -> (MaintenanceResult<PreparedUpdate>, Vec<Span>) {
        let (result, spans) = http::run(&self.objects, fault, |fetch| prepare_online_with(source, signed, delta, fetch));
        (result.map(|value| match value { LatestUpdate::Prepared(p) => p, _ => panic!("missing staged delta") }), spans)
    }
}

fn manifest_selection(context: &ManagedContext, config: &UpdateConfig, access: &ReleaseAccess,
    one: &Published, two: &Published) -> (SignedRelease, SignedDelta) {
    let latest = latest_for_check(config, access, &context.version, two.metadata(), |version, asset| two.control(access, version, asset))
        .unwrap().unwrap();
    let (signed, delta) = select_upgrade(context, latest, |installed, latest| {
        assert_eq!((installed.to_string().as_str(), latest.to_string().as_str()), ("0.2.6", "0.2.8"));
        // No 0.2.6 (or older) release is discoverable or needed in the history.
        Ok(vec![read_version("0.2.7").unwrap()])
    }, |version| {
        assert_eq!(version.to_string(), "0.2.7");
        one.signed(config, access)
    }, |signed| {
        let offer = if signed.note.version == "0.2.7" { one } else { two };
        let delta = offer.delta(config, access, signed)?;
        delta.require_transition(context)?;
        Ok(LocalSupport::Admitted(delta))
    }).unwrap().unwrap();
    let expected = if context.version == "0.2.6" { one } else { two };
    assert_eq!(&signed.note.version, &expected.release.version);
    let approved = reviewed_release(context, &signed.note.version, &signed.note.build_id, |_| expected.signed(config, access)).unwrap();
    let renewed = expected.delta(config, access, &approved).unwrap();
    assert_eq!(renewed.require_offer(Some(&"0".repeat(64))).unwrap_err(), "maintenance.update.offer_changed");
    renewed.require_offer(Some(&delta.offer_id)).unwrap();
    (approved, renewed)
}

fn expected_spans(delta: &SignedDelta, version: &str) -> [Span; 2] {
    VOLUMES.map(|asset| {
        let index = usize::from(asset == VOLUMES[1]);
        let start = delta.index.files().iter().find(|file| file.path == CHANGED[index][0]).unwrap().offset;
        assert!(start > 0, "unchanged local prefix before range");
        let size = CHANGED[index].map(|name| changed_bytes(name, version).len() as u64).into_iter().sum();
        Span { asset: asset.into(), start, size }
    })
}

fn file_identity(path: &Path) -> ObjectIdentity {
    NativeDirectory::open_trusted(path.parent().unwrap()).unwrap().metadata(path.file_name().unwrap()).unwrap().identity
}

fn files(root: &Path, names: impl IntoIterator<Item = impl AsRef<Path>>) -> Vec<(ObjectIdentity, Vec<u8>)> {
    names.into_iter().map(|name| { let file = root.join(name); (file_identity(&file), fs::read(file).unwrap()) }).collect()
}

#[derive(Debug, PartialEq, Eq)]
struct LiveSlots { selected: ActiveRelease, selector: Vec<u8>, slots: Vec<(PathBuf, ObjectIdentity)> }

fn live_slots(context: &ManagedContext, expected: (&str, &str)) -> LiveSlots {
    let (selected, selector) = activation::read_active_record_for_data(&context.installation_root, &context.data_root).unwrap().unwrap();
    let mut slots = fs::read_dir(context.installation_root.join(activation::SHORT_RELEASES_DIRECTORY)).unwrap()
        .map(|entry| { let path = entry.unwrap().path(); let id = file_identity(&path); (path, id) }).collect::<Vec<_>>();
    slots.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(slots.len(), 2, "active plus previous, not a fresh install");
    for (build, version) in [(selected.active_build_id.as_ref().unwrap(), expected.0),
        (selected.previous_build_id.as_ref().unwrap(), expected.1)] {
        let path = activation::slot_path(&context.installation_root, activation::SHORT_STARTUP_PROTOCOL, build).unwrap();
        assert!(slots.iter().any(|entry| entry.0 == path));
        let installed = PortableRelease::read(&path).unwrap();
        assert_eq!(installed.build_id.as_ref(), Some(build));
        assert_eq!(installed.version, version);
    }
    LiveSlots { selected, selector, slots }
}

fn backup_offer(prepared: &PreparedUpdate, before: &MaintenanceJournal, inactive: Option<&String>) -> BackupRetentionOffer {
    let offer = prepared.retention_offer.clone().unwrap();
    assert_eq!(offer.backup_session, before.request.journal_path().parent().unwrap());
    assert_eq!(offer.backup_version, before.previous_version);
    assert_eq!(Some(&offer.backup_build_id), inactive);
    assert!(offer.inactive_slot.as_ref().unwrap().is_dir());
    assert!(!offer.preserves_local_023_to_024_recovery && !offer.preserves_unresolved_cleanup && !offer.removes_p17_recovery);
    offer
}

fn approve(offer: &BackupRetentionOffer) -> BackupRetentionApproval<'_> {
    BackupRetentionApproval { confirmation_sha256: &offer.confirmation_sha256, waive_p17_recovery: false }
}

fn expect_committed(journal: &MaintenanceJournal, source: &str, target: &str) {
    assert_eq!((journal.previous_version.as_str(), journal.candidate_version.as_str()), (source, target));
    assert_eq!(journal.schema_version, 3);
    assert_eq!(journal.phase, MaintenancePhase::ActivatedWithoutDataMigration, "{:?}", journal.error_code);
    assert_eq!(prior_backup_retirement(journal), (PriorBackupRetirement::Retired, None));
    assert!(journal.owner_validation.is_none());
    let receipt = journal.program_only_validation.as_ref().unwrap();
    assert!(receipt.data_snapshot_unchanged && receipt.owner_contracts_unchanged && !receipt.authenticated_owner_readback_performed);
    crate::automatic_backup::verify_retained_session(&journal.request).unwrap();
    assert!(!journal.request.data_root.join(crate::PENDING_FILE).exists());
}

fn installed_members(context: &ManagedContext, published: &Published) {
    assert_eq!(&context.build_id, published.release.build_id.as_ref().unwrap());
    assert_eq!(PortableRelease::read(&context.resource_root).unwrap().manifest_sha256(), published.release.manifest_sha256());
    for name in CHANGED.into_iter().flatten() {
        assert_eq!(fs::read(context.resource_root.join(name)).unwrap(), changed_bytes(name, &context.version));
    }
}

#[test]
fn internal_rolling_delta_setup_026_to_027_to_028_recovers_on_protected_full_slots() {
    roll_protected_setup(false);
}

#[test]
fn internal_rolling_delta_after_protected_q1_warning_rotates_only_new_ordinary_backups() {
    roll_protected_setup(true);
}

fn roll_protected_setup(warning: bool) {
    let key = SigningKey::from_bytes(&[0x73; 32]); // Same inert signer as the other desktop rehearsal.
    let config = UpdateConfig { schema_version: 1, repository: download::GITHUB_REPOSITORY.into(), repository_id: Some(42),
        app_id: Some(1), client_id: Some("Iv1.rehearsal".into()), minisign_public_key: Some(STANDARD.encode(
            [b"Edtest0223".as_slice(), key.verifying_key().as_bytes()].concat())) };
    with_protected_026_setup(Some(&config), warning, |scene| {
        let installation = scene.request.installation_root();
        let data = &scene.request.data_root;
        let q1_backup = scene.q1.request.journal_path().parent().unwrap().to_owned();
        let owner_controls = files(&q1_backup, PROTECTED_FILES);
        let unresolved = || warning.then(|| {
            // The original Q1 warning also protects the earlier 022 -> 023 cold copy.
            let prior = &scene.q1.activation.as_ref().unwrap().previous.session_id;
            let earlier = scene.request.backup_root.join(format!("u-{prior}"));
            let trace = files(&q1_backup, ["retention-intent.json", "retention-result.json",
                "retiring-slot/yichen.exe", "retiring-slot/yichen-release-manifest.json"]);
            let previous = files(&earlier, ["owner.json", "maintenance-journal.json", "backup-inventory.json",
                "old-data/postgres/cluster/fixture-revision"]);
            (trace, file_identity(&earlier), previous)
        });
        let cleanup_history = unresolved();
        let original_023 = file_identity(&scene.q1.request.program_root);
        let recovery_members = [RELEASE_MANIFEST, "yichen.exe"];
        let original_program = files(&scene.q1.request.program_root, recovery_members);
        for (name, bytes) in OWNER_FILES {
            let file = data.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }
        let data_files = OWNER_FILES.map(|(name, _)| name);
        let live_owner = files(data, data_files);
        let external = files(installation, ["resource-data/sample"]);
        let (setup, parked_023) = scene.commit();
        let from = ManagedContext::open(installation).unwrap();
        assert_eq!((&*from.version, &from.data_root), ("0.2.6", data));
        assert_eq!(setup.request.session_id, live_slots(&from, ("0.2.6", "0.2.4")).selected.session_id);
        from.initialize().unwrap();
        let managed_owner = files(&from.state_root, ["owner.json"]);
        let check_owners = || {
            assert_eq!(files(data, data_files), live_owner);
            assert_eq!(files(installation, ["resource-data/sample"]), external);
            assert_eq!(files(&from.state_root, ["owner.json"]), managed_owner);
            crate::automatic_backup::verify_retained_session(&scene.q1.request).unwrap();
            assert_eq!(files(&q1_backup, PROTECTED_FILES), owner_controls);
            assert_eq!(unresolved(), cleanup_history);
            assert_eq!(file_identity(&parked_023), original_023);
            assert_eq!(files(&parked_023, recovery_members), original_program);
            assert!(!scene.q1.request.program_root.exists(), "special recovery program is not the live fallback");
        };
        check_owners();

        let config = UpdateConfig::read(&from).unwrap();
        let access = release_access(&config, || Ok(json!({"id":42,"full_name":config.repository,"private":false})),
            || panic!("public repository cannot load credentials")).unwrap();
        let source_manifest = PortableRelease::read(&from.resource_root).unwrap();
        let one = Published::new(&scene.root().join("publisher-027"), "0.2.7", &source_manifest, &config, &key);
        let two = Published::new(&scene.root().join("publisher-028"), "0.2.8", &one.release, &config, &key);
        assert_eq!(reviewed_release(&from, "0.2.8", two.release.build_id.as_deref().unwrap(), |_| two.signed(&config, &access))
            .err().unwrap(), "maintenance.update.source_not_supported");
        let (signed, delta) = manifest_selection(&from, &config, &access, &one, &two);
        let spans = expected_spans(&delta, "0.2.7");
        assert_eq!(delta_acquire::projected_download(&from, &delta.index).unwrap(), spans.iter().map(|span| span.size).sum::<u64>());
        let original = live_slots(&from, ("0.2.6", "0.2.4"));
        let backup = setup.request.journal_path().with_file_name("old-data");
        let retained_contents = files(&backup, data_files);
        for (fault, code, expected) in [(Fault::WrongRange, "maintenance.update.delta_range_invalid", &spans[..1]),
            (Fault::CorruptSecond, "maintenance.update.delta_integrity_failed", &spans[..])] {
            let (failure, calls) = one.prepare(&from, &signed, &delta, fault);
            assert_eq!(failure.err().unwrap(), code);
            assert_eq!(calls, expected);
            assert!(!from.state_root.join("update").exists());
            assert_eq!(fs::read_dir(from.state_root.join("delta-scratch")).unwrap().count(), 0);
            assert!(!data.join(crate::PENDING_FILE).exists());
            assert_eq!(live_slots(&from, ("0.2.6", "0.2.4")), original);
            assert_eq!(files(&backup, data_files), retained_contents);
        }

        let truncated = changed_bytes(CHANGED[0][0], "0.2.7").len() + 3;
        let (prepared, calls) = one.prepare(&from, &signed, &delta, Fault::TruncateFirst(truncated));
        assert_eq!(calls, [spans[0].clone(), Span { asset: spans[0].asset.clone(), start: spans[0].start + truncated as u64,
            size: spans[0].size - truncated as u64 }, spans[1].clone()]);
        let mut prepared = prepared.unwrap();
        let offer_027 = backup_offer(&prepared, &setup, original.selected.previous_build_id.as_ref());
        assert_eq!(package::apply_confirmed_rehearsal(&from, &mut prepared, None, |_| panic!("unconfirmed update"))
            .unwrap_err(), "maintenance.retention_confirmation_required");
        assert!(!prepared.request.journal_path().exists() && !data.join(crate::PENDING_FILE).exists());
        assert_eq!(live_slots(&from, ("0.2.6", "0.2.4")), original);
        check_owners();
        let journal_027 = package::apply_confirmed_rehearsal(&from, &mut prepared, Some(approve(&offer_027)), |_| Ok(())).unwrap();
        expect_committed(&journal_027, "0.2.6", "0.2.7");
        assert!(!backup.exists());
        let next = ManagedContext::open(installation).unwrap();
        installed_members(&next, &one);
        let current = live_slots(&next, ("0.2.7", "0.2.6"));
        let prior_journal = journal_027.request.journal_path();
        let prior_session = prior_journal.parent().unwrap();
        let prior_controls = ["owner.json", "maintenance-journal.json", "backup-inventory.json"];
        let pending_retirement = files(prior_session, prior_controls);
        let pending_retirement_data = files(&prior_session.join("old-data"), data_files);
        check_owners();

        let new_note = data.join("identities/second/notes/after-027.txt");
        fs::write(&new_note, b"new owner note between releases").unwrap();
        let new_note_id = file_identity(&new_note);
        let next_config = UpdateConfig::read(&next).unwrap();
        let (signed, delta) = manifest_selection(&next, &next_config, &access, &one, &two);
        let spans = expected_spans(&delta, "0.2.8");
        let (prepared, calls) = two.prepare(&next, &signed, &delta, Fault::None);
        assert_eq!(calls, spans);
        let mut prepared = prepared.unwrap();
        let offer_028 = backup_offer(&prepared, &journal_027, current.selected.previous_build_id.as_ref());
        assert_eq!(package::apply_confirmed_rehearsal(&next, &mut prepared, Some(approve(&offer_027)), |_| panic!("stale approval"))
            .unwrap_err(), "maintenance.retention_approval_changed");
        assert!(!prepared.request.journal_path().exists() && !data.join(crate::PENDING_FILE).exists());
        assert_eq!(live_slots(&next, ("0.2.7", "0.2.6")), current);

        let fail_session = prepared.request.session_id.clone();
        let restored = package::apply_confirmed_rehearsal(&next, &mut prepared, Some(approve(&offer_028)), |request| {
            let switching = crate::read_pending(installation, data)?.unwrap();
            assert_eq!(switching.request.session_id, request.session_id);
            assert_eq!(switching.phase, MaintenancePhase::ReplacingProgram);
            assert_eq!(activation::read_active_release_for_data(installation, data)?.unwrap().active_build_id.as_ref(),
                two.release.build_id.as_ref());
            Err("fixture.rolling_delta_before_commit".into())
        }).unwrap();
        assert_eq!(restored.phase, MaintenancePhase::RolledBack);
        assert_eq!(restored.error_code.as_deref(), Some("fixture.rolling_delta_before_commit"));
        assert_eq!(restored.request.session_id, fail_session);
        assert!(!data.join(crate::PENDING_FILE).exists());
        assert_eq!(live_slots(&next, ("0.2.7", "0.2.6")), current);
        crate::automatic_backup::verify_retained_session(&journal_027.request).unwrap();
        assert_eq!(files(prior_session, prior_controls), pending_retirement);
        assert_eq!(files(&prior_session.join("old-data"), data_files), pending_retirement_data);
        check_owners();

        let (retry, calls) = two.prepare(&next, &signed, &delta, Fault::None);
        assert_eq!(calls, spans);
        let mut retry = retry.unwrap();
        assert_ne!(retry.request.session_id, fail_session);
        let fresh = backup_offer(&retry, &journal_027, current.selected.previous_build_id.as_ref());
        let final_journal = package::apply_confirmed_rehearsal(&next, &mut retry, Some(approve(&fresh)), |_| Ok(())).unwrap();
        expect_committed(&final_journal, "0.2.7", "0.2.8");
        let latest = ManagedContext::open(installation).unwrap();
        installed_members(&latest, &two);
        assert_eq!(live_slots(&latest, ("0.2.8", "0.2.7")).selected.session_id, final_journal.request.session_id);
        assert!(!offer_028.backup_session.join("old-data").exists());
        assert_eq!(file_identity(&new_note), new_note_id);
        let cold = final_journal.request.journal_path().with_file_name("old-data");
        for root in [data.as_path(), cold.as_path()] {
            for (name, bytes) in OWNER_FILES { assert_eq!(fs::read(root.join(name)).unwrap(), bytes); }
            assert_eq!(fs::read(root.join(new_note.strip_prefix(data).unwrap())).unwrap(), b"new owner note between releases");
        }
        assert!(!cold.join("resource-data").exists());
        assert_eq!(fs::read(q1_backup.join("old-data/postgres/cluster/fixture-revision")).unwrap(), b"opaque former workspace revision 6");
        assert_eq!(activation::resolve_startup(&parked_023.join("yichen.exe"), Some(data)).unwrap_err(),
            "maintenance.activation_descriptor_required");
        check_owners();
    });
}
