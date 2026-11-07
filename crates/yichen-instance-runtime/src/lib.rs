#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use yichen_contracts::{
    INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceAccessRequest, InstanceCreateDisposition,
    InstanceCreateRequest, InstanceCreateResult, InstanceLifecycle, InstanceListRequest,
    InstanceOwnerRef, InstanceRevisionRequest, InstanceRuntimeEntry, InstanceRuntimeRecord,
    InstanceStatusPublishRequest, InstanceStatusSnapshot,
};

pub const INSTANCE_RUNTIME_MAX_INSTANCES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceRuntimeErrorKind {
    InvalidRequest,
    CapacityReached,
    InstanceUnknown,
    InstanceIdConflict,
    AccessDenied,
    RevisionConflict,
    InvalidTransition,
    RevisionExhausted,
    InvalidState,
    LockPoisoned,
}

pub struct InstanceRuntimeError {
    kind: InstanceRuntimeErrorKind,
}

impl InstanceRuntimeError {
    const fn new(kind: InstanceRuntimeErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> InstanceRuntimeErrorKind {
        self.kind
    }
}

impl fmt::Debug for InstanceRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InstanceRuntimeError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for InstanceRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen instance runtime error: {:?}", self.kind)
    }
}

impl std::error::Error for InstanceRuntimeError {}

#[derive(Default)]
struct RuntimeStore {
    instances: BTreeMap<String, InstanceRuntimeEntry>,
}

#[derive(Clone)]
pub struct InstanceRuntime {
    capacity: usize,
    store: Arc<Mutex<RuntimeStore>>,
}

impl Default for InstanceRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl InstanceRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(INSTANCE_RUNTIME_MAX_INSTANCES)
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.min(INSTANCE_RUNTIME_MAX_INSTANCES),
            store: Arc::new(Mutex::new(RuntimeStore::default())),
        }
    }

    pub fn create_or_reuse(
        &self,
        request: &InstanceCreateRequest,
    ) -> Result<InstanceCreateResult, InstanceRuntimeError> {
        request
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        if let Some(existing) = store.instances.get(&request.instance_id) {
            if !same_create_scope(existing, request) {
                return Err(InstanceRuntimeError::new(
                    InstanceRuntimeErrorKind::InstanceIdConflict,
                ));
            }
            if matches!(
                existing.instance.lifecycle,
                InstanceLifecycle::PendingDestroy | InstanceLifecycle::Destroyed
            ) {
                return Err(InstanceRuntimeError::new(
                    InstanceRuntimeErrorKind::InvalidTransition,
                ));
            }
            return create_result(InstanceCreateDisposition::Reused, existing.clone());
        }
        if store.instances.len() >= self.capacity {
            return Err(InstanceRuntimeError::new(
                InstanceRuntimeErrorKind::CapacityReached,
            ));
        }
        let entry = InstanceRuntimeEntry {
            instance: InstanceRuntimeRecord {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: request.owner_kind,
                owner_id: request.owner_id.clone(),
                instance_id: request.instance_id.clone(),
                person_id: request.person_id.clone(),
                workspace_id: request.workspace_id.clone(),
                lifecycle: InstanceLifecycle::Active,
                revision: 1,
            },
            status: None,
        };
        validate_entry(&entry)?;
        store
            .instances
            .insert(request.instance_id.clone(), entry.clone());
        create_result(InstanceCreateDisposition::Created, entry)
    }

    pub fn publish_status(
        &self,
        request: &InstanceStatusPublishRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        request
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        let current = scoped_entry_mut(
            &mut store,
            &request.instance_id,
            &request.person_id,
            &request.workspace_id,
        )?;
        require_revision(current, request.expected_revision)?;
        if matches!(
            current.instance.lifecycle,
            InstanceLifecycle::PendingDestroy | InstanceLifecycle::Destroyed
        ) {
            return Err(InstanceRuntimeError::new(
                InstanceRuntimeErrorKind::InvalidTransition,
            ));
        }
        let next_revision = next_revision(current.instance.revision)?;
        let mut next = current.clone();
        next.instance.revision = next_revision;
        next.status = Some(InstanceStatusSnapshot {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: request.instance_id.clone(),
            revision: next_revision,
            title: request.status.title.clone(),
            summary: request.status.summary.clone(),
            dirty: request.status.dirty,
            current_object_ref: request.status.current_object_ref.clone(),
            selection_ref: request.status.selection_ref.clone(),
            safe_fields: request.status.safe_fields.clone(),
            available_commands: request.status.available_commands.clone(),
        });
        validate_entry(&next)?;
        *current = next.clone();
        Ok(next)
    }

    pub fn get(
        &self,
        request: &InstanceAccessRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        request
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let store = self.lock_store()?;
        let entry = scoped_entry(
            &store,
            &request.instance_id,
            &request.person_id,
            &request.workspace_id,
        )?;
        Ok(entry.clone())
    }

    pub fn list(
        &self,
        request: &InstanceListRequest,
    ) -> Result<Vec<InstanceRuntimeEntry>, InstanceRuntimeError> {
        request
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let store = self.lock_store()?;
        Ok(store
            .instances
            .values()
            .filter(|entry| entry.instance.person_id == request.person_id)
            .filter(|entry| {
                request
                    .workspace_id
                    .as_ref()
                    .is_none_or(|workspace_id| entry.instance.workspace_id == *workspace_id)
            })
            .filter(|entry| {
                request.owner.as_ref().is_none_or(|owner| {
                    entry.instance.owner_kind == owner.owner_kind
                        && entry.instance.owner_id == owner.owner_id
                })
            })
            .filter(|entry| {
                request.include_destroyed
                    || entry.instance.lifecycle != InstanceLifecycle::Destroyed
            })
            .cloned()
            .collect())
    }

    pub fn suspend(
        &self,
        request: &InstanceRevisionRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        self.transition(
            request,
            &[InstanceLifecycle::Active],
            InstanceLifecycle::Suspended,
            false,
        )
    }

    pub fn resume(
        &self,
        request: &InstanceRevisionRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        self.transition(
            request,
            &[InstanceLifecycle::Suspended],
            InstanceLifecycle::Active,
            false,
        )
    }

    pub fn mark_pending_destroy(
        &self,
        request: &InstanceRevisionRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        self.transition(
            request,
            &[InstanceLifecycle::Active, InstanceLifecycle::Suspended],
            InstanceLifecycle::PendingDestroy,
            false,
        )
    }

    pub fn commit_destroy(
        &self,
        request: &InstanceRevisionRequest,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        self.transition(
            request,
            &[InstanceLifecycle::PendingDestroy],
            InstanceLifecycle::Destroyed,
            true,
        )
    }

    pub fn remove_owner(
        &self,
        owner: &InstanceOwnerRef,
    ) -> Result<Vec<InstanceRuntimeEntry>, InstanceRuntimeError> {
        owner
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        Ok(remove_matching(&mut store, |entry| {
            entry.instance.owner_kind == owner.owner_kind
                && entry.instance.owner_id == owner.owner_id
        }))
    }

    pub fn remove_person(
        &self,
        person_id: &str,
    ) -> Result<Vec<InstanceRuntimeEntry>, InstanceRuntimeError> {
        InstanceListRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            person_id: person_id.to_owned(),
            workspace_id: None,
            owner: None,
            include_destroyed: true,
        }
        .validate()
        .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        Ok(remove_matching(&mut store, |entry| {
            entry.instance.person_id == person_id
        }))
    }

    pub fn remove_instance(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Option<InstanceRuntimeEntry>, InstanceRuntimeError> {
        InstanceAccessRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
        }
        .validate()
        .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        let matches_scope = store.instances.get(instance_id).is_some_and(|entry| {
            entry.instance.person_id == person_id && entry.instance.workspace_id == workspace_id
        });
        if !matches_scope {
            return Ok(None);
        }
        Ok(store.instances.remove(instance_id))
    }

    pub fn restore_entry_for_rollback(
        &self,
        entry: InstanceRuntimeEntry,
    ) -> Result<(), InstanceRuntimeError> {
        validate_entry(&entry)?;
        let mut store = self.lock_store()?;
        store
            .instances
            .insert(entry.instance.instance_id.clone(), entry);
        Ok(())
    }

    fn transition(
        &self,
        request: &InstanceRevisionRequest,
        allowed_from: &[InstanceLifecycle],
        lifecycle: InstanceLifecycle,
        clear_status: bool,
    ) -> Result<InstanceRuntimeEntry, InstanceRuntimeError> {
        request
            .validate()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidRequest))?;
        let mut store = self.lock_store()?;
        let current = scoped_entry_mut(
            &mut store,
            &request.instance_id,
            &request.person_id,
            &request.workspace_id,
        )?;
        require_revision(current, request.expected_revision)?;
        if !allowed_from.contains(&current.instance.lifecycle) {
            return Err(InstanceRuntimeError::new(
                InstanceRuntimeErrorKind::InvalidTransition,
            ));
        }
        let mut next = current.clone();
        next.instance.lifecycle = lifecycle;
        next.instance.revision = next_revision(next.instance.revision)?;
        if clear_status {
            next.status = None;
        }
        validate_entry(&next)?;
        *current = next.clone();
        Ok(next)
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, RuntimeStore>, InstanceRuntimeError> {
        self.store
            .lock()
            .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::LockPoisoned))
    }
}

fn same_create_scope(entry: &InstanceRuntimeEntry, request: &InstanceCreateRequest) -> bool {
    entry.instance.owner_kind == request.owner_kind
        && entry.instance.owner_id == request.owner_id
        && entry.instance.person_id == request.person_id
        && entry.instance.workspace_id == request.workspace_id
}

fn create_result(
    disposition: InstanceCreateDisposition,
    entry: InstanceRuntimeEntry,
) -> Result<InstanceCreateResult, InstanceRuntimeError> {
    let result = InstanceCreateResult { disposition, entry };
    result
        .validate()
        .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidState))?;
    Ok(result)
}

fn scoped_entry<'a>(
    store: &'a RuntimeStore,
    instance_id: &str,
    person_id: &str,
    workspace_id: &str,
) -> Result<&'a InstanceRuntimeEntry, InstanceRuntimeError> {
    let entry = store
        .instances
        .get(instance_id)
        .ok_or_else(|| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InstanceUnknown))?;
    if entry.instance.person_id != person_id || entry.instance.workspace_id != workspace_id {
        return Err(InstanceRuntimeError::new(
            InstanceRuntimeErrorKind::AccessDenied,
        ));
    }
    Ok(entry)
}

fn scoped_entry_mut<'a>(
    store: &'a mut RuntimeStore,
    instance_id: &str,
    person_id: &str,
    workspace_id: &str,
) -> Result<&'a mut InstanceRuntimeEntry, InstanceRuntimeError> {
    let entry = store
        .instances
        .get_mut(instance_id)
        .ok_or_else(|| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InstanceUnknown))?;
    if entry.instance.person_id != person_id || entry.instance.workspace_id != workspace_id {
        return Err(InstanceRuntimeError::new(
            InstanceRuntimeErrorKind::AccessDenied,
        ));
    }
    Ok(entry)
}

fn require_revision(
    entry: &InstanceRuntimeEntry,
    expected_revision: u64,
) -> Result<(), InstanceRuntimeError> {
    if entry.instance.revision != expected_revision {
        return Err(InstanceRuntimeError::new(
            InstanceRuntimeErrorKind::RevisionConflict,
        ));
    }
    Ok(())
}

fn next_revision(revision: u64) -> Result<u64, InstanceRuntimeError> {
    revision
        .checked_add(1)
        .ok_or_else(|| InstanceRuntimeError::new(InstanceRuntimeErrorKind::RevisionExhausted))
}

fn validate_entry(entry: &InstanceRuntimeEntry) -> Result<(), InstanceRuntimeError> {
    entry
        .validate()
        .map_err(|_| InstanceRuntimeError::new(InstanceRuntimeErrorKind::InvalidState))
}

fn remove_matching(
    store: &mut RuntimeStore,
    mut matches: impl FnMut(&InstanceRuntimeEntry) -> bool,
) -> Vec<InstanceRuntimeEntry> {
    let ids = store
        .instances
        .iter()
        .filter(|(_, entry)| matches(entry))
        .map(|(instance_id, _)| instance_id.clone())
        .collect::<Vec<_>>();
    ids.into_iter()
        .filter_map(|instance_id| store.instances.remove(&instance_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use yichen_contracts::{
        InstanceObjectRef, InstanceOwnerKind, InstanceSafeField, InstanceSafeFieldValue,
        InstanceStatusDraft,
    };

    use super::*;

    fn create(instance_id: &str, person_id: &str, owner_id: &str) -> InstanceCreateRequest {
        InstanceCreateRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            owner_kind: InstanceOwnerKind::Component,
            owner_id: owner_id.to_owned(),
            instance_id: instance_id.to_owned(),
            person_id: person_id.to_owned(),
            workspace_id: "workspace-01".to_owned(),
        }
    }

    fn access(instance_id: &str, person_id: &str) -> InstanceAccessRequest {
        InstanceAccessRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: person_id.to_owned(),
            workspace_id: "workspace-01".to_owned(),
        }
    }

    fn revision(instance_id: &str, expected_revision: u64) -> InstanceRevisionRequest {
        InstanceRevisionRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            expected_revision,
        }
    }

    fn status_request(instance_id: &str, expected_revision: u64) -> InstanceStatusPublishRequest {
        InstanceStatusPublishRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            expected_revision,
            status: InstanceStatusDraft {
                title: Some("Journal draft".to_owned()),
                summary: Some("Editing an unsaved entry".to_owned()),
                dirty: true,
                current_object_ref: Some(InstanceObjectRef {
                    object_type: "journal.entry".to_owned(),
                    object_id: "entry-01".to_owned(),
                    committed_revision: None,
                }),
                selection_ref: None,
                safe_fields: vec![InstanceSafeField {
                    key: "journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(42),
                }],
                available_commands: vec!["journal.insert".to_owned()],
            },
        }
    }

    #[test]
    fn create_is_reusable_only_inside_the_exact_owner_scope() {
        let runtime = InstanceRuntime::new();
        let request = create("instance-01", "person-01", "yichen.journal");
        let created = runtime.create_or_reuse(&request).expect("create");
        assert_eq!(created.disposition, InstanceCreateDisposition::Created);
        assert_eq!(created.entry.instance.revision, 1);

        let reused = runtime.create_or_reuse(&request).expect("reuse");
        assert_eq!(reused.disposition, InstanceCreateDisposition::Reused);

        let collision = runtime
            .create_or_reuse(&create("instance-01", "person-02", "yichen.journal"))
            .expect_err("cross-person collision");
        assert_eq!(
            collision.kind(),
            InstanceRuntimeErrorKind::InstanceIdConflict
        );
    }

    #[test]
    fn publish_get_and_list_use_one_optimistic_revision() {
        let runtime = InstanceRuntime::new();
        runtime
            .create_or_reuse(&create("instance-01", "person-01", "yichen.journal"))
            .expect("create");
        runtime
            .create_or_reuse(&create("instance-02", "person-01", "yichen.music_player"))
            .expect("create second");

        let published = runtime
            .publish_status(&status_request("instance-01", 1))
            .expect("publish");
        assert_eq!(published.instance.revision, 2);
        assert_eq!(published.status.as_ref().expect("status").revision, 2);
        assert!(published.status.as_ref().expect("status").dirty);

        let stale = runtime
            .publish_status(&status_request("instance-01", 1))
            .expect_err("stale publish");
        assert_eq!(stale.kind(), InstanceRuntimeErrorKind::RevisionConflict);

        let loaded = runtime
            .get(&access("instance-01", "person-01"))
            .expect("get");
        assert_eq!(loaded, published);
        let listed = runtime
            .list(&InstanceListRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                person_id: "person-01".to_owned(),
                workspace_id: Some("workspace-01".to_owned()),
                owner: Some(InstanceOwnerRef {
                    owner_kind: InstanceOwnerKind::Component,
                    owner_id: "yichen.journal".to_owned(),
                }),
                include_destroyed: false,
            })
            .expect("list");
        assert_eq!(listed, vec![published]);
    }

    #[test]
    fn lifecycle_requires_expected_revision_and_clears_destroyed_status() {
        let runtime = InstanceRuntime::new();
        runtime
            .create_or_reuse(&create("instance-01", "person-01", "yichen.journal"))
            .expect("create");
        let published = runtime
            .publish_status(&status_request("instance-01", 1))
            .expect("publish");
        let suspended = runtime
            .suspend(&revision("instance-01", published.instance.revision))
            .expect("suspend");
        assert_eq!(suspended.instance.lifecycle, InstanceLifecycle::Suspended);
        let resumed = runtime
            .resume(&revision("instance-01", suspended.instance.revision))
            .expect("resume");
        let pending = runtime
            .mark_pending_destroy(&revision("instance-01", resumed.instance.revision))
            .expect("pending destroy");
        let destroyed = runtime
            .commit_destroy(&revision("instance-01", pending.instance.revision))
            .expect("destroy");
        assert_eq!(destroyed.instance.lifecycle, InstanceLifecycle::Destroyed);
        assert!(destroyed.status.is_none());
        assert_eq!(destroyed.instance.revision, 6);
    }

    #[test]
    fn owner_and_person_removal_are_bounded_store_cleanup_operations() {
        let runtime = InstanceRuntime::new();
        runtime
            .create_or_reuse(&create("instance-01", "person-01", "yichen.journal"))
            .expect("create");
        runtime
            .create_or_reuse(&create("instance-02", "person-01", "yichen.music_player"))
            .expect("create");
        runtime
            .create_or_reuse(&create("instance-03", "person-02", "yichen.journal"))
            .expect("create");

        let removed_owner = runtime
            .remove_owner(&InstanceOwnerRef {
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.music_player".to_owned(),
            })
            .expect("remove owner");
        assert_eq!(removed_owner.len(), 1);
        let removed_person = runtime.remove_person("person-01").expect("remove person");
        assert_eq!(removed_person.len(), 1);
        assert!(runtime.get(&access("instance-03", "person-02")).is_ok());
    }

    #[test]
    fn concurrent_publish_has_exactly_one_winner() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<InstanceRuntime>();

        let runtime = Arc::new(InstanceRuntime::new());
        runtime
            .create_or_reuse(&create("instance-01", "person-01", "yichen.journal"))
            .expect("create");
        let barrier = Arc::new(Barrier::new(3));
        let handles = (0..2)
            .map(|_| {
                let runtime = Arc::clone(&runtime);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    runtime.publish_status(&status_request("instance-01", 1))
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| result
                    .as_ref()
                    .is_err_and(|error| error.kind() == InstanceRuntimeErrorKind::RevisionConflict))
                .count(),
            1
        );
    }

    #[test]
    fn configured_capacity_cannot_exceed_the_global_bound() {
        let runtime = InstanceRuntime::with_capacity(1);
        runtime
            .create_or_reuse(&create("instance-01", "person-01", "yichen.journal"))
            .expect("first");
        let error = runtime
            .create_or_reuse(&create("instance-02", "person-01", "yichen.music_player"))
            .expect_err("capacity");
        assert_eq!(error.kind(), InstanceRuntimeErrorKind::CapacityReached);
    }
}
