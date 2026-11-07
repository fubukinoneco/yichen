// Current session/key qualification uses the existing fixture PG and real locks.
use super::*;
use yichen_contracts::ServerSessionState;
use yichen_server::{PostgresSessionStore, ServerSessionError, ShortSessionRecord};

struct OwnedCurrentRead(Option<JoinHandle<Result<(u64, bool), ServerSessionError>>>);
impl Drop for OwnedCurrentRead {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() { let _ = worker.join(); }
    }
}

pub(super) fn assert_current_session_qualification(host: &NativeApp, context: &Arc<ServerHostContext>,
    session_id: &str, member_id: &str, device_id: &str, observer: &mut postgres::Client) {
    let postgres = host.app.state::<DesktopPostgresState>();
    let mut client = postgres.connect_primary_server_database_for_authorization_scope(&host.scope, &context.license).unwrap();
    let reader_pid: i32 = client.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let store = Arc::new(PostgresSessionStore::new(client));
    let (_, phase) = store.refresh_current_session(session_id).unwrap();
    let stale = phase - 1;
    assert_eq!(store.refresh_session(session_id, stale).unwrap_err().kind(), ServerSessionErrorKind::InvalidInput);
    assert_eq!(store.shared_session_device_public_key(&context.license.claims.workspace_id, session_id, stale)
        .unwrap_err().kind(), ServerSessionErrorKind::InvalidInput);
    let expected_key: String = observer.query_one("SELECT device_public_key FROM yichen_server.member_devices
        WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",
        &[&context.license.claims.workspace_id, &member_id, &device_id]).unwrap().get(0);
    let (current_key, _) = store.shared_session_device_public_key_current(&context.license.claims.workspace_id, session_id).unwrap();
    assert!(current_key == expected_key, "current-key keeps the original registered device binding");
    let mut blocker = postgres.connect_primary_server_database_for_authorization_scope(&host.scope, &context.license).unwrap();
    let blocker_pid: i32 = blocker.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    for key_read in [false, true] {
        // Roll back the lock before a failed assertion drops and joins the probe.
        let mut probe = OwnedCurrentRead(None);
        let mut locked = blocker.transaction().unwrap();
        locked.query_one("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", &[&session_id]).unwrap();
        let entered_at = ipc::unix_time_ms().unwrap();
        let source = Arc::clone(&store);
        let session = session_id.to_owned();
        let workspace = context.license.claims.workspace_id.clone();
        let expected_member = member_id.to_owned();
        let expected_device = device_id.to_owned();
        let expected_key = expected_key.clone();
        probe.0 = Some(thread::spawn(move || {
            if key_read {
                let (key, at) = source.shared_session_device_public_key_current(&workspace, &session)?;
                Ok((at, key == expected_key))
            } else {
                let (session, at) = source.refresh_current_session(&session)?;
                Ok((at, session.member_id == expected_member && session.device_id == expected_device))
            }
        }));
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let blocked: bool = observer.query_one("SELECT $1=ANY(pg_blocking_pids($2))",
                &[&blocker_pid, &reader_pid]).unwrap().get(0);
            if blocked { break; }
            assert!(Instant::now() < deadline, "the exact owned current-qualification backend must wait on the real lock");
            thread::sleep(Duration::from_millis(5));
        }
        let released_at = loop {
            let at = ipc::unix_time_ms().unwrap();
            if at > entered_at { break at; }
            assert!(Instant::now() < deadline, "the real clock must advance while qualification is blocked");
            thread::yield_now();
        };
        locked.commit().unwrap();
        let (sampled_at, same_binding) = probe.0.take().unwrap().join().unwrap().unwrap();
        assert!(sampled_at >= released_at && sampled_at > entered_at, "current qualification samples after actual PG lock release");
        assert!(same_binding, "waiting does not change the normal session/device binding");
        let seen: i64 = observer.query_one("SELECT last_seen_at_unix_ms FROM yichen_server.short_sessions WHERE session_id=$1",
            &[&session_id]).unwrap().get(0);
        assert!(seen as u64 >= sampled_at, "the original session stores the qualified phase time without rewriting event time");
    }
    assert_interaction_event_time(host, context, &store, reader_pid, session_id, observer);
    println!("actual current-session/key regression: explicit stale time denied; locked current qualification, queued TLS keepalive and event-time/current-authorization controls passed");
}

fn keepalive_request(workspace_id: &str, session_id: &str) -> RemoteRequestEnvelope<Value> {
    RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap()).unwrap(),
        request_id: ipc::random_hex(16).unwrap(),
        workspace_id: workspace_id.into(),
        scope: RemoteRequestScope::Session { session_id: session_id.into() },
        operation: workspace_keepalive::OPERATION.into(),
        effect: RemoteRequestEffect::ReadOnly,
        client_time_unix_ms: ipc::unix_time_ms().unwrap(),
        payload: json!({}),
        idempotency: None,
    }
}

fn assert_queued_request_uses_current_qualification(host: &NativeApp, context: &Arc<ServerHostContext>,
    session_id: &str, member_id: &str, device_id: &str, observer: &mut postgres::Client) {
    // This connection can qualify reentrantly while the actual TLS request waits
    // on its session-level lock. Dropping it releases the lock even on a panic.
    let mut probe = OwnedCurrentRead(None);
    let mut blocker = host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database_for_authorization_scope(&host.scope, &context.license).unwrap();
    let blocker_pid: i32 = blocker.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    blocker.query_one("SELECT pg_advisory_lock(hashtextextended($1, 0))", &[&session_id]).unwrap();
    let qualifier = PostgresSessionStore::new(blocker);
    let request = keepalive_request(&context.license.claims.workspace_id, session_id);
    let license = context.license.clone();
    let expected_member = member_id.to_owned();
    let expected_device = device_id.to_owned();
    probe.0 = Some(thread::spawn(move || {
        let pinned = yichen_interconnect::verify_known_server_license(&license).unwrap();
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).unwrap();
        let mut connection = client.connect_candidates(&license.claims.candidate_addresses).unwrap();
        let response = exchange_raw(&mut connection, RemoteWireRequest::Session { request: Box::new(request) }).unwrap();
        let RemoteWireResponse::Session { response } = response else { panic!("queued keepalive requires its normal session response"); };
        let RemoteResponseOutcome::Succeeded { data } = response.outcome else { panic!("queued keepalive must not report false session expiry"); };
        assert_eq!(data["observed_at_unix_ms"], json!(response.server_time_unix_ms));
        Ok((response.server_time_unix_ms, data["workspace_id"] == json!(license.claims.workspace_id)
            && data["member_id"] == json!(expected_member) && data["device_id"] == json!(expected_device)))
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let blocked: bool = observer.query_one("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            &[&blocker_pid]).unwrap().get(0);
        if blocked { break; }
        assert!(Instant::now() < deadline, "the original TLS session request must reach its actual qualification lock");
        thread::sleep(Duration::from_millis(5));
    }
    let blocked_at = ipc::unix_time_ms().unwrap();
    while ipc::unix_time_ms().unwrap() <= blocked_at {
        assert!(Instant::now() < deadline, "advance the real clock after the queued request reached PG");
        thread::yield_now();
    }
    let (_, advanced_at) = qualifier.refresh_current_session(session_id).unwrap();
    let mut blocker = qualifier.into_client().unwrap();
    let unlocked: bool = blocker.query_one("SELECT pg_advisory_unlock(hashtextextended($1, 0))", &[&session_id]).unwrap().get(0);
    assert!(unlocked);
    let (request_at, same_binding) = probe.0.take().unwrap().join().unwrap().unwrap();
    assert!(request_at >= advanced_at && advanced_at > blocked_at,
        "request entry must use a fresh qualification after the other real session refresh");
    assert!(same_binding, "the successful ACK retains the original workspace/member/device session");
}

fn assert_interaction_event_time(host: &NativeApp, context: &Arc<ServerHostContext>, store: &Arc<PostgresSessionStore>,
    reader_pid: i32, source_session_id: &str, observer: &mut postgres::Client) {
    let (source, event_at) = store.refresh_current_session(source_session_id).unwrap();
    let account: Option<String> = observer.query_one("SELECT account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1",
        &[&source_session_id]).unwrap().get(0);
    // Only this owned session is shortened or invalidated below; normal Host
    // authority, credentials and the original authenticated session stay intact.
    let isolated = store.insert_bounded_session(&ShortSessionRecord {
        session_id: ipc::random_hex(16).unwrap(), workspace_id: source.workspace_id.clone(), server_id: source.server_id.clone(),
        member_id: source.member_id.clone(), person_id: source.person_id.clone(), device_id: source.device_id.clone(),
        policy_generation: source.policy_generation, account_authorization: account.map(|value| serde_json::from_str(&value).unwrap()),
        state: ServerSessionState::Active, created_at_unix_ms: source.created_at_unix_ms, last_seen_at_unix_ms: event_at,
        idle_expires_at_unix_ms: source.idle_expires_at_unix_ms, expires_at_unix_ms: source.expires_at_unix_ms,
    }).unwrap();
    store.install_session_capabilities(&isolated.session_id, &["workspace.read".into()], event_at).unwrap();
    assert_queued_request_uses_current_qualification(host, context, &isolated.session_id,
        &isolated.member_id, &isolated.device_id, observer);
    let (_, event_at) = store.refresh_current_session(&isolated.session_id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while ipc::unix_time_ms().unwrap() <= event_at {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    let (renewed, newer_at) = store.refresh_current_session_context(&isolated.session_id).unwrap();
    assert_eq!(store.record_successful_interaction(&isolated.session_id, event_at).unwrap_err().kind(), ServerSessionErrorKind::InvalidInput);
    let request = keepalive_request(&isolated.workspace_id, &isolated.session_id);
    let response = workspace_keepalive::respond(&request, context, &renewed.session,
        ServerContentProfile::for_device(renewed.device_type), event_at).unwrap();
    let RemoteWireResponse::Session { response } = response else { panic!("committed current interaction requires ACK"); };
    let RemoteResponseOutcome::Succeeded { data } = response.outcome else { panic!("a valid older event must not fail after a newer refresh"); };
    assert_eq!(data["observed_at_unix_ms"], json!(event_at), "ACK keeps the actual event time, not the authorization time");
    let row = observer.query_one("SELECT last_seen_at_unix_ms,idle_expires_at_unix_ms FROM yichen_server.short_sessions WHERE session_id=$1",
        &[&isolated.session_id]).unwrap();
    assert_eq!(row.get::<_, i64>(0) as u64, newer_at);
    assert_eq!(row.get::<_, i64>(1) as u64, renewed.idle_expires_at_unix_ms, "interaction does not renew the session");
    for invalid_event in [isolated.created_at_unix_ms - 1, ipc::unix_time_ms().unwrap() + 60_000] {
        assert_eq!(store.record_current_successful_interaction(&isolated.session_id, invalid_event).unwrap_err().kind(),
            ServerSessionErrorKind::InvalidInput);
    }

    let mut probe = OwnedCurrentRead(None);
    let mut blocker = host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database_for_authorization_scope(&host.scope, &context.license).unwrap();
    let blocker_pid: i32 = blocker.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let mut locked = blocker.transaction().unwrap();
    locked.query_one("SELECT session_id FROM yichen_server.short_sessions WHERE session_id=$1 FOR UPDATE", &[&isolated.session_id]).unwrap();
    let writer = Arc::clone(store);
    let session_id = isolated.session_id.clone();
    probe.0 = Some(thread::spawn(move || {
        let error = writer.record_current_successful_interaction(&session_id, event_at).unwrap_err();
        Ok((0, error.kind() == ServerSessionErrorKind::SessionExpired))
    }));
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let blocked: bool = observer.query_one("SELECT $1=ANY(pg_blocking_pids($2))", &[&blocker_pid, &reader_pid]).unwrap().get(0);
        if blocked { break; }
        assert!(Instant::now() < deadline, "the current interaction must wait on the real session row lock");
        thread::sleep(Duration::from_millis(5));
    }
    let cutoff = ipc::unix_time_ms().unwrap() + 10;
    locked.execute("UPDATE yichen_server.short_sessions SET idle_expires_at_unix_ms=$2 WHERE session_id=$1",
        &[&isolated.session_id, &(cutoff as i64)]).unwrap();
    while ipc::unix_time_ms().unwrap() < cutoff {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    locked.commit().unwrap();
    assert!(probe.0.take().unwrap().join().unwrap().unwrap().1, "a historical valid event cannot hide current expiry after row-lock wait");
    observer.execute("UPDATE yichen_server.short_sessions SET state='revoked',idle_expires_at_unix_ms=$2 WHERE session_id=$1",
        &[&isolated.session_id, &(renewed.idle_expires_at_unix_ms as i64)]).unwrap();
    assert_eq!(store.record_current_successful_interaction(&isolated.session_id, event_at).unwrap_err().kind(), ServerSessionErrorKind::SessionInactive);
    observer.execute("UPDATE yichen_server.short_sessions SET state='active',policy_generation=policy_generation+1 WHERE session_id=$1",
        &[&isolated.session_id]).unwrap();
    assert_eq!(store.record_current_successful_interaction(&isolated.session_id, event_at).unwrap_err().kind(), ServerSessionErrorKind::MemberPolicyRejected);
    let future_seen = ipc::unix_time_ms().unwrap() + 60_000;
    observer.execute("UPDATE yichen_server.short_sessions SET state='active',last_seen_at_unix_ms=$2,idle_expires_at_unix_ms=$3 WHERE session_id=$1",
        &[&isolated.session_id, &(future_seen as i64), &((future_seen + 60_000) as i64)]).unwrap();
    assert_eq!(store.record_current_successful_interaction(&isolated.session_id, event_at).unwrap_err().kind(), ServerSessionErrorKind::InvalidInput,
        "an actual authorization clock regression is not clamped to last_seen");
    observer.execute("DELETE FROM yichen_server.short_sessions WHERE session_id=$1", &[&isolated.session_id]).unwrap();
}
