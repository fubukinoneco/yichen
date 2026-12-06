use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::Webview;
use yichen_webview_native::browser_profile::{read_browser_profile, read_fixture_cookie_persistence};

use super::loopback::PROFILE_COOKIE_NAME;
use crate::browser::{BrowserContext, storage};

const READ_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn report(
    webview: Result<Webview, &'static str>,
    owner: &BrowserContext,
    url: &str,
    phase: &'static str,
) {
    let Ok(webview) = webview else {
        eprintln!("[browser-real-e2e] native_profile: phase={phase} unavailable=webview");
        return;
    };
    let url = url.to_owned();
    let (profile_send, profile_receive) = tokio::sync::oneshot::channel();
    let (cookie_send, cookie_receive) = tokio::sync::oneshot::channel();
    let cookie_send = Arc::new(Mutex::new(Some(cookie_send)));
    let dispatch = webview.with_webview(move |platform| {
        let controller = platform.controller();
        let profile = read_browser_profile(&controller, &platform.environment());
        let readable = profile.is_ok();
        let _ = profile_send.send(profile);
        if !readable { return; }

        let completion_send = Arc::clone(&cookie_send);
        if let Err(error) = read_fixture_cookie_persistence(
            &controller, &url, PROFILE_COOKIE_NAME, move |result| {
                if let Ok(mut send) = completion_send.lock() && let Some(send) = send.take() {
                    let _ = send.send(result);
                }
            },
        ) && let Ok(mut send) = cookie_send.lock() && let Some(send) = send.take() {
            let _ = send.send(Err(error));
        }
    });
    if dispatch.is_err() {
        eprintln!("[browser-real-e2e] native_profile: phase={phase} unavailable=dispatch");
        return;
    }

    match tokio::time::timeout(READ_TIMEOUT, profile_receive).await {
        Ok(Ok(Ok(actual))) => {
            let expected = storage::open_profile(owner);
            let binding_matches = expected.as_ref().is_ok_and(|expected| expected.require_live_profile(
                &actual.user_data_folder, &actual.profile_directory,
            ).is_ok());
            let database_present = binding_matches && fs::symlink_metadata(actual.profile_directory.join("Network/Cookies"))
                .is_ok_and(|metadata| metadata.is_file());
            eprintln!("[browser-real-e2e] native_profile: phase={phase} binding_matches={binding_matches} browser_pid={} in_private={} udf_units={} cookie_db_present={database_present}",
                actual.browser_process_id, actual.in_private, actual.user_data_folder.as_os_str().encode_wide().count());
        }
        Ok(Ok(Err(error))) => {
            eprintln!("[browser-real-e2e] native_profile: phase={phase} unavailable={} hresult={:?}", error.stage, error.hresult);
            return;
        }
        _ => {
            eprintln!("[browser-real-e2e] native_profile: phase={phase} unavailable=readback");
            return;
        }
    }

    match tokio::time::timeout(READ_TIMEOUT, cookie_receive).await {
        Ok(Ok(Ok(Some(cookie)))) => eprintln!("[browser-real-e2e] native_cookie: phase={phase} present=true session={} expires_unix_seconds={}", cookie.is_session, cookie.expires_unix_seconds),
        Ok(Ok(Ok(None))) => eprintln!("[browser-real-e2e] native_cookie: phase={phase} present=false"),
        Ok(Ok(Err(error))) => eprintln!("[browser-real-e2e] native_cookie: phase={phase} unavailable={} hresult={:?}", error.stage, error.hresult),
        _ => eprintln!("[browser-real-e2e] native_cookie: phase={phase} unavailable=readback"),
    }
}
