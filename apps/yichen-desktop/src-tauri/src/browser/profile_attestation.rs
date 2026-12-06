use tauri::{AppHandle, Webview};

use super::open_diagnostics::BrowserOpenCause;
use super::storage::BrowserDirectory;

pub(crate) fn check_profile_preflight(
    app: &AppHandle,
    profile: &BrowserDirectory,
) -> Result<(), BrowserOpenCause> {
    #[cfg(windows)]
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some() {
        return Err("browser.profile_override_rejected".into());
    }
    crate::webview2::check_profile(app, profile.path()).map_err(Into::into)
}

pub(crate) fn check_created_browser(
    webview: &Webview,
    profile: &BrowserDirectory,
) -> Result<(), BrowserOpenCause> {
    crate::webview2::check_created_webview(webview)?;
    #[cfg(windows)]
    {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        webview.with_webview(move |platform| {
            let actual = yichen_webview_native::browser_profile::read_browser_profile(
                &platform.controller(),
                &platform.environment(),
            );
            let _ = sender.send(actual);
        }).map_err(|error| BrowserOpenCause::tauri("browser.profile_attestation_unavailable", &error))?;
        let actual = receiver.recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "browser.profile_attestation_timeout")??;
        if actual.in_private {
            return Err("browser.profile_binding_mismatch".into());
        }
        profile.require_live_profile(&actual.user_data_folder, &actual.profile_directory)?;
    }
    #[cfg(not(windows))]
    let _ = profile;
    Ok(())
}
