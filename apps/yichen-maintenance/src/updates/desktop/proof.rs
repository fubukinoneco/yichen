use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use yichen_file_native::{NativeDirectory, ObjectIdentity, ObjectSnapshot};

use crate::activation::{self, ActiveRelease};
use crate::cold::ColdLease;
use crate::managed::{Lease, ManagedContext};
use crate::manifest::PortableRelease;
use crate::{MaintenanceJournal, MaintenancePhase, MaintenanceRequest, MaintenanceResult, tree};

const UNPROVED: &str = "maintenance.update.desktop_restart_unproved";
const HANDOFF_WAIT: Duration = Duration::from_secs(180);

#[derive(PartialEq, Eq)]
struct Owner {
    installation: (ObjectIdentity, i64),
    data: (ObjectIdentity, i64),
    launcher: ObjectSnapshot,
}

impl Owner {
    fn read(context: &ManagedContext) -> MaintenanceResult<Self> {
        fn directory(path: &Path) -> MaintenanceResult<NativeDirectory> {
            if tree::canonical_root(path)? != path { return Err(UNPROVED.into()); }
            NativeDirectory::open_trusted(path).map_err(|_| UNPROVED.into())
        }
        fn identity(directory: &NativeDirectory) -> MaintenanceResult<(ObjectIdentity, i64)> {
            let proof = directory.snapshot().map_err(|_| UNPROVED)?;
            Ok((proof.identity, proof.creation_time))
        }
        let installation = directory(&context.installation_root)?;
        let data = directory(&context.data_root)?;
        let launcher = installation.open_file(OsStr::new("yichen.exe"), false).and_then(|file| file.snapshot())
            .map_err(|_| UNPROVED)?;
        Ok(Self { installation: identity(&installation)?, data: identity(&data)?, launcher })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Selection {
    active: Option<(ActiveRelease, Vec<u8>)>,
    resource: PathBuf,
    build: String,
    manifest: String,
    launcher: ObjectSnapshot,
}

impl Selection {
    fn read(context: &ManagedContext) -> MaintenanceResult<Self> {
        let installation = &context.installation_root;
        crate::repair::require_resolved(installation)?;
        activation::require_no_pending(&context.data_root)?;
        for path in [installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json"),
            context.data_root.join(crate::PENDING_FILE).with_extension("next.json")] {
            if !matches!(path.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
                return Err(UNPROVED.into());
            }
        }
        let active = activation::read_active_record(installation)?;
        if let Some((descriptor, _)) = &active {
            if descriptor.data_root != context.data_root { return Err(UNPROVED.into()); }
        } else {
            if context.data_root != installation.join("data") { return Err(UNPROVED.into()); }
            activation::reject_unowned_slots(installation)?;
        }
        let resource = activation::resource_for(installation, active.as_ref().map(|(descriptor, _)| descriptor))?;
        let release = PortableRelease::read(&resource)?;
        if let Some((descriptor, _)) = &active { activation::verify_selected_release(descriptor, &release)?; }
        let launcher = NativeDirectory::open_trusted(&resource)
            .and_then(|directory| directory.open_file(OsStr::new("yichen.exe"), false))
            .and_then(|file| file.snapshot()).map_err(|_| UNPROVED)?;
        Ok(Self { active, resource, launcher, build: release.build_id.as_ref().ok_or(UNPROVED)?.clone(),
            manifest: release.manifest_sha256().ok_or(UNPROVED)?.to_owned() })
    }

    fn descriptor(&self) -> Option<&ActiveRelease> { self.active.as_ref().map(|(active, _)| active) }
}

pub(super) struct Original { owner: Owner, selection: Selection }

impl Original {
    pub(super) fn capture(context: &ManagedContext) -> MaintenanceResult<Self> {
        let owner = Owner::read(context)?;
        let selection = Selection::read(context)?;
        if selection.resource != context.resource_root || selection.build != context.build_id { return Err(UNPROVED.into()); }
        Ok(Self { owner, selection })
    }

    fn observe(&self, context: &ManagedContext) -> MaintenanceResult<Selection> {
        if Owner::read(context)? != self.owner { return Err(UNPROVED.into()); }
        Selection::read(context)
    }

    pub(super) fn require_unchanged(&self, context: &ManagedContext) -> MaintenanceResult<()> {
        if self.observe(context)? == self.selection { Ok(()) } else { Err(UNPROVED.into()) }
    }

    pub(super) fn prove_restart(&self, context: &ManagedContext, expected: Expected<'_>) -> MaintenanceResult<Selection> {
        let _cold = ColdLease::wait_for_selected_program(&context.installation_root, &context.data_root, HANDOFF_WAIT)?;
        let actual = self.observe(context)?;
        let original = &self.selection;
        let proved = match expected {
            Expected::Unchanged => &actual == original,
            Expected::Restored { previous, session } => {
                // A previously flat install can retain the transaction's synthesized base descriptor.
                let original_flat = original.active.is_none() && actual.descriptor() == Some(previous)
                    && previous.active_build_id.is_none() && previous.previous_build_id.is_none()
                    && previous.base_build_id == original.build && previous.session_id == session;
                actual.build == original.build && actual.manifest == original.manifest
                    && actual.resource == original.resource && actual.launcher == original.launcher
                    && (actual.active == original.active || original_flat)
            }
            Expected::Committed { candidate, manifest } => actual.descriptor() == Some(candidate) && actual.manifest == manifest,
        };
        if proved { Ok(actual) } else { Err(UNPROVED.into()) }
    }

    pub(super) fn restart(&self, context: &ManagedContext, expected: &Selection) -> MaintenanceResult<()> {
        let _update = Lease::acquire(context, "program-update.lock")?;
        let cold = ColdLease::wait_for_program_update(&context.installation_root, &expected.resource, &context.data_root, Duration::ZERO)?;
        if &self.observe(context)? != expected { return Err(UNPROVED.into()); }
        let mut command = Command::new(context.installation_root.join("yichen.exe"));
        command.current_dir(&context.installation_root).env("YICHEN_DATA_ROOT", &context.data_root)
            .env_remove(super::READY_ENV).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // The desktop's own startup must acquire the same cold-stop fences.
        drop(cold);
        command.spawn().map_err(|_| "maintenance.new_app_launch_failed")?;
        Ok(())
    }
}

pub(super) enum Expected<'a> {
    Unchanged,
    Restored { previous: &'a ActiveRelease, session: &'a str },
    Committed { candidate: &'a ActiveRelease, manifest: &'a str },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Applied { Committed, Restored, Blocked }

fn classify_phase(phase: &MaintenancePhase, returned_success: bool, has_error: bool, verified_recovery: bool) -> Option<Applied> {
    match (phase, returned_success, has_error, verified_recovery) {
        (MaintenancePhase::ActivatedWithoutDataMigration, true, false, true) => Some(Applied::Committed),
        (MaintenancePhase::RolledBack, true, _, true) => Some(Applied::Restored),
        (MaintenancePhase::Blocked, false, true, _) => Some(Applied::Blocked),
        _ => None,
    }
}

pub(super) fn classify_apply(request: &MaintenanceRequest, returned: Option<&MaintenanceJournal>)
    -> MaintenanceResult<(Applied, MaintenanceJournal)> {
    let observed = crate::read_journal(&request.journal_path())?;
    fn activation(journal: &MaintenanceJournal) -> Option<(&ActiveRelease, &ActiveRelease)> {
        journal.activation.as_ref().map(|receipt| (&receipt.previous, &receipt.candidate))
    }
    if &observed.request != request || returned.is_some_and(|returned| returned.request != observed.request
        || returned.phase != observed.phase || returned.updated_at_ms != observed.updated_at_ms
        || returned.error_code != observed.error_code || activation(returned) != activation(&observed)) {
        return Err(UNPROVED.into());
    }
    let recovery = observed.activation.is_some() && observed.recovery_point.is_some() && observed.inventory_sha256.is_some();
    let validated = observed.phase != MaintenancePhase::ActivatedWithoutDataMigration
        || observed.program_only_validation.as_ref().is_some_and(|validation| validation.data_snapshot_unchanged);
    let applied = classify_phase(&observed.phase, returned.is_some(), observed.error_code.is_some(), recovery && validated)
        .ok_or(UNPROVED)?;
    Ok((applied, observed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_completed_commit_completed_rollback_or_journaled_prewrites_can_restart() {
        use MaintenancePhase::*;
        assert_eq!(classify_phase(&ActivatedWithoutDataMigration, true, false, true), Some(Applied::Committed));
        assert_eq!(classify_phase(&RolledBack, true, true, true), Some(Applied::Restored));
        assert_eq!(classify_phase(&Blocked, false, true, false), Some(Applied::Blocked));
        assert_eq!(classify_phase(&ActivatedWithoutDataMigration, false, true, true), None); // pending cleanup failure
        assert_eq!(classify_phase(&RolledBack, false, true, true), None); // rollback receipt alone does not prove cleanup
        assert_eq!(classify_phase(&ActivatedWithoutDataMigration, true, false, false), None);
        for phase in [Prepared, Staging, BackupComplete, ReplacingProgram, PreservingFailedState, Restoring] {
            assert_eq!(classify_phase(&phase, false, true, true), None);
        }
    }
}
