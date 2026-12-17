use super::*;
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, IsWindowEnabled,
        KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        LASTINPUTINFO, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_MOVE_NOCOALESCE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY,
    },
    WindowsAndMessaging::{
        GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO,
        GetClipCursor, GetGUIThreadInfo, GetPhysicalCursorPos, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETMOUSECLICKLOCK,
        SystemParametersInfoW, WHEEL_DELTA, WindowFromPhysicalPoint,
    },
};

// A diagnostic label, never a source/authentication proof. The fixture uses
// it only on its own synthetic target to distinguish candidate events.
pub(super) const EVENT_TAG: usize = 0x5943_4355;
const MAX_FINAL_FENCE_TIME: Duration = Duration::from_millis(5);

/// Independent of the current user's approval. Never turn this on through a
/// runtime flag or because the OS accepted input in a synthetic test alone.
pub const fn windows_dispatch_qualified() -> bool {
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleDispatchReceipt {
    /// No event was inserted (including a move to the current point).
    NotInserted,
    /// The OS inserted the events. The destination application effect is unknown.
    Inserted,
    /// The physical cursor changed to the requested point on the still-bound target.
    VerifiedPointerMove(PhysicalScreenPoint),
    /// Some input may have happened. The entry is stopped and must not be replayed.
    ResultUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputRoute {
    pointer: Option<usize>,
    keyboard: Option<usize>,
}

impl VisibleWindowTarget {
    fn input_route(
        &self,
        point: Option<PhysicalScreenPoint>,
        require_keyboard: bool,
    ) -> Option<InputRoute> {
        let hwnd = self.hwnd();
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let unsafe_modes = GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE;
        let validate = |receiver: HWND| {
            let mut receiver_pid = 0;
            // SAFETY: query opaque handles only. Reject a reparented HWND from
            // a different process, even when it has the expected root ancestor.
            unsafe {
                (!receiver.0.is_null()
                    && IsWindowEnabled(receiver).as_bool()
                    && GetAncestor(receiver, GA_ROOT) == hwnd
                    && GetWindowThreadProcessId(receiver, Some(&mut receiver_pid)) != 0
                    && receiver_pid == self.process_id)
                    .then_some(receiver.0 as usize)
            }
        };
        // SAFETY: inspect routing and hit testing only; neither query activates a window.
        unsafe { GetGUIThreadInfo(0, &mut gui) }.ok()?;
        if gui.hwndActive != hwnd
            || gui.flags.0 & unsafe_modes.0 != 0
            || !gui.hwndCapture.0.is_null()
        {
            return None;
        }
        let pointer = if let Some(at) = point {
            // SAFETY: the point is already a physical screen coordinate.
            let hit = unsafe { WindowFromPhysicalPoint(POINT { x: at.x, y: at.y }) };
            Some(validate(hit)?)
        } else {
            None
        };
        let keyboard = if require_keyboard {
            Some(validate(gui.hwndFocus)?)
        } else {
            None
        };
        Some(InputRoute { pointer, keyboard })
    }
}

impl VisibleControlGuard {
    #[cfg(feature = "computer-use-interactive-fixture")]
    pub fn dispatch_input(
        &self,
        frame: &mut VisibleInputFrame,
        input: VisibleInput<'_>,
    ) -> Result<VisibleDispatchReceipt, VisibleInputError> {
        self.dispatch_input_fenced(frame, input, || true)
    }

    /// Consume exactly one current frame and make a bounded native attempt.
    /// This is not an authorization API: the owner must first verify the grant,
    /// trusted frame provenance, correlation and platform qualification. There
    /// is no retry or delivery inference after leaving this function.
    ///
    /// `allowed` must fail closed without waiting or doing I/O. The owner uses
    /// it for the current Run, authority and this call's deadline, before each
    /// OS batch and before positively acknowledging an inserted batch.
    ///
    /// Win32 SendInput is a shared input stream, not an atomic send to an HWND.
    /// The adjacent checks reduce the routing race, but cannot prove every OS
    /// event was routed to the checked receiver. Never infer an app effect.
    pub fn dispatch_input_fenced(
        &self,
        frame: &mut VisibleInputFrame,
        input: VisibleInput<'_>,
        allowed: impl Fn() -> bool,
    ) -> Result<VisibleDispatchReceipt, VisibleInputError> {
        let _input = self.lock_input()?;
        self.check().map_err(VisibleInputError::GuardStopped)?;
        let delivered = frame.take(
            &self.signals,
            self.input_frame_generation.load(Ordering::Acquire),
        )?;
        let resolved = delivered.resolve(input)?;
        let require_keyboard = !matches!(
            resolved,
            ResolvedVisibleInput::Move(_) | ResolvedVisibleInput::Click { .. }
        );
        let terminal_key = match &resolved {
            ResolvedVisibleInput::Hotkey(keys) => keys.last().copied(),
            _ => None,
        };
        let _dpi = DpiScope::new().ok_or_else(|| {
            self.signals
                .terminate(VisibleStopReason::DesktopUnavailable);
            VisibleInputError::GuardStopped(VisibleStopReason::DesktopUnavailable)
        })?;
        let mut attempt = DispatchAttempt {
            guard: self,
            fence: DispatchFence {
                signals: &self.signals,
                allowed: &allowed,
            },
            delivered,
            point: resolved.point(),
            require_keyboard,
            terminal_key,
            cursor: None,
            route: None,
            progress: DispatchProgress::default(),
        };
        let result = attempt.execute(resolved);
        let receipt = attempt.progress.finish(result)?;
        if receipt == VisibleDispatchReceipt::ResultUnknown {
            self.signals.terminate(VisibleStopReason::DispatchUncertain);
        }
        Ok(receipt)
    }

    fn check_final_native(&self, activity: u32) -> Result<(), VisibleInputError> {
        let signal = &self.signals;
        let now = signal.elapsed_ms();
        let pulse = signal.pulse.load(Ordering::Acquire);
        if esc_down() {
            signal.terminate(VisibleStopReason::TakenOver);
        } else if !self.target.in_foreground() {
            signal.terminate(VisibleStopReason::FocusLost);
        } else if pulse == 0 || now.saturating_sub(pulse) > MAX_HEARTBEAT_AGE_MS {
            signal.terminate(VisibleStopReason::ListenerUnavailable);
        } else if now >= signal.deadline_ms.load(Ordering::Acquire) {
            signal.terminate(VisibleStopReason::Expired);
        }
        if let Some(reason) = signal.reason() {
            return Err(VisibleInputError::GuardStopped(reason));
        }
        if last_input_tick()? != activity {
            return Err(VisibleInputError::UserInputInProgress);
        }
        signal.reason().map_or(Ok(()), |reason| {
            Err(VisibleInputError::GuardStopped(reason))
        })
    }
}

struct DispatchFence<'a> {
    signals: &'a Signals,
    allowed: &'a dyn Fn() -> bool,
}

impl DispatchFence<'_> {
    fn check(&self) -> Result<(), VisibleInputError> {
        if let Some(reason) = self.signals.reason() {
            return Err(VisibleInputError::GuardStopped(reason));
        }
        let start = Instant::now();
        if !(self.allowed)() || start.elapsed() > MAX_FINAL_FENCE_TIME {
            self.signals.terminate(VisibleStopReason::Revoked);
        }
        self.signals.reason().map_or(Ok(()), |reason| {
            Err(VisibleInputError::GuardStopped(reason))
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum DispatchFailure {
    Rejected(VisibleInputError),
    NotAccepted,
}

impl From<VisibleInputError> for DispatchFailure {
    fn from(error: VisibleInputError) -> Self {
        Self::Rejected(error)
    }
}

#[derive(Default)]
struct DispatchProgress {
    inserted: bool,
}

impl DispatchProgress {
    fn submit(
        &mut self,
        fence: &DispatchFence<'_>,
        requested: usize,
        insert: impl FnOnce() -> Result<u32, VisibleInputError>,
    ) -> Result<(), DispatchFailure> {
        fence.check()?;
        self.record(requested, insert()?)?;
        fence.check()?;
        Ok(())
    }

    fn record(&mut self, requested: usize, inserted: u32) -> Result<(), DispatchFailure> {
        self.inserted |= inserted != 0;
        if inserted as usize != requested {
            return Err(DispatchFailure::NotAccepted);
        }
        Ok(())
    }

    fn finish(
        &self,
        result: Result<VisibleDispatchReceipt, DispatchFailure>,
    ) -> Result<VisibleDispatchReceipt, VisibleInputError> {
        match result {
            Ok(receipt) => Ok(receipt),
            Err(_) if self.inserted => Ok(VisibleDispatchReceipt::ResultUnknown),
            Err(DispatchFailure::NotAccepted) => Ok(VisibleDispatchReceipt::NotInserted),
            Err(DispatchFailure::Rejected(error)) => Err(error),
        }
    }
}

struct DispatchAttempt<'a> {
    guard: &'a VisibleControlGuard,
    fence: DispatchFence<'a>,
    delivered: VisibleDeliveredFrame,
    point: Option<PhysicalScreenPoint>,
    require_keyboard: bool,
    terminal_key: Option<u16>,
    cursor: Option<PhysicalScreenPoint>,
    route: Option<InputRoute>,
    progress: DispatchProgress,
}

impl DispatchAttempt<'_> {
    fn check_routing(&self) -> Result<InputRoute, VisibleInputError> {
        let guard = self.guard;
        guard.check().map_err(VisibleInputError::GuardStopped)?;
        self.delivered
            .verify_live(guard.target.capture_geometry(self.delivered.region))?;
        if let Some(at) = self.point {
            // Even a whole-window capture does not authorize operating the
            // non-client frame (dragging, resizing, caption/system buttons).
            let Some((_, VisibleCaptureRegion::Client(client))) = guard
                .target
                .capture_geometry(VisibleCaptureRegion::Client(self.delivered.window))
            else {
                return Err(VisibleInputError::OsRoutingUnavailable);
            };
            if !client.contains(at) {
                return Err(VisibleInputError::PointerOutsideClient);
            }
        }
        let route = guard
            .target
            .input_route(self.point, self.require_keyboard)
            .ok_or(VisibleInputError::InputNotRoutedToTarget)?;
        if self.route.is_some_and(|expected| expected != route) {
            return Err(VisibleInputError::InputNotRoutedToTarget);
        }
        Ok(route)
    }

    fn check_before_send(&mut self) -> Result<u32, VisibleInputError> {
        // Only a transient OS activity timestamp, not a hook or key log. If
        // activity occurred during preflight, do not race the user's input.
        let activity = last_input_tick()?;
        self.route = Some(self.check_routing()?);
        if conflicting_input_down()
            || self.terminal_key.is_some_and(|code| {
                // SAFETY: read only the specific selected key's current down state.
                unsafe { GetAsyncKeyState(i32::from(code)) < 0 }
            })
            || self
                .cursor
                .is_some_and(|expected| physical_cursor() != Ok(expected))
            || last_input_tick()? != activity
        {
            return Err(VisibleInputError::UserInputInProgress);
        }
        Ok(activity)
    }

    fn send(&mut self, events: &[INPUT]) -> Result<(), DispatchFailure> {
        let activity = self.check_before_send()?;
        let mut progress = std::mem::take(&mut self.progress);
        let result = progress.submit(&self.fence, events.len(), || {
            // The permit callback can straddle a geometry, focus-child or hit-test change.
            // Recheck the pinned route even if the top-level HWND is still foreground.
            self.check_routing()?;
            if self
                .cursor
                .is_some_and(|expected| physical_cursor() != Ok(expected))
            {
                return Err(VisibleInputError::UserInputInProgress);
            }
            self.guard.check_final_native(activity)?;
            // SAFETY: every typed INPUT is initialized and at most one paired
            // gesture. The host and native routing were just rechecked.
            Ok(unsafe { SendInput(events, size_of::<INPUT>() as i32) })
        });
        self.progress = progress;
        result?;
        self.guard
            .check()
            .map_err(VisibleInputError::GuardStopped)?;
        Ok(())
    }

    fn execute(
        &mut self,
        input: ResolvedVisibleInput<'_>,
    ) -> Result<VisibleDispatchReceipt, DispatchFailure> {
        use VisibleDispatchReceipt::{Inserted, NotInserted, VerifiedPointerMove};
        if matches!(input, ResolvedVisibleInput::Click { .. }) {
            check_click_lock()?;
        }
        if let Some(at) = self.point {
            self.cursor = Some(physical_cursor()?);
            let moved = self.cursor != Some(at);
            if moved {
                self.send(&[absolute_move(at)?])?;
            }
            self.cursor = Some(at);
            if matches!(input, ResolvedVisibleInput::Move(_)) {
                let activity = self.check_before_send()?;
                self.fence.check()?;
                self.guard.check_final_native(activity)?;
                return Ok(if moved {
                    VerifiedPointerMove(at)
                } else {
                    NotInserted
                });
            }
        }
        match input {
            ResolvedVisibleInput::Move(_) => unreachable!("moves have a pointer coordinate"),
            ResolvedVisibleInput::Click { button, count, .. } => {
                let (down, up) = match button {
                    VisibleMouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    VisibleMouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    VisibleMouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                };
                for _ in 0..count {
                    self.send(&[mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)])?;
                }
            }
            ResolvedVisibleInput::Scroll { delta, .. } => {
                let delta = u32::from_ne_bytes((delta * WHEEL_DELTA as i32).to_ne_bytes());
                self.send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, delta)])?;
            }
            ResolvedVisibleInput::Text(text) => {
                // Paired Unicode events for one scalar at a time, including
                // surrogate pairs. Revoke/escape/focus can stop the next scalar.
                for scalar in text.chars() {
                    let (events, count) = unicode_events(scalar);
                    self.send(&events[..count])?;
                }
            }
            ResolvedVisibleInput::Hotkey(keys) => {
                let mut events = [INPUT::default(); 6];
                for (index, &key) in keys.iter().enumerate() {
                    events[index] = virtual_key(key, false);
                    events[keys.len() * 2 - index - 1] = virtual_key(key, true);
                }
                self.send(&events[..keys.len() * 2])?;
            }
        }
        Ok(Inserted)
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, x: i32, y: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                dwExtraInfo: EVENT_TAG,
                ..Default::default()
            },
        },
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                dwExtraInfo: EVENT_TAG,
                ..Default::default()
            },
        },
    }
}

fn virtual_key(code: u16, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS::default();
    if matches!(code, 0x21..=0x28 | 0x2e) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard(code, 0, flags)
}

fn unicode_events(scalar: char) -> ([INPUT; 4], usize) {
    let mut events = [INPUT::default(); 4];
    let mut utf16 = [0; 2];
    let units = scalar.encode_utf16(&mut utf16);
    for (index, &unit) in units.iter().enumerate() {
        events[index * 2] = keyboard(0, unit, KEYEVENTF_UNICODE);
        events[index * 2 + 1] = keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    }
    (events, units.len() * 2)
}

fn physical_cursor() -> Result<PhysicalScreenPoint, VisibleInputError> {
    let mut point = POINT::default();
    // SAFETY: synchronous read into live stack storage; never change cursor visibility or clip.
    unsafe { GetPhysicalCursorPos(&mut point) }
        .map_err(|_| VisibleInputError::OsRoutingUnavailable)?;
    Ok(PhysicalScreenPoint {
        x: point.x,
        y: point.y,
    })
}

fn last_input_tick() -> Result<u32, VisibleInputError> {
    let mut input = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: synchronous read of only the current session's activity time.
    unsafe { GetLastInputInfo(&mut input) }
        .as_bool()
        .then_some(input.dwTime)
        .ok_or(VisibleInputError::OsRoutingUnavailable)
}

fn check_click_lock() -> Result<(), VisibleInputError> {
    let mut enabled = BOOL::default();
    // SAFETY: read the current system preference with the exact output type.
    // ClickLock can leave a synthetic down active beyond a paired gesture.
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSECLICKLOCK,
            0,
            Some((&raw mut enabled).cast()),
            Default::default(),
        )
    }
    .map_err(|_| VisibleInputError::OsRoutingUnavailable)?;
    if enabled.as_bool() {
        return Err(VisibleInputError::OsRoutingUnavailable);
    }
    Ok(())
}

fn absolute_move(at: PhysicalScreenPoint) -> Result<INPUT, VisibleInputError> {
    let mut clip = RECT::default();
    // SAFETY: inspect, but never override, the shared cursor clip and physical desktop.
    unsafe { GetClipCursor(&mut clip) }.map_err(|_| VisibleInputError::OsRoutingUnavailable)?;
    if !PhysicalScreenRect::from_rect(clip).is_some_and(|bounds| bounds.contains(at)) {
        return Err(VisibleInputError::OsRoutingUnavailable);
    }
    // SAFETY: these four metrics require no handles or writable parameters.
    let (x, y, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let unavailable = VisibleInputError::OsRoutingUnavailable;
    Ok(mouse(
        MOUSEEVENTF_MOVE
            | MOUSEEVENTF_MOVE_NOCOALESCE
            | MOUSEEVENTF_ABSOLUTE
            | MOUSEEVENTF_VIRTUALDESK,
        absolute_axis(at.x, x, width).ok_or(unavailable)?,
        absolute_axis(at.y, y, height).ok_or(unavailable)?,
        0,
    ))
}

fn absolute_axis(at: i32, origin: i32, size: i32) -> Option<i32> {
    let offset = i64::from(at) - i64::from(origin);
    if !(1..=65536).contains(&size) || !(0..i64::from(size)).contains(&offset) {
        return None;
    }
    // Choose the first normalized sample that reaches this physical pixel.
    // Before a click or wheel event we still read back the real cursor point.
    i32::try_from((offset * 65_536 + i64::from(size) - 1) / i64::from(size)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn active_signals() -> Signals {
        Signals {
            epoch: Instant::now(),
            stop: AtomicU8::new(0),
            pulse: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(0),
        }
    }

    #[test]
    fn computer_use_dispatch_fence_stops_the_next_batch_without_replay() {
        let signals = active_signals();
        let allowed = Cell::new(true);
        let fence = DispatchFence {
            signals: &signals,
            allowed: &|| allowed.get(),
        };
        let inserted = Cell::new(0);
        let mut progress = DispatchProgress::default();
        progress
            .submit(&fence, 2, || {
                inserted.set(inserted.get() + 1);
                Ok(2)
            })
            .expect("original batch");
        allowed.set(false);
        let error = progress.submit(&fence, 2, || {
            inserted.set(inserted.get() + 1);
            Ok(2)
        });
        assert_eq!(inserted.get(), 1);
        assert_eq!(
            progress.finish(error.map(|()| VisibleDispatchReceipt::Inserted)),
            Ok(VisibleDispatchReceipt::ResultUnknown)
        );
        assert_eq!(signals.reason(), Some(VisibleStopReason::Revoked));
        allowed.set(true);
        let mut fresh_progress = DispatchProgress::default();
        let result = fresh_progress.submit(&fence, 2, || panic!("stopped entry cannot insert"));
        assert_eq!(
            fresh_progress.finish(result.map(|()| VisibleDispatchReceipt::Inserted)),
            Err(VisibleInputError::GuardStopped(VisibleStopReason::Revoked))
        );
    }

    #[test]
    fn computer_use_dispatch_fence_closes_after_acceptance_or_on_native_takeover() {
        let signals = active_signals();
        let allowed = Cell::new(true);
        let fence = DispatchFence {
            signals: &signals,
            allowed: &|| allowed.get(),
        };
        let mut progress = DispatchProgress::default();
        let result = progress.submit(&fence, 1, || {
            allowed.set(false);
            Ok(1)
        });
        assert_eq!(
            progress.finish(result.map(|()| VisibleDispatchReceipt::Inserted)),
            Ok(VisibleDispatchReceipt::ResultUnknown)
        );

        let signals = active_signals();
        let fence = DispatchFence {
            signals: &signals,
            allowed: &|| {
                signals.terminate(VisibleStopReason::TakenOver);
                true
            },
        };
        assert_eq!(
            fence.check(),
            Err(VisibleInputError::GuardStopped(
                VisibleStopReason::TakenOver
            ))
        );
    }

    #[test]
    fn computer_use_dispatch_late_route_refusal_preserves_insertion_uncertainty() {
        let signals = active_signals();
        let route_matches = Cell::new(true);
        let fence = DispatchFence {
            signals: &signals,
            allowed: &|| {
                // The HWND can change in this interval without changing the permit.
                route_matches.set(false);
                true
            },
        };
        let refused = VisibleInputError::InputNotRoutedToTarget;
        let mut empty = DispatchProgress::default();
        let mut with_prefix = DispatchProgress::default();
        with_prefix.record(1, 1).expect("prior mouse move inserted");
        for (progress, expected) in [
            (&mut empty, Err(refused)),
            (&mut with_prefix, Ok(VisibleDispatchReceipt::ResultUnknown)),
        ] {
            route_matches.set(true);
            let result = progress.submit(&fence, 2, || {
                assert!(
                    !route_matches.get(),
                    "native route must be checked after permit"
                );
                Err(refused)
            });
            assert_eq!(
                progress.finish(result.map(|()| VisibleDispatchReceipt::Inserted)),
                expected
            );
        }
    }

    #[test]
    fn computer_use_dispatch_progress_distinguishes_no_insertion_and_no_replay() {
        let stopped = VisibleInputError::GuardStopped(VisibleStopReason::TakenOver);
        let mut progress = DispatchProgress::default();
        let result = progress
            .record(2, 0)
            .map(|()| VisibleDispatchReceipt::Inserted);
        assert_eq!(
            progress.finish(result),
            Ok(VisibleDispatchReceipt::NotInserted)
        );
        assert_eq!(progress.finish(Err(stopped.into())), Err(stopped));

        let result = progress
            .record(2, 1)
            .map(|()| VisibleDispatchReceipt::Inserted);
        assert_eq!(
            progress.finish(result),
            Ok(VisibleDispatchReceipt::ResultUnknown)
        );
        assert_eq!(
            progress.finish(Err(stopped.into())),
            Ok(VisibleDispatchReceipt::ResultUnknown)
        );

        let mut progress = DispatchProgress::default();
        assert!(progress.record(2, 2).is_ok());
        let result = progress
            .record(2, 0)
            .map(|()| VisibleDispatchReceipt::Inserted);
        assert_eq!(
            progress.finish(result),
            Ok(VisibleDispatchReceipt::ResultUnknown)
        );
    }

    #[test]
    fn computer_use_dispatch_absolute_axis_is_bounded_at_negative_origin() {
        for width in [1, 1024, 1920, 3840, 65_536] {
            for offset in [0, (width - 1) / 2, width - 1] {
                let normalized = absolute_axis(-1920 + offset, -1920, width).expect("in bounds");
                assert!((0..=65_535).contains(&normalized));
                assert_eq!(
                    i64::from(normalized) * i64::from(width) / 65_536,
                    i64::from(offset)
                );
            }
        }
        assert_eq!(absolute_axis(-1921, -1920, 3840), None);
        assert_eq!(absolute_axis(1920, -1920, 3840), None);
        assert_eq!(absolute_axis(0, 0, 65_537), None);
    }

    #[test]
    fn computer_use_dispatch_unicode_and_navigation_use_paired_flags() {
        let (events, count) = unicode_events('\u{1f603}');
        assert_eq!(count, 4);
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event.r#type, INPUT_KEYBOARD);
            // SAFETY: the generated events have the INPUT_KEYBOARD discriminator.
            let record = unsafe { event.Anonymous.ki };
            assert_eq!(record.wVk.0, 0);
            assert_eq!(record.wScan, [0xd83d, 0xd83d, 0xde03, 0xde03][index]);
            assert_eq!(record.dwFlags.contains(KEYEVENTF_KEYUP), index % 2 == 1);
            assert!(record.dwFlags.contains(KEYEVENTF_UNICODE));
        }
        // SAFETY: virtual_key always emits keyboard input.
        let record = unsafe { virtual_key(0x25, true).Anonymous.ki };
        assert!(
            record
                .dwFlags
                .contains(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)
        );
    }
}
