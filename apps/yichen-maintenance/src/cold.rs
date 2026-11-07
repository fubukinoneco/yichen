use std::fs::{File, OpenOptions};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::{MaintenanceResult, tree};

#[derive(Debug)]
pub struct DataWriterLease { _file: File }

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
        Ok(Self { _file: file })
    }
}

pub(crate) struct ColdLease {
    _writer: DataWriterLease,
    #[cfg(windows)]
    _installation: yichen_webview_native::NamedInstallationInstance,
}

impl ColdLease {
    pub(crate) fn wait(program: &Path, data: &Path, timeout: Duration) -> MaintenanceResult<Self> {
        let deadline = Instant::now() + timeout;
        loop {
            let acquired_writer = match DataWriterLease::acquire(data) {
                Ok(writer) => Some(writer),
                Err("desktop.data_root_writer_lease_unavailable") => None,
                Err(error) => return Err(error.into()),
            };
            if let Some(writer) = acquired_writer {
                #[cfg(windows)]
                let acquired = {
                    use yichen_webview_native::NamedInstallationInstance;
                    let digest = installation_digest(program);
                    NamedInstallationInstance::acquire(
                        &format!("Global\\YiChen.Program.v1.{digest}"),
                        &format!("Global\\YiChen.Activate.v1.{digest}"), false,
                    ).map_err(|_| "maintenance.installation_guard_unavailable")?
                };
                #[cfg(windows)]
                if let yichen_webview_native::NamedInstallationInstanceAcquire::Primary(installation) = acquired {
                    match Self::prove_released(program, data) {
                        Ok(()) => return Ok(Self { _writer: writer, _installation: installation }),
                        Err(error) if Self::temporary_release_error(&error) => {}
                        Err(error) => return Err(error),
                    }
                }
                #[cfg(not(windows))]
                {
                    match Self::prove_released(program, data) {
                        Ok(()) => return Ok(Self { _writer: writer }),
                        Err(error) if Self::temporary_release_error(&error) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            if Instant::now() >= deadline { return Err("maintenance.cold_stop_not_proved".into()); }
            std::thread::sleep(Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn temporary_release_error(error: &str) -> bool {
        matches!(error, "maintenance.postgres_not_cold" | "maintenance.file_in_use")
    }

    fn prove_released(program: &Path, data: &Path) -> MaintenanceResult<()> {
        // A copied PID or bridge endpoint is never process authority.
        if data.join("postgres/cluster/postmaster.pid").exists() {
            return Err("maintenance.postgres_not_cold".into());
        }
        tree::executable_files_released(program)?;
        // Exclusive opens also cover SQLite/WAL and PG files, not only the App lease.
        for entry in tree::inventory(data, true)?.files {
            let mut options = OpenOptions::new();
            // Data can contain immutable snapshots. Exclusive sharing, not
            // write access, proves that their existing handles are released.
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(0);
            }
            let _handle = options.open(data.join(entry.path)).map_err(tree::open_error)?;
        }
        Ok(())
    }
}
