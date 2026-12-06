#[cfg(windows)]
fn main() -> Result<(), String> {
    use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, path::{Path, PathBuf}, time::Duration};
    use tao::{dpi::LogicalSize, event_loop::EventLoop, window::WindowBuilder};
    use yichen_webview_native::{local_document_fixture as fixture, runtime};

    let (mode, version) = runtime::selection_policy()?;
    if !matches!(mode.as_str(), "bundled_preview" | "fixed_version") {
        return Err("fixture requires the exact selected packaged engine".into());
    }
    let mut program = None;
    let mut output = None;
    let mut action = None;
    let mut isolated_clipboard = false;
    let mut arguments = std::env::args_os().skip(1);
    while let Some(arg) = arguments.next() {
        match arg.to_str() {
            Some("--program-root") if program.is_none() => {
                program = Some(PathBuf::from(arguments.next().ok_or("--program-root requires a path")?));
            }
            Some("--output-root") if output.is_none() => {
                output = Some(PathBuf::from(arguments.next().ok_or("--output-root requires a path")?));
            }
            Some("--confirm-isolated-clipboard") if !isolated_clipboard => isolated_clipboard = true,
            Some("--loader-only" | "--trace-resources" | "--trace-exact-resources" | "--local-document-matrix"
                | "--local-document-profile-matrix" | "--local-document-file-drop" | "--local-document-paste")
                if action.is_none() => action = arg.into_string().ok(),
            _ => return Err("unrecognized or duplicate fixture argument".into()),
        }
    }
    let paste = action.as_deref() == Some("--local-document-paste");
    if paste != isolated_clipboard {
        return Err("paste requires explicit confirmation of a disposable, non-shared Windows clipboard".into());
    }
    let program = program.ok_or("--program-root must name an isolated, staged program")?;
    let program = program.canonicalize().map_err(|_| "fixture program root unavailable")?;
    if action.as_deref() == Some("--loader-only") {
        println!("{}", fixture::loader_probe(&program.join(runtime::BUNDLED_DIRECTORY)));
        println!("{}", fixture::loader_probe(&program.join("runtime").join("webview2")));
        return Ok(());
    }
    let trace_only = action.as_deref() == Some("--trace-resources");
    let exact_resources = action.as_deref() == Some("--trace-exact-resources");
    let matrix = action.as_deref() == Some("--local-document-matrix");
    let file_drop = action.as_deref() == Some("--local-document-file-drop");
    let bundle = match runtime::BundledRuntime::from_program_root(&program) {
        Ok(bundle) => bundle,
        Err(code) => {
            println!("{}", fixture::loader_probe(&program.join(runtime::BUNDLED_DIRECTORY)));
            return Err(code.into());
        }
    };
    bundle.check_host()?;
    if bundle.version() != version { return Err("fixture runtime mismatch".into()); }
    let output = output.ok_or("--output-root must name a new workspace scratch directory")?;
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let parent = parent.canonicalize().map_err(|_| "fixture scratch parent unavailable")?;
    let workspace = Path::new(".").canonicalize().map_err(|_| "fixture workspace unavailable")?;
    if !parent.starts_with(&workspace) || parent.starts_with(&program) || workspace.starts_with(&program) {
        return Err("fixture output must be inside the workspace and outside the staged program".into());
    }
    let leaf = output.file_name().ok_or("fixture scratch name unavailable")?;
    let fixture_root = parent.join(leaf);
    std::fs::create_dir(&fixture_root).map_err(|_| "fixture requires a new scratch directory")?;
    let parent_path = fixture_root.join("local-document-native-fixture-profile");
    std::fs::create_dir(&parent_path).map_err(|_| "fixture requires a new, nonexistent private profile directory")?;
    let profile_root = parent_path.canonicalize().map_err(|_| "fixture profile unavailable")?;
    if profile_root.parent() != Some(fixture_root.as_path()) { return Err("fixture profile escaped its root".into()); }
    let loop_ = EventLoop::new();
    let interactive = file_drop || paste;
    let title = if file_drop { format!("Yichen file-drop fixture {}: starting", std::process::id()) }
        else if paste { format!("Yichen paste fixture {}: starting", std::process::id()) }
        else { "Yichen local document fixture".to_owned() };
    let parent = WindowBuilder::new().with_title(title)
        .with_visible(matrix || interactive).with_focused(false).with_resizable(!interactive)
        .with_inner_size(if interactive { LogicalSize::new(640, 440) } else { LogicalSize::new(480, 320) })
        .build(&loop_).map_err(|_| "fixture parent creation failed")?;
    if paste {
        let evidence = fixture::measure_paste(&parent, &profile_root, &bundle, &version).unwrap_or_else(|error|
            serde_json::json!({"kind":"native_clipboard_paste","version":version,"fixture_error":error,
                "subset_passed":false,"qualification":"not_established_by_this_subset"}));
        let file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(fixture_root.join("local-document-paste.json"))
            .map_err(|_| "paste evidence path unavailable")?;
        serde_json::to_writer_pretty(file, &evidence).map_err(|_| "paste evidence save failed")?;
        println!("{evidence}");
        return if evidence["subset_passed"] == true { Ok(()) }
            else { Err("native document paste subset was not established".into()) };
    }
    if file_drop {
        let evidence = fixture::measure_file_drop(&parent, &profile_root, &bundle, &version).unwrap_or_else(|error|
            serde_json::json!({"kind":"native_external_file_drop","version":version,"fixture_error":error,
                "subset_passed":false,"qualification":"not_established_by_this_subset"}));
        let file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(fixture_root.join("local-document-file-drop.json"))
            .map_err(|_| "file-drop evidence path unavailable")?;
        serde_json::to_writer_pretty(file, &evidence).map_err(|_| "file-drop evidence save failed")?;
        println!("{evidence}");
        if evidence["subset_passed"] != true {
            return Err("native document external file-drop subset was not established".into());
        }
        return Ok(());
    }
    if action.as_deref() == Some("--local-document-profile-matrix") {
        let evidence = fixture::measure_profile_isolation(&parent, &profile_root, &bundle, &version)?;
        let path = fixture_root.join("local-document-profile-isolation.json");
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
            .map_err(|_| "profile evidence path unavailable")?;
        serde_json::to_writer_pretty(file, &evidence).map_err(|_| "profile evidence save failed")?;
        println!("{evidence}");
        if evidence["subset_passed"] != true {
            return Err("native document profile isolation subset did not pass".into());
        }
        return Ok(());
    }
    if matrix {
        let listeners = fixture::Listeners::start()?;
        let control_profile = profile_root.join("same-engine-control");
        std::fs::create_dir(&control_profile).map_err(|_| "cannot create isolated control profile")?;
        let control = fixture::loopback_control(&parent, &control_profile, &bundle, &listeners)?;
        println!("{control}");
        let before = listeners.counts();
        let document_profile = profile_root.join("document");
        std::fs::create_dir(&document_profile).map_err(|_| "cannot create isolated fixture profile")?;
        let mut result = fixture::measure_matrix(&parent, &document_profile, &bundle, &version, listeners.ports)?;
        let after = listeners.counts();
        result.evidence["page_loopback"] = serde_json::json!({"tcp":after[0] - before[0],
            "fetch":after[1] - before[1], "websocket_handshakes":after[2] - before[2], "stun_packets":after[3] - before[3]});
        result.evidence["all_profile_browsers_exited"] = serde_json::json!(control["profile_browser_exited"] == true
            && result.evidence["profile_browser_exited"] == true);
        if let Some(bytes) = result.png {
            let png = fixture_root.join("local-document-native-matrix.capture.png");
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&png)
                .map_err(|_| "fixed capture evidence path already exists or is unavailable")?;
            file.write_all(&bytes).map_err(|_| "capture evidence save failed")?;
            result.evidence["capture"] = capture_pixels(&bytes).unwrap_or_else(|| serde_json::json!({"decoded":false}));
        }
        let missing = matrix_failures(&result.evidence, &control);
        result.evidence["subset_passed"] = missing.is_empty().into();
        result.evidence["unproved_checks"] = serde_json::json!(missing);
        let file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(fixture_root.join("local-document-native-matrix.json"))
            .map_err(|_| "matrix evidence path unavailable")?;
        serde_json::to_writer_pretty(file, &result.evidence).map_err(|_| "matrix evidence save failed")?;
        println!("{}", result.evidence);
        if !missing.is_empty() {
            return Err(format!("native document matrix subset failed: {}", missing.join(", ")));
        }
        return Ok(());
    }
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|_| "loopback unavailable")?;
    let address = listener.local_addr().map_err(|_| "loopback unavailable")?;
    let mut control = TcpStream::connect_timeout(&address, Duration::from_secs(1)).map_err(|_| "control could not reach loopback")?;
    control.write_all(b"GET /positive HTTP/1.0\r\n\r\n").map_err(|_| "control request failed")?;
    let (mut peer, _) = listener.accept().map_err(|_| "control acceptance failed")?;
    peer.set_read_timeout(Some(Duration::from_secs(1))).map_err(|_| "control timeout unavailable")?;
    let mut bytes = [0; 128];
    let read = peer.read(&mut bytes).map_err(|_| "control could not reach listener")?;
    if !bytes[..read].starts_with(b"GET /positive ") { return Err("control request mismatch".into()); }
    drop(peer);
    drop(control);
    listener.set_nonblocking(true).map_err(|_| "loopback observation unavailable")?;
    let mut clean = true;
    if !trace_only && !exact_resources {
        for (leaf, enabled) in [("ipc-disabled", false), ("ipc-positive", true)] {
            let profile = profile_root.join(leaf);
            std::fs::create_dir(&profile).map_err(|_| "cannot create isolated fixture profile")?;
            let evidence = fixture::message_probe(&parent, &profile, &bundle, enabled)?;
            clean &= evidence["profile_browser_exited"] == true;
            println!("{evidence}");
        }
    }
    let profile = profile_root.join("document");
    std::fs::create_dir(&profile).map_err(|_| "cannot create isolated fixture profile")?;
    let result = fixture::measure(&parent, &profile, Some(&bundle), &version, address.port(), exact_resources);
    match result {
        Ok(mut evidence) => {
            evidence["tcp_positive_control"] = true.into();
            let mut observed = 0;
            while let Ok((peer, _)) = listener.accept() { drop(peer); observed += 1; }
            evidence["blocked_probe_tcp_connections"] = observed.into();
            evidence["all_profile_browsers_exited"] = (clean && evidence["profile_browser_exited"] == true).into();
            println!("{evidence}");
        }
        Err(code) => {
            println!("{}", serde_json::json!({"status":"blocked","code":code,"runtime_selected":version,
                "tcp_positive_control":true,"qualification":"not_established"}));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn matrix_failures(evidence: &serde_json::Value, control: &serde_json::Value) -> Vec<&'static str> {
    let baseline = &evidence["baseline"];
    let after = &evidence["observations"];
    let viewport = &evidence["capture"];
    let broker_status = |suffix: &str, status: u32| evidence["request_trace"].as_array().is_some_and(|rows|
        rows.iter().any(|entry| entry["url"].as_str().is_some_and(|url| url.ends_with(suffix))
            && entry["prior_response_status"] == status));
    let checks = [
        ("visible_render", evidence["parent_and_child_visible"] == true
            && baseline["css"] == "rgb(11, 93, 147)"
            && baseline["image"].as_u64().is_some_and(|width| width > 0)
            && baseline["label"] == "executed" && baseline["data"]["inline"] == "approved"
            && viewport["nonblank_expected_document"] == true && viewport["inline_svg_rendered"] == true),
        ("model_click", evidence["model"]["applied"] == true && evidence["model"]["label"] == "clicked"
            && after["label"] == "clicked" && baseline["svg_fill"] == "rgb(231, 175, 53)"
            && after["svg_fill"] == "rgb(71, 162, 157)"),
        ("picker_denial", ["file", "dynamic", "open", "save", "directory"].into_iter().all(|key|
            evidence["gesture_dispatch"][key] == true && after["data"][format!("{key}Gesture").as_str()] == "true")
            && ["file", "dynamic"].into_iter().all(|key| after["data"][key] == "cancelled"
                || after["data"][key] == "attempted" && evidence["html_chooser_requests"][key] == 1)
            && ["open", "save", "directory"].into_iter().all(|key| after["data"][key] == "SecurityError")
            && after["file_count"] == 0 && evidence["owned_picker_dialog_observed"] == false),
        ("loopback_control", ["tcp", "fetch", "websocket_handshakes", "stun_packets"].into_iter()
            .all(|key| control[key].as_u64().is_some_and(|count| count > 0) && evidence["page_loopback"][key] == 0)
            && after["data"]["fetchProbe"] == "blocked" && after["data"]["socket"] == "blocked"),
        ("resource_revocation", evidence["resource_lease"]["before"] == "loaded"
            && evidence["resource_lease"]["after"] == "declined"
            && broker_status("/lease-live.png", 200) && broker_status("/lease-revoked.png", 403)),
        ("profile_exit", evidence["all_profile_browsers_exited"] == true),
    ];
    checks.into_iter().filter_map(|(name, passed)| (!passed).then_some(name)).collect()
}

#[cfg(windows)]
fn capture_pixels(bytes: &[u8]) -> Option<serde_json::Value> {
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), png::Limits { bytes: 8 * 1024 * 1024 });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?.min(8 * 1024 * 1024)];
    let info = reader.next_frame(&mut pixels).ok()?;
    let channels = match info.color_type { png::ColorType::Rgb => 3, png::ColorType::Rgba => 4, _ => return None };
    let mut background_pixels = 0;
    let mut inline_svg_pixels = 0;
    for pixel in pixels[..info.buffer_size()].chunks_exact(channels) {
        match pixel[..3] {
            [11, 93, 147] => background_pixels += 1,
            [231, 175, 53] => inline_svg_pixels += 1,
            _ => {}
        }
    }
    Some(serde_json::json!({"decoded":true,"width":info.width,"height":info.height,"byte_length":bytes.len(),
        "expected_background_pixels":background_pixels,"nonblank_expected_document":background_pixels > 128,
        "expected_inline_svg_pixels":inline_svg_pixels,"inline_svg_rendered":inline_svg_pixels > 128}))
}

#[cfg(not(windows))]
fn main() {}
