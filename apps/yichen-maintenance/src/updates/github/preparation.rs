use super::{MaintenanceResult, ManagedContext, PreparedUpdate, package, refresh_context};
use crate::{managed::archive::VerifiedProgramArchive, manifest::PortableRelease};

// In-process binding only: neither a saved path nor a receipt may recreate it.
pub(super) struct BoundPreparation<'a> {
    source: ManagedContext,
    note: &'a package::ReleaseNote,
    authorization: package::DesktopUpgradeAuthorization,
}

impl<'a> BoundPreparation<'a> {
    pub(super) fn bind(context: &ManagedContext, note: &'a package::ReleaseNote,
        target: &PortableRelease) -> MaintenanceResult<Self> {
        let source = refresh_context(context)?;
        let authorization = package::authorize_signed_desktop(&source, note)?;
        let current = PortableRelease::read(&source.resource_root)?;
        authorization.require_manifests(&current, target)?;
        target.validate_program_only_transition(&current)?;
        Ok(Self { source, note, authorization })
    }

    pub(super) fn source(&self) -> &ManagedContext { &self.source }

    pub(super) fn prepare(self, archive: VerifiedProgramArchive) -> MaintenanceResult<PreparedUpdate> {
        let current = refresh_context(&self.source)?;
        // Selection can change while copying bytes. Rebind the actual archive and
        // the current manifest before allocating any transaction preparation state.
        self.authorization.require_manifests(&PortableRelease::read(&current.resource_root)?, archive.release())?;
        let task_id = crate::new_session_id();
        let work = current.directory(&format!("update/u-{}", &task_id[..12]))?;
        package::prepare_bound_archive(&current, self.note, work, task_id, archive, Some(self.authorization))
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use crate::manifest::RELEASE_MANIFEST;
    use crate::updates::tests::{archived_fixture, note, seal_update_fixture};
    use std::fs;

    #[test]
    fn transfer_handoff_rechecks_both_manifests_before_creating_preview() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let next = root.path().join("next");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&next).unwrap();
        let previous = seal_update_fixture(&base, "0.2.2", vec!["a".repeat(64)]);
        let target = seal_update_fixture(&next, "0.2.3", vec![previous.build_id.clone().unwrap()]);
        let context = ManagedContext::open(&base).unwrap();
        let target_path = root.path().join("next.zip");
        let old_path = root.path().join("base.zip");
        let mut offer = note();
        offer.version.clone_from(&target.version);
        offer.build_id = target.build_id.clone().unwrap();
        offer.supported_sources = vec![context.build_id.clone()];
        offer.source_manifest_sha256 = previous.manifest_sha256().map(str::to_owned);
        offer.manifest_sha256 = target.manifest_sha256().unwrap().to_owned();
        offer.dependency_lock_sha256 = target.program_files.iter().find(|row| row.path == crate::managed::deps::LOCK_FILE)
            .unwrap().sha256.clone();
        offer.program = archived_fixture(&target_path, &next, &target);
        let old_program = archived_fixture(&old_path, &base, &previous);
        let open = |path: &std::path::Path, program: &package::ProgramArchive, manifest: &PortableRelease| {
            VerifiedProgramArchive::open(path, program.size_bytes, program.expanded_size_bytes, &program.sha256,
                manifest.manifest_sha256().unwrap(), &offer.dependency_lock_sha256).unwrap()
        };
        let bind = || BoundPreparation::bind(&context, &offer, &target).unwrap();
        assert_eq!(bind().prepare(open(&old_path, &old_program, &previous)).err().unwrap(),
            "maintenance.update.offer_changed");
        let pending = bind();
        let source_path = base.join(RELEASE_MANIFEST);
        let original = fs::read(&source_path).unwrap();
        let mut changed = original.clone();
        changed.push(b'\n'); // Same build and parsed fields, different sealed source bytes.
        fs::write(&source_path, changed).unwrap();
        assert_eq!(pending.prepare(open(&target_path, &offer.program, &target)).err().unwrap(),
            "maintenance.update.offer_changed");
        assert!(!context.state_root.exists() && !context.data_root.exists());

        fs::write(source_path, original).unwrap();
        fs::create_dir(&context.data_root).unwrap();
        let preview = bind().prepare(open(&target_path, &offer.program, &target)).unwrap();
        assert_eq!(preview.request.expected_build_id, offer.build_id);
        assert!(!preview.request.journal_path().exists() && !context.data_root.join(crate::PENDING_FILE).exists());
    }
}
