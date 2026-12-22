use super::*;
use super::rolling_setup_fixture::inspect_delayed_owner;
use crate::installer_program::{open_installer_archive, open_recovery_media};
use crate::transaction::setup_recovery::{Action, Scope, execute, review};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn installer_setup_recovery_preserves_original_q1_protected_objects_before_and_after_commit() {
    for committed in [false, true] {
        for warning in [false, true] {
            with_protected_026_setup(None, warning, |scene| {
                let backup = scene.q1.request.journal_path();
                let retained = || warning.then(|| ["retention-intent.json", "retention-result.json", "retiring-slot/yichen.exe"]
                    .map(|name| fs::read(backup.parent().unwrap().join(name)).unwrap()));
                let before = retained();
                assert_setup_resume(scene, committed);
                assert_eq!(retained(), before);
            });
        }
    }
}

fn assert_setup_resume(scene: &rolling_setup_fixture::ProtectedSetup026, committed: bool) {
        let q1 = &scene.q1;
        let request = &scene.request;
        let prior = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
        let source_build = PortableRelease::read(&request.program_root).unwrap().build_id.unwrap();
        let (staging, assets, digest, proof) = scene.media();
        let offer = inspect_installer_request(request, proof).unwrap().retention_offer.unwrap();
        assert!(offer.preserves_local_023_to_024_recovery);
        let approval = Some(fixture_approval(&offer, false));
        let controls = protected_controls(&offer.backup_session);
        let archive_path = offer.preserved_program_path().unwrap();
        let original_id = p17_recovery::directory_identity(&yichen_file_native::NativeDirectory::open_trusted(&q1.request.program_root).unwrap()).unwrap();
        let entry = UpdateEntry::Installer(proof);
        let mut archive = open_installer_archive(staging, assets, digest).unwrap();
        let interrupted = catch_unwind(AssertUnwindSafe(|| {
            apply_update_with_approval(request, approval, Duration::ZERO, entry, |path, journal, timeout, format| {
                apply_cold_with_precommit_approval(path, journal, timeout, Some(format), approval, Some((Some(&prior.0), &source_build)),
                    Some(&mut archive), |candidate, previous| classify_new_transaction(candidate, previous, entry), inspect_delayed_owner,
                    |_| Ok(()), |_| {
                        assert!(archive_path.join("yichen.exe").is_file() && !q1.request.program_root.exists());
                        assert_eq!(protected_controls(&offer.backup_session), controls);
                        if !committed { panic!("fixture: protected program parked, candidate selected, not committed"); }
                        Ok(())
                    }, |_| Err("fixture.interrupted_before_pending_cleanup".into()), |_| panic!("must not launch any program"))
            })
        }));
        if committed {
            assert!(interrupted.unwrap().unwrap_err().contains("fixture.interrupted_before_pending_cleanup"));
        } else {
            assert!(interrupted.is_err());
        }
        let candidate_selector = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
        let staging_again = scene.root().join("resume-staging");
        fs::create_dir(&staging_again).unwrap();
        for name in ["installer-program.json", "yichen-updater.exe"] { fs::copy(staging.join(name), staging_again.join(name)).unwrap(); }
        let media = open_recovery_media(&staging_again, assets, digest, &staging_again.join("yichen-updater.exe")).unwrap();
        let scope = Scope::open(request.installation_root()).unwrap();
        let reviewed = review(&scope, media.archive.release(), digest).unwrap();
        assert_eq!(reviewed.action, if committed { Action::FinishCommit } else { Action::RestorePrevious });
        assert!(request.data_root.join(PENDING_FILE).exists());
        assert_eq!(activation::read_active_record(request.installation_root(), None).unwrap(), Some(candidate_selector.clone()));
        let recovered = execute(&scope, media.archive.release(), digest, &reviewed, Duration::ZERO).unwrap();
        let selected = activation::read_active_record(request.installation_root(), None).unwrap().unwrap();
        let original = if committed { &archive_path } else { &q1.request.program_root };
        assert_eq!(selected, if committed { candidate_selector } else { prior });
        assert_eq!(recovered.phase, if committed { MaintenancePhase::ActivatedWithoutDataMigration } else { MaintenancePhase::RolledBack });
        assert_eq!(prior_backup_retirement(&recovered).0, if committed { PriorBackupRetirement::RetainedProtected } else { PriorBackupRetirement::NotRequested });
        assert_eq!(p17_recovery::directory_identity(&yichen_file_native::NativeDirectory::open_trusted(original).unwrap()).unwrap(), original_id);
        assert_eq!(protected_controls(&offer.backup_session), controls);
        assert_eq!(fs::read(request.data_root.join(STATE)).unwrap(), NEW);
        assert_eq!(fs::read(offer.backup_session.join("old-data").join(STATE)).unwrap(), OLD);
        assert_eq!(fs::read(request.installation_root().join("resource-data/sample")).unwrap(), b"external owner data");
        assert!(!request.data_root.join(PENDING_FILE).exists());
        assert_two_live_slots(request);
}
