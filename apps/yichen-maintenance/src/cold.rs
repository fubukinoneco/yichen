use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::activation;
use crate::data_scope::BackupDataScope;
use crate::{MaintenanceResult, tree};

mod release;
#[cfg(all(test, windows))]
mod tests;

pub(crate) use release::describe as probe_error;
#[cfg(windows)]
pub(crate) use release::probe_data_member;

#[derive(Debug)]
pub struct DataWriterLease { _file: File, data_root: PathBuf }

pub fn installation_digest(program_root: &Path) -> String {
    let canonical = program_root.to_string_lossy().to_lowercase();
    format!("{:x}", Sha256::digest(canonical.as_bytes()))
}

impl DataWriterLease {
    pub fn acquire(data_root: &Path) -> Result<Self, &'static str> {
        if !data_root.is_absolute()
            || data_root.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir))
            || (data_root.exists() && tree::safe_directory(data_root).is_err())
        { return Err("desktop.data_root_writer_lease_path_invalid"); }
        let path = data_root.join(tree::WRITER_LOCK);
        let parent = path.parent().ok_or("desktop.data_root_writer_lease_path_invalid")?;
        std::fs::create_dir_all(parent).map_err(|_| "desktop.data_root_writer_lease_unavailable")?;
        if tree::safe_directory(data_root).is_err() || tree::safe_directory(parent).is_err()
            || (path.exists() && tree::plain_file(&path).is_err())
        { return Err("desktop.data_root_writer_lease_path_invalid"); }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        let file = options.open(&path).map_err(|_| "desktop.data_root_writer_lease_unavailable")?;
        #[cfg(windows)]
        if winapi_util::file::information(&file)
            .map(|information| information.number_of_links() != 1).unwrap_or(true)
        { return Err("desktop.data_root_writer_lease_path_invalid"); }
        Ok(Self { _file: file, data_root: data_root.to_owned() })
    }

    pub(crate) fn owns_root(&self, canonical_root: &Path) -> bool {
        tree::canonical_root(&self.data_root).is_ok_and(|root| root == canonical_root)
    }
}

pub(crate) struct ColdLease {
    _writer: DataWriterLease,
    #[cfg(windows)]
    _installation: yichen_webview_native::NamedInstallationInstance,
}

#[derive(Clone, Copy)]
enum Proof<'a> {
    WholeProgram { data_scope: BackupDataScope },
    SelectedProgram { current: Option<&'a Path>, restore_data: Option<BackupDataScope> },
}

impl ColdLease {
    #[cfg(test)]
    pub(crate) fn wait(program: &Path, data: &Path, timeout: Duration) -> MaintenanceResult<Self> {
        Self::wait_for_whole_program(program, data, timeout, BackupDataScope::Full)
    }

    pub(crate) fn wait_for_whole_program(program: &Path, data: &Path, timeout: Duration,
        data_scope: BackupDataScope) -> MaintenanceResult<Self> {
        Self::wait_with(program, data, timeout, Proof::WholeProgram { data_scope })
    }

    #[cfg(windows)]
    pub(crate) fn wait_scoped_recovery(program: &Path, data: &Path, timeout: Duration,
        scope: BackupDataScope) -> MaintenanceResult<Self> {
        Self::wait_with(program, data, timeout, Proof::SelectedProgram { current: None, restore_data: Some(scope) })
    }

    pub(crate) fn wait_for_program_update(installation: &Path, current: &Path, data: &Path,
        timeout: Duration) -> MaintenanceResult<Self> {
        Self::wait_with(installation, data, timeout, Proof::SelectedProgram { current: Some(current), restore_data: None })
    }

    pub(crate) fn wait_for_selected_program(installation: &Path, data: &Path, timeout: Duration) -> MaintenanceResult<Self> {
        Self::wait_with(installation, data, timeout, Proof::SelectedProgram { current: None, restore_data: None })
    }

    fn wait_with(installation: &Path, data: &Path, timeout: Duration, proof: Proof<'_>) -> MaintenanceResult<Self> {
        use crate::installer_upgrade::progress;
        use release::Failure;

        let deadline = Instant::now().checked_add(timeout).ok_or("maintenance.cold_stop_timeout_invalid")?;
        // Zero requests one immediate proof attempt, without a wait or retry.
        let proof_deadline = (!timeout.is_zero()).then_some(deadline);
        progress::stage("checking_shutdown_state");
        let mut waiting = false;
        loop {
            let result = Self::acquire_fences(installation, data).and_then(|lease| {
                release::postgres_cold(data, proof_deadline)?;
                match proof {
                    Proof::WholeProgram { data_scope } => {
                        waiting = false;
                        progress::stage("scanning_program_release");
                        release::walk_program(installation, proof_deadline)?;
                        progress::stage("scanning_data_release");
                        release::walk_data(data, data_scope, proof_deadline)?;
                    }
                    Proof::SelectedProgram { current, restore_data } => {
                        let selected;
                        let current = if let Some(current) = current { current } else {
                            let active = activation::read_active_release_for_data(installation, data).map_err(|error| {
                                let detail = probe_error(&error, "program", Path::new(activation::ACTIVE_RELEASE_FILE), "select_active_release", None);
                                if error == "maintenance.file_in_use" { Failure::Busy(detail) } else { Failure::Fatal(detail) }
                            })?;
                            selected = activation::resource_path(installation, active.as_ref()).map_err(Failure::Fatal)?;
                            &selected
                        };
                        release::startup_files(installation, current, proof_deadline)?;
                        if let Some(scope) = restore_data {
                            waiting = false;
                            progress::stage("scanning_data_release");
                            release::walk_data(data, scope, proof_deadline)?;
                        }
                    }
                }
                Ok(lease)
            });
            let busy = match result {
                Ok(lease) => return Ok(lease),
                Err(Failure::Fatal(error)) => return Err(error),
                Err(Failure::Busy(error)) => error,
            };
            if Instant::now() < deadline {
                if !waiting { progress::stage("waiting_for_cold_stop"); }
                waiting = true;
                std::thread::sleep(Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())));
            }
            if Instant::now() >= deadline {
                return Err(if timeout.is_zero() { "maintenance.cold_stop_not_proved".into() }
                    else { format!("maintenance.cold_stop_not_proved:{busy}") });
            }
        }
    }

    fn acquire_fences(installation: &Path, data: &Path) -> Result<Self, release::Failure> {
        use release::Failure;
        let writer = match DataWriterLease::acquire(data) {
            Ok(writer) => writer,
            Err("desktop.data_root_writer_lease_unavailable") => {
                return Err(Failure::Busy("writer_lease:scope=data:relative_path=\"system/data-root-writer.lock\"".into()));
            }
            Err(error) => return Err(Failure::Fatal(error.into())),
        };
        #[cfg(windows)]
        let installation = {
            use yichen_webview_native::{NamedInstallationInstance, NamedInstallationInstanceAcquire};
            let digest = installation_digest(installation);
            match NamedInstallationInstance::acquire(
                &format!("Global\\YiChen.Program.v1.{digest}"),
                &format!("Global\\YiChen.Activate.v1.{digest}"), false,
            ).map_err(|error| Failure::Fatal(format!("maintenance.installation_guard_unavailable:{error}")))? {
                NamedInstallationInstanceAcquire::Primary(guard) => guard,
                NamedInstallationInstanceAcquire::Existing => {
                    return Err(Failure::Busy("installation_guard:scope=program:relative_path=\".\"".into()));
                }
            }
        };
        #[cfg(not(windows))]
        let _ = installation;
        Ok(Self { _writer: writer, #[cfg(windows)] _installation: installation })
    }
}
