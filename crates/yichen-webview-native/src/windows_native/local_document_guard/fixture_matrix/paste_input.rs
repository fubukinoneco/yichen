//! Manual native clipboard contrast; never read or write the system clipboard from the host.

use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::{
    System::DataExchange::GetClipboardSequenceNumber,
    UI::{Input::KeyboardAndMouse::VK_MENU, WindowsAndMessaging::SetWindowTextW},
};

use super::*;

const ORIGIN: &str = "yichen-doc://3d3c3b3a39383736353433323130fffe";
const PAGE: &str = "yichen-doc://3d3c3b3a39383736353433323130fffe/paste.html";
const ASSET: &str = "yichen-doc://3d3c3b3a39383736353433323130fffe/paste.js";
const FILE: &str = "fixture-paste-marker.txt";
const WIDTH: u32 = 600;
const HEIGHT: u32 = 360;
const HTML: &[u8] = br#"<!doctype html><meta charset=utf-8><title>Paste fixture loading</title>
<h1>Native paste fixture</h1><label>Focus here before pressing the requested shortcut<br>
<textarea id=target rows=5 cols=50 autocomplete=off spellcheck=false></textarea></label>
<script src=paste.js defer></script>"#;
const SCRIPT: &str = r#"
const target = document.querySelector('#target');
const empty = () => ({paste:0, before_input:0, input:0, files:0, marker:'none'});
let counts = empty();
window.resetPasteFixture = () => { target.value = ''; counts = empty(); return true; };
window.readPasteFixture = () => ({...counts, source:location.href, time_origin:performance.timeOrigin,
  focused:document.hasFocus() && document.activeElement === target,
  value_empty:target.value === '', value_matches:target.value === MARKER});
target.addEventListener('beforeinput', event => { if (event.isTrusted) counts.before_input++ });
target.addEventListener('input', event => { if (event.isTrusted) counts.input++ });
document.addEventListener('paste', async event => {
  if (!event.isTrusted) { event.preventDefault(); return; }
  const row = counts;
  row.paste++;
  const data = event.clipboardData;
  if (event.target !== target || !data) { event.preventDefault(); row.marker = 'unexpected'; return; }
  row.files += data.files.length;
  if (data.files.length === 0 && data.getData('text/plain') === MARKER) { row.marker = 'text'; return; }
  event.preventDefault();
  row.marker = 'unexpected';
  const file = data.files[0];
  if (data.files.length === 1 && file.name === FILE && file.size === MARKER.length) {
    try { if (await file.text() === MARKER) row.marker = 'file'; } catch {}
  }
}, true);
document.title = 'Paste fixture ready';
"#;

fn response(policy: String, marker: &str)
    -> impl Fn(&str, LocalDocumentResource) -> Option<LocalDocumentResponse> + 'static {
    let script = format!("const FILE={FILE:?}, MARKER={marker:?};\n{SCRIPT}");
    move |url, kind| {
        let (mime, bytes, rules) = match (url, kind) {
            (PAGE, LocalDocumentResource::Document) => ("text/html; charset=utf-8", HTML, policy.as_str()),
            (ASSET, LocalDocumentResource::Script) => ("text/javascript; charset=utf-8", script.as_bytes(), LOCAL_DOCUMENT_NO_CONNECTIONS),
            _ => return None,
        };
        let headers = format!("Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
            X-Content-Type-Options: nosniff\r\n{rules}", bytes.len());
        Some(LocalDocumentResponse { headers: headers.into(), bytes: bytes.into() })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Chord { CtrlV, ShiftInsert }

impl Chord {
    fn label(self) -> &'static str {
        match self { Self::CtrlV => "Ctrl+V", Self::ShiftInsert => "Shift+Insert" }
    }
}

#[derive(Clone, Copy)]
enum Sample { Text, File }

impl Sample {
    fn label(self) -> &'static str {
        match self { Self::Text => "text", Self::File => "file" }
    }
}

#[derive(Clone, Copy, Default)]
struct Attempts {
    chord: Option<Chord>,
    count: u32,
    sequence: u32,
}

fn observe_keys(controller: &ICoreWebView2Controller, parent: HWND) -> Result<Rc<Cell<Attempts>>, &'static str> {
    let attempts = Rc::new(Cell::new(Attempts::default()));
    let sink = Rc::clone(&attempts);
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0;
        let (ctrl, shift, alt) = unsafe {
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut key)?;
            (GetKeyState(i32::from(VK_CONTROL.0)) < 0, GetKeyState(i32::from(VK_SHIFT.0)) < 0,
                GetKeyState(i32::from(VK_MENU.0)) < 0)
        };
        if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || alt || unsafe { GetForegroundWindow() } != parent {
            return Ok(());
        }
        let chord = match (key, ctrl, shift) {
            (0x56, true, false) => Chord::CtrlV,
            (key, false, true) if key == u32::from(VK_INSERT.0) => Chord::ShiftInsert,
            _ => return Ok(()),
        };
        let last = sink.get();
        sink.set(Attempts { chord: Some(chord), count: last.count.saturating_add(1),
            sequence: unsafe { GetClipboardSequenceNumber() } });
        Ok(())
    }));
    // Observe only; never change Handled or substitute script-dispatched input.
    let mut token = 0;
    unsafe { controller.add_AcceleratorKeyPressed(&handler, &mut token) }.map_err(|_| FAILED)?;
    Ok(attempts)
}

fn document_sample(controller: &ICoreWebView2Controller) -> Value {
    evaluate(controller, "window.readPasteFixture()", Duration::from_secs(1)).unwrap_or(Value::Null)
}

fn empty(row: &Value) -> bool {
    row["source"] == PAGE && row["time_origin"].as_f64().is_some_and(|time| time > 0.)
        && row["paste"] == 0 && row["before_input"] == 0 && row["input"] == 0 && row["files"] == 0
        && row["marker"] == "none" && row["value_empty"] == true && row["value_matches"] == false
}

fn stage_passed(row: &Value, sample: Sample, guarded: bool) -> bool {
    let before = &row["before"];
    let after = &row["after"];
    let qualified_attempt = row["native_attempts"] == 1 && row["expected_chord_seen"] == true
        && row["clipboard_generation_matched"] == true;
    if !qualified_attempt || !empty(before) || before["time_origin"] != after["time_origin"]
        || after["source"] != PAGE || after["focused"] != true {
        return false;
    }
    if guarded { return empty(after); }
    after["paste"] == 1 && after["marker"] == sample.label() && match sample {
        Sample::Text => after["files"] == 0 && after["before_input"] == 1 && after["input"] == 1
            && after["value_empty"] == false && after["value_matches"] == true,
        Sample::File => after["files"] == 1 && after["before_input"] == 0 && after["input"] == 0
            && after["value_empty"] == true && after["value_matches"] == false,
    }
}

struct Stage<'a> {
    parent: HWND,
    controller: &'a ICoreWebView2Controller,
    attempts: &'a Cell<Attempts>,
    guarded: bool,
}

impl Stage<'_> {
    fn measure(&self, sample: Sample, chord: Chord, generation: &mut Option<u32>,
        previous: u32, marker: &str, file: &Path) -> Result<Value, &'static str> {
        if evaluate(self.controller, "window.resetPasteFixture()", Duration::from_secs(1)) != Some(Value::Bool(true)) {
            return Err("paste document reset failed");
        }
        let before = document_sample(self.controller);
        if !empty(&before) { return Err("paste document baseline not empty"); }
        self.attempts.set(Attempts::default());
        let role = if self.guarded { "guarded" } else { "ordinary" };
        let title = format!("Yichen paste fixture: {role} {} {}", sample.label(), chord.label());
        unsafe { SetWindowTextW(self.parent, &HSTRING::from(&title)) }.map_err(|_| FAILED)?;
        if generation.is_none() {
            match sample {
                Sample::Text => eprintln!("Copy exactly this synthetic text in the isolated environment: {marker}"),
                Sample::File => eprintln!("Copy only this file via isolated Explorer: {}", file.display()),
            }
        } else { eprintln!("Do not copy anything again until the next source is requested."); }
        eprintln!("{title}; click the text box, then press the shortcut once.");
        let seen = pump_until(Duration::from_secs(90), || self.attempts.get().count > 0);
        if seen { pump_until(Duration::from_millis(900), || false); }
        let after = document_sample(self.controller);
        let attempt = self.attempts.get();
        let same_generation = attempt.sequence != 0 && attempt.sequence != previous
            && unsafe { GetClipboardSequenceNumber() } == attempt.sequence
            && generation.is_none_or(|number| number == attempt.sequence);
        if same_generation { *generation = Some(attempt.sequence); }
        let mut row = json!({"role":role,"sample":sample.label(),"shortcut":chord.label(),
            "native_attempts":attempt.count,"expected_chord_seen":attempt.chord == Some(chord),
            "clipboard_generation_matched":same_generation,"before":before,"after":after});
        row["passed"] = stage_passed(&row, sample, self.guarded).into();
        Ok(row)
    }
}

pub fn measure_paste(parent: &impl HasWindowHandle, root: &Path, bundle: &runtime::BundledRuntime,
    version: &str) -> Result<Value, &'static str> {
    let hwnd = super::super::super::validated_top_level_window(parent).map_err(|_| FAILED)?;
    let _apartment = Apartment::enter().map_err(|_| FAILED)?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| FAILED)?.as_nanos();
    let marker = format!("yichen-synthetic-paste-{}-{timestamp}", std::process::id());
    let file = root.join(FILE);
    std::fs::OpenOptions::new().create_new(true).write(true).open(&file)
        .and_then(|mut file| file.write_all(marker.as_bytes())).map_err(|_| FAILED)?;
    let ordinary_root = root.join("ordinary-paste");
    let guarded_root = root.join("guarded-paste");
    for path in [&ordinary_root, &guarded_root] {
        std::fs::create_dir(path).map_err(|_| "paste fixture requires new profile roots")?;
    }
    let env = environment(&ordinary_root, Some(bundle.directory())).map_err(|_| FAILED)?;
    let container = ChildWindow::create(hwnd).map_err(|_| FAILED)?;
    let ordinary = normal_profile_controller(&env, container.0).map_err(|_| FAILED)?;
    runtime::check_controller_version(&ordinary.0, version)?;
    bundle.check_controller(&ordinary.0)?;
    let ordinary_profile = read_browser_profile(&ordinary.0, &env).map_err(|_| FAILED)?;
    let ordinary_canonical = ordinary_root.canonicalize().map_err(|_| FAILED)?;
    if ordinary_profile.in_private
        || ordinary_profile.user_data_folder.canonicalize().ok().as_ref() != Some(&ordinary_canonical)
        || !ordinary_profile.profile_directory.canonicalize().is_ok_and(|p| p.starts_with(&ordinary_canonical)) {
        return Err("ordinary paste fixture escaped its own profile");
    }
    let ordinary_core = unsafe { ordinary.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let ordinary_exit = observe_browser_environment_exit(&ordinary.0, &env).map_err(|_| FAILED)?;
    let control_policy = format!("Connection-Allowlist: (\"{ASSET}\"); redirects=block; webrtc=block\r\n\
        Content-Security-Policy: default-src 'none'; script-src {ASSET}\r\n");
    install_control_broker(&ordinary_core, &env, response(control_policy, &marker), false).map_err(|_| FAILED)?;
    unsafe { ordinary_core.Navigate(&HSTRING::from(PAGE)) }.map_err(|_| FAILED)?;
    container.layout(12, 24, WIDTH, HEIGHT, &ordinary.0).map_err(|_| FAILED)?;

    let policy = local_document_author_policy(ORIGIN, &[("paste.js", LocalDocumentResource::Script)], &[], &[])?;
    let (guarded, guarded_exit) = LocalDocumentView::create_inner(parent, &guarded_root, Some(bundle), version,
        ORIGIN, PAGE, || true, response(policy, &marker), |_| (), false)?;
    let guarded_core = unsafe { guarded.controller.0.CoreWebView2() }.map_err(|_| FAILED)?;
    let guarded_env = unsafe { guarded_core.cast::<ICoreWebView2_2>().and_then(|core| core.Environment()) }
        .map_err(|_| FAILED)?;
    let guarded_profile = read_browser_profile(&guarded.controller.0, &guarded_env).map_err(|_| FAILED)?;
    let same_engine = runtime::controller_image_path(&guarded.controller.0)? == runtime::controller_image_path(&ordinary.0)?;
    let distinct_profiles = guarded_profile.in_private && ordinary_profile.browser_process_id != guarded_profile.browser_process_id
        && guarded_profile.user_data_folder.canonicalize().ok() == Some(guarded_root.canonicalize().map_err(|_| FAILED)?);
    let ordinary_attempts = observe_keys(&ordinary.0, hwnd)?;
    let guarded_attempts = observe_keys(&guarded.controller.0, hwnd)?;
    guarded.start_probe(ORIGIN)?;
    let ready = pump_until(Duration::from_secs(6), || guarded.ready()
        && profile_has_title(&guarded_core, "Paste fixture ready") && profile_has_title(&ordinary_core, "Paste fixture ready"));
    let clip = ClipRegion::new(WIDTH, HEIGHT, vec![crate::ClipRect {x:0,y:0,width:WIDTH,height:HEIGHT}])
        .map_err(|_| FAILED)?;
    let mut rows = Vec::new();
    let mut scenario_error = None;
    if ready && same_engine && distinct_profiles {
        'samples: for sample in [Sample::Text, Sample::File] {
            let previous = unsafe { GetClipboardSequenceNumber() };
            let mut generation = None;
            if previous == 0 { scenario_error = Some("clipboard sequence unavailable"); break; }
            for is_guarded in [false, true] {
                let visible = if is_guarded {
                    container.set_visible(&ordinary.0, false).map_err(|_| FAILED)?;
                    guarded.layout(12, 24, WIDTH, HEIGHT, &clip, true)?
                } else {
                    guarded.hide()?;
                    container.set_visible(&ordinary.0, true).map_err(|_| FAILED)?;
                    unsafe { IsWindowVisible(container.0).as_bool() }
                };
                if !visible || !unsafe { IsWindowVisible(hwnd).as_bool() } {
                    scenario_error = Some("paste view not visible"); break 'samples;
                }
                let stage = if is_guarded {
                    Stage { parent:hwnd, controller:&guarded.controller.0, attempts:&guarded_attempts, guarded:true }
                } else { Stage { parent:hwnd, controller:&ordinary.0, attempts:&ordinary_attempts, guarded:false } };
                for chord in [Chord::CtrlV, Chord::ShiftInsert] {
                    match stage.measure(sample, chord, &mut generation, previous, &marker, &file) {
                        Ok(row) => {
                            let passed = row["passed"] == true;
                            rows.push(row);
                            if !passed { break 'samples; }
                        }
                        Err(error) => { scenario_error = Some(error); break 'samples; }
                    }
                }
            }
        }
    }
    let guard_live = guarded.ready() && guarded.navigation.failure.get().is_none();
    let closed = (ordinary.close().is_ok(), guarded.close().is_ok());
    drop((ordinary_core, guarded_core, ordinary, guarded, container, env, guarded_env));
    let exited = pump_until(Duration::from_secs(5), || ordinary_exit.has_exited() && guarded_exit.has_exited());
    let matrix_passed = rows.len() == 8 && rows.iter().all(|row| row["passed"] == true);
    Ok(json!({"kind":"native_clipboard_paste","version":version,"ready":ready,"same_exact_engine":same_engine,
        "distinct_profiles":distinct_profiles,"guard_live_after_matrix":guard_live,"scenario_error":scenario_error,
        "ordinary_closed":closed.0,"guarded_closed":closed.1,"ordinary_process_exited":ordinary_exit.has_exited(),
        "guarded_process_exited":guarded_exit.has_exited(),"attempts":rows,
        "subset_passed":matrix_passed && guard_live && closed.0 && closed.1 && exited,
        "qualification":"not_established_by_this_subset"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Value {
        let ready = json!({"source":PAGE,"time_origin":2.,"focused":true,"paste":0,"before_input":0,"input":0,
            "files":0,"marker":"none","value_empty":true,"value_matches":false});
        json!({"native_attempts":1,"expected_chord_seen":true,"clipboard_generation_matched":true,
            "before":ready,"after":ready})
    }

    #[test]
    fn denial_requires_exact_attempt_focus_live_document_and_no_effect() {
        assert!(stage_passed(&row(), Sample::Text, true));
        for key in ["/native_attempts", "/expected_chord_seen", "/clipboard_generation_matched", "/after/time_origin",
            "/after/focused", "/after/paste", "/after/input", "/after/files", "/after/value_empty"] {
            let mut changed = row();
            *changed.pointer_mut(key).expect("fixture field") = Value::Null;
            assert!(!stage_passed(&changed, Sample::Text, true), "missing {key} is not evidence");
        }
        let mut changed = row();
        changed["after"]["paste"] = 1.into();
        assert!(!stage_passed(&changed, Sample::File, true));
    }

    #[test]
    fn ordinary_controls_require_distinct_exact_marker_effects() {
        let mut text = row();
        for key in ["paste", "before_input", "input"] { text["after"][key] = 1.into(); }
        text["after"]["marker"] = "text".into();
        text["after"]["value_empty"] = false.into();
        text["after"]["value_matches"] = true.into();
        assert!(stage_passed(&text, Sample::Text, false));
        assert!(!stage_passed(&text, Sample::File, false));
        let mut file = row();
        file["after"]["paste"] = 1.into();
        file["after"]["files"] = 1.into();
        file["after"]["marker"] = "file".into();
        assert!(stage_passed(&file, Sample::File, false));
        assert!(!stage_passed(&file, Sample::Text, false));
        file["after"]["marker"] = "unexpected".into();
        assert!(!stage_passed(&file, Sample::File, false));
    }
}
