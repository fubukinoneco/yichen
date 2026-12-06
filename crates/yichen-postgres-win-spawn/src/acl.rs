use std::ffi::{OsStr, c_void};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    ERROR_SUCCESS, GENERIC_ALL, GENERIC_READ, HANDLE, HLOCAL, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[derive(Clone, Copy)]
pub(crate) enum PathAccess {
    ClusterDirectory,
    PasswordFile,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct LocalMemory(HLOCAL);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

pub(crate) fn grant_current_user_access(path: &Path, access: PathAccess) -> std::io::Result<()> {
    let path_wide = wide_nul(path.as_os_str())?;
    let user_buffer = current_process_user()?;
    let user = unsafe { &*(user_buffer.as_ptr().cast::<TOKEN_USER>()) };

    let mut existing_dacl: *mut ACL = null_mut();
    let mut security_descriptor: *mut c_void = null_mut();
    let queried = unsafe {
        GetNamedSecurityInfoW(
            path_wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut existing_dacl,
            null_mut(),
            &mut security_descriptor,
        )
    };
    if queried != ERROR_SUCCESS {
        if acl_is_unsupported(queried) {
            return Ok(());
        }
        return Err(win32_error("GetNamedSecurityInfoW failed", queried));
    }
    let _security_descriptor = LocalMemory(security_descriptor);
    // A NULL DACL already grants unrestricted access. Replacing it with a
    // single-user ACL would narrow existing access instead of preserving it.
    if existing_dacl.is_null() {
        return Ok(());
    }

    let (permissions, inheritance) = match access {
        PathAccess::ClusterDirectory => (GENERIC_ALL, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE),
        PathAccess::PasswordFile => (GENERIC_READ, 0),
    };
    let explicit = EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: user.User.Sid.cast(),
        },
    };
    let mut updated_dacl: *mut ACL = null_mut();
    let merged = unsafe { SetEntriesInAclW(1, &explicit, existing_dacl, &mut updated_dacl) };
    if merged != ERROR_SUCCESS {
        return Err(win32_error("SetEntriesInAclW failed", merged));
    }
    let _updated_dacl = LocalMemory(updated_dacl.cast());

    let applied = unsafe {
        SetNamedSecurityInfoW(
            path_wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            updated_dacl,
            null_mut(),
        )
    };
    if applied != ERROR_SUCCESS {
        if acl_is_unsupported(applied) {
            return Ok(());
        }
        return Err(win32_error("SetNamedSecurityInfoW failed", applied));
    }
    Ok(())
}

fn current_process_user() -> std::io::Result<Vec<usize>> {
    let mut token: HANDLE = null_mut();
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let token = OwnedHandle(token);

    let mut required = 0_u32;
    let queried = unsafe {
        windows_sys::Win32::Security::GetTokenInformation(
            token.0,
            TokenUser,
            null_mut(),
            0,
            &mut required,
        )
    };
    let size_error = std::io::Error::last_os_error();
    if queried != 0
        || required == 0
        || size_error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
    {
        return Err(size_error);
    }
    let word_count = (required as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0_usize; word_count];
    let queried = unsafe {
        windows_sys::Win32::Security::GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    };
    if queried == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(buffer)
}

fn wide_nul(value: &OsStr) -> std::io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows path contains a NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn win32_error(context: &'static str, code: u32) -> std::io::Error {
    let source = std::io::Error::from_raw_os_error(code as i32);
    std::io::Error::new(source.kind(), format!("{context}: {source}"))
}

fn acl_is_unsupported(code: u32) -> bool {
    code == ERROR_NOT_SUPPORTED || code == ERROR_INVALID_FUNCTION
}
