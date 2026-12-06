//! Windows process creation with atomic assignment to an owned Job.
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::System::Console::{
    GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::KillOnCloseJob;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobLaunchError {
    Launch,
    Deadline,
}

/// Owns one exact process handle and the Job inherited by all its descendants.
pub struct JobChild {
    process: OwnedHandle,
    job: KillOnCloseJob,
}

impl JobChild {
    /// Starts an exact executable already assigned to its private kill-on-close Job.
    /// The child receives null stdin and the caller's live stdout and stderr.
    /// The named overrides are applied to the inherited environment; a None value
    /// removes a key. No PATH search, shell or alternate unowned launch occurs.
    pub fn launch(
        executable: &Path,
        args: &[&OsStr],
        directory: Option<&Path>,
        env_overrides: &[(&OsStr, Option<&OsStr>)],
        deadline: Instant,
    ) -> Result<Self, JobLaunchError> {
        if Instant::now() >= deadline {
            return Err(JobLaunchError::Deadline);
        }
        if !executable.is_absolute() || directory.is_some_and(|path| !path.is_absolute()) {
            return Err(JobLaunchError::Launch);
        }
        let program = wide_nul(executable.as_os_str())?;
        let directory = directory
            .map(|path| wide_nul(path.as_os_str()))
            .transpose()?;
        let mut line = command_line(executable.as_os_str(), args)?;
        let environment = environment_block(env_overrides)?;
        let null_device = OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .map_err(|_| JobLaunchError::Launch)?;
        // SAFETY: GetStdHandle returns borrowed process handles. Only duplicates
        // are owned here, and only these three handles are inherited by the child.
        let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let stdin = inheritable(null_device.as_raw_handle(), &null_device)?;
        let stdout = inheritable(stdout, &null_device)?;
        let stderr = inheritable(stderr, &null_device)?;
        let job = KillOnCloseJob::create().map_err(|_| JobLaunchError::Launch)?;
        let streams = [
            stdin.as_raw_handle(),
            stdout.as_raw_handle(),
            stderr.as_raw_handle(),
        ];
        let jobs = [job.handle().0];
        let attributes = ProcessAttributes::new(&streams, &jobs)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = streams[0];
        startup.StartupInfo.hStdOutput = streams[1];
        startup.StartupInfo.hStdError = streams[2];
        startup.lpAttributeList = attributes.list;
        // SAFETY: no arguments; preserve an existing interactive console but do
        // not open a new one when the independent helper was launched hidden.
        let window = if unsafe { GetConsoleWindow() }.is_null() {
            CREATE_NO_WINDOW
        } else {
            0
        };
        if Instant::now() >= deadline {
            return Err(JobLaunchError::Deadline);
        }
        let mut process = PROCESS_INFORMATION::default();
        // SAFETY: UTF-16 arguments and the two attribute handle arrays remain
        // live through the call. The Job-list attribute assigns the root at
        // creation (a rejected assignment must not launch an unowned process).
        let started = unsafe {
            CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                window | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                directory.as_ref().map_or(null(), |path| path.as_ptr()),
                &startup.StartupInfo,
                &mut process,
            )
        };
        if started == 0 {
            return Err(JobLaunchError::Launch);
        }
        // SAFETY: after successful creation, both handles are ours to close.
        let root = unsafe { OwnedHandle::from_raw_handle(process.hProcess) };
        drop(unsafe { OwnedHandle::from_raw_handle(process.hThread) });
        Ok(Self { process: root, job })
    }

    /// Returns an exit code only when the root is signaled and the Job is empty.
    pub fn try_wait(&self) -> Result<Option<u32>, &'static str> {
        // SAFETY: owned process handle, and a zero-duration observation.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => {}
            _ => return Err("process_wait_failed"),
        }
        if self.job.active_processes()? != 0 {
            return Ok(None);
        }
        let mut exit = 0;
        // SAFETY: the original root is signaled and exit is valid DWORD storage.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut exit) } == 0 {
            return Err("process_exit_code_unavailable");
        }
        Ok(Some(exit))
    }

    /// Requests termination of this Job only. This is not proof of shutdown;
    /// callers must continue to observe the same child with try_wait.
    pub fn terminate(&self) -> Result<(), &'static str> {
        self.job.terminate()
    }
}

fn inheritable(handle: HANDLE, fallback: &std::fs::File) -> Result<OwnedHandle, JobLaunchError> {
    let source = if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        fallback.as_raw_handle()
    } else {
        handle
    };
    let mut duplicate = null_mut();
    // SAFETY: duplicate a live standard/file handle in this same process, with
    // inheritance enabled only on the duplicate. The original is never closed here.
    let result = unsafe {
        let current = GetCurrentProcess();
        DuplicateHandle(
            current,
            source,
            current,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if result == 0 {
        return Err(JobLaunchError::Launch);
    }
    // SAFETY: DuplicateHandle allocated a handle owned by this process.
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate) })
}

struct ProcessAttributes<'a> {
    _buffer: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _handles: std::marker::PhantomData<&'a [HANDLE]>,
}

impl<'a> ProcessAttributes<'a> {
    fn new(streams: &'a [HANDLE; 3], jobs: &'a [HANDLE; 1]) -> Result<Self, JobLaunchError> {
        let mut bytes = 0;
        // SAFETY: documented size query with no destination buffer.
        let sized = unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes) };
        if sized != 0
            || bytes == 0
            || std::io::Error::last_os_error().raw_os_error()
                != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        {
            return Err(JobLaunchError::Launch);
        }
        let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        // SAFETY: aligned buffer sized by the native query, retained with the attribute list.
        if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut bytes) } == 0 {
            return Err(JobLaunchError::Launch);
        }
        let attributes = Self {
            _buffer: buffer,
            list,
            _handles: std::marker::PhantomData,
        };
        for (key, handles) in [
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, streams.as_slice()),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_slice()),
        ] {
            // SAFETY: both arrays are borrowed for the lifetime of the initialized list.
            if unsafe {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    key as usize,
                    handles.as_ptr().cast(),
                    size_of_val(handles),
                    null_mut(),
                    null(),
                )
            } == 0
            {
                return Err(JobLaunchError::Launch);
            }
        }
        Ok(attributes)
    }
}

impl Drop for ProcessAttributes<'_> {
    fn drop(&mut self) {
        // SAFETY: the initialized list is still backed by _buffer during Drop.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn wide_nul(value: &OsStr) -> Result<Vec<u16>, JobLaunchError> {
    let wide = value
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(JobLaunchError::Launch);
    }
    Ok(wide)
}

fn command_line(program: &OsStr, args: &[&OsStr]) -> Result<Vec<u16>, JobLaunchError> {
    // Match the Windows C-runtime argv rules, including empty arguments, quoted
    // paths, and runs of backslashes before a quote or the closing delimiter.
    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    let mut line = Vec::new();
    for (index, arg) in std::iter::once(program)
        .chain(args.iter().copied())
        .enumerate()
    {
        if index != 0 {
            line.push(b' ' as u16);
        }
        line.push(QUOTE);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            match unit {
                0 => return Err(JobLaunchError::Launch),
                BACKSLASH => {
                    slashes += 1;
                    continue;
                }
                QUOTE => line.extend(std::iter::repeat_n(BACKSLASH, slashes + 1)),
                _ => {}
            }
            line.extend(std::iter::repeat_n(BACKSLASH, slashes));
            slashes = 0;
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
        line.push(QUOTE);
    }
    line.push(0);
    Ok(line)
}

fn environment_block(overrides: &[(&OsStr, Option<&OsStr>)]) -> Result<Vec<u16>, JobLaunchError> {
    fn compare(left: &[u16], right: &[u16]) -> Ordering {
        // SAFETY: both environment keys are terminated wide strings.
        unsafe { CompareStringOrdinal(left.as_ptr(), -1, right.as_ptr(), -1, 1) }.cmp(&CSTR_EQUAL)
    }
    let mut entries = std::env::vars_os()
        .map(|(key, value)| Ok((wide_nul(&key)?, wide_nul(&value)?)))
        .collect::<Result<Vec<_>, JobLaunchError>>()?;
    for &(key, value) in overrides {
        let key = wide_nul(key)?;
        entries.retain(|(old, _)| compare(old, &key) != Ordering::Equal);
        if let Some(value) = value {
            entries.push((key, wide_nul(value)?));
        }
    }
    entries.sort_by(|(left, _), (right, _)| compare(left, right));
    let mut block = Vec::new();
    for (key, value) in entries {
        block.extend_from_slice(&key[..key.len() - 1]);
        block.push(b'=' as u16);
        block.extend(value);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}
