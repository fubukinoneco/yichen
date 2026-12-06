use tauri::{AppHandle, Manager};
use yichen_runtime::{DataDirectory, DataRootLayout};

#[cfg(windows)]
#[path = "xingshi_migration_controller.rs"]
pub(crate) mod controller;

pub(crate) struct DesktopXingshiMigrationState {
    #[cfg(windows)]
    pub runtime: controller::MigrationRuntime,
}

impl DesktopXingshiMigrationState {
    pub fn new(layout: &DataRootLayout) -> Self {
        #[cfg(windows)]
        return Self { runtime: controller::MigrationRuntime::new(layout.directory(DataDirectory::Identities)) };
        #[cfg(not(windows))]
        { let _ = layout; Self {} }
    }
}

pub(crate) fn install_gateway(app: &AppHandle) -> Result<(), &'static str> {
    #[cfg(windows)]
    app.state::<crate::beichen::DesktopBeichenState>().attach_xingshi_migration_gateway(
        std::sync::Arc::new(controller::DesktopMigrationGateway { app: app.clone() }),
    )?;
    #[cfg(not(windows))]
    let _ = app;
    Ok(())
}

#[tauri::command]
pub(crate) async fn xingshi_migration_export(app: AppHandle, click_key: String) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    return tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopXingshiMigrationState>().runtime.register_export(&app, &click_key).map_err(str::to_owned)
    }).await.map_err(|_| "xingshi.migration.worker_unavailable".to_owned())?;
    #[cfg(not(windows))]
    { let _ = (app, click_key); Err("xingshi.migration.native_backend_unavailable".to_owned()) }
}

#[tauri::command]
pub(crate) async fn xingshi_migration_status(app: AppHandle, operation_id: String) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    return tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopXingshiMigrationState>().runtime.status_for_local_ui(&app, &operation_id).map_err(str::to_owned)
    }).await.map_err(|_| "xingshi.migration.worker_unavailable".to_owned())?;
    #[cfg(not(windows))]
    { let _ = (app, operation_id); Err("xingshi.migration.native_backend_unavailable".to_owned()) }
}

#[tauri::command]
pub(crate) async fn xingshi_migration_import(app: AppHandle, click_key: String)->Result<serde_json::Value,String> {
    let _=(app,click_key);
    Err("xingshi.migration.automatic_import_retired_use_reference".to_owned())
}

#[tauri::command]
pub(crate) async fn xingshi_migration_confirm(app: AppHandle, operation_id: String, expected_candidate_sha256: String, password: String)->Result<serde_json::Value,String> {
    let _=(app,operation_id,expected_candidate_sha256);
    let _password=zeroize::Zeroizing::new(password);
    Err("xingshi.migration.automatic_import_retired_use_reference".to_owned())
}

#[tauri::command]
pub(crate) async fn xingshi_migration_save(app: AppHandle, operation_id: String)->Result<serde_json::Value,String> {
    #[cfg(windows)]
    return tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopXingshiMigrationState>().runtime.save_export(&app,&operation_id).map_err(str::to_owned)
    })
        .await.map_err(|_|"xingshi.migration.worker_unavailable".to_owned())?;
    #[cfg(not(windows))]
    { let _=(app,operation_id); Err("xingshi.migration.native_backend_unavailable".to_owned()) }
}
