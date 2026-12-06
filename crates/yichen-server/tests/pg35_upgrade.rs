#[path = "fixtures/pg35_upgrade/support.rs"]
mod support;

use std::{fs, path::PathBuf, process::Command};

use postgres::error::SqlState;
use serde_json::{Value, json};
use support::*;
use yichen_contracts::{
    ConversationSessionCloseRequestV1, ConversationSessionCreateRequestV1,
    ConversationSessionListRequestV1, ConversationSessionStateV1, ConversationSessionSummaryV1,
    ConversationSessionTargetV1, ServerConversationMessage, ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationMessagesRequest,
};
use yichen_postgres_runtime::{DatabaseTarget, PostgresDatabaseCatalog};
use yichen_server::{
    PostgresConversationStore, PostgresSessionStore, ServerConversationErrorKind,
    server_migration_set,
};

#[test]
#[ignore = "run with verify-server-pg35-upgrade.ps1 and a prepared PostgreSQL 17 runtime"]
fn p17_pg35_to_pg36_preserves_owner_data_and_sessions() {
    let path = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let runtime = path("YICHEN_POSTGRES_RUNTIME").canonicalize().unwrap();
    let root = path("YICHEN_PG35_FIXTURE_ROOT");
    assert!(root.is_absolute());
    fs::create_dir(&root).expect("fixture root must be new");
    let seed = Command::new(path("YICHEN_PG35_OLD_OWNER_FIXTURE"))
        .arg(&runtime)
        .arg(&root)
        .status()
        .expect("run the fixture compiled against p17 source");
    assert!(seed.success());
    let baseline: Baseline =
        serde_json::from_slice(&fs::read(root.join(BASELINE_FILE)).unwrap()).unwrap();
    let scope = &baseline.scope;
    assert_eq!(scope.other.member_id, OTHER_MEMBER);
    let cluster = root.join("Data");
    let target = DatabaseTarget::workspace(&key());
    let migrations = server_migration_set().unwrap();
    assert_eq!(
        baseline
            .old_ledger
            .iter()
            .map(|(version, checksum, _)| (*version, checksum.clone()))
            .collect::<Vec<_>>(),
        frozen_checksums(),
    );

    let verified =
        with_running_cluster(&runtime, &cluster, |catalog| {
            let status = catalog.migration_status(&target, &migrations).unwrap();
            assert_eq!((status.current_version, status.target_version), (35, 36));
            assert_eq!(status.pending_versions, vec![36]);
            let mut observer = catalog.connect(&target).unwrap();
            assert_eq!(ledger(&mut observer), baseline.old_ledger);
            let applied = catalog.apply_migrations(&target, &migrations).unwrap();
            assert_eq!(
                (applied.previous_version, applied.current_version),
                (35, 36)
            );
            assert_eq!(applied.applied_versions, vec![36]);
            let migrated_ledger = ledger(&mut observer);
            assert_eq!(&migrated_ledger[..35], baseline.old_ledger.as_slice());
            assert_eq!(migrated_ledger.len(), 36);
            assert_eq!(migrated_ledger[35].0, 36);
            assert_eq!(
                migrated_ledger[35].1,
                migrations.migrations()[35].checksum()
            );
            assert_eq!(durable_rows(&mut observer, scope), baseline.durable_rows);
            assert_eq!(owner_read(catalog, scope), baseline.owner_read);
            let sessions = PostgresSessionStore::new(catalog.connect(&target).unwrap());
            let auth = sessions
                .establish_owner_local(WORKSPACE, OWNER_PERSON, OWNER_DEVICE, 16)
                .unwrap();
            assert_eq!(auth.workspace_id, WORKSPACE);
            assert_eq!(auth.server_id, SERVER);
            assert_eq!(auth.person_id, OWNER_PERSON);
            assert_eq!(auth.device_id, OWNER_DEVICE);
            assert_eq!(auth.member_id, scope.owner.member_id);
            let active_owner = yichen_contracts::ServerConversationSessionRequest {
                session_id: auth.session_id,
                session_policy_generation: auth.policy_generation,
                ..scope.owner.clone()
            };

            let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
            assert!(list(&store, &active_owner, ConversationSessionStateV1::Open).is_empty());
            let create = |mutation, title: &str| {
                store
                    .server_session_create(
                        &active_owner,
                        &ConversationSessionCreateRequestV1 {
                            mutation_id: id(mutation),
                            target: ConversationSessionTargetV1::Member {
                                member_id: scope.ai_actor_id.clone(),
                            },
                            title: title.into(),
                        },
                        17,
                    )
                    .unwrap()
                    .receipt
                    .session
            };
            let first = create(20, "PG36 first named session");
            let second = create(21, "PG36 second named session");
            let first_id = &first.session.conversation_id;
            let second_id = &second.session.conversation_id;
            assert_ne!(first_id, second_id);
            assert_ne!(first_id, &scope.direct_thread);
            assert_ne!(second_id, &scope.direct_thread);
            assert!(list(&store, &scope.other, ConversationSessionStateV1::Open).is_empty());
            assert_eq!(
                store
                    .messages(&ServerConversationMessagesRequest {
                        session: scope.other.clone(),
                        thread_id: first_id.clone(),
                        before_thread_sequence: None,
                        limit: 10,
                        now_unix_ms: 18,
                    })
                    .unwrap_err()
                    .kind(),
                ServerConversationErrorKind::AccessDenied,
            );
            assert_eq!(
                json!(history(&store, &scope.other, &scope.group_thread)),
                baseline.owner_read["group"],
            );

            let pairs = observer.query(
            "SELECT thread_id, is_default_direct_pair FROM yichen_server.conversation_threads
             WHERE workspace_id=$1 AND thread_kind='direct' AND
                ((direct_member_low_id=$2 AND direct_member_high_id=$3) OR
                 (direct_member_low_id=$3 AND direct_member_high_id=$2))",
            &[&WORKSPACE, &scope.owner.member_id, &scope.ai_actor_id],
        ).unwrap().into_iter().map(|row| (row.get::<_, String>(0), row.get::<_, bool>(1)))
            .collect::<std::collections::BTreeMap<_, _>>();
            assert_eq!(
                pairs,
                [
                    (scope.direct_thread.clone(), true),
                    (first_id.clone(), false),
                    (second_id.clone(), false),
                ]
                .into()
            );
            let duplicate = observer
                .execute(
                    "INSERT INTO yichen_server.conversation_threads(
                thread_id,workspace_id,thread_kind,direct_member_low_id,direct_member_high_id,
                created_at_unix_ms,updated_at_unix_ms)
             SELECT $1,workspace_id,thread_kind,direct_member_low_id,direct_member_high_id,18,18
             FROM yichen_server.conversation_threads WHERE workspace_id=$2 AND thread_id=$3",
                    &[&id(22), &WORKSPACE, &scope.direct_thread],
                )
                .unwrap_err();
            let violation = duplicate.as_db_error().unwrap();
            assert_eq!(violation.code(), &SqlState::UNIQUE_VIOLATION);
            assert_eq!(
                violation.constraint(),
                Some("conversation_direct_pair_unique")
            );

            let mut send = ServerConversationMessageSendRequest {
                session: active_owner.clone(),
                mutation_id: id(23),
                target: ServerConversationMessageTarget::DirectMember {
                    member_id: scope.ai_actor_id.clone(),
                },
                reply_to_message_id: None,
                body_text: "PG36 new default pair send".into(),
                created_at_unix_ms: 19,
            };
            let publish = |request: &ServerConversationMessageSendRequest| {
                store.send_idempotent(
                    request,
                    &grant("send", &request.mutation_id, request),
                    REPLAY_EXPIRY,
                )
            };
            let (default_send, _) = publish(&send).unwrap();
            assert_eq!(default_send.thread.thread_id, scope.direct_thread);
            send.mutation_id = id(24);
            send.target = ServerConversationMessageTarget::DirectThread {
                thread_id: first_id.clone(),
            };
            send.body_text = "PG36 message only for first named session".into();
            send.created_at_unix_ms = 20;
            let (managed_send, _) = publish(&send).unwrap();
            assert_eq!(&managed_send.thread.thread_id, first_id);
            let preserved_read = owner_read(catalog, scope);
            let mut expected_read = baseline.owner_read.clone();
            expected_read["direct"]["messages"]
                .as_array_mut()
                .unwrap()
                .push(json!(default_send.message));
            assert_eq!(preserved_read, expected_read);
            let preserved_rows = durable_rows(&mut observer, scope);

            let closed = store
                .server_session_close(
                    &active_owner,
                    &ConversationSessionCloseRequestV1 {
                        mutation_id: id(25),
                        session: first.session.clone(),
                        expected_revision: first.revision,
                    },
                    21,
                )
                .unwrap()
                .receipt
                .session;
            send.mutation_id = id(26);
            send.created_at_unix_ms = 22;
            assert_eq!(
                publish(&send).unwrap_err().kind(),
                ServerConversationErrorKind::SessionClosed
            );
            let verified = Verified {
                migrated_ledger,
                preserved_rows,
                preserved_read,
                open: second,
                closed,
                managed_message: managed_send.message,
            };
            verified.check_preserved(catalog, &target, scope);
            verified
        });

    with_running_cluster(&runtime, &cluster, |catalog| {
        let status = catalog.migration_status(&target, &migrations).unwrap();
        assert_eq!((status.current_version, status.target_version), (36, 36));
        assert!(!status.needs_migration());
        assert!(
            catalog
                .apply_migrations(&target, &migrations)
                .unwrap()
                .applied_versions
                .is_empty()
        );
        assert_eq!(
            ledger(&mut catalog.connect(&target).unwrap()),
            verified.migrated_ledger
        );
        verified.check_preserved(catalog, &target, scope);
    });
    fs::write(
        root.join("v36-verified.json"),
        serde_json::to_vec_pretty(&json!({
            "migrations": verified.migrated_ledger,
            "preserved_owner_read": verified.preserved_read,
            "preserved_rows": verified.preserved_rows,
            "open": verified.open,
            "closed": verified.closed,
            "managed_message": verified.managed_message,
            "second_start_applied_versions": [],
        }))
        .unwrap(),
    )
    .unwrap();
    eprintln!("v35 to v36 evidence: {root:?}");
}

fn list(
    store: &PostgresConversationStore,
    owner: &yichen_contracts::ServerConversationSessionRequest,
    state: ConversationSessionStateV1,
) -> Vec<ConversationSessionSummaryV1> {
    store
        .server_session_list(
            owner,
            &ConversationSessionListRequestV1 {
                state,
                cursor: None,
            },
            100,
        )
        .unwrap()
        .sessions
}

struct Verified {
    migrated_ledger: Ledger,
    preserved_rows: Value,
    preserved_read: Value,
    open: ConversationSessionSummaryV1,
    closed: ConversationSessionSummaryV1,
    managed_message: ServerConversationMessage,
}

impl Verified {
    fn check_preserved(
        &self,
        catalog: &PostgresDatabaseCatalog<'_>,
        target: &DatabaseTarget,
        scope: &Scope,
    ) {
        assert_eq!(
            durable_rows(&mut catalog.connect(target).unwrap(), scope),
            self.preserved_rows
        );
        assert_eq!(owner_read(catalog, scope), self.preserved_read);
        let store = PostgresConversationStore::new(catalog.connect(target).unwrap());
        assert_eq!(
            list(&store, &scope.owner, ConversationSessionStateV1::Open),
            vec![self.open.clone()]
        );
        assert_eq!(
            list(&store, &scope.owner, ConversationSessionStateV1::Closed),
            vec![self.closed.clone()]
        );
        assert_eq!(
            history(&store, &scope.owner, &self.closed.session.conversation_id).messages,
            vec![self.managed_message.clone()],
        );
        assert!(
            history(&store, &scope.owner, &self.open.session.conversation_id)
                .messages
                .is_empty()
        );
    }
}
