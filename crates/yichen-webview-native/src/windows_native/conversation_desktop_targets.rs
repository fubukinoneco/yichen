use std::{
    ffi::{OsStr, c_void},
    os::windows::ffi::OsStrExt,
    path::{Component, Path, Prefix},
    ptr,
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetWindowThreadProcessId},
};

const DENIED: &str = "conversation.desktop_target_denied";
const UNAVAILABLE: &str = "conversation.desktop_target_unavailable";

type Handle = *mut c_void;

const GMEM_MOVEABLE: u32 = 0x0002;
const CF_HDROP: u32 = 15;
const COPY_DROP_EFFECT: [u8; 4] = 1_u32.to_le_bytes();
const PREFERRED_DROP_EFFECT: &str = "Preferred DropEffect";
const SEE_MASK_CLASSNAME: u32 = 0x0000_0001;
const SEE_MASK_NOASYNC: u32 = 0x0000_0100;
const SEE_MASK_FLAG_NO_UI: u32 = 0x0000_0400;

#[repr(C)]
struct ShellExecuteInfo {
    size: u32,
    mask: u32,
    window: Handle,
    verb: *const u16,
    file: *const u16,
    parameters: *const u16,
    directory: *const u16,
    show: i32,
    instance: Handle,
    id_list: Handle,
    class: *const u16,
    class_key: Handle,
    hot_key: u32,
    icon_or_monitor: Handle,
    process: Handle,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfo) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Handle, flags: u32) -> i32;
    fn CoUninitialize();
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
    fn GlobalFree(memory: Handle) -> Handle;
    fn GlobalLock(memory: Handle) -> Handle;
    fn GlobalUnlock(memory: Handle) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
    fn OpenClipboard(window: Handle) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: Handle) -> Handle;
    fn CloseClipboard() -> i32;
}

fn owner_window(window: &(impl HasWindowHandle + ?Sized)) -> Result<Handle, &'static str> {
    let handle = window.window_handle().map_err(|_| UNAVAILABLE)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(UNAVAILABLE);
    };
    let hwnd = HWND(handle.hwnd.get() as Handle);
    let mut process_id = 0;
    // SAFETY: the borrowed live handle and output pointer are valid here. In
    // contrast to region mutation, an OS clipboard/association owner can be
    // the app's top-level window even when dispatch runs on a worker.
    if unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut process_id)) == 0
            || process_id != GetCurrentProcessId()
            || GetAncestor(hwnd, GA_ROOT) != hwnd
    } {
        return Err(UNAVAILABLE);
    }
    Ok(hwnd.0)
}

fn local_disk_path(path: &Path) -> Result<Vec<u16>, &'static str> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(DENIED);
    }
    let prefix = match path.components().next() {
        Some(Component::Prefix(prefix)) => prefix.kind(),
        _ => return Err(DENIED),
    };
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    match prefix {
        Prefix::Disk(_) => {}
        Prefix::VerbatimDisk(_) => {
            units.drain(..4);
        }
        _ => return Err(DENIED),
    }
    if units.len() < 3
        || units[1] != u16::from(b':')
        || units[2..]
            .iter()
            .any(|unit| *unit < 32 || *unit == u16::from(b':'))
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(DENIED);
    }
    units.push(0);
    Ok(units)
}

struct ShellApartment;

impl ShellApartment {
    fn enter() -> Result<Self, &'static str> {
        // SAFETY: initializes the current worker thread as an STA. Both S_OK
        // and S_FALSE require one matching uninitialize on this same thread.
        if unsafe { CoInitializeEx(ptr::null_mut(), 0x2 | 0x4) } < 0 {
            return Err(UNAVAILABLE);
        }
        Ok(Self)
    }
}

impl Drop for ShellApartment {
    fn drop(&mut self) {
        // SAFETY: paired with the successful same-thread entry above.
        unsafe { CoUninitialize() };
    }
}

fn open_associated(
    owner: &(impl HasWindowHandle + ?Sized),
    file: &[u16],
    class: Option<&str>,
) -> Result<(), &'static str> {
    let window = owner_window(owner)?;
    let _com = ShellApartment::enter()?;
    let class = class.map(|value| {
        OsStr::new(value)
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    });
    let verb: Vec<_> = OsStr::new("open").encode_wide().chain([0]).collect();
    let mut info = ShellExecuteInfo {
        size: std::mem::size_of::<ShellExecuteInfo>() as u32,
        mask: SEE_MASK_NOASYNC
            | SEE_MASK_FLAG_NO_UI
            | if class.is_some() {
                SEE_MASK_CLASSNAME
            } else {
                0
            },
        window,
        verb: verb.as_ptr(),
        file: file.as_ptr(),
        parameters: ptr::null(),
        directory: ptr::null(),
        show: 1,
        instance: ptr::null_mut(),
        id_list: ptr::null_mut(),
        class: class.as_ref().map_or(ptr::null(), |value| value.as_ptr()),
        class_key: ptr::null_mut(),
        hot_key: 0,
        icon_or_monitor: ptr::null_mut(),
        process: ptr::null_mut(),
    };
    // SAFETY: the sized struct and NUL-terminated inputs are live for this
    // call. No process handle is requested, and no arguments or script run.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        Err(UNAVAILABLE)
    } else {
        Ok(())
    }
}

/// Open an already authorized HTTP(S) destination with the user's default browser.
pub fn open_conversation_url(
    owner: &(impl HasWindowHandle + ?Sized),
    address: &str,
) -> Result<(), &'static str> {
    if !(address.starts_with("https://") || address.starts_with("http://"))
        || address.contains('\0')
    {
        return Err(DENIED);
    }
    let url: Vec<_> = OsStr::new(address).encode_wide().chain([0]).collect();
    open_associated(owner, &url, None)
}

/// Open an already pinned attachment using its approved document association.
pub fn open_conversation_file(
    owner: &(impl HasWindowHandle + ?Sized),
    path: &Path,
    class: &str,
) -> Result<(), &'static str> {
    if !class.strip_prefix('.').is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
    }) {
        return Err(DENIED);
    }
    open_associated(owner, &local_disk_path(path)?, Some(class))
}

fn drop_bytes(path: &Path) -> Result<Vec<u8>, &'static str> {
    // DROPFILES: pFiles = 20, POINT (0, 0), fNC = FALSE, fWide = TRUE.
    let mut bytes: Vec<_> = [20u32, 0, 0, 0, 1]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    bytes.extend(
        local_disk_path(path)?
            .into_iter()
            .chain([0])
            .flat_map(u16::to_le_bytes),
    );
    Ok(bytes)
}

struct ClipboardAllocation(Handle);

impl ClipboardAllocation {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        // SAFETY: the buffer is movable and uniquely owned until published.
        // The allocation's lock is valid for exactly the requested length.
        unsafe {
            let data = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len()));
            if data.0.is_null() {
                return Err(UNAVAILABLE);
            }
            let destination = GlobalLock(data.0);
            if destination.is_null() {
                return Err(UNAVAILABLE);
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast::<u8>(), bytes.len());
            GlobalUnlock(data.0);
            Ok(data)
        }
    }
}

impl Drop for ClipboardAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the allocation was not transferred to the clipboard.
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

struct OpenFileClipboard;

impl Drop for OpenFileClipboard {
    fn drop(&mut self) {
        // SAFETY: this guard is created only after opening on this thread.
        unsafe {
            CloseClipboard();
        }
    }
}

/// Place exactly one already pinned regular local attachment on the OS clipboard.
pub fn copy_conversation_file(
    owner: &(impl HasWindowHandle + ?Sized),
    path: &Path,
) -> Result<(), &'static str> {
    let window = owner_window(owner)?;
    let mut file = ClipboardAllocation::from_bytes(&drop_bytes(path)?)?;
    let mut effect = ClipboardAllocation::from_bytes(&COPY_DROP_EFFECT)?;
    let effect_name: Vec<u16> = PREFERRED_DROP_EFFECT.encode_utf16().chain([0]).collect();
    // SAFETY: the format name is NUL-terminated and the two movable buffers
    // transfer ownership only when SetClipboardData succeeds.
    unsafe {
        let effect_format = RegisterClipboardFormatW(effect_name.as_ptr());
        if effect_format == 0 || OpenClipboard(window) == 0 {
            return Err(UNAVAILABLE);
        }
        let _clipboard = OpenFileClipboard;
        if EmptyClipboard() == 0 || SetClipboardData(effect_format, effect.0).is_null() {
            return Err(UNAVAILABLE);
        }
        effect.0 = ptr::null_mut();
        if SetClipboardData(CF_HDROP, file.0).is_null() {
            EmptyClipboard();
            return Err(UNAVAILABLE);
        }
        file.0 = ptr::null_mut();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_file_uses_a_single_unicode_drop_target_and_denies_unc_or_device() {
        assert_eq!(COPY_DROP_EFFECT, [1, 0, 0, 0]);
        let bytes = drop_bytes(Path::new(r"\\?\C:\folder\example.txt")).unwrap();
        assert_eq!(
            bytes[..20],
            [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]
        );
        let expected: Vec<_> = r"C:\folder\example.txt"
            .encode_utf16()
            .chain([0, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(&bytes[20..], &expected);
        for path in [
            r"\\network\share\example.txt",
            r"\\.\C:\example.txt",
            r"C:\a\x.txt:stream",
            r"C:\",
        ] {
            assert!(drop_bytes(Path::new(path)).is_err());
        }
    }
}
