use std::{
    ffi::c_void,
    mem::size_of,
    os::windows::io::AsRawHandle,
    process::Child,
    time::{Duration, Instant},
};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};

/// Owns a Windows Job Object configured to terminate every assigned child
/// when this handle closes, including abrupt parent-process termination.
pub struct KillOnCloseJob {
    // Windows kernel handles are process-wide values and may be closed from
    // any thread. Keeping the value as an integer avoids incorrectly
    // inheriting the pointer-shaped HANDLE wrapper's non-Send marker.
    handle: isize,
}

impl KillOnCloseJob {
    pub fn assign(child: &Child) -> Result<Self, &'static str> {
        // SAFETY: null security attributes/name request an unnamed job
        // owned by this process; the returned handle is closed in Drop.
        let handle = unsafe { CreateJobObjectW(None, None) }.map_err(|_| "job_create_failed")?;
        let mut information = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `information` is a live value of the exact class/size
        // supplied to SetInformationJobObject.
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const information).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured.is_err() {
            // SAFETY: handle is live and not exposed elsewhere.
            let _ = unsafe { CloseHandle(handle) };
            return Err("job_configure_failed");
        }
        let process_handle = HANDLE(child.as_raw_handle());
        // SAFETY: Child owns a live process handle. AssignProcessToJobObject
        // duplicates no ownership; the child stays in the job until exit.
        if unsafe { AssignProcessToJobObject(handle, process_handle) }.is_err() {
            // SAFETY: handle is live and not exposed elsewhere.
            let _ = unsafe { CloseHandle(handle) };
            return Err("job_assign_failed");
        }
        Ok(Self {
            handle: handle.0 as isize,
        })
    }

    /// Terminates only this already-owned job and waits for it to become empty.
    /// Drop remains the fallback on errors; callers must not equate an error
    /// with permission to delete files that may still be in use.
    pub fn terminate_and_wait(self, timeout: Duration) -> Result<(), &'static str> {
        // SAFETY: this is the live, exclusively owned job created by assign.
        unsafe { TerminateJobObject(HANDLE(self.handle as *mut c_void), 1) }
            .map_err(|_| "job_terminate_failed")?;
        self.wait_until_empty(timeout)
    }

    fn wait_until_empty(&self, timeout: Duration) -> Result<(), &'static str> {
        let started = Instant::now();
        loop {
            let mut information = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: the owned handle stays live; the buffer matches the
            // requested class and size. No external process is enumerated.
            unsafe {
                QueryInformationJobObject(
                    Some(HANDLE(self.handle as *mut c_void)),
                    JobObjectBasicAccountingInformation,
                    (&raw mut information).cast::<c_void>(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
            }
            .map_err(|_| "job_status_failed")?;
            if information.ActiveProcesses == 0 {
                return Ok(());
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err("job_exit_timeout");
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        // SAFETY: this type exclusively owns the job handle.
        let _ = unsafe { CloseHandle(HANDLE(self.handle as *mut c_void)) };
    }
}

#[cfg(test)]
#[path = "windows_job_tests.rs"]
mod tests;
