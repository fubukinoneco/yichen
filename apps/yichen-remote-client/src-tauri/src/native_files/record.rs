use super::{journal::{Journal, RecordError, RecordStorage}, recovery::{Event, Preparation, Recovery}};
use sha2::{Digest, Sha256};
use yichen_contracts::TransferActor;

pub(super) struct ResumeOwner<'a> {
    pub record_id: &'a str,
    pub source_id: &'a str,
    pub actor: &'a TransferActor,
    pub storage_owner: &'a str,
}

pub(super) struct ReceiverRecord<S> {
    journal: Journal<S>,
    recovery: Recovery,
}

impl<S: RecordStorage> ReceiverRecord<S> {
    pub(super) fn create(storage: S, preparation: Preparation) -> Result<Self, RecordError> {
        let mut record = Self { journal: Journal::create(storage)?, recovery: Recovery::default() };
        record.append(Event::Prepared { preparation })?;
        Ok(record)
    }

    /// Expected owner comes from the current authenticated source and native
    /// device, not the record or an IPC value. It is continuity, not authority.
    pub(super) fn recover(storage: S, expected: ResumeOwner<'_>) -> Result<Self, RecordError> {
        Self::recover_checked(storage, |prepared| {
            prepared.record_id == expected.record_id && prepared.source_id == expected.source_id
                && &prepared.actor == expected.actor && prepared.receiver.storage_owner == expected.storage_owner
        })
    }

    /// Cleanup has current local ownership, not remote read authorization.
    /// The complete original locator still has to agree with the passive facts.
    pub(super) fn recover_for_native_owner(storage: S, record_id: &str, storage_owner: &str,
        device_id: &str) -> Result<Self, RecordError> {
        Self::recover_checked(storage, |prepared| {
            let encoded = serde_json::to_vec(&("yichen.remote-client.receiver-locator.v1", &prepared.source_id,
                &prepared.actor, &prepared.receiver.storage_owner, &prepared.operation_id));
            prepared.record_id == record_id && prepared.receiver.storage_owner == storage_owner
                && prepared.receiver.device_id == device_id
                && matches!(&prepared.actor, TransferActor::ServerMember { device_id: actual, .. } if actual == device_id)
                && encoded.is_ok_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == record_id)
        })
    }

    fn recover_checked(storage: S, valid: impl FnOnce(&Preparation) -> bool) -> Result<Self, RecordError> {
        let mut recovery = Recovery::default();
        let journal = Journal::recover(storage, |event| recovery.apply(event))?;
        if recovery.preparation.as_ref().is_none_or(|prepared| !valid(prepared)) {
            return Err(RecordError::Quarantined);
        }
        Ok(Self { journal, recovery })
    }

    pub(super) fn facts(&self) -> &Recovery { &self.recovery }

    pub(super) fn append(&mut self, event: Event) -> Result<(), RecordError> {
        self.recovery.validate(&event)?;
        self.journal.append(&event)?;
        self.recovery.apply(event)
    }

    #[cfg(test)]
    pub(super) fn into_storage(self) -> S { self.journal.into_storage() }
}
