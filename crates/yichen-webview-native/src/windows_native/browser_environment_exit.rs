use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU8, Ordering},
};
use webview2_com::{
    BrowserProcessExitedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller, ICoreWebView2Environment, ICoreWebView2Environment5,
    },
};
use windows::core::Interface;

use crate::NativeWebviewError;

#[cfg(feature = "browser-exit-diagnostics")]
mod diagnostics;

const PENDING: u8 = 0;
const EXITED: u8 = 1;
const RETIRED: u8 = 2;

struct ExitSignal {
    browser_pid: u32,
    state: AtomicU8,
    exited_at_unix_ms: OnceLock<u64>,
    #[cfg(feature = "browser-exit-diagnostics")]
    diagnostics: std::sync::Mutex<diagnostics::CallbackDiagnostics>,
}

impl ExitSignal {
    fn observe(&self, browser_pid: u32) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|value| u64::try_from(value.as_millis()).ok());
        self.observe_at(browser_pid, now);
    }

    fn observe_at(&self, browser_pid: u32, now: Option<u64>) {
        if browser_pid == self.browser_pid
            && self
                .state
                .compare_exchange(PENDING, EXITED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            && let Some(now) = now.filter(|now| *now > 0)
        {
            let _ = self.exited_at_unix_ms.set(now);
        }
    }

    fn has_exited(&self) -> bool {
        self.state.load(Ordering::SeqCst) == EXITED
    }

    fn exited_at_unix_ms(&self) -> Option<u64> {
        self.has_exited()
            .then(|| self.exited_at_unix_ms.get().copied())
            .flatten()
    }

    fn retire(&self) {
        self.state.store(RETIRED, Ordering::SeqCst);
    }
}

/// Keeps the original environment alive only to observe its original browser's
/// exit. The owner must close its own views and keep pumping their UI thread.
/// Dropping this observation stops interest; it never closes or kills a browser.
pub struct BrowserEnvironmentExitObservation {
    environment: ICoreWebView2Environment5,
    token: i64,
    signal: Arc<ExitSignal>,
    #[cfg(feature = "browser-exit-diagnostics")]
    _process_observation: Option<diagnostics::ProcessObservation>,
}

impl BrowserEnvironmentExitObservation {
    pub fn has_exited(&self) -> bool {
        self.signal.has_exited()
    }

    /// Time of the first matching resource-release event, not of a later poll.
    /// An unavailable clock never invents a cache-retention starting point.
    pub fn exited_at_unix_ms(&self) -> Option<u64> {
        self.signal.exited_at_unix_ms()
    }

    #[cfg(feature = "browser-exit-diagnostics")]
    pub fn diagnostic_snapshot(&self) -> serde_json::Value {
        diagnostics::snapshot(self)
    }
}

impl Drop for BrowserEnvironmentExitObservation {
    fn drop(&mut self) {
        self.signal.retire();
        // SAFETY: token belongs only to this retained environment/registration.
        let _ = unsafe { self.environment.remove_BrowserProcessExited(self.token) };
    }
}

pub fn observe_browser_environment_exit(
    controller: &ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
) -> Result<BrowserEnvironmentExitObservation, NativeWebviewError> {
    let failed = NativeWebviewError::LifecycleGuardInstallFailed;
    // SAFETY: the caller supplies its live controller on its owning UI thread.
    let core = unsafe { controller.CoreWebView2() }.map_err(|_| failed)?;
    let mut browser_pid = 0;
    unsafe { core.BrowserProcessId(&mut browser_pid) }.map_err(|_| failed)?;
    if browser_pid == 0 {
        return Err(failed);
    }
    let environment: ICoreWebView2Environment5 = environment.cast().map_err(|_| failed)?;
    let signal = Arc::new(ExitSignal {
        browser_pid,
        state: AtomicU8::new(PENDING),
        exited_at_unix_ms: OnceLock::new(),
        #[cfg(feature = "browser-exit-diagnostics")]
        diagnostics: std::sync::Mutex::new(diagnostics::CallbackDiagnostics::default()),
    });
    let callback_signal = Arc::clone(&signal);
    #[cfg(feature = "browser-exit-diagnostics")]
    let callback_signal = diagnostics::CallbackLifetime::new(callback_signal);
    let callback = BrowserProcessExitedEventHandler::create(Box::new(move |_, args| {
        #[cfg(feature = "browser-exit-diagnostics")]
        let callback_signal = callback_signal.signal();
        if let Some(args) = args {
            let mut exited_pid = 0;
            // This event follows resource release, unlike Close or ProcessFailed.
            let read = unsafe { args.BrowserProcessId(&mut exited_pid) };
            #[cfg(feature = "browser-exit-diagnostics")]
            diagnostics::record(
                &callback_signal,
                Some(exited_pid),
                read.as_ref().err().map(|error| error.code().0),
            );
            if read.is_ok() {
                callback_signal.observe(exited_pid);
            }
        } else {
            #[cfg(feature = "browser-exit-diagnostics")]
            diagnostics::record(&callback_signal, None, None);
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { environment.add_BrowserProcessExited(&callback, &mut token) }.map_err(|_| failed)?;
    #[cfg(feature = "browser-exit-diagnostics")]
    let process_observation = diagnostics::observe_environment(&core, &environment, &signal);
    Ok(BrowserEnvironmentExitObservation {
        environment,
        token,
        signal,
        #[cfg(feature = "browser-exit-diagnostics")]
        _process_observation: process_observation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal() -> ExitSignal {
        ExitSignal {
            browser_pid: 42,
            state: AtomicU8::new(PENDING),
            exited_at_unix_ms: OnceLock::new(),
            #[cfg(feature = "browser-exit-diagnostics")]
            diagnostics: std::sync::Mutex::new(diagnostics::CallbackDiagnostics::default()),
        }
    }

    #[test]
    fn browser_exit_only_accepts_the_original_browser() {
        let signal = signal();
        signal.observe(0);
        signal.observe(43);
        assert!(!signal.has_exited());
        signal.observe(42);
        assert!(signal.has_exited());
        signal.observe(43);
        assert!(signal.has_exited());
    }

    #[test]
    fn browser_exit_late_notification_cannot_revive_retired_wait() {
        let signal = signal();
        signal.retire();
        signal.observe(42);
        assert!(!signal.has_exited());
        assert_eq!(signal.state.load(Ordering::SeqCst), RETIRED);
    }

    #[test]
    fn browser_exit_observations_do_not_share_completion() {
        let first = signal();
        let second = signal();
        first.observe(42);
        assert!(first.has_exited());
        assert!(!second.has_exited());
        first.retire();
        assert!(!first.has_exited());
    }

    #[test]
    fn browser_exit_timestamp_belongs_to_first_matching_event_only() {
        let signal = signal();
        signal.observe_at(43, Some(100));
        assert_eq!(signal.exited_at_unix_ms(), None);
        signal.observe_at(42, Some(200));
        signal.observe_at(42, Some(300));
        assert_eq!(signal.exited_at_unix_ms(), Some(200));
        signal.retire();
        signal.observe_at(42, Some(400));
        assert_eq!(signal.exited_at_unix_ms(), None);
    }

    #[test]
    fn browser_exit_missing_clock_does_not_become_a_later_poll_timestamp() {
        for now in [None, Some(0)] {
            let signal = signal();
            signal.observe_at(42, now);
            assert!(signal.has_exited());
            signal.observe_at(42, Some(300));
            assert_eq!(signal.exited_at_unix_ms(), None);
        }
    }
}
