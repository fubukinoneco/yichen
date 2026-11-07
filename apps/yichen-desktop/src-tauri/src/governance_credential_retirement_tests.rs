use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
struct MemorySecrets {
    values: Mutex<BTreeMap<String, Vec<u8>>>,
    writes: AtomicUsize,
    deletes: AtomicUsize,
    fail_delete: AtomicBool,
    fail_write: AtomicBool,
}

impl ProtectedSecretStore for MemorySecrets {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail_write.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        let mut values = self.values.lock().unwrap();
        if values.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ));
        }
        values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.values
            .lock()
            .unwrap()
            .get(reference.as_str())
            .cloned()
            .map(|value| SecretBytes::from_bytes(value).unwrap())
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(unavailable());
        }
        self.values.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}

struct Fixture {
    root: PathBuf,
    secrets: Arc<MemorySecrets>,
    records: Arc<Mutex<Vec<ExternalCoreAdminRecord>>>,
    unavailable: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).unwrap();
        Self {
            root: std::env::temp_dir().join(format!(
                "yichen-governance-retirement-{}",
                hex::encode(nonce)
            )),
            secrets: Arc::new(MemorySecrets::default()),
            records: Arc::new(Mutex::new(vec![])),
            unavailable: Arc::new(AtomicBool::new(false)),
        }
    }
    fn scope(&self) -> RetirementScope {
        RetirementScope {
            owner_person_id: "a".repeat(64),
            device_id: "b".repeat(32),
            workspace_database_key: "c".repeat(32),
        }
    }
    fn open_with_scope(
        &self,
        scope: RetirementScope,
    ) -> Result<Arc<TrackedGovernanceSecrets>, ProtectedSecretStoreError> {
        let records = self.records.clone();
        let unavailable = self.unavailable.clone();
        TrackedGovernanceSecrets::open(
            self.root.clone(),
            scope,
            self.secrets.clone(),
            Arc::new(move || {
                if unavailable.load(Ordering::SeqCst) {
                    return Err(super::unavailable());
                }
                Ok(records.lock().unwrap().clone())
            }),
        )
        .map(|(tracked, _)| tracked)
    }
    fn open(&self) -> Arc<TrackedGovernanceSecrets> {
        self.open_with_scope(self.scope()).unwrap()
    }
    fn pending(&self) -> PendingCredentials {
        serde_json::from_slice(&fs::read(self.root.join(PENDING_FILE)).unwrap()).unwrap()
    }
    fn contains(&self, reference: &ProtectedSecretRef) -> bool {
        self.secrets
            .values
            .lock()
            .unwrap()
            .contains_key(reference.as_str())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn reference(revision: u64) -> ProtectedSecretRef {
    ProtectedSecretRef::new(format!(
        "beichengovernance.gcred{}.{}",
        "d".repeat(32),
        revision
    ))
    .unwrap()
}
fn secret() -> SecretBytes {
    SecretBytes::from_bytes(b"synthetic protected verifier".to_vec()).unwrap()
}
fn record(revision: u64, state: GovernanceCredentialState) -> ExternalCoreAdminRecord {
    ExternalCoreAdminRecord {
        identity_person_id: "e".repeat(64),
        person_id: "PID_TEST01".to_owned(),
        status: yichen_xingshi_runtime::ExternalCoreAdminStatus::Active,
        credential_state: state,
        credential_record_id: format!("gcred{}", "d".repeat(32)),
        credential_revision: revision,
        record_revision: revision,
        governance_revision: revision,
    }
}

#[test]
fn confirmed_database_takeover_removes_only_the_public_record() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    tracked.store_new(&reference(1), &secret()).unwrap();
    assert_eq!(fixture.pending().entries[0].phase, Phase::Created);
    let public = fs::read_to_string(fixture.root.join(PENDING_FILE)).unwrap();
    assert!(!public.contains("synthetic protected verifier"));
    assert!(!public.contains("password"));
    *fixture.records.lock().unwrap() = vec![record(1, GovernanceCredentialState::Ready)];
    drop(tracked);
    assert!(fixture.pending().entries.is_empty());
    let reopened = fixture.open();
    assert_eq!(
        reopened.load(&reference(1)).unwrap().expose(),
        secret().expose()
    );
    assert_eq!(fixture.secrets.writes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
}

#[test]
fn failed_retirement_keeps_the_exact_reference_until_a_later_open() {
    let fixture = Fixture::new();
    fixture.secrets.fail_delete.store(true, Ordering::SeqCst);
    let tracked = fixture.open();
    tracked.store_new(&reference(1), &secret()).unwrap();
    assert!(tracked.delete(&reference(1)).is_err());
    drop(tracked);
    assert!(fixture.contains(&reference(1)));
    assert_eq!(fixture.pending().entries[0].phase, Phase::Created);
    fixture.secrets.fail_delete.store(false, Ordering::SeqCst);
    let _reopened = fixture.open();
    assert!(!fixture.contains(&reference(1)));
    assert!(fixture.pending().entries.is_empty());
}

#[test]
fn callback_error_after_database_commit_cannot_delete_the_committed_verifier() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    tracked.store_new(&reference(1), &secret()).unwrap();
    *fixture.records.lock().unwrap() = vec![record(1, GovernanceCredentialState::Ready)];
    assert!(tracked.delete(&reference(1)).is_err());
    assert!(fixture.contains(&reference(1)));
    assert!(fixture.pending().entries.is_empty());
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
}

#[test]
fn unknown_database_result_keeps_the_record_and_does_not_authorize_deletion() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    tracked.store_new(&reference(1), &secret()).unwrap();
    fixture.unavailable.store(true, Ordering::SeqCst);
    assert!(tracked.delete(&reference(1)).is_err());
    drop(tracked);
    assert!(fixture.open_with_scope(fixture.scope()).is_err());
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.pending().entries.len(), 1);
    *fixture.records.lock().unwrap() = vec![record(1, GovernanceCredentialState::Locked)];
    fixture.unavailable.store(false, Ordering::SeqCst);
    let _reopened = fixture.open();
    assert!(fixture.contains(&reference(1)));
    assert!(fixture.pending().entries.is_empty());
}

#[test]
fn prepared_only_record_never_claims_that_secret_creation_succeeded() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    fixture.secrets.store_new(&reference(1), &secret()).unwrap();
    let mut pending = tracked.read_pending().unwrap();
    pending
        .entries
        .push(PendingCredential::parse(&reference(1), Phase::Prepared).unwrap());
    tracked.write_pending(&pending).unwrap();
    drop(tracked);
    let reopened = fixture.open();
    assert!(reopened.delete(&reference(1)).is_err());
    assert!(fixture.contains(&reference(1)));
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.pending().entries[0].phase, Phase::Prepared);
}

#[test]
fn rotation_and_revocation_retire_only_the_proven_old_reference() {
    for state in [
        GovernanceCredentialState::Ready,
        GovernanceCredentialState::Revoked,
    ] {
        let fixture = Fixture::new();
        fixture.secrets.store_new(&reference(1), &secret()).unwrap();
        fixture.secrets.store_new(&reference(2), &secret()).unwrap();
        *fixture.records.lock().unwrap() = vec![record(
            if state == GovernanceCredentialState::Revoked {
                1
            } else {
                2
            },
            state,
        )];
        let tracked = fixture.open();
        fixture.secrets.fail_delete.store(true, Ordering::SeqCst);
        assert!(tracked.delete(&reference(1)).is_err());
        assert_eq!(fixture.pending().entries[0].phase, Phase::Retired);
        drop(tracked);
        fixture.secrets.fail_delete.store(false, Ordering::SeqCst);
        let _reopened = fixture.open();
        assert!(!fixture.contains(&reference(1)));
        assert!(fixture.contains(&reference(2)));
    }
}

#[test]
fn another_host_cannot_reconcile_a_live_hosts_uncommitted_creation() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    tracked.store_new(&reference(1), &secret()).unwrap();
    assert!(fixture.open_with_scope(fixture.scope()).is_err());
    assert!(fixture.contains(&reference(1)));
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
    *fixture.records.lock().unwrap() = vec![record(1, GovernanceCredentialState::Ready)];
    drop(tracked);
    let _reopened = fixture.open();
    assert!(fixture.contains(&reference(1)));
}

#[test]
fn foreign_owner_device_workspace_and_unknown_schema_never_retire_secrets() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    let mut pending = tracked.read_pending().unwrap();
    pending
        .entries
        .push(PendingCredential::parse(&reference(1), Phase::Prepared).unwrap());
    tracked.write_pending(&pending).unwrap();
    fixture.secrets.store_new(&reference(1), &secret()).unwrap();
    drop(tracked);
    let mut owner = fixture.scope();
    owner.owner_person_id = "f".repeat(64);
    let mut device = fixture.scope();
    device.device_id = "f".repeat(32);
    let mut database = fixture.scope();
    database.workspace_database_key = "f".repeat(32);
    for scope in [owner, device, database] {
        assert!(fixture.open_with_scope(scope).is_err());
    }
    pending.schema_version += 1;
    fs::write(
        fixture.root.join(PENDING_FILE),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    assert!(fixture.open_with_scope(fixture.scope()).is_err());
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
    assert!(fixture.contains(&reference(1)));
}

#[test]
fn journal_failure_stops_before_secret_creation_and_signer_is_never_retired() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    let signer = ProtectedSecretRef::new(SIGNER_REFERENCE).unwrap();
    tracked.store_new(&signer, &secret()).unwrap();
    assert!(tracked.delete(&signer).is_err());
    fs::create_dir(fixture.root.join(PENDING_FILE)).unwrap();
    assert!(tracked.store_new(&reference(1), &secret()).is_err());
    assert_eq!(fixture.secrets.writes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
    assert!(fixture.contains(&signer));
}

#[test]
fn collision_does_not_delete_a_preexisting_secret_or_leave_an_owned_record() {
    let fixture = Fixture::new();
    fixture.secrets.store_new(&reference(1), &secret()).unwrap();
    let tracked = fixture.open();
    assert_eq!(
        tracked
            .store_new(&reference(1), &secret())
            .unwrap_err()
            .kind(),
        ProtectedSecretStoreErrorKind::AlreadyExists
    );
    assert!(fixture.pending().entries.is_empty());
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
}

#[test]
fn failed_secret_write_retains_prepared_record_without_claiming_creation() {
    let fixture = Fixture::new();
    let tracked = fixture.open();
    fixture.secrets.fail_write.store(true, Ordering::SeqCst);
    assert!(tracked.store_new(&reference(1), &secret()).is_err());
    assert_eq!(fixture.pending().entries[0].phase, Phase::Prepared);
    drop(tracked);
    let _reopened = fixture.open();
    assert_eq!(fixture.pending().entries[0].phase, Phase::Prepared);
    assert_eq!(fixture.secrets.deletes.load(Ordering::SeqCst), 0);
}

#[test]
fn lease_never_truncates_or_deletes_an_existing_nonempty_file() {
    let fixture = Fixture::new();
    fs::create_dir_all(&fixture.root).unwrap();
    let path = fixture.root.join("retirement-writer.lock");
    fs::write(&path, b"not an empty lock").unwrap();
    assert!(fixture.open_with_scope(fixture.scope()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"not an empty lock");
    assert_eq!(fixture.secrets.writes.load(Ordering::SeqCst), 0);
}
