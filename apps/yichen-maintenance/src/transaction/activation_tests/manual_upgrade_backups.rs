use super::*;
use crate::{DataWriterLease, managed::ManagedContext, upgrade_backups::{self as backups, BackupProtection}};

const MANUAL_RECORD: &str = "manual-backup-removal";

fn two_hops(fixture: &Fixture) -> (MaintenanceJournal, MaintenanceJournal, ManagedContext) {
    let request = short_request(fixture);
    let first = activate_inert(&request).unwrap();
    let context = ManagedContext::open(request.installation_root()).unwrap();
    let catalog = backups::list(&context).unwrap();
    assert_eq!(catalog.rows.len(), 1);
    assert_eq!(catalog.rows[0].protection, BackupProtection::LatestRecoveryPoint);
    assert!(catalog.rows[0].backup_id.is_none());

    fs::write(request.data_root.join("opaque.bin"), b"new current business data").unwrap();
    let second = activate_inert(&next_short_request(fixture, &first, "manual-backup-second", '2')).unwrap();
    let context = ManagedContext::open(request.installation_root()).unwrap();
    (first, second, context)
}

fn choice(context: &ManagedContext) -> String {
    let catalog = backups::list(context).unwrap();
    let allowed = catalog.rows.iter().filter(|row| row.backup_id.is_some()).collect::<Vec<_>>();
    assert_eq!(allowed.len(), 1, "{catalog:?}");
    assert_eq!(allowed[0].protection, BackupProtection::Deletable);
    let encoded = serde_json::to_string(&catalog).unwrap();
    assert!(!encoded.contains("owner.json") && !encoded.contains(".program-activation-") && !encoded.contains("old-data"));
    let id = allowed[0].backup_id.as_ref().unwrap();
    assert!(lower_hex(id, 32));
    id.clone()
}

fn third_hop(fixture: &Fixture, second: &MaintenanceJournal) -> MaintenanceJournal {
    let request = next_short_request(fixture, second, "manual-backup-third", '3');
    let offer = inspect_request(&request).unwrap().retention_offer.unwrap();
    let third = activate_retention_inert(&request, Some(fixture_approval(&offer, false)), inert_inspection).unwrap();
    assert_eq!(prior_backup_retirement(&third).0, PriorBackupRetirement::Retired);
    third
}

#[test]
fn manual_backup_explicit_consent_preserves_control_live_data_and_next_rotation() {
    let fixture = Fixture::new();
    let (first, second, context) = two_hops(&fixture);
    let path = first.request.journal_path();
    let older = path.parent().unwrap();
    let control = ["owner.json", JOURNAL_FILE, INVENTORY_FILE, "owned-old-data.json"]
        .map(|name| (name, fs::read(older.join(name)).unwrap()));
    let selected = activation::read_active_record_for_data(&context.installation_root, &context.data_root).unwrap();
    let id = choice(&context);
    assert!(backups::preview(&context, &first.request.session_id).is_err());
    assert!(backups::preview(&context, "../old-data").is_err());
    let declined = backups::preview(&context, &id).unwrap();
    let writer = DataWriterLease::acquire(&context.data_root).unwrap();
    assert!(DataWriterLease::acquire(&context.data_root).is_err());
    assert_eq!(backups::delete(&context, &writer, declined.permit, || Err::<(), _>("fixture.cancelled".into())).unwrap_err(), "fixture.cancelled");
    assert!(!older.join(MANUAL_RECORD).exists());
    assert_eq!(fs::read(older.join("old-data/opaque.bin")).unwrap(), b"original owner bytes");

    let confirmed = backups::preview(&context, &id).unwrap();
    let bytes = confirmed.row.size_bytes.unwrap();
    let recent_path = second.request.journal_path();
    let survivor = recent_path.parent().unwrap().join("old-data/opaque.bin");
    struct Admission<'a>(&'a Path);
    impl Drop for Admission<'_> {
        fn drop(&mut self) {
            assert!(self.0.join(MANUAL_RECORD).join("intent.json").is_file());
            assert!(self.0.join("old-data/opaque.bin").is_file());
            assert!(!self.0.join(MANUAL_RECORD).join("completed.json").exists());
        }
    }
    let receipt = backups::delete(&context, &writer, confirmed.permit, || {
        assert!(fs::File::open(&survivor).is_ok());
        assert!(fs::OpenOptions::new().write(true).open(&survivor).is_err());
        assert!(fs::rename(&survivor, survivor.with_extension("moved")).is_err());
        assert!(fs::OpenOptions::new().write(true).open(second.request.program_root.join("yichen.exe")).is_err());
        Ok(Admission(older))
    }).unwrap();
    assert_eq!(receipt.backup_id, id);
    assert_eq!(receipt.removed_size_bytes, bytes);
    assert!(!older.join("old-data").exists());
    assert!(older.join(MANUAL_RECORD).join("completed.json").is_file());
    for (name, before) in control { assert_eq!(fs::read(older.join(name)).unwrap(), before); }
    assert!(backups::preview(&context, &id).is_err());
    assert_eq!(activation::read_active_record_for_data(&context.installation_root, &context.data_root).unwrap(), selected);
    assert!(second.request.program_root.is_dir() && context.resource_root.is_dir());
    assert_eq!(fs::read(context.data_root.join("opaque.bin")).unwrap(), b"new current business data");
    assert_eq!(fs::read(context.installation_root.join("resource-data/opaque.bin")).unwrap(), b"original external library");
    drop(writer);
    third_hop(&fixture, &second);
    assert!(older.join(MANUAL_RECORD).join("completed.json").is_file());
}

#[test]
fn manual_backup_proves_expiry_through_a_compact_retired_intermediate() {
    let fixture = Fixture::new();
    let (first, second, old_context) = two_hops(&fixture);
    let old_choice = choice(&old_context);
    let third = third_hop(&fixture, &second);
    let context = ManagedContext::open(first.request.installation_root()).unwrap();
    assert!(backups::preview(&context, &old_choice).is_err());
    let catalog = backups::list(&context).unwrap();
    assert!(catalog.rows.iter().any(|row| row.protection == BackupProtection::AlreadyRemoved && row.size_bytes == Some(0)));
    assert!(catalog.rows.iter().any(|row| row.protection == BackupProtection::LatestRecoveryPoint));
    let id = choice(&context);
    let preview = backups::preview(&context, &id).unwrap();
    let writer = DataWriterLease::acquire(&context.data_root).unwrap();
    backups::delete(&context, &writer, preview.permit, || Ok(())).unwrap();
    assert!(!first.request.journal_path().parent().unwrap().join("old-data").exists());
    assert!(third.request.journal_path().parent().unwrap().join("old-data/opaque.bin").is_file());
    assert!(third.request.program_root.is_dir() && context.resource_root.is_dir());
}

#[test]
fn manual_backup_fails_closed_on_pending_unknown_and_damaged_survivor() {
    let fixture = Fixture::new();
    let (first, second, context) = two_hops(&fixture);
    let path = first.request.journal_path();
    let older = path.parent().unwrap();
    let id = choice(&context);
    let preview = backups::preview(&context, &id).unwrap();
    let writer = DataWriterLease::acquire(&context.data_root).unwrap();
    let pending = context.data_root.join(PENDING_FILE);
    fs::write(&pending, b"unresolved marker").unwrap();
    assert!(backups::delete::<()>(&context, &writer, preview.permit, || panic!("must not attempt to delete")).is_err());
    assert!(backups::list(&context).unwrap().rows.iter().all(|row| row.backup_id.is_none()));
    fs::remove_file(pending).unwrap();

    let preview = backups::preview(&context, &id).unwrap();
    let unknown = older.join("old-data/unknown.bin");
    fs::write(&unknown, b"unrecognized bytes").unwrap();
    assert!(backups::delete::<()>(&context, &writer, preview.permit, || panic!("must not attempt to delete")).is_err());
    assert!(!older.join(MANUAL_RECORD).exists());
    assert_eq!(fs::read(&unknown).unwrap(), b"unrecognized bytes");
    fs::remove_file(unknown).unwrap();
    let survivor = second.request.journal_path().parent().unwrap().join("old-data/opaque.bin");
    fs::write(survivor, b"changed latest backup").unwrap();
    assert!(backups::preview(&context, &id).is_err());
    assert!(older.join("old-data/opaque.bin").is_file());
}

#[test]
fn manual_backup_preserves_an_incomplete_removal_and_never_replays() {
    let fixture = Fixture::new();
    let (first, _, context) = two_hops(&fixture);
    let path = first.request.journal_path();
    let older = path.parent().unwrap();
    let id = choice(&context);
    let preview = backups::preview(&context, &id).unwrap();
    let writer = DataWriterLease::acquire(&context.data_root).unwrap();
    let dir = yichen_file_native::NativeDirectory::open_trusted(&older.join("old-data")).unwrap();
    let locked = dir.open_file(std::ffi::OsStr::new("opaque.bin"), false).unwrap();
    let error = backups::delete(&context, &writer, preview.permit, || Ok(())).unwrap_err();
    assert_eq!(error, "maintenance.backup_delete_incomplete");
    drop(locked);
    drop(dir);
    assert!(older.join(MANUAL_RECORD).join("intent.json").is_file());
    assert!(!older.join(MANUAL_RECORD).join("completed.json").exists());
    assert!(older.join("old-data/opaque.bin").is_file());
    assert!(backups::preview(&context, &id).is_err());
    assert!(backups::list(&context).unwrap().rows.iter().any(|row| row.protection == BackupProtection::RetainedWarning && row.backup_id.is_none()));
}
