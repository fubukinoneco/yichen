//! Platform admission shared by the sealed Windows desktop and updater.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    Unsupported,
    Unavailable,
}

impl Rejection {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unsupported => "maintenance.platform.windows_11_x64_required",
            Self::Unavailable => "maintenance.platform.windows_11_x64_detection_unavailable",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::Unsupported => concat!("易辰 ", env!("CARGO_PKG_VERSION"), " 仅支持原生 x64 的 Windows 11 客户端。未更改程序或用户数据。\n\nYiChen ", env!("CARGO_PKG_VERSION"), " requires native x64 Windows 11 (client). No program or user data was changed."),
            Self::Unavailable => concat!("无法确认此设备满足易辰 ", env!("CARGO_PKG_VERSION"), " 的 Windows 11 x64 要求。未更改程序或用户数据。\n\nCould not verify the Windows 11 x64 requirement for YiChen ", env!("CARGO_PKG_VERSION"), ". No program or user data was changed."),
        }
    }
}

#[cfg(windows)]
pub fn require_windows_11_x64() -> Result<(), Rejection> {
    use yichen_file_native::Windows11X64SupportError;
    yichen_file_native::require_windows_11_x64().map_err(|error| match error {
        Windows11X64SupportError::Unsupported => Rejection::Unsupported,
        Windows11X64SupportError::Unavailable => Rejection::Unavailable,
    })
}

#[cfg(windows)]
fn requires_windows_11_x64(release: &str) -> bool {
    // An unrecognized build version must not turn off the host check.
    semver::Version::parse(release).map_or(true, |v| (v.major, v.minor, v.patch) >= (0, 2, 1))
}

pub fn admit_current_release() -> Result<(), Rejection> {
    #[cfg(windows)]
    if requires_windows_11_x64(env!("CARGO_PKG_VERSION")) {
        return require_windows_11_x64();
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::requires_windows_11_x64;

    #[test]
    fn internal_windows_11_policy_is_sticky_after_021() {
        for legacy in ["0.1.9", "0.2.0", "0.2.0-rc.1"] {
            assert!(!requires_windows_11_x64(legacy));
        }
        for modern in ["0.2.1", "0.2.1-rc.1", "0.2.2", "0.10.0", "1.0.0+build", "invalid"] {
            assert!(requires_windows_11_x64(modern));
        }
    }
}
