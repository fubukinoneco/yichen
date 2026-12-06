use std::io;
use std::process::ExitStatus;

/// Process handle wrapper mirroring the small subset of
/// `std::process::Child` used by the PostgreSQL runtime.
///
/// `std::process::Child` cannot be constructed from a raw handle on stable
/// Rust, so the restricted-token spawn path keeps its own handle while the
/// regular path delegates to `std::process::Child`.
pub enum Child {
    #[cfg(windows)]
    Windows(WindowsChild),
    Standard(std::process::Child),
}

impl Child {
    pub fn from_std(child: std::process::Child) -> Self {
        Child::Standard(child)
    }

    #[cfg(windows)]
    pub(crate) fn from_raw(handle: *mut std::ffi::c_void, process_id: u32) -> Self {
        Child::Windows(WindowsChild::new(Handle(handle), process_id))
    }

    pub fn id(&self) -> u32 {
        match self {
            #[cfg(windows)]
            Child::Windows(child) => child.process_id,
            Child::Standard(child) => child.id(),
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            #[cfg(windows)]
            Child::Windows(child) => child.try_wait(),
            Child::Standard(child) => child.try_wait(),
        }
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        match self {
            #[cfg(windows)]
            Child::Windows(child) => child.wait(),
            Child::Standard(child) => child.wait(),
        }
    }

    pub fn kill(&mut self) -> io::Result<()> {
        match self {
            #[cfg(windows)]
            Child::Windows(child) => child.kill(),
            Child::Standard(child) => child.kill(),
        }
    }
}

#[cfg(windows)]
pub struct WindowsChild {
    handle: Handle,
    process_id: u32,
}

#[cfg(windows)]
impl WindowsChild {
    pub(crate) fn new(handle: Handle, process_id: u32) -> Self {
        Self { handle, process_id }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let status = unsafe { WaitForSingleObject(self.handle.0, 0) };
        if status == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        if status == WAIT_TIMEOUT {
            return Ok(None);
        }
        self.exit_status().map(Some)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        use windows_sys::Win32::Foundation::WAIT_FAILED;
        use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

        let status = unsafe { WaitForSingleObject(self.handle.0, INFINITE) };
        if status == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        self.exit_status()
    }

    fn kill(&mut self) -> io::Result<()> {
        use windows_sys::Win32::System::Threading::TerminateProcess;

        let ok = unsafe { TerminateProcess(self.handle.0, 1) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn exit_status(&mut self) -> io::Result<ExitStatus> {
        use std::os::windows::process::ExitStatusExt;
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;

        // STILL_ACTIVE (0x103) means the process has not exited yet.
        const STILL_ACTIVE: u32 = 0x0000_0103;

        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(self.handle.0, &mut code) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if code == STILL_ACTIVE {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "postgres process is still running",
            ));
        }
        Ok(ExitStatus::from_raw(code))
    }
}

#[cfg(windows)]
pub(crate) struct Handle(*mut std::ffi::c_void);

#[cfg(windows)]
unsafe impl Send for Handle {}

#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}
