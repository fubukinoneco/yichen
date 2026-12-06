use std::path::Path;
use tauri::Manager;

#[derive(Clone)]
pub struct SelectedRuntime {
    pub version: String,
    #[cfg(windows)]
    bundled: Option<yichen_webview_native::runtime::BundledRuntime>,
}

impl SelectedRuntime {
    #[cfg(windows)]
    pub(crate) fn bundled_runtime(&self) -> Option<&yichen_webview_native::runtime::BundledRuntime> {
        self.bundled.as_ref()
    }

    pub fn configure(&self, config: &mut tauri::utils::config::Config) {
        #[cfg(windows)]
        if let Some(runtime) = &self.bundled {
            config.bundle.windows.webview_install_mode =
                tauri::utils::config::WebviewInstallMode::FixedRuntime {
                    path: runtime.directory().to_path_buf(),
                };
        }
        #[cfg(not(windows))]
        let _ = config;
    }

    pub fn install(&self, app: &tauri::AppHandle) -> Result<(), String> {
        #[cfg(windows)]
        {
            prepare_creation()?;
            yichen_webview_native::runtime::check_profile_for_version(
                &app.path()
                    .app_local_data_dir()
                    .map_err(|_| "webview2.profile_unavailable")?,
                &self.version,
            )?;
            app.manage(self.clone());
        }
        #[cfg(not(windows))]
        let _ = app;
        Ok(())
    }
}

pub fn select_runtime(program_root: &Path) -> Result<SelectedRuntime, String> {
    #[cfg(windows)]
    {
        prepare_creation()?;
        let (mode, required) = yichen_webview_native::runtime::selection_policy()?;
        let fixed = program_root.join(yichen_webview_native::runtime::BUNDLED_DIRECTORY);
        let receipt = program_root.join("runtime/webview2-runtime-manifest.json");
        let absent = |path: &Path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
            let runtime =
                yichen_webview_native::runtime::BundledRuntime::from_program_root(program_root)?;
            runtime.check_host()?;
            if runtime.version() != required {
                return Err("webview2.runtime_version_mismatch".into());
            }
            return Ok(SelectedRuntime {
                version: runtime.version().to_owned(),
                bundled: Some(runtime),
            });
        }
        // The explicitly selected system runtime is not a missing-bundle
        // fallback. Reject a mixed candidate rather than silently choosing an engine.
        if !absent(&fixed) || !absent(&receipt) {
            return Err("webview2.unselected_bundle_present".into());
        }
        let version = yichen_webview_native::runtime::available_selected_system_version()?;
        if version != required {
            return Err("webview2.required_system_runtime_unavailable".into());
        }
        return Ok(SelectedRuntime {
            version,
            bundled: None,
        });
    }
    #[cfg(not(windows))]
    {
        let _ = program_root;
        Ok(SelectedRuntime {
            version: "system-webview".to_owned(),
        })
    }
}

pub fn prepare_creation() -> Result<(), &'static str> {
    #[cfg(windows)]
    yichen_webview_native::runtime::prepare_creation()?;
    Ok(())
}

pub fn check_profile(app: &tauri::AppHandle, profile: &Path) -> Result<(), &'static str> {
    prepare_creation()?;
    #[cfg(windows)]
    if let Some(runtime) = app.try_state::<SelectedRuntime>() {
        yichen_webview_native::runtime::check_profile_for_version(profile, &runtime.version)?;
    }
    #[cfg(not(windows))]
    let _ = (app, profile);
    Ok(())
}

pub fn check_created_webview(webview: &tauri::Webview) -> Result<(), &'static str> {
    prepare_creation()?;
    #[cfg(windows)]
    if let Some(runtime) = webview.app_handle().try_state::<SelectedRuntime>() {
        let runtime = runtime.inner().clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        webview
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
    let _ = webview;
    Ok(())
}
