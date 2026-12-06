fn component_protocol_descriptor() -> ComponentInstanceSourceDescriptor {
    ComponentInstanceSourceDescriptor {
        canonical_runtime_ref: "captured-runtime".into(),
        data_scope_ref: "captured-data".into(),
        person_id: "person-01".into(),
        workspace_id: "workspace-1".into(),
        component_id: "yichen.music_player".into(),
        component_version: "1.0.0".into(),
        version_digest: "a".repeat(64),
        instance_id: "music-instance-01".into(),
        source_generation: 7,
    }
}

fn component_protocol_request(
    source_id: &str,
    method: Method,
    range: Option<&str>,
) -> tauri::http::Request<Vec<u8>> {
    let mut request = tauri::http::Request::builder()
        .method(method)
        .uri(format!("yichen-media://localhost/{source_id}"));
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    request.body(Vec::new()).expect("component media request")
}

fn component_protocol_response(
    state: &DesktopMediaSourceState,
    captured: &ComponentInstanceSourceDescriptor,
    request: tauri::http::Request<Vec<u8>>,
    current: Arc<ProtocolReadCurrent>,
    now_unix_ms: u64,
) -> tauri::http::Response<Vec<u8>> {
    let resolved = match prepare_component_protocol_source(
        state,
        captured,
        current.as_ref(),
        &request,
        now_unix_ms,
    ) {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (sender, receiver) = std::sync::mpsc::channel();
    let task = dispatch_protocol_source(
        resolved,
        request.method().clone(),
        range,
        state.client.clone(),
        Some(current),
        move |response| {
            sender
                .send(response)
                .expect("component media response receiver");
        },
    );
    if let Some(task) = task {
        tauri::async_runtime::block_on(task).expect("component media worker");
    }
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("component media response")
}

fn component_protocol_cleanup(path: PathBuf, state: DesktopMediaSourceState) {
    state.clear().expect("clear component media sources");
    drop(state);
    fs::remove_dir_all(path.parent().expect("component media fixture parent"))
        .expect("component media fixture cleanup");
}

#[test]
fn component_protocol_rejects_other_person_component_instance_and_module_without_widening_main() {
    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    let captured = component_protocol_descriptor();
    for wrong in [
        ComponentInstanceSourceDescriptor {
            person_id: "person-02".into(),
            ..captured.clone()
        },
        ComponentInstanceSourceDescriptor {
            component_id: "user.other".into(),
            ..captured.clone()
        },
        ComponentInstanceSourceDescriptor {
            instance_id: "music-instance-02".into(),
            ..captured.clone()
        },
    ] {
        let response = component_protocol_response(
            &state,
            &wrong,
            component_protocol_request(&opened.source_id, Method::GET, Some("bytes=2-5")),
            Arc::new(|| Ok(())),
            1_001,
        );
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.body().is_empty());
    }
    let main_source = state
        .resolve_protocol_source(&opened.source_id, "person-01", None, 1_002)
        .expect("main keeps its existing owner-wide media view");
    assert_eq!(
        protocol_source_response(&main_source, &Method::GET, Some("bytes=2-5")).body(),
        b"2345"
    );
    drop(main_source);
    // Same IDs are still not a component lease when the original owner is a module.
    state
        .sources
        .lock()
        .unwrap()
        .get_mut(&opened.source_id)
        .unwrap()
        .owner = MediaSourceConsumerOwner::Module {
        module_id: captured.component_id.clone(),
        workspace_id: captured.workspace_id.clone(),
        instance_id: captured.instance_id.clone(),
    };
    let response = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, None),
        Arc::new(|| Ok(())),
        1_003,
    );
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.body().is_empty());
    assert!(
        state
            .resolve_protocol_source(&opened.source_id, "person-01", Some("workspace-1"), 1_003)
            .is_ok()
    );
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_uses_original_head_ranges_bounded_reads_and_range_errors() {
    let bytes = (0..MAX_PROTOCOL_CHUNK_BYTES + 69)
        .map(|value| (value % 251) as u8)
        .collect::<Vec<_>>();
    let (path, _files, state, opened) = open_fixture(&bytes, 1_000);
    let captured = component_protocol_descriptor();
    for origin in ["yichen-media://localhost", "http://yichen-media.localhost"] {
        let request = tauri::http::Request::builder()
            .uri(format!("{origin}/{}", opened.source_id))
            .header(header::RANGE, "bytes=2-5")
            .body(Vec::new())
            .unwrap();
        let response =
            component_protocol_response(&state, &captured, request, Arc::new(|| Ok(())), 1_001);
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.body(), &bytes[2..=5]);
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            format!("bytes 2-5/{}", bytes.len())
        );
    }
    let head = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::HEAD, None),
        Arc::new(|| Ok(())),
        1_002,
    );
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(content_length(&head), bytes.len().to_string());
    assert!(head.body().is_empty());
    let bounded = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, None),
        Arc::new(|| Ok(())),
        1_003,
    );
    assert_eq!(bounded.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(bounded.body(), &bytes[..MAX_PROTOCOL_CHUNK_BYTES as usize]);
    let invalid = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, Some("bytes=50-10")),
        Arc::new(|| Ok(())),
        1_004,
    );
    assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        invalid.headers()[header::CONTENT_RANGE],
        format!("bytes */{}", bytes.len())
    );
    assert!(invalid.body().is_empty());
    assert_eq!(state.global_protocol_requests.load(Ordering::Acquire), 0);
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_rejects_forged_ids_aliases_methods_and_bodies() {
    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    let captured = component_protocol_descriptor();
    for uri in [
        format!("yichen-media://localhost/forged-source"),
        format!("yichen-media://localhost/{}/", opened.source_id),
        format!("yichen-media://localhost/{}/another", opened.source_id),
        format!(
            "yichen-media://localhost/{}?instance_id=music-instance-01",
            opened.source_id
        ),
        format!("yichen-media://localhost/%61{}", opened.source_id),
        format!("http://yichen-media.localhost:80/{}", opened.source_id),
        format!("http://yichen-media.localhost.evil/{}", opened.source_id),
    ] {
        let request = tauri::http::Request::builder()
            .uri(uri)
            .body(Vec::new())
            .unwrap();
        let response =
            component_protocol_response(&state, &captured, request, Arc::new(|| Ok(())), 1_001);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.body().is_empty());
    }
    let mut request = component_protocol_request(&opened.source_id, Method::GET, None);
    *request.body_mut() = b"forged owner".to_vec();
    assert_eq!(
        component_protocol_response(&state, &captured, request, Arc::new(|| Ok(())), 1_002)
            .status(),
        StatusCode::NOT_FOUND
    );
    let method = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::POST, None),
        Arc::new(|| Ok(())),
        1_003,
    );
    assert_eq!(method.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(method.headers()[header::ALLOW], "GET, HEAD");
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_rejects_expired_released_and_retired_source_authority() {
    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    let captured = component_protocol_descriptor();
    for reason in [
        "component.local_bundle.source_retired",
        "component.local_bundle.identity_changed",
        "component.catalog_stale",
    ] {
        let response = component_protocol_response(
            &state,
            &captured,
            component_protocol_request(&opened.source_id, Method::GET, Some("bytes=2-5")),
            Arc::new(move || Err(reason)),
            1_001,
        );
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.body().is_empty());
    }
    state
        .release(
            &MediaSourceReleaseRequest {
                component_id: captured.component_id.clone(),
                instance_id: captured.instance_id.clone(),
                source_id: opened.source_id.clone(),
            },
            &captured.person_id,
        )
        .expect("original owner releases source");
    let response = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, None),
        Arc::new(|| Ok(())),
        1_002,
    );
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    component_protocol_cleanup(path, state);

    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    let response = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, None),
        Arc::new(|| Ok(())),
        opened.expires_at_unix_ms,
    );
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.body().is_empty());
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_rechecks_native_authority_before_async_read_and_after_read() {
    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    for allowed_checks in [0, 1, 2] {
        let resolved = prepare_component_protocol_source(
            &state,
            &component_protocol_descriptor(),
            &|| Ok(()),
            &component_protocol_request(&opened.source_id, Method::GET, None),
            1_001,
        )
        .ok()
        .expect("original scope");
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&checks);
        let current: Arc<ProtocolReadCurrent> = Arc::new(move || {
            if observed.fetch_add(1, Ordering::AcqRel) < allowed_checks {
                Ok(())
            } else {
                Err("component.local_bundle.source_retired")
            }
        });
        let (sender, receiver) = std::sync::mpsc::channel();
        let task = dispatch_protocol_source(
            resolved,
            Method::GET,
            Some("bytes=2-5".into()),
            state.client.clone(),
            Some(current),
            move |response| {
                sender.send(response).unwrap();
            },
        );
        if let Some(task) = task {
            tauri::async_runtime::block_on(task).expect("revoked component media worker");
        }
        let response = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("revoked component response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            response.body().is_empty(),
            "no previously read bytes escape a retired source"
        );
        assert_eq!(checks.load(Ordering::Acquire), allowed_checks + 1);
    }
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_shares_original_source_and_global_read_permits() {
    let (path, _files, state, opened) = open_fixture(b"0123456789", 1_000);
    let source_active =
        Arc::clone(&state.sources.lock().unwrap()[&opened.source_id].active_protocol_requests);
    for (source_count, global_count) in [
        (MAX_SOURCE_PROTOCOL_REQUESTS, 0),
        (0, MAX_GLOBAL_PROTOCOL_REQUESTS),
    ] {
        source_active.store(source_count, Ordering::Release);
        state
            .global_protocol_requests
            .store(global_count, Ordering::Release);
        let response = component_protocol_response(
            &state,
            &component_protocol_descriptor(),
            component_protocol_request(&opened.source_id, Method::GET, Some("bytes=2-5")),
            Arc::new(|| Ok(())),
            1_001,
        );
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.body().is_empty());
        assert_eq!(source_active.load(Ordering::Acquire), source_count);
        assert_eq!(
            state.global_protocol_requests.load(Ordering::Acquire),
            global_count
        );
    }
    source_active.store(0, Ordering::Release);
    state.global_protocol_requests.store(0, Ordering::Release);
    component_protocol_cleanup(path, state);
}

#[test]
fn component_protocol_preserves_original_network_proxy_and_exact_lease_owner() {
    let bytes = b"0123456789".to_vec();
    let (upstream_url, server) = spawn_probe_and_playback_range_server(bytes.clone(), "audio/mp4");
    let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
    let captured = component_protocol_descriptor();
    let token = NetworkStreamToken {
        person_id: captured.person_id.clone(),
        owner: component_owner(&captured.component_id, &captured.instance_id),
        kind: MediaSourceKind::Audio,
        mime_type: "audio/mp4".into(),
        upstream_url,
        request_headers: vec![("X-Probe-Scope".into(), "opaque".into())],
        ..network_token("captured-network")
    };
    state
        .register_network_stream_token(token.clone(), 1_000)
        .unwrap();
    let probe = tauri::async_runtime::block_on(state.probe_network_source(&token))
        .expect("original network probe");
    let opened = state
        .open_network_prepared(
            &NetworkMediaSourceOpenRequest {
                component_id: captured.component_id.clone(),
                instance_id: captured.instance_id.clone(),
                provider_id: token.provider_id.clone(),
                provider_ref: token.provider_ref.clone(),
                kind: token.kind,
                display_name: token.display_name.clone(),
                mime_type: token.mime_type.clone(),
            },
            &token,
            &probe,
            &captured.person_id,
            1_001,
        )
        .expect("original network lease");
    for wrong in [
        ComponentInstanceSourceDescriptor {
            person_id: "person-02".into(),
            ..captured.clone()
        },
        ComponentInstanceSourceDescriptor {
            component_id: "user.other".into(),
            ..captured.clone()
        },
        ComponentInstanceSourceDescriptor {
            instance_id: "music-instance-02".into(),
            ..captured.clone()
        },
    ] {
        let response = component_protocol_response(
            &state,
            &wrong,
            component_protocol_request(&opened.source_id, Method::GET, Some("bytes=2-5")),
            Arc::new(|| Ok(())),
            1_002,
        );
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.body().is_empty());
    }
    let response = component_protocol_response(
        &state,
        &captured,
        component_protocol_request(&opened.source_id, Method::GET, Some("bytes=2-5")),
        Arc::new(|| Ok(())),
        1_003,
    );
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mp4");
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-5/10");
    assert_eq!(response.body(), &bytes[2..=5]);
    server.join().expect("original network range server");
    state.clear().unwrap();
}
