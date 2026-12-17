#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionCaptureTargetError {
    PlatformUnsupported,
    Unavailable,
    ProbeFailed,
}

#[cfg(windows)]
pub(crate) use windows_target::window_identity;

/// Opaque monitor identity and physical bounds from one native enumeration.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VisionDisplayCaptureIdentity {
    token: usize,
    bounds: [i32; 4],
    primary: bool,
}

#[cfg(windows)]
impl VisionDisplayCaptureIdentity {
    pub fn is_primary(&self) -> bool {
        self.primary
    }

    pub fn matches_snapshot(&self, token: u64, x: i64, y: i64, width: u32, height: u32) -> bool {
        let [left, top, right, bottom] = self.bounds.map(i64::from);
        usize::try_from(token) == Ok(self.token)
            && (x, y) == (left, top)
            && (i64::from(width), i64::from(height)) == (right - left, bottom - top)
    }
}

#[cfg(windows)]
pub fn bind_vision_display_capture_target(
    target_id: &str,
) -> Result<VisionDisplayCaptureIdentity, VisionCaptureTargetError> {
    let name = target_id
        .strip_prefix("display:")
        .filter(|name| !name.is_empty())
        .ok_or(VisionCaptureTargetError::Unavailable)?;
    windows_target::display_identity(name)?.ok_or(VisionCaptureTargetError::Unavailable)
}

/// Check an existing capture target without taking a screenshot or enumerating windows.
/// Capture still verifies its own target eligibility and frame geometry.
#[cfg(windows)]
pub fn validate_vision_capture_target(
    target_kind: &str,
    target_id: &str,
) -> Result<(), VisionCaptureTargetError> {
    windows_target::validate(target_kind, target_id)
}

#[cfg(not(windows))]
pub fn validate_vision_capture_target(
    _target_kind: &str,
    _target_id: &str,
) -> Result<(), VisionCaptureTargetError> {
    Err(VisionCaptureTargetError::PlatformUnsupported)
}

#[cfg(windows)]
mod windows_target {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                GA_ROOT, GetAncestor, GetWindowRect, GetWindowThreadProcessId, IsIconic,
                IsWindowVisible, MONITORINFOF_PRIMARY,
            },
        },
    };
    use windows::core::BOOL;

    use super::{VisionCaptureTargetError, VisionDisplayCaptureIdentity};

    pub(super) fn validate(
        target_kind: &str,
        target_id: &str,
    ) -> Result<(), VisionCaptureTargetError> {
        let available = match target_kind {
            "window" => window_identity(target_id)
                .is_some_and(|(handle, pid)| window_available(HWND(handle as *mut _), pid)),
            "display" => match target_id.strip_prefix("display:") {
                Some(name) if !name.is_empty() => display_identity(name)?.is_some(),
                _ => false,
            },
            _ => false,
        };
        available
            .then_some(())
            .ok_or(VisionCaptureTargetError::Unavailable)
    }

    pub(crate) fn window_identity(target_id: &str) -> Option<(usize, u32)> {
        // Match the catalog's window:{HWND:016x}:{PID} encoding exactly.
        let (handle, pid) = target_id.strip_prefix("window:")?.split_once(':')?;
        if handle.len() != 16
            || !handle
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || pid.starts_with('0')
            || !pid.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let handle = usize::from_str_radix(handle, 16).ok()?;
        (handle != 0).then_some((handle, pid.parse().ok()?))
    }

    fn window_available(hwnd: HWND, expected_pid: u32) -> bool {
        let mut pid = 0;
        // SAFETY: hwnd is an opaque OS token, never dereferenced. These
        // metadata queries do not send messages to the target window.
        if unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0
                || pid != expected_pid
                || GetAncestor(hwnd, GA_ROOT) != hwnd
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
        } {
            return false;
        }

        // Read the same physical-pixel dimensions as the capture catalog,
        // then restore this thread's DPI awareness immediately.
        let mut rect = RECT::default();
        // SAFETY: the awareness scopes are Windows-defined constants and
        // the rect out-pointer is live for the synchronous GetWindowRect call.
        let read_bounds = unsafe {
            let mut previous =
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if previous.0.is_null() {
                previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            }
            let result = GetWindowRect(hwnd, &mut rect);
            if !previous.0.is_null() {
                SetThreadDpiAwarenessContext(previous);
            }
            result
        };
        read_bounds.is_ok()
            && i64::from(rect.right) - i64::from(rect.left) >= 96
            && i64::from(rect.bottom) - i64::from(rect.top) >= 64
    }

    struct DisplayProbe<'a> {
        device_name: &'a str,
        matched: Option<VisionDisplayCaptureIdentity>,
    }

    fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: MONITORINFOEXW starts with MONITORINFO. The size field
        // and live storage allow Win32 to fill the extended structure.
        unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) }
            .as_bool()
            .then_some(info)
    }

    fn device_name_units(info: &MONITORINFOEXW) -> &[u16] {
        info.szDevice
            .split(|&unit| unit == 0)
            .next()
            .unwrap_or_default()
    }

    unsafe extern "system" fn match_display(
        monitor: HMONITOR,
        _context: HDC,
        _bounds: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: display_identity passes this live stack context to the
        // synchronous EnumDisplayMonitors call. The callback is not retained.
        let probe = unsafe { &mut *(data.0 as *mut DisplayProbe<'_>) };
        if let Some(info) = monitor_info(monitor) {
            let bounds = info.monitorInfo.rcMonitor;
            if bounds.right > bounds.left
                && bounds.bottom > bounds.top
                && device_name_units(&info)
                    .iter()
                    .copied()
                    .eq(probe.device_name.encode_utf16())
            {
                probe.matched = Some(VisionDisplayCaptureIdentity {
                    token: monitor.0 as usize,
                    bounds: [bounds.left, bounds.top, bounds.right, bounds.bottom],
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
                return BOOL::from(false);
            }
        }
        BOOL::from(true)
    }

    pub(super) fn display_identity(
        device_name: &str,
    ) -> Result<Option<VisionDisplayCaptureIdentity>, VisionCaptureTargetError> {
        let mut probe = DisplayProbe {
            device_name,
            matched: None,
        };
        // Match the capture utility's physical coordinates. This Win32 call
        // retains neither the callback nor its live stack context.
        let enumerated = unsafe {
            let mut previous =
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if previous.0.is_null() {
                previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            }
            let result = EnumDisplayMonitors(
                None,
                None,
                Some(match_display),
                LPARAM(&raw mut probe as isize),
            );
            if !previous.0.is_null() {
                SetThreadDpiAwarenessContext(previous);
            }
            result
        };
        if probe.matched.is_some() || enumerated.as_bool() {
            Ok(probe.matched)
        } else {
            Err(VisionCaptureTargetError::ProbeFailed)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::{
            Foundation::POINT,
            Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWMINNOACTIVE, ShowWindow,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
            },
        };

        #[test]
        fn opaque_monitor_identity_matches_snapshot() {
            let monitor = VisionDisplayCaptureIdentity {
                token: 42,
                bounds: [-1920, -40, 0, 1040],
                primary: false,
            };
            assert!(monitor.matches_snapshot(42, -1920, -40, 1920, 1080));
            assert!(!monitor.matches_snapshot(43, -1920, -40, 1920, 1080));
            assert!(!monitor.matches_snapshot(42, -1920, 0, 1920, 1080));
            assert!(!monitor.matches_snapshot(42, -1920, -40, 1921, 1080));
        }
        use windows::core::w;

        #[test]
        fn vision_window_identity_matches_catalog_encoding() {
            assert_eq!(
                window_identity("window:00000000000203af:42"),
                Some((0x203af, 42))
            );
            for invalid in [
                "display:00000000000203af:42",
                "window:203af:42",
                "window:0000000000000000:42",
                "window:00000000000203AF:42",
                "window:00000000000203af:0",
                "window:00000000000203af:+42",
                "window:00000000000203af:042",
                "window:00000000000203af:4294967296",
                "window:00000000000203af:42:1",
            ] {
                assert_eq!(window_identity(invalid), None, "{invalid}");
            }
        }

        struct FixtureWindow(HWND);

        impl Drop for FixtureWindow {
            fn drop(&mut self) {
                // SAFETY: only the creating test thread owns this HWND.
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        #[test]
        fn vision_window_probe_rejects_wrong_pid_and_lost_window() {
            // SAFETY: test-only, offscreen, non-activating top-level popup
            // using the system's static class; no user window is affected.
            let window = FixtureWindow(
                unsafe {
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        w!("STATIC"),
                        w!("Vision capture target fixture"),
                        WS_POPUP | WS_VISIBLE,
                        -100_000,
                        -100_000,
                        320,
                        240,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .expect("create vision target fixture"),
            );
            let handle = window.0.0 as usize;
            let pid = std::process::id();
            let id = format!("window:{handle:016x}:{pid}");
            let wrong_pid = format!("window:{handle:016x}:{}", pid ^ 1);
            assert_eq!(validate("window", &id), Ok(()));
            assert_eq!(
                validate("window", &wrong_pid),
                Err(VisionCaptureTargetError::Unavailable)
            );

            // SAFETY: these visibility changes only affect the owned fixture.
            let _ = unsafe { ShowWindow(window.0, SW_SHOWMINNOACTIVE) };
            assert_eq!(
                validate("window", &id),
                Err(VisionCaptureTargetError::Unavailable)
            );
            let _ = unsafe { ShowWindow(window.0, SW_HIDE) };
            assert_eq!(
                validate("window", &id),
                Err(VisionCaptureTargetError::Unavailable)
            );
            drop(window);
            assert_eq!(
                validate("window", &id),
                Err(VisionCaptureTargetError::Unavailable)
            );
        }

        #[test]
        fn vision_display_probe_matches_the_active_device_id() {
            // SAFETY: metadata-only query at the origin of the desktop.
            let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
            let info = monitor_info(monitor).expect("primary monitor info");
            let device = String::from_utf16(device_name_units(&info)).expect("monitor device name");
            assert_eq!(validate("display", &format!("display:{device}")), Ok(()));
            assert_eq!(
                validate("display", &format!("display:{device}:missing")),
                Err(VisionCaptureTargetError::Unavailable),
            );
        }
    }
}
