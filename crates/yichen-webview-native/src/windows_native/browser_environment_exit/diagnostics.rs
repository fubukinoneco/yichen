use serde_json::{Value, json};
use std::sync::Arc;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_KIND, ICoreWebView2, ICoreWebView2_2, ICoreWebView2Environment5,
        ICoreWebView2Environment8,
    },
    ProcessInfosChangedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        },
    },
    core::{IUnknown, Interface},
};

use super::{BrowserEnvironmentExitObservation, ExitSignal};

#[derive(Default)]
pub(super) struct CallbackDiagnostics {
    count: u32,
    empty_args: u32,
    read_failures: u32,
    mismatches: u32,
    last_pid: Option<u32>,
    last_hresult: Option<i32>,
    last_thread_id: Option<u32>,
    callback_dropped: bool,
    process_changes: u32,
    process_last_thread_id: Option<u32>,
    process_registration_hresult: Option<i32>,
    same_environment: Option<bool>,
    environment_identity_hresult: Option<i32>,
    browser_handle_hresult: Option<i32>,
}

// This sentinel records the actual COM closure lifetime without retaining it.
pub(super) struct CallbackLifetime(Arc<ExitSignal>);

impl CallbackLifetime {
    pub(super) fn new(signal: Arc<ExitSignal>) -> Self {
        Self(signal)
    }
    pub(super) fn signal(&self) -> &ExitSignal {
        &self.0
    }
}

impl Drop for CallbackLifetime {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.diagnostics.lock() {
            state.callback_dropped = true;
        }
    }
}

pub(super) struct ProcessObservation {
    environment: ICoreWebView2Environment8,
    token: i64,
    browser: Option<BrowserProcess>,
}

struct BrowserProcess(HANDLE);

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Drop for ProcessObservation {
    fn drop(&mut self) {
        let _ = unsafe { self.environment.remove_ProcessInfosChanged(self.token) };
    }
}

pub(super) fn observe_environment(
    core: &ICoreWebView2,
    environment: &ICoreWebView2Environment5,
    signal: &Arc<ExitSignal>,
) -> Option<ProcessObservation> {
    let same_environment = (|| -> windows::core::Result<bool> {
        let core: ICoreWebView2_2 = core.cast()?;
        let actual: IUnknown = unsafe { core.Environment() }?.cast()?;
        let supplied: IUnknown = environment.cast()?;
        Ok(actual.as_raw() == supplied.as_raw())
    })();
    if let Ok(mut state) = signal.diagnostics.lock() {
        match same_environment {
            Ok(same) => state.same_environment = Some(same),
            Err(error) => state.environment_identity_hresult = Some(error.code().0),
        }
    }
    let result = (|| -> windows::core::Result<ProcessObservation> {
        let environment: ICoreWebView2Environment8 = environment.cast()?;
        // Retain the original process object, not a later lookup by a reusable PID.
        let browser = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, signal.browser_pid) } {
            Ok(handle) => Some(BrowserProcess(handle)),
            Err(error) => {
                if let Ok(mut state) = signal.diagnostics.lock() {
                    state.browser_handle_hresult = Some(error.code().0);
                }
                None
            }
        };
        let changed_signal = Arc::clone(signal);
        let callback = ProcessInfosChangedEventHandler::create(Box::new(move |_, _| {
            if let Ok(mut state) = changed_signal.diagnostics.lock() {
                state.process_changes = state.process_changes.saturating_add(1);
                state.process_last_thread_id = Some(unsafe { GetCurrentThreadId() });
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { environment.add_ProcessInfosChanged(&callback, &mut token) }?;
        Ok(ProcessObservation {
            environment,
            token,
            browser,
        })
    })();
    match result {
        Ok(observation) => Some(observation),
        Err(error) => {
            if let Ok(mut state) = signal.diagnostics.lock() {
                state.process_registration_hresult = Some(error.code().0);
            }
            None
        }
    }
}

pub(super) fn record(signal: &ExitSignal, pid: Option<u32>, hresult: Option<i32>) {
    let Ok(mut state) = signal.diagnostics.lock() else {
        return;
    };
    state.count = state.count.saturating_add(1);
    state.empty_args = state.empty_args.saturating_add(u32::from(pid.is_none()));
    state.read_failures = state
        .read_failures
        .saturating_add(u32::from(hresult.is_some()));
    state.mismatches = state.mismatches.saturating_add(u32::from(
        hresult.is_none() && pid.is_some_and(|pid| pid != signal.browser_pid),
    ));
    state.last_pid = pid;
    state.last_hresult = hresult;
    state.last_thread_id = Some(unsafe { GetCurrentThreadId() });
}

pub(super) fn snapshot(observation: &BrowserEnvironmentExitObservation) -> Value {
    let callbacks = observation
        .signal
        .diagnostics
        .lock()
        .map(|state| {
            json!({"count":state.count,"empty_args":state.empty_args,
            "read_failures":state.read_failures,"mismatches":state.mismatches,
            "last_pid":state.last_pid,"last_hresult":state.last_hresult,
            "last_thread_id":state.last_thread_id,"callback_dropped":state.callback_dropped,
            "process_changes":state.process_changes,"process_last_thread_id":state.process_last_thread_id,
            "process_registration_hresult":state.process_registration_hresult,
            "same_environment":state.same_environment,"environment_identity_hresult":state.environment_identity_hresult,
            "browser_handle_hresult":state.browser_handle_hresult})
        })
        .unwrap_or_else(|_| json!({"error":"diagnostic_lock_unavailable"}));
    // Only this retained environment is queried. An empty list is not proof
    // of resource release: WebView2 does not include every helper in this list.
    let processes = (|| -> windows::core::Result<Value> {
        let environment: ICoreWebView2Environment8 = observation.environment.cast()?;
        let infos = unsafe { environment.GetProcessInfos() }?;
        let mut count = 0;
        unsafe { infos.Count(&mut count) }?;
        let mut rows = Vec::new();
        for index in 0..count.min(32) {
            let info = unsafe { infos.GetValueAtIndex(index) }?;
            let mut pid = 0;
            let mut kind = COREWEBVIEW2_PROCESS_KIND(0);
            unsafe {
                info.ProcessId(&mut pid)?;
                info.Kind(&mut kind)?;
            }
            rows.push(json!({"pid":pid,"kind":kind.0}));
        }
        Ok(json!({"count":count,"truncated":count>32,"entries":rows}))
    })()
    .unwrap_or_else(|error| json!({"hresult":error.code().0}));
    let browser_process = observation
        ._process_observation
        .as_ref()
        .and_then(|observation| observation.browser.as_ref())
        .map(
            |browser| match unsafe { WaitForSingleObject(browser.0, 0) } {
                WAIT_OBJECT_0 => json!({"state":"exited"}),
                WAIT_TIMEOUT => json!({"state":"running"}),
                result => json!({"state":"unknown","wait_result":result.0}),
            },
        )
        .unwrap_or_else(|| json!({"state":"unavailable"}));
    json!({"schema_version":1,"original_browser_pid":observation.signal.browser_pid,
        "ui_thread_id":unsafe { GetCurrentThreadId() },
        "matched_exit":observation.has_exited(),"callbacks":callbacks,"processes":processes,
        "browser_process":browser_process})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_failures_and_mismatches_do_not_mark_exit() {
        let signal = ExitSignal {
            browser_pid: 42,
            state: std::sync::atomic::AtomicU8::new(super::super::PENDING),
            exited_at_unix_ms: std::sync::OnceLock::new(),
            diagnostics: std::sync::Mutex::new(CallbackDiagnostics::default()),
        };
        record(&signal, None, None);
        record(&signal, Some(0), Some(-1));
        record(&signal, Some(43), None);
        let state = signal.diagnostics.lock().unwrap();
        assert_eq!(
            (
                state.count,
                state.empty_args,
                state.read_failures,
                state.mismatches
            ),
            (3, 1, 1, 1)
        );
        assert!(!signal.has_exited());
    }

    #[test]
    fn callback_lifetime_observation_does_not_mark_browser_exit() {
        let signal = Arc::new(ExitSignal {
            browser_pid: 42,
            state: std::sync::atomic::AtomicU8::new(super::super::PENDING),
            exited_at_unix_ms: std::sync::OnceLock::new(),
            diagnostics: std::sync::Mutex::new(CallbackDiagnostics::default()),
        });
        let callback = CallbackLifetime::new(Arc::clone(&signal));
        assert!(!signal.diagnostics.lock().unwrap().callback_dropped);
        assert_eq!(callback.signal().browser_pid, 42);
        drop(callback);
        assert!(signal.diagnostics.lock().unwrap().callback_dropped);
        assert!(!signal.has_exited());
    }
}
