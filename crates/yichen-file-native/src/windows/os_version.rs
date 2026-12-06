use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::{HANDLE, RtlNtStatusToDosError};
use windows_sys::Win32::System::{
    LibraryLoader::{GetModuleHandleW, GetProcAddress},
    SystemInformation::{IMAGE_FILE_MACHINE_AMD64, OSVERSIONINFOEXW, OSVERSIONINFOW},
    SystemServices::VER_NT_WORKSTATION,
    Threading::GetCurrentProcess,
};

const NT_PLATFORM: u32 = 2; // VER_PLATFORM_WIN32_NT
const WINDOWS_11_FIRST_BUILD: u32 = 22000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowsVersionError {
    Win32(u32),
    Invalid,
}

pub(super) fn query_nt_version() -> Result<OSVERSIONINFOEXW, WindowsVersionError> {
    let mut version = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    // SAFETY: the declared size selects the EXW output structure.
    let status = unsafe {
        RtlGetVersion((&mut version as *mut OSVERSIONINFOEXW).cast::<OSVERSIONINFOW>())
    };
    if status < 0 {
        // SAFETY: status is the value returned by the NT call above.
        return Err(WindowsVersionError::Win32(unsafe {
            RtlNtStatusToDosError(status)
        }));
    }
    if version.dwPlatformId != NT_PLATFORM
        || version.dwMajorVersion == 0
        || version.dwBuildNumber == 0
        || !matches!(version.wProductType, 1..=3)
    {
        return Err(WindowsVersionError::Invalid);
    }
    Ok(version)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Windows11X64SupportError {
    Unsupported,
    Unavailable,
}

/// Exact client and native host architecture, with no filesystem or registry reads.
pub fn require_windows_11_x64() -> Result<(), Windows11X64SupportError> {
    check_platform(
        query_nt_version().map_err(|_| Windows11X64SupportError::Unavailable),
        native_machine,
    )
}

fn check_platform(
    version: Result<OSVERSIONINFOEXW, Windows11X64SupportError>,
    machine: impl FnOnce() -> Result<u16, Windows11X64SupportError>,
) -> Result<(), Windows11X64SupportError> {
    let version = version?;
    if version.dwMajorVersion != 10
        || version.dwMinorVersion != 0
        || version.dwBuildNumber < WINDOWS_11_FIRST_BUILD
        || u32::from(version.wProductType) != VER_NT_WORKSTATION
        || machine()? != IMAGE_FILE_MACHINE_AMD64
    {
        return Err(Windows11X64SupportError::Unsupported);
    }
    Ok(())
}

fn native_machine() -> Result<u16, Windows11X64SupportError> {
    type IsWow64Process2 = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;
    let module_name: Vec<u16> = "kernel32.dll".encode_utf16().chain([0]).collect();
    // Resolve from the already loaded system module. A static import could stop
    // an older Windows loader before YiChen can report that the OS is unsupported.
    // SAFETY: terminated module and export names; no new library is loaded.
    let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
    if module.is_null() {
        return Err(Windows11X64SupportError::Unavailable);
    }
    // SAFETY: the module is live and the API name is NUL-terminated.
    let function = unsafe { GetProcAddress(module, c"IsWow64Process2".as_ptr().cast()) }
        .ok_or(Windows11X64SupportError::Unavailable)?;
    // SAFETY: exact documented system ABI, current process, and two live USHORT outputs.
    let (result, host) = unsafe {
        let probe =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, IsWow64Process2>(function);
        let (mut process, mut host) = (0, 0);
        (probe(GetCurrentProcess(), &mut process, &mut host), host)
    };
    if result == 0 || host == 0 {
        return Err(Windows11X64SupportError::Unavailable);
    }
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_admission_rejects_win10_server_emulation_and_unproved_api() {
        let version = |major, minor, build, product_type| OSVERSIONINFOEXW {
            dwMajorVersion: major,
            dwMinorVersion: minor,
            dwBuildNumber: build,
            wProductType: product_type,
            ..Default::default()
        };
        let amd64 = || Ok(IMAGE_FILE_MACHINE_AMD64);
        for build in [22000, 26100, 26200, 26300, 28000] {
            assert_eq!(check_platform(Ok(version(10, 0, build, 1)), amd64), Ok(()));
        }
        for rejected in [
            version(10, 0, 19045, 1),
            version(10, 0, 21999, 1),
            version(10, 0, 26100, 2),
            version(10, 0, 26100, 3),
            version(11, 0, 28000, 1),
        ] {
            assert_eq!(
                check_platform(Ok(rejected), || panic!("must not probe architecture on rejected OS")),
                Err(Windows11X64SupportError::Unsupported),
            );
        }
        assert_eq!(check_platform(Ok(version(10, 0, 26100, 1)), || Ok(0xaa64)),
            Err(Windows11X64SupportError::Unsupported));
        assert_eq!(check_platform(Ok(version(10, 0, 26100, 1)), || Err(Windows11X64SupportError::Unavailable)),
            Err(Windows11X64SupportError::Unavailable));
        assert_eq!(check_platform(Err(Windows11X64SupportError::Unavailable), amd64),
            Err(Windows11X64SupportError::Unavailable));
    }
}
