//! LocalFiles editor/copy responsibilities in the original A1 transaction.
//! Synthetic owned PG only; no native file IO, App, listener or provider.
use postgres::Client;
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use yichen_contracts::*;
use yichen_postgres_runtime::{
    BootstrapCredential, ClusterInitOutcome, ClusterState, DatabaseTarget,
    PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::*;

const NOW: u64 = 100_000;
const GATE: &str = "directory_editor_owner_only_transfer_retains_and_explicit_copy_remains_atomic";
const RESUME_NONCE: &str = "b084cf69e77b7f34b6a81139b9a5038d";
const RESUME_ENV: &str = "YICHEN_FILE_EDITOR_REUSE_OWNED_INITIALIZED";
const OWNED_MARKER: &str = "directory-editor-owned-bootstrap.json";
const STATE_SQL: &str = "SELECT jsonb_build_object('groups',(SELECT jsonb_agg(to_jsonb(g) ORDER BY group_id) FROM yichen_server.authorization_groups g),'current',(SELECT jsonb_agg(to_jsonb(c) ORDER BY member_id) FROM yichen_server.authorization_current c),'snapshots',(SELECT jsonb_agg(to_jsonb(s) ORDER BY member_id,revision) FROM yichen_server.authorization_snapshots s),'members',(SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id) FROM yichen_server.members m),'owners',(SELECT jsonb_agg(to_jsonb(o)) FROM yichen_server.owners o),'devices',(SELECT jsonb_agg(to_jsonb(d) ORDER BY member_id,device_id) FROM yichen_server.member_devices d),'sessions',(SELECT jsonb_agg(to_jsonb(s) ORDER BY session_id) FROM yichen_server.short_sessions s),'catalog',(SELECT jsonb_agg(to_jsonb(c)) FROM yichen_server.authorization_state c),'tombstones',(SELECT jsonb_agg(to_jsonb(t) ORDER BY group_id) FROM yichen_server.authorization_group_tombstones t),'operations',(SELECT count(*) FROM yichen_server.authorization_operations),'audit',(SELECT count(*) FROM yichen_server.authorization_audit))::text";

fn request(op: &str, mutation: ServerAuthorizationMutation) -> ServerAuthorizationWriteRequest {
    ServerAuthorizationWriteRequest {
        operation_id: op.into(),
        trace_id: "file.editor.fixture".into(),
        mutation,
    }
}
fn rule(id: &str, anchor: &str) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule {
        rule_id: id.into(),
        root_id: "files".into(),
        root_security_generation: 1,
        directory_anchor: anchor.into(),
        include_descendants: true,
        definition_version: 1,
        allow: vec![ServerFileAction::List, ServerFileAction::Download],
        deny: vec![],
    }
}
fn grant(id: &str) -> ServerPermissionGrant {
    ServerPermissionGrant {
        permission_id: id.into(),
        definition_version: 1,
        security_epoch: 1,
    }
}
fn catalog(anchors: &[&str]) -> ServerAuthorizationCatalog {
    ServerAuthorizationCatalog::new(
        vec![],
        vec![ServerFileRootDefinition {
            root_id: "files".into(),
            security_generation: 1,
            definition_version: 1,
            published: true,
            directory_anchors: anchors.iter().map(|id| (*id).into()).collect(),
        }],
    )
    .unwrap()
}
fn group(
    store: &PostgresServerAuthorizationStore,
    actor: &ServerAuthorizationActor,
    id: &str,
) -> ServerAuthorizationGroup {
    store
        .groups(actor, NOW)
        .unwrap()
        .into_iter()
        .find(|value| value.group_id == id)
        .unwrap()
}
fn save(
    group: &ServerAuthorizationGroup,
    op: &str,
    template: ServerAuthorizationSnapshot,
) -> ServerAuthorizationWriteRequest {
    request(
        op,
        ServerAuthorizationMutation::SaveTemplate {
            group_id: group.group_id.clone(),
            expected_revision: group.revision,
            expected_template_revision: group.template_revision,
            template,
        },
    )
}
fn join(id: &str, group: &ServerAuthorizationGroup, op: &str) -> ServerAuthorizationWriteRequest {
    request(
        op,
        ServerAuthorizationMutation::JoinMember {
            member_id: id.into(),
            group_id: group.group_id.clone(),
            expected_template_revision: group.template_revision,
        },
    )
}
fn state(client: &mut Client) -> String {
    client.query_one(STATE_SQL, &[]).unwrap().get(0)
}
fn denied(
    store: &PostgresServerAuthorizationStore,
    actor: &ServerAuthorizationActor,
    request: &ServerAuthorizationWriteRequest,
    client: &mut Client,
) {
    let before = state(client);
    assert_eq!(
        store.write(actor, request, NOW),
        Err(ServerAuthorizationError::Denied)
    );
    assert_eq!(
        state(client),
        before,
        "denial rolls back every original A1/domain row"
    );
}
fn phase(started: Instant, name: &str) {
    println!(
        "file editor phase {name}: {} ms",
        started.elapsed().as_millis()
    );
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "120s diagnostic boundary reached after {name}"
    );
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct OwnedBootstrap {
    version: u8,
    gate: String,
    nonce: String,
    runtime_root: PathBuf,
    phase: String,
    initialization_elapsed_ms: u64,
    initialization_log: String,
    original_test_pid: u32,
    original_initdb_pid: u32,
    original_processes_exited: bool,
}

struct OwnedFixtureLock {
    path: PathBuf,
    file: Option<fs::File>,
}
impl Drop for OwnedFixtureLock {
    fn drop(&mut self) {
        self.file.take();
        if let Err(error) = fs::remove_file(&self.path) {
            eprintln!("owned fixture lock cleanup failed: {error}");
        }
    }
}

fn fixture_root(base: &std::path::Path, runtime: &std::path::Path)
    -> (PathBuf, Option<OwnedBootstrap>, OwnedFixtureLock) {
    let resume = std::env::var_os(RESUME_ENV);
    let (root, marker) = if let Some(requested) = resume {
        assert_eq!(requested.to_str(), Some(RESUME_NONCE), "only the diagnosed owned bootstrap is reusable");
        let root = base.join(RESUME_NONCE).canonicalize().unwrap();
        assert_eq!(root.parent(), Some(base), "no arbitrary fixture path");
        let marker: OwnedBootstrap = serde_json::from_slice(
            &fs::read(root.join(OWNED_MARKER)).unwrap()).unwrap();
        assert_eq!(marker.version, 1);
        assert_eq!(marker.gate, GATE);
        assert_eq!(marker.nonce, RESUME_NONCE);
        assert_eq!(marker.phase, "initialized_business_not_started");
        assert_eq!(marker.initialization_elapsed_ms, 143_191);
        assert_eq!(marker.initialization_log, "commands/actual-directory-editor-20261008T113257Z.log");
        assert_eq!((marker.original_test_pid, marker.original_initdb_pid), (71756, 54196));
        assert!(marker.original_processes_exited, "the original owned chain must have exited");
        assert_eq!(runtime.canonicalize().unwrap(), marker.runtime_root.canonicalize().unwrap());
        assert!(!root.join("cluster/postmaster.pid").exists(), "no running PG instance");
        (root, Some(marker))
    } else {
        let nonce = yichen_identity::IdentityCrypto::new()
            .random_identifier::<16>().unwrap().iter()
            .map(|value| format!("{value:02x}")).collect::<String>();
        let root = base.join(nonce);
        fs::create_dir(&root).unwrap();
        (root.canonicalize().unwrap(), None)
    };
    assert!(root.starts_with(base) && root != base);
    let path = root.join("directory-editor-running.lock");
    let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)
        .expect("the exact owned fixture cannot run twice concurrently");
    (root, marker, OwnedFixtureLock { path, file: Some(file) })
}

#[test]
#[ignore = "one explicitly prepared isolated PG fixture; no native worker or App"]
fn directory_editor_owner_only_transfer_retains_and_explicit_copy_remains_atomic() {
    let started = Instant::now();
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    assert!(
        runtime.is_absolute()
            && runtime.join("bin/initdb.exe").is_file()
            && runtime.join("bin/postgres.exe").is_file()
    );
    let workspace = "a".repeat(32);
    let server = "b".repeat(32);
    let owner_person = "e".repeat(64);
    let owner_device = "1".repeat(32);
    let owner = TrustedLocalOwnerContext::from_trusted_host(
        workspace.clone(),
        owner_person.clone(),
        owner_device.clone(),
    )
    .unwrap();
    let key = WorkspaceDatabaseKey::new(workspace.clone()).unwrap();
    let initial_catalog = catalog(&["old", "live"]);
    let initial_rules = ServerAuthorizationSnapshot {
        schema_version: 1,
        grants: vec![],
        file_rules: vec![rule("old", "old")],
    };
    initial_catalog.validate_snapshot(&initial_rules).unwrap();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.validation/file-permission-management-20261008");
    fs::create_dir_all(&base).unwrap();
    let base = base.canonicalize().unwrap();
    let (root, mut reused_bootstrap, _owned_lock) = fixture_root(&base, &runtime);
    println!("File editor fixture retained: {}", root.display());
    // Typical setup 5-30s, business <5s, normal exit <10s. The original
    // initialize() has no interruptible initdb deadline: 45s is diagnosis,
    // not permission to kill or silently extend it; phase checkpoints are 120s.
    println!(
        "budgets: setup normal 5-30s / diagnose 45s; business normal <5s; exit normal <10s; total diagnostic 120s"
    );
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    let initializer = PostgresClusterInitializer::new(&runtime, &cluster).unwrap();
    if reused_bootstrap.is_some() {
        assert_eq!(initializer.inspect(), ClusterState::Ready);
    }
    let init = initializer.initialize(&credential).unwrap();
    if let Some(marker) = &mut reused_bootstrap {
        assert_eq!(init, ClusterInitOutcome::AlreadyReady, "reuse must not dispatch another initdb");
        marker.phase = "business_started".into();
        fs::write(root.join(OWNED_MARKER), serde_json::to_vec_pretty(marker).unwrap()).unwrap();
        println!("Reused exact owned bootstrap; original initialization 143191 ms is not this gate's performance result");
    }
    phase(started, "initialized");
    let mut process = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    process.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let databases = process.database_catalog().unwrap();
        databases.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        databases
            .apply_migrations(&target, &server_migration_set().unwrap())
            .unwrap();
        let workspace_store = PostgresServerStore::new(databases.connect(&target).unwrap());
        workspace_store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server.clone(),
                    display_name: "File editor fixture".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: owner_person.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: owner_device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: 1,
                },
            )
            .unwrap();
        workspace_store.activate(&workspace, 2).unwrap();
        let mut client = workspace_store.into_client().unwrap();
        let store = PostgresServerAuthorizationStore::new(
            databases.connect(&target).unwrap(),
            initial_catalog,
        );
        let owner_actor = ServerAuthorizationActor::LocalOwner(owner.clone());
        store
            .initialize(&owner, "initialize", "file.editor.fixture", 10)
            .unwrap();
        assert!(
            store.management_snapshot(&owner_actor, NOW).unwrap().active,
            "fresh A1, no migration override"
        );
        let defaults = store.groups(&owner_actor, NOW).unwrap();
        assert_eq!(
            defaults
                .iter()
                .map(|value| value.group_id.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            [
                SERVER_AUTHORIZATION_CORE_GROUP,
                SERVER_AUTHORIZATION_ADMIN_GROUP,
                SERVER_AUTHORIZATION_USER_GROUP
            ]
            .into()
        );
        let core_before = group(&store, &owner_actor, SERVER_AUTHORIZATION_CORE_GROUP);
        let mut members = Vec::new();
        let mut contexts = Vec::new();
        let mut devices = Vec::new();
        for index in 3_u64..=7 {
            let member = format!("{index:032x}");
            let person = format!("{index:064x}");
            let device = format!("{:032x}", index + 100);
            let session = format!("{:032x}", index + 200);
            client.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Synthetic member','member','active','[\"all_members\"]',1,20,20,'member')", &[&member,&workspace,&server,&person]).unwrap();
            client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Fixture device','desktop','allowed',20,$5)", &[&workspace,&member,&device,&"6".repeat(64),&person]).unwrap();
            client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,1,'active',20,20,9223372036854775807,9223372036854775807)", &[&session,&workspace,&server,&member,&person,&device]).unwrap();
            contexts.push(
                SharedMemberContext::from_authenticated_session(workspace.clone(), session)
                    .unwrap(),
            );
            members.push(member);
            devices.push(device);
        }
        let admin = group(&store, &owner_actor, SERVER_AUTHORIZATION_ADMIN_GROUP);
        store
            .write(
                &owner_actor,
                &save(
                    &admin,
                    "manager-template",
                    ServerAuthorizationSnapshot {
                        schema_version: 1,
                        grants: vec![grant(SERVER_AUTHORIZATION_MODIFY)],
                        file_rules: vec![],
                    },
                ),
                NOW,
            )
            .unwrap();
        let admin = group(&store, &owner_actor, SERVER_AUTHORIZATION_ADMIN_GROUP);
        store
            .write(
                &owner_actor,
                &join(&members[0], &admin, "manager-join"),
                NOW,
            )
            .unwrap();
        let manager_actor = ServerAuthorizationActor::SharedMember(contexts[0].clone());
        let users = group(&store, &owner_actor, SERVER_AUTHORIZATION_USER_GROUP);
        store
            .write(
                &owner_actor,
                &save(&users, "user-template", initial_rules),
                NOW,
            )
            .unwrap();
        let users = group(&store, &owner_actor, SERVER_AUTHORIZATION_USER_GROUP);
        store
            .write(
                &owner_actor,
                &join(&members[1], &users, "initial-join"),
                NOW,
            )
            .unwrap();
        let first = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        assert_eq!(first.snapshot, users.template);
        assert_eq!(first.copy_origin.kind, ServerAuthorizationCopyKind::Join);
        let mut personal = first.snapshot.clone();
        personal.grants.push(grant(SERVER_TRANSFER_VIEW_OWNER));
        store
            .write(
                &owner_actor,
                &request(
                    "personal",
                    ServerAuthorizationMutation::EditMember {
                        member_id: members[1].clone(),
                        expected_revision: first.revision,
                        snapshot: personal,
                    },
                ),
                NOW,
            )
            .unwrap();
        let before_transfer = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        let next_template = ServerAuthorizationSnapshot {
            schema_version: 1,
            grants: vec![],
            file_rules: vec![rule("new-live", "live"), rule("new-old", "old")],
        };
        store
            .write(
                &owner_actor,
                &request(
                    "next-group",
                    ServerAuthorizationMutation::CreateGroup {
                        group_id: "next".into(),
                        display_name: "Next group".into(),
                        template: next_template,
                    },
                ),
                NOW,
            )
            .unwrap();
        let next_group = group(&store, &owner_actor, "next");
        let transfer = request(
            "transfer",
            ServerAuthorizationMutation::TransferMember {
                member_id: members[1].clone(),
                expected_revision: before_transfer.revision,
                group_id: "next".into(),
                expected_template_revision: next_group.template_revision,
            },
        );
        let transfer_receipt = store.write(&manager_actor, &transfer, NOW).unwrap();
        assert_eq!(
            store.write(&manager_actor, &transfer, NOW).unwrap(),
            transfer_receipt
        );
        let retained = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        assert_eq!(retained.group_id, "next");
        assert_eq!(retained.revision, before_transfer.revision + 1);
        assert_eq!(retained.snapshot, before_transfer.snapshot);
        assert_eq!(retained.copy_origin, before_transfer.copy_origin);
        assert_ne!(
            retained.copy_origin.group_id, retained.group_id,
            "origin is actual history, not current membership"
        );
        store
            .write(
                &manager_actor,
                &join(&members[2], &next_group, "manager-first-join"),
                NOW,
            )
            .unwrap();
        let initial_copy = store
            .load_member_authorization(&owner_actor, &members[2], NOW)
            .unwrap();
        assert_eq!(initial_copy.snapshot, next_group.template);
        assert_eq!(
            initial_copy.copy_origin.kind,
            ServerAuthorizationCopyKind::Join
        );
        let preview = store
            .preview_overwrite(&manager_actor, "next", "overwrite-preview", NOW)
            .unwrap();
        assert_eq!(preview.members.len(), 2);
        let overwrite = request(
            "overwrite",
            ServerAuthorizationMutation::CommitOverwrite {
                preview_id: preview.preview_id,
            },
        );
        let overwrite_receipt = store.write(&manager_actor, &overwrite, NOW).unwrap();
        assert_eq!(
            store.write(&manager_actor, &overwrite, NOW).unwrap(),
            overwrite_receipt
        );
        let copied = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        assert_eq!(copied.snapshot, next_group.template);
        assert_eq!(
            copied.copy_origin.kind,
            ServerAuthorizationCopyKind::ManualOverwrite
        );
        phase(started, "transfer-retained-and-explicit-copy");

        // Only current catalog membership changes. Neither personal nor group
        // snapshots are rewritten to make a stale binding look current.
        store
            .refresh_catalog(
                &owner,
                catalog(&["live"]),
                "invalidate-old-binding",
                "file.editor.fixture",
                NOW,
            )
            .unwrap();
        let next_group = group(&store, &owner_actor, "next");
        let mut ordinary_edit = next_group.template.clone();
        ordinary_edit.grants.push(grant(SERVER_FORUM_MANAGE));
        store
            .write(
                &manager_actor,
                &save(&next_group, "ordinary-template-edit", ordinary_edit),
                NOW,
            )
            .unwrap();
        let copied = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        let mut ordinary_personal = copied.snapshot.clone();
        ordinary_personal
            .grants
            .push(grant(SERVER_TRANSFER_VIEW_OWNER));
        store
            .write(
                &manager_actor,
                &request(
                    "ordinary-member-edit",
                    ServerAuthorizationMutation::EditMember {
                        member_id: members[1].clone(),
                        expected_revision: copied.revision,
                        snapshot: ordinary_personal,
                    },
                ),
                NOW,
            )
            .unwrap();
        let preview = store
            .preview_overwrite(&manager_actor, "next", "stale-copy-preview", NOW)
            .unwrap();
        store
            .write(
                &manager_actor,
                &request(
                    "stale-copy",
                    ServerAuthorizationMutation::CommitOverwrite {
                        preview_id: preview.preview_id,
                    },
                ),
                NOW,
            )
            .unwrap();
        let next_group = group(&store, &owner_actor, "next");
        store
            .write(
                &manager_actor,
                &join(&members[3], &next_group, "stale-first-join"),
                NOW,
            )
            .unwrap();
        let copied_stale = store
            .load_member_authorization(&owner_actor, &members[1], NOW)
            .unwrap();
        let target_for = |anchor: &str| ServerFileAuthorizationTarget {
            root_id: "files".into(),
            root_security_generation: 1,
            definition_version: 1,
            directory_anchor: anchor.into(),
            ancestor_anchors: Default::default(),
        };
        let mut tx = client.transaction().unwrap();
        assert_eq!(
            store.file_effect_fence(
                &mut tx,
                &contexts[1],
                copied_stale.revision,
                &target_for("old"),
                ServerFileAction::List,
                NOW
            ),
            Err(ServerAuthorizationError::Denied)
        );
        tx.rollback().unwrap();
        let mut tx = client.transaction().unwrap();
        assert!(
            store
                .file_effect_fence(
                    &mut tx,
                    &contexts[1],
                    copied_stale.revision,
                    &target_for("live"),
                    ServerFileAction::List,
                    NOW
                )
                .is_ok()
        );
        tx.rollback().unwrap();
        let mut direct_edit = copied_stale.snapshot.clone();
        direct_edit.file_rules[0]
            .allow
            .push(ServerFileAction::Delete);
        denied(
            &store,
            &manager_actor,
            &request(
                "direct-personal-denied",
                ServerAuthorizationMutation::EditMember {
                    member_id: members[1].clone(),
                    expected_revision: copied_stale.revision,
                    snapshot: direct_edit,
                },
            ),
            &mut client,
        );
        let mut changed_binding = next_group.template.clone();
        changed_binding.file_rules[1].directory_anchor = "live".into();
        denied(
            &store,
            &manager_actor,
            &save(&next_group, "binding-change-denied", changed_binding),
            &mut client,
        );
        denied(
            &store,
            &manager_actor,
            &request(
                "direct-create-denied",
                ServerAuthorizationMutation::CreateGroup {
                    group_id: "proxy-group".into(),
                    display_name: "Proxy group".into(),
                    template: ServerAuthorizationSnapshot {
                        schema_version: 1,
                        grants: vec![],
                        file_rules: vec![rule("proxy", "live")],
                    },
                },
            ),
            &mut client,
        );
        store
            .write(
                &owner_actor,
                &request(
                    "empty-file-group",
                    ServerAuthorizationMutation::CreateGroup {
                        group_id: "empty-file-group".into(),
                        display_name: "Empty file group".into(),
                        template: ServerAuthorizationSnapshot {
                            schema_version: 1,
                            grants: vec![],
                            file_rules: vec![rule("empty", "live")],
                        },
                    },
                ),
                NOW,
            )
            .unwrap();
        denied(
            &store,
            &manager_actor,
            &request(
                "delete-template-denied",
                ServerAuthorizationMutation::DeleteGroup {
                    group_id: "empty-file-group".into(),
                    expected_revision: 1,
                },
            ),
            &mut client,
        );
        let mut callback_count = 0;
        let catalog_result = store.with_file_directory_catalog(
            &manager_actor,
            Some((&members[0], &devices[0])),
            NOW,
            |_| {
                callback_count += 1;
                Ok::<_, ()>(())
            },
        );
        assert!(matches!(
            catalog_result,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
        assert_eq!(callback_count, 0);
        let owner_roots = store
            .with_file_directory_catalog(&owner_actor, None, NOW, |roots| {
                Ok::<_, ()>(roots.to_vec())
            })
            .unwrap();
        assert_eq!(owner_roots[0].directory_anchors, ["live".into()].into());
        phase(started, "direct-guards-and-inert-stale-copy");

        // The transfer's current scope and both CAS fields remain mandatory.
        let before = state(&mut client);
        let bad_revision = request(
            "stale-revision",
            ServerAuthorizationMutation::TransferMember {
                member_id: members[1].clone(),
                expected_revision: 1,
                group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                expected_template_revision: users.template_revision,
            },
        );
        assert_eq!(
            store.write(&manager_actor, &bad_revision, NOW),
            Err(ServerAuthorizationError::Conflict)
        );
        let bad_template = request(
            "stale-template",
            ServerAuthorizationMutation::TransferMember {
                member_id: members[1].clone(),
                expected_revision: copied_stale.revision,
                group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                expected_template_revision: 1,
            },
        );
        assert_eq!(
            store.write(&manager_actor, &bad_template, NOW),
            Err(ServerAuthorizationError::Conflict)
        );
        let absent_session = ServerAuthorizationActor::SharedMember(
            SharedMemberContext::from_authenticated_session(workspace.clone(), "9".repeat(32))
                .unwrap(),
        );
        denied(
            &store,
            &absent_session,
            &request(
                "old-session",
                ServerAuthorizationMutation::RenameGroup {
                    group_id: "next".into(),
                    expected_revision: next_group.revision,
                    display_name: "Not applied".into(),
                },
            ),
            &mut client,
        );
        assert_eq!(state(&mut client), before);
        for actor in [&owner_actor, &manager_actor] {
            denied(
                &store,
                actor,
                &request(
                    if matches!(actor, ServerAuthorizationActor::LocalOwner(_)) {
                        "owner-core-edit"
                    } else {
                        "manager-core-edit"
                    },
                    ServerAuthorizationMutation::SaveTemplate {
                        group_id: SERVER_AUTHORIZATION_CORE_GROUP.into(),
                        expected_revision: 1,
                        expected_template_revision: 1,
                        template: ServerAuthorizationSnapshot::default(),
                    },
                ),
                &mut client,
            );
            denied(
                &store,
                actor,
                &request(
                    if matches!(actor, ServerAuthorizationActor::LocalOwner(_)) {
                        "owner-core-delete"
                    } else {
                        "manager-core-delete"
                    },
                    ServerAuthorizationMutation::DeleteGroup {
                        group_id: SERVER_AUTHORIZATION_CORE_GROUP.into(),
                        expected_revision: 1,
                    },
                ),
                &mut client,
            );
        }
        denied(
            &store,
            &manager_actor,
            &join(&members[4], &admin, "protected-join-denied"),
            &mut client,
        );
        denied(
            &store,
            &owner_actor,
            &join(&members[4], &core_before, "core-join-denied"),
            &mut client,
        );
        let manager_revision = store
            .load_member_authorization(&owner_actor, &members[0], NOW)
            .unwrap()
            .revision;
        let before = state(&mut client);
        assert_eq!(
            store.set_member_status(
                &manager_actor,
                &members[0],
                manager_revision,
                ServerMemberStatus::Active,
                ServerMemberStatus::Suspended,
                "protected-status",
                "file.editor.fixture",
                NOW
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store.revoke_member_device(
                &manager_actor,
                &members[0],
                &devices[0],
                manager_revision,
                "protected-device",
                "file.editor.fixture",
                NOW
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(state(&mut client), before);
        let native_member: String = client.query_one("SELECT member_id FROM yichen_server.members WHERE workspace_id=$1 AND role='owner'", &[&workspace]).unwrap().get(0);
        assert_eq!(
            store.set_member_status(
                &manager_actor,
                &native_member,
                1,
                ServerMemberStatus::Active,
                ServerMemberStatus::Suspended,
                "owner-status",
                "file.editor.fixture",
                NOW
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store.revoke_member_device(
                &manager_actor,
                &native_member,
                &owner_device,
                1,
                "owner-device",
                "file.editor.fixture",
                NOW
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(state(&mut client), before);
        assert_eq!(
            group(&store, &owner_actor, SERVER_AUTHORIZATION_CORE_GROUP),
            core_before
        );
        let wrong_owner = ServerAuthorizationActor::LocalOwner(
            TrustedLocalOwnerContext::from_trusted_host(
                workspace.clone(),
                owner_person.clone(),
                "7".repeat(32),
            )
            .unwrap(),
        );
        denied(
            &store,
            &wrong_owner,
            &request(
                "wrong-owner-device",
                ServerAuthorizationMutation::RenameGroup {
                    group_id: "next".into(),
                    expected_revision: next_group.revision,
                    display_name: "Not applied".into(),
                },
            ),
            &mut client,
        );
        phase(started, "scope-cas-and-protected-accounts");
        serde_json::json!({
            "scope":"original real A1/PG editor and template-copy transactions; no native file, App, wire or UI",
            "elapsed_before_exit_ms":started.elapsed().as_millis(), "default_groups":defaults,
            "transfer_before":before_transfer,"transfer_after":retained,"transfer_receipt":transfer_receipt,
            "explicit_copy":copied,"explicit_copy_receipt":overwrite_receipt,"stale_copy":copied_stale,
            "stale_binding_inert":true,"unrelated_live_binding_authorized":true,
            "unchanged_stale_ordinary_template_and_member_edits":true,"manager_direct_edit_zero_partial":true,
            "manager_target_callback_count":callback_count,"scope_and_cas_preserved":true,
            "protected_status_device_and_native_owner_unchanged":true,"core_template_immutable":true,
        })
    }));
    let stopped = process.stop(StopReason::UserRequest);
    if let Err(payload) = outcome {
        if stopped.is_err() {
            eprintln!("owned PG exit failed after fixture failure");
        }
        std::panic::resume_unwind(payload);
    }
    let mut result = outcome.unwrap();
    stopped.unwrap();
    assert!(!cluster.join("postmaster.pid").exists());
    result["actual_pg_exit"] = true.into();
    result["elapsed_ms"] = (started.elapsed().as_millis() as u64).into();
    result["reused_owned_bootstrap"] = reused_bootstrap.is_some().into();
    if reused_bootstrap.is_some() {
        result["original_initialization_elapsed_ms"] = 143_191.into();
    }
    fs::write(
        root.join("directory-editor-results.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    phase(started, "actual-exit");
}
