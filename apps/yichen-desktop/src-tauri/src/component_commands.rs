use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use yichen_components::embedded_author_manifests;
use yichen_contracts::{
    COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION, COMPONENT_INSTANCE_COMMAND_MAX_PENDING,
    ComponentInstanceCommand, ComponentInstanceCommandAckRequest,
    ComponentInstanceCommandAckResult, ComponentInstanceCommandPullRequest,
    ComponentInstanceCommandPullResult, INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceAccessRequest,
    InstanceLifecycle, InstanceOwnerKind, InstanceRuntimeEntry, InstanceSafeFieldValue,
};
use yichen_instance_runtime::InstanceRuntime;
use yichen_instance_runtime::InstanceRuntimeErrorKind;

use crate::component_activation::{ComponentActivation, ComponentActivationSnapshot};
use crate::ipc::random_hex;

const COMPONENT_INSTANCE_COMMAND_MAX_TOTAL: usize = 4_096;

#[derive(Clone)]
pub struct ComponentInstanceCommandService {
    runtime: InstanceRuntime,
    store: ComponentInstanceCommandStore,
    activation: ComponentActivation,
    control_revision_components: Arc<BTreeSet<String>>,
    publisher: Arc<Mutex<Option<ComponentCommandPublisher>>>,
}

#[derive(Clone, Copy)]
struct CommandRevisionSnapshot {
    current: u64,
    stable_control_revision: bool,
}

#[derive(Clone, Default)]
struct ComponentInstanceCommandStore {
    inner: Arc<Mutex<CommandStoreState>>,
}

#[derive(Default)]
struct CommandStoreState {
    queues: BTreeMap<String, StoredCommandQueue>,
    pending_count: usize,
    destroyed_instances: BTreeSet<String>,
    cleared_people: BTreeSet<String>,
    #[cfg(test)]
    fail_next_clear: bool,
    #[cfg(test)]
    fail_next_allow: bool,
}

#[derive(Clone)]
struct StoredCommandQueue {
    person_id: String,
    workspace_id: String,
    component_id: String,
    commands: VecDeque<QueuedCommand>,
    delivered_command_ids: BTreeSet<String>,
}

#[derive(Clone)]
struct QueuedCommand {
    command: ComponentInstanceCommand,
    activation_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComponentCommandQueueObservation {
    pub pending_count: usize,
    pub delivered_count: usize,
}

#[derive(Clone)]
pub(crate) struct ComponentCommandRollback {
    queue: Option<StoredCommandQueue>,
    destroyed: bool,
}

impl ComponentInstanceCommandService {
    #[must_use]
    pub fn new(runtime: InstanceRuntime) -> Self {
        Self::with_activation(runtime, ComponentActivation::default())
    }

    pub(crate) fn with_activation(runtime: InstanceRuntime, activation: ComponentActivation) -> Self {
        let control_revision_components = embedded_author_manifests()
            .expect("embedded component author manifests must be build-validated")
            .into_iter()
            .filter(|manifest| {
                manifest
                    .instance_rules
                    .status_summary
                    .fields
                    .iter()
                    .any(|field| field == "control_revision")
            })
            .map(|manifest| manifest.component_id)
            .collect();
        Self {
            runtime,
            store: ComponentInstanceCommandStore::default(),
            activation,
            control_revision_components: Arc::new(control_revision_components),
            publisher: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn activation(&self) -> &ComponentActivation {
        &self.activation
    }

    pub fn install_publisher(
        &self,
        publisher: ComponentCommandPublisher,
    ) -> Result<(), &'static str> {
        let mut installed = self
            .publisher
            .lock()
            .map_err(|_| "component.command_publisher_unavailable")?;
        if installed.is_some() {
            return Err("component.command_publisher_already_installed");
        }
        *installed = Some(publisher);
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "command admission keeps owner, revision, actor, and workspace scope explicit"
    )]
    pub fn enqueue(
        &self,
        component_id: &str,
        tool_id: &str,
        instance_id: &str,
        expected_revision: u64,
        command: Value,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentInstanceCommand, &'static str> {
        let queued = ComponentInstanceCommand {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            command_id: format!("command-{}", random_hex(12)?),
            component_id: component_id.to_owned(),
            tool_id: tool_id.to_owned(),
            instance_id: instance_id.to_owned(),
            expected_revision,
            command,
        };
        queued
            .validate()
            .map_err(|_| "component.instance_command_invalid")?;
        let queued = self.activation.with_snapshot(person_id, |snapshot| {
            self.authorize_active(
                component_id, instance_id, Some(expected_revision), person_id, workspace_id,
            )?;
            let generation = snapshot.require_enabled(component_id)?;
            self.store.enqueue(queued, person_id, workspace_id, generation, snapshot)
        })?;
        // The queue is authoritative. The event only wakes a mounted renderer,
        // but every producer must go through this service so none can forget it.
        let publisher = self
            .publisher
            .lock()
            .ok()
            .and_then(|installed| installed.clone());
        if let Some(publisher) = publisher {
            let _ = publisher.emit(&queued);
        }
        Ok(queued)
    }

    /// Returns the current stable control revision for a component instance,
    /// or the runtime revision for components without a control revision.
    pub fn control_revision(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<u64, &'static str> {
        let entry = self.runtime_entry(instance_id, person_id, workspace_id)?;
        self.command_revision(&entry)
            .map(|snapshot| snapshot.current)
    }

    pub fn pull(
        &self,
        request: &ComponentInstanceCommandPullRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentInstanceCommandPullResult, &'static str> {
        request
            .validate()
            .map_err(|_| "component.instance_command_pull_invalid")?;
        self.activation.with_snapshot(person_id, |snapshot| {
            self.store.pull(
                &request.instance_id,
                person_id,
                workspace_id,
                usize::from(request.limit),
                || {
                    let entry = self.runtime_entry(&request.instance_id, person_id, workspace_id)?;
                    if entry.instance.owner_kind != InstanceOwnerKind::Component
                        || entry.instance.lifecycle != InstanceLifecycle::Active
                    {
                        return Err("component.instance_command_instance_unavailable");
                    }
                    let revision = self.command_revision(&entry)?;
                    let generation = snapshot.require_enabled(&entry.instance.owner_id)?;
                    Ok((entry.instance.owner_id, revision, generation))
                },
            )
        })
    }

    pub fn acknowledge(
        &self,
        request: &ComponentInstanceCommandAckRequest,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentInstanceCommandAckResult, &'static str> {
        request
            .validate()
            .map_err(|_| "component.instance_command_ack_invalid")?;
        self.store.acknowledge(
            &request.instance_id,
            &request.command_id,
            person_id,
            workspace_id,
            || {
                let entry = self.runtime_entry(&request.instance_id, person_id, workspace_id)?;
                if entry.instance.owner_kind != InstanceOwnerKind::Component
                    || entry.instance.lifecycle != InstanceLifecycle::Active
                {
                    return Err("component.instance_command_instance_unavailable");
                }
                let revision = self.command_revision(&entry)?;
                Ok((entry.instance.owner_id, revision))
            },
        )
    }

    pub fn allow_instance(&self, instance_id: &str, person_id: &str) -> Result<(), &'static str> {
        self.store.allow_instance(instance_id, person_id)
    }

    pub fn clear_instance(&self, instance_id: &str) -> Result<(), &'static str> {
        self.store.clear_instance(instance_id)
    }

    /// Only the isolated remote host calls this after removing runtime authority.
    pub(crate) fn purge_retired_instance(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        if !instance_id.starts_with("network-instance-") {
            return Err("component.instance_command_purge_invalid");
        }
        let request = InstanceAccessRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
        };
        match self.runtime.get(&request) {
            Err(error) if error.kind() == InstanceRuntimeErrorKind::InstanceUnknown => {}
            _ => return Err("component.instance_command_purge_runtime_present"),
        }
        let mut state = self
            .store
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        #[cfg(test)]
        if state.fail_next_clear {
            state.fail_next_clear = false;
            return Err("component.instance_command_clear_failed");
        }
        if state
            .queues
            .get(instance_id)
            .is_some_and(|queue| queue.person_id != person_id || queue.workspace_id != workspace_id)
        {
            return Err("component.instance_command_scope_mismatch");
        }
        if let Some(queue) = state.queues.remove(instance_id) {
            state.pending_count = state.pending_count.saturating_sub(queue.commands.len());
        }
        state.destroyed_instances.remove(instance_id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_clear_for_test(&self) {
        self.store
            .inner
            .lock()
            .expect("command clear failpoint")
            .fail_next_clear = true;
    }

    #[cfg(test)]
    pub(crate) fn fail_next_allow_for_test(&self) {
        self.store
            .inner
            .lock()
            .expect("command allow failpoint")
            .fail_next_allow = true;
    }

    pub(crate) fn snapshot_instance_for_rollback(
        &self,
        instance_id: &str,
    ) -> Result<ComponentCommandRollback, &'static str> {
        let state = self
            .store
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        Ok(ComponentCommandRollback {
            queue: state.queues.get(instance_id).cloned(),
            destroyed: state.destroyed_instances.contains(instance_id),
        })
    }

    pub(crate) fn restore_instance_for_rollback(
        &self,
        instance_id: &str,
        rollback: ComponentCommandRollback,
    ) -> Result<(), &'static str> {
        let mut state = self
            .store
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        match rollback.queue {
            Some(queue) => {
                state.queues.insert(instance_id.to_owned(), queue);
            }
            None => {
                state.queues.remove(instance_id);
            }
        }
        if rollback.destroyed {
            state.destroyed_instances.insert(instance_id.to_owned());
        } else {
            state.destroyed_instances.remove(instance_id);
        }
        state.pending_count = state
            .queues
            .values()
            .map(|queue| queue.commands.len())
            .sum();
        Ok(())
    }

    pub fn clear_person(&self, person_id: &str) -> Result<usize, &'static str> {
        self.store.clear_person(person_id)
    }

    pub(crate) fn observe_scoped_queues(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, ComponentCommandQueueObservation>, &'static str> {
        self.store.observe_scoped_queues(person_id, workspace_id)
    }

    fn authorize_active(
        &self,
        component_id: &str,
        instance_id: &str,
        expected_revision: Option<u64>,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        let entry = self.runtime_entry(instance_id, person_id, workspace_id)?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component
            || entry.instance.owner_id != component_id
        {
            return Err("component.instance_command_owner_invalid");
        }
        if entry.instance.lifecycle != InstanceLifecycle::Active {
            return Err("component.instance_command_instance_unavailable");
        }
        let current_revision = self.command_revision(&entry)?.current;
        if expected_revision.is_some_and(|revision| revision != current_revision) {
            return Err("component.instance_command_revision_conflict");
        }
        Ok(())
    }

    fn command_revision(
        &self,
        entry: &InstanceRuntimeEntry,
    ) -> Result<CommandRevisionSnapshot, &'static str> {
        if !self
            .control_revision_components
            .contains(&entry.instance.owner_id)
        {
            return Ok(CommandRevisionSnapshot {
                current: entry.instance.revision,
                stable_control_revision: false,
            });
        }
        let field_key = format!("{}.control_revision", entry.instance.owner_id);
        let revision = entry
            .status
            .as_ref()
            .and_then(|status| {
                status
                    .safe_fields
                    .iter()
                    .find(|field| field.key == field_key)
            })
            .and_then(|field| match &field.value {
                InstanceSafeFieldValue::Integer(value) => u64::try_from(*value).ok(),
                _ => None,
            })
            .filter(|revision| *revision > 0)
            .ok_or("component.instance_command_control_revision_unavailable")?;
        Ok(CommandRevisionSnapshot {
            current: revision,
            stable_control_revision: true,
        })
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
            .map_err(|_| "component.instance_command_instance_unavailable")
    }
}

impl ComponentInstanceCommandStore {
    #[cfg(test)]
    fn inject_for_test(
        &self,
        command: ComponentInstanceCommand,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentInstanceCommand, &'static str> {
        ComponentActivation::default().with_snapshot(person_id, |snapshot| {
            self.enqueue(command, person_id, workspace_id, 0, snapshot)
        })
    }

    fn observe_scoped_queues(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, ComponentCommandQueueObservation>, &'static str> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        Ok(state
            .queues
            .iter()
            .filter(|(_, queue)| queue.person_id == person_id && queue.workspace_id == workspace_id)
            .map(|(instance_id, queue)| {
                (
                    instance_id.clone(),
                    ComponentCommandQueueObservation {
                        pending_count: queue.commands.len(),
                        delivered_count: queue.delivered_command_ids.len(),
                    },
                )
            })
            .collect())
    }

    fn enqueue(
        &self,
        command: ComponentInstanceCommand,
        person_id: &str,
        workspace_id: &str,
        activation_generation: u64,
        activation: &ComponentActivationSnapshot,
    ) -> Result<ComponentInstanceCommand, &'static str> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        if state.destroyed_instances.contains(&command.instance_id)
            || state.cleared_people.contains(person_id)
        {
            return Err("component.instance_command_instance_unavailable");
        }
        state.discard_unstarted_revoked(person_id, activation);
        if state.pending_count >= COMPONENT_INSTANCE_COMMAND_MAX_TOTAL {
            return Err("component.instance_command_global_capacity_reached");
        }
        let queue = state
            .queues
            .entry(command.instance_id.clone())
            .or_insert_with(|| StoredCommandQueue {
                person_id: person_id.to_owned(),
                workspace_id: workspace_id.to_owned(),
                component_id: command.component_id.clone(),
                commands: VecDeque::new(),
                delivered_command_ids: BTreeSet::new(),
            });
        require_scope(queue, &command.component_id, person_id, workspace_id)?;
        if queue
            .commands
            .iter()
            .any(|pending| pending.command.command_id == command.command_id)
        {
            return Err("component.instance_command_duplicate");
        }
        if queue
            .commands
            .iter()
            .any(|pending| pending.activation_generation == activation_generation
                && pending.command.expected_revision == command.expected_revision)
        {
            return Err("component.instance_command_revision_busy");
        }
        if queue.commands.len() >= COMPONENT_INSTANCE_COMMAND_MAX_PENDING {
            return Err("component.instance_command_capacity_reached");
        }
        queue.commands.push_back(QueuedCommand { command: command.clone(), activation_generation });
        state.pending_count = state.pending_count.saturating_add(1);
        Ok(command)
    }

    fn pull<F>(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
        limit: usize,
        authorize: F,
    ) -> Result<ComponentInstanceCommandPullResult, &'static str>
    where
        F: FnOnce() -> Result<(String, CommandRevisionSnapshot, u64), &'static str>,
    {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        // Keep admission insertion and the runtime snapshot used for future
        // revision detection in one store critical section. Enqueue never
        // holds a runtime lock while waiting here, so this does not invert a
        // lock order and a concurrently admitted command cannot be mistaken
        // for corrupt future state.
        let (component_id, revision, generation) = authorize()?;
        let revoked = if let Some(queue) = state.queues.get_mut(instance_id) {
            require_scope(queue, &component_id, person_id, workspace_id)?;
            queue.discard_unstarted_revoked(Some(generation))
        } else {
            0
        };
        state.pending_count = state.pending_count.saturating_sub(revoked);
        let (discarded, queue_empty) = {
            let Some(queue) = state.queues.get_mut(instance_id) else {
                return Ok(ComponentInstanceCommandPullResult {
                    commands: Vec::new(),
                    remaining: 0,
                });
            };
            require_scope(queue, &component_id, person_id, workspace_id)?;
            let before = queue.commands.len();
            // Generic components retain admitted commands across status ticks.
            // A manifest-declared control revision instead names one source
            // generation, so commands from either side of that generation are
            // stale and must never cross a source replacement.
            let delivered = queue.delivered_command_ids.clone();
            queue.commands.retain(|queued| {
                let command = &queued.command;
                delivered.contains(&command.command_id)
                    || if revision.stable_control_revision {
                        command.expected_revision == revision.current
                    } else {
                        command.expected_revision <= revision.current
                    }
            });
            let retained_ids = queue
                .commands
                .iter()
                .map(|queued| queued.command.command_id.as_str())
                .collect::<BTreeSet<_>>();
            queue
                .delivered_command_ids
                .retain(|command_id| retained_ids.contains(command_id.as_str()));
            (
                before.saturating_sub(queue.commands.len()),
                queue.commands.is_empty(),
            )
        };
        if discarded > 0 {
            state.pending_count = state.pending_count.saturating_sub(discarded);
            if queue_empty {
                state.queues.remove(instance_id);
            }
            return Err(if revision.stable_control_revision {
                "component.instance_command_control_revision_mismatch_cleared"
            } else {
                "component.instance_command_future_revision_cleared"
            });
        }
        let queue = state
            .queues
            .get_mut(instance_id)
            .ok_or("component.instance_command_state_invalid")?;
        let commands = queue
            .commands
            .iter()
            .filter(|queued| queued.activation_generation == generation)
            .take(limit)
            .map(|queued| queued.command.clone())
            .collect::<Vec<_>>();
        queue
            .delivered_command_ids
            .extend(commands.iter().map(|command| command.command_id.clone()));
        let result = ComponentInstanceCommandPullResult {
            commands,
            remaining: u16::try_from(queue.commands.iter().filter(|queued| queued.activation_generation == generation).count())
                .map_err(|_| "component.instance_command_state_invalid")?,
        };
        result
            .validate()
            .map_err(|_| "component.instance_command_state_invalid")?;
        Ok(result)
    }

    fn acknowledge<F>(
        &self,
        instance_id: &str,
        command_id: &str,
        person_id: &str,
        workspace_id: &str,
        authorize: F,
    ) -> Result<ComponentInstanceCommandAckResult, &'static str>
    where
        F: FnOnce() -> Result<(String, CommandRevisionSnapshot), &'static str>,
    {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        let (component_id, revision) = authorize()?;
        let (discarded, queue_empty) = {
            let queue = state
                .queues
                .get_mut(instance_id)
                .ok_or("component.instance_command_ack_unknown")?;
            require_scope(queue, &component_id, person_id, workspace_id)?;
            let before = queue.commands.len();
            let delivered = queue.delivered_command_ids.clone();
            queue.commands.retain(|queued| {
                let command = &queued.command;
                delivered.contains(&command.command_id)
                    || if revision.stable_control_revision {
                        command.expected_revision == revision.current
                    } else {
                        command.expected_revision <= revision.current
                    }
            });
            let retained_ids = queue
                .commands
                .iter()
                .map(|queued| queued.command.command_id.as_str())
                .collect::<BTreeSet<_>>();
            queue
                .delivered_command_ids
                .retain(|pending_id| retained_ids.contains(pending_id.as_str()));
            (
                before.saturating_sub(queue.commands.len()),
                queue.commands.is_empty(),
            )
        };
        if discarded > 0 {
            state.pending_count = state.pending_count.saturating_sub(discarded);
            if queue_empty {
                state.queues.remove(instance_id);
            }
            return Err(if revision.stable_control_revision {
                "component.instance_command_control_revision_mismatch_cleared"
            } else {
                "component.instance_command_future_revision_cleared"
            });
        }
        let queue = state
            .queues
            .get_mut(instance_id)
            .ok_or("component.instance_command_ack_unknown")?;
        let position = queue
            .commands
            .iter()
            .position(|pending| pending.command.command_id == command_id)
            .ok_or("component.instance_command_ack_unknown")?;
        if !queue.delivered_command_ids.remove(command_id) {
            return Err("component.instance_command_ack_unknown");
        }
        queue
            .commands
            .remove(position)
            .ok_or("component.instance_command_ack_unknown")?;
        let remaining = u16::try_from(queue.commands.len())
            .map_err(|_| "component.instance_command_state_invalid")?;
        let queue_empty = queue.commands.is_empty();
        state.pending_count = state.pending_count.saturating_sub(1);
        if queue_empty {
            state.queues.remove(instance_id);
        }
        let result = ComponentInstanceCommandAckResult {
            acknowledged_command_id: command_id.to_owned(),
            remaining,
        };
        result
            .validate()
            .map_err(|_| "component.instance_command_state_invalid")?;
        Ok(result)
    }

    fn allow_instance(&self, instance_id: &str, person_id: &str) -> Result<(), &'static str> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        #[cfg(test)]
        if state.fail_next_allow {
            state.fail_next_allow = false;
            return Err("component.instance_command_registration_failed");
        }
        state.destroyed_instances.remove(instance_id);
        state.cleared_people.remove(person_id);
        Ok(())
    }

    fn clear_instance(&self, instance_id: &str) -> Result<(), &'static str> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        #[cfg(test)]
        if state.fail_next_clear {
            state.fail_next_clear = false;
            return Err("component.instance_command_clear_failed");
        }
        if let Some(queue) = state.queues.remove(instance_id) {
            state.pending_count = state.pending_count.saturating_sub(queue.commands.len());
        }
        state.destroyed_instances.insert(instance_id.to_owned());
        while state.destroyed_instances.len()
            > yichen_instance_runtime::INSTANCE_RUNTIME_MAX_INSTANCES
        {
            let Some(first) = state.destroyed_instances.iter().next().cloned() else {
                break;
            };
            state.destroyed_instances.remove(&first);
        }
        Ok(())
    }

    fn clear_person(&self, person_id: &str) -> Result<usize, &'static str> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "component.instance_command_state_unavailable")?;
        #[cfg(test)]
        if state.fail_next_clear {
            state.fail_next_clear = false;
            return Err("component.instance_command_clear_failed");
        }
        let before = state.queues.len();
        state.queues.retain(|_, queue| queue.person_id != person_id);
        state.pending_count = state
            .queues
            .values()
            .map(|queue| queue.commands.len())
            .sum();
        state.cleared_people.insert(person_id.to_owned());
        while state.cleared_people.len() > yichen_instance_runtime::INSTANCE_RUNTIME_MAX_INSTANCES {
            let Some(first) = state.cleared_people.iter().next().cloned() else {
                break;
            };
            state.cleared_people.remove(&first);
        }
        Ok(before.saturating_sub(state.queues.len()))
    }
}

impl CommandStoreState {
    fn discard_unstarted_revoked(&mut self, person_id: &str, snapshot: &ComponentActivationSnapshot) {
        self.queues.retain(|_, queue| {
            if queue.person_id == person_id {
                let decision = snapshot.decision(&queue.component_id);
                let live_generation = decision.enabled.then_some(decision.generation);
                let discarded = queue.discard_unstarted_revoked(live_generation);
                self.pending_count = self.pending_count.saturating_sub(discarded);
            }
            !queue.commands.is_empty()
        });
    }
}

impl StoredCommandQueue {
    fn discard_unstarted_revoked(&mut self, live_generation: Option<u64>) -> usize {
        let before = self.commands.len();
        self.commands.retain(|queued| {
            Some(queued.activation_generation) == live_generation
                || self.delivered_command_ids.contains(&queued.command.command_id)
        });
        before - self.commands.len()
    }
}

fn require_scope(
    queue: &StoredCommandQueue,
    component_id: &str,
    person_id: &str,
    workspace_id: &str,
) -> Result<(), &'static str> {
    if queue.component_id != component_id
        || queue.person_id != person_id
        || queue.workspace_id != workspace_id
    {
        Err("component.instance_command_scope_mismatch")
    } else {
        Ok(())
    }
}

#[derive(Clone)]
pub struct ComponentCommandPublisher {
    publish: Arc<PublishCommand>,
}

type PublishCommand = dyn Fn(&ComponentInstanceCommand) -> Result<(), &'static str> + Send + Sync;

impl ComponentCommandPublisher {
    pub fn new(
        publish: impl Fn(&ComponentInstanceCommand) -> Result<(), &'static str> + Send + Sync + 'static,
    ) -> Self {
        Self {
            publish: Arc::new(publish),
        }
    }

    pub fn emit(&self, command: &ComponentInstanceCommand) -> Result<(), &'static str> {
        (self.publish)(command)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use yichen_contracts::{
        InstanceCreateRequest, InstanceOwnerKind, InstanceRevisionRequest, InstanceStatusDraft,
        InstanceStatusPublishRequest,
    };

    use super::*;

    fn service() -> ComponentInstanceCommandService {
        let runtime = InstanceRuntime::default();
        runtime
            .create_or_reuse(&InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.sample".to_owned(),
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            })
            .expect("runtime instance");
        ComponentInstanceCommandService::new(runtime)
    }

    #[test]
    fn component_activation_drops_unstarted_commands_and_hides_old_delivery_but_preserves_ack() {
        let service = service();
        let enqueue = |revision| service.enqueue(
            "yichen.sample", "yichen.sample.content.command", "instance-01", revision,
            json!({"kind":"play"}), "person-01", "workspace-01",
        );
        let delivered = enqueue(1).unwrap();
        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            limit: 1,
        };
        assert_eq!(service.pull(&pull, "person-01", "workspace-01").unwrap().commands, vec![delivered.clone()]);
        publish_empty_status(&service, 1);
        let waiting = enqueue(2).unwrap();
        let activation = service.activation();
        activation.set("person-01", "yichen.sample", 0, false, || Ok(())).unwrap();
        assert_eq!(service.pull(&pull, "person-01", "workspace-01"), Err("component.disabled_by_user"));
        assert_eq!(enqueue(2), Err("component.disabled_by_user"));
        activation.set("person-01", "yichen.sample", 1, true, || Ok(())).unwrap();
        assert!(service.pull(&pull, "person-01", "workspace-01").unwrap().commands.is_empty());
        let fresh = enqueue(2).unwrap();
        assert_ne!(fresh.command_id, waiting.command_id);
        assert_eq!(service.pull(&pull, "person-01", "workspace-01").unwrap().commands, vec![fresh]);
        let ack = service.acknowledge(&ComponentInstanceCommandAckRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            command_id: delivered.command_id.clone(),
        }, "person-01", "workspace-01").expect("already delivered original can acknowledge");
        assert_eq!(ack.acknowledged_command_id, delivered.command_id);
    }

    #[test]
    fn remote_purge_requires_removed_runtime_and_preserves_local_tombstones() {
        let service = service();
        let remote = "network-instance-test";
        service
            .runtime
            .create_or_reuse(&InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.sample".to_owned(),
                instance_id: remote.to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            })
            .unwrap();
        service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                remote,
                1,
                json!({"kind":"play"}),
                "person-01",
                "workspace-01",
            )
            .unwrap();
        assert_eq!(
            service.purge_retired_instance(remote, "person-01", "workspace-01"),
            Err("component.instance_command_purge_runtime_present")
        );
        assert_eq!(
            service.purge_retired_instance(remote, "other-person", "workspace-01"),
            Err("component.instance_command_purge_runtime_present")
        );
        service
            .runtime
            .remove_instance(remote, "person-01", "workspace-01")
            .unwrap();
        assert_eq!(
            service.purge_retired_instance(remote, "other-person", "workspace-01"),
            Err("component.instance_command_scope_mismatch")
        );
        service.clear_instance("instance-01").unwrap();
        service
            .purge_retired_instance(remote, "person-01", "workspace-01")
            .unwrap();
        service
            .purge_retired_instance(remote, "person-01", "workspace-01")
            .unwrap();
        let state = service.store.inner.lock().unwrap();
        assert_eq!(state.pending_count, 0);
        assert!(!state.queues.contains_key(remote));
        assert!(!state.destroyed_instances.contains(remote));
        assert!(state.destroyed_instances.contains("instance-01"));
        drop(state);
        assert_eq!(
            service.purge_retired_instance("instance-01", "person-01", "workspace-01"),
            Err("component.instance_command_purge_invalid")
        );
    }

    fn publish_empty_status(service: &ComponentInstanceCommandService, expected_revision: u64) {
        service
            .runtime
            .publish_status(&InstanceStatusPublishRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision,
                status: InstanceStatusDraft {
                    title: None,
                    summary: None,
                    dirty: false,
                    current_object_ref: None,
                    selection_ref: None,
                    safe_fields: Vec::new(),
                    available_commands: Vec::new(),
                },
            })
            .expect("advance runtime revision");
    }

    const CONTROL_COMPONENT_ID: &str = "yichen.sample_media";
    const CONTROL_INSTANCE_ID: &str = "sample-media-instance-01";
    const CONTROL_TOOL_ID: &str = "yichen.sample_media.content.control";

    fn stable_control_service() -> ComponentInstanceCommandService {
        let runtime = InstanceRuntime::default();
        runtime
            .create_or_reuse(&InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: CONTROL_COMPONENT_ID.to_owned(),
                instance_id: CONTROL_INSTANCE_ID.to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            })
            .expect("sample media runtime instance");
        let mut service = ComponentInstanceCommandService::new(runtime);
        // Exercise the declared-control branch without embedding a retired author.
        Arc::make_mut(&mut service.control_revision_components)
            .insert(CONTROL_COMPONENT_ID.to_owned());
        service
    }

    fn publish_media_status(
        service: &ComponentInstanceCommandService,
        expected_runtime_revision: u64,
        control_revision: i64,
        position_ms: i64,
    ) {
        service
            .runtime
            .publish_status(&InstanceStatusPublishRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: CONTROL_INSTANCE_ID.to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: expected_runtime_revision,
                status: InstanceStatusDraft {
                    title: Some("Track".to_owned()),
                    summary: None,
                    dirty: false,
                    current_object_ref: None,
                    selection_ref: None,
                    safe_fields: vec![
                        yichen_contracts::InstanceSafeField {
                            key: format!("{CONTROL_COMPONENT_ID}.control_revision"),
                            value: InstanceSafeFieldValue::Integer(control_revision),
                        },
                        yichen_contracts::InstanceSafeField {
                            key: format!("{CONTROL_COMPONENT_ID}.position_ms"),
                            value: InstanceSafeFieldValue::Integer(position_ms),
                        },
                    ],
                    available_commands: vec![CONTROL_TOOL_ID.to_owned()],
                },
            })
            .expect("publish sample media status");
    }

    #[test]
    fn installed_publisher_wakes_every_successful_enqueue() {
        let service = service();
        let published = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&published);
        service
            .install_publisher(ComponentCommandPublisher::new(move |_| {
                observed.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }))
            .expect("install command publisher");

        service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command through the authoritative service");

        assert_eq!(published.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn agent_component_observation_queue_is_identity_scoped_and_never_returns_payloads() {
        let service = service();
        service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"private_path": "C:/private/media.mp3"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command");

        let pending = service
            .observe_scoped_queues("person-01", "workspace-01")
            .expect("scoped queue observation");
        assert_eq!(
            pending.get("instance-01"),
            Some(&ComponentCommandQueueObservation {
                pending_count: 1,
                delivered_count: 0,
            })
        );
        assert!(
            service
                .observe_scoped_queues("person-02", "workspace-01")
                .expect("cross-person observation")
                .is_empty()
        );

        service
            .pull(
                &ComponentInstanceCommandPullRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    limit: 1,
                },
                "person-01",
                "workspace-01",
            )
            .expect("deliver command");
        assert_eq!(
            service
                .observe_scoped_queues("person-01", "workspace-01")
                .expect("delivered queue observation")["instance-01"]
                .delivered_count,
            1
        );
    }

    #[test]
    fn queue_is_owner_revision_and_identity_scoped_until_exact_ack() {
        let service = service();
        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                2,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_revision_conflict")
        );
        assert_eq!(
            service.enqueue(
                "yichen.other",
                "yichen.other.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_owner_invalid")
        );
        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-02",
                "workspace-01",
            ),
            Err("component.instance_command_instance_unavailable")
        );

        let queued = service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command");
        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_revision_busy")
        );
        let request = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            limit: 8,
        };
        assert_eq!(
            service
                .pull(&request, "person-02", "workspace-01")
                .expect_err("cross-person pull"),
            "component.instance_command_instance_unavailable"
        );
        assert_eq!(
            service
                .pull(&request, "person-01", "workspace-02")
                .expect_err("cross-workspace pull"),
            "component.instance_command_instance_unavailable"
        );
        let first_pull = service
            .pull(&request, "person-01", "workspace-01")
            .expect("first pull");
        let second_pull = service
            .pull(&request, "person-01", "workspace-01")
            .expect("redelivery pull");
        assert_eq!(first_pull, second_pull);
        assert_eq!(first_pull.commands, vec![queued.clone()]);
        assert_eq!(
            service.acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: "command-unknown".to_owned(),
                },
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_ack_unknown")
        );
        let ack = service
            .acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: queued.command_id.clone(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("ack command");
        assert_eq!(ack.acknowledged_command_id, queued.command_id);
        assert_eq!(ack.remaining, 0);
    }

    #[test]
    fn queue_capacity_and_lifecycle_cleanup_fail_closed() {
        let service = service();
        for index in 0..COMPONENT_INSTANCE_COMMAND_MAX_PENDING {
            service
                .store
                .inject_for_test(
                    ComponentInstanceCommand {
                        contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                        command_id: format!("command-{index:02}"),
                        component_id: "yichen.sample".to_owned(),
                        tool_id: "yichen.sample.content.command".to_owned(),
                        instance_id: "instance-01".to_owned(),
                        expected_revision: u64::try_from(index).expect("revision") + 1,
                        command: json!({"kind": "seek", "position": index}),
                    },
                    "person-01",
                    "workspace-01",
                )
                .expect("within capacity");
        }
        assert_eq!(
            service.store.inject_for_test(
                ComponentInstanceCommand {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    command_id: "command-00".to_owned(),
                    component_id: "yichen.sample".to_owned(),
                    tool_id: "yichen.sample.content.command".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 99,
                    command: json!({"kind": "seek", "position": 99}),
                },
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_duplicate")
        );
        assert_eq!(
            service.store.inject_for_test(
                ComponentInstanceCommand {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    command_id: "command-over-capacity".to_owned(),
                    component_id: "yichen.sample".to_owned(),
                    tool_id: "yichen.sample.content.command".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 99,
                    command: json!({"kind": "seek", "position": 99}),
                },
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_capacity_reached")
        );
        service
            .clear_instance("instance-01")
            .expect("clear instance");
        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_instance_unavailable")
        );
    }

    #[test]
    fn admitted_commands_survive_status_ticks_and_preserve_admission_order() {
        let service = service();
        let first = service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command");

        publish_empty_status(&service, 1);
        let second = service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                2,
                json!({"kind": "pause"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command admitted at the next revision");
        publish_empty_status(&service, 2);
        publish_empty_status(&service, 3);

        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                2,
                json!({"kind": "seek", "position": 12}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_revision_conflict")
        );

        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            limit: 8,
        };
        let delivered = service
            .pull(&pull, "person-01", "workspace-01")
            .expect("older admitted commands remain deliverable");
        assert_eq!(delivered.commands, vec![first.clone(), second.clone()]);
        assert_eq!(delivered.remaining, 2);

        let first_ack = service
            .acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: first.command_id,
                },
                "person-01",
                "workspace-01",
            )
            .expect("ack after status ticks");
        assert_eq!(first_ack.remaining, 1);
        service
            .acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: second.command_id,
                },
                "person-01",
                "workspace-01",
            )
            .expect("terminal ack preserves order");
    }

    #[test]
    fn music_control_revision_survives_telemetry_and_invalidates_on_source_or_destroy() {
        let service = stable_control_service();
        publish_media_status(&service, 1, 1, 0);
        let read_revision = service
            .control_revision(CONTROL_INSTANCE_ID, "person-01", "workspace-01")
            .expect("stable control revision");
        assert_eq!(read_revision, 1);

        publish_media_status(&service, 2, 1, 1_000);
        publish_media_status(&service, 3, 1, 2_000);
        let queued_for_first_source = service
            .enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                read_revision,
                json!({"kind": "pause"}),
                "person-01",
                "workspace-01",
            )
            .expect("telemetry ticks do not invalidate a read control revision");

        publish_media_status(&service, 4, 2, 0);
        assert_eq!(
            service.enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                read_revision,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_revision_conflict")
        );
        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: CONTROL_INSTANCE_ID.to_owned(),
            limit: 8,
        };
        assert_eq!(
            service.pull(&pull, "person-01", "workspace-01"),
            Err("component.instance_command_control_revision_mismatch_cleared")
        );
        assert!(
            service
                .pull(&pull, "person-01", "workspace-01")
                .expect("old source command was removed")
                .commands
                .is_empty()
        );
        assert!(!queued_for_first_source.command_id.is_empty());

        service
            .enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                2,
                json!({"kind": "pause"}),
                "person-01",
                "workspace-01",
            )
            .expect("current source command");
        service
            .runtime
            .mark_pending_destroy(&InstanceRevisionRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: CONTROL_INSTANCE_ID.to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 5,
            })
            .expect("pending destroy");
        service
            .clear_instance(CONTROL_INSTANCE_ID)
            .expect("destroy clears broker queue");
        service
            .runtime
            .commit_destroy(&InstanceRevisionRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: CONTROL_INSTANCE_ID.to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 6,
            })
            .expect("destroy instance");
        assert_eq!(
            service.enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                2,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_instance_unavailable")
        );
    }

    #[test]
    fn delivered_source_command_can_ack_its_own_control_revision_advance() {
        let service = stable_control_service();
        publish_media_status(&service, 1, 1, 0);
        let source_command = service
            .enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                1,
                json!({"kind": "open_source", "source": "resource://track-02"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue source command");
        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: CONTROL_INSTANCE_ID.to_owned(),
            limit: 8,
        };
        assert_eq!(
            service
                .pull(&pull, "person-01", "workspace-01")
                .expect("deliver source command")
                .commands,
            vec![source_command.clone()]
        );

        // Applying the source command legitimately advances the stable control
        // revision before the component publishes status and acknowledges it.
        publish_media_status(&service, 2, 2, 0);
        let ack = service
            .acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: CONTROL_INSTANCE_ID.to_owned(),
                    command_id: source_command.command_id.clone(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("the delivered command owns its admission lease");
        assert_eq!(ack.acknowledged_command_id, source_command.command_id);
        assert_eq!(ack.remaining, 0);

        let follow_up = service
            .enqueue(
                CONTROL_COMPONENT_ID,
                CONTROL_TOOL_ID,
                CONTROL_INSTANCE_ID,
                2,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command for new source generation");
        assert_eq!(
            service
                .pull(&pull, "person-01", "workspace-01")
                .expect("new generation remains usable")
                .commands,
            vec![follow_up]
        );
    }

    #[test]
    fn lifecycle_must_be_active_but_suspension_does_not_corrupt_the_queue() {
        let service = service();
        let queued = service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command");
        service
            .runtime
            .suspend(&InstanceRevisionRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 1,
            })
            .expect("suspend instance");
        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            limit: 8,
        };
        assert_eq!(
            service.pull(&pull, "person-01", "workspace-01"),
            Err("component.instance_command_instance_unavailable")
        );
        assert_eq!(
            service.acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: queued.command_id.clone(),
                },
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_instance_unavailable")
        );
        service
            .runtime
            .resume(&InstanceRevisionRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 2,
            })
            .expect("resume instance");
        assert_eq!(
            service
                .pull(&pull, "person-01", "workspace-01")
                .expect("admitted command survives a temporary suspension")
                .commands,
            vec![queued]
        );
    }

    #[test]
    fn future_revision_in_store_is_cleared_and_never_delivered_or_acked() {
        let service = service();
        let future = ComponentInstanceCommand {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            command_id: "command-future".to_owned(),
            component_id: "yichen.sample".to_owned(),
            tool_id: "yichen.sample.content.command".to_owned(),
            instance_id: "instance-01".to_owned(),
            expected_revision: 2,
            command: json!({"kind": "play"}),
        };
        service
            .store
            .inject_for_test(future.clone(), "person-01", "workspace-01")
            .expect("inject impossible future revision");
        let pull = ComponentInstanceCommandPullRequest {
            contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
            instance_id: "instance-01".to_owned(),
            limit: 8,
        };
        assert_eq!(
            service.pull(&pull, "person-01", "workspace-01"),
            Err("component.instance_command_future_revision_cleared")
        );
        assert!(
            service
                .pull(&pull, "person-01", "workspace-01")
                .expect("future command was quarantined")
                .commands
                .is_empty()
        );

        service
            .store
            .inject_for_test(future.clone(), "person-01", "workspace-01")
            .expect("inject future revision before ack");
        assert_eq!(
            service.acknowledge(
                &ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                    command_id: future.command_id,
                },
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_future_revision_cleared")
        );
    }

    #[test]
    fn clear_person_removes_pending_commands_and_blocks_stale_producers() {
        let service = service();
        service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "play"}),
                "person-01",
                "workspace-01",
            )
            .expect("queue command");
        assert_eq!(service.clear_person("person-01"), Ok(1));
        assert_eq!(
            service.enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "pause"}),
                "person-01",
                "workspace-01",
            ),
            Err("component.instance_command_instance_unavailable")
        );
        service
            .allow_instance("instance-01", "person-01")
            .expect("new authenticated instance scope");
        service
            .enqueue(
                "yichen.sample",
                "yichen.sample.content.command",
                "instance-01",
                1,
                json!({"kind": "pause"}),
                "person-01",
                "workspace-01",
            )
            .expect("re-enabled producer");
    }
}
