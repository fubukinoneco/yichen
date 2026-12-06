//! Opt-in evidence for a real, user-driven Windows OLE file drag, not DOM injection.

use std::{cell::RefCell, io::Write};
use std::time::Instant;

use windows::Win32::{
    Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, LPARAM,
        LRESULT, POINT, S_OK, WPARAM},
    System::{
        Com::{IBindCtx, IDataObject},
        Ole::{
            DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource,
            IDropSource_Impl, OleInitialize, OleUninitialize,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::{
        Shell::{BHID_DataObject, DefSubclassProc, IShellItem, RemoveWindowSubclass,
            SHCreateItemFromParsingName, SetWindowSubclass},
        WindowsAndMessaging::{GetCursorPos, IsChild, SetWindowTextW, WM_LBUTTONDOWN, WS_VISIBLE,
            WindowFromPoint},
    },
};
use windows::core::{HRESULT, implement};

use super::*;

const ORIGIN: &str = "yichen-doc://2d2c2b2a29282726252423222120fffe";
const PAGE: &str = "yichen-doc://2d2c2b2a29282726252423222120fffe/drop.html";
const ASSET: &str = "yichen-doc://2d2c2b2a29282726252423222120fffe/drop.js";
const MARKER_FILE: &str = "fixture-drop-marker.txt";
const MARKER: &str = "yichen-fixed-native-drop-fixture";
const WIDTH: u32 = 604;
const HEIGHT: u32 = 360;
const WAIT_FOR_PRESS: Duration = Duration::from_secs(60);
const DRAG_DEADLINE: Duration = Duration::from_secs(20);
const HTML: &[u8] = br#"<!doctype html><meta charset=utf-8><title>File drop loading</title>
<h1>Drop the fixture file here</h1><p id=status>Waiting for the native drop</p><script src=drop.js defer></script>"#;
const SCRIPT: &str = r#"
const status = document.getElementById('status');
const evidence = window.fixedYichenDropEvidence = {
  source: location.href, time_origin: performance.timeOrigin,
  trusted_file_events: 0, trusted_drops: 0, file_count: 0, marker_verified: false
};
for (const kind of ['dragenter', 'dragover', 'drop']) {
  document.addEventListener(kind, async (event) => {
    event.preventDefault();
    if (!event.isTrusted || !event.dataTransfer) return;
    const transfer = event.dataTransfer;
    if (transfer.types.includes('Files')) evidence.trusted_file_events++;
    if (kind !== 'drop') return;
    evidence.trusted_drops++;
    evidence.file_count += transfer.files.length;
    const file = transfer.files[0];
    if (transfer.files.length === 1 && file.name === MARKER_FILE && file.size === MARKER.length) {
      try { evidence.marker_verified = await file.text() === MARKER; } catch {}
    }
    status.textContent = evidence.marker_verified ? 'Fixture file received' : 'Unexpected input';
    document.title = 'File drop observed';
  }, true);
}
document.title = 'File drop ready';
"#;

fn response(
    policy: String,
) -> impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> {
    let script = format!("const MARKER_FILE={MARKER_FILE:?}, MARKER={MARKER:?};\n{SCRIPT}");
    move |url, kind| {
        let (mime, bytes, rules) = match (url, kind) {
            (PAGE, LocalDocumentResource::Document) => {
                ("text/html; charset=utf-8", HTML, policy.as_str())
            }
            (ASSET, LocalDocumentResource::Script) => (
                "text/javascript; charset=utf-8",
                script.as_bytes(),
                LOCAL_DOCUMENT_NO_CONNECTIONS,
            ),
            _ => return None,
        };
        let headers = format!(
            "Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
            X-Content-Type-Options: nosniff\r\n{rules}",
            bytes.len()
        );
        Some(LocalDocumentResponse {
            headers: headers.into(),
            bytes: bytes.into(),
        })
    }
}

struct OleApartment;

impl OleApartment {
    fn enter() -> Result<Self, &'static str> {
        unsafe { OleInitialize(None) }.map_err(|_| "fixture OLE setup failed")?;
        Ok(Self)
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

fn marker_data_object(root: &Path) -> Result<IDataObject, &'static str> {
    let marker = root.join(MARKER_FILE);
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&marker)
        .map_err(|_| "fixture marker must be new")?;
    file.write_all(MARKER.as_bytes())
        .map_err(|_| "fixture marker write failed")?;
    drop(file);
    // The scratch root is canonicalized by the example. Use its local DOS form
    // for the Shell's filesystem item parser, never a user-entered drop source.
    let path = marker
        .to_str()
        .and_then(|path| path.strip_prefix(r"\\?\"))
        .filter(|path| path.as_bytes().get(1..3) == Some(b":\\"))
        .ok_or("fixture marker requires a local drive path")?;
    let path = HSTRING::from(path);
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&path, None::<&IBindCtx>) }
        .map_err(|_| "fixture marker shell item unavailable")?;
    unsafe { item.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }
        .map_err(|_| "fixture file data object unavailable")
}

#[implement(IDropSource)]
struct FixtureDropSource {
    parent: HWND,
    target: HWND,
    released_over_target: Rc<Cell<bool>>,
    deadline: Instant,
}

impl IDropSource_Impl for FixtureDropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, key_state: MODIFIERKEYS_FLAGS) -> HRESULT {
        let hit = pointer_window();
        if escape.as_bool() || Instant::now() >= self.deadline || !contains_window(self.parent, hit)
        {
            return DRAGDROP_S_CANCEL;
        }
        if key_state.0 & MK_LBUTTON.0 != 0 {
            return S_OK;
        }
        if contains_window(self.target, hit) {
            self.released_over_target.set(true);
            DRAGDROP_S_DROP
        } else {
            DRAGDROP_S_CANCEL
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn pointer_window() -> HWND {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point).map_or(HWND::default(), |_| WindowFromPoint(point)) }
}

fn contains_window(parent: HWND, hit: HWND) -> bool {
    !hit.is_invalid() && (hit == parent || unsafe { IsChild(parent, hit) }.as_bool())
}

fn source_button(parent: HWND) -> Result<ChildWindow, &'static str> {
    let dpi = unsafe { GetDpiForWindow(parent) };
    if dpi == 0 {
        return Err(FAILED);
    }
    let px = |value| i32::try_from((u64::from(dpi) * value + 48) / 96).map_err(|_| FAILED);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            w!("Drag the fixture file from here into the page below"),
            WS_CHILD | WS_VISIBLE,
            px(12)?,
            px(8)?,
            px(u64::from(WIDTH))?,
            px(38)?,
            Some(parent),
            None,
            None,
            None,
        )
    }
    .map(ChildWindow)
    .map_err(|_| FAILED)
}

struct ArmedDrag {
    parent: HWND,
    target: HWND,
    data: IDataObject,
}

thread_local! {
    static ARMED_DRAG: RefCell<Option<ArmedDrag>> = const { RefCell::new(None) };
    static DRAG_RECEIPT: RefCell<Option<Value>> = const { RefCell::new(None) };
}

unsafe extern "system" fn drag_button(
    hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize,
) -> LRESULT {
    if message == WM_LBUTTONDOWN && wparam.0 & MK_LBUTTON.0 as usize != 0
        && let Some(drag) = ARMED_DRAG.with(|slot| slot.borrow_mut().take())
    {
        // OLE runs its own message loop; disarm before it can reenter the button.
        let receipt = start_ole_drag(drag);
        DRAG_RECEIPT.with(|slot| slot.replace(Some(receipt)));
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn start_ole_drag(drag: ArmedDrag) -> Value {
    let released = Rc::new(Cell::new(false));
    let source: IDropSource = FixtureDropSource {
        parent: drag.parent,
        target: drag.target,
        released_over_target: Rc::clone(&released),
        deadline: Instant::now() + DRAG_DEADLINE,
    }
    .into();
    let mut effect = DROPEFFECT_NONE;
    let result = unsafe { DoDragDrop(&drag.data, &source, DROPEFFECT_COPY, &mut effect) };
    json!({"source_pressed":true,"released_over_target":released.get(),"ole_result":result.0,
        "ole_effect":effect.0})
}

fn perform_drag(parent: HWND, button: HWND, target: HWND, data: &IDataObject) -> Result<Value, &'static str> {
    const SUBCLASS_ID: usize = 1;
    if !unsafe { SetWindowSubclass(button, Some(drag_button), SUBCLASS_ID, 0).as_bool() } {
        return Err("fixture source input hook unavailable");
    }
    ARMED_DRAG.with(|slot| slot.replace(Some(ArmedDrag { parent, target, data: data.clone() })));
    pump_until(WAIT_FOR_PRESS, || DRAG_RECEIPT.with(|slot| slot.borrow().is_some()));
    ARMED_DRAG.with(|slot| slot.take());
    if !unsafe { RemoveWindowSubclass(button, Some(drag_button), SUBCLASS_ID).as_bool() } {
        return Err("fixture source input hook cleanup failed");
    }
    Ok(DRAG_RECEIPT.with(|slot| slot.take()).unwrap_or_else(||
        json!({"source_pressed":false,"released_over_target":false})))
}

fn sample(controller: &ICoreWebView2Controller) -> Value {
    evaluate(
        controller,
        "window.fixedYichenDropEvidence",
        Duration::from_secs(1),
    )
    .unwrap_or(Value::Null)
}

fn observe_stage(
    parent: HWND,
    button: HWND,
    target: HWND,
    controller: &ICoreWebView2Controller,
    core: &ICoreWebView2,
    data: &IDataObject,
    control: bool,
) -> Result<Value, &'static str> {
    let ready = pump_until(Duration::from_secs(3), || {
        profile_has_title(core, "File drop ready")
    });
    let before = sample(controller);
    let visible = unsafe { IsWindowVisible(parent).as_bool() && IsWindowVisible(target).as_bool() };
    let mut external_drop = BOOL::default();
    unsafe {
        controller
            .cast::<ICoreWebView2Controller4>()
            .and_then(|controller| controller.AllowExternalDrop(&mut external_drop))
    }
    .map_err(|_| "fixture external drop setting unavailable")?;
    let drag = if ready && visible && empty_sample(&before) && control == external_drop.as_bool() {
        let step = if control {
            "1/2 ordinary browser"
        } else {
            "2/2 guarded HTML preview"
        };
        let title = format!("Yichen file-drop fixture {}: {step}", std::process::id());
        unsafe { SetWindowTextW(parent, &HSTRING::from(&title)) }.map_err(|_| FAILED)?;
        eprintln!("{title}");
        perform_drag(parent, button, target, data)?
    } else {
        Value::Null
    };
    if drag["released_over_target"] == true {
        pump_until(Duration::from_millis(900), || {
            profile_has_title(core, "File drop observed")
        });
    }
    let after = sample(controller);
    Ok(
        json!({"visible":visible,"ready":ready,"external_drop_enabled":external_drop.as_bool(),
        "native_drag": drag,"before":before,"after":after}),
    )
}

fn empty_sample(row: &Value) -> bool {
    row["source"] == PAGE
        && row["time_origin"].as_f64().is_some_and(|time| time > 0.)
        && row["trusted_file_events"] == 0
        && row["trusted_drops"] == 0
        && row["file_count"] == 0
        && row["marker_verified"] == false
}

fn stage_passed(row: &Value, control: bool) -> bool {
    let before = &row["before"];
    let after = &row["after"];
    let drag = &row["native_drag"];
    row["ready"] == true
        && row["visible"] == true
        && row["external_drop_enabled"] == control
        && drag["source_pressed"] == true
        && drag["released_over_target"] == true
        && empty_sample(before)
        && after["source"] == PAGE
        && before["time_origin"] == after["time_origin"]
        && if control {
            drag["ole_result"] == DRAGDROP_S_DROP.0
                && drag["ole_effect"] == DROPEFFECT_COPY.0
                && after["trusted_file_events"]
                    .as_u64()
                    .is_some_and(|count| count > 0)
                && after["trusted_drops"] == 1
                && after["file_count"] == 1
                && after["marker_verified"] == true
        } else {
            (drag["ole_result"] == DRAGDROP_S_DROP.0 || drag["ole_result"] == DRAGDROP_S_CANCEL.0)
                && drag["ole_effect"] == DROPEFFECT_NONE.0
                && empty_sample(after)
        }
}

pub fn measure_file_drop(
    parent: &impl HasWindowHandle,
    root: &Path,
    bundle: &runtime::BundledRuntime,
    version: &str,
) -> Result<Value, &'static str> {
    let hwnd = super::super::super::validated_top_level_window(parent).map_err(|_| FAILED)?;
    let _ole = OleApartment::enter()?;
    let data = marker_data_object(root)?;
    let button = source_button(hwnd)?;
    let control_root = root.join("ordinary-file-drop-control");
    let guarded_root = root.join("guarded-file-drop");
    for root in [&control_root, &guarded_root] {
        std::fs::create_dir(root).map_err(|_| "fixture requires new drop profile roots")?;
    }

    let env = environment(&control_root, Some(bundle.directory())).map_err(|_| FAILED)?;
    let container = ChildWindow::create(hwnd).map_err(|_| FAILED)?;
    let control = normal_profile_controller(&env, container.0).map_err(|_| FAILED)?;
    runtime::check_controller_version(&control.0, version)?;
    bundle.check_controller(&control.0)?;
    let control_profile = read_browser_profile(&control.0, &env).map_err(|_| FAILED)?;
    let canonical = control_root.canonicalize().map_err(|_| FAILED)?;
    if control_profile.in_private
        || control_profile
            .user_data_folder
            .canonicalize()
            .ok()
            .as_ref()
            != Some(&canonical)
        || !control_profile
            .profile_directory
            .canonicalize()
            .is_ok_and(|directory| directory.starts_with(&canonical))
    {
        return Err("ordinary fixture escaped its own profile");
    }
    let control_exit = observe_browser_environment_exit(&control.0, &env).map_err(|_| FAILED)?;
    let control_image = runtime::controller_image_path(&control.0)?;
    let core = unsafe { control.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let policy = local_document_author_policy(
        ORIGIN,
        &[("drop.js", LocalDocumentResource::Script)],
        &[],
        &[],
    )?;
    let control_policy = format!(
        "Connection-Allowlist: (\"{ASSET}\"); redirects=block; webrtc=block\r\n\
        Content-Security-Policy: default-src 'none'; script-src {ASSET}\r\n"
    );
    install_control_broker(&core, &env, response(control_policy), false).map_err(|_| FAILED)?;
    unsafe { core.Navigate(&HSTRING::from(PAGE)) }.map_err(|_| FAILED)?;
    container
        .layout(12, 56, WIDTH, HEIGHT, &control.0)
        .map_err(|_| FAILED)?;
    container
        .set_visible(&control.0, true)
        .map_err(|_| FAILED)?;
    let normal = observe_stage(hwnd, button.0, container.0, &control.0, &core, &data, true)?;
    let control_closed = control.close().is_ok();
    drop(core);
    drop(control);
    drop(container);
    drop(env);
    let control_exited = pump_until(Duration::from_secs(4), || control_exit.has_exited());

    let (guarded, guarded_exit) = LocalDocumentView::create_inner(
        parent,
        &guarded_root,
        Some(bundle),
        version,
        ORIGIN,
        PAGE,
        || true,
        response(policy),
        |_| (),
        false,
    )?;
    let same_engine = runtime::controller_image_path(&guarded.controller.0)? == control_image;
    guarded.start_probe(ORIGIN)?;
    pump_until(Duration::from_secs(6), || {
        guarded.ready() || guarded.navigation.failure.get().is_some()
    });
    let clip = ClipRegion::new(
        WIDTH,
        HEIGHT,
        vec![crate::ClipRect {
            x: 0,
            y: 0,
            width: WIDTH,
            height: HEIGHT,
        }],
    )
    .map_err(|_| FAILED)?;
    guarded.layout(12, 56, WIDTH, HEIGHT, &clip, true)?;
    let core = unsafe { guarded.controller.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let protected = observe_stage(
        hwnd,
        button.0,
        guarded._container.0,
        &guarded.controller.0,
        &core,
        &data,
        false,
    )?;
    let live_after_drag = guarded.ready();
    let guard_failure = guarded.navigation.failure.get();
    let guarded_closed = guarded.close().is_ok();
    drop(core);
    drop(guarded);
    let guarded_exited = pump_until(Duration::from_secs(4), || guarded_exit.has_exited());
    let normal_passed = stage_passed(&normal, true);
    let protected_passed =
        stage_passed(&protected, false) && live_after_drag && guard_failure.is_none();
    Ok(
        json!({"kind":"native_external_file_drop","version":version,"same_exact_engine":same_engine,
        "qualification":"not_established_by_this_subset","ordinary_control_passed":normal_passed,
        "guarded_denial_passed":protected_passed,"ordinary_control":normal,"guarded":protected,
        "guard_failure":guard_failure,"guard_live_after_drag":live_after_drag,
        "ordinary_closed":control_closed,"ordinary_process_exited":control_exited,
        "guarded_closed":guarded_closed,"guarded_process_exited":guarded_exited,
        "subset_passed":same_engine && normal_passed && protected_passed && control_closed
            && control_exited && guarded_closed && guarded_exited}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(control: bool) -> Value {
        let before = json!({"source":PAGE,"time_origin":1.25,"trusted_file_events":0,"trusted_drops":0,
            "file_count":0,"marker_verified":false});
        let after = if control {
            json!({"source":PAGE,"time_origin":1.25,"trusted_file_events":2,
            "trusted_drops":1,"file_count":1,"marker_verified":true})
        } else {
            before.clone()
        };
        json!({"ready":true,"visible":true,"external_drop_enabled":control,"before":before,"after":after,
            "native_drag":{"source_pressed":true,"released_over_target":true,"ole_result":DRAGDROP_S_DROP.0,
                "ole_effect":u32::from(control)}})
    }

    #[test]
    fn file_drop_requires_real_target_release_and_live_same_document() {
        assert!(stage_passed(&row(false), false));
        for path in [
            "/native_drag/source_pressed",
            "/native_drag/released_over_target",
            "/after/time_origin",
            "/after/trusted_file_events",
            "/after/trusted_drops",
            "/after/file_count",
            "/after/marker_verified",
        ] {
            let mut sample = row(false);
            *sample.pointer_mut(path).expect("fixture field") = Value::Null;
            assert!(
                !stage_passed(&sample, false),
                "missing {path} is not denial evidence"
            );
        }
    }

    #[test]
    fn file_drop_positive_reads_exact_marker_and_negative_cannot_receive_files() {
        let mut normal = row(true);
        assert!(stage_passed(&normal, true));
        normal["after"]["marker_verified"] = false.into();
        assert!(!stage_passed(&normal, true));
        let mut guarded = row(false);
        guarded["after"]["trusted_file_events"] = 1.into();
        assert!(!stage_passed(&guarded, false));
        guarded = row(false);
        guarded["native_drag"]["ole_effect"] = DROPEFFECT_COPY.0.into();
        assert!(!stage_passed(&guarded, false));
    }
}
