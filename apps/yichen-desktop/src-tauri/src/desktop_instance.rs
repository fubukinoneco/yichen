use std::path::Path;
use std::time::Duration;

use yichen_maintenance::installation_digest;

#[cfg(windows)]
use yichen_webview_native::{NamedInstallationInstance, NamedInstallationInstanceAcquire};

#[derive(Debug)]
pub(crate) enum InstallationInstanceAcquire {
    Primary(DesktopInstallationInstanceGuard),
    ExistingInstance,
}

#[derive(Debug)]
pub(crate) struct DesktopInstallationInstanceGuard {
    #[cfg(windows)]
    native: NamedInstallationInstance,
}

pub(crate) type DesktopDataRootWriterLease = yichen_maintenance::DataWriterLease;

impl DesktopInstallationInstanceGuard {
    pub(crate) fn acquire(
        executable: &Path,
        signal_existing: bool,
    ) -> Result<InstallationInstanceAcquire, &'static str> {
        let executable = executable
            .canonicalize()
            .map_err(|_| "desktop.installation_instance_path_unavailable")?;
        let program_root = executable
            .parent()
            .ok_or("desktop.installation_instance_path_unavailable")?
            .to_path_buf();
        Self::acquire_for_installation(&program_root, signal_existing)
    }

    pub(crate) fn acquire_for_installation(
        installation_root: &Path,
        signal_existing: bool,
    ) -> Result<InstallationInstanceAcquire, &'static str> {
        let program_root = installation_root.canonicalize()
            .map_err(|_| "desktop.installation_instance_path_unavailable")?;

        #[cfg(windows)]
        {
            let digest = installation_digest(&program_root);
            let acquired = NamedInstallationInstance::acquire(
                &format!("Global\\YiChen.Program.v1.{digest}"),
                &format!("Global\\YiChen.Activate.v1.{digest}"),
                signal_existing,
            )
            .map_err(|code| match code {
                "named_instance_event_unavailable" => {
                    "desktop.installation_activation_event_unavailable"
                }
                _ => "desktop.installation_instance_guard_unavailable",
            })?;
            match acquired {
                NamedInstallationInstanceAcquire::Existing => {
                    Ok(InstallationInstanceAcquire::ExistingInstance)
                }
                NamedInstallationInstanceAcquire::Primary(native) => {
                    Ok(InstallationInstanceAcquire::Primary(Self { native }))
                }
            }
        }

        #[cfg(not(windows))]
        {
            let _ = program_root;
            Ok(InstallationInstanceAcquire::Primary(Self {}))
        }
    }

    pub(crate) fn wait_for_activation(&self, timeout: Duration) -> Result<bool, &'static str> {
        #[cfg(windows)]
        {
            self.native
                .wait_for_activation(timeout)
                .map_err(|_| "desktop.installation_activation_wait_failed")
        }
        #[cfg(not(windows))]
        {
            let _ = timeout;
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DesktopDataRootWriterLease, installation_digest};
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn installation_identity_is_case_insensitive_and_path_scoped() {
        assert_eq!(
            installation_digest(Path::new("C:\\YiChen")),
            installation_digest(Path::new("c:\\yichen"))
        );
        assert_ne!(
            installation_digest(Path::new("C:\\YiChen")),
            installation_digest(Path::new("D:\\YiChen"))
        );
    }

    #[test]
    fn writer_lease_materializes_a_new_data_root() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yichen-data-root-writer-{}-{unique}",
            std::process::id()
        ));
        assert!(!root.exists());

        let lease = DesktopDataRootWriterLease::acquire(&root).expect("writer lease");
        assert!(root.join("system").is_dir());
        drop(lease);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn writer_lease_rejects_a_hard_linked_lock_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let boundary = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize().expect("owned workspace fixture boundary");
        let root = boundary.join(format!(
            "yichen-data-root-hard-link-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("exclusive workspace fixture root");
        assert!(root.canonicalize().expect("fixture path").starts_with(&boundary));
        let system = root.join("system");
        fs::create_dir_all(&system).expect("system directory");
        let source = system.join("source.lock");
        fs::write(&source, b"lock").expect("source lock");
        fs::hard_link(&source, system.join("data-root-writer.lock")).expect("hard link");

        let error = DesktopDataRootWriterLease::acquire(&root)
            .expect_err("hard-linked lock must be rejected");

        assert_eq!(error, "desktop.data_root_writer_lease_path_invalid");
        fs::remove_dir_all(root).expect("cleanup");
    }
}
