#![allow(unsafe_code)]

use std::{
    collections::HashMap,
    ffi::c_void,
    mem::{size_of, transmute},
    ptr,
    sync::{Mutex, OnceLock},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
    Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BLENDFUNCTION, ClientToScreen,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
        HGDIOBJ, ScreenToClient, SelectObject,
    },
    UI::WindowsAndMessaging::{
        CallWindowProcW, GWL_EXSTYLE, GWLP_WNDPROC, GetWindowLongPtrW, HTCLIENT, HTTRANSPARENT,
        SendMessageW, SetWindowLongPtrW, ULW_ALPHA, UpdateLayeredWindow, WM_NCHITTEST, WNDPROC,
        WS_EX_LAYERED,
    },
};
use winit::{dpi::PhysicalSize, window::Window};

/// Owns the GDI objects required by `UpdateLayeredWindow`.
///
/// Winit and wgpu do not expose a transparent DX12 HWND swapchain on this host,
/// so the isolated sidecar renders offscreen and presents its premultiplied BGRA
/// frame through the documented Windows layered-window API.
pub struct LayeredWindow {
    hwnd: HWND,
    memory_dc: HDC,
    bitmap: HBITMAP,
    previous_object: HGDIOBJ,
    pixels: *mut u8,
    size: PhysicalSize<u32>,
    hit_test_installed: bool,
}

struct HitTestState {
    original_window_proc: isize,
    width: u32,
    height: u32,
    alpha: Vec<u8>,
}

static HIT_TEST_WINDOWS: OnceLock<Mutex<HashMap<isize, HitTestState>>> = OnceLock::new();

impl LayeredWindow {
    pub fn new(window: &Window, size: PhysicalSize<u32>) -> Result<Self, String> {
        let hwnd = hwnd(window)?;
        // SAFETY: hwnd comes from the live winit window and remains valid while
        // this presenter is owned by the same host application.
        unsafe {
            let current_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let layered_style = current_style | WS_EX_LAYERED.0 as isize;
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, layered_style);
            let confirmed_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if confirmed_style & WS_EX_LAYERED.0 as isize == 0 {
                return Err("Windows refused to enable WS_EX_LAYERED".to_owned());
            }
        }

        let size = nonzero_size(size);
        install_alpha_hit_test(hwnd, size)?;
        let (memory_dc, bitmap, previous_object, pixels) = match create_bitmap(size) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                uninstall_alpha_hit_test(hwnd);
                return Err(error);
            }
        };
        Ok(Self {
            hwnd,
            memory_dc,
            bitmap,
            previous_object,
            pixels,
            size,
            hit_test_installed: true,
        })
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) -> Result<(), String> {
        let size = nonzero_size(size);
        if size == self.size {
            return Ok(());
        }
        self.release_bitmap();
        let (memory_dc, bitmap, previous_object, pixels) = create_bitmap(size)?;
        self.memory_dc = memory_dc;
        self.bitmap = bitmap;
        self.previous_object = previous_object;
        self.pixels = pixels;
        self.size = size;
        resize_alpha_hit_test(self.hwnd, size)?;
        Ok(())
    }

    pub fn present(&mut self, premultiplied_bgra: &[u8]) -> Result<(), String> {
        let expected = frame_len(self.size)?;
        if premultiplied_bgra.len() != expected {
            return Err(format!(
                "layered frame has {} bytes; expected {expected}",
                premultiplied_bgra.len()
            ));
        }
        if self.pixels.is_null() {
            return Err("layered bitmap has no pixel storage".to_owned());
        }

        // SAFETY: CreateDIBSection allocated exactly width*height*4 bytes for
        // the top-down 32-bit bitmap and `expected` is checked above.
        unsafe {
            ptr::copy_nonoverlapping(premultiplied_bgra.as_ptr(), self.pixels, expected);
        }
        update_alpha_hit_test(self.hwnd, self.size, premultiplied_bgra)?;
        let size = SIZE {
            cx: i32::try_from(self.size.width)
                .map_err(|_| "window width exceeds i32".to_owned())?,
            cy: i32::try_from(self.size.height)
                .map_err(|_| "window height exceeds i32".to_owned())?,
        };
        let source = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: all handles and pointers are live for the duration of this
        // call; UpdateLayeredWindow copies from the selected DIB synchronously.
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                None,
                Some(&size),
                Some(self.memory_dc),
                Some(&source),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|error| format!("UpdateLayeredWindow failed: {error}"))
    }

    pub fn verify_alpha_hit_test(&self) -> Result<(), String> {
        let (visible, transparent) = {
            let windows = hit_test_windows()
                .lock()
                .map_err(|_| "alpha hit-test state unavailable".to_owned())?;
            let state = windows
                .get(&(self.hwnd.0 as isize))
                .ok_or_else(|| "alpha hit-test state missing".to_owned())?;
            let visible = state
                .alpha
                .iter()
                .position(|alpha| *alpha >= 8)
                .ok_or_else(|| "alpha hit-test frame has no visible pixel".to_owned())?;
            let transparent = state
                .alpha
                .iter()
                .position(|alpha| *alpha < 8)
                .ok_or_else(|| "alpha hit-test frame has no transparent pixel".to_owned())?;
            (visible, transparent)
        };
        self.verify_hit_test_pixel(visible, HTCLIENT as isize)?;
        self.verify_hit_test_pixel(transparent, HTTRANSPARENT as isize)
    }

    fn verify_hit_test_pixel(&self, index: usize, expected: isize) -> Result<(), String> {
        let width = usize::try_from(self.size.width)
            .map_err(|_| "alpha hit-test width exceeds usize".to_owned())?;
        let mut point = POINT {
            x: i32::try_from(index % width)
                .map_err(|_| "alpha hit-test x coordinate exceeds i32".to_owned())?,
            y: i32::try_from(index / width)
                .map_err(|_| "alpha hit-test y coordinate exceeds i32".to_owned())?,
        };
        // SAFETY: point is writable stack storage and hwnd belongs to this
        // live presenter. SendMessageW dispatches synchronously on this thread.
        if !unsafe { ClientToScreen(self.hwnd, &mut point) }.as_bool() {
            return Err("cannot convert alpha hit-test point to screen coordinates".to_owned());
        }
        let x = i16::try_from(point.x)
            .map_err(|_| "alpha hit-test x coordinate exceeds WM_NCHITTEST".to_owned())?;
        let y = i16::try_from(point.y)
            .map_err(|_| "alpha hit-test y coordinate exceeds WM_NCHITTEST".to_owned())?;
        let packed = isize::try_from(u32::from(x as u16) | (u32::from(y as u16) << 16))
            .map_err(|_| "alpha hit-test coordinates exceed LPARAM".to_owned())?;
        // SAFETY: this is a synchronous WM_NCHITTEST sent to the live window
        // whose subclass was installed by this presenter.
        let actual = unsafe {
            SendMessageW(
                self.hwnd,
                WM_NCHITTEST,
                Some(WPARAM(0)),
                Some(LPARAM(packed)),
            )
        }
        .0;
        if actual != expected {
            return Err(format!(
                "alpha hit-test returned {actual}; expected {expected}"
            ));
        }
        Ok(())
    }

    fn release_bitmap(&mut self) {
        // SAFETY: these GDI handles were created and selected by
        // `create_bitmap`; restoring the old object is required before delete.
        unsafe {
            if !self.memory_dc.0.is_null() && !self.previous_object.0.is_null() {
                let _ = SelectObject(self.memory_dc, self.previous_object);
            }
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
            if !self.memory_dc.0.is_null() {
                let _ = DeleteDC(self.memory_dc);
            }
        }
        self.memory_dc = HDC(ptr::null_mut());
        self.bitmap = HBITMAP(ptr::null_mut());
        self.previous_object = HGDIOBJ(ptr::null_mut());
        self.pixels = ptr::null_mut();
    }
}

impl Drop for LayeredWindow {
    fn drop(&mut self) {
        if self.hit_test_installed {
            uninstall_alpha_hit_test(self.hwnd);
            self.hit_test_installed = false;
        }
        self.release_bitmap();
    }
}

fn hit_test_windows() -> &'static Mutex<HashMap<isize, HitTestState>> {
    HIT_TEST_WINDOWS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn install_alpha_hit_test(hwnd: HWND, size: PhysicalSize<u32>) -> Result<(), String> {
    let key = hwnd.0 as isize;
    // SAFETY: hwnd belongs to the live winit window and GWLP_WNDPROC returns
    // the callable procedure currently installed for that exact window.
    let original_window_proc = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
    if original_window_proc == 0 {
        return Err("cannot read the layered window procedure".to_owned());
    }
    let alpha_len = pixel_count(size)?;
    {
        let mut windows = hit_test_windows()
            .lock()
            .map_err(|_| "alpha hit-test state unavailable".to_owned())?;
        if windows.contains_key(&key) {
            return Err("alpha hit-test is already installed".to_owned());
        }
        windows.insert(
            key,
            HitTestState {
                original_window_proc,
                width: size.width,
                height: size.height,
                alpha: vec![0; alpha_len],
            },
        );
    }
    // SAFETY: `alpha_hit_test_window_proc` uses the Win32 WNDPROC ABI and the
    // original procedure has already been retained in the synchronized table.
    let previous = unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            alpha_hit_test_window_proc as *const () as usize as isize,
        )
    };
    if previous == 0 {
        let _ = hit_test_windows()
            .lock()
            .map(|mut windows| windows.remove(&key));
        return Err("cannot install the layered alpha hit-test procedure".to_owned());
    }
    Ok(())
}

fn uninstall_alpha_hit_test(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let original = hit_test_windows()
        .lock()
        .ok()
        .and_then(|windows| windows.get(&key).map(|state| state.original_window_proc));
    if let Some(original) = original {
        // SAFETY: the original WNDPROC was read from this same HWND when the
        // subclass was installed and is restored before its state is removed.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, original);
        }
    }
    let _ = hit_test_windows()
        .lock()
        .map(|mut windows| windows.remove(&key));
}

fn resize_alpha_hit_test(hwnd: HWND, size: PhysicalSize<u32>) -> Result<(), String> {
    let alpha_len = pixel_count(size)?;
    let mut windows = hit_test_windows()
        .lock()
        .map_err(|_| "alpha hit-test state unavailable".to_owned())?;
    let state = windows
        .get_mut(&(hwnd.0 as isize))
        .ok_or_else(|| "alpha hit-test state missing".to_owned())?;
    state.width = size.width;
    state.height = size.height;
    state.alpha.resize(alpha_len, 0);
    state.alpha.fill(0);
    Ok(())
}

fn update_alpha_hit_test(
    hwnd: HWND,
    size: PhysicalSize<u32>,
    premultiplied_bgra: &[u8],
) -> Result<(), String> {
    let mut windows = hit_test_windows()
        .lock()
        .map_err(|_| "alpha hit-test state unavailable".to_owned())?;
    let state = windows
        .get_mut(&(hwnd.0 as isize))
        .ok_or_else(|| "alpha hit-test state missing".to_owned())?;
    if state.width != size.width || state.height != size.height {
        return Err("alpha hit-test dimensions do not match the frame".to_owned());
    }
    for (alpha, pixel) in state
        .alpha
        .iter_mut()
        .zip(premultiplied_bgra.chunks_exact(4))
    {
        *alpha = pixel[3];
    }
    Ok(())
}

unsafe extern "system" fn alpha_hit_test_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let key = hwnd.0 as isize;
    if message == WM_NCHITTEST {
        let mut point = POINT {
            x: (lparam.0 as u16 as i16) as i32,
            y: ((lparam.0 >> 16) as u16 as i16) as i32,
        };
        // SAFETY: point is writable stack storage and hwnd is the message
        // target. Failure simply falls through to the original procedure.
        if unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
            let opaque = hit_test_windows()
                .lock()
                .ok()
                .and_then(|windows| {
                    windows.get(&key).map(|state| {
                        alpha_hit_test(&state.alpha, state.width, state.height, point.x, point.y)
                    })
                })
                .unwrap_or(false);
            return LRESULT(if opaque {
                HTCLIENT as isize
            } else {
                HTTRANSPARENT as isize
            });
        }
    }
    let original = hit_test_windows()
        .lock()
        .ok()
        .and_then(|windows| windows.get(&key).map(|state| state.original_window_proc));
    match original {
        Some(original) => {
            // SAFETY: the value was read from GWLP_WNDPROC for this HWND.
            let original: WNDPROC = unsafe { transmute(original) };
            unsafe { CallWindowProcW(original, hwnd, message, wparam, lparam) }
        }
        None => LRESULT(0),
    }
}

fn alpha_hit_test(alpha: &[u8], width: u32, height: u32, x: i32, y: i32) -> bool {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return false;
    }
    let index = y as usize * width as usize + x as usize;
    alpha.get(index).is_some_and(|value| *value >= 8)
}

fn hwnd(window: &Window) -> Result<HWND, String> {
    let handle = window
        .window_handle()
        .map_err(|error| format!("cannot access native window handle: {error}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut c_void)),
        other => Err(format!(
            "layered presentation requires a Win32 window, got {other:?}"
        )),
    }
}

fn create_bitmap(size: PhysicalSize<u32>) -> Result<(HDC, HBITMAP, HGDIOBJ, *mut u8), String> {
    let width = i32::try_from(size.width).map_err(|_| "window width exceeds i32".to_owned())?;
    let height = i32::try_from(size.height).map_err(|_| "window height exceeds i32".to_owned())?;
    let mut bitmap_info = BITMAPINFO::default();
    bitmap_info.bmiHeader.biSize =
        size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    bitmap_info.bmiHeader.biWidth = width;
    bitmap_info.bmiHeader.biHeight = -height;
    bitmap_info.bmiHeader.biPlanes = 1;
    bitmap_info.bmiHeader.biBitCount = 32;
    bitmap_info.bmiHeader.biCompression = BI_RGB.0;
    bitmap_info.bmiHeader.biSizeImage =
        u32::try_from(frame_len(size)?).map_err(|_| "window bitmap exceeds u32".to_owned())?;

    // SAFETY: null source DC requests a memory-compatible DC and the bitmap
    // descriptor is fully initialized for a top-down 32-bit DIB.
    let memory_dc = unsafe { CreateCompatibleDC(None) };
    if memory_dc.0.is_null() {
        return Err("CreateCompatibleDC failed".to_owned());
    }
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: pointers reference live stack/output storage for this call.
    let bitmap_result = unsafe {
        CreateDIBSection(
            Some(memory_dc),
            &bitmap_info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
    };
    let bitmap = match bitmap_result {
        Ok(bitmap) => bitmap,
        Err(error) => {
            // SAFETY: memory_dc is a live DC created above.
            unsafe {
                let _ = DeleteDC(memory_dc);
            }
            return Err(format!("CreateDIBSection failed: {error}"));
        }
    };
    // SAFETY: memory_dc and bitmap are valid GDI handles.
    let previous_object = unsafe { SelectObject(memory_dc, HGDIOBJ(bitmap.0)) };
    if previous_object.0.is_null() || bits.is_null() {
        // SAFETY: handles were created above and the bitmap is not usable.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memory_dc);
        }
        return Err("SelectObject or DIB pixel allocation failed".to_owned());
    }
    Ok((memory_dc, bitmap, previous_object, bits.cast::<u8>()))
}

fn frame_len(size: PhysicalSize<u32>) -> Result<usize, String> {
    pixel_count(size)?
        .checked_mul(4)
        .ok_or_else(|| "window bitmap size overflow".to_owned())
}

fn pixel_count(size: PhysicalSize<u32>) -> Result<usize, String> {
    usize::try_from(size.width)
        .ok()
        .and_then(|width| {
            usize::try_from(size.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or_else(|| "window bitmap size overflow".to_owned())
}

const fn nonzero_size(size: PhysicalSize<u32>) -> PhysicalSize<u32> {
    PhysicalSize::new(
        if size.width == 0 { 1 } else { size.width },
        if size.height == 0 { 1 } else { size.height },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_hit_test_accepts_only_visible_in_bounds_pixels() {
        let alpha = [0, 7, 8, 255, 0, 64];
        assert!(!alpha_hit_test(&alpha, 3, 2, 0, 0));
        assert!(!alpha_hit_test(&alpha, 3, 2, 1, 0));
        assert!(alpha_hit_test(&alpha, 3, 2, 2, 0));
        assert!(alpha_hit_test(&alpha, 3, 2, 2, 1));
        assert!(!alpha_hit_test(&alpha, 3, 2, -1, 0));
        assert!(!alpha_hit_test(&alpha, 3, 2, 3, 0));
        assert!(!alpha_hit_test(&alpha, 3, 2, 0, 2));
    }
}
