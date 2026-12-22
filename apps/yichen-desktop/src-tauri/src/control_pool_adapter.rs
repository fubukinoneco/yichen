use super::*;
use yichen_interconnect::{ControlLane, RemoteControlKey, RemoteControlLease};

#[derive(Default)]
pub(super) struct ControlPoolReaper {
    worker: Option<JoinHandle<()>>,
    cleanup_required: bool,
}

pub(super) fn start_reaper(runtime: &DesktopInterconnectState, app: Option<AppHandle>) -> Result<(), &'static str> {
    let mut slot = runtime
        .control_pool_reaper
        .lock()
        .map_err(|_| "remote.control_pool_unavailable")?;
    if runtime.keepalive_stopped.load(Ordering::Acquire) {
        return Err("interconnect.runtime_stopped");
    }
    if slot.worker.as_ref().is_some_and(|worker| !worker.is_finished()) {
        return Ok(());
    }
    if let Some(previous) = slot.worker.take() {
        let _ = previous.join();
    }
    let pool = runtime.control_pool.clone();
    let stopped = Arc::clone(&runtime.keepalive_stopped);
    let source_workers = Arc::clone(&runtime.owned_source_workers);
    slot.worker = Some(
        thread::Builder::new()
            .name("control-pool-maintenance".into())
            .spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    pool.reap_idle();
                    let _ = DesktopInterconnectState::join_finished_source_workers(&source_workers);
                    if !stopped.load(Ordering::Acquire) && let Some(app) = &app
                        && let Ok(now) = ipc::unix_time_ms() {
                        app.state::<transfer_host_runtime::DesktopTransferHostState>().schedule_existing_sources(app, now);
                    }
                    thread::park_timeout(Duration::from_millis(500));
                }
                pool.clear();
            })
            .map_err(|_| "remote.control_pool_unavailable")?,
    );
    slot.cleanup_required = true;
    Ok(())
}

pub(super) fn stop_reaper(runtime: &DesktopInterconnectState) {
    // Registrations check this fence under their activity lock. An admission
    // that already read the open fence remains counted until actual release.
    runtime.keepalive_stopped.store(true, Ordering::Release);
    if let Ok(slot) = runtime.control_pool_reaper.try_lock() {
        if let Some(worker) = slot.worker.as_ref() {
            worker.thread().unpark();
        }
    }
}

pub(super) fn join_stopped_reaper_if_finished(runtime: &DesktopInterconnectState) -> Result<bool, &'static str> {
    let mut slot = match runtime.control_pool_reaper.try_lock() {
        Ok(slot) => slot,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
        Err(_) => return Err("remote.control_pool_unavailable"),
    };
    if let Some(worker) = slot.worker.as_ref() {
        // The original pool owner clears its own connections before returning.
        // Neither that clear nor a live join is performed by terminal polling.
        worker.thread().unpark();
        if !worker.is_finished() { return Ok(false); }
    }
    if let Some(worker) = slot.worker.take() {
        if worker.join().is_ok() {
            slot.cleanup_required = false;
        } else {
            crate::interconnect_debug::record("interconnect.control_pool_reaper", Some("interconnect.background_worker_failed"), 0, None, None);
        }
    }
    if slot.cleanup_required {
        // A maintenance panic may have skipped its original terminal clear.
        // Retry only that same App's pool, in a separately observed worker.
        let pool = runtime.control_pool.clone();
        slot.worker = Some(thread::Builder::new().name("control-pool-release".into())
            .spawn(move || pool.clear()).map_err(|_| "remote.control_pool_unavailable")?);
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn checkout(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    pinned: &PinnedServerCertificate,
    license: &ServerLicense,
    session: &RemoteAuthenticatedSession,
    lane: ControlLane,
) -> Result<RemoteControlLease, &'static str> {
    checkout_registered(identity, runtime, scope, pinned, license, session, lane, None)
}

pub(super) fn checkout_registered(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState, scope: &AuthenticatedInterconnectScope,
    pinned: &PinnedServerCertificate, license: &ServerLicense, session: &RemoteAuthenticatedSession,
    lane: ControlLane,
    continuation: Option<(&super::shutdown_owner::SourceWorkContinuation, &yichen_contracts::TransferManagementRequest)>,
) -> Result<RemoteControlLease, &'static str> {
    if runtime.keepalive_stopped.load(Ordering::Acquire) {
        let (work, action) = continuation.ok_or("interconnect.runtime_stopped")?;
        work.validate(runtime, scope, action)?;
    }
    identity.check_interconnect_scope(scope)?;
    validate_session_binding(
        session,
        &license.claims.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
        ipc::unix_time_ms()?,
    )?;
    let key = RemoteControlKey {
        source_id: session.workspace_id.clone(),
        principal_id: session
            .member_id
            .clone()
            .ok_or("remote.authentication_binding_invalid")?,
        device_id: session.device_id.clone(),
        identity_epoch: scope.epoch.clone(),
        session_binding_digest: hex(&Sha256::digest(session.session_id.as_bytes())),
        lane,
    };
    let selector = crate::workspace_connections::LocatorAccountSelector::ServerMember(
        session.member_id.clone().ok_or("remote.authentication_binding_invalid")?,
    );
    let locator = super::target_locator::resolve_server(scope, license, Some(&selector))?;
    match locator.target_locator() {
        Some(address) => runtime.control_pool.checkout_locator(key, pinned, address),
        None => runtime.control_pool.checkout(key, pinned, &locator.candidate_addresses),
    }
        .map_err(|error| match error {
            yichen_interconnect::ControlPoolError::Busy => "remote.control_busy",
            yichen_interconnect::ControlPoolError::Connect(kind) => map_transport_error(kind),
            _ => "remote.client_configuration_failed",
        })
}

fn validate_session_binding(
    session: &RemoteAuthenticatedSession,
    workspace: &str,
    person: &str,
    device: &str,
    now: u64,
) -> Result<(), &'static str> {
    if session.workspace_id != workspace
        || session.device_id != device
        || session.person_id != person
    {
        return Err("remote.request_context_changed");
    }
    if now >= session.expires_at_unix_ms {
        return Err("remote.session_expired");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn natural_expiry_is_renewable_but_subject_change_is_not() {
        let session = RemoteAuthenticatedSession {
            schema_version: yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "1".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("2".repeat(32)),
            workspace_id: "3".repeat(32),
            person_id: "4".repeat(64),
            device_id: "5".repeat(32),
            member_id: Some("6".repeat(32)),
            granted_capabilities: vec!["workspace.read".into()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 100,
            expires_at_unix_ms: 100,
        };
        let expired = validate_session_binding(
            &session,
            &session.workspace_id,
            &session.person_id,
            &session.device_id,
            100,
        );
        assert_eq!(expired, Err("remote.session_expired"));
        assert!(remote_session_requires_authentication(expired.unwrap_err()));
        let changed = validate_session_binding(
            &session,
            &session.workspace_id,
            &session.person_id,
            "different-device",
            100,
        );
        assert_eq!(changed, Err("remote.request_context_changed"));
        assert!(!remote_session_requires_authentication(
            changed.unwrap_err()
        ));
    }
    #[test]
    fn sent_mutation_response_loss_is_uncertain_and_not_a_transport_retry() {
        let result = uncertain_mutation_result::<()>(
            Err("remote.response_receive_failed"),
            RemoteRequestEffect::Mutation,
        );
        assert_eq!(result, Err("remote.mutation_effect_uncertain"));
        assert!(!remote_transport_retryable(result.unwrap_err()));
        assert!(!remote_session_requires_authentication(result.unwrap_err()));
        assert_eq!(
            uncertain_mutation_result::<()>(
                Err("remote.response_receive_failed"),
                RemoteRequestEffect::ReadOnly
            ),
            Err("remote.response_receive_failed")
        );
    }

    #[test]
    fn reaper_installs_once_and_has_a_bounded_application_stop() {
        let runtime = DesktopInterconnectState::default();
        start_reaper(&runtime, None).expect("install");
        let first = runtime
            .control_pool_reaper
            .lock()
            .expect("worker")
            .worker
            .as_ref()
            .expect("installed")
            .thread()
            .id();
        start_reaper(&runtime, None).expect("idempotent install");
        assert_eq!(
            runtime
                .control_pool_reaper
                .lock()
                .expect("worker")
                .worker
                .as_ref()
                .expect("installed")
                .thread()
                .id(),
            first
        );
        let started = std::time::Instant::now();
        runtime.shutdown().expect("terminal joins the stopped control reaper");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            runtime
                .control_pool_reaper
                .lock()
                .expect("worker")
                .worker
                .is_none()
        );
    }

    #[test]
    fn terminal_shutdown_deadline_retains_blocked_control_reaper() {
        let runtime = Arc::new(DesktopInterconnectState::default());
        let (entered, running) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = entered.send(());
            let _ = blocked.recv_timeout(Duration::from_secs(4));
        });
        let original = worker.thread().id();
        *runtime.control_pool_reaper.lock().unwrap() = ControlPoolReaper { worker: Some(worker), cleanup_required: true };
        running.recv_timeout(Duration::from_secs(2)).unwrap();

        let terminal = Arc::clone(&runtime);
        let (done, result) = std::sync::mpsc::channel();
        let caller = thread::spawn(move || {
            let _ = done.send(terminal.shutdown_before(Instant::now() + Duration::from_millis(40)));
        });
        let before_release = result.recv_timeout(Duration::from_secs(1));
        let retained = runtime.control_pool_reaper.try_lock().ok().and_then(|slot|
            slot.worker.as_ref().map(|worker| worker.thread().id()));
        release.send(()).unwrap();
        caller.join().unwrap();
        runtime.shutdown().unwrap();

        assert_eq!(before_release, Ok(Err("interconnect.background_shutdown_pending")));
        assert_eq!(retained, Some(original));
        assert!(runtime.control_pool_reaper.lock().unwrap().worker.is_none());
        assert!(runtime.keepalive_stopped.load(Ordering::Acquire));
    }

    #[test]
    fn maintenance_reaps_finished_source_threads_before_releasing_activity() {
        let runtime = DesktopInterconnectState::default();
        start_reaper(&runtime, None).unwrap();
        let (completed, ready) = std::sync::mpsc::channel();
        runtime.spawn_owned_source_worker(runtime.register_owned_source_work().unwrap(), move || {
            completed.send(()).unwrap();
        }).unwrap();
        ready.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while *runtime.owned_source_activity.0.lock().unwrap() != 0 {
            assert!(Instant::now() < deadline, "normal maintenance must release completed thread ownership without terminal exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(runtime.owned_source_workers.lock().unwrap().is_empty());
        assert!(!runtime.keepalive_stopped.load(Ordering::Acquire));
        runtime.shutdown().unwrap();
    }

    #[test]
    fn maintenance_reclaims_idle_without_waiting_for_keepalive_progress() {
        use yichen_interconnect::{
            ControlPoolLimits, RemoteControlPool, RemoteTlsListener, RemoteTransportTimeouts,
            build_server_config, generate_tls_identity,
        };
        const SERVER: &str = "0123456789abcdef0123456789abcdef";
        let cert = generate_tls_identity(SERVER).expect("synthetic certificate");
        let pinned = PinnedServerCertificate::new(
            SERVER,
            cert.certificate_der().to_vec(),
            cert.fingerprint().clone(),
        )
        .expect("pin");
        let listener = RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("loopback"),
            build_server_config(cert.certificate_der(), cert.private_key_pkcs8_der()).expect("TLS"),
            RemoteTransportTimeouts::new(
                Duration::from_secs(2),
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .expect("timeouts"),
        )
        .expect("listener");
        let address = format!("https://{}", listener.local_addr().expect("address"));
        let (closed, received) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let pending = loop {
                if let Some(pending) = listener.accept_pending().expect("accept") {
                    break pending;
                }
                thread::sleep(Duration::from_millis(5));
            };
            let mut connection = pending.complete().expect("handshake");
            let request = connection.receive::<serde_json::Value>().expect("request");
            connection.send(&request).expect("response");
            let ended = connection.receive::<serde_json::Value>().is_err();
            let _ = closed.send(ended);
        });
        let mut runtime = DesktopInterconnectState::default();
        runtime.control_pool = RemoteControlPool::new(ControlPoolLimits {
            idle_ttl: Duration::from_millis(25),
            ..ControlPoolLimits::default()
        })
        .expect("pool");
        start_reaper(&runtime, None).expect("start maintenance");
        let mut lease = runtime
            .control_pool
            .checkout(
                RemoteControlKey {
                    source_id: "source".into(),
                    principal_id: "member".into(),
                    device_id: "device".into(),
                    identity_epoch: "epoch".into(),
                    session_binding_digest: "1".repeat(64),
                    lane: ControlLane::Control,
                },
                &pinned,
                &[address],
            )
            .expect("checkout");
        lease
            .send(&serde_json::json!({"control": true}))
            .expect("send");
        let _: serde_json::Value = lease.receive().expect("response");
        lease.finish_success();
        // No keepalive refresh runs here: its independent worker must reap the idle socket.
        let reclaimed = received.recv_timeout(Duration::from_millis(900));
        runtime.shutdown().expect("join the control pool owner");
        server.join().expect("listener stopped");
        assert_eq!(reclaimed, Ok(true));
    }
}
