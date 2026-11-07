// Included only by Desktop's synthetic production-Host fixture composition.
use super::*;
use std::collections::BTreeMap;
use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex}, thread, time::{Duration, Instant}};
use yichen_identity::{FormalIdentityPackageService, KdfParameters, SecretInput};
use yichen_contracts::{ServerAccountAuthentication, WorkspaceInvitation};

pub(super) mod client { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/client.rs")); }
mod forum { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/forum.rs")); }
mod capabilities { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/capabilities/mod.rs")); }
mod pixel { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/pixel/mod.rs")); }
mod authorization { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/authorization/mod.rs")); }
mod receiver_recovery { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/receiver_recovery.rs")); }
mod upload_source_recovery { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/upload_source_recovery.rs")); }

fn client_success<T>(result: Result<T, yichen_interconnect::client::ClientError>, stage: &'static str) -> T {
    result.unwrap_or_else(|error| panic!("thin_host stage={stage} code={}", error.code()))
}

struct Stages { root: PathBuf, started: Instant, values: Vec<Value> }
impl Stages {
    fn new(root: &Path) -> Self { Self { root: root.into(), started: Instant::now(), values: vec![] } }
    fn mark(&mut self, stage: &'static str) {
        let value = json!({"stage":stage,"unix_ms":ipc::unix_time_ms().unwrap(),
            "elapsed_ms":self.started.elapsed().as_millis()});
        println!("thin_host_stage={value}");
        self.values.push(value);
        fs::write(self.root.join("stages.json"), serde_json::to_vec_pretty(&self.values).unwrap()).unwrap();
    }
}

fn actual_session(observer: &mut postgres::Client, workspace: &str, member: &str, client: &client::OwnedClient) -> String {
    let rows = observer.query("SELECT session_id FROM yichen_server.short_sessions WHERE workspace_id=$1 AND member_id=$2 AND person_id=$3 AND device_id=$4 AND state='active' ORDER BY created_at_unix_ms DESC LIMIT 1",
        &[&workspace, &member, &client.person, &client.device]).unwrap();
    assert_eq!(rows.len(), 1, "original Host admits the genuine native actor to the original member");
    rows[0].get(0)
}

#[test]
fn static_thin_host_arguments_are_valid_before_native_bootstrap() {
    RegistrationInputs::new().password_authentication().validate().unwrap();
    for value in [json!({"kind":"boards"}), json!({"kind":"threads","board_id":"1".repeat(32),"cursor":null}),
        json!({"kind":"posts","thread_id":"2".repeat(32),"cursor":null})] {
        serde_json::from_value::<yichen_remote_client::ForumRead>(value).unwrap();
    }
    assert!(serde_json::from_value::<yichen_remote_client::ForumRead>(json!({"kind":"boards","action":"forum.thread_create"})).is_err());
}

#[test]
#[ignore = "owned synthetic Windows Wry Host, PostgreSQL and pinned loopback; no client windows, provider or system credentials"]
fn real_thin_clients_share_account_member_across_devices_and_native_roots() {
    static_thin_host_arguments_are_valid_before_native_bootstrap();
    let inputs = RegistrationInputs::new();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let approved = workspace.join(".validation/remote-client-host-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("host-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
    let mut stages = Stages::new(&root);
    stages.mark("bootstrap_started");
    let mut host = NativeApp::new(&root.join("host-data"), &runtime, "thin-host", "a");
    let mut issuer = NativeApp::new(&root.join("issuer-data"), &runtime, "thin-issuer", "b");
    let (initialized, context) = start_host(&host, &root);
    let published = forum::publish(&host, &initialized);
    let (known, _, _) = super::bootstrap::join_with_page(&host, &issuer, &initialized, &context, &inputs);
    let member = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let target = initialized.workspace.workspace_id.clone();
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server {
        server_license: initialized.license.clone() }).unwrap();
    stages.mark("native_host_and_original_registration_ready");

    let source_package = issuer.scope.profile.paths().identity_directory().join("formal.yid");
    let passphrase = "thin-issuer isolated formal identity passphrase";
    let public_identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let mut first = client::OwnedClient::import(&root.join("client-a"), &source_package,
        "thin-issuer", passphrase, &public_identity);
    let mut second = client::OwnedClient::import(&root.join("client-b"), &source_package,
        "thin-issuer", passphrase, &public_identity);
    assert_eq!(first.person, second.person);
    assert_ne!(first.device, second.device);
    assert_ne!(first.device, issuer.scope.native.device_id);
    let packages = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
        memory_kib: 19_456, iterations: 1, parallelism: 1 }).unwrap();
    let third_passphrase = "Independent synthetic thin identity phrase";
    let third_path = root.join("other-person.yid");
    let mut other = packages.create_at_path(&third_path, "thin-other", "Independent synthetic person",
        &SecretInput::from_utf8(third_passphrase.into()).unwrap(), ipc::unix_time_ms().unwrap()).unwrap();
    other.confirm_backup();
    let mut third = client::OwnedClient::import(&root.join("client-c"), &third_path, "thin-other", third_passphrase,
        other.identity());
    assert_ne!(third.person, first.person);
    assert_ne!(third.device, first.device);
    stages.mark("three_real_native_imports_ready");

    assert_eq!(first.login(&invitation, inputs.password_authentication()), target);
    assert_eq!(second.login(&invitation, inputs.password_authentication()), target);
    assert_eq!(third.login(&invitation, inputs.password_authentication()), target);
    let mut observer = host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
    let first_session = actual_session(&mut observer, &target, &member, &first);
    let second_session = actual_session(&mut observer, &target, &member, &second);
    let third_session = actual_session(&mut observer, &target, &member, &third);
    assert_ne!(first_session, second_session);
    assert_ne!(first_session, third_session);
    let count: i64 = observer.query_one("SELECT count(DISTINCT member_id) FROM yichen_server.member_devices WHERE workspace_id=$1 AND device_id=ANY($2)",
        &[&target, &vec![first.device.clone(), second.device.clone(), third.device.clone()]]).unwrap().get(0);
    assert_eq!(count, 1, "server account, not local person, is the member authority");
    stages.mark("same_account_distinct_actual_sessions");

    for client in [&first, &second, &third] { forum::assert_reads(client, &target, &published); }
    first.start_maintenance();
    second.start_maintenance();
    third.start_maintenance();
    let observed_after = ipc::unix_time_ms().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let row = observer.query_one("SELECT count(*) FROM yichen_server.member_device_interactions WHERE workspace_id=$1 AND member_id=$2 AND device_id=ANY($3) AND last_successful_interaction_at_unix_ms>$4",
            &[&target, &member, &vec![first.device.clone(), second.device.clone(), third.device.clone()], &(observed_after as i64)]).unwrap();
        if row.get::<_, i64>(0) == 3 { break; }
        assert!(Instant::now() < deadline, "normal 500ms maintenance must record real Host keepalive without an open forum view");
        thread::sleep(Duration::from_millis(250));
    }
    stages.mark("host_forum_reads_and_view_independent_keepalive");

    let stale = second.selected(&target);
    second.restart(passphrase, &target);
    assert_eq!(second.client.forum_read(&stale, yichen_remote_client::ForumRead::Boards {}).err().unwrap().code(),
        "remote.request_context_changed");
    assert_ne!(actual_session(&mut observer, &target, &member, &second), second_session);
    forum::assert_reads(&second, &target, &published);
    client_success(first.client.logout_account(&first.selected(&target)), "device_logout");
    assert!(first.client.snapshot().unwrap().sources[0].status == yichen_remote_client::ConnectionStatus::LoginRequired);
    let state: String = observer.query_one("SELECT state FROM yichen_server.short_sessions WHERE session_id=$1", &[&first_session]).unwrap().get(0);
    assert_eq!(state, "revoked");
    actual_session(&mut observer, &target, &member, &second);
    actual_session(&mut observer, &target, &member, &third);
    forum::assert_reads(&second, &target, &published);
    forum::assert_reads(&third, &target, &published);
    stages.mark("restart_refresh_and_device_only_logout");

    let before = third.selected(&target);
    third.client.forget(&before).unwrap();
    assert!(third.client.snapshot().unwrap().sources.is_empty());
    assert_eq!(actual_session(&mut observer, &target, &member, &third), third_session,
        "deliberate local forget is not a remote logout");
    assert_eq!(third.client.forum_read(&before, yichen_remote_client::ForumRead::Boards {}).err().unwrap().code(),
        "remote.request_context_changed");
    let feedback = root.join("client-feedback.json");
    second.client.export_feedback_to_selected_file(&feedback).unwrap();
    let saved = fs::read(&feedback).unwrap();
    let text = std::str::from_utf8(&saved).unwrap();
    assert!(saved.len() <= 65_536);
    let ServerAccountAuthentication::Password { account_name, password } = inputs.password_authentication()
        else { panic!("original synthetic account password"); };
    for forbidden in [first.person.as_str(), second.device.as_str(), third.person.as_str(), invitation.as_str(), passphrase,
        account_name.as_str(), password.expose(), root.to_str().unwrap(), "127.0.0.1", published.body.as_str()] {
        assert!(!text.contains(forbidden), "whitelist feedback cannot contain private context");
    }
    let value: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(value["secret_backend"], "injected_store");
    assert_eq!(value["plaintext_fallback"], false);
    assert!(value["events"].as_array().unwrap().iter().any(|event| event["stage"] == "forum" && event["outcome"] == "ok"));
    assert_eq!(second.client.export_feedback_to_selected_file(&feedback), Err("client.feedback_save_failed"));
    assert_eq!(fs::read(&feedback).unwrap(), saved, "create-new export cannot overwrite an existing feedback file");
    stages.mark("scope_forget_and_actual_whitelist_file_export");

    first.finish(); second.finish(); third.finish();
    drop(observer);
    issuer.finish();
    drop(context);
    host.finish();
    stages.mark("all_owned_resources_returned");
    fs::write(root.join("result.json"), serde_json::to_vec_pretty(&json!({"passed":true,"clients":3,
        "same_root_clients":2,"distinct_native_person":true,"provider_calls":0,"client_windows":0,
        "secret_backend":"injected_store","host_wry":true,"os_storage_gate":false,"mac_linux_gate":false})).unwrap()).unwrap();
    println!("thin client Host evidence retained: {}", root.display());
}
