//! Benign native display test using only synthetic WebUI and a fresh private profile.
use super::*;
use std::{collections::BTreeMap, fs, path::PathBuf, time::{Duration, Instant}};
use tao::{event::Event, event_loop::{ControlFlow, EventLoop, EventLoopBuilder},
    platform::{run_return::EventLoopExtRunReturn, windows::EventLoopBuilderExtWindows}, window::WindowBuilder};

enum Observation {
    Preparation(RealmPreparationState),
    Dom(String),
    Component(String),
}

#[test]
#[ignore = "requires tools/verify/painting-project-media.py and its disposable gallery"]
fn project_media_can_manage_a_disposable_catalogue_without_author_ipc() {
    let fixture = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").unwrap());
    let evidence = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_EVIDENCE").unwrap());
    let runtime = runtime::BundledRuntime::from_program_root(
        &PathBuf::from(std::env::var_os("YICHEN_PROJECT_PAGE_RUNTIME_ROOT").unwrap())
    ).unwrap();
    let health = fs::read(fixture.join("gallery-health.json")).unwrap();
    let primary = fixture.join("gallery").join("image manger");
    let pin = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(primary.to_str().unwrap().as_bytes()));
    let assets = ProjectPageAssets::project_media(8191, &pin[..16], &health).unwrap();
    let mut events = EventLoopBuilder::<Observation>::with_user_event().with_any_thread(true).build();
    let window = WindowBuilder::new().with_visible(false).with_title("Disposable gallery").build(&events).unwrap();
    let relay = events.create_proxy();
    let visible = RealmLayout { x: 0.0, y: 0.0, width: 900.0, height: 620.0, visible: true };
    let clip = ClipRegion::new(900, 620, vec![yichen_webview_native::ClipRect {
        x: 0, y: 0, width: 900, height: 620,
    }]).unwrap();
    let realm = WindowsRealm::create_project_page(&window,
        fixture.join("project-page-profiles/managed-v1").join(format!("local-{}", "e".repeat(48))),
        Some(&runtime), assets, visible, &clip, || Ok(true),
        move |state| { let _ = relay.send_event(Observation::Preparation(state)); }
    ).unwrap();
    let browser_exit = realm.observe_browser_exit().unwrap();
    let view = realm.inner.view.as_ref().unwrap();
    let deadline = Instant::now() + Duration::from_secs(24);
    let mut result = Value::Null;
    let mut next = Instant::now();
    let mut pending = false;
    let delivery = events.create_proxy();
    events.run_return(|event, _, flow| {
        if let Event::UserEvent(Observation::Dom(raw)) = event {
            pending = false;
            result = serde_json::from_str(&raw).unwrap_or_default();
            next = Instant::now() + Duration::from_millis(175);
        }
        if realm.preparation_state() == RealmPreparationState::Failed || Instant::now() >= deadline
            || result["step"] == "moved" || result["error"] == true {
            *flow = ControlFlow::Exit;
            return;
        }
        if realm.preparation_state() == RealmPreparationState::Ready && !pending && Instant::now() >= next {
            pending = true;
            let delivery = delivery.clone();
            view.evaluate_script_with_callback(r#"(() => {
                const byId = id => document.getElementById(id);
                const thumb = document.querySelector('.thumb');
                const displayed = thumb?.querySelector('img')?.naturalWidth > 0;
                const step = document.body.dataset.qa;
                if (!step && displayed) {
                    thumb.click();
                    if (!byId('preview').open) return {error:true};
                    document.body.dataset.qa = 'saving';
                    byId('preview-save').click();
                } else if (step === 'saving' && displayed && !byId('preview').open
                           && byId('summary').textContent.includes('正式 1')) {
                    document.body.dataset.qa = 'formal';
                    document.querySelector('[data-bucket="formal"]').click();
                } else if (step === 'formal' && displayed && !byId('folder-tools').hidden
                           && byId('move-folder').options.length > 1 && !byId('more').offsetWidth) {
                    byId('move-folder').value = 'QA';
                    thumb.querySelector('input').click();
                    if (byId('move-selected').disabled) return {error:true};
                    document.body.dataset.qa = 'moving';
                    byId('move-selected').click();
                } else if (step === 'moving' && displayed && byId('notice').textContent.includes('已移动')) {
                    document.body.dataset.qa = 'moved';
                }
                return {step:document.body.dataset.qa || 'loading', image:displayed,
                    error:byId('notice')?.className === 'error', controls:byId('upload')?.hidden
                        && byId('preview-download')?.hidden && byId('preview-copy')?.hidden,
                    noBridge:typeof window.__TAURI_INTERNALS__ === 'undefined' && typeof window.__YICHEN_COMPONENT_BOOTSTRAP__ === 'undefined'};
            })()"#, move |body| { let _ = delivery.send_event(Observation::Dom(body)); }).unwrap();
        }
        *flow = ControlFlow::WaitUntil(if pending || realm.preparation_state() == RealmPreparationState::Pending {
            deadline
        } else { next });
    });
    let prepared = realm.preparation_state();
    let resizing = (prepared == RealmPreparationState::Ready).then(|| resize_project(&realm, RealmLayout {
        width: 640.0, height: 420.0, visible: false, ..visible
    }));
    drop(realm);
    let exited = released(&mut events, &browser_exit);
    fs::write(evidence.join("gallery-display.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "engine": runtime.version(), "prepared": format!("{prepared:?}"), "dom": result, "profile_exit": exited,
        "resizing": resizing,
    })).unwrap()).unwrap();
    assert_eq!(prepared, RealmPreparationState::Ready);
    assert_eq!(result["step"], "moved", "{result}");
    assert!(exited && result["controls"] == true && result["image"] == true && result["noBridge"] == true);
}

fn resize_project(realm: &WindowsRealm, initial: RealmLayout) -> Value {
    use yichen_webview_native::{ClipRect, child_surface_visibility};
    let controller = realm.inner.view.as_ref().unwrap().controller();
    let full = |width, height| ClipRegion::new(width, height, vec![
        ClipRect { x: 0, y: 0, width, height }
    ]).unwrap();
    let visible = RealmLayout { visible: true, ..initial };
    let measure = |dx: u32, dy: u32| {
        realm.layout(visible, Some(&full(640, 420))).unwrap();
        let mut times = Vec::new();
        for step in 1..=48 {
            let (width, height) = (640 + dx * step, 420 + dy * step);
            let clip = full(width, height);
            let next = RealmLayout { width: f64::from(width), height: f64::from(height), ..visible };
            let start = Instant::now();
            realm.layout(next, Some(&clip)).unwrap();
            times.push(start.elapsed().as_micros() as u64);
            assert!(realm.inner.visible_without_region.get());
        }
        times.sort_unstable();
        serde_json::json!({
            "steps": times.len(), "total_us": times.iter().sum::<u64>(),
            "p50_us": times[24], "p95_us": times[45], "max_us": times[47],
        })
    };
    let horizontal = measure(1, 0);
    let vertical = measure(0, 1);
    let diagonal = measure(3, 2);
    let shown = child_surface_visibility(&controller).unwrap();
    assert!(shown.controller_visible && shown.hwnd_style_visible);
    let partial = ClipRegion::new(640, 420, vec![ClipRect { x: 0, y: 0, width: 480, height: 420 }]).unwrap();
    realm.layout(visible, Some(&partial)).unwrap();
    assert!(!realm.inner.visible_without_region.get());
    realm.layout(initial, Some(&ClipRegion::new(640, 420, vec![]).unwrap())).unwrap();
    let covered = child_surface_visibility(&controller).unwrap();
    assert!(!covered.controller_visible && !covered.hwnd_style_visible);
    realm.layout(visible, Some(&full(640, 420))).unwrap();
    let restored = child_surface_visibility(&controller).unwrap();
    assert!(restored.controller_visible && restored.hwnd_style_visible);
    serde_json::json!({
        "horizontal": horizontal, "vertical": vertical, "diagonal": diagonal,
        "hidden_parent": true, "covered_then_restored": true,
    })
}

fn released(event_loop: &mut EventLoop<Observation>, browser_exit: &BrowserEnvironmentExitObservation) -> bool {
    let deadline = Instant::now() + Duration::from_secs(8);
    event_loop.run_return(|_, _, flow| {
        *flow = if browser_exit.has_exited() || Instant::now() >= deadline { ControlFlow::Exit }
            else { ControlFlow::WaitUntil(deadline) };
    });
    browser_exit.exited_at_unix_ms().is_some()
}

#[test]
#[ignore = "requires an explicit, isolated fixture and the exact fixed WebView2 runtime"]
fn project_page_native_click_updates_the_local_webui() {
    let fixture = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed test scope"));
    let evidence = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_EVIDENCE").expect("managed evidence scope"));
    let runtime_root = PathBuf::from(std::env::var_os("YICHEN_PROJECT_PAGE_RUNTIME_ROOT").expect("isolated fixed runtime root"));
    let runtime = runtime::BundledRuntime::from_program_root(&runtime_root).expect("selected fixed runtime");
    let selected = PathBuf::from(std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").expect("fixture's fixed WebView2 selector"));
    assert_eq!(selected.canonicalize().unwrap(), runtime.directory().canonicalize().unwrap());
    assert!(std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none());
    let project_profiles = fixture.join("project-page-profiles/managed-v1");
    let profile = project_profiles.join(format!("local-{}", "b".repeat(48)));
    let component_profiles = fixture.join("data/module-staging/component-realms/managed-v1");
    let component_profile = component_profiles.join(format!("local-{}", "a".repeat(48)));
    let legacy = component_profiles.join(format!("local-{}", "c".repeat(48)));
    assert!(fixture.is_absolute() && evidence.is_absolute() && !profile.exists());
    fs::create_dir_all(&legacy).unwrap();
    let old_marker = legacy.join("fixture-cache.bin");
    fs::write(&old_marker, b"retained component cache").unwrap();
    let legacy_reuse_denied = create_profile(&legacy) == Err(RealmError::ProfileUnavailable);
    let assets = ProjectPageAssets::new("index.html", BTreeMap::from([
        ("index.html".to_owned(), Arc::from(&b"<!doctype html><meta charset=utf-8><link rel=stylesheet href=studio.css><button id=count type=button>0</button><script src=studio.js></script>"[..])),
        ("studio.css".to_owned(), Arc::from(&b"button { color: rgb(12, 123, 45); }"[..])),
        ("studio.js".to_owned(), Arc::from(&b"const button = document.querySelector('#count'); button.addEventListener('click', () => button.textContent = String(Number(button.textContent) + 1));"[..])),
    ])).unwrap();
    let mut event_loop = EventLoopBuilder::<Observation>::with_user_event().with_any_thread(true).build();
    let window = WindowBuilder::new().with_visible(false).with_title("Isolated project page smoke test").build(&event_loop).unwrap();
    let observation = event_loop.create_proxy();
    let dom = event_loop.create_proxy();
    let live = Arc::new(AtomicBool::new(true));
    let current = Arc::clone(&live);
    let layout = RealmLayout { x: 0.0, y: 0.0, width: 640.0, height: 420.0, visible: false };
    let clip = ClipRegion::new(640, 420, vec![]).unwrap();
    let component_ipc = event_loop.create_proxy();
    let component_assets = RealmAssets::new(Arc::from(&br#"
        localStorage.setItem('round-desktop-profile', 'component-only');
        window.ipc.postMessage(JSON.stringify({ value: localStorage.getItem('round-desktop-profile'), origin: window.origin }));
    "#[..]), Arc::from(&b""[..]), BTreeMap::new()).unwrap();
    let component = WindowsRealm::create(&window, component_profile, Some(&runtime), component_assets,
        serde_json::json!({}), layout, None, RealmCallbacks::new(|| Ok(true), || Ok(false),
            move |body| { let _ = component_ipc.send_event(Observation::Component(body.to_owned())); }, |_| {}), None,
    ).expect("create original component controller");
    let component_exit = component.observe_browser_exit().unwrap();
    let realm = WindowsRealm::create_project_page(&window, profile, Some(&runtime), assets.clone(),
        layout, &clip, move || Ok(current.load(Ordering::Acquire)),
        move |state| { let _ = observation.send_event(Observation::Preparation(state)); },
    ).expect("create isolated project page controller");
    let browser_exit = realm.observe_browser_exit().unwrap();
    let view = realm.inner.view.as_ref().unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut seen = None;
    let mut component_seen = None;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(deadline);
        match event {
            Event::UserEvent(Observation::Preparation(RealmPreparationState::Ready)) => {
                let dom = dom.clone();
                view.evaluate_script_with_callback(r#"(() => {
                  const button = document.querySelector('#count');
                  const before = button.textContent;
                  button.click(); button.click();
                  let storage = 'available';
                  try { storage = localStorage.getItem('round-desktop-profile') ?? 'empty'; }
                  catch (error) { storage = error.name; }
                  // Wry installs this wrapper even when no native receiver is configured.
                  let pageToHost = 'absent';
                  if (typeof window.ipc?.postMessage === 'function') {
                    try { window.ipc.postMessage('round-desktop-inert-canary'); pageToHost = 'returned'; }
                    catch (_) { pageToHost = 'rejected'; }
                  }
                  return { source: location.href, before, after: button.textContent,
                    color: getComputedStyle(button).color, tauri: typeof window.__TAURI_INTERNALS__,
                    componentBootstrap: typeof window.__YICHEN_COMPONENT_BOOTSTRAP__,
                    ipc: typeof window.ipc, pageToHost, origin: window.origin, storage };
                })()"#, move |body| { let _ = dom.send_event(Observation::Dom(body)); }).unwrap();
            }
            Event::UserEvent(Observation::Preparation(RealmPreparationState::Failed)) => *flow = ControlFlow::Exit,
            Event::UserEvent(Observation::Dom(body)) => seen = Some(body),
            Event::UserEvent(Observation::Component(body)) => component_seen = Some(body),
            _ if Instant::now() >= deadline => *flow = ControlFlow::Exit,
            _ => {}
        }
        if seen.is_some() && component_seen.is_some() { *flow = ControlFlow::Exit; }
    });
    let prepared = realm.preparation_state();
    let resizing = (prepared == RealmPreparationState::Ready).then(|| resize_project(&realm, layout));
    let mut data = seen.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let component_data = component_seen.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let project_reply_denied = realm.post_json(&Value::from("round-desktop-inert-canary")) == Err(RealmError::StaleOwner);
    live.store(false, Ordering::Release);
    let stale_clip = ClipRegion::new(640, 420, vec![yichen_webview_native::ClipRect {
        x: 0, y: 0, width: 640, height: 420
    }]).unwrap();
    let denied = realm.layout(RealmLayout { visible: true, ..layout }, Some(&stale_clip)) == Err(RealmError::StaleOwner);
    let stale = yichen_webview_native::child_surface_visibility(&view.controller()).unwrap();
    assert!(!stale.controller_visible && !stale.hwnd_style_visible);
    realm.retire_display(RealmRetirement::OwnerChanged);
    let retired = realm.preparation_state() == RealmPreparationState::Failed;
    drop(realm);
    let project_released = released(&mut event_loop, &browser_exit);
    drop(browser_exit);
    let original_still_live = component.preparation_state() == RealmPreparationState::Ready && !component_exit.has_exited();
    let retained_unchanged = fs::read(&old_marker).unwrap() == b"retained component cache";

    let preparation = event_loop.create_proxy();
    let reopened = WindowsRealm::create_project_page(&window, project_profiles.join(format!("local-{}", "d".repeat(48))),
        Some(&runtime), assets, layout, &clip, || Ok(true), move |state| {
            let _ = preparation.send_event(Observation::Preparation(state));
        }).expect("reopen a project page with a fresh controller and profile");
    let reopened_exit = reopened.observe_browser_exit().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    event_loop.run_return(|_, _, flow| {
        *flow = if reopened.preparation_state() != RealmPreparationState::Pending || Instant::now() >= deadline {
            ControlFlow::Exit
        } else {
            ControlFlow::WaitUntil(deadline)
        };
    });
    let reopen_ready = reopened.preparation_state() == RealmPreparationState::Ready;
    drop(reopened);
    let reopen_released = released(&mut event_loop, &reopened_exit);
    drop(reopened_exit);
    drop(component);
    let original_released = released(&mut event_loop, &component_exit);
    drop(component_exit);
    drop(window);
    std::fs::create_dir_all(&evidence).unwrap();
    std::fs::write(evidence.join("project-page-native.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope": "Native production realm, exact fixed runtime, synthetic page; no Tauri product window or personal data",
        "engine": runtime.version(), "preparation": format!("{prepared:?}"), "dom": data, "resizing": resizing,
        "controller_guard": "Verified WebMessage and host-object disablement before navigation",
        "project_native_reply_denied_before_revocation": project_reply_denied,
        "stale_layout_denied": denied, "display_retired": retired, "private_browser_exit_observed": project_released,
        "component_control_dom": component_data, "legacy_profile_reuse_denied": legacy_reuse_denied,
        "legacy_cache_unchanged": retained_unchanged, "component_survived_project_exit": original_still_live,
        "project_reopen_ready": reopen_ready, "reopened_browser_exit_observed": reopen_released,
        "component_browser_exit_observed": original_released,
    })).unwrap()).unwrap();
    assert_eq!(prepared, RealmPreparationState::Ready);
    assert!(project_reply_denied && denied && retired && project_released && legacy_reuse_denied && retained_unchanged);
    assert!(original_still_live && reopen_ready && reopen_released && original_released);
    assert_eq!(component_data, Some(serde_json::json!({"value": "component-only", "origin": "http://component.localhost"})));
    // A Wry wrapper and a successful JS return do not establish native delivery.
    let dom = data.as_mut().and_then(Value::as_object_mut).unwrap();
    dom.remove("ipc");
    dom.remove("pageToHost");
    assert_eq!(data, Some(serde_json::json!({"source": "http://component.localhost/p/index.html", "before": "0", "after": "2",
        "color": "rgb(12, 123, 45)", "tauri": "undefined", "componentBootstrap": "undefined",
        "origin": "null", "storage": "SecurityError"})));
}
