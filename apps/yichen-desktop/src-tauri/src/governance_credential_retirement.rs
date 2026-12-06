use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_xingshi_runtime::{ExternalCoreAdminRecord, GovernanceCredentialState};

pub(super) const PENDING_CREDENTIAL_SCHEMA_VERSION: u16 = 1;
const PENDING_FILE: &str = "pending-credentials.v1.json";
const MAX_PENDING_BYTES: u64 = 1024 * 1024;
const SIGNER_REFERENCE: &str = "beichen.governance.receiptsigner.v1";

type Snapshot =
    dyn Fn() -> Result<Vec<ExternalCoreAdminRecord>, ProtectedSecretStoreError> + Send + Sync;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetirementScope {
    pub owner_person_id: String,
    pub device_id: String,
    pub workspace_database_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Prepared,
    Created,
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingCredential {
    credential_id: String,
    credential_revision: u64,
    phase: Phase,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingCredentials {
    schema_version: u16,
    scope: RetirementScope,
    entries: Vec<PendingCredential>,
}

pub(super) struct TrackedGovernanceSecrets {
    root: PathBuf,
    scope: RetirementScope,
    inner: Arc<dyn ProtectedSecretStore>,
    snapshot: Arc<Snapshot>,
    operation: Mutex<()>,
    reconcile_on_drop: bool,
    _lease: File,
}

impl TrackedGovernanceSecrets {
    pub(super) fn open(
        root: PathBuf,
        scope: RetirementScope,
        inner: Arc<dyn ProtectedSecretStore>,
        snapshot: Arc<Snapshot>,
    ) -> Result<(Arc<Self>, Vec<ExternalCoreAdminRecord>), ProtectedSecretStoreError> {
        if !lower_hex(&scope.owner_person_id, 64)
            || !lower_hex(&scope.device_id, 32)
            || yichen_postgres_runtime::WorkspaceDatabaseKey::new(&scope.workspace_database_key)
                .is_err()
        {
            return Err(unavailable());
        }
        ensure_directory(&root)?;
        let lease = acquire_lease(&root)?;
        let mut tracked = Self {
            root,
            scope,
            inner,
            snapshot,
            operation: Mutex::new(()),
            reconcile_on_drop: false,
            _lease: lease,
        };
        let records = (tracked.snapshot)()?;
        tracked.reconcile(&records)?;
        tracked.reconcile_on_drop = true;
        Ok((Arc::new(tracked), records))
    }

    fn read_pending(&self) -> Result<PendingCredentials, ProtectedSecretStoreError> {
        let path = self.root.join(PENDING_FILE);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PendingCredentials {
                    schema_version: PENDING_CREDENTIAL_SCHEMA_VERSION,
                    scope: self.scope.clone(),
                    entries: vec![],
                });
            }
            Err(_) => return Err(unavailable()),
        };
        if reparse(&fs::symlink_metadata(&path).map_err(|_| unavailable())?)
            || !file.metadata().map_err(|_| unavailable())?.is_file()
        {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_PENDING_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable())?;
        if bytes.len() as u64 > MAX_PENDING_BYTES {
            return Err(unavailable());
        }
        let pending: PendingCredentials =
            serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        if pending.schema_version != PENDING_CREDENTIAL_SCHEMA_VERSION
            || pending.scope != self.scope
        {
            return Err(unavailable());
        }
        let mut seen = std::collections::BTreeSet::new();
        for entry in &pending.entries {
            let reference = entry.reference()?;
            if !seen.insert(reference.as_str().to_owned()) {
                return Err(unavailable());
            }
        }
        Ok(pending)
    }

    fn write_pending(&self, pending: &PendingCredentials) -> Result<(), ProtectedSecretStoreError> {
        let bytes = serde_json::to_vec(pending).map_err(|_| unavailable())?;
        if bytes.len() as u64 > MAX_PENDING_BYTES {
            return Err(unavailable());
        }
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| unavailable())?;
        let temporary = self
            .root
            .join(format!(".pending-{}.tmp", hex::encode(nonce)));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| unavailable())?;
        let result = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| publish(&temporary, &self.root.join(PENDING_FILE)));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|_| unavailable())
    }

    fn reconcile(
        &self,
        records: &[ExternalCoreAdminRecord],
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut pending = self.read_pending()?;
        let original = pending.entries.clone();
        pending.entries.retain(|entry| {
            if current_reference(records, entry) {
                return false;
            }
            if entry.phase == Phase::Prepared && !retired_reference(records, entry) {
                return true;
            }
            match entry
                .reference()
                .and_then(|reference| delete_present(self.inner.as_ref(), &reference))
            {
                Ok(()) => false,
                Err(_) => {
                    report_pending();
                    true
                }
            }
        });
        if pending.entries != original {
            self.write_pending(&pending)?;
        }
        Ok(())
    }
}

impl ProtectedSecretStore for TrackedGovernanceSecrets {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        if reference.as_str() == SIGNER_REFERENCE {
            return self.inner.store_new(reference, secret);
        }
        let entry = PendingCredential::parse(reference, Phase::Prepared)?;
        let _operation = self.operation.lock().map_err(|_| unavailable())?;
        let mut pending = self.read_pending()?;
        if pending
            .entries
            .iter()
            .any(|value| value.same_reference(&entry))
        {
            return Err(unavailable());
        }
        pending.entries.push(entry.clone());
        self.write_pending(&pending)?;
        if let Err(error) = self.inner.store_new(reference, secret) {
            if error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists {
                pending.entries.pop();
                if self.write_pending(&pending).is_err() {
                    report_pending();
                }
            }
            return Err(error);
        }
        pending.entries.last_mut().ok_or_else(unavailable)?.phase = Phase::Created;
        if let Err(error) = self.write_pending(&pending) {
            // No DB callback has run yet; only this exact successful create is ours.
            if delete_present(self.inner.as_ref(), reference).is_err() {
                report_pending();
            }
            return Err(error);
        }
        Ok(())
    }

    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        if reference.as_str() != SIGNER_REFERENCE {
            PendingCredential::parse(reference, Phase::Prepared)?;
        }
        self.inner.load(reference)
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        // The fixed shared signer is never owned by a retirement record.
        let mut entry = PendingCredential::parse(reference, Phase::Retired)?;
        let _operation = self.operation.lock().map_err(|_| unavailable())?;
        let mut pending = self.read_pending()?;
        let records = (self.snapshot)()?;
        if current_reference(&records, &entry) {
            pending
                .entries
                .retain(|value| !value.same_reference(&entry));
            if self.write_pending(&pending).is_err() {
                report_pending();
            }
            return Err(unavailable());
        }
        if let Some(original) = pending
            .entries
            .iter()
            .find(|value| value.same_reference(&entry))
        {
            if original.phase == Phase::Prepared && !retired_reference(&records, &entry) {
                return Err(unavailable());
            }
            entry = original.clone();
        } else {
            if !retired_reference(&records, &entry) {
                return Err(unavailable());
            }
            pending.entries.push(entry.clone());
            self.write_pending(&pending)?;
        }
        delete_present(self.inner.as_ref(), reference)?;
        pending
            .entries
            .retain(|value| !value.same_reference(&entry));
        if self.write_pending(&pending).is_err() {
            report_pending();
        }
        Ok(())
    }
}

impl Drop for TrackedGovernanceSecrets {
    fn drop(&mut self) {
        if !self.reconcile_on_drop {
            return;
        }
        // The same file lease stays held through this bounded synchronous cleanup.
        let result = self.read_pending().and_then(|pending| {
            if pending.entries.is_empty() {
                return Ok(());
            }
            let records = (self.snapshot)()?;
            self.reconcile(&records)
        });
        if result.is_err() {
            report_pending();
        }
    }
}

impl PendingCredential {
    fn parse(
        reference: &ProtectedSecretRef,
        phase: Phase,
    ) -> Result<Self, ProtectedSecretStoreError> {
        let mut parts = reference.as_str().split('.');
        if parts.next() != Some("beichengovernance") {
            return Err(unavailable());
        }
        let credential_id = parts.next().ok_or_else(unavailable)?.to_owned();
        let revision = parts.next().ok_or_else(unavailable)?;
        let credential_revision = revision.parse::<u64>().map_err(|_| unavailable())?;
        if parts.next().is_some()
            || !credential_id
                .strip_prefix("gcred")
                .is_some_and(|id| lower_hex(id, 32))
            || credential_revision == 0
            || credential_revision.to_string() != revision
        {
            return Err(unavailable());
        }
        Ok(Self {
            credential_id,
            credential_revision,
            phase,
        })
    }

    fn reference(&self) -> Result<ProtectedSecretRef, ProtectedSecretStoreError> {
        let reference = ProtectedSecretRef::new(format!(
            "beichengovernance.{}.{}",
            self.credential_id, self.credential_revision
        ))
        .map_err(|_| unavailable())?;
        Self::parse(&reference, self.phase)?;
        Ok(reference)
    }

    fn same_reference(&self, other: &Self) -> bool {
        self.credential_id == other.credential_id
            && self.credential_revision == other.credential_revision
    }
}

fn current_reference(records: &[ExternalCoreAdminRecord], entry: &PendingCredential) -> bool {
    records.iter().any(|record| {
        record.credential_record_id == entry.credential_id
            && record.credential_revision == entry.credential_revision
            && record.credential_state != GovernanceCredentialState::Revoked
    })
}

fn retired_reference(records: &[ExternalCoreAdminRecord], entry: &PendingCredential) -> bool {
    records.iter().any(|record| {
        record.credential_record_id == entry.credential_id
            && (record.credential_revision > entry.credential_revision
                || (record.credential_revision == entry.credential_revision
                    && record.credential_state == GovernanceCredentialState::Revoked))
    })
}

fn delete_present(
    store: &dyn ProtectedSecretStore,
    reference: &ProtectedSecretRef,
) -> Result<(), ProtectedSecretStoreError> {
    match store.delete(reference) {
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn ensure_directory(path: &Path) -> Result<(), ProtectedSecretStoreError> {
    if !path.is_absolute() {
        return Err(unavailable());
    }
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if !metadata.is_dir() || reparse(&metadata) => return Err(unavailable()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable()),
        }
    }
    fs::create_dir_all(path).map_err(|_| unavailable())
}

fn reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(windows)]
fn acquire_lease(root: &Path) -> Result<File, ProtectedSecretStoreError> {
    use std::os::windows::fs::OpenOptionsExt;
    let path = root.join("retirement-writer.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(0x00200000)
        .open(path)
        .map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file() || reparse(&metadata) || metadata.len() != 0 {
        return Err(unavailable());
    }
    Ok(file)
}

#[cfg(not(windows))]
fn acquire_lease(_: &Path) -> Result<File, ProtectedSecretStoreError> {
    Err(unavailable())
}

fn publish(source: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        yichen_webview_native::durable_move(source, target, true)
    }
    #[cfg(not(windows))]
    {
        let _ = (source, target);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

fn unavailable() -> ProtectedSecretStoreError {
    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
}
fn report_pending() {
    eprintln!("YICHEN-GOVERNANCE-RETIREMENT-PENDING");
}

#[cfg(all(test, windows))]
#[path = "governance_credential_retirement_tests.rs"]
mod tests;
