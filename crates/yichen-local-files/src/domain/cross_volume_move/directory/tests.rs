use super::*;

fn snapshot(volume: u64, id: u8, directory: bool, length: u64) -> StoredSnapshot {
    StoredSnapshot {
        identity: StoredIdentity::WindowsFileId128 {
            volume,
            file_id: [id; 16],
        },
        directory,
        length,
        creation_time: 10,
        last_write_time: 11,
        change_time: 12,
        attributes: if directory { 0x10 } else { 0x20 },
    }
}

fn root(volume: u64, id: u8) -> RootBinding {
    RootBinding {
        root_id: format!("root-{volume}"),
        label: "Synthetic".into(),
        host_path_utf16: vec![73, 58, 92],
        trusted_source_utf16: vec![73, 58, 92],
        network: false,
        identity: snapshot(volume, id, true, 0).identity,
        security_generation: 1,
        definition_version: 1,
        published: false,
        shared_display_name: None,
        publication_epoch: 0,
        pending_publication: None,
        private_control: Some(PrivateControlBinding {
            name_utf16: "private".encode_utf16().collect(),
            identity: snapshot(volume, id + 1, true, 0).identity,
        }),
        continuity: None,
        identity_quarantine: None,
        source_kind: crate::RootSourceKind::LegacySubtree,
    }
}

fn bound(root: &RootBinding, snapshot: StoredSnapshot) -> BoundEntry {
    BoundEntry {
        root_id: root.root_id.clone(),
        generation: 1,
        path: Vec::new(),
        snapshot,
        directory_bindings: BTreeMap::new(),
        root_publication: None,
    }
}

pub(super) fn plan() -> DirectoryMovePlan {
    let source_root = root(7, 1);
    let destination_root = root(9, 4);
    let source_parent = bound(&source_root, snapshot(7, 1, true, 0));
    let mut source = bound(&source_root, snapshot(7, 3, true, 0));
    source.path.push(BoundComponent {
        name: "source".encode_utf16().collect(),
        identity: source.snapshot.identity,
        creation_time: Some(10),
    });
    let parent = bound(&destination_root, snapshot(9, 4, true, 0));
    let mut file = StoredMoveMetadata {
        source: snapshot(7, 6, false, 3),
        last_access_time: 13,
        streams: vec![
            StoredMoveStream {
                name_utf16: Vec::new(),
                offset: 0,
                length: 3,
            },
            StoredMoveStream {
                name_utf16: ":note:$DATA".encode_utf16().collect(),
                offset: 3,
                length: 2,
            },
        ],
        extended_attributes: Vec::new(),
        total_bytes: 5,
    };
    let first = file.clone();
    file.source = snapshot(7, 7, false, 0);
    file.streams = vec![StoredMoveStream {
        name_utf16: Vec::new(),
        offset: 0,
        length: 0,
    }];
    file.total_bytes = 0;
    let nodes = vec![
        TreeNode {
            relative: Vec::new(),
            directory: Some(DirectoryMetadata {
                source: source.snapshot,
                last_access_time: 13,
                extended_attributes: Vec::new(),
            }),
            file: None,
            offset: 0,
        },
        TreeNode {
            relative: vec!["a.bin".encode_utf16().collect()],
            directory: None,
            file: Some(first),
            offset: 0,
        },
        TreeNode {
            relative: vec!["empty.bin".encode_utf16().collect()],
            directory: None,
            file: Some(file),
            offset: 5,
        },
    ];
    let actor = "a".repeat(64);
    let operation = "1".repeat(32);
    let request_digest = "b".repeat(64);
    let context = AuthenticatedTransferContext {
        source_id: "source-workspace".into(),
        actor: TransferActor::LocalCaller {
            caller_id: "owner".into(),
            device_id: "device".into(),
        },
        session_binding: "scope".into(),
        connection_epoch: 1,
    };
    let object = TransferObjectRef {
        domain: "system.local_file_manager".into(),
        object_id: "pending".into(),
        version: "pending".into(),
        binding_generation: 1,
    };
    let mut plan = DirectoryMovePlan {
        version: 1,
        kind: "cross_volume_directory_move".into(),
        actor_binding: actor.clone(),
        operation_id: operation.clone(),
        request_digest: request_digest.clone(),
        source_root,
        source,
        source_parent,
        destination_root,
        parent,
        name: "destination".into(),
        nodes: nodes.clone(),
        descriptor: UnifiedTransferDescriptor {
            identity: canonical_transfer_identity(&context.source_id, &context.actor, &operation)
                .unwrap(),
            direction: TransferDirection::LocalCopy,
            source: object.clone(),
            sink: object,
            total_bytes: 5,
            chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: None,
        },
        staging_id: "synthetic-stage".into(),
        stage_name: "stage-synthetic-stage".into(),
        recycle_id: "synthetic-recycle".into(),
        phases: manifest::phases(&actor, &operation, &request_digest, &nodes).unwrap(),
        digest_cache: Arc::new(std::sync::OnceLock::new()),
    };
    plan.descriptor.source = plan.source_object().unwrap();
    plan.descriptor.sink = plan.sink_object().unwrap();
    plan
}

#[test]
fn directory_manifest_binds_whole_tree_ads_empty_files_and_single_source_retirement() {
    let original = plan();
    original.validate().unwrap();
    assert_eq!(
        original
            .phases
            .iter()
            .filter(|phase| phase.role == "source")
            .count(),
        1
    );
    assert_eq!(original.phases[original.role("source", 0).unwrap()].node, 0);
    assert_eq!(original.nodes[1].file.as_ref().unwrap().total_bytes, 5);
    assert_eq!(original.nodes[2].offset, 5);
    let encoded = serde_json::to_value(&original).unwrap();
    let loaded: DirectoryMovePlan = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(loaded.digest().unwrap(), original.digest().unwrap());
    for change in 0..6 {
        let mut changed: DirectoryMovePlan = serde_json::from_value(encoded.clone()).unwrap();
        match change {
            0 => changed.source_root.security_generation += 1,
            1 => changed.source.path[0].creation_time = Some(20),
            2 => changed.nodes[1].relative[0] = "../foreign".encode_utf16().collect(),
            3 => {
                changed.nodes[1].file.as_mut().unwrap().streams[1].name_utf16 =
                    ":other:$DATA".encode_utf16().collect()
            }
            4 => changed.descriptor.total_bytes += 1,
            _ => {
                let ordinal = changed.role("source", 0).unwrap();
                changed.phases[ordinal].node = 1;
            }
        }
        assert!(changed.validate().is_err(), "change {change}");
    }
}

#[test]
fn directory_phase_unknown_never_becomes_completion_or_fresh_replay() {
    use super::storage::PhaseRecord;
    let mut record = PhaseRecord {
        intent: StoredIntent {
            actor_binding: "a".repeat(64),
            operation_id: "1".repeat(32),
            request_digest: "b".repeat(64),
            payload: Value::Null,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        },
        phase: "planned".into(),
        evidence: None,
    };
    assert!(!record.uncertain());
    assert!(!record.applied());
    record.intent.accepted_sequence = Some(9);
    assert!(record.uncertain());
    assert!(!record.applied());
    record.intent.state = LocalFileEffectState::ReconcileRequired;
    assert!(record.uncertain());
    assert!(!record.applied());
    record.phase = "destination_applied".into();
    record.evidence = Some(json!({"physical_file_exists":true}));
    assert!(record.uncertain());
    assert!(!record.applied());
}
