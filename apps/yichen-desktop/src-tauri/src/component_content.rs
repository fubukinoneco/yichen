use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use yichen_contracts::{
    COMPONENT_CONTENT_CONTRACT_VERSION, COMPONENT_CONTENT_MAX_PATCH_OUTCOMES,
    COMPONENT_CONTENT_MAX_PENDING_PATCHES, ComponentContentGetRequest,
    ComponentContentPatchEnvelope, ComponentContentPatchOutcome,
    ComponentContentPatchOutcomeStatus, ComponentContentPatchRejectRequest,
    ComponentContentPatchStatusRequest, ComponentContentPublishRequest, ComponentContentSnapshot,
    ComponentContentState, INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceAccessRequest,
    InstanceLifecycle, InstanceOwnerKind,
};
use yichen_instance_runtime::InstanceRuntime;

#[derive(Clone)]
pub struct ComponentContentService {
    runtime: InstanceRuntime,
    store: ComponentContentStore,
}

#[derive(Clone, Default)]
pub struct ComponentContentStore {
    inner: Arc<Mutex<BTreeMap<String, StoredContent>>>,
}

#[derive(Clone)]
struct StoredContent {
    person_id: String,
    workspace_id: String,
    component_id: String,
    snapshot: Option<ComponentContentSnapshot>,
    pending_patches: Vec<ComponentContentPatchEnvelope>,
    terminal_patch_outcomes: VecDeque<ComponentContentPatchOutcome>,
}

#[derive(Clone)]
pub(crate) struct ComponentContentRollback(Option<StoredContent>);

impl ComponentContentService {
    pub fn new(runtime: InstanceRuntime, store: ComponentContentStore) -> Self {
        Self { runtime, store }
    }

    pub fn publish(
        &self,
        request: &ComponentContentPublishRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        request
            .validate()
            .map_err(|_| "component.content_publish_invalid")?;
        self.authorize(
            &request.instance_id,
            &request.component_id,
            person_id,
            workspace_id,
        )?;
        self.store.publish(request, person_id, workspace_id)
    }

    pub fn get(
        &self,
        request: &ComponentContentGetRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        request
            .validate()
            .map_err(|_| "component.content_get_invalid")?;
        let entry = self.runtime_entry(&request.instance_id, person_id, workspace_id)?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component {
            return Err("component.content_owner_invalid");
        }
        self.store.get(
            &request.instance_id,
            &entry.instance.owner_id,
            person_id,
            workspace_id,
        )
    }

    pub fn queue_patch(
        &self,
        patch: ComponentContentPatchEnvelope,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        patch
            .validate()
            .map_err(|_| "component.content_patch_invalid")?;
        self.authorize(
            &patch.instance_id,
            &patch.component_id,
            person_id,
            workspace_id,
        )?;
        self.store.queue_patch(patch, person_id, workspace_id)
    }

    pub fn reject_patch(
        &self,
        request: &ComponentContentPatchRejectRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        request
            .validate()
            .map_err(|_| "component.content_patch_reject_invalid")?;
        self.authorize(
            &request.instance_id,
            &request.component_id,
            person_id,
            workspace_id,
        )?;
        self.store.reject_patch(request, person_id, workspace_id)
    }

    pub fn patch_status(
        &self,
        request: &ComponentContentPatchStatusRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentPatchOutcome, &'static str> {
        request
            .validate()
            .map_err(|_| "component.content_patch_status_invalid")?;
        let entry = self.runtime_entry(&request.instance_id, person_id, workspace_id)?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component
            || matches!(
                entry.instance.lifecycle,
                InstanceLifecycle::PendingDestroy | InstanceLifecycle::Destroyed
            )
        {
            return Err("component.content_instance_unavailable");
        }
        self.store
            .patch_status(request, &entry.instance.owner_id, person_id, workspace_id)
    }

    pub fn clear_instance(&self, instance_id: &str) -> Result<(), &'static str> {
        self.store.clear_instance(instance_id)
    }

    pub(crate) fn snapshot_instance_for_rollback(
        &self,
        instance_id: &str,
    ) -> Result<ComponentContentRollback, &'static str> {
        let stored = self
            .store
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?
            .get(instance_id)
            .cloned();
        Ok(ComponentContentRollback(stored))
    }

    pub(crate) fn restore_instance_for_rollback(
        &self,
        instance_id: &str,
        rollback: ComponentContentRollback,
    ) -> Result<(), &'static str> {
        let mut store = self
            .store
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        match rollback.0 {
            Some(stored) => {
                store.insert(instance_id.to_owned(), stored);
            }
            None => {
                store.remove(instance_id);
            }
        }
        Ok(())
    }

    pub fn clear_person(&self, person_id: &str) -> Result<usize, &'static str> {
        self.store.clear_person(person_id)
    }

    fn authorize(
        &self,
        instance_id: &str,
        component_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        let entry = self.runtime_entry(instance_id, person_id, workspace_id)?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component
            || entry.instance.owner_id != component_id
        {
            return Err("component.content_owner_invalid");
        }
        if matches!(
            entry.instance.lifecycle,
            InstanceLifecycle::PendingDestroy | InstanceLifecycle::Destroyed
        ) {
            return Err("component.content_instance_unavailable");
        }
        Ok(())
    }

    fn runtime_entry(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<yichen_contracts::InstanceRuntimeEntry, &'static str> {
        self.runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: instance_id.to_owned(),
                person_id: person_id.to_owned(),
                workspace_id: workspace_id.to_owned(),
            })
            .map_err(|_| "component.content_instance_unavailable")
    }
}

impl ComponentContentStore {
    fn publish(
        &self,
        request: &ComponentContentPublishRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        let mut store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let mut candidate = match store.get(&request.instance_id) {
            Some(entry) => {
                require_scope(entry, &request.component_id, person_id, workspace_id)?;
                entry.clone()
            }
            None => StoredContent {
                person_id: person_id.to_owned(),
                workspace_id: workspace_id.to_owned(),
                component_id: request.component_id.clone(),
                snapshot: None,
                pending_patches: Vec::new(),
                terminal_patch_outcomes: VecDeque::new(),
            },
        };
        let current_revision = candidate
            .snapshot
            .as_ref()
            .map_or(0, |value| value.revision);
        if current_revision != request.expected_revision {
            return Err("component.content_revision_conflict");
        }
        if candidate
            .pending_patches
            .iter()
            .any(|patch| patch.expected_revision != current_revision)
        {
            return Err("component.content_patch_revision_invalid");
        }
        let pending_patch_ids = candidate
            .pending_patches
            .iter()
            .map(|patch| patch.patch_id.as_str())
            .collect::<Vec<_>>();
        if pending_patch_ids
            != request
                .applied_patch_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        {
            return Err("component.content_patch_ack_invalid");
        }
        let revision = current_revision
            .checked_add(1)
            .ok_or("component.content_revision_exhausted")?;
        let snapshot = ComponentContentSnapshot {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            component_id: request.component_id.clone(),
            instance_id: request.instance_id.clone(),
            revision,
            document: request.document.clone(),
        };
        snapshot
            .validate()
            .map_err(|_| "component.content_snapshot_invalid")?;
        for patch in &candidate.pending_patches {
            push_terminal_outcome(
                &mut candidate.terminal_patch_outcomes,
                ComponentContentPatchOutcome {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: patch.component_id.clone(),
                    instance_id: patch.instance_id.clone(),
                    patch_id: patch.patch_id.clone(),
                    status: ComponentContentPatchOutcomeStatus::Applied,
                    expected_revision: patch.expected_revision,
                    resulting_revision: Some(revision),
                    cause: None,
                },
            )?;
        }
        candidate.pending_patches.clear();
        candidate.snapshot = Some(snapshot);
        let result = state(&candidate)?;
        store.insert(request.instance_id.clone(), candidate);
        Ok(result)
    }

    fn get(
        &self,
        instance_id: &str,
        component_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        let store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let Some(entry) = store.get(instance_id) else {
            return Ok(ComponentContentState {
                snapshot: None,
                pending_patches: Vec::new(),
            });
        };
        require_scope(entry, component_id, person_id, workspace_id)?;
        state(entry)
    }

    fn queue_patch(
        &self,
        patch: ComponentContentPatchEnvelope,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        let mut store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let entry = store
            .get(&patch.instance_id)
            .ok_or("component.content_snapshot_unavailable")?;
        require_scope(entry, &patch.component_id, person_id, workspace_id)?;
        let snapshot = entry
            .snapshot
            .as_ref()
            .ok_or("component.content_snapshot_unavailable")?;
        if snapshot.revision != patch.expected_revision {
            return Err("component.content_revision_conflict");
        }
        if entry
            .terminal_patch_outcomes
            .iter()
            .any(|outcome| outcome.patch_id == patch.patch_id)
            || entry
                .pending_patches
                .iter()
                .any(|pending| pending.patch_id == patch.patch_id)
        {
            return Err("component.content_patch_duplicate");
        }
        if !entry.pending_patches.is_empty() {
            return Err("component.content_patch_busy");
        }
        if entry.pending_patches.len() >= COMPONENT_CONTENT_MAX_PENDING_PATCHES {
            return Err("component.content_patch_capacity_reached");
        }
        let instance_id = patch.instance_id.clone();
        let mut candidate = entry.clone();
        candidate.pending_patches.push(patch);
        let result = state(&candidate)?;
        store.insert(instance_id, candidate);
        Ok(result)
    }

    fn reject_patch(
        &self,
        request: &ComponentContentPatchRejectRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentState, &'static str> {
        let mut store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let entry = store
            .get(&request.instance_id)
            .ok_or("component.content_snapshot_unavailable")?;
        require_scope(entry, &request.component_id, person_id, workspace_id)?;
        let snapshot = entry
            .snapshot
            .as_ref()
            .ok_or("component.content_snapshot_unavailable")?;
        if snapshot.revision != request.expected_revision {
            return Err("component.content_revision_conflict");
        }
        let position = entry
            .pending_patches
            .iter()
            .position(|patch| patch.patch_id == request.patch_id)
            .ok_or("component.content_patch_reject_unknown")?;
        if entry.pending_patches[position].expected_revision != snapshot.revision {
            return Err("component.content_patch_revision_invalid");
        }
        let mut candidate = entry.clone();
        let patch = candidate.pending_patches.remove(position);
        push_terminal_outcome(
            &mut candidate.terminal_patch_outcomes,
            ComponentContentPatchOutcome {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: patch.component_id,
                instance_id: patch.instance_id,
                patch_id: patch.patch_id,
                status: ComponentContentPatchOutcomeStatus::Rejected,
                expected_revision: patch.expected_revision,
                resulting_revision: Some(snapshot.revision),
                cause: Some(request.cause.clone()),
            },
        )?;
        let result = state(&candidate)?;
        store.insert(request.instance_id.clone(), candidate);
        Ok(result)
    }

    fn patch_status(
        &self,
        request: &ComponentContentPatchStatusRequest,
        component_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentContentPatchOutcome, &'static str> {
        let store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let entry = store
            .get(&request.instance_id)
            .ok_or("component.content_patch_status_unknown")?;
        require_scope(entry, component_id, person_id, workspace_id)?;
        if let Some(patch) = entry
            .pending_patches
            .iter()
            .find(|patch| patch.patch_id == request.patch_id)
        {
            let outcome = ComponentContentPatchOutcome {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: patch.component_id.clone(),
                instance_id: patch.instance_id.clone(),
                patch_id: patch.patch_id.clone(),
                status: ComponentContentPatchOutcomeStatus::Queued,
                expected_revision: patch.expected_revision,
                resulting_revision: None,
                cause: None,
            };
            outcome
                .validate()
                .map_err(|_| "component.content_patch_status_invalid")?;
            return Ok(outcome);
        }
        entry
            .terminal_patch_outcomes
            .iter()
            .rev()
            .find(|outcome| outcome.patch_id == request.patch_id)
            .cloned()
            .ok_or("component.content_patch_status_unknown")
    }

    fn clear_instance(&self, instance_id: &str) -> Result<(), &'static str> {
        self.inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?
            .remove(instance_id);
        Ok(())
    }

    fn clear_person(&self, person_id: &str) -> Result<usize, &'static str> {
        let mut store = self
            .inner
            .lock()
            .map_err(|_| "component.content_state_unavailable")?;
        let before = store.len();
        store.retain(|_, entry| entry.person_id != person_id);
        Ok(before.saturating_sub(store.len()))
    }
}

fn push_terminal_outcome(
    outcomes: &mut VecDeque<ComponentContentPatchOutcome>,
    outcome: ComponentContentPatchOutcome,
) -> Result<(), &'static str> {
    outcome
        .validate()
        .map_err(|_| "component.content_patch_status_invalid")?;
    if outcomes
        .iter()
        .any(|candidate| candidate.patch_id == outcome.patch_id)
    {
        return Err("component.content_patch_duplicate");
    }
    outcomes.push_back(outcome);
    while outcomes.len() > COMPONENT_CONTENT_MAX_PATCH_OUTCOMES {
        outcomes.pop_front();
    }
    Ok(())
}

fn require_scope(
    entry: &StoredContent,
    component_id: &str,
    person_id: &str,
    workspace_id: &str,
) -> Result<(), &'static str> {
    if entry.component_id != component_id
        || entry.person_id != person_id
        || entry.workspace_id != workspace_id
    {
        Err("component.content_scope_mismatch")
    } else {
        Ok(())
    }
}

fn state(entry: &StoredContent) -> Result<ComponentContentState, &'static str> {
    let state = ComponentContentState {
        snapshot: entry.snapshot.clone(),
        pending_patches: entry.pending_patches.clone(),
    };
    state
        .validate()
        .map_err(|_| "component.content_state_invalid")?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ComponentContentDocument, ComponentContentPatch, InstanceCreateRequest, InstanceOwnerKind,
    };

    use super::*;

    fn service() -> ComponentContentService {
        let runtime = InstanceRuntime::default();
        runtime
            .create_or_reuse(&InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            })
            .expect("runtime instance");
        ComponentContentService::new(runtime, ComponentContentStore::default())
    }

    fn publish(
        expected_revision: u64,
        applied_patch_ids: Vec<String>,
    ) -> ComponentContentPublishRequest {
        ComponentContentPublishRequest {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            component_id: "yichen.journal".to_owned(),
            instance_id: "instance-01".to_owned(),
            expected_revision,
            document: ComponentContentDocument {
                title: Some("Draft".to_owned()),
                format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                text: "hello".to_owned(),
                rich_document: Some(json!({"root": {"children": []}})),
            },
            applied_patch_ids,
        }
    }

    fn patch(patch_id: &str, expected_revision: u64) -> ComponentContentPatchEnvelope {
        ComponentContentPatchEnvelope {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            patch_id: patch_id.to_owned(),
            component_id: "yichen.journal".to_owned(),
            instance_id: "instance-01".to_owned(),
            expected_revision,
            patch: ComponentContentPatch::AppendText {
                text: " world".to_owned(),
            },
        }
    }

    fn reject(patch_id: &str, expected_revision: u64) -> ComponentContentPatchRejectRequest {
        ComponentContentPatchRejectRequest {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            component_id: "yichen.journal".to_owned(),
            instance_id: "instance-01".to_owned(),
            expected_revision,
            patch_id: patch_id.to_owned(),
            cause: "yichen.journal.content_patch_local_unsynchronized".to_owned(),
        }
    }

    fn patch_status(patch_id: &str) -> ComponentContentPatchStatusRequest {
        ComponentContentPatchStatusRequest {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            patch_id: patch_id.to_owned(),
        }
    }

    #[test]
    fn publish_is_revision_bound_and_person_scoped() {
        let service = service();
        let first = service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("first publish");
        assert_eq!(first.snapshot.expect("snapshot").revision, 1);
        assert_eq!(
            service.publish(&publish(0, Vec::new()), "person-01", "workspace-01"),
            Err("component.content_revision_conflict")
        );
        assert_eq!(
            service.get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                },
                "person-02",
                "workspace-01",
            ),
            Err("component.content_instance_unavailable")
        );
    }

    #[test]
    fn pending_patch_requires_an_exact_atomic_publish_ack() {
        let service = service();
        service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("initial publish");
        service
            .queue_patch(patch("patch-01", 1), "person-01", "workspace-01")
            .expect("queued patch");

        assert_eq!(
            service.publish(
                &publish(2, vec!["patch-01".to_owned()]),
                "person-01",
                "workspace-01",
            ),
            Err("component.content_revision_conflict")
        );
        assert_eq!(
            service.publish(&publish(1, Vec::new()), "person-01", "workspace-01"),
            Err("component.content_patch_ack_invalid")
        );
        assert_eq!(
            service.publish(
                &publish(1, vec!["patch-other".to_owned()]),
                "person-01",
                "workspace-01",
            ),
            Err("component.content_patch_ack_invalid")
        );
        let unchanged = service
            .get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("unchanged content");
        assert_eq!(unchanged.snapshot.expect("snapshot").revision, 1);
        assert_eq!(unchanged.pending_patches[0].patch_id, "patch-01");

        let applied = service
            .publish(
                &publish(1, vec!["patch-01".to_owned()]),
                "person-01",
                "workspace-01",
            )
            .expect("exact patch ack");
        assert_eq!(applied.snapshot.expect("snapshot").revision, 2);
        assert!(applied.pending_patches.is_empty());
        assert_eq!(
            service
                .patch_status(&patch_status("patch-01"), "person-01", "workspace-01")
                .expect("applied outcome"),
            ComponentContentPatchOutcome {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                patch_id: "patch-01".to_owned(),
                status: ComponentContentPatchOutcomeStatus::Applied,
                expected_revision: 1,
                resulting_revision: Some(2),
                cause: None,
            }
        );
    }

    #[test]
    fn patch_rejection_removes_only_the_exact_pending_id_without_revision_change() {
        let service = service();
        service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("initial publish");
        service
            .queue_patch(patch("patch-01", 1), "person-01", "workspace-01")
            .expect("queued patch");

        assert_eq!(
            service.reject_patch(&reject("patch-01", 2), "person-01", "workspace-01"),
            Err("component.content_revision_conflict")
        );
        assert_eq!(
            service.reject_patch(&reject("patch-other", 1), "person-01", "workspace-01",),
            Err("component.content_patch_reject_unknown")
        );
        let rejected = service
            .reject_patch(&reject("patch-01", 1), "person-01", "workspace-01")
            .expect("exact rejection");
        assert_eq!(rejected.snapshot.expect("snapshot").revision, 1);
        assert!(rejected.pending_patches.is_empty());
        let outcome = service
            .patch_status(&patch_status("patch-01"), "person-01", "workspace-01")
            .expect("rejected outcome");
        assert_eq!(outcome.status, ComponentContentPatchOutcomeStatus::Rejected);
        assert_eq!(outcome.expected_revision, 1);
        assert_eq!(outcome.resulting_revision, Some(1));
        assert_eq!(
            outcome.cause.as_deref(),
            Some("yichen.journal.content_patch_local_unsynchronized")
        );
    }

    #[test]
    fn corrupt_pending_patch_revision_cannot_be_acked_or_rejected() {
        let service = service();
        service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("initial publish");
        service
            .queue_patch(patch("patch-01", 1), "person-01", "workspace-01")
            .expect("queued patch");
        service
            .store
            .inner
            .lock()
            .expect("content store")
            .get_mut("instance-01")
            .expect("stored content")
            .pending_patches[0]
            .expected_revision = 2;

        assert_eq!(
            service.publish(
                &publish(1, vec!["patch-01".to_owned()]),
                "person-01",
                "workspace-01",
            ),
            Err("component.content_patch_revision_invalid")
        );
        assert_eq!(
            service.reject_patch(&reject("patch-01", 1), "person-01", "workspace-01"),
            Err("component.content_patch_revision_invalid")
        );
        let stored = service
            .store
            .inner
            .lock()
            .expect("content store")
            .get("instance-01")
            .cloned()
            .expect("stored content");
        assert_eq!(stored.snapshot.expect("snapshot").revision, 1);
        assert_eq!(stored.pending_patches.len(), 1);
    }

    #[test]
    fn patch_status_is_scoped_and_terminal_history_is_fifo_bounded() {
        let service = service();
        service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("initial publish");

        for index in 0..=COMPONENT_CONTENT_MAX_PATCH_OUTCOMES {
            let patch_id = format!("patch-{index:02}");
            service
                .queue_patch(patch(&patch_id, 1), "person-01", "workspace-01")
                .expect("queued patch");
            let queued = service
                .patch_status(&patch_status(&patch_id), "person-01", "workspace-01")
                .expect("queued outcome");
            assert_eq!(queued.status, ComponentContentPatchOutcomeStatus::Queued);
            assert_eq!(queued.resulting_revision, None);
            service
                .reject_patch(&reject(&patch_id, 1), "person-01", "workspace-01")
                .expect("rejected patch");
        }

        assert_eq!(
            service.patch_status(&patch_status("patch-00"), "person-01", "workspace-01",),
            Err("component.content_patch_status_unknown")
        );
        assert_eq!(
            service
                .patch_status(
                    &patch_status(&format!(
                        "patch-{:02}",
                        COMPONENT_CONTENT_MAX_PATCH_OUTCOMES
                    )),
                    "person-01",
                    "workspace-01",
                )
                .expect("newest retained outcome")
                .status,
            ComponentContentPatchOutcomeStatus::Rejected
        );
        assert_eq!(
            service.patch_status(&patch_status("patch-64"), "person-02", "workspace-01",),
            Err("component.content_instance_unavailable")
        );
        assert_eq!(
            service.patch_status(&patch_status("patch-64"), "person-01", "workspace-other",),
            Err("component.content_instance_unavailable")
        );

        service
            .clear_instance("instance-01")
            .expect("clear instance");
        assert_eq!(
            service.patch_status(&patch_status("patch-64"), "person-01", "workspace-01",),
            Err("component.content_patch_status_unknown")
        );

        service
            .publish(&publish(0, Vec::new()), "person-01", "workspace-01")
            .expect("republish after instance cleanup");
        service
            .queue_patch(patch("patch-logout", 1), "person-01", "workspace-01")
            .expect("queue logout outcome");
        service
            .reject_patch(&reject("patch-logout", 1), "person-01", "workspace-01")
            .expect("reject logout outcome");
        assert_eq!(service.clear_person("person-01"), Ok(1));
        assert_eq!(
            service.patch_status(&patch_status("patch-logout"), "person-01", "workspace-01",),
            Err("component.content_patch_status_unknown")
        );
    }
}
