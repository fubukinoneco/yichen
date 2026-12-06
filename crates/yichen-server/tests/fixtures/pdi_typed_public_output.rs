use super::*;

#[test]
#[ignore = "requires a new owned PostgreSQL 17 cluster; never the live host or existing Data"]
fn python_typed_public_output_v1_publishes_exact_receipts_in_fresh_postgres() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_TYPED_PG_ROOT").expect("explicit fresh typed-PDI fixture root"));
    assert_eq!(root.parent().unwrap().canonicalize().unwrap(), repo.join(".validation/pdi-20261017").canonicalize().unwrap());
    assert!(root.file_name().unwrap().to_string_lossy().starts_with("pg-typed-output-"));
    assert!(!root.exists(), "new typed-PDI fixture required; never reuse or reset Data");
    std::fs::create_dir(&root).unwrap();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("read-only PostgreSQL17 runtime"));
    let cluster = root.join("Data");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    let mut initdb_exit = None;
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap()
        .initialize_with_initdb_observation(&credential, &mut initdb_exit).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    eprintln!("pdi-typed-output original_python_model_dump=true initdb={initdb_exit:?} manager_start={:?}", manager.start().unwrap());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("4".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&target, &server_migration_set().unwrap()).unwrap();
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let human = native('b', "local", 'c');
        store.personal_initialize(&human, &NativeFixture, 10).unwrap();
        let ai = store.personal_profile_publish(&human, &NativeFixture, &profile("python-typed-v1", "Typed AI"), 11).unwrap();
        store.personal_set_accepting(&human, &NativeFixture, true, 12).unwrap();
        let directory = store.personal_directory(&human, &NativeFixture, None, 40, 13).unwrap();
        let direct = directory.contacts.iter().find(|contact| contact.actor_id == ai.actor_id).unwrap().conversation_id.clone();
        let input = store.personal_publish(&human, &NativeFixture,
            &publish(&human, &direct, "python-typed-v1-input", "Original typed-output contract test"), 14).unwrap();
        let input_message = match input {
            PersonalConversationReceipt::Published { message, .. } => message,
            _ => panic!("original input publication required"),
        };
        let event = store.personal_pull(&human, &NativeFixture, None, 40, 15).unwrap().events.into_iter()
            .find(|event| event.event_id == input_message.message_id).unwrap();
        assert_eq!(store.personal_ack(&human, &NativeFixture, &[event.event_id.clone()], 16).unwrap().acknowledged_event_ids,
            vec![event.event_id.clone()]);
        let request = ai_request("python-typed-v1-publication", &event);
        for pointer in ["", "/target", "/payload_parts/0"] {
            assert_eq!(request.output.pointer(pointer).unwrap()["schema_version"], "1.0");
            for future in [json!("2.0"), Value::Null] {
                let mut invalid = request.clone();
                invalid.output.pointer_mut(pointer).unwrap()["schema_version"] = future;
                invalid.output_sha256 = digest(&invalid.output);
                assert!(store.personal_ai_publish(&human, &NativeFixture, &invalid, 17).is_err());
            }
            let mut private = request.clone();
            private.output.pointer_mut(pointer).unwrap()["private_internal_run"] = json!("must-not-be-public");
            private.output_sha256 = digest(&private.output);
            assert!(store.personal_ai_publish(&human, &NativeFixture, &private, 17).is_err());
        }
        for (field, wrong) in [("account_id", "f".repeat(64)), ("workspace_id", "another-source".into())] {
            let mut invalid = request.clone();
            invalid.output["target"]["address"][field] = json!(wrong);
            invalid.output_sha256 = digest(&invalid.output);
            assert!(store.personal_ai_publish(&human, &NativeFixture, &invalid, 17).is_err());
        }
        let mut wrong_hash = request.clone();
        wrong_hash.output_sha256 = "0".repeat(64);
        assert!(store.personal_ai_publish(&human, &NativeFixture, &wrong_hash, 17).is_err());
        assert!(matches!(store.personal_ai_receipt(&human, &NativeFixture, &request.publication_id, 18).unwrap(),
            PersonalConversationAiReceipt::NotFound { .. }));
        assert_eq!(store.personal_history(&human, &NativeFixture, &direct, None, 40, 18).unwrap().messages.len(), 1);
        let saved = store.personal_ai_publish(&human, &NativeFixture, &request, 19).unwrap();
        assert_eq!(store.personal_ai_publish(&human, &NativeFixture, &request, 20).unwrap(), saved);
        assert_eq!(store.personal_ai_receipt(&human, &NativeFixture, &request.publication_id, 21).unwrap(), saved);
        let receipt = match saved {
            PersonalConversationAiReceipt::Published { receipt } => receipt,
            _ => panic!("original exact publication receipt required"),
        };
        assert_eq!(receipt.publication_id, request.publication_id);
        assert_eq!(receipt.event_id, event.event_id);
        assert_eq!(receipt.conversation_id, direct);
        assert_eq!(receipt.output_sha256, request.output_sha256);
        assert_eq!(receipt.source_workspace_id, "local");
        assert_eq!(receipt.source_device_id, "b".repeat(32));
        assert_eq!(receipt.receipt_id.len(), 32);
        let history = store.personal_history(&human, &NativeFixture, &direct, None, 40, 22).unwrap();
        assert_eq!(history.messages.len(), 2, "one exact AI message, never duplicate delivery");
        let output = history.messages.iter().find(|message| message.author.actor_kind == PersonalConversationActorKind::Ai).unwrap();
        assert_eq!(output.body, "Synthetic AI response");
        assert_eq!(output.author.actor_id, ai.actor_id);
        assert_eq!(output.author.source_device_id, "b".repeat(32));
        assert_eq!(output.author.source_workspace_id, "local");
        eprintln!("pdi-typed-output original_python_v1_three_level_versions_private_fields_recipient_source_hash_exact_ack_publish_idempotency_receipt=passed");
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    eprintln!("pdi-typed-output normal_owned_manager_stop={stopped:?}");
    stopped.expect("normal stop of new typed-output test cluster only");
    result.unwrap();
}
