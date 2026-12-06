use std::path::PathBuf;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_13, ICoreWebView2Controller, ICoreWebView2Environment,
    ICoreWebView2Environment7,
};
use webview2_com::take_pwstr;
use windows::core::{BOOL, Interface, PWSTR};

pub struct NativeBrowserProfile {
    pub user_data_folder: PathBuf,
    pub profile_directory: PathBuf,
    pub browser_process_id: u32,
    pub in_private: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct BrowserProfileReadError {
    pub stage: &'static str,
    pub hresult: Option<i32>,
}

fn read<T>(stage: &'static str, result: windows::core::Result<T>) -> Result<T, BrowserProfileReadError> {
    result.map_err(|error| BrowserProfileReadError {
        stage,
        hresult: Some(error.code().0),
    })
}

/// Observes the profile of a live WebView2 on its owning UI thread. This is
/// separate from runtime version attestation and never changes profile data.
pub fn read_browser_profile(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
) -> Result<NativeBrowserProfile, BrowserProfileReadError> {
    let environment: ICoreWebView2Environment7 = read("environment_interface", environment.cast())?;
    let mut user_data_folder = PWSTR::null();
    // SAFETY: the caller supplies its live controller and environment on their
    // owning UI thread. Every COM out-pointer below is a live stack slot.
    let result = unsafe { environment.UserDataFolder(&mut user_data_folder) };
    let user_data_folder = PathBuf::from(take_pwstr(user_data_folder));
    read("environment_user_data_folder", result)?;

    let core = read("profile_controller", unsafe { controller.CoreWebView2() })?;
    let mut browser_process_id = 0;
    read("profile_browser_process_id", unsafe { core.BrowserProcessId(&mut browser_process_id) })?;
    let core: ICoreWebView2_13 = read("profile_interface", core.cast())?;
    let profile = read("controller_profile", unsafe { core.Profile() })?;
    let mut in_private = BOOL::from(false);
    read("profile_in_private", unsafe { profile.IsInPrivateModeEnabled(&mut in_private) })?;
    let mut profile_directory = PWSTR::null();
    let result = unsafe { profile.ProfilePath(&mut profile_directory) };
    let profile_directory = PathBuf::from(take_pwstr(profile_directory));
    read("profile_directory", result)?;
    if browser_process_id == 0 || !user_data_folder.is_absolute() || !profile_directory.is_absolute() {
        return Err(BrowserProfileReadError { stage: "profile_identity_invalid", hresult: None });
    }
    Ok(NativeBrowserProfile {
        user_data_folder,
        profile_directory,
        browser_process_id,
        in_private: in_private.as_bool(),
    })
}

#[cfg(feature = "browser-profile-e2e")]
#[derive(Clone, Copy)]
pub struct FixtureCookiePersistence {
    pub is_session: bool,
    pub expires_unix_seconds: f64,
}

/// Fixture-only native cookie metadata. The caller supplies the exact origin
/// and name of a synthetic cookie; its value is never read.
#[cfg(feature = "browser-profile-e2e")]
pub fn read_fixture_cookie_persistence(
    controller: &ICoreWebView2Controller,
    url: &str,
    cookie_name: &'static str,
    completion: impl FnOnce(Result<Option<FixtureCookiePersistence>, BrowserProfileReadError>) + 'static,
) -> Result<(), BrowserProfileReadError> {
    use webview2_com::GetCookiesCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
    use windows::core::HSTRING;

    // SAFETY: the caller runs on the controller's UI thread. The SDK retains
    // the completion handler for its asynchronous GetCookies call.
    let core = read("cookie_controller", unsafe { controller.CoreWebView2() })?;
    let core: ICoreWebView2_2 = read("cookie_interface", core.cast())?;
    let manager = read("cookie_manager", unsafe { core.CookieManager() })?;
    let callback = GetCookiesCompletedHandler::create(Box::new(move |status, list| {
        let evidence = (|| {
            read("cookie_list", status)?;
            let Some(list) = list else { return Ok(None); };
            let mut count = 0;
            read("cookie_count", unsafe { list.Count(&mut count) })?;
            for index in 0..count {
                let cookie = read("cookie_entry", unsafe { list.GetValueAtIndex(index) })?;
                let mut name = PWSTR::null();
                let result = unsafe { cookie.Name(&mut name) };
                let name = take_pwstr(name);
                read("cookie_name", result)?;
                if name == cookie_name {
                    let mut is_session = BOOL::from(false);
                    let mut expires_unix_seconds = -1.0;
                    read("cookie_is_session", unsafe { cookie.IsSession(&mut is_session) })?;
                    read("cookie_expires", unsafe { cookie.Expires(&mut expires_unix_seconds) })?;
                    return Ok(Some(FixtureCookiePersistence {
                        is_session: is_session.as_bool(),
                        expires_unix_seconds,
                    }));
                }
            }
            Ok(None)
        })();
        completion(evidence);
        Ok(())
    }));
    read("cookie_request", unsafe { manager.GetCookies(&HSTRING::from(url), &callback) })
}
