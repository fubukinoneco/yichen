const SOURCE_TEST_BUILTIN_ID: &str = "yichen.research_reader";

fn metadata_source_record(
    person_id: &str,
    workspace_id: &str,
    component_id: &str,
    instance_id: &str,
    version: &str,
) -> ComponentInstancePersistenceRecord {
    ComponentInstancePersistenceRecord {
        record: ComponentInstanceRecord {
            contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: instance_id.into(),
            component_id: component_id.into(),
            component_version: version.into(),
            person_id: person_id.into(),
            workspace_id: workspace_id.into(),
            desktop_session_id: "desktop-personal".into(),
            instance_label: Some("Preserved metadata".into()),
            state: ComponentInstanceState::Active,
            revision: 7,
            created_at_unix_ms: 1,
        },
        desired_state: ComponentInstanceState::Active,
    }
}

fn metadata_source_access(instance: &ComponentInstanceRecord) -> InstanceAccessRequest {
    InstanceAccessRequest {
        contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
        instance_id: instance.instance_id.clone(),
        person_id: instance.person_id.clone(),
        workspace_id: instance.workspace_id.clone(),
    }
}

#[test]
fn metadata_sources_pending_survive_builtin_save_without_reloading_runtime_or_commands() {
    let fixture = PersistentHostFixture::new();
    let person_id = persistent_person('a');
    let seed = fixture.host();
    let builtin = create_instance_for(&seed, SOURCE_TEST_BUILTIN_ID, &person_id);
    let deferred = metadata_source_record(
        &person_id,
        "workspace-01",
        "user.source_test",
        "instance-metadata-pending",
        "0.2.0",
    );
    let mut records = seed
        .metadata
        .as_ref()
        .unwrap()
        .load(&person_id)
        .unwrap()
        .records;
    records.push(deferred.clone());
    seed.metadata
        .as_ref()
        .unwrap()
        .save(&person_id, &records)
        .unwrap();
    drop(seed);

    let host = fixture.host();
    host.ensure_person_loaded(&person_id, "workspace-01")
        .unwrap();
    assert_eq!(
        host.deferred_metadata_sources.lock().unwrap()[&person_id][&deferred.record.instance_id],
        MetadataSourceDeferral::NotBound
    );
    assert!(host.instances.get(&deferred.record.instance_id).is_err());
    assert!(
        host.runtime
            .get(&metadata_source_access(&deferred.record))
            .is_err()
    );
    assert!(
        host.authorize_standard_tool_scope(
            &deferred.record.component_id,
            &deferred.record.instance_id,
            &person_id,
            "yichen.user_data",
            &["user_data.read"]
        )
        .is_err()
    );
    let before = host.runtime.get(&metadata_source_access(&builtin)).unwrap();
    let revision = host
        .commands
        .control_revision(&builtin.instance_id, &person_id, "workspace-01")
        .unwrap();
    let command = host
        .commands
        .enqueue(
            &builtin.component_id,
            &format!("{}.content.test", builtin.component_id),
            &builtin.instance_id,
            revision,
            serde_json::json!({"kind":"metadata-preservation"}),
            &person_id,
            "workspace-01",
        )
        .unwrap();
    host.handle_instance_metadata_update(
        CommandEnvelope::new(
            trace(),
            "metadata-save-with-pending-source",
            COMPONENT_INSTANCE_METADATA_UPDATE_COMMAND,
            ComponentInstanceMetadataUpdateRequest {
                instance_id: builtin.instance_id.clone(),
                expected_revision: builtin.revision,
                instance_label: Some("Builtin renamed".into()),
            },
        )
        .unwrap(),
        Some((person_id.clone(), "workspace-01".into())),
    )
    .unwrap();
    host.ensure_person_loaded(&person_id, "workspace-01")
        .unwrap();
    assert_eq!(
        host.runtime.get(&metadata_source_access(&builtin)).unwrap(),
        before
    );
    let pulled = host
        .commands
        .pull(
            &ComponentInstanceCommandPullRequest {
                contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                instance_id: builtin.instance_id.clone(),
                limit: 8,
            },
            &person_id,
            "workspace-01",
        )
        .unwrap();
    assert_eq!(pulled.commands, vec![command]);
    let saved = host
        .metadata
        .as_ref()
        .unwrap()
        .load(&person_id)
        .unwrap()
        .records;
    assert!(saved.contains(&deferred));
    assert_eq!(saved.len(), 2);
    assert!(host.instances.get(&deferred.record.instance_id).is_err());
    assert_eq!(
        host.dormant_records.lock().unwrap()[&person_id],
        vec![deferred.clone()]
    );
    host.clear_person(&person_id).unwrap();
    assert!(
        !host
            .dormant_records
            .lock()
            .unwrap()
            .contains_key(&person_id)
    );
    assert!(
        !host
            .deferred_metadata_sources
            .lock()
            .unwrap()
            .contains_key(&person_id)
    );
    assert!(
        host.metadata
            .as_ref()
            .unwrap()
            .load(&person_id)
            .unwrap()
            .records
            .contains(&deferred)
    );
}

#[test]
fn metadata_sources_unavailable_do_not_classify_known_builtins_as_failed() {
    let host = DesktopComponentState::new().unwrap();
    let author = host.authors.manifest(SOURCE_TEST_BUILTIN_ID).unwrap();
    let mut known = metadata_source_record(
        "source-person",
        "source-workspace",
        &author.component_id,
        "instance-known-source",
        &author.component_version,
    );
    known.record.created_at_unix_ms = 2;
    let unavailable = metadata_source_record(
        "source-person",
        "source-workspace",
        "user.source_test",
        "instance-source-unavailable",
        "0.2.0",
    );
    let normalized = host
        .normalize_persistable_records_with_sources(
            "source-person",
            vec![unavailable.clone(), known.clone()],
            &BTreeMap::new(),
            |_, _| Err("component.source_integrity_mismatch"),
        )
        .unwrap();
    assert_eq!(normalized.records, vec![known]);
    assert_eq!(normalized.deferred, vec![unavailable.clone()]);
    assert!(normalized.rejected.is_empty());
    assert_eq!(
        normalized.deferrals[&unavailable.record.instance_id],
        MetadataSourceDeferral::Unavailable("component.source_integrity_mismatch")
    );
    for error in [
        "identity.authentication_required",
        "component.source_context_mismatch",
        "component.source_invalid",
    ] {
        assert!(
            matches!(host.normalize_persistable_records_with_sources("source-person", vec![unavailable.clone()],
            &BTreeMap::new(), |_, _| Err(error)), Err(actual) if actual == error)
        );
    }
}

#[test]
fn metadata_sources_disabled_and_corrupt_keep_records_but_release_changes_are_accepted() {
    use yichen_mod_store::RuntimeAdmissionState;
    let host = DesktopComponentState::new().unwrap();
    let original = metadata_source_record(
        "source-person",
        "source-workspace",
        "user.source_test",
        "instance-source-original",
        "0.2.0",
    );
    for (version, state, failure, expected) in [
        (
            "0.2.0",
            RuntimeAdmissionState::Disabled,
            None,
            MetadataSourceDeferral::ComponentUnavailable,
        ),
        (
            "0.2.0",
            RuntimeAdmissionState::Active,
            Some("component.source_integrity_mismatch"),
            MetadataSourceDeferral::Unavailable("component.source_integrity_mismatch"),
        ),
    ] {
        let source = crate::component_source_snapshot::tests::metadata_fixture_source(
            version, state, failure,
        );
        let normalized = host
            .normalize_persistable_records_with_sources(
                "source-person",
                vec![original.clone()],
                &BTreeMap::new(),
                |_, _| Ok(Some(Arc::clone(&source))),
            )
            .unwrap();
        assert!(normalized.records.is_empty());
        assert!(normalized.rejected.is_empty());
        assert_eq!(normalized.deferred, vec![original.clone()]);
        assert_eq!(normalized.deferrals[&original.record.instance_id], expected);
    }
    for version in ["0.1.0", "0.3.0"] {
        let source = crate::component_source_snapshot::tests::metadata_fixture_source(
            version,
            RuntimeAdmissionState::Active,
            None,
        );
        let normalized = host
            .normalize_persistable_records_with_sources(
                "source-person",
                vec![original.clone()],
                &BTreeMap::new(),
                |_, _| Ok(Some(Arc::clone(&source))),
            )
            .unwrap();
        assert_eq!(normalized.records, vec![original.clone()]);
        assert!(normalized.deferred.is_empty());
        assert!(normalized.rejected.is_empty());
    }
    assert!(host.instances.get(&original.record.instance_id).is_err());
    assert!(
        host.runtime
            .get(&metadata_source_access(&original.record))
            .is_err()
    );
}

#[test]
fn metadata_sources_confirmed_absence_clears_only_instance_metadata() {
    use yichen_mod_store::RuntimeAdmissionState;
    let host = DesktopComponentState::new().unwrap();
    for (component_id, state) in [
        ("user.never_installed", RuntimeAdmissionState::Active),
        ("user.source_test", RuntimeAdmissionState::Uninstalled),
    ] {
        let record = metadata_source_record(
            "source-person",
            "source-workspace",
            component_id,
            "instance-absent",
            "0.2.0",
        );
        let source =
            crate::component_source_snapshot::tests::metadata_fixture_source("0.2.0", state, None);
        let normalized = host
            .normalize_persistable_records_with_sources(
                "source-person",
                vec![record],
                &BTreeMap::new(),
                |_, _| Ok(Some(Arc::clone(&source))),
            )
            .unwrap();
        assert!(normalized.records.is_empty());
        assert!(normalized.deferred.is_empty());
        assert_eq!(normalized.rejected.len(), 1);
        assert_eq!(
            normalized.rejected[0].cause_code,
            "component.metadata_rejection.source_confirmed_absent"
        );
    }
}

#[test]
fn metadata_sources_ready_does_not_implicitly_resume_a_preserved_record() {
    let host = DesktopComponentState::new().unwrap();
    let original = metadata_source_record(
        "source-person",
        "source-workspace",
        "user.source_test",
        "instance-source-deferred",
        "0.2.0",
    );
    let source = crate::component_source_snapshot::tests::metadata_fixture_source(
        "0.2.0",
        yichen_mod_store::RuntimeAdmissionState::Active,
        None,
    );
    let preserved = BTreeMap::from([(
        original.record.instance_id.clone(),
        MetadataSourceDeferral::NotBound,
    )]);
    let mut looked_up = false;
    let normalized = host
        .normalize_persistable_records_with_sources(
            "source-person",
            vec![original.clone()],
            &preserved,
            |_, _| {
                looked_up = true;
                Ok(Some(Arc::clone(&source)))
            },
        )
        .unwrap();
    assert!(
        !looked_up,
        "ordinary persistence must not implement explicit deferred resume"
    );
    assert!(normalized.records.is_empty());
    assert_eq!(normalized.deferred, vec![original]);
    assert!(host.instances.list().unwrap().is_empty());
    let mut builtin = system_journal_author_manifest();
    builtin.instance_rules.scope = ComponentInstanceScope::Person;
    builtin.instance_rules.cardinality = ComponentInstancePolicy::Limited { max_instances: 1 };
    let passive = metadata_source_record(
        "source-person",
        "source-workspace",
        &builtin.component_id,
        "instance-old-builtin-metadata",
        "99.0.0",
    );
    host.dormant_records
        .lock()
        .unwrap()
        .insert("source-person".into(), vec![passive.clone()]);
    host.deferred_metadata_sources.lock().unwrap().insert(
        "source-person".into(),
        BTreeMap::from([(
            passive.record.instance_id,
            MetadataSourceDeferral::ComponentUnavailable,
        )]),
    );
    host.ensure_person_scope_create_capacity(
        "source-person",
        &builtin.component_id,
        Some(&builtin),
    )
    .unwrap();
    host.deferred_metadata_sources.lock().unwrap().clear();
    assert_eq!(
        host.ensure_person_scope_create_capacity(
            "source-person",
            &builtin.component_id,
            Some(&builtin)
        ),
        Err("component.instance_create_capacity_reached")
    );
}

#[test]
fn metadata_sources_deferral_never_bypasses_base_owner_shape_duplicate_or_terminal_checks() {
    let host = DesktopComponentState::new().unwrap();
    let original = metadata_source_record(
        "source-person",
        "source-workspace",
        "user.source_test",
        "instance-source-base",
        "0.2.0",
    );
    let mut duplicate = original.clone();
    duplicate.record.created_at_unix_ms += 1;
    let mut other = original.clone();
    other.record.instance_id = "instance-other-person".into();
    other.record.person_id = "other-person".into();
    let mut invalid = original.clone();
    invalid.record.instance_id = "instance-invalid-shape".into();
    invalid.record.revision = 0;
    let mut terminal = original.clone();
    terminal.record.instance_id = "instance-terminal-source".into();
    terminal.record.state = ComponentInstanceState::Destroyed;
    let records = vec![original.clone(), duplicate, other, invalid, terminal];
    let forced = records
        .iter()
        .map(|record| {
            (
                record.record.instance_id.clone(),
                MetadataSourceDeferral::NotBound,
            )
        })
        .collect();
    let normalized = host
        .normalize_persistable_records_with_sources("source-person", records, &forced, |_, _| {
            panic!("base-invalid or already-deferred records must not acquire a source")
        })
        .unwrap();
    assert_eq!(normalized.deferred, vec![original]);
    assert_eq!(normalized.rejected.len(), 4);
    assert_eq!(
        normalized
            .rejected
            .iter()
            .filter(|failure| failure.cause_code == "component.metadata_rejection.invalid_record")
            .count(),
        2
    );
    assert!(
        normalized
            .rejected
            .iter()
            .any(|failure| failure.cause_code == "component.metadata_rejection.duplicate_instance")
    );
    assert!(
        normalized
            .rejected
            .iter()
            .any(|failure| failure.cause_code == "component.metadata_rejection.terminal_lifecycle")
    );
}

#[test]
fn metadata_sources_union_conflict_and_capacity_failure_do_not_prune_old_records() {
    let fixture = PersistentHostFixture::new();
    let person_id = persistent_person('b');
    let seed = fixture.host();
    let count = crate::component_instance_persistence::MAX_PERSISTED_COMPONENT_INSTANCES;
    let old = (0..count)
        .map(|index| {
            metadata_source_record(
                &person_id,
                "workspace-01",
                "user.source_test",
                &format!("instance-deferred-limit-{index:03}"),
                "0.2.0",
            )
        })
        .collect::<Vec<_>>();
    seed.metadata
        .as_ref()
        .unwrap()
        .save(&person_id, &old)
        .unwrap();
    drop(seed);
    let host = fixture.host();
    host.ensure_person_loaded(&person_id, "workspace-01")
        .unwrap();
    let path = fixture
        .component_directory(&person_id)
        .join("instances-v2.json");
    let before = fs::read(&path).unwrap();
    let create = CommandEnvelope::new(
        trace(),
        "metadata-limit-preserve-deferred",
        COMPONENT_INSTANCE_CREATE_COMMAND,
        ComponentInstanceCreateRequest {
            catalog: host.catalog_snapshot().unwrap().catalog,
            component_id: SOURCE_TEST_BUILTIN_ID.into(),
        },
    )
    .unwrap();
    assert_eq!(
        host.handle_create(create, Some((person_id.clone(), "workspace-01".into()))),
        Err("component.metadata_write_failed".into())
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        host.metadata
            .as_ref()
            .unwrap()
            .load(&person_id)
            .unwrap()
            .records,
        old
    );
    assert!(host.instances.list().unwrap().is_empty());
    assert_eq!(
        host.dormant_records.lock().unwrap()[&person_id].len(),
        count
    );
    let duplicated = host.dormant_records.lock().unwrap()[&person_id][0].clone();
    host.dormant_records
        .lock()
        .unwrap()
        .get_mut(&person_id)
        .unwrap()
        .push(duplicated);
    assert_eq!(
        host.persist_person(&person_id),
        Err("component.metadata_record_invalid")
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn metadata_sources_write_protection_keeps_original_future_and_recovery_files() {
    let fixture = PersistentHostFixture::new();
    let person_id = persistent_person('c');
    let seed = fixture.host();
    let builtin = create_instance_for(&seed, SOURCE_TEST_BUILTIN_ID, &person_id);
    let deferred = metadata_source_record(
        &person_id,
        "workspace-01",
        "user.source_test",
        "instance-write-protected",
        "0.2.0",
    );
    let mut records = seed
        .metadata
        .as_ref()
        .unwrap()
        .load(&person_id)
        .unwrap()
        .records;
    records.push(deferred.clone());
    seed.metadata
        .as_ref()
        .unwrap()
        .save(&person_id, &records)
        .unwrap();
    drop(seed);
    let primary = fixture
        .component_directory(&person_id)
        .join("instances-v2.json");
    let recovery = fixture
        .component_directory(&person_id)
        .join("instances-v2.recovery.json");
    let recovery_before = fs::read(&recovery).unwrap();
    let future = br#"{"schema_version":999,"generation":99,"opaque":"future metadata"}"#;
    fs::write(&primary, future).unwrap();
    let host = fixture.host();
    host.ensure_person_loaded(&person_id, "workspace-01")
        .unwrap();
    assert!(host.instances.get(&builtin.instance_id).is_ok());
    assert!(host.dormant_records.lock().unwrap()[&person_id].contains(&deferred));
    assert_eq!(
        host.persist_person(&person_id),
        Err("component.metadata_version_unsupported")
    );
    assert_eq!(fs::read(&primary).unwrap(), future);
    assert_eq!(fs::read(&recovery).unwrap(), recovery_before);
}

#[test]
fn metadata_sources_deferred_record_does_not_touch_saved_annotations() {
    let fixture = PersistentHostFixture::new();
    let person_id = persistent_person('d');
    let host = fixture.host();
    let deferred = metadata_source_record(
        &person_id,
        "workspace-01",
        "user.source_test",
        "instance-deferred-annotation",
        "0.2.0",
    );
    host.metadata
        .as_ref()
        .unwrap()
        .save(&person_id, &[deferred.clone()])
        .unwrap();
    let annotations =
        DesktopAnnotationStoreState::new(fixture.identities.canonicalize().unwrap()).unwrap();
    annotations
        .handle_upsert(
            CommandEnvelope::new(
                trace(),
                "deferred-annotation-original",
                ANNOTATION_UPSERT_COMMAND,
                AnnotationMutationRequest {
                    component_id: deferred.record.component_id.clone(),
                    instance_id: deferred.record.instance_id.clone(),
                    member_projection: None,
                    object: None,
                    mutation_id: "deferred-note-mutation".into(),
                    expected_revision: 0,
                    record_id: "deferred-note".into(),
                    record_type: "note".into(),
                    anchor: serde_json::json!({"version":1,"kind":"section","index":0}),
                    body: "Original annotation must remain".into(),
                },
            )
            .unwrap(),
            Some(&person_id),
        )
        .unwrap();
    host.ensure_person_loaded(&person_id, "workspace-01")
        .unwrap();
    let reply = annotations
        .handle_list(
            CommandEnvelope::new(
                trace(),
                "deferred-annotation-read",
                ANNOTATION_LIST_COMMAND,
                AnnotationScopeRequest {
                    component_id: deferred.record.component_id,
                    instance_id: deferred.record.instance_id,
                    member_projection: None,
                    object: None,
                    cursor: None,
                    limit: 20,
                    include_deleted: false,
                },
            )
            .unwrap(),
            Some(&person_id),
        )
        .unwrap();
    let CommandOutcome::Succeeded { data } = reply.outcome else {
        panic!("annotation must remain readable");
    };
    assert_eq!(data.records.len(), 1);
}
