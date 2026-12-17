//! Windows visible-control boundary. Only the desktop host can authorize entry.
//!
//! The application must enforce its independent approval and qualification
//! before calling into the native candidate; a guard is not authorization.

use std::cell::RefCell;
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{
        COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_FAILED, WAIT_TIMEOUT,
        WPARAM,
    },
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute},
        Gdi::{
            ClientToScreen, CreateSolidBrush, DeleteObject, GetMonitorInfoW, HBRUSH,
            MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
        },
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification,
        },
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO, UOI_NAME},
        Threading::{
            GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_CONTROL,
            VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT,
            VK_XBUTTON1, VK_XBUTTON2,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetClientRect, GetForegroundWindow,
            GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IsIconic,
            IsWindowVisible, LWA_ALPHA, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
            PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, SM_REMOTECONTROL,
            SM_REMOTESESSION, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
            SetWindowPos, UnregisterClassW, WINEVENT_OUTOFCONTEXT, WM_DISPLAYCHANGE, WM_HOTKEY,
            WM_QUIT, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::vision_capture_target::window_identity;

mod dispatch;
pub use dispatch::{VisibleDispatchReceipt, windows_dispatch_qualified};

#[cfg(feature = "computer-use-interactive-fixture")]
pub fn interactive_fixture_desktop_available() -> bool {
    normal_input_desktop()
}

#[cfg(feature = "computer-use-interactive-fixture")]
pub const INTERACTIVE_FIXTURE_EVENT_TAG: usize = dispatch::EVENT_TAG;

const ESC_ID: i32 = 0x4011;
const FRAME_CLASS: PCWSTR = w!("YiChenNativeVisibleControlFrameV1");
const FRAME_BLUE: COLORREF = COLORREF(0x00ff_7825);
const FRAME_WIDTH: i32 = 4;
const POLL_MS: u32 = 15;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HEARTBEAT_AGE_MS: u64 = 120;
const DEFAULT_ENTRY_LEASE: Duration = Duration::from_secs(5 * 60);
const MAX_ENTRY_LEASE: Duration = Duration::from_secs(10 * 60);
const MAX_DELIVERED_AXIS: u32 = 16_384;
const PER_MILLE_AXIS: u32 = 1_000;
const MAX_INPUT_TEXT_CHARS: usize = 2_048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleEntryError {
    NotAnExternalWindow,
    TargetUnavailable,
    TargetNotForeground,
    DesktopUnavailable,
    ListenerUnavailable,
    FrameUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VisibleStopReason {
    TakenOver = 1,
    FocusLost,
    DesktopUnavailable,
    ListenerUnavailable,
    TargetChanged,
    Revoked,
    Expired,
    DispatchUncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PhysicalScreenRect {
    fn from_rect(rect: RECT) -> Option<Self> {
        let width = u32::try_from(i64::from(rect.right) - i64::from(rect.left)).ok()?;
        let height = u32::try_from(i64::from(rect.bottom) - i64::from(rect.top)).ok()?;
        let result = Self {
            x: rect.left,
            y: rect.top,
            width,
            height,
        };
        result.is_valid().then_some(result)
    }

    fn end(self) -> (i64, i64) {
        (
            i64::from(self.x) + i64::from(self.width),
            i64::from(self.y) + i64::from(self.height),
        )
    }

    fn is_valid(self) -> bool {
        let (right, bottom) = self.end();
        self.width > 0
            && self.height > 0
            && right <= i64::from(i32::MAX) + 1
            && bottom <= i64::from(i32::MAX) + 1
    }

    fn encloses(self, inner: Self) -> bool {
        let (right, bottom) = self.end();
        let (inner_right, inner_bottom) = inner.end();
        inner.is_valid()
            && self.x <= inner.x
            && self.y <= inner.y
            && inner_right <= right
            && inner_bottom <= bottom
    }

    fn contains(self, point: PhysicalScreenPoint) -> bool {
        let (right, bottom) = self.end();
        point.x >= self.x
            && point.y >= self.y
            && i64::from(point.x) < right
            && i64::from(point.y) < bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleCaptureRegion {
    WholeWindow,
    Client(PhysicalScreenRect),
}

/// Geometry reported by the native capture source, with dimensions of the
/// final image that the caller actually received, not of an earlier resize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleDeliveredFrame {
    pub window: PhysicalScreenRect,
    pub region: VisibleCaptureRegion,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisiblePointerCoordinates {
    DeliveredPixels {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    PerMille {
        x: u32,
        y: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalScreenPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleMouseButton {
    Left,
    Right,
    Middle,
}

pub enum VisibleInput<'a> {
    Move(VisiblePointerCoordinates),
    Click {
        at: VisiblePointerCoordinates,
        button: VisibleMouseButton,
        count: u8,
    },
    Scroll {
        at: VisiblePointerCoordinates,
        delta: i32,
    },
    Text(&'a str),
    Hotkey(&'a [&'a str]),
}

enum ResolvedVisibleInput<'a> {
    Move(PhysicalScreenPoint),
    Click {
        at: PhysicalScreenPoint,
        button: VisibleMouseButton,
        count: u8,
    },
    Scroll {
        at: PhysicalScreenPoint,
        delta: i32,
    },
    Text(&'a str),
    Hotkey(Vec<u16>),
}

impl ResolvedVisibleInput<'_> {
    fn point(&self) -> Option<PhysicalScreenPoint> {
        match self {
            Self::Move(at) | Self::Click { at, .. } | Self::Scroll { at, .. } => Some(*at),
            Self::Text(_) | Self::Hotkey(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleInputError {
    GuardStopped(VisibleStopReason),
    InvalidFrame,
    GeometryChanged,
    WrongEntry,
    FrameSuperseded,
    FrameUsed,
    CoordinateSpaceMismatch,
    PointOutsideFrame,
    InputNotRoutedToTarget,
    UserInputInProgress,
    InvalidAction,
    ReservedKey,
    DispatcherBusy,
    PointerOutsideClient,
    OsRoutingUnavailable,
}

/// Keep this next to the host's latest, independently authenticated `frame_ref`.
/// Replace it only for a fresh trusted CU capture, never a user attachment.
pub struct VisibleInputFrame {
    binding: InputFrameBinding,
    frame: Option<VisibleDeliveredFrame>,
}

/// Start this before taking the CU screenshot, so that even a failed refresh
/// rules out further use of the previous action frame.
pub struct VisibleFrameCapture(InputFrameBinding);

struct InputFrameBinding {
    entry: Weak<Signals>,
    generation: u64,
}

impl InputFrameBinding {
    fn verify(&self, entry: &Arc<Signals>, generation: u64) -> Result<(), VisibleInputError> {
        if !self
            .entry
            .upgrade()
            .is_some_and(|owner| Arc::ptr_eq(&owner, entry))
        {
            return Err(VisibleInputError::WrongEntry);
        }
        if self.generation != generation {
            return Err(VisibleInputError::FrameSuperseded);
        }
        Ok(())
    }
}

impl VisibleInputFrame {
    fn take(
        &mut self,
        entry: &Arc<Signals>,
        generation: u64,
    ) -> Result<VisibleDeliveredFrame, VisibleInputError> {
        self.binding.verify(entry, generation)?;
        self.frame.take().ok_or(VisibleInputError::FrameUsed)
    }
}

impl VisibleDeliveredFrame {
    fn physical_region(self) -> Result<PhysicalScreenRect, VisibleInputError> {
        let region = match self.region {
            VisibleCaptureRegion::WholeWindow => self.window,
            VisibleCaptureRegion::Client(bounds) => bounds,
        };
        if !self.window.is_valid()
            || !self.window.encloses(region)
            || !(1..=MAX_DELIVERED_AXIS.min(region.width)).contains(&self.width)
            || !(1..=MAX_DELIVERED_AXIS.min(region.height)).contains(&self.height)
            || (self.width == 1 && region.width != 1)
            || (self.height == 1 && region.height != 1)
        {
            return Err(VisibleInputError::InvalidFrame);
        }
        Ok(region)
    }

    fn map_point(
        self,
        at: VisiblePointerCoordinates,
    ) -> Result<PhysicalScreenPoint, VisibleInputError> {
        let region = self.physical_region()?;
        let (x, y, width, height) = match at {
            VisiblePointerCoordinates::DeliveredPixels {
                x,
                y,
                width,
                height,
            } if (width, height) == (self.width, self.height) => (x, y, width, height),
            VisiblePointerCoordinates::DeliveredPixels { .. } => {
                return Err(VisibleInputError::CoordinateSpaceMismatch);
            }
            VisiblePointerCoordinates::PerMille { x, y } => (x, y, PER_MILLE_AXIS, PER_MILLE_AXIS),
        };
        if x >= width || y >= height {
            return Err(VisibleInputError::PointOutsideFrame);
        }
        // Preserve both ends of each coordinate axis. The region has already
        // been checked, so this endpoint-aligned conversion cannot overflow i32.
        let map_axis = |coordinate: u32, samples: u32, origin: i32, size: u32| {
            i32::try_from(
                i64::from(origin)
                    + i64::from(coordinate) * i64::from(size - 1) / i64::from((samples - 1).max(1)),
            )
            .map_err(|_| VisibleInputError::PointOutsideFrame)
        };
        Ok(PhysicalScreenPoint {
            x: map_axis(x, width, region.x, region.width)?,
            y: map_axis(y, height, region.y, region.height)?,
        })
    }

    fn verify_live(
        self,
        observed: Option<(PhysicalScreenRect, VisibleCaptureRegion)>,
    ) -> Result<(), VisibleInputError> {
        self.physical_region()?;
        (observed == Some((self.window, self.region)))
            .then_some(())
            .ok_or(VisibleInputError::GeometryChanged)
    }

    fn resolve<'a>(
        self,
        input: VisibleInput<'a>,
    ) -> Result<ResolvedVisibleInput<'a>, VisibleInputError> {
        Ok(match input {
            VisibleInput::Move(at) => ResolvedVisibleInput::Move(self.map_point(at)?),
            VisibleInput::Click { at, button, count } if (1..=2).contains(&count) => {
                ResolvedVisibleInput::Click {
                    at: self.map_point(at)?,
                    button,
                    count,
                }
            }
            VisibleInput::Scroll { at, delta } if delta != 0 && (-20..=20).contains(&delta) => {
                ResolvedVisibleInput::Scroll {
                    at: self.map_point(at)?,
                    delta,
                }
            }
            VisibleInput::Text(text)
                if !text.is_empty()
                    && text.chars().take(MAX_INPUT_TEXT_CHARS + 1).count()
                        <= MAX_INPUT_TEXT_CHARS
                    && !text.chars().any(char::is_control) =>
            {
                ResolvedVisibleInput::Text(text)
            }
            VisibleInput::Hotkey(keys) => ResolvedVisibleInput::Hotkey(checked_hotkey(keys)?),
            _ => return Err(VisibleInputError::InvalidAction),
        })
    }
}

fn checked_hotkey(keys: &[&str]) -> Result<Vec<u16>, VisibleInputError> {
    if !(1..=3).contains(&keys.len()) {
        return Err(VisibleInputError::InvalidAction);
    }
    let mut codes = Vec::with_capacity(keys.len());
    for (index, key) in keys.iter().copied().enumerate() {
        let code = match key {
            // Reserve takeover/shell keys, and do not synthesize Alt-based
            // window-manager or menu chords in this candidate.
            "escape" | "esc" | "win" | "lwin" | "rwin" | "windows" | "alt" => {
                return Err(VisibleInputError::ReservedKey);
            }
            "ctrl" => VK_CONTROL.0,
            "shift" => VK_SHIFT.0,
            "enter" => 0x0d,
            "tab" => 0x09,
            "space" => 0x20,
            "backspace" => 0x08,
            "delete" => 0x2e,
            "home" => 0x24,
            "end" => 0x23,
            "page_up" => 0x21,
            "page_down" => 0x22,
            "arrow_left" => 0x25,
            "arrow_up" => 0x26,
            "arrow_right" => 0x27,
            "arrow_down" => 0x28,
            "f1" => 0x70,
            "f2" => 0x71,
            "f3" => 0x72,
            "f4" => 0x73,
            "f5" => 0x74,
            "f6" => 0x75,
            "f7" => 0x76,
            "f8" => 0x77,
            "f9" => 0x78,
            "f10" => 0x79,
            "f11" => 0x7a,
            "f12" => 0x7b,
            _ => match key.as_bytes() {
                [byte @ (b'a'..=b'z' | b'0'..=b'9')] => u16::from(byte.to_ascii_uppercase()),
                _ => return Err(VisibleInputError::InvalidAction),
            },
        };
        let modifier = code == VK_CONTROL.0 || code == VK_SHIFT.0;
        if modifier != (index + 1 < keys.len()) || codes.contains(&code) {
            return Err(VisibleInputError::InvalidAction);
        }
        codes.push(code);
    }
    Ok(codes)
}

pub struct VisibleWindowTarget {
    target_id: String,
    application_name: Option<String>,
    approval_label: String,
    handle: usize,
    process_id: u32,
    thread_id: u32,
    process: OwnedHandle,
}

impl std::fmt::Debug for VisibleWindowTarget {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output
            .debug_struct("VisibleWindowTarget")
            .finish_non_exhaustive()
    }
}

impl VisibleWindowTarget {
    /// Select, but do not focus, the actual foreground window. The host must
    /// bind this exact result to the approval, not repeat selection afterwards.
    pub fn bind_foreground() -> Result<Arc<Self>, VisibleEntryError> {
        let mut pid = 0;
        // SAFETY: read only an opaque HWND and the owner PID, never its contents.
        let handle = unsafe {
            let hwnd = GetForegroundWindow();
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            hwnd.0 as usize
        };
        if handle == 0 || pid == 0 {
            return Err(VisibleEntryError::TargetUnavailable);
        }
        let target = Self::bind(&format!("window:{handle:016x}:{pid}"))?;
        if !target.in_foreground() {
            return Err(VisibleEntryError::TargetNotForeground);
        }
        Ok(target)
    }

    pub fn bind(target_id: &str) -> Result<Arc<Self>, VisibleEntryError> {
        let (handle, process_id) =
            window_identity(target_id).ok_or(VisibleEntryError::NotAnExternalWindow)?;
        if process_id == std::process::id() {
            return Err(VisibleEntryError::NotAnExternalWindow);
        }
        let hwnd = HWND(handle as *mut _);
        let mut observed_pid = 0;
        // SAFETY: the window is only queried as an opaque token, and Windows
        // writes the owner ID to live stack storage.
        let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut observed_pid)) };
        if thread_id == 0 || observed_pid != process_id {
            return Err(VisibleEntryError::TargetUnavailable);
        }
        // SAFETY: a successful OpenProcess returns a new owned handle. Pin
        // that exact process object, not just a recyclable process ID.
        let process = unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                process_id,
            )
            .map_err(|_| VisibleEntryError::TargetUnavailable)?;
            OwnedHandle::from_raw_handle(handle.0)
        };
        let path = query_image(&process).ok_or(VisibleEntryError::TargetUnavailable)?;
        let path = Path::new(&path);
        if !is_external_image(path) {
            return Err(VisibleEntryError::NotAnExternalWindow);
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let application_name =
            (name.len() <= 120 && name.is_ascii() && !name.is_empty()).then(|| name.to_owned());
        let approval_label = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_graphic() || ch == ' ' {
                    ch
                } else {
                    '?'
                }
            })
            .take(120)
            .collect();
        let target = Arc::new(Self {
            target_id: target_id.to_owned(),
            application_name,
            approval_label,
            handle,
            process_id,
            thread_id,
            process,
        });
        if !target.is_live() {
            return Err(VisibleEntryError::TargetUnavailable);
        }
        Ok(target)
    }

    /// Test the original window binding without focusing it or starting any listener.
    pub fn still_bound(&self, target_id: &str) -> bool {
        target_id == self.target_id && self.is_live()
    }

    pub fn target_id(&self) -> &str {
        &self.target_id
    }

    /// A bounded local approval caption; never include the executable path.
    pub fn approval_label(&self) -> &str {
        &self.approval_label
    }

    /// Compare the actual process image basename, never the sanitized caption.
    pub fn matches_application_name(&self, expected: &str) -> bool {
        self.application_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(expected))
            && self.is_live()
    }

    pub fn matches_capture_identity(&self, native_handle: u64, process_id: u32) -> bool {
        usize::try_from(native_handle) == Ok(self.handle)
            && process_id == self.process_id
            && self.is_live()
    }

    fn hwnd(&self) -> HWND {
        HWND(self.handle as *mut _)
    }

    fn is_live(&self) -> bool {
        let hwnd = self.hwnd();
        let mut process_id = 0;
        // SAFETY: the process handle is owned, the HWND is never dereferenced,
        // and the PID out-parameter is live until the synchronous call ends.
        unsafe {
            WaitForSingleObject(HANDLE(self.process.as_raw_handle()), 0) == WAIT_TIMEOUT
                && GetWindowThreadProcessId(hwnd, Some(&mut process_id)) == self.thread_id
                && process_id == self.process_id
                && GetAncestor(hwnd, GA_ROOT) == hwnd
                && IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
        }
    }

    fn in_foreground(&self) -> bool {
        // SAFETY: no target is activated or sent messages by this query.
        unsafe { GetForegroundWindow() == self.hwnd() }
    }

    fn capture_geometry(
        &self,
        expected: VisibleCaptureRegion,
    ) -> Option<(PhysicalScreenRect, VisibleCaptureRegion)> {
        let _dpi = DpiScope::new()?;
        let hwnd = self.hwnd();
        let mut outer = RECT::default();
        // SAFETY: metadata-only calls with a live out-parameter and an opaque HWND.
        unsafe { GetWindowRect(hwnd, &mut outer) }.ok()?;
        let window = PhysicalScreenRect::from_rect(outer)?;
        let region = match expected {
            VisibleCaptureRegion::WholeWindow => VisibleCaptureRegion::WholeWindow,
            VisibleCaptureRegion::Client(_) => {
                let mut client = RECT::default();
                // SAFETY: map both client corners in the same thread DPI context.
                // Do not assume that the client begins at the outer origin.
                unsafe { GetClientRect(hwnd, &mut client) }.ok()?;
                let mut start = POINT {
                    x: client.left,
                    y: client.top,
                };
                let mut end = POINT {
                    x: client.right,
                    y: client.bottom,
                };
                if !unsafe {
                    ClientToScreen(hwnd, &mut start).as_bool()
                        && ClientToScreen(hwnd, &mut end).as_bool()
                } {
                    return None;
                }
                VisibleCaptureRegion::Client(PhysicalScreenRect::from_rect(RECT {
                    left: start.x,
                    top: start.y,
                    right: end.x,
                    bottom: end.y,
                })?)
            }
        };
        Some((window, region))
    }

    fn visible_frame(&self) -> Option<RECT> {
        if !self.is_live() {
            return None;
        }
        let hwnd = self.hwnd();
        let mut frame = RECT::default();
        let mut cloaked: u32 = 0;
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: each output buffer has the exact size required by its
        // attribute. Geometry is read in physical desktop coordinates.
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
            .ok()?;
            if cloaked != 0 {
                return None;
            }
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut frame).cast(),
                size_of::<RECT>() as u32,
            )
            .ok()?;
            let nearest = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
            if nearest.is_invalid() || !GetMonitorInfoW(nearest, &mut monitor).as_bool() {
                return None;
            }
        }
        // An offscreen or spanning target cannot display its entire indicator.
        let bounds = monitor.rcMonitor;
        (frame.left >= bounds.left
            && frame.right <= bounds.right
            && frame.top >= bounds.top
            && frame.bottom <= bounds.bottom
            && strips(frame).is_some())
        .then_some(frame)
    }
}

fn query_image(handle: &OwnedHandle) -> Option<OsString> {
    let mut path = vec![0_u16; 32_768];
    let mut len = path.len() as u32;
    // SAFETY: the handle lives through this call and path has len writable units.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(handle.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    (len != 0 && (len as usize) < path.len()).then(|| OsString::from_wide(&path[..len as usize]))
}

fn is_external_image(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(own_image) = std::env::current_exe().ok() else {
        return false;
    };
    path.is_absolute()
        && !own_image
            .to_string_lossy()
            .eq_ignore_ascii_case(&path.to_string_lossy())
        && ![
            "yichen.exe",
            "yichen-desktop.exe",
            "yichen-remote-client.exe",
            "yichen-maintenance.exe",
            "msedgewebview2.exe",
        ]
        .iter()
        .any(|owned| name.eq_ignore_ascii_case(owned))
}

#[derive(Debug)]
struct Signals {
    epoch: Instant,
    stop: AtomicU8,
    pulse: AtomicU64,
    deadline_ms: AtomicU64,
}

impl Signals {
    fn terminate(&self, why: VisibleStopReason) {
        let _ = self
            .stop
            .compare_exchange(0, why as u8, Ordering::AcqRel, Ordering::Acquire);
    }

    fn reason(&self) -> Option<VisibleStopReason> {
        use VisibleStopReason::*;
        match self.stop.load(Ordering::Acquire) {
            0 => None,
            value if value == TakenOver as u8 => Some(TakenOver),
            value if value == FocusLost as u8 => Some(FocusLost),
            value if value == DesktopUnavailable as u8 => Some(DesktopUnavailable),
            value if value == TargetChanged as u8 => Some(TargetChanged),
            value if value == Revoked as u8 => Some(Revoked),
            value if value == Expired as u8 => Some(Expired),
            value if value == DispatchUncertain as u8 => Some(DispatchUncertain),
            _ => Some(ListenerUnavailable),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64 + 1
    }

    fn lease_remaining(&self, remaining: Duration) -> Result<(), VisibleStopReason> {
        let remaining_ms = remaining.min(MAX_ENTRY_LEASE).as_millis() as u64;
        if self
            .deadline_ms
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |deadline| {
                let now = self.elapsed_ms();
                (self.reason().is_none() && now < deadline && remaining_ms != 0)
                    .then_some(now.saturating_add(remaining_ms))
            })
            .is_err()
        {
            self.terminate(VisibleStopReason::Expired);
        }
        self.reason().map_or(Ok(()), Err)
    }
}

/// An independently monitored foreground entry. Drop or revoke
/// to close it. The caller must not infer dispatch or delivery from entry.
pub struct VisibleControlGuard {
    target: Arc<VisibleWindowTarget>,
    signals: Arc<Signals>,
    frame: RECT,
    input_frame_generation: AtomicU64,
    input_lock: Mutex<()>,
}

impl VisibleControlGuard {
    pub fn enter(target: Arc<VisibleWindowTarget>) -> Result<Self, VisibleEntryError> {
        let signals = Arc::new(Signals {
            epoch: Instant::now(),
            stop: AtomicU8::new(0),
            pulse: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(DEFAULT_ENTRY_LEASE.as_millis() as u64 + 1),
        });
        let (ready, receipt) = sync_channel(1);
        let entry_target = Arc::clone(&target);
        let entry_signals = Arc::clone(&signals);
        thread::Builder::new()
            .name("yichen-visible-control".into())
            .spawn(move || watch(entry_target, entry_signals, ready))
            .map_err(|_| VisibleEntryError::ListenerUnavailable)?;
        match receipt.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(frame)) => Ok(Self {
                target,
                signals,
                frame,
                input_frame_generation: AtomicU64::new(0),
                input_lock: Mutex::new(()),
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                signals.terminate(VisibleStopReason::ListenerUnavailable);
                Err(VisibleEntryError::ListenerUnavailable)
            }
        }
    }

    pub fn revoke(&self) {
        self.signals.terminate(VisibleStopReason::Revoked);
    }

    /// Synchronize the independently checked host grant, initially or after a
    /// proved effect. Merely taking a screenshot or inserting events does not
    /// extend this deadline. A stopped/expired entry can never be revived.
    pub fn set_lease_remaining(&self, remaining: Duration) -> Result<(), VisibleStopReason> {
        self.check()?;
        self.signals.lease_remaining(remaining)
    }

    /// Recheck the OS fences synchronously. Do not rely only on a prior
    /// activation receipt or on the watchdog's last sampled foreground.
    pub fn check(&self) -> Result<(), VisibleStopReason> {
        let signal = &self.signals;
        if let Some(reason) = signal.reason() {
            return Err(reason);
        }
        let pulse = signal.pulse.load(Ordering::Acquire);
        let error =
            if pulse == 0 || signal.elapsed_ms().saturating_sub(pulse) > MAX_HEARTBEAT_AGE_MS {
                Some(VisibleStopReason::ListenerUnavailable)
            } else if let Some(_dpi) = DpiScope::new() {
                check_live(&self.target, &self.frame, signal)
            } else {
                Some(VisibleStopReason::DesktopUnavailable)
            };
        if let Some(reason) = error {
            signal.terminate(reason);
        }
        signal.reason().map_or(Ok(()), Err)
    }

    /// Reserve a fresh native capture for this exact active entry. The host
    /// must still prove the screenshot provenance and current CU authorization.
    pub fn begin_frame_capture(&self) -> Result<VisibleFrameCapture, VisibleInputError> {
        let _input = self.lock_input()?;
        let previous = self
            .input_frame_generation
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |generation| {
                generation.checked_add(1)
            })
            .map_err(|_| VisibleInputError::FrameSuperseded)?;
        self.check().map_err(VisibleInputError::GuardStopped)?;
        Ok(VisibleFrameCapture(InputFrameBinding {
            entry: Arc::downgrade(&self.signals),
            generation: previous + 1,
        }))
    }

    /// Seal only the image actually delivered, scaled without extra crop or
    /// padding. The capture ticket and resulting frame are both single use.
    pub fn bind_delivered_frame(
        &self,
        capture: VisibleFrameCapture,
        receipt: VisibleDeliveredFrame,
    ) -> Result<VisibleInputFrame, VisibleInputError> {
        let _input = self.lock_input()?;
        self.check().map_err(VisibleInputError::GuardStopped)?;
        receipt.verify_live(self.target.capture_geometry(receipt.region))?;
        capture.0.verify(
            &self.signals,
            self.input_frame_generation.load(Ordering::Acquire),
        )?;
        Ok(VisibleInputFrame {
            binding: capture.0,
            frame: Some(receipt),
        })
    }

    fn lock_input(&self) -> Result<std::sync::MutexGuard<'_, ()>, VisibleInputError> {
        self.input_lock
            .try_lock()
            .map_err(|_| VisibleInputError::DispatcherBusy)
    }
}

impl Drop for VisibleControlGuard {
    fn drop(&mut self) {
        self.revoke();
    }
}

fn normal_input_desktop() -> bool {
    let mut receiving = BOOL::default();
    let mut name = [0_u16; 32];
    // SAFETY: GetThreadDesktop returns a borrowed desktop handle. Both
    // outputs are live and their capacities are passed in bytes.
    unsafe {
        if GetSystemMetrics(SM_REMOTESESSION) != 0 || GetSystemMetrics(SM_REMOTECONTROL) != 0 {
            return false;
        }
        let Ok(desktop) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let desktop = HANDLE(desktop.0);
        GetUserObjectInformationW(
            desktop,
            UOI_IO,
            Some((&raw mut receiving).cast()),
            size_of::<BOOL>() as u32,
            None,
        )
        .is_ok()
            && receiving.as_bool()
            && GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                size_of::<[u16; 32]>() as u32,
                None,
            )
            .is_ok()
            && name
                .split(|unit| *unit == 0)
                .next()
                .unwrap_or_default()
                .iter()
                .copied()
                .eq("Default".encode_utf16())
    }
}

fn esc_down() -> bool {
    // SAFETY: this only reads the current key state; a registered WM_HOTKEY
    // separately handles a tap that arrives between synchronous reads.
    unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) < 0 }
}

fn conflicting_input_down() -> bool {
    [
        VK_CONTROL,
        VK_SHIFT,
        VK_MENU,
        VK_LWIN,
        VK_RWIN,
        VK_LBUTTON,
        VK_MBUTTON,
        VK_RBUTTON,
        VK_XBUTTON1,
        VK_XBUTTON2,
    ]
    .into_iter()
    .any(|key| {
        // SAFETY: read key state only; do not release anything the user is pressing.
        unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
    })
}

fn check_live(
    target: &VisibleWindowTarget,
    frame: &RECT,
    signal: &Signals,
) -> Option<VisibleStopReason> {
    if !normal_input_desktop() {
        Some(VisibleStopReason::DesktopUnavailable)
    } else if esc_down() {
        Some(VisibleStopReason::TakenOver)
    } else if !target.in_foreground() {
        Some(VisibleStopReason::FocusLost)
    } else if target.visible_frame().as_ref() != Some(frame) {
        Some(VisibleStopReason::TargetChanged)
    } else if signal.elapsed_ms() >= signal.deadline_ms.load(Ordering::Acquire) {
        Some(VisibleStopReason::Expired)
    } else {
        None
    }
}

fn watch(
    target: Arc<VisibleWindowTarget>,
    signal: Arc<Signals>,
    ready: SyncSender<Result<RECT, VisibleEntryError>>,
) {
    let setup = || {
        let dpi = DpiScope::new().ok_or(VisibleEntryError::DesktopUnavailable)?;
        if !normal_input_desktop() || esc_down() {
            return Err(VisibleEntryError::DesktopUnavailable);
        }
        if !target.in_foreground() {
            return Err(VisibleEntryError::TargetNotForeground);
        }
        let frame = target
            .visible_frame()
            .ok_or(VisibleEntryError::FrameUnavailable)?;
        let overlay = FrameOverlay::create(frame)?;
        let listener = Listeners::register(overlay.windows[0], target.handle, Arc::clone(&signal))?;
        overlay.show()?;
        if signal.reason().is_some()
            || !overlay.is_present()
            || check_live(&target, &frame, &signal).is_some()
        {
            return Err(VisibleEntryError::ListenerUnavailable);
        }
        Ok((dpi, overlay, listener, frame))
    };
    let (_dpi, overlay, _listeners, frame) = match setup() {
        Ok(success) => success,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if let Some(reason) = pump_messages().or_else(|| check_live(&target, &frame, &signal)) {
        signal.terminate(reason);
    }
    // SAFETY: the listener owns the native border and has pumped its first paint.
    if signal.reason().is_none() && unsafe { DwmFlush() }.is_err() {
        signal.terminate(VisibleStopReason::ListenerUnavailable);
    }
    if let Some(reason) = pump_messages().or_else(|| check_live(&target, &frame, &signal)) {
        signal.terminate(reason);
    }
    if signal.reason().is_some() {
        let _ = ready.send(Err(VisibleEntryError::ListenerUnavailable));
        return;
    }
    signal.pulse.store(signal.elapsed_ms(), Ordering::Release);
    if ready.send(Ok(frame)).is_err() {
        return;
    }
    while signal.reason().is_none() {
        if let Some(why) = pump_messages().or_else(|| check_live(&target, &frame, &signal)) {
            signal.terminate(why);
            break;
        }
        if !overlay.is_present() {
            signal.terminate(VisibleStopReason::ListenerUnavailable);
            break;
        }
        signal.pulse.store(signal.elapsed_ms(), Ordering::Release);
        // SAFETY: no handle slice is supplied; wait only on this thread's queue.
        if unsafe { MsgWaitForMultipleObjectsEx(None, POLL_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            signal.terminate(VisibleStopReason::ListenerUnavailable);
        }
    }
}

fn pump_messages() -> Option<VisibleStopReason> {
    let mut message = MSG::default();
    for _ in 0..128 {
        // SAFETY: read only the current listener thread's private queue.
        if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
            return None;
        }
        match message.message {
            WM_HOTKEY if message.wParam.0 == ESC_ID as usize => {
                return Some(VisibleStopReason::TakenOver);
            }
            WM_WTSSESSION_CHANGE => return Some(VisibleStopReason::DesktopUnavailable),
            WM_DISPLAYCHANGE => return Some(VisibleStopReason::TargetChanged),
            WM_QUIT => return Some(VisibleStopReason::ListenerUnavailable),
            // SAFETY: dispatch the dequeued message to our own native window.
            _ => {
                unsafe { DispatchMessageW(&message) };
            }
        }
    }
    // A saturated queue cannot certify that take-over is still responsive.
    Some(VisibleStopReason::ListenerUnavailable)
}

struct DpiScope(DPI_AWARENESS_CONTEXT);
impl DpiScope {
    fn new() -> Option<Self> {
        // SAFETY: process-independent context constants; restore on this thread.
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        (!previous.0.is_null()).then(|| Self(previous))
    }
}
impl Drop for DpiScope {
    fn drop(&mut self) {
        // SAFETY: restore the previous thread context saved by new.
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

thread_local! {
    static FOREGROUND_WATCH: RefCell<Option<(usize, Arc<Signals>)>> = const { RefCell::new(None) };
}

fn stop_listener(why: VisibleStopReason) {
    let _ = FOREGROUND_WATCH.try_with(|watch| {
        if let Ok(watch) = watch.try_borrow() {
            if let Some((_, signal)) = watch.as_ref() {
                signal.terminate(why);
            }
        }
    });
}

unsafe extern "system" fn overlay_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_WTSSESSION_CHANGE => stop_listener(VisibleStopReason::DesktopUnavailable),
        WM_DISPLAYCHANGE => stop_listener(VisibleStopReason::TargetChanged),
        _ => {}
    }
    // SAFETY: parameters come from Windows for this exact thread-owned window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn foreground_notice(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let _ = FOREGROUND_WATCH.try_with(|watch| {
        if let Ok(watch) = watch.try_borrow() {
            if let Some((expected, signal)) = watch.as_ref() {
                if *expected != hwnd.0 as usize {
                    signal.terminate(VisibleStopReason::FocusLost);
                }
            }
        }
    });
}

struct Listeners {
    session_window: HWND,
    escape: bool,
    session: bool,
    foreground: Option<HWINEVENTHOOK>,
}
impl Listeners {
    fn register(
        session_window: HWND,
        target: usize,
        signal: Arc<Signals>,
    ) -> Result<Self, VisibleEntryError> {
        let fail = |_| VisibleEntryError::ListenerUnavailable;
        let mut listener = Self {
            session_window,
            escape: false,
            session: false,
            foreground: None,
        };
        // SAFETY: registrations live on the creating thread, the HWND belongs
        // to it, and the WinEvent callback is static and out of context.
        unsafe {
            RegisterHotKey(None, ESC_ID, MOD_NOREPEAT, u32::from(VK_ESCAPE.0)).map_err(fail)?;
            listener.escape = true;
            WTSRegisterSessionNotification(session_window, NOTIFY_FOR_THIS_SESSION)
                .map_err(fail)?;
            listener.session = true;
            let hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_notice),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if hook.is_invalid() {
                return Err(VisibleEntryError::ListenerUnavailable);
            }
            listener.foreground = Some(hook);
        }
        FOREGROUND_WATCH.with(|value| *value.borrow_mut() = Some((target, signal)));
        Ok(listener)
    }
}
impl Drop for Listeners {
    fn drop(&mut self) {
        // SAFETY: all registrations are unregistered on their owning thread.
        unsafe {
            if let Some(hook) = self.foreground.take() {
                let _ = UnhookWinEvent(hook);
            }
            if self.session {
                let _ = WTSUnRegisterSessionNotification(self.session_window);
            }
            if self.escape {
                let _ = UnregisterHotKey(None, ESC_ID);
            }
        }
        let _ = FOREGROUND_WATCH.try_with(|value| *value.borrow_mut() = None);
    }
}

fn strips(rect: RECT) -> Option<[RECT; 4]> {
    let RECT {
        left,
        top,
        right,
        bottom,
    } = rect;
    if right.checked_sub(left)? < 96 || bottom.checked_sub(top)? < 64 {
        return None;
    }
    let below_top = top.checked_add(FRAME_WIDTH)?;
    let above_bottom = bottom.checked_sub(FRAME_WIDTH)?;
    Some([
        RECT {
            left,
            top,
            right,
            bottom: below_top,
        },
        RECT {
            left,
            top: above_bottom,
            right,
            bottom,
        },
        RECT {
            left,
            top: below_top,
            right: left.checked_add(FRAME_WIDTH)?,
            bottom: above_bottom,
        },
        RECT {
            left: right.checked_sub(FRAME_WIDTH)?,
            top: below_top,
            right,
            bottom: above_bottom,
        },
    ])
}

struct FrameOverlay {
    instance: HINSTANCE,
    background: HBRUSH,
    class_registered: bool,
    windows: Vec<HWND>,
    bounds: [RECT; 4],
}
impl FrameOverlay {
    fn create(target: RECT) -> Result<Self, VisibleEntryError> {
        let bounds = strips(target).ok_or(VisibleEntryError::FrameUnavailable)?;
        // SAFETY: borrow the executable module and create a class brush on
        // this thread. FrameOverlay drops partial registrations on failure.
        let instance = HINSTANCE(
            unsafe { GetModuleHandleW(PCWSTR::null()) }
                .map_err(|_| VisibleEntryError::FrameUnavailable)?
                .0,
        );
        let background = unsafe { CreateSolidBrush(FRAME_BLUE) };
        if background.is_invalid() {
            return Err(VisibleEntryError::FrameUnavailable);
        }
        let mut frames = Self {
            instance,
            background,
            class_registered: false,
            windows: Vec::with_capacity(4),
            bounds,
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(overlay_window_proc),
            hInstance: instance,
            hbrBackground: background,
            lpszClassName: FRAME_CLASS,
            ..Default::default()
        };
        // SAFETY: the class descriptor is live for registration and its WNDPROC and name are static.
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(VisibleEntryError::FrameUnavailable);
        }
        frames.class_registered = true;
        let no_interaction =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        for rect in frames.bounds {
            // SAFETY: create hidden, disabled, non-activating, pointer-transparent windows owned here.
            let hwnd = unsafe {
                CreateWindowExW(
                    no_interaction,
                    FRAME_CLASS,
                    PCWSTR::null(),
                    WS_POPUP | WS_DISABLED,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .map_err(|_| VisibleEntryError::FrameUnavailable)?;
            frames.windows.push(hwnd);
            // SAFETY: only the local overlay window is modified.
            unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) }
                .map_err(|_| VisibleEntryError::FrameUnavailable)?;
        }
        Ok(frames)
    }

    fn show(&self) -> Result<(), VisibleEntryError> {
        for (hwnd, rect) in self.windows.iter().zip(self.bounds) {
            // SAFETY: only raise our disabled overlay, not the target HWND. Do not take focus.
            unsafe {
                SetWindowPos(
                    *hwnd,
                    Some(HWND_TOPMOST),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .map_err(|_| VisibleEntryError::FrameUnavailable)?;
        }
        Ok(())
    }

    fn is_present(&self) -> bool {
        self.windows.len() == self.bounds.len()
            && self
                .windows
                .iter()
                .zip(self.bounds)
                .all(|(hwnd, expected)| {
                    let mut rect = RECT::default();
                    // SAFETY: only metadata on our live overlay handles is read.
                    (unsafe {
                        IsWindowVisible(*hwnd).as_bool() && GetWindowRect(*hwnd, &mut rect).is_ok()
                    }) && rect == expected
                })
    }
}
impl Drop for FrameOverlay {
    fn drop(&mut self) {
        // SAFETY: all windows and the class are owned by the current thread.
        unsafe {
            for hwnd in self.windows.drain(..) {
                let _ = DestroyWindow(hwnd);
            }
            if self.class_registered {
                // The system deletes the assigned brush when unregistering the class.
                let _ = UnregisterClassW(FRAME_CLASS, Some(self.instance));
            } else {
                let _ = DeleteObject(self.background.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivered_client() -> VisibleDeliveredFrame {
        VisibleDeliveredFrame {
            window: PhysicalScreenRect {
                x: -1920,
                y: -200,
                width: 1200,
                height: 780,
            },
            region: VisibleCaptureRegion::Client(PhysicalScreenRect {
                x: -1908,
                y: -162,
                width: 1152,
                height: 720,
            }),
            width: 576,
            height: 360,
        }
    }

    fn signals() -> Arc<Signals> {
        Arc::new(Signals {
            epoch: Instant::now(),
            stop: AtomicU8::new(0),
            pulse: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(DEFAULT_ENTRY_LEASE.as_millis() as u64 + 1),
        })
    }

    #[test]
    fn computer_use_frame_stays_inside_negative_origin_window() {
        let target = RECT {
            left: -300,
            top: -50,
            right: -100,
            bottom: 100,
        };
        let frame = strips(target).expect("frame");
        assert_eq!(frame[0].left, target.left);
        assert_eq!(frame[1].bottom, target.bottom);
        assert_eq!(frame[2].right - frame[2].left, FRAME_WIDTH);
        assert_eq!(frame[3].right, target.right);
        assert!(
            strips(RECT {
                right: 1,
                bottom: 1,
                ..Default::default()
            })
            .is_none()
        );
        assert!(
            strips(RECT {
                left: i32::MIN,
                right: i32::MAX,
                ..target
            })
            .is_none()
        );
    }

    #[test]
    fn computer_use_takeover_is_terminal_and_first_reason_wins() {
        let signals = signals();
        assert_eq!(signals.reason(), None);
        signals.terminate(VisibleStopReason::TakenOver);
        signals.terminate(VisibleStopReason::Revoked);
        assert_eq!(signals.reason(), Some(VisibleStopReason::TakenOver));
    }

    #[test]
    fn computer_use_lease_update_cannot_revive_stop_or_expiry() {
        let active = signals();
        assert_eq!(active.lease_remaining(Duration::from_secs(60)), Ok(()));
        active.terminate(VisibleStopReason::Revoked);
        assert_eq!(
            active.lease_remaining(MAX_ENTRY_LEASE),
            Err(VisibleStopReason::Revoked)
        );

        let expired = signals();
        expired.deadline_ms.store(0, Ordering::Release);
        assert_eq!(
            expired.lease_remaining(MAX_ENTRY_LEASE),
            Err(VisibleStopReason::Expired)
        );
    }

    #[test]
    fn computer_use_delivered_pixels_and_per_mille_map_signed_client_offsets() {
        let frame = delivered_client();
        let pixels = |x, y| VisiblePointerCoordinates::DeliveredPixels {
            x,
            y,
            width: frame.width,
            height: frame.height,
        };
        assert_eq!(
            frame.map_point(pixels(0, 0)),
            Ok(PhysicalScreenPoint { x: -1908, y: -162 })
        );
        assert_eq!(
            frame.map_point(pixels(575, 359)),
            Ok(PhysicalScreenPoint { x: -757, y: 557 })
        );
        assert_eq!(
            frame.map_point(VisiblePointerCoordinates::PerMille { x: 999, y: 999 }),
            frame.map_point(pixels(575, 359))
        );
        assert_eq!(
            frame.map_point(VisiblePointerCoordinates::DeliveredPixels {
                x: 575,
                y: 359,
                width: 1000,
                height: 1000,
            }),
            Err(VisibleInputError::CoordinateSpaceMismatch)
        );
        assert_eq!(
            frame.map_point(pixels(576, 359)),
            Err(VisibleInputError::PointOutsideFrame)
        );
        assert_eq!(
            frame.map_point(VisiblePointerCoordinates::PerMille { x: 0, y: 1000 }),
            Err(VisibleInputError::PointOutsideFrame)
        );
    }

    #[test]
    fn computer_use_frame_rejects_ambiguous_regions_and_shifted_geometry() {
        let frame = delivered_client();
        let VisibleCaptureRegion::Client(client) = frame.region else {
            panic!("client fixture");
        };
        assert_eq!(
            frame.verify_live(Some((frame.window, frame.region))),
            Ok(())
        );
        for live in [
            None,
            Some((
                PhysicalScreenRect {
                    x: frame.window.x + 1,
                    ..frame.window
                },
                frame.region,
            )),
            Some((
                frame.window,
                VisibleCaptureRegion::Client(PhysicalScreenRect {
                    y: client.y + 1,
                    ..client
                }),
            )),
            Some((frame.window, VisibleCaptureRegion::WholeWindow)),
        ] {
            assert_eq!(
                frame.verify_live(live),
                Err(VisibleInputError::GeometryChanged)
            );
        }
        for invalid in [
            VisibleDeliveredFrame {
                region: VisibleCaptureRegion::Client(PhysicalScreenRect {
                    x: frame.window.x - 1,
                    ..client
                }),
                ..frame
            },
            VisibleDeliveredFrame {
                window: PhysicalScreenRect {
                    x: i32::MAX,
                    ..frame.window
                },
                ..frame
            },
            VisibleDeliveredFrame {
                width: client.width + 1,
                ..frame
            },
            VisibleDeliveredFrame { width: 1, ..frame },
            VisibleDeliveredFrame { height: 0, ..frame },
        ] {
            assert_eq!(
                invalid.physical_region(),
                Err(VisibleInputError::InvalidFrame)
            );
        }
    }

    #[test]
    fn computer_use_frame_belongs_to_one_entry_and_one_attempt() {
        let entry = signals();
        let other = signals();
        let frame = delivered_client();
        let mut pending = VisibleInputFrame {
            binding: InputFrameBinding {
                entry: Arc::downgrade(&entry),
                generation: 3,
            },
            frame: Some(frame),
        };
        assert_eq!(pending.take(&other, 3), Err(VisibleInputError::WrongEntry));
        assert_eq!(
            pending.take(&entry, 4),
            Err(VisibleInputError::FrameSuperseded)
        );
        let consumed = pending
            .take(&entry, 3)
            .expect("only the active frame can be prepared");
        assert_eq!(
            consumed.verify_live(None),
            Err(VisibleInputError::GeometryChanged)
        );
        assert_eq!(pending.take(&entry, 3), Err(VisibleInputError::FrameUsed));
    }

    #[test]
    fn computer_use_action_bounds_reserve_takeover_and_shell_keys() {
        let frame = delivered_client();
        let at = VisiblePointerCoordinates::PerMille { x: 0, y: 0 };
        assert!(matches!(
            frame.resolve(VisibleInput::Click {
                at,
                button: VisibleMouseButton::Left,
                count: 2
            }),
            Ok(ResolvedVisibleInput::Click {
                at: PhysicalScreenPoint { x: -1908, y: -162 },
                ..
            })
        ));
        assert_eq!(
            frame
                .resolve(VisibleInput::Click {
                    at,
                    button: VisibleMouseButton::Left,
                    count: 3
                })
                .err(),
            Some(VisibleInputError::InvalidAction)
        );
        for delta in [0, 21, -21, i32::MIN] {
            assert_eq!(
                frame.resolve(VisibleInput::Scroll { at, delta }).err(),
                Some(VisibleInputError::InvalidAction)
            );
        }
        assert!(matches!(
            frame.resolve(VisibleInput::Scroll { at, delta: -20 }),
            Ok(ResolvedVisibleInput::Scroll { .. })
        ));
        for text in [
            "",
            "\u{1b}",
            "bad\ntext",
            "zero\0",
            &"x".repeat(MAX_INPUT_TEXT_CHARS + 1),
        ] {
            assert_eq!(
                frame.resolve(VisibleInput::Text(text)).err(),
                Some(VisibleInputError::InvalidAction)
            );
        }
        assert!(matches!(
            frame.resolve(VisibleInput::Text("\u{4f60}\u{597d}")),
            Ok(ResolvedVisibleInput::Text(_))
        ));
        assert_eq!(
            checked_hotkey(&["ctrl", "shift", "t"]),
            Ok(vec![VK_CONTROL.0, VK_SHIFT.0, 0x54])
        );
        for keys in [
            &["escape"][..],
            &["win", "r"],
            &["alt", "tab"],
            &["alt", "f4"],
            &["ctrl", "shift", "esc"],
        ] {
            assert_eq!(checked_hotkey(keys), Err(VisibleInputError::ReservedKey));
        }
        for keys in [
            &["ctrl"][..],
            &["a", "b"],
            &["shift", "shift", "x"],
            &["ctrl", "f01"],
        ] {
            assert_eq!(checked_hotkey(keys), Err(VisibleInputError::InvalidAction));
        }
    }
}
