use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path};

use windows::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IDCANCEL, IDOK, IDYES, IsWindowVisible, MB_DEFBUTTON2, MB_ICONWARNING,
        MB_OK, MB_OKCANCEL, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
    },
};
use windows::core::PCWSTR;

#[derive(Clone, Copy)]
pub enum OverwriteReadback {
    Original,
    Requested,
    BackupVerified,
    Unknown,
}

/// A process-local parent HWND from the trusted application's window API.
/// No component can supply the HWND, the message or an affirmative result.
pub struct SaveDialog(isize);

/// Only an explicit OK on the process-owned window may delete. Enter defaults
/// to Cancel; close, Escape and display failure cannot authorize removal.
pub fn confirm_backup_removal(window: isize, message: &str) -> Option<bool> {
    let parent = SaveDialog::for_window(window)?;
    match parent.show("永久删除数据备份", message.encode_utf16().collect(),
        MB_ICONWARNING | MB_OKCANCEL | MB_DEFBUTTON2)? {
        IDOK => Some(true),
        IDCANCEL => Some(false),
        _ => None,
    }
}

impl SaveDialog {
    pub fn for_window(window: isize) -> Option<Self> {
        let dialog = Self(window);
        dialog.owner().map(|_| dialog)
    }

    pub fn confirm_overwrite(&self, path: &Path) -> bool {
        let mut message: Vec<u16> = "此文件已经存在。要覆盖这一个文件吗？\n\n".encode_utf16().collect();
        message.extend(path.as_os_str().encode_wide());
        self.show("确认另存覆盖", message, MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2) == Some(IDYES)
    }

    pub fn show_readback(&self, state: OverwriteReadback, verified_original: Option<&Path>) {
        let state = match state {
            OverwriteReadback::Original => "已确认所选文件仍是原来的内容。本次没有再次写入。",
            OverwriteReadback::Requested => "所选文件与上次请求写入的内容一致，但上次保存没有确认完成。本次没有再次写入。",
            OverwriteReadback::BackupVerified => "上次覆盖中断，无法确认所选文件的内容。本次没有再次写入。",
            OverwriteReadback::Unknown => "无法确认上次覆盖的结果。本次没有再次写入。",
        };
        let mut message: Vec<u16> = state.encode_utf16().collect();
        if let Some(path) = verified_original {
            message.extend("\n\n已核验的原内容副本：\n".encode_utf16());
            message.extend(path.as_os_str().encode_wide());
        }
        let _ = self.show("另存覆盖核验", message, MB_ICONWARNING | MB_OK);
    }

    fn owner(&self) -> Option<HWND> {
        let hwnd = HWND(self.0 as *mut c_void);
        let mut process = 0;
        // SAFETY: the HWND is only queried; the out parameter lives for this call.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
        // SAFETY: both Win32 queries just read process or window properties.
        (thread != 0 && process == unsafe { GetCurrentProcessId() }
            && unsafe { IsWindowVisible(hwnd).as_bool() }).then_some(hwnd)
    }

    fn show(&self, title: &str, mut message: Vec<u16>, style: MESSAGEBOX_STYLE) -> Option<MESSAGEBOX_RESULT> {
        let owner = self.owner()?;
        if message.contains(&0) { return None; }
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        message.push(0);
        // SAFETY: both NUL-terminated buffers stay alive for this synchronous modal.
        Some(unsafe { MessageBoxW(Some(owner), PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), style) })
    }
}
