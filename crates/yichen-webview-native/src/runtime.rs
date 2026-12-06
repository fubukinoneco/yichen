//! Selection of the explicitly qualified WebView2 runtime; profiles remain caller-owned.

use std::fs;
use std::io::Read;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_RELEASE_CHANNELS, COREWEBVIEW2_RELEASE_CHANNELS_BETA,
    COREWEBVIEW2_RELEASE_CHANNELS_CANARY, COREWEBVIEW2_RELEASE_CHANNELS_DEV,
    COREWEBVIEW2_RELEASE_CHANNELS_STABLE, GetAvailableCoreWebView2BrowserVersionString,
    GetAvailableCoreWebView2BrowserVersionStringWithOptions, ICoreWebView2_2,
    ICoreWebView2Controller, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{CoreWebView2EnvironmentOptions, take_pwstr};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{Interface, PCWSTR, PWSTR};

pub const BUNDLED_DIRECTORY: &str = "runtime/webview2";
const RECEIPT: &str = "runtime/webview2-runtime-manifest.json";
const PACKAGED_SELECTION: &str = "runtime/webview2-selection.json";
const MAX_RECEIPT_BYTES: u64 = 8 * 1024 * 1024;
const SELECTION_POLICY: &str = include_str!("../../../third_party/webview2/runtime-selection.json");
const RELEASE_CHANNELS: &str = "WEBVIEW2_RELEASE_CHANNELS";
static PROCESS_CHANNEL: OnceLock<Result<(), &'static str>> = OnceLock::new();

#[derive(Clone, Copy)]
enum RuntimeChannel {
    Stable,
    Beta,
    Dev,
    Canary,
}

impl RuntimeChannel {
    fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            "dev" => Ok(Self::Dev),
            "canary" => Ok(Self::Canary),
            _ => Err("webview2.selection_policy_invalid"),
        }
    }

    fn environment_value(self) -> &'static str {
        // The environment syntax uses channel indices, not the SDK bit mask.
        match self {
            Self::Stable => "0",
            Self::Beta => "1",
            Self::Dev => "2",
            Self::Canary => "3",
        }
    }

    fn sdk_mask(self) -> COREWEBVIEW2_RELEASE_CHANNELS {
        match self {
            Self::Stable => COREWEBVIEW2_RELEASE_CHANNELS_STABLE,
            Self::Beta => COREWEBVIEW2_RELEASE_CHANNELS_BETA,
            Self::Dev => COREWEBVIEW2_RELEASE_CHANNELS_DEV,
            Self::Canary => COREWEBVIEW2_RELEASE_CHANNELS_CANARY,
        }
    }
}

pub fn selection_policy() -> Result<(String, String), &'static str> {
    let (mode, version, _) = selection_details()?;
    Ok((mode, version))
}

fn selection_details() -> Result<(String, String, RuntimeChannel), &'static str> {
    let policy: serde_json::Value =
        serde_json::from_str(SELECTION_POLICY).map_err(|_| "webview2.selection_policy_invalid")?;
    let mode = policy["distribution_mode"]
        .as_str()
        .ok_or("webview2.selection_policy_invalid")?;
    let version = policy["required_version"]
        .as_str()
        .ok_or("webview2.selection_policy_invalid")?;
    if policy["schema_version"].as_u64() != Some(1)
        || policy["platform"] != "windows-x86_64"
        || !matches!(
            mode,
            "system_registered" | "fixed_version" | "bundled_preview"
        )
    {
        return Err("webview2.selection_policy_invalid");
    }
    RuntimeVersion::parse(version)?;
    let channel = RuntimeChannel::parse(
        policy["channel"]
            .as_str()
            .ok_or("webview2.selection_policy_invalid")?,
    )?;
    Ok((mode.to_owned(), version.to_owned(), channel))
}

/// Select the compiled channel before Wry/Tauri creates an environment, without
/// replacing its profile, arguments, language, or UI-thread creation machinery.
/// This changes only this process's environment (and inherited child environments).
pub fn prepare_creation() -> Result<(), &'static str> {
    let (mode, _, channel) = selection_details()?;
    if matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
        // The verified private folder takes precedence; its existing owner selects it.
        return Ok(());
    }
    prepare_system_creation(channel)
}

fn prepare_system_creation(channel: RuntimeChannel) -> Result<(), &'static str> {
    if std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_some() {
        return Err("webview2.creation_runtime_override_rejected");
    }
    let expected = channel.environment_value();
    (*PROCESS_CHANNEL.get_or_init(|| {
        check_inherited_channel(std::env::var_os(RELEASE_CHANNELS).as_deref(), expected)?;
        // SAFETY: this Windows-only boundary uses the thread-safe Windows process
        // environment. OnceLock serializes the sole write; callers cannot pick a value.
        unsafe { std::env::set_var(RELEASE_CHANNELS, expected) };
        Ok(())
    }))?;
    if std::env::var_os(RELEASE_CHANNELS).as_deref() != Some(std::ffi::OsStr::new(expected)) {
        return Err("webview2.creation_channel_changed");
    }
    Ok(())
}

fn check_inherited_channel(
    value: Option<&std::ffi::OsStr>,
    expected: &str,
) -> Result<(), &'static str> {
    if value.is_some_and(|value| value != std::ffi::OsStr::new(expected)) {
        return Err("webview2.creation_channel_override_rejected");
    }
    Ok(())
}

/// Query the same single channel used for creation. Return the numeric policy
/// version only after the loader's full version and channel identity match.
/// This availability query never substitutes for attesting the live controller.
pub fn available_selected_system_version() -> Result<String, &'static str> {
    let (mode, required, channel) = selection_details()?;
    if mode != "system_registered" {
        return Err("webview2.selection_policy_invalid");
    }
    prepare_creation()?;
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: this locally owned options object is not shared with another thread.
    unsafe { options.set_release_channels(channel.sdk_mask()) };
    let options = ICoreWebView2EnvironmentOptions::from(options);
    let mut result = PWSTR::null();
    // SAFETY: the system-folder sentinel and options live throughout the SDK call;
    // take_pwstr releases any returned allocation on both success and failure.
    let status = unsafe {
        GetAvailableCoreWebView2BrowserVersionStringWithOptions(
            PCWSTR::null(),
            &options,
            &mut result,
        )
    };
    let observed = if result.is_null() {
        String::new()
    } else {
        take_pwstr(result)
    };
    status.map_err(|error| {
        if error.code() == windows::core::HRESULT::from_win32(2) {
            "webview2.selected_channel_unavailable"
        } else {
            "webview2.runtime_loader_failed"
        }
    })?;
    let channel_name = match channel {
        RuntimeChannel::Stable => "stable",
        RuntimeChannel::Beta => "beta",
        RuntimeChannel::Dev => "dev",
        RuntimeChannel::Canary => "canary",
    };
    if !matches_controller_version(&observed, &required, "system_registered", channel_name) {
        return Err("webview2.required_system_runtime_unavailable");
    }
    Ok(required)
}

pub fn check_profile_for_version(profile: &Path, version: &str) -> Result<(), &'static str> {
    check_profile_version(profile, RuntimeVersion::parse(version)?)
}

/// Checks the created environment, including the system-runtime path. The
/// registry and a page's user-agent string are not execution evidence.
pub fn check_controller_version(
    controller: &ICoreWebView2Controller,
    expected: &str,
) -> Result<(), &'static str> {
    RuntimeVersion::parse(expected)?;
    let policy: serde_json::Value =
        serde_json::from_str(SELECTION_POLICY).map_err(|_| "webview2.selection_policy_invalid")?;
    let channel = policy["channel"]
        .as_str()
        .ok_or("webview2.selection_policy_invalid")?;
    let mode = policy["distribution_mode"]
        .as_str()
        .ok_or("webview2.selection_policy_invalid")?;
    if !matches_controller_version(&controller_version(controller)?, expected, mode, channel) {
        return Err("webview2.runtime_version_mismatch");
    }
    Ok(())
}

fn matches_controller_version(observed: &str, expected: &str, mode: &str, channel: &str) -> bool {
    // An explicit browser folder reports a numeric version. Its source channel
    // belongs to the sealed bundle receipt, not an invented SDK suffix.
    if matches!(mode, "fixed_version" | "bundled_preview") {
        return observed == expected;
    }
    if mode != "system_registered" {
        return false;
    }
    // Registered non-stable environments retain their exact SDK channel suffix.
    match channel {
        "stable" => observed == expected,
        "beta" | "dev" | "canary" => observed == format!("{expected} {channel}"),
        _ => false,
    }
}

pub fn controller_version(controller: &ICoreWebView2Controller) -> Result<String, &'static str> {
    let core =
        unsafe { controller.CoreWebView2() }.map_err(|_| "webview2.controller_unavailable")?;
    let environment = unsafe {
        core.cast::<ICoreWebView2_2>()
            .map_err(|_| "webview2.controller_unavailable")?
            .Environment()
    }
    .map_err(|_| "webview2.controller_unavailable")?;
    let mut value = PWSTR::null();
    let status = unsafe { environment.BrowserVersionString(&mut value) };
    let observed = if value.is_null() {
        String::new()
    } else {
        take_pwstr(value)
    };
    status.map_err(|_| "webview2.runtime_version_unavailable")?;
    Ok(observed)
}

/// Reads only the browser process belonging to this live controller. A loader
/// query or installation record cannot identify the executable actually in use.
pub fn controller_image_path(
    controller: &ICoreWebView2Controller,
) -> Result<PathBuf, &'static str> {
    let mut process_id = 0;
    // SAFETY: callers supply their live controller on its owning UI thread.
    let core =
        unsafe { controller.CoreWebView2() }.map_err(|_| "webview2.controller_unavailable")?;
    unsafe { core.BrowserProcessId(&mut process_id) }
        .map_err(|_| "webview2.browser_process_unavailable")?;
    if process_id == 0 {
        return Err("webview2.browser_process_unavailable");
    }
    // SAFETY: the PID comes only from this controller; no external PID is accepted.
    let process = OwnedHandle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }
            .map_err(|_| "webview2.browser_process_unavailable")?,
    );
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: path owns a writable buffer of length characters for the duration.
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }
    .map_err(|_| "webview2.browser_process_unavailable")?;
    if length == 0 || length as usize >= path.len() {
        return Err("webview2.browser_process_unavailable");
    }
    let actual = PathBuf::from(std::ffi::OsString::from_wide(&path[..length as usize]));
    fs::canonicalize(actual).map_err(|_| "webview2.browser_process_unavailable")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RuntimeVersion([u32; 4]);

impl RuntimeVersion {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        let parts = value.split('.').collect::<Vec<_>>();
        if parts.len() != 4 {
            return Err("webview2.runtime_version_invalid");
        }
        let mut numbers = [0; 4];
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("webview2.runtime_version_invalid");
            }
            numbers[index] = part
                .parse()
                .map_err(|_| "webview2.runtime_version_invalid")?;
        }
        if numbers == [0; 4] {
            return Err("webview2.runtime_version_invalid");
        }
        Ok(Self(numbers))
    }
}

#[derive(Debug, Clone)]
pub struct BundledRuntime {
    directory: PathBuf,
    version: String,
}

impl BundledRuntime {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Refuse observed downgrades without modifying or recovering browser data.
    pub fn check_profile(&self, user_data_folder: &Path) -> Result<(), &'static str> {
        check_profile_version(user_data_folder, RuntimeVersion::parse(&self.version)?)
    }

    /// Tauri selects FixedRuntime through a process-local override. WebView2
    /// ignores that override for elevated hosts; never silently use another engine.
    pub fn check_host(&self) -> Result<(), &'static str> {
        let mut token = HANDLE::default();
        // SAFETY: only this process's read-only token is requested and owned below.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(|_| "webview2.host_context_unavailable")?;
        let token = OwnedHandle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        // SAFETY: elevation and size are initialized buffers of the declared size.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
        }
        .map_err(|_| "webview2.host_context_unavailable")?;
        if size as usize != std::mem::size_of::<TOKEN_ELEVATION>() || elevation.TokenIsElevated != 0
        {
            return Err("webview2.standard_user_required");
        }
        Ok(())
    }

    /// Attests the actual engine chosen by the loader, not just its version string.
    pub fn check_controller(
        &self,
        controller: &ICoreWebView2Controller,
    ) -> Result<(), &'static str> {
        let actual = controller_image_path(controller)?;
        let expected = self.directory.join("msedgewebview2.exe");
        let expected =
            fs::canonicalize(expected).map_err(|_| "webview2.bundled_runtime_unavailable")?;
        if !actual
            .as_os_str()
            .as_encoded_bytes()
            .eq_ignore_ascii_case(expected.as_os_str().as_encoded_bytes())
        {
            return Err("webview2.runtime_location_mismatch");
        }
        Ok(())
    }

    pub fn from_program_root(program_root: &Path) -> Result<Self, &'static str> {
        if !program_root.is_absolute() {
            return Err("webview2.program_root_invalid");
        }
        let directory = program_root.join(BUNDLED_DIRECTORY);
        require_plain_path(&directory, true)?;
        let (mode, required) = selection_policy()?;
        if !matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
            return Err("webview2.unselected_bundle_present");
        }
        let selection_path = program_root.join(PACKAGED_SELECTION);
        require_plain_path(&selection_path, false).map_err(|_| "webview2.packaged_selection_unavailable")?;
        let mut selection = Vec::new();
        fs::File::open(selection_path)
            .and_then(|file| file.take(64 * 1024 + 1).read_to_end(&mut selection))
            .map_err(|_| "webview2.packaged_selection_unavailable")?;
        if selection != SELECTION_POLICY.as_bytes() {
            return Err("webview2.packaged_selection_mismatch");
        }
        let receipt_path = program_root.join(RECEIPT);
        require_plain_path(&receipt_path, false)?;
        let metadata = fs::metadata(&receipt_path).map_err(|_| "webview2.receipt_unavailable")?;
        if metadata.len() > MAX_RECEIPT_BYTES {
            return Err("webview2.receipt_invalid");
        }
        let bytes = fs::read(receipt_path).map_err(|_| "webview2.receipt_unavailable")?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES {
            return Err("webview2.receipt_invalid");
        }
        let receipt: serde_json::Value =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
                .map_err(|_| "webview2.receipt_invalid")?;
        let version = receipt_version(&receipt)?;
        if receipt["distribution_mode"] != mode.as_str() || version != required.as_str() {
            return Err("webview2.runtime_receipt_selection_mismatch");
        }
        for name in [
            "msedgewebview2.exe",
            "msedge.dll",
            "icudtl.dat",
            "resources.pak",
        ] {
            require_plain_path(&directory.join(name), false)?;
        }
        let observed = available_version(&directory)?;
        if observed != version {
            return Err("webview2.runtime_version_mismatch");
        }
        Ok(Self {
            directory,
            version: version.to_owned(),
        })
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this wrapper only owns handles returned by successful Open calls.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn check_profile_version(profile: &Path, selected: RuntimeVersion) -> Result<(), &'static str> {
    let browser_data = profile.join("EBWebView");
    match fs::symlink_metadata(&browser_data) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("webview2.profile_unavailable"),
        Ok(_) => require_plain_path(&browser_data, true)?,
    }
    if fs::read_dir(&browser_data)
        .map_err(|_| "webview2.profile_unavailable")?
        .next()
        .is_none()
    {
        return Ok(());
    }
    let marker = browser_data.join("Last Version");
    require_plain_path(&marker, false).map_err(|_| "webview2.profile_version_unknown")?;
    if fs::metadata(&marker)
        .map_err(|_| "webview2.profile_version_unknown")?
        .len()
        > 128
    {
        return Err("webview2.profile_version_unknown");
    }
    let value = fs::read_to_string(marker).map_err(|_| "webview2.profile_version_unknown")?;
    let observed =
        RuntimeVersion::parse(value.trim()).map_err(|_| "webview2.profile_version_unknown")?;
    if observed > selected {
        return Err("webview2.profile_runtime_downgrade_rejected");
    }
    Ok(())
}

fn receipt_version(receipt: &serde_json::Value) -> Result<&str, &'static str> {
    if receipt.get("schema_version").and_then(|v| v.as_u64()) != Some(1)
        || receipt.get("runtime_id").and_then(|v| v.as_str()) != Some("webview2")
        || receipt.get("platform").and_then(|v| v.as_str()) != Some("windows-x86_64")
    {
        return Err("webview2.receipt_invalid");
    }
    let version = receipt
        .get("runtime_version")
        .and_then(|v| v.as_str())
        .ok_or("webview2.receipt_invalid")?;
    RuntimeVersion::parse(version)?;
    Ok(version)
}

fn require_plain_path(path: &Path, directory: bool) -> Result<(), &'static str> {
    for ancestor in path.ancestors() {
        let metadata =
            fs::symlink_metadata(ancestor).map_err(|_| "webview2.bundled_runtime_unavailable")?;
        if metadata.file_attributes() & 0x400 != 0 || metadata.file_type().is_symlink() {
            return Err("webview2.runtime_link_rejected");
        }
        let must_be_directory = ancestor != path || directory;
        if must_be_directory != metadata.is_dir() || (!must_be_directory && !metadata.is_file()) {
            return Err("webview2.bundled_runtime_unavailable");
        }
    }
    Ok(())
}

/// Uses the installed SDK loader, not a registry observation or a launched browser.
/// The selected environment must still be checked when a real WebView is created.
pub fn available_version(directory: &Path) -> Result<String, &'static str> {
    require_plain_path(directory, true)?;
    let mut folder = directory.as_os_str().encode_wide().collect::<Vec<_>>();
    if folder.contains(&0) {
        return Err("webview2.runtime_path_invalid");
    }
    folder.push(0);
    loader_version(PCWSTR(folder.as_ptr()))
}

pub fn available_system_version() -> Result<String, &'static str> {
    loader_version(PCWSTR::null())
}

fn loader_version(folder: PCWSTR) -> Result<String, &'static str> {
    let mut result = PWSTR::null();
    // SAFETY: folder is null or a live NUL-terminated input; the SDK owns
    // the returned allocation, released by take_pwstr on both success and failure.
    let status = unsafe { GetAvailableCoreWebView2BrowserVersionString(folder, &mut result) };
    let version = if result.is_null() {
        String::new()
    } else {
        take_pwstr(result)
    };
    status.map_err(|_| "webview2.runtime_loader_failed")?;
    RuntimeVersion::parse(&version)?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::{RuntimeVersion, check_profile_version, receipt_version};
    use serde_json::json;

    #[test]
    #[ignore = "explicit project-owned runtime folder; observes the SDK without creating a browser"]
    fn explicit_runtime_folder_loader_evidence() {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::{PCWSTR, PWSTR};

        let directory = std::path::PathBuf::from(
            std::env::var_os("YICHEN_TEST_RUNTIME_FOLDER").expect("explicit runtime folder"),
        );
        let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let actual = directory.canonicalize().unwrap();
        assert!(actual.starts_with(project.join(".validation")));
        assert!(std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_none());
        super::require_plain_path(&directory, true).unwrap();
        let mut folder = directory.as_os_str().encode_wide().collect::<Vec<_>>();
        assert!(!folder.contains(&0));
        folder.push(0);
        let mut version = PWSTR::null();
        // Keep the original SDK string: a private preview may report a different
        // channel form than system discovery, which is what this probe resolves.
        let status = unsafe {
            super::GetAvailableCoreWebView2BrowserVersionString(
                PCWSTR(folder.as_ptr()),
                &mut version,
            )
        };
        let observed = if version.is_null() {
            String::new()
        } else {
            super::take_pwstr(version)
        };
        eprintln!(
            "{}",
            json!({"kind": "explicit_runtime_folder_loader", "sdk_version": observed,
                "status": status.as_ref().err().map(|error| error.code().0),
                "browser_created": false})
        );
        status.expect("SDK must recognize the explicitly supplied folder");
        assert!(!observed.is_empty());
    }

    #[test]
    fn creation_channel_is_one_exact_channel_not_a_fallback_mask() {
        for (name, value, mask) in [
            ("stable", "0", 1),
            ("beta", "1", 2),
            ("dev", "2", 4),
            ("canary", "3", 8),
        ] {
            let channel = super::RuntimeChannel::parse(name).unwrap();
            assert_eq!(channel.environment_value(), value);
            assert_eq!(channel.sdk_mask().0, mask);
            assert_eq!(super::check_inherited_channel(None, value), Ok(()));
            assert_eq!(
                super::check_inherited_channel(Some(std::ffi::OsStr::new(value)), value),
                Ok(())
            );
            for invalid in ["", "all", "0,1", "1,0", " 1", "1 ", "beta", "4"] {
                assert!(
                    super::check_inherited_channel(Some(std::ffi::OsStr::new(invalid)), value)
                        .is_err(),
                    "{name}: {invalid}"
                );
            }
        }
        for invalid in ["", "Beta", " beta", "beta ", "stable,beta", "unknown"] {
            assert!(super::RuntimeChannel::parse(invalid).is_err());
        }
    }

    #[test]
    fn process_selection_is_sticky_and_conflicting_overrides_fail_closed() {
        for case in [
            "absent", "same", "other", "multiple", "empty", "changed", "removed", "folder",
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "runtime::tests::creation_channel_process_probe",
                    "--ignored",
                ])
                .env("YICHEN_TEST_CREATION_CHANNEL_CASE", case)
                .env_remove(super::RELEASE_CHANNELS)
                .env_remove("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER");
            match case {
                "same" => {
                    child.env(super::RELEASE_CHANNELS, "1");
                }
                "other" => {
                    child.env(super::RELEASE_CHANNELS, "0");
                }
                "multiple" => {
                    child.env(super::RELEASE_CHANNELS, "1,0");
                }
                "empty" => {
                    child.env(super::RELEASE_CHANNELS, "");
                }
                "folder" => {
                    child.env("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", "C:\\not-a-runtime");
                }
                _ => {}
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{case}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    #[ignore = "owned child process only; isolates process environment changes"]
    fn creation_channel_process_probe() {
        let case = std::env::var("YICHEN_TEST_CREATION_CHANNEL_CASE").unwrap();
        let original = std::env::var_os(super::RELEASE_CHANNELS);
        let result = super::prepare_system_creation(super::RuntimeChannel::Beta);
        if matches!(case.as_str(), "other" | "multiple" | "empty" | "folder") {
            assert!(result.is_err());
            assert_eq!(std::env::var_os(super::RELEASE_CHANNELS), original);
            return;
        }
        assert_eq!(result, Ok(()));
        assert_eq!(std::env::var(super::RELEASE_CHANNELS).unwrap(), "1");
        assert_eq!(
            super::prepare_system_creation(super::RuntimeChannel::Beta),
            Ok(())
        );
        if matches!(case.as_str(), "changed" | "removed") {
            // SAFETY: only this dedicated Windows test child owns the mutation.
            unsafe {
                if case == "changed" {
                    std::env::set_var(super::RELEASE_CHANNELS, "0");
                } else {
                    std::env::remove_var(super::RELEASE_CHANNELS);
                }
            }
            let changed = std::env::var_os(super::RELEASE_CHANNELS);
            assert_eq!(
                super::prepare_system_creation(super::RuntimeChannel::Beta),
                Err("webview2.creation_channel_changed")
            );
            assert_eq!(std::env::var_os(super::RELEASE_CHANNELS), changed);
        }
    }

    #[test]
    #[ignore = "explicit host availability check; does not create a browser or identity"]
    fn selected_system_runtime_is_available_on_this_host() {
        let result = super::available_selected_system_version();
        eprintln!("selected-system-runtime: {result:?}");
        assert_eq!(
            result,
            super::selection_policy().map(|(_, version)| version)
        );
    }

    #[test]
    fn selected_fixed_runtime_is_explicit_and_does_not_accept_preview_or_other_versions() {
        let (mode, version) = super::selection_policy().unwrap();
        assert_eq!(mode, "fixed_version");
        assert_eq!(version, "157.0.4341.60");
        let policy: serde_json::Value = serde_json::from_str(super::SELECTION_POLICY).unwrap();
        assert_eq!(policy["channel"], "stable");
        assert_eq!(policy["acceptance"], "release_candidate");
        assert!(super::matches_controller_version(
            "157.0.4341.60",
            &version,
            &mode,
            "stable"
        ));
        for observed in [
            "157.0.4341.24",
            "157.0.4341.24 beta",
            "157.0.4341.60 beta",
            "157.0.4341.60 dev",
            "157.0.4341.60 canary",
            "157.0.4341.61",
            "157.0.4341.60 extra",
        ] {
            assert!(!super::matches_controller_version(
                observed, &version, &mode, "stable"
            ));
        }
    }

    #[test]
    fn environment_identity_includes_only_the_selected_exact_channel() {
        let version = "157.0.4341.16";
        assert!(super::matches_controller_version(
            "157.0.4341.16 beta",
            version,
            "system_registered",
            "beta"
        ));
        assert!(super::matches_controller_version(
            version,
            version,
            "system_registered",
            "stable"
        ));
        for observed in [
            version,
            "157.0.4341.16 dev",
            "157.0.4341.16 canary",
            "157.0.4341.16 beta extra",
            "157.0.4341.17 beta",
            "157.0.4341.16  beta",
        ] {
            assert!(
                !super::matches_controller_version(observed, version, "system_registered", "beta"),
                "{observed}"
            );
        }
        assert!(super::matches_controller_version(
            version,
            version,
            "fixed_version",
            "stable"
        ));
        assert!(!super::matches_controller_version(
            version, version, "unknown", "stable"
        ));
    }

    #[test]
    fn runtime_versions_are_four_numeric_parts_not_product_versions() {
        let current = RuntimeVersion::parse("157.0.4341.16").unwrap();
        assert!(current < RuntimeVersion::parse("158.0.1.0").unwrap());
        for invalid in [
            "0.0.0.0",
            "0.00.00",
            "157.0.4341.16 dev",
            "157.0.4341.16.1",
            "1..2.3",
            "-1.0.0.0",
        ] {
            assert!(RuntimeVersion::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_system_version_or_another_runtime_receipt_cannot_substitute_for_the_bundle() {
        let valid = json!({"schema_version": 1, "runtime_id": "webview2",
            "platform": "windows-x86_64", "runtime_version": "157.0.4341.16"});
        assert_eq!(receipt_version(&valid), Ok("157.0.4341.16"));
        for (key, replacement) in [
            ("schema_version", json!(2)),
            ("runtime_id", json!("beichen-sidecar")),
            ("platform", json!("windows-arm64")),
            ("runtime_version", json!("0.00.00")),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = replacement;
            assert!(receipt_version(&invalid).is_err());
        }
    }

    #[test]
    fn a_private_bundle_binds_the_packaged_policy_and_receipt_to_the_compiled_selection() {
        let root = std::env::temp_dir().join(format!("yichen-runtime-policy-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(root.join(super::BUNDLED_DIRECTORY)).unwrap();
        let selection = root.join(super::PACKAGED_SELECTION);
        let check = || super::BundledRuntime::from_program_root(&root).unwrap_err();
        assert_eq!(check(), "webview2.packaged_selection_unavailable");
        std::fs::write(&selection, br#"{"distribution_mode":"bundled_preview"}"#).unwrap();
        assert_eq!(check(), "webview2.packaged_selection_mismatch");
        std::fs::write(&selection, super::SELECTION_POLICY).unwrap();

        let (_, version) = super::selection_policy().unwrap();
        let mut receipt = json!({"schema_version":1, "runtime_id":"webview2", "platform":"windows-x86_64",
            "runtime_version":version, "distribution_mode":"bundled_preview"});
        std::fs::write(root.join(super::RECEIPT), serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert_eq!(check(), "webview2.runtime_receipt_selection_mismatch");
        receipt["distribution_mode"] = json!("fixed_version");
        receipt["runtime_version"] = json!("157.0.4341.61");
        std::fs::write(root.join(super::RECEIPT), serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert_eq!(check(), "webview2.runtime_receipt_selection_mismatch");
    }

    #[test]
    fn profiles_are_never_erased_or_downgraded_to_make_a_bundle_start() {
        let root = std::env::temp_dir().join(format!(
            "yichen-webview-version-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let selected = RuntimeVersion::parse("157.0.4341.16").unwrap();
        assert_eq!(check_profile_version(&root, selected), Ok(()));
        let browser = root.join("EBWebView");
        std::fs::create_dir(&browser).unwrap();
        assert_eq!(check_profile_version(&root, selected), Ok(()));
        let marker = browser.join("Last Version");
        std::fs::write(&marker, "158.0.0.1").unwrap();
        assert_eq!(
            check_profile_version(&root, selected),
            Err("webview2.profile_runtime_downgrade_rejected")
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "158.0.0.1");
        std::fs::write(&marker, "157.0.4341.15").unwrap();
        assert_eq!(check_profile_version(&root, selected), Ok(()));
        std::fs::write(&marker, "unknown").unwrap();
        assert_eq!(
            check_profile_version(&root, selected),
            Err("webview2.profile_version_unknown")
        );
        std::fs::remove_file(&marker).unwrap();
        std::fs::write(browser.join("preserved-test-data"), b"saved").unwrap();
        assert_eq!(
            check_profile_version(&root, selected),
            Err("webview2.profile_version_unknown")
        );
        assert_eq!(
            std::fs::read(browser.join("preserved-test-data")).unwrap(),
            b"saved"
        );
        let owned = root.canonicalize().unwrap();
        assert!(owned.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        std::fs::remove_dir_all(owned).unwrap();
    }
}
