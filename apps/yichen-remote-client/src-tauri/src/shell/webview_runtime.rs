use tauri::Manager;

#[cfg(windows)]
#[derive(Clone)]
pub(super) struct SelectedRuntime {
    version: String,
    bundled: Option<yichen_webview_native::runtime::BundledRuntime>,
}

#[cfg(windows)]
impl SelectedRuntime {
    pub(super) fn bundled_runtime(&self) -> Option<&yichen_webview_native::runtime::BundledRuntime> {
        self.bundled.as_ref()
    }
}

pub(super) fn configure(context: &mut tauri::Context<tauri::Wry>) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (mode, required) = yichen_webview_native::runtime::selection_policy()?;
        let executable = std::env::current_exe().map_err(|_| "webview2.program_root_invalid")?;
        let root = executable.parent().ok_or("webview2.program_root_invalid")?;
        let fixed = root.join(yichen_webview_native::runtime::BUNDLED_DIRECTORY);
        let receipt = root.join("runtime/webview2-runtime-manifest.json");
        let absent = |path: &std::path::Path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
            let runtime = yichen_webview_native::runtime::BundledRuntime::from_program_root(root)?;
            runtime.check_host()?;
            if runtime.version() != required {
                return Err("webview2.runtime_version_mismatch".into());
            }
            context.config_mut().bundle.windows.webview_install_mode =
                tauri::utils::config::WebviewInstallMode::FixedRuntime {
                    path: runtime.directory().to_path_buf(),
                };
        } else {
            if !absent(&fixed) || !absent(&receipt) {
                return Err("webview2.unselected_bundle_present".into());
            }
            if yichen_webview_native::runtime::available_system_version()? != required {
                return Err("webview2.required_system_runtime_unavailable".into());
            }
        }
    }
    #[cfg(not(windows))]
    let _ = context;
    Ok(())
}

pub(super) fn check_profile(app: &tauri::AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (_, version) = yichen_webview_native::runtime::selection_policy()?;
        let bundled = if let tauri::utils::config::WebviewInstallMode::FixedRuntime { path } =
            &app.config().bundle.windows.webview_install_mode
        {
            let root = path
                .parent()
                .and_then(std::path::Path::parent)
                .ok_or("webview2.program_root_invalid")?;
            Some(yichen_webview_native::runtime::BundledRuntime::from_program_root(root)?)
        } else {
            None
        };
        let runtime = SelectedRuntime { version, bundled };
        yichen_webview_native::runtime::check_profile_for_version(
            &app.path()
                .app_local_data_dir()
                .map_err(|_| "webview2.profile_unavailable")?,
            &runtime.version,
        )?;
        app.manage(runtime);
    }
    #[cfg(not(windows))]
    let _ = app;
    Ok(())
}

pub(super) fn check_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(windows)]
    if let Some(runtime) = window.app_handle().try_state::<SelectedRuntime>() {
        let runtime = runtime.inner().clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        window
            .with_webview(move |platform| {
                let controller = platform.controller();
                let result = yichen_webview_native::runtime::check_controller_version(
                    &controller,
                    &runtime.version,
                )
                .and_then(|()| {
                    runtime
                        .bundled
                        .as_ref()
                        .map_or(Ok(()), |bundle| bundle.check_controller(&controller))
                });
                let _ = sender.send(result);
            })
            .map_err(|_| "webview2.controller_unavailable")?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "webview2.runtime_attestation_timeout")??;
    }
    #[cfg(not(windows))]
    let _ = window;
    Ok(())
}
