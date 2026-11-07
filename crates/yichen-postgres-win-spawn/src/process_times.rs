use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// An owned Windows process handle used only by opt-in diagnostic fixtures.
pub struct ProcessTimesHandle(HANDLE);

impl ProcessTimesHandle {
    pub fn open(process_id: u32) -> io::Result<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    /// Returns accumulated kernel plus user CPU in Windows 100 ns units.
    pub fn accumulated_cpu_time_100ns(&self) -> io::Result<u64> {
        let mut creation = empty_file_time();
        let mut exit = empty_file_time();
        let mut kernel = empty_file_time();
        let mut user = empty_file_time();
        let succeeded =
            unsafe { GetProcessTimes(self.0, &mut creation, &mut exit, &mut kernel, &mut user) };
        if succeeded == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file_time_ticks(kernel).saturating_add(file_time_ticks(user)))
    }
}

impl Drop for ProcessTimesHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = null_mut();
        }
    }
}

fn empty_file_time() -> FILETIME {
    FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }
}

fn file_time_ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}
