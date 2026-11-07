use super::*;
use yichen_contracts::{LocalFileDirectoryTarget, ServerAuthorizationSnapshot, TransferChecksumAlgorithm,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity, UNIFIED_TRANSFER_PROTOCOL_VERSION};

pub(super) fn validate(inputs: &Inputs) {
    // Grammar and finite budgets only; actual actors, refs and entity proofs
    // still come from the original native/account/A1 owners after bootstrap.
    RegistrationInputs::new();
    let operations = [&inputs.upload, &inputs.download, &inputs.healthy, &inputs.manual, &inputs.expired, &inputs.after_expiry, &inputs.location];
    assert_eq!(operations.iter().collect::<std::collections::BTreeSet<_>>().len(), operations.len());
    for directory in [false, true] {
        picker_request(Path::new(r"I:\synthetic-picker-selection"), directory).validate().unwrap();
    }
    for (operation, name) in [(&inputs.upload, "uploaded.bin"), (&inputs.healthy, "healthy.bin"), (&inputs.after_expiry, "after-expiry.bin")] {
        WorkspaceTransferUploadRequest { workspace_id: "1".repeat(32), picker_item_ref: "2".repeat(64),
            parent_ref: "3".repeat(64), name: name.into(), operation_id: operation.clone() }.validate().unwrap();
    }
    for (operation, name) in [(&inputs.download, "downloaded.bin"), (&inputs.manual, "manually-paused.bin"), (&inputs.expired, "expired.bin"),
        (&inputs.location, "location-rejected.bin")] {
        WorkspaceTransferDownloadRequest { workspace_id: "1".repeat(32), entry_ref: "2".repeat(64),
            expected_revision: "3".repeat(64), expected_total_bytes: (CHUNK * 3 + 19) as u64,
            destination_item_ref: "4".repeat(64), destination_choice: None, name: name.into(), operation_id: operation.clone() }.validate().unwrap();
    }
    for command in ["workspace.transfer.upload", "workspace.transfer.download", "workspace.transfer.query",
        crate::file_picker::SYSTEM_FILE_PICKER_REGISTER_COMMAND] {
        test_command(command, "static fixture envelope", ()).validate().unwrap();
    }
    let binding_entry = LocalFileEntryView { entry_ref: "1".repeat(64), display_name: "Fixture shared files".into(),
        kind: yichen_contracts::LocalFileEntryKind::Directory, revision: "2".repeat(64), byte_length: None, allowed_actions: vec![],
        mutation_actions: None, display_selector: None };
    setup::binding_request(&binding_entry).validate().unwrap();
    let anchor = format!("loc:{}:{:016x}", "2".repeat(64), 1);
    let selector = directory_request(&anchor);
    selector.selector.validate().unwrap();
    file_request(&"1".repeat(32), file_service::ENTER_PUBLISHED_ENTRY, serde_json::to_value(selector).unwrap()).validate().unwrap();
    let list = list_request(&"2".repeat(64));
    list.validate().unwrap();
    file_request(&"1".repeat(32), file_service::LIST, serde_json::to_value(list).unwrap()).validate().unwrap();
    let rule = setup::member_rule(&LocalFileDirectoryTarget { root_id: ROOT_ID.into(), root_security_generation: 1,
        definition_version: 1, directory_anchor: anchor, display_name: "Fixture shared files".into() });
    ServerAuthorizationSnapshot { file_rules: vec![rule], ..Default::default() }.validate().unwrap();

    let identity = UnifiedTransferIdentity { protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
        source_id: "1".repeat(32), transfer_id: "2".repeat(64), idempotency_key: inputs.download.clone() };
    for action in [Action::Query { identity: identity.clone() },
        Action::Pause { identity: identity.clone(), expected_revision: 1 },
        Action::Resume { identity: identity.clone(), expected_revision: 1 },
        Action::FinishUpload { identity: identity.clone(), expected_revision: 1 }] {
        action.validate().unwrap();
    }
    let object = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "3".repeat(64),
        version: "4".repeat(64), binding_generation: 1 };
    let descriptor = UnifiedTransferDescriptor { identity, direction: yichen_contracts::TransferDirection::Download,
        source: object.clone(), sink: object, total_bytes: (CHUNK * 3 + 19) as u64, chunk_bytes: CHUNK as u32,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    descriptor.validate().unwrap();
    assert_eq!(descriptor.chunk_length(0).unwrap(), CHUNK as u32);
    assert_eq!(descriptor.chunk_length(CHUNK as u64).unwrap(), CHUNK as u32);
    assert_eq!(descriptor.chunk_length((CHUNK * 3) as u64).unwrap(), 19);
    let limits = yichen_local_files::FileTransferLimits::default();
    assert!(descriptor.total_bytes <= limits.max_object_bytes && descriptor.chunk_bytes <= limits.max_chunk_bytes);
}
