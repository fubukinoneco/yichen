#[cfg(windows)]
mod sink;

#[cfg(windows)]
mod probe {
    use std::env;
    use std::fs::{File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Write};
    use std::mem::size_of;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{ClientToScreen, GetObjectW, HGDIOBJ, LOGBRUSH},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT},
            WindowsAndMessaging::{
                FindWindowExW, GCLP_HBRBACKGROUND, GWL_EXSTYLE, GetClassLongPtrW, GetClientRect,
                GetForegroundWindow, GetPhysicalCursorPos, GetWindowLongPtrW, GetWindowRect,
                GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WS_EX_NOACTIVATE,
                WS_EX_TRANSPARENT,
            },
        },
    };
    use windows::core::{PCWSTR, w};
    use yichen_webview_native::computer_use::{
        PhysicalScreenPoint, PhysicalScreenRect, VisibleCaptureRegion, VisibleControlGuard,
        VisibleDeliveredFrame, VisibleDispatchReceipt, VisibleEntryError, VisibleInput,
        VisibleInputError, VisibleInputFrame, VisibleMouseButton, VisiblePointerCoordinates,
        VisibleStopReason, VisibleWindowTarget, interactive_fixture_desktop_available,
    };

    use crate::sink;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;
    const OVERLAY: PCWSTR = w!("YiChenNativeVisibleControlFrameV1");
    const READY_TIMEOUT: Duration = Duration::from_secs(20);
    const MANUAL_ESCAPE_WINDOW: Duration = Duration::from_secs(120);

    pub fn run() -> TestResult<()> {
        if env::args().len() == 2 && env::args().nth(1).as_deref() == Some("--fixture-sink") {
            return sink::run();
        }
        let mode = env::args().nth(1);
        if env::args().len() != 2
            || !matches!(
                mode.as_deref(),
                Some(
                    "--approved-synthetic-windows"
                        | "--approved-manual-escape"
                        | "--approved-hotkey-only"
                        | "--approved-letter-hotkey"
                        | "--approved-letter-hotkey-no-ime"
                        | "--approved-input-fences"
                        | "--approved-hotkey-and-fences"
                )
            )
        {
            return Err("Expected one explicit synthetic-window approval mode".into());
        }
        if !interactive_fixture_desktop_available() {
            return Err("Production guard rejects this input desktop; no window opened".into());
        }
        // SAFETY: select physical coordinates on this disposable process's main thread.
        if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .0
            .is_null()
        {
            return Err("No per-monitor physical coordinates; no window opened".into());
        }
        let scratch =
            PathBuf::from(env::var_os("YICHEN_ARTIFACT_OUTPUT").ok_or("No managed scratch")?)
                .canonicalize()?;
        let evidence =
            PathBuf::from(env::var_os("YICHEN_ARTIFACT_EVIDENCE").ok_or("No managed evidence")?)
                .canonicalize()?;
        let managed = env::current_dir()?
            .join(".tmp/managed-runs")
            .canonicalize()?;
        if !scratch.starts_with(&managed)
            || !evidence.starts_with(&managed)
            || scratch.parent() != evidence.parent()
            || scratch.file_name().and_then(|name| name.to_str()) != Some("scratch")
            || evidence.file_name().and_then(|name| name.to_str()) != Some("evidence")
        {
            return Err("Not a single managed run's scratch/evidence pair".into());
        }
        let mut report = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(evidence.join("computer-use-visible-probe.json"))?;
        let mut tests = json!({ "mode": mode, "personal_desktop_capture": false });
        let target_exe = scratch.join("yichen-cu-disposable-sink.exe");
        let mut duplicate = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target_exe)?;
        io::copy(&mut File::open(env::current_exe()?)?, &mut duplicate)?;
        drop(duplicate);
        let outcome = (|| {
            let sink_ime = match mode.as_deref() {
                Some("--approved-letter-hotkey") => "observe",
                Some("--approved-letter-hotkey-no-ime") => "disabled",
                _ => "unchanged",
            };
            let mut fixture = Fixture::start(&target_exe, sink_ime)?;
            tests["target_pid"] = json!(fixture.process.0.id());
            match mode.as_deref() {
                Some("--approved-manual-escape") => fixture.verify_manual_escape(&mut tests),
                Some("--approved-hotkey-only") => fixture.verify_hotkey(&mut tests),
                Some("--approved-letter-hotkey" | "--approved-letter-hotkey-no-ime") => {
                    fixture.diagnose_letter_hotkey(&mut tests, sink_ime == "disabled")
                }
                Some("--approved-input-fences") => fixture.verify_fences(&mut tests),
                Some("--approved-hotkey-and-fences") => {
                    let keyboard = fixture.verify_hotkey(&mut tests);
                    if let Err(error) = &keyboard {
                        tests["hotkey_failure"] = json!(error.to_string());
                    }
                    await_overlay_hidden()?;
                    let fences = fixture.verify_fences(&mut tests);
                    if let Err(error) = &fences {
                        tests["fence_failure"] = json!(error.to_string());
                    }
                    keyboard.and(fences)
                }
                _ => fixture.verify_controls(&mut tests),
            }
        })();
        tests["passed"] = json!(outcome.is_ok());
        if let Err(error) = &outcome {
            tests["failure"] = json!(error.to_string());
        }
        serde_json::to_writer_pretty(&mut report, &tests)?;
        report.write_all(b"\n")?;
        println!("{tests}");
        outcome
    }

    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            // Do not send messages to, or terminate, any process except this child.
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    struct Fixture {
        process: OwnedChild,
        messages: mpsc::Receiver<String>,
        main: HWND,
        decoy: HWND,
        target: Arc<VisibleWindowTarget>,
    }

    impl Fixture {
        fn start(path: &std::path::Path, sink_ime: &str) -> TestResult<Self> {
            let mut process = OwnedChild(
                Command::new(path)
                    .arg("--fixture-sink")
                    .env("YICHEN_CU_OWNED_SINK", "confirmed")
                    .env("YICHEN_CU_OWNED_SINK_IME", sink_ime)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let output = process.0.stdout.take().ok_or("Missing exact child pipe")?;
            let (sender, messages) = mpsc::channel();
            thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
            let ready = messages.recv_timeout(Duration::from_secs(5))?;
            let handles = ready
                .strip_prefix("ready:")
                .ok_or("Invalid sink readiness report")?;
            let (raw, decoy) = handles.split_once(':').ok_or("Expected two sink windows")?;
            let raw = usize::from_str_radix(raw, 16)?;
            let decoy = usize::from_str_radix(decoy, 16)?;
            let pid = process.0.id();
            let main = HWND(raw as *mut _);
            let decoy = HWND(decoy as *mut _);
            let target = VisibleWindowTarget::bind(&format!("window:{raw:016x}:{pid}"))
                .map_err(|error| format!("Owned sink binding failed: {error:?}"))?;
            if !target.matches_capture_identity(raw as u64, pid)
                || !same_pid(decoy, pid)
                || main == decoy
            {
                return Err("Windows are not the two exact owned sink windows".into());
            }
            println!(
                "Synthetic target ready. Focus only 'YiChen CU synthetic target' if not already active."
            );
            io::stdout().flush()?;
            let deadline = Instant::now() + READY_TIMEOUT;
            // SAFETY: compare the opaque foreground HWND only; never inspect other windows.
            while unsafe { GetForegroundWindow() } != main {
                if Instant::now() >= deadline || process.0.try_wait()?.is_some() {
                    return Err(
                        "The owned target did not become foreground; no effects attempted".into(),
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(Self {
                process,
                messages,
                main,
                decoy,
                target,
            })
        }

        fn enter(&self) -> TestResult<VisibleControlGuard> {
            if !self.target.still_bound(self.target.target_id()) {
                return Err("Original sink window no longer bound".into());
            }
            VisibleControlGuard::enter(Arc::clone(&self.target))
                .map_err(|error| format!("Native entry refused: {error:?}").into())
        }

        fn frame(&self, guard: &VisibleControlGuard) -> TestResult<VisibleInputFrame> {
            let frame = guard
                .begin_frame_capture()
                .map_err(|error| format!("Begin frame: {error:?}"))?;
            // The fixture provides geometry from the owned synthetic window only.
            // This tests native dispatch, not the host's screenshot provenance/delivery.
            let rect = geometry(self.main, false)?;
            let client = geometry(self.main, true)?;
            guard
                .bind_delivered_frame(
                    frame,
                    VisibleDeliveredFrame {
                        window: rect,
                        region: VisibleCaptureRegion::Client(client),
                        width: client.width,
                        height: client.height,
                    },
                )
                .map_err(|error| format!("Seal frame: {error:?}").into())
        }

        fn command(&self, message: u32) -> TestResult<()> {
            if !self.target.still_bound(self.target.target_id())
                || !same_pid(self.decoy, self.process.0.id())
            {
                return Err("Refusing fixture command after owned-window change".into());
            }
            // SAFETY: only messages of the dedicated synthetic fixture, pinned above.
            unsafe { PostMessageW(Some(self.main), message, WPARAM(0), LPARAM(0)) }?;
            Ok(())
        }

        fn await_msg(&self, expected: &str) -> TestResult<()> {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let msg = self
                    .messages
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| format!("No owned sink receipt: {expected}"))?;
                if msg == expected {
                    return Ok(());
                }
                if msg.starts_with("unexpected:") {
                    return Err(format!("Evidence refused: {msg}").into());
                }
            }
        }

        fn input(
            &self,
            guard: &VisibleControlGuard,
            input: VisibleInput<'_>,
        ) -> TestResult<VisibleDispatchReceipt> {
            guard
                .dispatch_input(&mut self.frame(guard)?, input)
                .map_err(|error| format!("Native dispatch refused: {error:?}").into())
        }

        fn verify_controls(&mut self, tests: &mut Value) -> TestResult<()> {
            let guard = self.enter()?;
            // SAFETY: compare only the foreground HWND to the exact owned main target.
            if unsafe { GetForegroundWindow() } != self.main || !overlay_present() {
                return Err("No valid blue overlay metadata, or it stole focus".into());
            }
            tests["frame_present_no_focus_steal"] = json!(true);
            let at = VisiblePointerCoordinates::PerMille { x: 500, y: 500 };
            let client = geometry(self.main, true)?;
            let mut cursor = POINT::default();
            // SAFETY: position only on the input desktop already checked by the native guard.
            unsafe { GetPhysicalCursorPos(&mut cursor) }?;
            let center = PhysicalScreenPoint {
                x: client.x + (u64::from(client.width - 1) * 500 / 999) as i32,
                y: client.y + (u64::from(client.height - 1) * 500 / 999) as i32,
            };
            let move_from = if (cursor.x, cursor.y) == (center.x, center.y) {
                VisiblePointerCoordinates::PerMille { x: 300, y: 300 }
            } else {
                at
            };
            let mut frame = self.frame(&guard)?;
            let mut obsolete = self.frame(&guard)?;
            if guard.dispatch_input(&mut frame, VisibleInput::Move(move_from))
                != Err(VisibleInputError::FrameSuperseded)
            {
                return Err("Same-size refresh did not invalidate previous frame".into());
            }
            tests["same_size_refresh_fences_old_frame"] = json!(true);
            let moved = guard.dispatch_input(&mut obsolete, VisibleInput::Move(move_from));
            match moved {
                Ok(VisibleDispatchReceipt::VerifiedPointerMove(_)) => self.await_msg("move")?,
                other => return Err(format!("Pointer move was not verified: {other:?}").into()),
            }
            tests["move_received_and_position_verified"] = json!(true);
            if guard.dispatch_input(&mut obsolete, VisibleInput::Move(move_from))
                != Err(VisibleInputError::FrameUsed)
                || self.input(&guard, VisibleInput::Move(move_from))?
                    != VisibleDispatchReceipt::NotInserted
            {
                return Err("A used frame or no-op move could report a fresh effect".into());
            }
            tests["no_op_and_replay_refused"] = json!(true);
            for (button, receipt) in [
                (VisibleMouseButton::Left, "left"),
                (VisibleMouseButton::Right, "right"),
                (VisibleMouseButton::Middle, "middle"),
            ] {
                check_inserted(self.input(
                    &guard,
                    VisibleInput::Click {
                        at,
                        button,
                        count: 1,
                    },
                )?)?;
                self.await_msg(receipt)?;
                tests[receipt] = json!(true);
            }
            for (delta, receipt) in [(1, "wheel+"), (-1, "wheel-")] {
                check_inserted(self.input(&guard, VisibleInput::Scroll { at, delta })?)?;
                self.await_msg(receipt)?;
                tests[receipt] = json!(true);
            }
            check_inserted(self.input(&guard, VisibleInput::Text("cu \u{4e2d}"))?)?;
            for scalar in ["char:0063", "char:0075", "char:0020", "char:4e2d"] {
                self.await_msg(scalar)?;
            }
            tests["short_unicode_text_received"] = json!(true);
            Ok(())
        }

        fn verify_hotkey(&mut self, tests: &mut Value) -> TestResult<()> {
            let guard = self.enter()?;
            check_inserted(self.input(&guard, VisibleInput::Hotkey(&["shift", "arrow_left"]))?)?;
            tests["hotkey_inserted_not_effect_proof"] = json!(true);
            let sequence = self.tagged_hotkey_sequence()?;
            tests["tagged_key_sequence"] = json!(sequence);
            if sequence
                != [
                    "hotkey:shift-down",
                    "hotkey:left-down-shifted",
                    "hotkey:left-up-shifted",
                    "hotkey:shift-up",
                ]
            {
                return Err(
                    "Owned receiver did not attest the complete modified key sequence".into(),
                );
            }
            tests["hotkey_received"] = json!(true);
            Ok(())
        }

        fn diagnose_letter_hotkey(&self, tests: &mut Value, disable_ime: bool) -> TestResult<()> {
            let guard = self.enter()?;
            tests["ime_disabled_in_disposable_ui_thread_only"] = json!(disable_ime);
            check_inserted(self.input(&guard, VisibleInput::Hotkey(&["shift", "a"]))?)?;
            tests["hotkey_inserted_not_effect_proof"] = json!(true);
            let sequence = self.tagged_hotkey_sequence()?;
            tests["tagged_key_sequence"] = json!(sequence);
            let direct = sequence
                == [
                    "hotkey:shift-down",
                    "hotkey:a-down-shifted",
                    "hotkey:a-up-shifted",
                    "hotkey:shift-up",
                ];
            let ime = sequence
                == [
                    "hotkey:shift-down",
                    "hotkey:a-down-processed-by-ime",
                    "hotkey:a-up-shifted",
                    "hotkey:shift-up",
                ];
            tests["hotkey_received_directly"] = json!(direct);
            tests["original_a_down_seen_as_vk_processkey"] = json!(ime);
            if !(direct || ime && !disable_ime) {
                return Err("Owned receiver did not explain the missing direct A-down".into());
            }
            // SAFETY: a point-in-time check of just the keys in this completed synthetic chord.
            let released = unsafe {
                GetAsyncKeyState(i32::from(VK_SHIFT.0)) >= 0
                    && GetAsyncKeyState(i32::from(b'A')) >= 0
            };
            tests["completed_chord_has_no_down_key"] = json!(released);
            if !released {
                return Err("One of the synthetic chord keys still appears down".into());
            }
            Ok(())
        }

        fn tagged_hotkey_sequence(&self) -> TestResult<Vec<String>> {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut sequence = Vec::new();
            while sequence.len() < 4 {
                let Ok(message) = self
                    .messages
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                else {
                    break;
                };
                if message.starts_with("hotkey:") {
                    sequence.push(message);
                } else if message.starts_with("unexpected:") {
                    return Err(message.into());
                }
            }
            Ok(sequence)
        }

        fn verify_fences(&mut self, tests: &mut Value) -> TestResult<()> {
            let guard = self.enter()?;
            let at = VisiblePointerCoordinates::PerMille { x: 500, y: 500 };
            self.command(sink::OCCLUDE)?;
            self.await_msg("occluded")?;
            let mut frame = self.frame(&guard)?;
            let occluded = guard.dispatch_input(
                &mut frame,
                VisibleInput::Click {
                    at,
                    button: VisibleMouseButton::Left,
                    count: 1,
                },
            );
            if occluded != Err(VisibleInputError::InputNotRoutedToTarget) {
                return Err(format!("Occlusion fence: {occluded:?}").into());
            }
            tests["same_pid_other_hwnd_refused"] = json!(true);
            self.command(sink::HIDE_DECOY)?;
            self.await_msg("decoy-hidden")?;
            let mut frame = self.frame(&guard)?;
            guard.revoke();
            if guard.dispatch_input(&mut frame, VisibleInput::Move(at))
                != Err(VisibleInputError::GuardStopped(VisibleStopReason::Revoked))
            {
                return Err("Revoked entry could attempt input".into());
            }
            await_overlay_hidden()?;
            drop(guard);
            tests["revocation_terminal_and_hides_overlay"] = json!(true);

            let guard = self.enter()?;
            let mut frame = self.frame(&guard)?;
            self.command(sink::MOVE_WINDOW)?;
            self.await_msg("target-moved")?;
            await_overlay_hidden()?;
            if guard.dispatch_input(&mut frame, VisibleInput::Move(at))
                != Err(VisibleInputError::GuardStopped(
                    VisibleStopReason::TargetChanged,
                ))
            {
                return Err("Old geometry could still attempt input".into());
            }
            drop(guard);
            tests["target_geometry_change_terminal"] = json!(true);

            let guard = self.enter()?;
            let mut frame = self.frame(&guard)?;
            self.command(sink::OCCLUDE)?;
            self.await_msg("occluded")?;
            self.command(sink::SWITCH_FOCUS)?;
            self.await_msg("switched")?;
            await_overlay_hidden()?;
            if guard.check() != Err(VisibleStopReason::FocusLost)
                || !matches!(
                    VisibleControlGuard::enter(Arc::clone(&self.target)),
                    Err(VisibleEntryError::TargetNotForeground)
                )
            {
                return Err("Original target survived losing focus or tried to refocus".into());
            }
            tests["focus_loss_terminal_no_refocus"] = json!(true);
            self.command(sink::RESTORE_FOCUS)?;
            self.await_msg("restored")?;
            if unsafe { GetForegroundWindow() } != self.main
                || any_overlay_window()
                || !deny_stopped_entry(&guard, &mut frame, VisibleStopReason::FocusLost)
            {
                return Err("Original entry revived when the fixture regained focus".into());
            }
            tests["focus_restored_without_entry_revival"] = json!(true);
            Ok(())
        }

        fn verify_manual_escape(&mut self, tests: &mut Value) -> TestResult<()> {
            let guard = self.enter()?;
            let mut frame = self.frame(&guard)?;
            if unsafe { GetForegroundWindow() } != self.main || !overlay_present() {
                return Err("No valid blue overlay metadata, or it stole focus".into());
            }
            tests["frame_present_no_focus_steal"] = json!(true);
            tests["probe_generated_keyboard_input"] = json!(false);
            tests["requires_operator_confirmation_of_physical_escape"] = json!(true);
            println!(
                "PHYSICAL ESC READY. Verify the blue border is visible; press Esc once within {} seconds. No key is synthesized.",
                MANUAL_ESCAPE_WINDOW.as_secs(),
            );
            io::stdout().flush()?;
            let ready_at = Instant::now();
            loop {
                // This caller never dispatches messages. Only the native listener can stop the entry.
                thread::sleep(Duration::from_millis(15));
                if !any_overlay_window() {
                    break;
                }
                if ready_at.elapsed() >= MANUAL_ESCAPE_WINDOW {
                    return Err("No physical Esc receipt in time".into());
                }
            }
            tests["overlay_removed_after_ready_ms"] = json!(ready_at.elapsed().as_millis());
            let stop = guard.check();
            tests["native_stop"] = json!(format!("{stop:?}"));
            if stop != Err(VisibleStopReason::TakenOver) {
                return Err("Frame disappeared for a reason other than Escape".into());
            }
            if !deny_stopped_entry(&guard, &mut frame, VisibleStopReason::TakenOver) {
                return Err("The stopped entry still accepted a frame or reached dispatch".into());
            }
            tests["escape_terminated_while_caller_did_not_pump_ui"] = json!(true);
            tests["stopped_entry_rejects_old_input_and_fresh_capture"] = json!(true);
            Ok(())
        }
    }

    fn deny_stopped_entry(
        guard: &VisibleControlGuard,
        frame: &mut VisibleInputFrame,
        reason: VisibleStopReason,
    ) -> bool {
        // The closed permit prevents this negative test from injecting even if stop regresses.
        let consulted_permit = std::cell::Cell::new(false);
        let old_frame =
            guard.dispatch_input_fenced(frame, VisibleInput::Hotkey(&["arrow_left"]), || {
                consulted_permit.set(true);
                false
            });
        guard.check() == Err(reason)
            && old_frame == Err(VisibleInputError::GuardStopped(reason))
            && !consulted_permit.get()
            && matches!(guard.begin_frame_capture(), Err(VisibleInputError::GuardStopped(why)) if why == reason)
    }

    fn await_overlay_hidden() -> TestResult<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while any_overlay_window() {
            if Instant::now() >= deadline {
                return Err("Native guard did not remove its overlay".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn check_inserted(result: VisibleDispatchReceipt) -> TestResult<()> {
        if result != VisibleDispatchReceipt::Inserted {
            return Err(format!("Expected OS insertion before sink readback: {result:?}").into());
        }
        Ok(())
    }

    fn same_pid(hwnd: HWND, owner: u32) -> bool {
        let mut pid = 0;
        // SAFETY: PID output lives through the call; an HWND is an opaque token.
        !hwnd.0.is_null()
            && unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } != 0
            && pid == owner
    }

    fn geometry(hwnd: HWND, client: bool) -> TestResult<PhysicalScreenRect> {
        let mut bounds = RECT::default();
        // SAFETY: this function is called only for the exact owned synthetic window.
        unsafe {
            if client {
                GetClientRect(hwnd, &mut bounds)?;
                let mut origin = POINT::default();
                if !ClientToScreen(hwnd, &mut origin).as_bool() {
                    return Err("Synthetic client geometry unavailable".into());
                }
                bounds.left += origin.x;
                bounds.right += origin.x;
                bounds.top += origin.y;
                bounds.bottom += origin.y;
            } else {
                GetWindowRect(hwnd, &mut bounds)?;
            }
        }
        Ok(PhysicalScreenRect {
            x: bounds.left,
            y: bounds.top,
            width: (bounds.right - bounds.left).try_into()?,
            height: (bounds.bottom - bounds.top).try_into()?,
        })
    }

    fn overlay_present() -> bool {
        let mut after = None;
        for _ in 0..4 {
            // SAFETY: query only the candidate-specific class, and only inspect
            // style/brush for windows from this exact process. No desktop pixels read.
            let Ok(window) = (unsafe { FindWindowExW(None, after, OVERLAY, PCWSTR::null()) })
            else {
                return false;
            };
            if !same_pid(window, std::process::id()) {
                return false;
            }
            let mut brush = LOGBRUSH::default();
            let checks = unsafe {
                let ex = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
                let required = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
                let background = GetClassLongPtrW(window, GCLP_HBRBACKGROUND);
                IsWindowVisible(window).as_bool()
                    && ex & required.0 == required.0
                    && GetObjectW(
                        HGDIOBJ(background as *mut _),
                        size_of::<LOGBRUSH>() as i32,
                        Some((&raw mut brush).cast()),
                    ) as usize
                        == size_of::<LOGBRUSH>()
            };
            if !checks || brush.lbColor.0 != 0x00ff_7825 {
                return false;
            }
            after = Some(window);
        }
        true
    }

    fn any_overlay_window() -> bool {
        let mut after = None;
        // SAFETY: query only the candidate's overlay class and owning PID, never window contents.
        while let Ok(window) = unsafe { FindWindowExW(None, after, OVERLAY, PCWSTR::null()) } {
            if same_pid(window, std::process::id()) {
                return true;
            }
            after = Some(window);
        }
        false
    }
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    probe::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The visible Computer Use fixture requires Windows.");
    std::process::exit(2);
}
