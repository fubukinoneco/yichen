//! Compiled against the retained p17 source by verify-server-pg35-upgrade.ps1.

mod support;

use std::{fs, path::PathBuf};

use support::*;
use yichen_contracts::{
    ConversationFileAttachmentV1, ConversationFileRefV1, ConversationFileUploadBindingV1,
    ConversationMediaPublicationV1, ConversationMediaTransferBindingV1, IdempotencyResultOrigin,
    PdiRelayScopeV1, ServerConversationFileMessageSendRequestV1,
    ServerConversationGroupCreateRequest, ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationSessionRequest, ServerSessionState,
    TransferActor, TransferCommitReceipt, TransferCommitStatus, UnifiedTransferIdentity,
    conversation_file_legacy_body,
};
use yichen_postgres_runtime::{
    DatabaseTarget, PostgresClusterInitializer, PostgresDatabaseCatalog,
};
use yichen_server::{
    PostgresConversationStore, PostgresServerStore, PostgresSessionStore, ServerOwnerRecord,
    ServerWorkspaceRecord, ServerWorkspaceState, ShortSessionRecord, server_migration_set,
};

const OTHER_PERSON: &str = "6666666666666666666666666666666666666666666666666666666666666666";
const OTHER_DEVICE: &str = "77777777777777777777777777777777";

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    assert_eq!(
        args.len(),
        2,
        "expected runtime and freshly claimed fixture root"
    );
    let runtime = PathBuf::from(&args[0]);
    let root = PathBuf::from(&args[1]);
    let cluster = root.join("Data");
    assert!(!cluster.exists(), "never seed an existing cluster");
    let migrations = server_migration_set().unwrap();
    let source_checksums: Vec<_> = migrations
        .migrations()
        .iter()
        .map(|m| (m.version(), m.checksum().to_owned()))
        .collect();
    assert_eq!(
        source_checksums,
        frozen_checksums(),
        "compiled p17 owner source"
    );
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential())
        .unwrap();
    let baseline = with_running_cluster(&runtime, &cluster, |catalog| {
        let target = DatabaseTarget::workspace(&key());
        catalog.ensure_workspace_database(&key()).unwrap();
        assert_eq!(
            catalog
                .apply_migrations(&target, &migrations)
                .unwrap()
                .applied_versions,
            (1..=35).collect::<Vec<_>>(),
        );
        seed(catalog, &target)
    });
    fs::write(
        root.join(BASELINE_FILE),
        serde_json::to_vec_pretty(&baseline).unwrap(),
    )
    .unwrap();
}

fn seed(catalog: &PostgresDatabaseCatalog<'_>, target: &DatabaseTarget) -> Baseline {
    let server = PostgresServerStore::new(catalog.connect(target).unwrap());
    server
        .prepare(
            &ServerWorkspaceRecord {
                workspace_id: WORKSPACE.into(),
                server_id: SERVER.into(),
                display_name: "PG35 synthetic upgrade workspace".into(),
                server_public_key: "a".repeat(64),
                tls_certificate_sha256: "b".repeat(64),
                license_expires_at_unix_ms: None,
                state: ServerWorkspaceState::Provisioning,
                created_at_unix_ms: 1,
                activated_at_unix_ms: None,
            },
            &ServerOwnerRecord {
                workspace_id: WORKSPACE.into(),
                person_id: OWNER_PERSON.into(),
                identity_public_key: "d".repeat(64),
                device_id: OWNER_DEVICE.into(),
                device_public_key: "e".repeat(64),
                bound_at_unix_ms: 1,
            },
        )
        .unwrap();
    server.activate(WORKSPACE, 2).unwrap();
    let sessions = PostgresSessionStore::new(catalog.connect(target).unwrap());
    let auth = sessions
        .establish_owner_local(WORKSPACE, OWNER_PERSON, OWNER_DEVICE, 3)
        .unwrap();
    let owner = ServerConversationSessionRequest {
        workspace_id: WORKSPACE.into(),
        session_id: auth.session_id,
        member_id: auth.member_id,
        session_policy_generation: auth.policy_generation,
    };
    let other = ServerConversationSessionRequest {
        workspace_id: WORKSPACE.into(),
        session_id: id(90),
        member_id: OTHER_MEMBER.into(),
        session_policy_generation: auth.policy_generation,
    };
    let mut observer = catalog.connect(target).unwrap();
    // Fixture-only remote member and export enablement, as in the v35 group fixture.
    let generation = i64::try_from(auth.policy_generation).unwrap();
    observer.execute(
        "INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,
            group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
         VALUES($1,$2,$3,$4,'PG35 synthetic member','member','active','[]',$5,4,4,'member')",
        &[&OTHER_MEMBER, &WORKSPACE, &SERVER, &OTHER_PERSON, &generation],
    ).unwrap();
    observer.execute(
        "INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,
            device_name,device_type,status,added_at_unix_ms)
         VALUES($1,$2,$3,$4,'PG35 synthetic device','desktop','allowed',4)",
        &[&WORKSPACE, &OTHER_MEMBER, &OTHER_DEVICE, &"f".repeat(64)],
    ).unwrap();
    sessions
        .insert_bounded_session(&ShortSessionRecord {
            session_id: other.session_id.clone(),
            workspace_id: WORKSPACE.into(),
            server_id: SERVER.into(),
            member_id: OTHER_MEMBER.into(),
            person_id: OTHER_PERSON.into(),
            device_id: OTHER_DEVICE.into(),
            policy_generation: auth.policy_generation,
            account_authorization: None,
            state: ServerSessionState::Active,
            created_at_unix_ms: 4,
            last_seen_at_unix_ms: 4,
            idle_expires_at_unix_ms: 100_000,
            expires_at_unix_ms: 100_000,
        })
        .unwrap();
    assert_eq!(
        observer
            .execute(
                "UPDATE yichen_server.workspace_content_exports SET enabled=true
         WHERE workspace_id=$1 AND content_id='server.beichen_chat'",
                &[&WORKSPACE],
            )
            .unwrap(),
        1
    );
    let store = PostgresConversationStore::new(catalog.connect(target).unwrap());
    let ai = store
        .synchronize_framework_actor(WORKSPACE, "PG35 fixture AI", None, 5)
        .unwrap();
    assert!(ai.enabled);
    let direct = ServerConversationMessageSendRequest {
        session: owner.clone(),
        mutation_id: id(10),
        target: ServerConversationMessageTarget::DirectMember {
            member_id: ai.actor_id.clone(),
        },
        reply_to_message_id: None,
        body_text: "PG35 existing direct message".into(),
        created_at_unix_ms: 10,
    };
    let (direct_sent, origin) = store
        .send_idempotent(
            &direct,
            &grant("send", &direct.mutation_id, &direct),
            REPLAY_EXPIRY,
        )
        .unwrap();
    assert_eq!(origin, IdempotencyResultOrigin::Executed);
    let direct_thread = direct_sent.thread.thread_id;
    store
        .publish_framework_reply(
            WORKSPACE,
            &direct_thread,
            "pg35-fixture-reply",
            "PG35 existing fixture AI reply",
            11,
        )
        .unwrap();
    let group = ServerConversationGroupCreateRequest {
        session: owner.clone(),
        mutation_id: id(12),
        display_name: "PG35 existing group".into(),
        member_ids: vec![OTHER_MEMBER.into()],
        created_at_unix_ms: 12,
    };
    let (created, origin) = store
        .create_group_idempotent(
            &group,
            &grant("group-create", &group.mutation_id, &group),
            REPLAY_EXPIRY,
        )
        .unwrap();
    assert_eq!(origin, IdempotencyResultOrigin::Executed);
    let group_thread = created.thread_id;
    let group_target = ServerConversationMessageTarget::Group {
        thread_id: group_thread.clone(),
    };
    let text = ServerConversationMessageSendRequest {
        session: owner.clone(),
        mutation_id: id(13),
        target: group_target.clone(),
        reply_to_message_id: None,
        body_text: "PG35 existing group message".into(),
        created_at_unix_ms: 13,
    };
    let (text_sent, _) = store
        .send_idempotent(
            &text,
            &grant("send", &text.mutation_id, &text),
            REPLAY_EXPIRY,
        )
        .unwrap();
    let file = ConversationFileAttachmentV1 {
        file_ref: ConversationFileRefV1 {
            version: 1,
            file_id: id(14),
            sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
            byte_length: 0,
            mime_type: "application/octet-stream".into(),
        },
        display_name: "pg35-empty-fixture.bin".into(),
    };
    let mutation = id(15);
    let binding = ConversationMediaTransferBindingV1::FileUpload {
        binding: ConversationFileUploadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Server {
                server_id: SERVER.into(),
                workspace_id: WORKSPACE.into(),
            },
            conversation_id: group_thread.clone(),
            publication: ConversationMediaPublicationV1::Human {
                mutation_id: mutation.clone(),
            },
            file_ref: file.file_ref.clone(),
        },
    };
    let authority = store.authorize_server_media(&other, &binding, 14).unwrap();
    // Like the v35 media fixture, this tests a file reference, not a byte transfer.
    let transfer = TransferCommitReceipt {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "synthetic-pg35-source".into(),
            transfer_id: "synthetic-pg35-upload".into(),
            idempotency_key: "synthetic-pg35-commit".into(),
        },
        status: TransferCommitStatus::Committed,
        object: binding.object().unwrap(),
        storage_owner: "synthetic-pg35-owner".into(),
        actor: TransferActor::ServerMember {
            member_id: OTHER_MEMBER.into(),
            device_id: OTHER_DEVICE.into(),
        },
        size_bytes: file.file_ref.byte_length,
        sha256: file.file_ref.sha256.clone(),
        receipt_id: "synthetic-pg35-file-receipt".into(),
    };
    store
        .register_media_snapshot(&authority, &transfer, 14)
        .unwrap();
    let request = ServerConversationFileMessageSendRequestV1 {
        version: 1,
        request: ServerConversationMessageSendRequest {
            session: other.clone(),
            mutation_id: mutation.clone(),
            target: group_target,
            reply_to_message_id: Some(text_sent.message.message_id),
            body_text: conversation_file_legacy_body(
                "PG35 existing attachment",
                std::slice::from_ref(&file),
            )
            .unwrap(),
            created_at_unix_ms: 15,
        },
        files: vec![file.clone()],
    };
    let (attached, origin) = store
        .send_file_idempotent(
            &request,
            &grant("send-file", &mutation, &request),
            REPLAY_EXPIRY,
        )
        .unwrap();
    assert_eq!(origin, IdempotencyResultOrigin::Executed);
    assert_eq!(attached.files, vec![file]);
    assert_eq!(attached.message.author_role_id, "member");
    let scope = Scope {
        owner,
        other,
        ai_actor_id: ai.actor_id,
        direct_thread,
        group_thread,
        file_message: attached.message.message_id,
    };
    let owner_read = owner_read(catalog, &scope);
    assert_eq!(
        owner_read["direct"]["messages"].as_array().unwrap().len(),
        2
    );
    assert_eq!(owner_read["group"]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        owner_read["group_members"]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        owner_read["file_metadata"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Baseline {
        durable_rows: durable_rows(&mut observer, &scope),
        old_ledger: ledger(&mut observer),
        owner_read,
        scope,
    }
}
