use super::*;
use crate::{receiver_preparation::StoredDownloadPreparation,
    selected_destination_storage::PrivateSlotReference, DownloadPreparationState};

fn identity(id: u8) -> StoredIdentity {
    StoredIdentity::WindowsFileId128 { volume: 7, file_id: [id; 16] }
}
fn snapshot(id: u8, directory: bool) -> StoredSnapshot {
    StoredSnapshot { identity: identity(id), directory, length: if directory { 0 } else { 11 },
        creation_time: 10, last_write_time: 20, change_time: 30, attributes: if directory { 0x10 } else { 0 } }
}
fn selected() -> SelectedDestination {
    let parent = StoredDirectoryIdentityProof { identity: identity(1), creation_time: 10 };
    SelectedDestination { parent: StoredSelectedParent {
        path_utf16: r"I:\fixture".encode_utf16().collect(), trusted_source_utf16: r"I:\".encode_utf16().collect(),
        entity: parent, continuity: RootContinuityEvidence { version: 1, scheme: identity(1).scheme_name().into(),
            provider: RootWindowsProvider::LocalKernelVolume, filesystem_name_utf16: "NTFS".encode_utf16().collect(),
            volume_serial: 7, volume_observation: None, directories: vec![parent, StoredDirectoryIdentityProof { identity: identity(4), creation_time: 9 }],
            remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 50 }, session_encryption: None } },
        slot: PrivateSlotReference { actor_binding: "a".repeat(64), operation_id: "private-slot".into() },
        target: Some(SelectedOverwriteTarget { name_utf16: "existing.bin".encode_utf16().collect(),
            snapshot: snapshot(2, false), sha256: "b".repeat(64) }) }
}
fn source() -> DownloadPreparationSource {
    DownloadPreparationSource { source_id: "source".into(), actor: TransferActor::ServerMember {
        member_id: "member".into(), device_id: "device".into() }, entry_ref: "c".repeat(64),
        expected_revision: "d".repeat(64), total_bytes: 5 }
}
fn record() -> StoredDownloadPreparation {
    let destination = SinkDestination::NativeOwnerSelectedDestination(selected());
    let (target, _) = overwrite_proof(&destination).unwrap();
    let plan = download_preparation::PreparationPlan { source: source(), destination: destination.clone(),
        name: "existing.bin".into(), stage_name: "stage-original".into(), max_chunk_bytes: 4 };
    let binding = StagingBinding { owner_binding: "a".repeat(64), destination, name: plan.name.clone(),
        stage_name: plan.stage_name.clone(), stage_identity: identity(3), stage_creation_time: Some(10),
        sink_object: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "original".into(),
            version: object_revision(target), binding_generation: 1 }, operation_id: "original-operation".into(),
        total_bytes: source().total_bytes, max_chunk_bytes: 4, download_receiver: None,
        preparation_source: Some(source()), upload_preparation: None };
    StoredDownloadPreparation { staging_id: "original".into(), root_id: None,
        plan: serde_json::to_value(plan).unwrap(), binding: Some(serde_json::to_value(binding).unwrap()),
        descriptor: None, state: DownloadPreparationState::Prepared, updated_at: 1 }
}

fn bound() -> BoundSinkDestination {
    let parent = BoundEntry { root_id: "bound-root".into(), generation: 7, path: vec![], snapshot: snapshot(1, true),
        directory_bindings: BTreeMap::new(), root_publication: None };
    let mut target = parent.clone();
    target.path.push(BoundComponent { name: "existing.bin".encode_utf16().collect(), identity: identity(2), creation_time: Some(10) });
    target.snapshot = snapshot(2, false);
    BoundSinkDestination { root: RootBinding { root_id: parent.root_id.clone(), label: "fixture".into(),
        host_path_utf16: r"I:\fixture".encode_utf16().collect(), trusted_source_utf16: r"I:\".encode_utf16().collect(),
        network: false, identity: identity(1), security_generation: 7, definition_version: 1, published: false,
        shared_display_name: None, publication_epoch: 0, pending_publication: None, private_control: None,
        continuity: None, identity_quarantine: None, source_kind: crate::RootSourceKind::LegacySubtree },
        parent, target: Some(target), expected_target_sha256: Some("b".repeat(64)) }
}

#[test]
fn selected_overwrite_requires_one_complete_same_volume_entity_hash_pair() {
    let selected = selected();
    selected.validate().unwrap();
    let original = serde_json::to_value(SinkDestination::NativeOwnerSelectedDestination(selected.clone())).unwrap();
    for missing in ["name_utf16", "snapshot", "sha256"] {
        let mut value = original.clone();
        value["selected_destination"]["target"].as_object_mut().unwrap().remove(missing);
        assert!(serde_json::from_value::<SinkDestination>(value).is_err(), "incomplete {missing}");
    }
    let mut value = original.clone(); value["selected_destination"]["target"]["raw_path"] = "I:\\other.bin".into();
    assert!(serde_json::from_value::<SinkDestination>(value).is_err());
    for change in 0..5 {
        let mut selected = selected.clone();
        let target = selected.target.as_mut().unwrap();
        match change {
            0 => target.snapshot.directory = true,
            1 => target.snapshot.creation_time = 0,
            2 => target.snapshot.identity = StoredIdentity::WindowsFileId128 { volume: 8, file_id: [2; 16] },
            3 => target.sha256 = "not-a-hash".into(),
            _ => target.name_utf16 = "existing.bin:stream".encode_utf16().collect(),
        }
        assert_eq!(selected.validate(), Err(FileError::StorageIntegrity));
    }
    let mut create = selected; create.target = None;
    let legacy = serde_json::to_value(SinkDestination::NativeOwnerSelectedDestination(create)).unwrap();
    assert!(!legacy["selected_destination"].as_object().unwrap().contains_key("target"));
}

#[test]
fn selected_overwrite_durable_plan_and_stage_cannot_change_choice_entity_hash_or_version() {
    download_preparation::decode(&record()).unwrap();
    for change in 0..6 {
        let mut record = record();
        let binding = record.binding.as_mut().unwrap();
        match change {
            0 => { binding["selected_destination"].as_object_mut().unwrap().remove("target"); }
            1 => binding["selected_destination"]["target"]["snapshot"]["creation_time"] = 11.into(),
            2 => binding["selected_destination"]["target"]["sha256"] = "e".repeat(64).into(),
            3 => binding["sink_object"]["version"] = "e".repeat(64).into(),
            4 => binding["name"] = "replacement.bin".into(),
            _ => record.plan["selected_destination"]["target"]["sha256"] = "e".repeat(64).into(),
        }
        assert_eq!(download_preparation::decode(&record).err(), Some(FileError::StorageIntegrity));
    }
}

#[test]
fn selected_overwrite_target_name_is_exact_and_native_file_choice_is_not_a_folder_or_traversal() {
    let destination = SinkDestination::NativeOwnerSelectedDestination(selected());
    validate_download_destination(&destination, "existing.bin").unwrap();
    assert_eq!(validate_download_destination(&destination, "Existing.bin"), Err(FileError::StorageIntegrity));
    for path in [r"I:\fixture\existing.bin", r"\\?\i:\fixture\existing.bin"] {
        let (parent, name) = selected_existing_path(Path::new(path)).unwrap();
        assert_eq!(name, "existing.bin");
        let plan = download_preparation::PreparationPlan { source: source(), destination: destination.clone(),
            name: name.clone(), stage_name: "stage-original".into(), max_chunk_bytes: 4 };
        selection_admission::selected_preparation_matches(&plan, &parent, &name, &source()).unwrap();
    }
    for path in [r"relative\existing.bin", r"I:\", r"I:\fixture\..\existing.bin", r"I:\fixture\existing.bin:stream"] {
        assert_eq!(selected_existing_path(Path::new(path)), Err(FileError::InvalidRequest));
    }
}

#[test]
fn selected_overwrite_original_commit_fingerprint_includes_the_target_pair() {
    let original = record();
    let binding = original.binding.unwrap();
    let original_digest = hex(&Sha256::digest(serde_json::to_vec(&binding).unwrap()));
    for change in 0..3 {
        let mut next = binding.clone();
        match change {
            0 => next["selected_destination"]["target"]["sha256"] = "e".repeat(64).into(),
            1 => next["selected_destination"]["target"]["snapshot"]["change_time"] = 31.into(),
            _ => { next["selected_destination"].as_object_mut().unwrap().remove("target"); }
        }
        assert_ne!(hex(&Sha256::digest(serde_json::to_vec(&next).unwrap())), original_digest);
    }
}

#[test]
fn selected_overwrite_bound_durable_plan_retains_pair_without_changing_legacy_create_plan() {
    let destination = SinkDestination::BoundRoot(bound());
    validate_download_destination(&destination, "existing.bin").unwrap();
    let mut record = record();
    let mut plan: download_preparation::PreparationPlan = serde_json::from_value(record.plan).unwrap();
    let mut binding: StagingBinding = serde_json::from_value(record.binding.take().unwrap()).unwrap();
    plan.destination = destination.clone(); binding.destination = destination;
    record.root_id = Some("bound-root".into());
    record.plan = serde_json::to_value(&plan).unwrap(); record.binding = Some(serde_json::to_value(binding).unwrap());
    assert!(record.plan["target"].is_object());
    assert_eq!(record.plan["expected_target_sha256"], "b".repeat(64));
    download_preparation::decode(&record).unwrap();
    for half in 0..2 {
        let mut value = bound();
        if half == 0 { value.target = None; } else { value.expected_target_sha256 = None; }
        assert_eq!(validate_download_destination(&SinkDestination::BoundRoot(value), "existing.bin"), Err(FileError::StorageIntegrity));
    }
    let mut legacy_target = bound();
    legacy_target.target.as_mut().unwrap().path.last_mut().unwrap().creation_time = None;
    validate_download_destination(&SinkDestination::BoundRoot(legacy_target), "existing.bin").unwrap();
    let SinkDestination::BoundRoot(mut create) = plan.destination else { panic!("bound plan") };
    create.target = None; create.expected_target_sha256 = None;
    plan.destination = SinkDestination::BoundRoot(create);
    let legacy = serde_json::to_value(plan).unwrap();
    assert!(legacy.get("target").is_none()); assert!(legacy.get("expected_target_sha256").is_none());
}
