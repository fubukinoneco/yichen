use std::ffi::{OsStr, c_void};
use std::iter::once;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, LUID,
};
#[cfg(test)]
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, AddAccessAllowedAceEx, AddAce,
    AllocateAndInitializeSid, CheckTokenMembership, CreateRestrictedToken, FreeSid, GetAce,
    GetAclInformation, GetLengthSid, GetTokenInformation, InitializeAcl, LUID_AND_ATTRIBUTES,
    LookupPrivilegeValueW, OBJECT_INHERIT_ACE, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
    SID_IDENTIFIER_AUTHORITY, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
    TokenDefaultDacl, TokenPrivileges, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
#[cfg(test)]
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemServices::{
    DOMAIN_ALIAS_RID_ADMINS, DOMAIN_ALIAS_RID_POWER_USERS, MAXDWORD, SECURITY_BUILTIN_DOMAIN_RID,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute,
};

use crate::Child;

fn last_error(context: &'static str) -> std::io::Error {
    let source = std::io::Error::last_os_error();
    std::io::Error::new(source.kind(), format!("{context}: {source}"))
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn into_raw(mut self) -> HANDLE {
        let handle = self.0;
        self.0 = null_mut();
        handle
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct OwnedSid(*mut c_void);

impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

struct ProcThreadAttributeList {
    _storage: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl ProcThreadAttributeList {
    fn for_inherited_handles(handles: &[HANDLE]) -> std::io::Result<Self> {
        if handles.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "inherited handle list must not be empty",
            ));
        }

        let mut required = 0_usize;
        let sized = unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut required) };
        let size_error = std::io::Error::last_os_error();
        if sized != 0
            || required == 0
            || size_error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        {
            return Err(size_error);
        }

        let word_count = required.div_ceil(size_of::<usize>());
        let mut storage = vec![0_usize; word_count];
        let list = storage.as_mut_ptr().cast();
        let initialized = unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut required) };
        if initialized == 0 {
            return Err(last_error("InitializeProcThreadAttributeList failed"));
        }

        let attributes = Self {
            _storage: storage,
            list,
        };
        let updated = unsafe {
            UpdateProcThreadAttribute(
                attributes.list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                std::mem::size_of_val(handles),
                null_mut(),
                null(),
            )
        };
        if updated == 0 {
            return Err(last_error("UpdateProcThreadAttribute failed"));
        }
        Ok(attributes)
    }
}

impl Drop for ProcThreadAttributeList {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.list);
        }
    }
}

fn builtin_sid(relative_id: u32) -> std::io::Result<OwnedSid> {
    let authority = SID_IDENTIFIER_AUTHORITY {
        Value: [0, 0, 0, 0, 0, 5],
    };
    let mut sid: *mut c_void = null_mut();
    let ok = unsafe {
        AllocateAndInitializeSid(
            &authority,
            2,
            SECURITY_BUILTIN_DOMAIN_RID as u32,
            relative_id,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut sid,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OwnedSid(sid))
}

fn token_information(token: HANDLE, class: i32) -> std::io::Result<Vec<usize>> {
    let mut required = 0_u32;
    let queried = unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut required) };
    if queried != 0 || required == 0 {
        return Err(std::io::Error::other(
            "unexpected token information size response",
        ));
    }
    let size_error = std::io::Error::last_os_error();
    if size_error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(size_error);
    }

    let word_size = size_of::<usize>();
    let word_count = (required as usize).div_ceil(word_size);
    let mut buffer = vec![0_usize; word_count];
    let ok = unsafe {
        GetTokenInformation(
            token,
            class,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(buffer)
}

fn same_luid(left: &LUID, right: &LUID) -> bool {
    left.LowPart == right.LowPart && left.HighPart == right.HighPart
}

fn privileges_to_delete(token: HANDLE) -> std::io::Result<Vec<LUID_AND_ATTRIBUTES>> {
    let mut lock_memory = LUID::default();
    let mut change_notify = LUID::default();
    let lock_ok = unsafe {
        LookupPrivilegeValueW(
            null(),
            windows_sys::Win32::Security::SE_LOCK_MEMORY_NAME,
            &mut lock_memory,
        )
    };
    if lock_ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let notify_ok = unsafe {
        LookupPrivilegeValueW(
            null(),
            windows_sys::Win32::Security::SE_CHANGE_NOTIFY_NAME,
            &mut change_notify,
        )
    };
    if notify_ok == 0 {
        return Err(std::io::Error::last_os_error());
    }

    let buffer = token_information(token, TokenPrivileges)?;
    let privileges = unsafe { &*(buffer.as_ptr().cast::<TOKEN_PRIVILEGES>()) };
    let entries = unsafe {
        std::slice::from_raw_parts(
            privileges.Privileges.as_ptr(),
            privileges.PrivilegeCount as usize,
        )
    };
    Ok(entries
        .iter()
        .copied()
        .filter(|entry| {
            !same_luid(&entry.Luid, &lock_memory) && !same_luid(&entry.Luid, &change_notify)
        })
        .collect())
}

fn add_user_to_token_default_dacl(token: HANDLE) -> std::io::Result<()> {
    let default_dacl_buffer = token_information(token, TokenDefaultDacl)?;
    let default_dacl = unsafe { &*(default_dacl_buffer.as_ptr().cast::<TOKEN_DEFAULT_DACL>()) };
    // A NULL default DACL is already unrestricted. Replacing it with a
    // user-only ACL would change the source token's access semantics.
    if default_dacl.DefaultDacl.is_null() {
        return Ok(());
    }
    let mut acl_info = ACL_SIZE_INFORMATION::default();
    let ok = unsafe {
        GetAclInformation(
            default_dacl.DefaultDacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            windows_sys::Win32::Security::AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }

    let user_buffer = token_information(token, TokenUser)?;
    let user = unsafe { &*(user_buffer.as_ptr().cast::<TOKEN_USER>()) };
    let sid_length = unsafe { GetLengthSid(user.User.Sid) } as usize;
    if sid_length == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let ace_length = size_of::<ACCESS_ALLOWED_ACE>()
        .checked_sub(size_of::<u32>())
        .and_then(|base| base.checked_add(sid_length))
        .ok_or_else(|| std::io::Error::other("token ACL size overflow"))?;
    let new_acl_size = (acl_info.AclBytesInUse as usize)
        .checked_add(ace_length)
        .ok_or_else(|| std::io::Error::other("token ACL size overflow"))?;
    let new_acl_size_u32 =
        u32::try_from(new_acl_size).map_err(|_| std::io::Error::other("token ACL is too large"))?;
    let word_count = new_acl_size.div_ceil(size_of::<usize>());
    let mut new_acl_buffer = vec![0_usize; word_count];
    let new_acl = new_acl_buffer.as_mut_ptr().cast::<ACL>();
    let initialized = unsafe { InitializeAcl(new_acl, new_acl_size_u32, ACL_REVISION) };
    if initialized == 0 {
        return Err(std::io::Error::last_os_error());
    }

    for index in 0..acl_info.AceCount {
        let mut ace: *mut c_void = null_mut();
        let got_ace = unsafe { GetAce(default_dacl.DefaultDacl, index, &mut ace) };
        if got_ace == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let ace_size =
            unsafe { (*(ace.cast::<windows_sys::Win32::Security::ACE_HEADER>())).AceSize };
        let added = unsafe {
            AddAce(
                new_acl,
                ACL_REVISION,
                MAXDWORD,
                ace.cast_const(),
                ace_size as u32,
            )
        };
        if added == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }

    let added_user = unsafe {
        AddAccessAllowedAceEx(
            new_acl,
            ACL_REVISION,
            OBJECT_INHERIT_ACE,
            GENERIC_ALL,
            user.User.Sid,
        )
    };
    if added_user == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let updated = TOKEN_DEFAULT_DACL {
        DefaultDacl: new_acl,
    };
    let set = unsafe {
        SetTokenInformation(
            token,
            TokenDefaultDacl,
            (&updated as *const TOKEN_DEFAULT_DACL).cast(),
            new_acl_size_u32,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn restricted_server_token() -> std::io::Result<OwnedHandle> {
    let admin_sid = builtin_sid(DOMAIN_ALIAS_RID_ADMINS as u32)?;
    let power_users_sid = builtin_sid(DOMAIN_ALIAS_RID_POWER_USERS as u32)?;
    let mut process_token: HANDLE = null_mut();
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut process_token,
        )
    };
    if opened == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let process_token = OwnedHandle(process_token);
    let disabled = [
        SID_AND_ATTRIBUTES {
            Sid: admin_sid.0,
            Attributes: 0,
        },
        SID_AND_ATTRIBUTES {
            Sid: power_users_sid.0,
            Attributes: 0,
        },
    ];
    let deleted_privileges = privileges_to_delete(process_token.0)?;
    let mut restricted: HANDLE = null_mut();
    let created = unsafe {
        CreateRestrictedToken(
            process_token.0,
            0,
            disabled.len() as u32,
            disabled.as_ptr(),
            deleted_privileges.len() as u32,
            if deleted_privileges.is_empty() {
                null()
            } else {
                deleted_privileges.as_ptr()
            },
            0,
            null(),
            &mut restricted,
        )
    };
    if created == 0 {
        return Err(last_error("CreateRestrictedToken failed"));
    }
    let restricted = OwnedHandle(restricted);
    add_user_to_token_default_dacl(restricted.0)?;
    Ok(restricted)
}

/// Mirrors PostgreSQL's Windows `check_root`: both Administrators and the
/// legacy Power Users group require a restricted server token.
pub(crate) fn process_requires_restricted_token() -> std::io::Result<bool> {
    let admin_sid = builtin_sid(DOMAIN_ALIAS_RID_ADMINS as u32)?;
    let power_users_sid = builtin_sid(DOMAIN_ALIAS_RID_POWER_USERS as u32)?;
    let mut is_admin = 0;
    let admin_check = unsafe { CheckTokenMembership(null_mut(), admin_sid.0, &mut is_admin) };
    if admin_check == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut is_power_user = 0;
    let power_check =
        unsafe { CheckTokenMembership(null_mut(), power_users_sid.0, &mut is_power_user) };
    if power_check == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(is_admin != 0 || is_power_user != 0)
}

/// Starts the PostgreSQL server with the same restricted-token policy as
/// upstream `pg_ctl`: Administrators and Power Users are deny-only, unrelated
/// privileges are removed, and the large-page and traverse privileges remain.
pub(crate) fn spawn_with_restricted_token(
    command: &std::process::Command,
) -> std::io::Result<Child> {
    let restricted_token = restricted_server_token()?;

    // NUL device handles replicate `Stdio::null()` so the server keeps the
    // same stdio behavior as the regular spawn path.
    let nul_input = open_nul_handle()?;
    let nul_output = open_nul_handle()?;
    let nul_error = open_nul_handle()?;

    let program_wide = wide_nul(command.get_program())?;
    let mut command_line = build_command_line(command)?;
    let environment = build_environment_block(command)?;
    let current_dir_wide = command
        .get_current_dir()
        .map(|dir| wide_nul(dir.as_os_str()))
        .transpose()?;

    let inherited_handles = [nul_input.0, nul_output.0, nul_error.0];
    let attributes = ProcThreadAttributeList::for_inherited_handles(&inherited_handles)?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: nul_input.0,
            hStdOutput: nul_output.0,
            hStdError: nul_error.0,
            ..Default::default()
        },
        lpAttributeList: attributes.list,
    };
    let mut process_info = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessAsUserW(
            restricted_token.0,
            program_wide.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr() as *const c_void,
            current_dir_wide
                .as_ref()
                .map_or(null(), |wide| wide.as_ptr()),
            &startup.StartupInfo,
            &mut process_info,
        )
    };
    if created == 0 {
        return Err(last_error("CreateProcessAsUserW failed"));
    }
    let process = OwnedHandle(process_info.hProcess);
    let thread = OwnedHandle(process_info.hThread);
    resume_process(&process, &thread)?;

    Ok(Child::from_raw(
        process.into_raw(),
        process_info.dwProcessId,
    ))
}

fn resume_process(process: &OwnedHandle, thread: &OwnedHandle) -> std::io::Result<()> {
    let previous_count = unsafe { ResumeThread(thread.0) };
    if previous_count == u32::MAX {
        let error = last_error("ResumeThread failed");
        unsafe {
            TerminateProcess(process.0, 1);
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
fn create_pipe() -> std::io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read_handle: HANDLE = null_mut();
    let mut write_handle: HANDLE = null_mut();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let ok = unsafe { CreatePipe(&mut read_handle, &mut write_handle, &attributes, 0) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let read_handle = OwnedHandle(read_handle);
    let write_handle = OwnedHandle(write_handle);
    let inheritance_cleared =
        unsafe { SetHandleInformation(read_handle.0, HANDLE_FLAG_INHERIT, 0) };
    if inheritance_cleared == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((read_handle, write_handle))
}

fn wide_nul(value: &OsStr) -> std::io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "process value contains a NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn build_command_line(command: &std::process::Command) -> std::io::Result<Vec<u16>> {
    let mut line = Vec::new();
    push_quoted(&mut line, command.get_program())?;
    for argument in command.get_args() {
        line.push(b' ' as u16);
        push_quoted(&mut line, argument)?;
    }
    line.push(0);
    Ok(line)
}

fn push_quoted(line: &mut Vec<u16>, value: &OsStr) -> std::io::Result<()> {
    line.push(b'"' as u16);
    let mut backslashes = 0_usize;
    for unit in value.encode_wide() {
        if unit == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "process argument contains a NUL",
            ));
        }
        if unit == b'\\' as u16 {
            backslashes += 1;
            continue;
        }
        if unit == b'"' as u16 {
            line.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2 + 1));
        } else {
            line.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
        }
        backslashes = 0;
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
    line.push(b'"' as u16);
    Ok(())
}

fn build_environment_block(command: &std::process::Command) -> std::io::Result<Vec<u16>> {
    use std::ffi::OsString;

    // The explicit Unicode block preserves the normal `Command` contract while
    // applying Windows' case-insensitive environment-key semantics.
    let mut entries: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    for (key, value) in command.get_envs() {
        entries.retain(|(existing, _)| !environment_keys_equal(existing, key));
        if let Some(value) = value {
            entries.push((key.to_os_string(), value.to_os_string()));
        }
    }
    entries.sort_by_cached_key(|(key, _)| key.to_string_lossy().to_uppercase());

    let mut block = Vec::new();
    for (key, value) in entries {
        let key_wide: Vec<u16> = key.encode_wide().collect();
        let value_wide: Vec<u16> = value.encode_wide().collect();
        if key_wide.contains(&0) || value_wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "process environment contains a NUL",
            ));
        }
        block.extend(key_wide);
        block.push(b'=' as u16);
        block.extend(value_wide);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn environment_keys_equal(left: &OsStr, right: &OsStr) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn open_nul_handle() -> std::io::Result<OwnedHandle> {
    let name: Vec<u16> = OsStr::new("NUL").encode_wide().chain(once(0)).collect();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OwnedHandle(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_handle_list_excludes_an_inheritable_sentinel() {
        use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, INFINITE, WaitForSingleObject,
        };

        let _spawn_lock = crate::lock_spawn_tests();
        let (sentinel_read, sentinel_write) = create_pipe().expect("create sentinel pipe");
        let nul_input = open_nul_handle().expect("open child stdin");
        let nul_output = open_nul_handle().expect("open child stdout");
        let nul_error = open_nul_handle().expect("open child stderr");

        let system_root = std::env::var_os("SystemRoot").expect("Windows system root");
        let mut command = std::process::Command::new(
            std::path::PathBuf::from(system_root).join("System32/ping.exe"),
        );
        command.args(["-n", "30", "127.0.0.1"]);
        let program_wide = wide_nul(command.get_program()).expect("encode program path");
        let mut command_line = build_command_line(&command).expect("encode command line");

        let inherited_handles = [nul_input.0, nul_output.0, nul_error.0];
        let attributes = ProcThreadAttributeList::for_inherited_handles(&inherited_handles)
            .expect("create explicit child handle list");
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: nul_input.0,
                hStdOutput: nul_output.0,
                hStdError: nul_error.0,
                ..Default::default()
            },
            lpAttributeList: attributes.list,
        };
        let mut process_info = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                program_wide.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                null(),
                null(),
                &startup.StartupInfo,
                &mut process_info,
            )
        };
        assert_ne!(created, 0, "CreateProcessW failed: {}", last_error("probe"));
        let process = OwnedHandle(process_info.hProcess);
        let thread = OwnedHandle(process_info.hThread);
        resume_process(&process, &thread).expect("resume handle-list probe");

        drop(sentinel_write);
        let child_state = unsafe { WaitForSingleObject(process.0, 0) };
        let peeked = unsafe {
            PeekNamedPipe(
                sentinel_read.0,
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        let peek_error = std::io::Error::last_os_error();

        unsafe {
            TerminateProcess(process.0, 1);
            WaitForSingleObject(process.0, INFINITE);
        }
        assert_eq!(
            child_state, WAIT_TIMEOUT,
            "probe child must still be alive while inheritance is observed"
        );
        assert_eq!(peeked, 0, "unlisted sentinel writer leaked into child");
        assert_eq!(
            peek_error.raw_os_error(),
            Some(ERROR_BROKEN_PIPE as i32),
            "sentinel pipe must have no writer after the parent copy closes"
        );
    }

    #[test]
    fn windows_quoting_doubles_trailing_backslashes_and_escapes_quotes() {
        let mut quoted = Vec::new();
        push_quoted(&mut quoted, OsStr::new("folder\\\\\"quoted\\\\")).expect("quote argument");
        let quoted = String::from_utf16(&quoted).expect("decode quoted argument");
        assert_eq!(quoted, "\"folder\\\\\\\\\\\"quoted\\\\\\\\\"");
    }
}
