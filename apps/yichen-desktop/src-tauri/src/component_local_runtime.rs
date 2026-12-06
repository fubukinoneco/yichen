//! Native assembly of the existing installer, source catalog and local realm.
//! This module does not review packages, grant consent or admit author code.

use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::component_local_activation::NativeLocalComponentActivationPort;
use crate::component_local_realm::DesktopComponentLocalRealmState;
use crate::component_package_install::DesktopComponentPackageInstallState;
use crate::desktop_instance::DesktopDataRootWriterLease;
use crate::postgres::DesktopPostgresState;

pub(crate) fn install(app: &AppHandle, data_root: &DataRootLayout) -> Result<(), &'static str> {
    if !cfg!(windows) {
        return Ok(());
    }
    if app
        .try_state::<DesktopComponentPackageInstallState>()
        .is_some()
        || app.try_state::<DesktopComponentLocalRealmState>().is_some()
    {
        return Err("component.local_bundle.host_already_installed");
    }
    let writer = app.state::<DesktopDataRootWriterLease>();
    let installer = DesktopComponentPackageInstallState::new(&writer)?;
    // Only a fresh native port leaf is created by the original realm. This
    // never opens the person's normal browser profile or scans old profiles.
    let profiles = data_root
        .directory(DataDirectory::ModuleStaging)
        .join("component-realms");
    let realms = DesktopComponentLocalRealmState::new(&writer, profiles)?;
    if !app.manage(installer) || !app.manage(realms) {
        return Err("component.local_bundle.host_already_installed");
    }
    Ok(())
}

pub(crate) fn bind_instance_retirement(
    app: &AppHandle,
    event_target: &Arc<Mutex<Option<AppHandle>>>,
) -> Result<(), &'static str> {
    if !cfg!(windows) {
        return Ok(());
    }
    let event_target = Arc::downgrade(event_target);
    app.state::<DesktopComponentState>()
        .bind_instance_retirement_sink(Arc::new(move |instance| {
            let target = event_target
                .upgrade()
                .ok_or("component.local_bundle.host_unavailable")?;
            let app = target
                .lock()
                .map_err(|_| "component.local_bundle.host_unavailable")?
                .clone()
                .ok_or("component.local_bundle.host_unavailable")?;
            app.try_state::<DesktopComponentLocalRealmState>()
                .ok_or("component.local_bundle.host_unavailable")?
                .retire_instance(
                    &app,
                    &instance.person_id,
                    &instance.workspace_id,
                    &instance.instance_id,
                )
        }))
}

/// Called after the original authenticated PostgreSQL activation, never from an
/// identity publication callback or a renderer-provided scope.
pub(crate) fn bind_authenticated_workspace(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    if !cfg!(windows) {
        return Ok(());
    }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let store = app
        .state::<DesktopPostgresState>()
        .mod_store_for_workspace(scope.profile.workspace_database_key())?;
    let installer = app
        .try_state::<DesktopComponentPackageInstallState>()
        .ok_or("component.local_bundle.host_unavailable")?;
    let owner = installer.bind_runtime_workspace(
        &identity,
        scope,
        &app.state::<DesktopDataRootWriterLease>(),
        &store,
    )?;
    identity.check_interconnect_scope(scope)?;
    let gate = NativeLocalComponentActivationPort::new(app.clone(), owner.clone())?;
    app.state::<DesktopComponentState>().bind_runtime_source(
        &identity,
        scope,
        owner,
        store,
        installer.host_session_ref().to_owned(),
        Arc::new(gate),
    )
}

pub(crate) fn retire_person(app: &AppHandle, person_id: &str) -> Result<(), &'static str> {
    match app.try_state::<DesktopComponentLocalRealmState>() {
        Some(realms) => realms.retire_person(app, person_id),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "component_local_runtime_tests.rs"]
mod tests;
