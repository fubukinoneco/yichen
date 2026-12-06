use super::*;
use crate::{private_control::{PrivateControlLocation, StoredSelectedParent},
    selected_destination_storage::PrivateSlotReference};

fn identity(id: u8) -> StoredIdentity { StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
fn snapshot(id: u8) -> StoredSnapshot { StoredSnapshot { identity: identity(id), directory: true,
    length: 0, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x10 } }
fn bound() -> BoundSinkDestination {
    BoundSinkDestination { root: RootBinding { root_id: "root".into(), label: "fixture".into(),
        host_path_utf16: "I:\\fixture".encode_utf16().collect(), trusted_source_utf16: "I:\\".encode_utf16().collect(),
        network: false, identity: identity(1), security_generation: 7, definition_version: 8,
        published: false, shared_display_name: None, publication_epoch: 0, pending_publication: None,
        private_control: None, continuity: None, identity_quarantine: None,
        source_kind: crate::RootSourceKind::LegacySubtree },
        parent: BoundEntry { root_id: "root".into(), generation: 7, path: vec![], snapshot: snapshot(1),
            directory_bindings: BTreeMap::new(), root_publication: None }, target: None, expected_target_sha256: None }
}
fn selected() -> selected_destination::SelectedDestination {
    let entity = StoredDirectoryIdentityProof { identity: identity(2), creation_time: 1 };
    selected_destination::SelectedDestination { parent: StoredSelectedParent {
        path_utf16: "I:\\fixture".encode_utf16().collect(), trusted_source_utf16: "I:\\".encode_utf16().collect(),
        entity, continuity: RootContinuityEvidence { version: 1, scheme: identity(2).scheme_name().into(),
            provider: RootWindowsProvider::LocalKernelVolume, filesystem_name_utf16: "NTFS".encode_utf16().collect(),
            volume_serial: 1, volume_observation: None, directories: vec![entity], remote_protocol: RootRemoteProtocolObservation::Unavailable { windows_error: 50 },
            session_encryption: None } }, slot: PrivateSlotReference { actor_binding: "a".repeat(64), operation_id: "slot-op".into() }, target: None }
}
fn source() -> DownloadPreparationSource { DownloadPreparationSource { source_id: "source".into(),
    actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
    entry_ref: "a".repeat(64), expected_revision: "b".repeat(64), total_bytes: 0 } }
fn binding(destination: SinkDestination) -> StagingBinding {
    StagingBinding { owner_binding: "a".repeat(64), destination, name: "result.bin".into(), stage_name: "stage-fixture".into(),
        stage_identity: identity(3), stage_creation_time: Some(1), sink_object: TransferObjectRef {
            domain: "system.local_file_manager".into(), object_id: "fixture".into(), version: "version".into(), binding_generation: 1 },
        operation_id: "operation".into(), total_bytes: 0, max_chunk_bytes: 65536, download_receiver: None,
        preparation_source: Some(source()), upload_preparation: None }
}

#[test]
fn bound_sink_plan_and_reservation_keep_exact_legacy_flat_json() {
    let binding = binding(SinkDestination::BoundRoot(bound()));
    #[derive(Serialize)]
    struct Legacy<'a> {
        owner_binding: &'a str, root: &'a RootBinding, parent: &'a BoundEntry, target: &'a Option<BoundEntry>,
        expected_target_sha256: &'a Option<String>, name: &'a str, stage_name: &'a str, stage_identity: StoredIdentity,
        #[serde(skip_serializing_if = "Option::is_none")]
        stage_creation_time: Option<i64>, sink_object: &'a TransferObjectRef, operation_id: &'a str, total_bytes: u64,
        max_chunk_bytes: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        download_receiver: &'a Option<DownloadReceiverBinding>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preparation_source: &'a Option<DownloadPreparationSource>,
        #[serde(skip_serializing_if = "Option::is_none")]
        upload_preparation: &'a Option<UploadPreparationSource>,
    }
    let bound = binding.bound().unwrap();
    let legacy = Legacy { owner_binding: &binding.owner_binding, root: &bound.root, parent: &bound.parent,
        target: &bound.target, expected_target_sha256: &bound.expected_target_sha256, name: &binding.name,
        stage_name: &binding.stage_name, stage_identity: binding.stage_identity, stage_creation_time: binding.stage_creation_time,
        sink_object: &binding.sink_object, operation_id: &binding.operation_id, total_bytes: binding.total_bytes,
        max_chunk_bytes: binding.max_chunk_bytes, download_receiver: &binding.download_receiver,
        preparation_source: &binding.preparation_source, upload_preparation: &binding.upload_preparation };
    let bytes = serde_json::to_vec(&legacy).unwrap();
    assert_eq!(serde_json::to_vec(&binding).unwrap(), bytes);
    let decoded: StagingBinding = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(decoded.destination, binding.destination);
    let plan = download_preparation::PreparationPlan { source: source(), destination: binding.destination.clone(),
        name: "result.bin".into(), stage_name: "stage-fixture".into(), max_chunk_bytes: 65536 };
    let old = serde_json::json!({"source":plan.source,"root":bound.root,"parent":bound.parent,
        "name":plan.name,"stage_name":plan.stage_name,"max_chunk_bytes":plan.max_chunk_bytes});
    assert_eq!(serde_json::to_value(&plan).unwrap(), old);
    let decoded: download_preparation::PreparationPlan = serde_json::from_value(old).unwrap();
    assert_eq!(decoded.destination, plan.destination);
    let old = serde_json::json!({"root_id":"root","root_generation":7,
        "parent":{"identity":identity(1),"creation_time":1},"name_utf16":[112],"created":null});
    let reservation: PrivateControlReservation = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&reservation).unwrap(), old);
    assert!(matches!(reservation.location, PrivateControlLocation::BoundRoot { .. }));
}

#[test]
fn selected_destinations_reject_hybrid_missing_proof_and_remote_bound_use() {
    let selected = selected();
    let binding = binding(SinkDestination::NativeOwnerSelectedDestination(selected.clone()));
    let value = serde_json::to_value(&binding).unwrap();
    let decoded: StagingBinding = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(decoded.destination, binding.destination);
    assert!(matches!(decoded.bound(), Err(FileError::Denied)));
    for key in ["root", "parent", "target", "expected_target_sha256"] {
        let mut mixed = value.clone(); mixed[key] = serde_json::Value::Null;
        assert!(serde_json::from_value::<StagingBinding>(mixed).is_err(), "hybrid {key}");
    }
    for field in ["parent", "slot"] {
        let mut missing = value.clone(); missing["selected_destination"].as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<StagingBinding>(missing).is_err());
    }
    let mut malformed = value.clone(); malformed["selected_destination"]["parent"]["entity"]["creation_time"] = 0.into();
    assert!(serde_json::from_value::<StagingBinding>(malformed).is_err());
    let reservation = PrivateControlReservation { location: PrivateControlLocation::NativeOwnerSelectedParent(selected.parent.clone()),
        parent: selected.parent.entity, name_utf16: vec![112], created: None };
    let mut mixed = serde_json::to_value(reservation).unwrap(); mixed["root_id"] = "root".into(); mixed["root_generation"] = 7.into();
    assert!(serde_json::from_value::<PrivateControlReservation>(mixed).is_err());
    assert!(selected_source::SelectedRoute::from_directory_path(PathBuf::from(r"I:\").as_path()).is_ok());
    for invalid in [r"relative\folder", r"I:\fixture\..\sibling", r"I:\fixture\alternate:stream"] {
        assert!(selected_source::SelectedRoute::from_directory_path(PathBuf::from(invalid).as_path()).is_err());
    }
}

#[test]
fn original_download_selection_cannot_change_parent_name_or_source() {
    for destination in [SinkDestination::BoundRoot(bound()),
        SinkDestination::NativeOwnerSelectedDestination(selected())] {
        let plan = download_preparation::PreparationPlan { source: source(), destination,
            name: "result.bin".into(), stage_name: "stage-fixture".into(), max_chunk_bytes: 65536 };
        for same in [r"I:\fixture", r"\\?\i:\fixture"] {
            selection_admission::selected_preparation_matches(&plan, PathBuf::from(same).as_path(),
                "result.bin", &source()).unwrap();
        }
        for changed in [r"I:\sibling", r"I:\fixture\child", r"J:\fixture"] {
            assert_eq!(selection_admission::selected_preparation_matches(&plan,
                PathBuf::from(changed).as_path(), "result.bin", &source()), Err(FileError::Conflict));
        }
        assert_eq!(selection_admission::selected_preparation_matches(&plan,
            PathBuf::from(r"I:\fixture").as_path(), "renamed.bin", &source()), Err(FileError::Conflict));
        let mut other = source();
        other.entry_ref = "c".repeat(64);
        assert_eq!(selection_admission::selected_preparation_matches(&plan,
            PathBuf::from(r"I:\fixture").as_path(), "result.bin", &other), Err(FileError::Conflict));
    }
    let mut destination = bound();
    destination.parent.path.push(BoundComponent { name: "child".encode_utf16().collect(),
        identity: identity(2), creation_time: Some(1) });
    let plan = download_preparation::PreparationPlan { source: source(), destination: SinkDestination::BoundRoot(destination),
        name: "result.bin".into(), stage_name: "stage-fixture".into(), max_chunk_bytes: 65536 };
    selection_admission::selected_preparation_matches(&plan, PathBuf::from(r"I:\fixture\child").as_path(),
        "result.bin", &source()).unwrap();
    assert_eq!(selection_admission::selected_preparation_matches(&plan, PathBuf::from(r"I:\fixture").as_path(),
        "result.bin", &source()), Err(FileError::Conflict));
}
