use std::sync::Arc;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE, ICoreWebView2Controller,
};
use webview2_com::{NavigationCompletedEventHandler, NavigationStartingEventHandler, ProcessFailedEventHandler};
use windows::core::BOOL;

use crate::{MainWebviewLifecycle, NativeWebviewError};

/// Main-frame events only. The callback must signal work, never wait on a process or COM operation.
pub fn install_main_webview_lifecycle_guard(
    controller: &ICoreWebView2Controller,
    changed: impl Fn(MainWebviewLifecycle) + Send + Sync + 'static,
) -> Result<(), NativeWebviewError> {
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|_| NativeWebviewError::LifecycleGuardInstallFailed)?;
    let changed = Arc::new(changed);
    let starting_changed = Arc::clone(&changed);
    let starting = NavigationStartingEventHandler::create(Box::new(move |_, _| {
        starting_changed(MainWebviewLifecycle::NavigationStarted);
        Ok(())
    }));
    let mut token = 0_i64;
    unsafe { core.add_NavigationStarting(&starting, &mut token) }
        .map_err(|_| NativeWebviewError::LifecycleGuardInstallFailed)?;
    let completed_changed = Arc::clone(&changed);
    let completed = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
        let mut success = BOOL::from(false);
        let success = args.is_some_and(|args| unsafe { args.IsSuccess(&mut success) }.is_ok() && success.as_bool());
        completed_changed(MainWebviewLifecycle::NavigationCompleted { success });
        Ok(())
    }));
    unsafe { core.add_NavigationCompleted(&completed, &mut token) }
        .map_err(|_| NativeWebviewError::LifecycleGuardInstallFailed)?;
    let failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
            if unsafe { args.ProcessFailedKind(&mut kind) }.is_ok() && owns_main_renderer(kind) {
                changed(if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
                    MainWebviewLifecycle::RendererUnresponsive
                } else { MainWebviewLifecycle::ProcessFailed });
            }
        }
        Ok(())
    }));
    unsafe { core.add_ProcessFailed(&failed, &mut token) }
        .map_err(|_| NativeWebviewError::LifecycleGuardInstallFailed)
}

fn owns_main_renderer(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> bool {
    matches!(kind, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED,
    };

    #[test]
    fn voice_guard_ignores_subframes_gpu_and_unrelated_processes() {
        for kind in [COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE] {
            assert!(owns_main_renderer(kind));
        }
        for kind in [COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED] {
            assert!(!owns_main_renderer(kind));
        }
    }
}
