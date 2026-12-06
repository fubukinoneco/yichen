use tauri::{AppHandle, Manager};

use super::storage::BrowserStorageError;
use crate::diagnostics::support_log::{BrowserOpenFailure, process_log};

pub(crate) use crate::diagnostics::support_log::{BrowserOpenCaller, BrowserOpenStage};

pub(crate) struct BrowserOpenCause {
    code: &'static str,
    native_code: Option<&'static str>,
    raw_os_error: Option<i32>,
}

impl From<&'static str> for BrowserOpenCause {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            native_code: None,
            raw_os_error: None,
        }
    }
}

impl From<BrowserStorageError> for BrowserOpenCause {
    fn from(error: BrowserStorageError) -> Self {
        Self {
            code: error.code,
            native_code: error.native_code,
            raw_os_error: error.raw_os_error,
        }
    }
}

#[cfg(windows)]
impl From<yichen_webview_native::browser_profile::BrowserProfileReadError> for BrowserOpenCause {
    fn from(error: yichen_webview_native::browser_profile::BrowserProfileReadError) -> Self {
        Self {
            code: "browser.profile_attestation_unavailable",
            native_code: Some(error.stage),
            raw_os_error: error.hresult,
        }
    }
}

impl BrowserOpenCause {
    pub(crate) fn tauri(code: &'static str, error: &tauri::Error) -> Self {
        // Keep a numeric code when the runtime returns one, never a message:
        // errors may include paths or URLs. Wry can log and discard its error
        // without surfacing it to Tauri's caller.
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
        let mut raw_os_error = None;
        for _ in 0..8 {
            let Some(error) = source else { break };
            if let Some(error) = error.downcast_ref::<std::io::Error>() {
                raw_os_error = error.raw_os_error();
                break;
            }
            source = error.source();
        }
        Self {
            raw_os_error,
            ..Self::from(code)
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BrowserOpenDiagnostics<'a> {
    pub app: Option<&'a AppHandle>,
    pub caller: BrowserOpenCaller,
    pub trace_id: Option<&'a str>,
}

impl BrowserOpenDiagnostics<'_> {
    pub(crate) fn fail(
        self,
        stage: BrowserOpenStage,
        cause: impl Into<BrowserOpenCause>,
    ) -> &'static str {
        let cause = cause.into();
        if let Some(log) = process_log() {
            let runtime = self
                .app
                .and_then(|app| app.try_state::<crate::webview2::SelectedRuntime>());
            log.record_browser_open_failure(BrowserOpenFailure {
                caller: self.caller,
                stage,
                error_code: cause.code,
                trace_id: self.trace_id,
                runtime_version: runtime.as_ref().map(|runtime| runtime.version.as_str()),
                native_code: cause.native_code,
                raw_os_error: cause.raw_os_error,
            });
        }
        cause.code
    }
}
