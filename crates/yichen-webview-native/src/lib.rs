//! Audited Windows boundary for WebView2 execution plus child and top-level HWND regions.
//!
//! No raw handle or COM pointer crosses the public API. Callers must continue to
//! serialize operations through Tauri's main-thread `with_webview` callback.

#[cfg(windows)]
pub mod runtime;
#[cfg(windows)]
pub mod browser_profile;
#[cfg(windows)]
pub mod computer_use;
#[cfg(windows)]
pub mod system_proxy;
#[cfg(windows)]
pub mod save_dialog;
mod vision_capture_target;

pub use vision_capture_target::{VisionCaptureTargetError, validate_vision_capture_target};
#[cfg(windows)]
pub use vision_capture_target::{VisionDisplayCaptureIdentity, bind_vision_display_capture_target};

/// Show a startup error even when no Tauri or WebView runtime can be started.
#[cfg(windows)]
pub fn show_native_startup_error(title: &str, message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::PCWSTR;

    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    // SAFETY: both buffers are NUL-terminated and alive for the synchronous call.
    let _ = unsafe { MessageBoxW(None, PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR) };
}

pub const MAX_CLIP_REGIONS: usize = 256;
const MAX_VISIBLE_WINDOW_RECTS: usize = 24;
const MAX_ENUMERATED_WINDOWS: usize = 256;
const MAX_WINDOW_ENUMERATION_TIME: std::time::Duration = std::time::Duration::from_millis(12);
const MAX_DESKTOP_COORDINATE: i32 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleWindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipRegion {
    surface_width: u32,
    surface_height: u32,
    visible_rects: Vec<ClipRect>,
}

impl ClipRegion {
    pub fn new(
        surface_width: u32,
        surface_height: u32,
        visible_rects: Vec<ClipRect>,
    ) -> Result<Self, NativeWebviewError> {
        if surface_width == 0 || surface_height == 0 || visible_rects.len() > MAX_CLIP_REGIONS {
            return Err(NativeWebviewError::InvalidClipRegion);
        }
        if surface_width > i32::MAX as u32 || surface_height > i32::MAX as u32 {
            return Err(NativeWebviewError::InvalidClipRegion);
        }
        for rect in &visible_rects {
            if rect.width == 0 || rect.height == 0 {
                return Err(NativeWebviewError::InvalidClipRegion);
            }
            let right = rect
                .x
                .checked_add(rect.width)
                .ok_or(NativeWebviewError::InvalidClipRegion)?;
            let bottom = rect
                .y
                .checked_add(rect.height)
                .ok_or(NativeWebviewError::InvalidClipRegion)?;
            if right > surface_width || bottom > surface_height {
                return Err(NativeWebviewError::InvalidClipRegion);
            }
        }
        Ok(Self {
            surface_width,
            surface_height,
            visible_rects,
        })
    }

    pub fn is_full_surface(&self) -> bool {
        self.visible_rects.as_slice()
            == [ClipRect {
                x: 0,
                y: 0,
                width: self.surface_width,
                height: self.surface_height,
            }]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeWebviewError {
    UnsupportedPlatform,
    InvalidClipRegion,
    WindowHandleUnavailable,
    InvalidTopLevelWindow,
    ForeignWindow,
    WrongWindowThread,
    WindowBoundsUnavailable,
    ControllerUnavailable,
    ControllerBoundsUnavailable,
    InvalidContainerWindow,
    ForeignContainerWindow,
    RegionCreateFailed,
    RegionCombineFailed,
    RegionApplyFailed,
    SuspendUnavailable,
    SuspendStartFailed,
    ResumeFailed,
    ExecutionStateUnavailable,
    CaptureStreamUnavailable,
    CaptureStartFailed,
    CaptureScaleUnavailable,
    RequestGuardInstallFailed,
    LifecycleGuardInstallFailed,
    ComponentRealmGuardInstallFailed,
    ComponentRealmReplyFailed,
    ComponentRealmNetworkIsolationFailed,
    ComponentRealmConnectionPolicyUnsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainWebviewLifecycle {
    NavigationStarted,
    NavigationCompleted { success: bool },
    ProcessFailed,
    RendererUnresponsive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentRealmEvent {
    DocumentSourceDenied,
    ProcessFailed,
    RendererUnresponsive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendCompletion {
    Suspended,
    Deferred,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeOutcome {
    AlreadyRunning,
    Resumed,
}

fn scale_floor(value: u32, physical_extent: u32, logical_extent: u32) -> i32 {
    ((u64::from(value) * u64::from(physical_extent)) / u64::from(logical_extent)) as i32
}

fn scale_ceil(value: u32, physical_extent: u32, logical_extent: u32) -> i32 {
    let numerator = u64::from(value) * u64::from(physical_extent);
    numerator.div_ceil(u64::from(logical_extent)) as i32
}

#[cfg(windows)]
mod windows_native {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{
        ffi::{OsStr, c_void},
        os::windows::ffi::OsStrExt,
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, ICoreWebView2_3, ICoreWebView2Controller,
    };
    use webview2_com::{CapturePreviewCompletedHandler, TrySuspendCompletedHandler};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, ERROR, HGDIOBJ, HRGN, RGN_OR, SetWindowRgn,
    };
    use windows::Win32::System::Com::{IStream, STGM_CREATE, STGM_SHARE_DENY_WRITE, STGM_WRITE};
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GA_ROOT, GWL_STYLE, GetAncestor, GetClientRect, GetParent, GetWindowLongW,
        GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_HIDE, SW_SHOW,
        ShowWindow, WS_CHILD, WS_VISIBLE,
    };
    use windows::core::{BOOL, Interface, PCWSTR};

    use super::{
        ClipRegion, MAX_DESKTOP_COORDINATE, MAX_ENUMERATED_WINDOWS, MAX_VISIBLE_WINDOW_RECTS,
        MAX_WINDOW_ENUMERATION_TIME, NativeWebviewError, ResumeOutcome, SuspendCompletion,
        VisibleWindowRect, scale_ceil, scale_floor,
    };

    mod browser_request_guard;
    pub use browser_request_guard::install_web_resource_request_guard;
    pub(super) mod conversation_desktop_targets;
    pub(super) mod local_document_guard;
    mod main_webview_lifecycle;
    pub use main_webview_lifecycle::install_main_webview_lifecycle_guard;
    mod browser_environment_exit;
    pub use browser_environment_exit::{
        BrowserEnvironmentExitObservation, observe_browser_environment_exit,
    };
    mod offline_capture_rasterization;
    pub use offline_capture_rasterization::{
        OFFLINE_CAPTURE_SCALE, configure_offline_capture_rasterization,
    };
    mod component_realm_guard;
    pub use component_realm_guard::{check_project_page_loaded, install_component_realm_guard, install_project_page_realm_guard,
        post_component_realm_json, verify_project_page_inputs, verify_project_page_profile};
    mod component_realm_connection_policy;
    pub use component_realm_connection_policy::{
        ComponentRealmConnectionPolicyVerified, verify_component_realm_connection_policy,
    };

    struct VisibleWindowEnumeration {
        process_id: u32,
        visited: usize,
        deadline: Instant,
        rects: Vec<VisibleWindowRect>,
    }

    #[derive(Debug)]
    struct OwnedKernelHandle(isize);

    impl Drop for OwnedKernelHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: this wrapper exclusively owns the live kernel handle.
                let _ = unsafe { NativeCloseHandle(self.0) };
                self.0 = 0;
            }
        }
    }

    #[derive(Debug)]
    pub struct NamedInstallationInstance {
        _mutex: OwnedKernelHandle,
        activation_event: OwnedKernelHandle,
    }

    #[derive(Debug)]
    pub enum NamedInstallationInstanceAcquire {
        Primary(NamedInstallationInstance),
        Existing,
    }

    impl NamedInstallationInstance {
        pub fn acquire(
            mutex_name: &str,
            activation_name: &str,
            signal_existing: bool,
        ) -> Result<NamedInstallationInstanceAcquire, &'static str> {
            let mutex_name = wide_null(OsStr::new(mutex_name));
            let activation_name = wide_null(OsStr::new(activation_name));
            // Create and retain the activation event before publishing the
            // mutex. A secondary can therefore never observe the mutex while
            // the eventual primary has no event handle to retain its signal.
            // SAFETY: the name is a live, NUL-terminated UTF-16 buffer and null
            // security attributes request the process default descriptor.
            let activation_event =
                unsafe { NativeCreateEventW(std::ptr::null(), 0, 0, activation_name.as_ptr()) };
            if activation_event == 0 {
                return Err("named_instance_event_unavailable");
            }
            let activation_event = OwnedKernelHandle(activation_event);
            // SAFETY: same lifetime and security reasoning as the event call.
            let mutex = unsafe { NativeCreateMutexW(std::ptr::null(), 1, mutex_name.as_ptr()) };
            if mutex == 0 {
                return Err("named_instance_mutex_unavailable");
            }
            // SAFETY: GetLastError has no memory preconditions and must be read
            // immediately after CreateMutexW to distinguish an existing object.
            let already_exists = unsafe { NativeGetLastError() } == ERROR_ALREADY_EXISTS;
            let mutex = OwnedKernelHandle(mutex);
            if already_exists {
                if signal_existing {
                    // SAFETY: activation_event owns a live event handle.
                    if unsafe { NativeSetEvent(activation_event.0) } == 0 {
                        return Err("named_instance_signal_failed");
                    }
                }
                return Ok(NamedInstallationInstanceAcquire::Existing);
            }
            Ok(NamedInstallationInstanceAcquire::Primary(Self {
                _mutex: mutex,
                activation_event,
            }))
        }

        pub fn wait_for_activation(&self, timeout: Duration) -> Result<bool, &'static str> {
            let timeout_ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: activation_event owns a live waitable event handle.
            match unsafe { NativeWaitForSingleObject(self.activation_event.0, timeout_ms) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err("named_instance_wait_failed"),
            }
        }
    }

    pub fn durable_move(source: &Path, target: &Path, replace: bool) -> std::io::Result<()> {
        let source = wide_null(source.as_os_str());
        let target = wide_null(target.as_os_str());
        let flags = MOVEFILE_WRITE_THROUGH
            | if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                0
            };
        // SAFETY: both paths are live, NUL-terminated UTF-16 buffers for the
        // duration of the synchronous call.
        if unsafe { NativeMoveFileExW(source.as_ptr(), target.as_ptr(), flags) } == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn filesystem_name(path: &Path) -> std::io::Result<String> {
        let existing = path
            .ancestors()
            .find(|candidate| candidate.exists())
            .map(PathBuf::from)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
        let path = wide_null(existing.as_os_str());
        let mut volume_path = vec![0_u16; 512];
        // SAFETY: output points to a writable buffer of the supplied length;
        // input is a live NUL-terminated UTF-16 path.
        if unsafe {
            NativeGetVolumePathNameW(
                path.as_ptr(),
                volume_path.as_mut_ptr(),
                volume_path.len() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let mut filesystem = vec![0_u16; 64];
        // SAFETY: unused optional buffers are null and filesystem is writable
        // for exactly the supplied number of UTF-16 code units.
        if unsafe {
            NativeGetVolumeInformationW(
                volume_path.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let length = filesystem
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(filesystem.len());
        Ok(String::from_utf16_lossy(&filesystem[..length]))
    }

    fn wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "CreateMutexW"]
        fn NativeCreateMutexW(
            attributes: *const c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> isize;
        #[link_name = "CreateEventW"]
        fn NativeCreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> isize;
        #[link_name = "SetEvent"]
        fn NativeSetEvent(event: isize) -> i32;
        #[link_name = "WaitForSingleObject"]
        fn NativeWaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
        #[link_name = "CloseHandle"]
        fn NativeCloseHandle(handle: isize) -> i32;
        #[link_name = "GetLastError"]
        fn NativeGetLastError() -> u32;
        #[link_name = "MoveFileExW"]
        fn NativeMoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
        #[link_name = "GetVolumePathNameW"]
        fn NativeGetVolumePathNameW(
            file_name: *const u16,
            volume_path_name: *mut u16,
            buffer_length: u32,
        ) -> i32;
        #[link_name = "GetVolumeInformationW"]
        fn NativeGetVolumeInformationW(
            root_path_name: *const u16,
            volume_name_buffer: *mut u16,
            volume_name_size: u32,
            volume_serial_number: *mut u32,
            maximum_component_length: *mut u32,
            file_system_flags: *mut u32,
            file_system_name_buffer: *mut u16,
            file_system_name_size: u32,
        ) -> i32;
    }

    pub fn primary_mouse_button_pressed() -> bool {
        // SAFETY: `GetAsyncKeyState` reads process-independent input state and
        // does not dereference caller memory. The high bit means currently down.
        unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 }
    }

    unsafe extern "system" fn collect_visible_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `enumerate_visible_top_level_windows` passes the address of a
        // live stack context and `EnumWindows` invokes callbacks synchronously.
        let context = unsafe { &mut *(lparam.0 as *mut VisibleWindowEnumeration) };
        if context.visited >= MAX_ENUMERATED_WINDOWS
            || context.rects.len() >= MAX_VISIBLE_WINDOW_RECTS
            || Instant::now() >= context.deadline
        {
            return BOOL::from(false);
        }
        context.visited += 1;

        // SAFETY: `hwnd` is supplied by the synchronous `EnumWindows` walk.
        // These APIs query cached window state and do not send a message to the
        // target process, so a hung foreign window cannot hold this callback.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
            return BOOL::from(true);
        }

        let mut process_id = 0_u32;
        // SAFETY: `hwnd` came from `EnumWindows`; the out pointer is valid for
        // the duration of this call.
        let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
        if thread_id == 0 || process_id == 0 || process_id == context.process_id {
            return BOOL::from(true);
        }

        let mut rect = RECT::default();
        // SAFETY: `hwnd` came from `EnumWindows` and `rect` is a live
        // out-parameter. `GetWindowRect` reads system-managed window metadata.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return BOOL::from(true);
        }
        let Some(width) = rect.right.checked_sub(rect.left) else {
            return BOOL::from(true);
        };
        let Some(height) = rect.bottom.checked_sub(rect.top) else {
            return BOOL::from(true);
        };
        if width < 96
            || height < 64
            || width > MAX_DESKTOP_COORDINATE
            || height > MAX_DESKTOP_COORDINATE
            || !(-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&rect.left)
            || !(-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&rect.top)
        {
            return BOOL::from(true);
        }

        context.rects.push(VisibleWindowRect {
            x: rect.left,
            y: rect.top,
            width: width as u32,
            height: height as u32,
        });
        BOOL::from(true)
    }

    pub fn enumerate_visible_top_level_windows() -> Vec<VisibleWindowRect> {
        // SAFETY: this call has no arguments and only reads the current process id.
        let process_id = unsafe { GetCurrentProcessId() };
        let mut context = VisibleWindowEnumeration {
            process_id,
            visited: 0,
            deadline: Instant::now() + MAX_WINDOW_ENUMERATION_TIME,
            rects: Vec::with_capacity(MAX_VISIBLE_WINDOW_RECTS),
        };
        // SAFETY: the callback and context remain live for the entire synchronous
        // enumeration. Returning false at a bound intentionally stops the walk;
        // a resulting Win32 error is irrelevant because partial results are valid.
        let _ = unsafe {
            EnumWindows(
                Some(collect_visible_window),
                LPARAM((&raw mut context) as isize),
            )
        };
        context.rects
    }

    pub fn apply_clip_region(
        controller: &ICoreWebView2Controller,
        clip: &ClipRegion,
    ) -> Result<(), NativeWebviewError> {
        let hwnd = validated_container_window(controller)?;
        if clip.is_full_surface() {
            return clear_region(hwnd);
        }
        let (physical_width, physical_height) = container_client_size(hwnd)?;
        apply_region(hwnd, physical_width, physical_height, clip)
    }

    /// Changes an embedded browser's Wry container and controller visibility
    /// on the owning UI thread, without reentering a Tauri WebView dispatcher.
    pub fn set_child_surface_visible(
        controller: &ICoreWebView2Controller,
        visible: bool,
    ) -> Result<(), NativeWebviewError> {
        let hwnd = validated_container_window(controller)?;
        // SAFETY: the controller supplied a live process-local HWND. Refuse
        // top-level windows (even owned ones) and cross-thread window calls.
        unsafe {
            if GetAncestor(hwnd, GA_ROOT) == hwnd {
                return Err(NativeWebviewError::InvalidContainerWindow);
            }
            if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() {
                return Err(NativeWebviewError::WrongWindowThread);
            }
            // Wry changes both the wrapper HWND and the controller. Keep the
            // wrapper hidden if the controller cannot accept the change.
            let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
            if controller.SetIsVisible(visible).is_err() {
                let _ = ShowWindow(hwnd, SW_HIDE);
                return Err(NativeWebviewError::ControllerUnavailable);
            }
        }
        Ok(())
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ChildSurfaceVisibility {
        pub controller_visible: bool,
        pub hwnd_style_visible: bool,
        pub hwnd_visible: bool,
    }

    /// Read both the child container's own visibility and its ancestor-aware state.
    pub fn child_surface_visibility(
        controller: &ICoreWebView2Controller,
    ) -> Result<ChildSurfaceVisibility, NativeWebviewError> {
        let hwnd = validated_container_window(controller)?;
        let mut controller_visible = BOOL::default();
        // SAFETY: the controller supplied a live process-local HWND and the
        // COM out-parameter is live for this synchronous, read-only query.
        unsafe {
            if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() {
                return Err(NativeWebviewError::WrongWindowThread);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_CHILD.0 == 0 || GetAncestor(hwnd, GA_ROOT) == hwnd {
                return Err(NativeWebviewError::InvalidContainerWindow);
            }
            controller
                .IsVisible(&mut controller_visible)
                .map_err(|_| NativeWebviewError::ControllerUnavailable)?;
            Ok(ChildSurfaceVisibility {
                controller_visible: controller_visible.as_bool(),
                hwnd_style_visible: style & WS_VISIBLE.0 != 0,
                hwnd_visible: IsWindowVisible(hwnd).as_bool(),
            })
        }
    }

    /// Applies a visual and input region to a frameless top-level native window.
    ///
    /// Callers must invoke this on the window's owning UI thread. This API stays
    /// separate from `apply_clip_region`, which intentionally targets only the
    /// WebView2 child container used by embedded browser surfaces.
    pub fn apply_window_clip_region(
        window: &(impl HasWindowHandle + ?Sized),
        clip: &ClipRegion,
    ) -> Result<(), NativeWebviewError> {
        let hwnd = validated_top_level_window(window)?;
        if clip.is_full_surface() {
            return clear_region(hwnd);
        }
        let (physical_width, physical_height) = top_level_window_size(hwnd)?;
        apply_region(hwnd, physical_width, physical_height, clip)
    }

    fn apply_region(
        hwnd: HWND,
        physical_width: u32,
        physical_height: u32,
        clip: &ClipRegion,
    ) -> Result<(), NativeWebviewError> {
        // SAFETY: coordinates were bounded to positive i32-compatible client coordinates.
        let destination = unsafe { CreateRectRgn(0, 0, 0, 0) };
        if destination.0.is_null() {
            return Err(NativeWebviewError::RegionCreateFailed);
        }

        for rect in &clip.visible_rects {
            let right = rect.x + rect.width;
            let bottom = rect.y + rect.height;
            let physical_left = scale_floor(rect.x, physical_width, clip.surface_width);
            let physical_top = scale_floor(rect.y, physical_height, clip.surface_height);
            let physical_right = scale_ceil(right, physical_width, clip.surface_width);
            let physical_bottom = scale_ceil(bottom, physical_height, clip.surface_height);
            // SAFETY: all coordinates were checked by `ClipRegion::new`.
            let source = unsafe {
                CreateRectRgn(physical_left, physical_top, physical_right, physical_bottom)
            };
            if source.0.is_null() {
                delete_region(destination);
                return Err(NativeWebviewError::RegionCreateFailed);
            }
            // SAFETY: both regions are live GDI regions created in this function.
            let combined =
                unsafe { CombineRgn(Some(destination), Some(destination), Some(source), RGN_OR) };
            delete_region(source);
            if combined.0 == ERROR {
                delete_region(destination);
                return Err(NativeWebviewError::RegionCombineFailed);
            }
        }

        // SAFETY: `destination` is a valid region and `hwnd` was validated above. On
        // success Windows owns the region; on failure this function deletes it.
        if unsafe { SetWindowRgn(hwnd, Some(destination), true) } == 0 {
            delete_region(destination);
            return Err(NativeWebviewError::RegionApplyFailed);
        }
        Ok(())
    }

    fn clear_region(hwnd: HWND) -> Result<(), NativeWebviewError> {
        // SAFETY: `hwnd` is validated as a live HWND owned by this process.
        (unsafe { SetWindowRgn(hwnd, None, true) } != 0)
            .then_some(())
            .ok_or(NativeWebviewError::RegionApplyFailed)
    }

    pub fn request_suspend(
        controller: &ICoreWebView2Controller,
        completion: impl FnOnce(SuspendCompletion) + 'static,
    ) -> Result<(), NativeWebviewError> {
        let core = core_webview(controller)?;
        let handler = TrySuspendCompletedHandler::create(Box::new(move |result, suspended| {
            let outcome = if result.is_err() {
                SuspendCompletion::Failed
            } else if suspended {
                SuspendCompletion::Suspended
            } else {
                SuspendCompletion::Deferred
            };
            completion(outcome);
            Ok(())
        }));
        // SAFETY: the generated COM wrapper owns the callback for the asynchronous call.
        unsafe { core.TrySuspend(&handler) }.map_err(|_| NativeWebviewError::SuspendStartFailed)
    }

    pub fn resume_if_suspended(
        controller: &ICoreWebView2Controller,
    ) -> Result<ResumeOutcome, NativeWebviewError> {
        let core = core_webview(controller)?;
        let mut suspended = BOOL::from(false);
        // SAFETY: `suspended` is a live out-parameter for the duration of the COM call.
        unsafe { core.IsSuspended(&mut suspended) }
            .map_err(|_| NativeWebviewError::ExecutionStateUnavailable)?;
        if !suspended.as_bool() {
            return Ok(ResumeOutcome::AlreadyRunning);
        }
        // SAFETY: the object was queried as suspended immediately above.
        unsafe { core.Resume() }.map_err(|_| NativeWebviewError::ResumeFailed)?;
        Ok(ResumeOutcome::Resumed)
    }

    /// Capture the pixels rendered by the supplied YiChen WebView into a PNG.
    /// The caller owns the path and completion policy; no screen coordinates or
    /// foreign window handles cross this boundary.
    pub fn capture_preview_png(
        controller: &ICoreWebView2Controller,
        path: PathBuf,
        completion: impl FnOnce(bool) + 'static,
    ) -> Result<(), NativeWebviewError> {
        capture_preview_to_file(controller, path, true, completion)
    }

    /// Capture only into a new caller-owned path. A collision is an error, not
    /// a request to overwrite or choose another name; callers allocate uniqueness.
    pub fn capture_preview_png_create_new(
        controller: &ICoreWebView2Controller,
        path: PathBuf,
        completion: impl FnOnce(bool) + 'static,
    ) -> Result<(), NativeWebviewError> {
        capture_preview_to_file(controller, path, false, completion)
    }

    fn open_capture_stream(path: &Path, replace: bool) -> Result<IStream, NativeWebviewError> {
        let wide_path = wide_null(path.as_os_str());
        let mut mode = STGM_WRITE | STGM_SHARE_DENY_WRITE;
        if replace {
            mode |= STGM_CREATE;
        }
        // Without STGM_CREATE, fCreate=TRUE has CREATE_NEW semantics. The
        // existing capture entry retains its original replace-owned-pending mode.
        unsafe {
            SHCreateStreamOnFileEx(PCWSTR(wide_path.as_ptr()), mode.0, 0x0000_0080, true, None)
        }
        .map_err(|_| NativeWebviewError::CaptureStreamUnavailable)
    }

    fn capture_preview_to_file(
        controller: &ICoreWebView2Controller,
        path: PathBuf,
        replace: bool,
        completion: impl FnOnce(bool) + 'static,
    ) -> Result<(), NativeWebviewError> {
        let core = core_webview(controller)?;
        let stream = open_capture_stream(&path, replace)?;
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            completion(result.is_ok());
            Ok(())
        }));
        unsafe {
            core.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        }
        .map_err(|_| NativeWebviewError::CaptureStartFailed)
    }

    #[cfg(test)]
    mod capture_preview_tests;

    fn core_webview(
        controller: &ICoreWebView2Controller,
    ) -> Result<ICoreWebView2_3, NativeWebviewError> {
        // SAFETY: `controller` is a live clone supplied by Tauri on its main thread.
        let core = unsafe { controller.CoreWebView2() }
            .map_err(|_| NativeWebviewError::ControllerUnavailable)?;
        core.cast::<ICoreWebView2_3>()
            .map_err(|_| NativeWebviewError::SuspendUnavailable)
    }

    fn validated_container_window(
        controller: &ICoreWebView2Controller,
    ) -> Result<HWND, NativeWebviewError> {
        let mut hwnd = HWND::default();
        // SAFETY: `hwnd` is a live out-parameter for the duration of the COM call.
        unsafe { controller.ParentWindow(&mut hwnd) }
            .map_err(|_| NativeWebviewError::ControllerUnavailable)?;
        if hwnd.0.is_null() {
            return Err(NativeWebviewError::InvalidContainerWindow);
        }

        let mut process_id = 0_u32;
        // SAFETY: `hwnd` came from the live controller and the out-pointer is valid.
        let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
        // SAFETY: this call has no arguments and only reads the current process id.
        let current_process_id = unsafe { GetCurrentProcessId() };
        if thread_id == 0 || process_id != current_process_id {
            return Err(NativeWebviewError::ForeignContainerWindow);
        }
        // SAFETY: `hwnd` is live; a WRY child container must have a parent HWND.
        let parent =
            unsafe { GetParent(hwnd) }.map_err(|_| NativeWebviewError::InvalidContainerWindow)?;
        if parent.0.is_null() {
            return Err(NativeWebviewError::InvalidContainerWindow);
        }
        Ok(hwnd)
    }

    fn validated_top_level_window(
        window: &(impl HasWindowHandle + ?Sized),
    ) -> Result<HWND, NativeWebviewError> {
        let handle = window
            .window_handle()
            .map_err(|_| NativeWebviewError::WindowHandleUnavailable)?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return Err(NativeWebviewError::UnsupportedPlatform);
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);

        let mut process_id = 0_u32;
        // SAFETY: `hwnd` came from a live `HasWindowHandle` implementation and
        // the process-id out pointer remains valid for the duration of the call.
        let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
        // SAFETY: these calls have no arguments and only read current identifiers.
        let current_process_id = unsafe { GetCurrentProcessId() };
        let current_thread_id = unsafe { GetCurrentThreadId() };
        if thread_id == 0 {
            return Err(NativeWebviewError::InvalidTopLevelWindow);
        }
        if process_id != current_process_id {
            return Err(NativeWebviewError::ForeignWindow);
        }
        if thread_id != current_thread_id {
            return Err(NativeWebviewError::WrongWindowThread);
        }
        // SAFETY: `hwnd` is live and owned by this process. A top-level target
        // must be its own root so embedded WebViews can never clip the main app.
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return Err(NativeWebviewError::InvalidTopLevelWindow);
        }
        Ok(hwnd)
    }

    fn container_client_size(hwnd: HWND) -> Result<(u32, u32), NativeWebviewError> {
        let mut bounds = RECT::default();
        // SAFETY: `hwnd` was validated as a live local child and `bounds` is a live out-parameter.
        unsafe { GetClientRect(hwnd, &mut bounds) }
            .map_err(|_| NativeWebviewError::ControllerBoundsUnavailable)?;
        let width = bounds
            .right
            .checked_sub(bounds.left)
            .and_then(|value| u32::try_from(value).ok());
        let height = bounds
            .bottom
            .checked_sub(bounds.top)
            .and_then(|value| u32::try_from(value).ok());
        match (width, height) {
            (Some(width), Some(height))
                if width > 0
                    && height > 0
                    && width <= i32::MAX as u32
                    && height <= i32::MAX as u32 =>
            {
                Ok((width, height))
            }
            _ => Err(NativeWebviewError::ControllerBoundsUnavailable),
        }
    }

    fn top_level_window_size(hwnd: HWND) -> Result<(u32, u32), NativeWebviewError> {
        let mut bounds = RECT::default();
        // SAFETY: `hwnd` was validated as a live local top-level window and
        // `bounds` is a live out-parameter for the duration of the call.
        unsafe { GetWindowRect(hwnd, &mut bounds) }
            .map_err(|_| NativeWebviewError::WindowBoundsUnavailable)?;
        let width = bounds
            .right
            .checked_sub(bounds.left)
            .and_then(|value| u32::try_from(value).ok());
        let height = bounds
            .bottom
            .checked_sub(bounds.top)
            .and_then(|value| u32::try_from(value).ok());
        match (width, height) {
            (Some(width), Some(height))
                if width > 0
                    && height > 0
                    && width <= i32::MAX as u32
                    && height <= i32::MAX as u32 =>
            {
                Ok((width, height))
            }
            _ => Err(NativeWebviewError::WindowBoundsUnavailable),
        }
    }

    fn delete_region(region: HRGN) {
        // SAFETY: callers transfer only live regions still owned by this function.
        let _ = unsafe { DeleteObject(HGDIOBJ(region.0)) };
    }
}

#[cfg(windows)]
pub use windows_native::conversation_desktop_targets::{copy_conversation_file, open_conversation_file, open_conversation_url};
#[cfg(windows)]
pub use windows_native::local_document_guard::{
    LOCAL_DOCUMENT_NO_CONNECTIONS, LOCAL_DOCUMENT_SCHEME, LocalDocumentModel, LocalDocumentModelAction, LocalDocumentModelElement,
    LocalDocumentModelError, LocalDocumentModelObservation, LocalDocumentStamp,
    LocalDocumentResource, LocalDocumentResponse, LocalDocumentView,
    local_document_author_policy, local_document_runtime_candidate,
};
#[cfg(all(windows, feature = "local-document-native-fixture"))]
pub use windows_native::local_document_guard::fixture as local_document_fixture;

#[cfg(windows)]
pub use windows_native::{
    BrowserEnvironmentExitObservation, ComponentRealmConnectionPolicyVerified,
    NamedInstallationInstance, NamedInstallationInstanceAcquire, OFFLINE_CAPTURE_SCALE,
    apply_clip_region, apply_window_clip_region, capture_preview_png, check_project_page_loaded,
    capture_preview_png_create_new, configure_offline_capture_rasterization, durable_move,
    enumerate_visible_top_level_windows, filesystem_name, install_component_realm_guard, install_project_page_realm_guard,
    install_main_webview_lifecycle_guard, install_web_resource_request_guard,
    observe_browser_environment_exit, post_component_realm_json, primary_mouse_button_pressed,
    request_suspend, resume_if_suspended, set_child_surface_visible,
    verify_component_realm_connection_policy, verify_project_page_inputs, verify_project_page_profile,
};

#[cfg(windows)]
pub use windows_native::{ChildSurfaceVisibility, child_surface_visibility};

#[cfg(not(windows))]
pub fn enumerate_visible_top_level_windows() -> Vec<VisibleWindowRect> {
    Vec::new()
}

#[cfg(not(windows))]
pub const fn primary_mouse_button_pressed() -> bool {
    false
}

pub use yichen_process_native::KillOnCloseJob;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_regions_must_fit_the_full_surface() {
        let full = ClipRegion::new(
            800,
            600,
            vec![ClipRect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            }],
        )
        .expect("full region");
        assert!(full.is_full_surface());

        let empty = ClipRegion::new(800, 600, Vec::new()).expect("empty visible region");
        assert!(!empty.is_full_surface());
        assert_eq!(
            ClipRegion::new(
                800,
                600,
                vec![ClipRect {
                    x: 700,
                    y: 0,
                    width: 200,
                    height: 100,
                }],
            ),
            Err(NativeWebviewError::InvalidClipRegion)
        );
    }

    #[test]
    fn logical_clip_edges_expand_outward_at_fractional_dpi() {
        assert_eq!(scale_floor(1, 150, 100), 1);
        assert_eq!(scale_ceil(1, 150, 100), 2);
        assert_eq!(scale_floor(99, 150, 100), 148);
        assert_eq!(scale_ceil(100, 150, 100), 150);
        assert_eq!(scale_floor(0, 125, 100), 0);
        assert_eq!(scale_ceil(100, 125, 100), 125);
    }

    #[cfg(windows)]
    #[test]
    fn visible_window_enumeration_is_strictly_bounded() {
        let windows = enumerate_visible_top_level_windows();
        assert!(windows.len() <= MAX_VISIBLE_WINDOW_RECTS);
        for window in windows {
            assert!(window.width >= 96);
            assert!(window.height >= 64);
            assert!(window.width <= MAX_DESKTOP_COORDINATE as u32);
            assert!(window.height <= MAX_DESKTOP_COORDINATE as u32);
            assert!((-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&window.x));
            assert!((-MAX_DESKTOP_COORDINATE..=MAX_DESKTOP_COORDINATE).contains(&window.y));
        }
    }

    #[cfg(windows)]
    #[test]
    fn kill_on_close_job_terminates_assigned_child() {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
            thread,
            time::{Duration, Instant},
        };

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/s", "/c", "ping -n 30 127.0.0.1 >NUL"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn contained child");
        let job = KillOnCloseJob::assign(&child).expect("assign kill-on-close job");
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if child.try_wait().expect("poll child").is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("dropping the job did not terminate its child");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
