use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use semver::Version;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yichen_contracts::{
    COMPONENT_INSTANCE_CONTRACT_VERSION, COMPONENT_INSTANCE_LABEL_MAX_CHARS,
    ComponentDependencyAvailability, ComponentDependencyIssue, ComponentDependencyIssueKind,
    ComponentDependencyKind, ComponentDependencyRequirement, ComponentDependencyResolution,
    ComponentInstanceCreateRequest, ComponentInstanceCreateResult, ComponentInstanceCreateStatus,
    ComponentInstancePolicy, ComponentInstanceRecord, ComponentInstanceScope,
    ComponentInstanceState, ComponentManifest, ComponentTrustLevel, ComponentViewDefinition,
};

use crate::{ComponentRegistry, ComponentRegistryErrorKind, dependency_accepts_version};

pub const COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE: usize = 128;
pub const COMPONENT_NETWORK_INSTANCE_LIMIT: usize = 128;
pub const COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION: usize = 32;
pub const COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE: usize = 32;
pub const COMPONENT_NETWORK_INSTANCE_LIMIT_PER_MEMBER: usize = 32;
pub const COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentInstancePersistenceRecord {
    pub record: ComponentInstanceRecord,
    pub desired_state: ComponentInstanceState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentInstanceRestoreRejectionReason {
    InvalidRecord,
    ContextMismatch,
    DuplicateInstance,
    ComponentUnavailable,
    ComponentVersionMismatch,
    DependencyUnavailable,
    RevisionExhausted,
    InstanceLimitReached,
    TerminalLifecycle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentInstanceRestoreRejection {
    pub instance_id: Option<String>,
    pub component_id: Option<String>,
    pub reason: ComponentInstanceRestoreRejectionReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComponentInstanceRestoreReport {
    pub restored: Vec<ComponentInstanceRecord>,
    pub rejected: Vec<ComponentInstanceRestoreRejection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedComponentInstanceContext {
    pub person_id: String,
    pub workspace_id: String,
    pub desktop_session_id: String,
    pub created_at_unix_ms: u64,
}

/// Populated by the host from an authenticated remote session, not client identity claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkComponentInstanceOwner {
    pub workspace_id: String,
    pub person_id: String,
    pub device_id: String,
    /// Trusted server account scope; personal-device calls have no member ID.
    pub member_id: Option<String>,
    pub client_session_id: String,
    pub component_id: String,
}

impl NetworkComponentInstanceOwner {
    pub fn validate(&self) -> Result<(), ComponentInstanceManagerError> {
        validate_network_owner(self)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ComponentDependencyInventory {
    entries: BTreeMap<(ComponentDependencyKind, String), ComponentDependencyAvailability>,
}

impl ComponentDependencyInventory {
    pub fn try_new(
        entries: Vec<ComponentDependencyAvailability>,
    ) -> Result<Self, ComponentInstanceManagerError> {
        let mut inventory = BTreeMap::new();
        for entry in entries {
            entry.validate().map_err(|_| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InvalidDependencyInventory,
                )
            })?;
            Version::parse(&entry.version).map_err(|_| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InvalidDependencyInventory,
                )
            })?;
            let key = (entry.kind, entry.dependency_id.clone());
            if inventory.insert(key, entry).is_some() {
                return Err(ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InvalidDependencyInventory,
                ));
            }
        }
        Ok(Self { entries: inventory })
    }

    pub fn resolve(
        &self,
        manifest: &ComponentManifest,
    ) -> Result<ComponentDependencyResolution, ComponentInstanceManagerError> {
        let mut issues = Vec::new();
        for dependency in &manifest.dependencies {
            let key = (dependency.kind, dependency.dependency_id.clone());
            let Some(available) = self.entries.get(&key) else {
                issues.push(ComponentDependencyIssue {
                    kind: dependency.kind,
                    dependency_id: dependency.dependency_id.clone(),
                    requirement: dependency.requirement,
                    issue: ComponentDependencyIssueKind::Missing,
                    requested_version: dependency.version_requirement.clone(),
                    available_version: None,
                    missing_feature_slices: Vec::new(),
                });
                continue;
            };
            if !available.enabled {
                issues.push(issue_with_available(
                    dependency,
                    available,
                    ComponentDependencyIssueKind::Disabled,
                    Vec::new(),
                ));
                continue;
            }
            if !dependency_accepts_version(dependency, &available.version).map_err(|_| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InvalidDependencyInventory,
                )
            })? {
                issues.push(issue_with_available(
                    dependency,
                    available,
                    ComponentDependencyIssueKind::VersionMismatch,
                    Vec::new(),
                ));
                continue;
            }
            let available_slices = available
                .feature_slices
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>();
            let missing_slices = dependency
                .feature_slices
                .iter()
                .filter(|slice| !available_slices.contains(slice.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if !missing_slices.is_empty() {
                issues.push(issue_with_available(
                    dependency,
                    available,
                    ComponentDependencyIssueKind::MissingFeature,
                    missing_slices,
                ));
                continue;
            }
            let missing_optional_slices = dependency
                .optional_feature_slices
                .iter()
                .filter(|slice| !available_slices.contains(slice.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if !missing_optional_slices.is_empty() {
                let mut issue = issue_with_available(
                    dependency,
                    available,
                    ComponentDependencyIssueKind::MissingFeature,
                    missing_optional_slices,
                );
                issue.requirement = ComponentDependencyRequirement::Optional;
                issues.push(issue);
            }
        }
        issues.sort_by(|left, right| {
            (left.kind, left.dependency_id.as_str())
                .cmp(&(right.kind, right.dependency_id.as_str()))
        });
        let ready = !issues
            .iter()
            .any(|issue| issue.requirement == ComponentDependencyRequirement::Required);
        let resolution = ComponentDependencyResolution { ready, issues };
        resolution.validate().map_err(|_| {
            ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidDependencyInventory,
            )
        })?;
        Ok(resolution)
    }
}

#[derive(Debug, Clone)]
struct ManagedInstance {
    record: ComponentInstanceRecord,
    manifest: ComponentManifest,
    desired_state: ComponentInstanceState,
    persistence: ManagedInstancePersistence,
    reservation_owner: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManagedInstancePersistence {
    Persistent,
    Transient,
}

#[derive(Debug, Clone)]
pub struct ComponentInstancePersonSnapshot {
    instances: Vec<ManagedInstance>,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedComponentView {
    pub record: ComponentInstanceRecord,
    pub title: String,
    pub trust_level: ComponentTrustLevel,
    pub view: ComponentViewDefinition,
}

#[derive(Default)]
struct InstanceStore {
    instances: BTreeMap<String, ManagedInstance>,
    network_instances: BTreeMap<String, ManagedNetworkInstance>,
}

struct ManagedNetworkInstance {
    managed: ManagedInstance,
    owner: NetworkComponentInstanceOwner,
    last_use_unix_ms: u64,
    active_operations: u32,
    release_pending: bool,
}

/// Keeps an exact-owner network instance alive without holding the manager lock.
#[must_use]
pub struct NetworkComponentInstanceOperation {
    store: Arc<Mutex<InstanceStore>>,
    record: ComponentInstanceRecord,
    owner: NetworkComponentInstanceOwner,
    started_at_unix_ms: u64,
    finished: bool,
}

impl NetworkComponentInstanceOperation {
    pub fn record(&self) -> &ComponentInstanceRecord {
        &self.record
    }

    pub fn finish(mut self, now_ms: u64) -> Result<(), ComponentInstanceManagerError> {
        validate_network_time(now_ms)?;
        self.complete(now_ms)
    }

    fn complete(&mut self, now_ms: u64) -> Result<(), ComponentInstanceManagerError> {
        if self.finished {
            return Ok(());
        }
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store
            .network_instances
            .get_mut(&self.record.instance_id)
            .filter(|managed| managed.owner == self.owner)
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })?;
        managed.active_operations = managed.active_operations.saturating_sub(1);
        managed.last_use_unix_ms = managed.last_use_unix_ms.max(now_ms);
        self.finished = true;
        Ok(())
    }
}

impl fmt::Debug for NetworkComponentInstanceOperation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NetworkComponentInstanceOperation")
            .field("record", &self.record)
            .field("owner", &self.owner)
            .field("finished", &self.finished)
            .finish()
    }
}

impl Drop for NetworkComponentInstanceOperation {
    fn drop(&mut self) {
        let _ = self.complete(self.started_at_unix_ms);
        // Removal stays explicit so the host can dispose companion runtime/content state.
    }
}

#[derive(Clone, Default)]
pub struct ComponentInstanceManager {
    store: Arc<Mutex<InstanceStore>>,
}

impl ComponentInstanceManager {
    /// Network instances have their own cardinality and never enter local snapshots or persistence.
    pub fn create_network_transient(
        &self,
        registry: &ComponentRegistry,
        request: &ComponentInstanceCreateRequest,
        context: &TrustedComponentInstanceContext,
        dependencies: &ComponentDependencyInventory,
        owner: &NetworkComponentInstanceOwner,
        now_ms: u64,
    ) -> Result<ComponentInstanceCreateResult, ComponentInstanceManagerError> {
        request.validate().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InvalidRequest)
        })?;
        validate_context(context)?;
        validate_network_owner(owner)?;
        validate_network_time(now_ms)?;
        if owner.component_id != request.component_id
            || owner.person_id != context.person_id
            || owner.workspace_id != context.workspace_id
            || owner.client_session_id != context.desktop_session_id
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let registered = registry
            .resolve(&request.catalog, &request.component_id)
            .map_err(|_| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::ComponentUnavailable,
                )
            })?;
        if !registered.enabled {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::ComponentDisabled,
            ));
        }
        if registered.manifest.service_mode
            != yichen_contracts::ComponentServiceMode::WorkspaceService
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidRequest,
            ));
        }
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        if let Some(managed) = store
            .network_instances
            .values_mut()
            .find(|managed| managed.owner == *owner)
        {
            if managed.release_pending {
                return Err(ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InvalidTransition,
                ));
            }
            if managed.managed.record.component_version != registered.manifest.component_version {
                return Err(ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::ComponentUnavailable,
                ));
            }
            let resolution = dependencies.resolve(&managed.managed.manifest)?;
            apply_dependency_state(&mut managed.managed, &resolution)?;
            if resolution.ready {
                managed.last_use_unix_ms = managed.last_use_unix_ms.max(now_ms);
            }
            let result = ComponentInstanceCreateResult {
                status: if resolution.ready {
                    ComponentInstanceCreateStatus::Existing
                } else {
                    ComponentInstanceCreateStatus::BlockedDependency
                },
                instance: Some(managed.managed.record.clone()),
                dependencies: resolution,
            };
            validate_result(&result)?;
            return Ok(result);
        }
        if store.network_instances.len() >= COMPONENT_NETWORK_INSTANCE_LIMIT
            || store
                .network_instances
                .values()
                .filter(|managed| same_network_client_session(&managed.owner, owner))
                .count()
                >= COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION
            || store
                .network_instances
                .values()
                .filter(|managed| same_network_device(&managed.owner, owner))
                .count()
                >= COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE
            || owner.member_id.is_some()
                && store
                    .network_instances
                    .values()
                    .filter(|managed| same_network_member(&managed.owner, owner))
                    .count()
                    >= COMPONENT_NETWORK_INSTANCE_LIMIT_PER_MEMBER
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceLimitReached,
            ));
        }
        let resolution = dependencies.resolve(&registered.manifest)?;
        if !resolution.ready {
            let result = ComponentInstanceCreateResult {
                status: ComponentInstanceCreateStatus::BlockedDependency,
                instance: None,
                dependencies: resolution,
            };
            validate_result(&result)?;
            return Ok(result);
        }
        let instance_id = format!("network-instance-{}", Uuid::new_v4().simple());
        if store.instances.contains_key(&instance_id)
            || store.network_instances.contains_key(&instance_id)
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceIdCollision,
            ));
        }
        let record = ComponentInstanceRecord {
            contract_version: COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: instance_id.clone(),
            component_id: registered.manifest.component_id.clone(),
            component_version: registered.manifest.component_version.clone(),
            person_id: context.person_id.clone(),
            workspace_id: context.workspace_id.clone(),
            desktop_session_id: context.desktop_session_id.clone(),
            instance_label: None,
            state: ComponentInstanceState::Active,
            revision: 1,
            created_at_unix_ms: context.created_at_unix_ms,
        };
        record.validate().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InvalidContext)
        })?;
        store.network_instances.insert(
            instance_id,
            ManagedNetworkInstance {
                managed: ManagedInstance {
                    record: record.clone(),
                    manifest: registered.manifest,
                    desired_state: ComponentInstanceState::Active,
                    persistence: ManagedInstancePersistence::Transient,
                    reservation_owner: None,
                },
                owner: owner.clone(),
                last_use_unix_ms: now_ms,
                active_operations: 0,
                release_pending: false,
            },
        );
        let result = ComponentInstanceCreateResult {
            status: ComponentInstanceCreateStatus::Created,
            instance: Some(record),
            dependencies: resolution,
        };
        validate_result(&result)?;
        Ok(result)
    }

    pub fn get_network_instance(
        &self,
        instance_id: &str,
        owner: &NetworkComponentInstanceOwner,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        validate_network_owner(owner)?;
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .network_instances
            .get(instance_id)
            .filter(|managed| managed.owner == *owner)
            .map(|managed| managed.managed.record.clone())
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })
    }

    pub(super) fn resolve_network_active_view(
        &self,
        instance_id: &str,
        owner: &NetworkComponentInstanceOwner,
        expected_revision: u64,
        view_id: &str,
    ) -> Result<ResolvedComponentView, ComponentInstanceManagerError> {
        validate_network_owner(owner)?;
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store
            .network_instances
            .get(instance_id)
            .filter(|managed| managed.owner == *owner)
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })?;
        if managed.release_pending {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceNotActive,
            ));
        }
        resolve_managed_active_view(&managed.managed, expected_revision, view_id)
    }

    pub fn begin_network_operation(
        &self,
        instance_id: &str,
        owner: &NetworkComponentInstanceOwner,
        now_ms: u64,
    ) -> Result<NetworkComponentInstanceOperation, ComponentInstanceManagerError> {
        validate_network_owner(owner)?;
        validate_network_time(now_ms)?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store
            .network_instances
            .get_mut(instance_id)
            .filter(|managed| managed.owner == *owner)
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })?;
        if managed.release_pending || managed.managed.record.state != ComponentInstanceState::Active
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceNotActive,
            ));
        }
        managed.active_operations = managed.active_operations.checked_add(1).ok_or_else(|| {
            ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceLimitReached,
            )
        })?;
        managed.last_use_unix_ms = managed.last_use_unix_ms.max(now_ms);
        Ok(NetworkComponentInstanceOperation {
            store: Arc::clone(&self.store),
            record: managed.managed.record.clone(),
            owner: owner.clone(),
            started_at_unix_ms: now_ms,
            finished: false,
        })
    }

    /// Active releases are deferred; collect their destroyed records with the next idle cleanup.
    pub fn release_network_instance(
        &self,
        instance_id: &str,
        owner: &NetworkComponentInstanceOwner,
    ) -> Result<Option<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        validate_network_owner(owner)?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let Some(managed) = store
            .network_instances
            .get_mut(instance_id)
            .filter(|managed| managed.owner == *owner)
        else {
            return Ok(None);
        };
        managed.release_pending = true;
        if managed.active_operations > 0 {
            return Ok(None);
        }
        Ok(store
            .network_instances
            .remove(instance_id)
            .map(destroyed_network_record))
    }

    /// Releases this exact authenticated client session across all its components.
    pub fn release_network_session(
        &self,
        owner: &NetworkComponentInstanceOwner,
    ) -> Result<Vec<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        validate_network_owner(owner)?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let mut ids = Vec::new();
        for (id, managed) in &mut store.network_instances {
            if same_network_client_session(&managed.owner, owner) {
                managed.release_pending = true;
                if managed.active_operations == 0 {
                    ids.push(id.clone());
                }
            }
        }
        Ok(ids
            .into_iter()
            .filter_map(|id| store.network_instances.remove(&id))
            .map(destroyed_network_record)
            .collect())
    }

    pub fn cleanup_idle_network_instances(
        &self,
        now_ms: u64,
    ) -> Result<Vec<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        validate_network_time(now_ms)?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let ids = store
            .network_instances
            .iter()
            .filter(|(_, managed)| {
                managed.active_operations == 0
                    && (managed.release_pending
                        || now_ms.saturating_sub(managed.last_use_unix_ms)
                            >= COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        Ok(ids
            .into_iter()
            .filter_map(|id| store.network_instances.remove(&id))
            .map(destroyed_network_record)
            .collect())
    }

    pub fn create(
        &self,
        registry: &ComponentRegistry,
        request: &ComponentInstanceCreateRequest,
        context: &TrustedComponentInstanceContext,
        dependencies: &ComponentDependencyInventory,
    ) -> Result<ComponentInstanceCreateResult, ComponentInstanceManagerError> {
        self.create_with_reservation(registry, request, context, dependencies, None)
    }

    /// Creates an ordinary runtime instance that participates in cardinality but
    /// is omitted from every persistence projection until explicitly promoted.
    pub fn create_transient(
        &self,
        registry: &ComponentRegistry,
        request: &ComponentInstanceCreateRequest,
        context: &TrustedComponentInstanceContext,
        dependencies: &ComponentDependencyInventory,
        reservation_owner: &str,
    ) -> Result<ComponentInstanceCreateResult, ComponentInstanceManagerError> {
        if reservation_owner.trim().is_empty() {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidRequest,
            ));
        }
        self.create_with_reservation(
            registry,
            request,
            context,
            dependencies,
            Some(reservation_owner),
        )
    }

    fn create_with_reservation(
        &self,
        registry: &ComponentRegistry,
        request: &ComponentInstanceCreateRequest,
        context: &TrustedComponentInstanceContext,
        dependencies: &ComponentDependencyInventory,
        reservation_owner: Option<&str>,
    ) -> Result<ComponentInstanceCreateResult, ComponentInstanceManagerError> {
        request.validate().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InvalidRequest)
        })?;
        validate_context(context)?;
        let registered = registry
            .resolve(&request.catalog, &request.component_id)
            .map_err(|_| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::ComponentUnavailable,
                )
            })?;
        if !registered.enabled {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::ComponentDisabled,
            ));
        }

        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let matching_ids = matching_instance_ids(
            &store,
            &request.component_id,
            registered.manifest.instance_scope,
            context,
        );
        if matches!(
            registered.manifest.instance_policy,
            ComponentInstancePolicy::Singleton
        ) && let Some(instance_id) = matching_ids.iter().find(|instance_id| {
            store
                .instances
                .get(*instance_id)
                .is_some_and(|managed| managed.reservation_owner.is_none())
        }) {
            let managed = store.instances.get_mut(instance_id).ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })?;
            if managed.record.state == ComponentInstanceState::PendingDestroy {
                return Err(ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceLimitReached,
                ));
            }
            let resolution = dependencies.resolve(&managed.manifest)?;
            apply_dependency_state(managed, &resolution)?;
            let result = ComponentInstanceCreateResult {
                status: if resolution.ready {
                    ComponentInstanceCreateStatus::Existing
                } else {
                    ComponentInstanceCreateStatus::BlockedDependency
                },
                instance: Some(managed.record.clone()),
                dependencies: resolution,
            };
            validate_result(&result)?;
            return Ok(result);
        }

        let limit = match registered.manifest.instance_policy {
            ComponentInstancePolicy::Singleton => 1,
            ComponentInstancePolicy::Multi => COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE,
            ComponentInstancePolicy::Limited { max_instances } => usize::from(max_instances),
        };
        if matching_ids.len() >= limit {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceLimitReached,
            ));
        }
        let resolution = dependencies.resolve(&registered.manifest)?;
        if !resolution.ready {
            let result = ComponentInstanceCreateResult {
                status: ComponentInstanceCreateStatus::BlockedDependency,
                instance: None,
                dependencies: resolution,
            };
            validate_result(&result)?;
            return Ok(result);
        }

        let instance_id = format!("instance-{}", Uuid::new_v4().simple());
        if store.instances.contains_key(&instance_id) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceIdCollision,
            ));
        }
        let record = ComponentInstanceRecord {
            contract_version: COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: instance_id.clone(),
            component_id: registered.manifest.component_id.clone(),
            component_version: registered.manifest.component_version.clone(),
            person_id: context.person_id.clone(),
            workspace_id: context.workspace_id.clone(),
            desktop_session_id: context.desktop_session_id.clone(),
            instance_label: None,
            state: ComponentInstanceState::Active,
            revision: 1,
            created_at_unix_ms: context.created_at_unix_ms,
        };
        record.validate().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InvalidContext)
        })?;
        store.instances.insert(
            instance_id,
            ManagedInstance {
                record: record.clone(),
                manifest: registered.manifest,
                desired_state: ComponentInstanceState::Active,
                persistence: if reservation_owner.is_some() {
                    ManagedInstancePersistence::Transient
                } else {
                    ManagedInstancePersistence::Persistent
                },
                reservation_owner: reservation_owner.map(str::to_owned),
            },
        );
        let result = ComponentInstanceCreateResult {
            status: ComponentInstanceCreateStatus::Created,
            instance: Some(record),
            dependencies: resolution,
        };
        validate_result(&result)?;
        Ok(result)
    }

    pub fn get(
        &self,
        instance_id: &str,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .get(instance_id)
            .map(|managed| managed.record.clone())
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })
    }

    pub fn get_available(
        &self,
        instance_id: &str,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .get(instance_id)
            .filter(|managed| managed.reservation_owner.is_none())
            .map(|managed| managed.record.clone())
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })
    }

    pub(super) fn resolve_active_view(
        &self,
        instance_id: &str,
        expected_revision: u64,
        view_id: &str,
        reservation_owner: Option<&str>,
    ) -> Result<ResolvedComponentView, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store.instances.get(instance_id).ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
        })?;
        if managed.reservation_owner.as_deref() != reservation_owner {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InstanceUnknown,
            ));
        }
        resolve_managed_active_view(managed, expected_revision, view_id)
    }

    pub fn list(&self) -> Result<Vec<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        Ok(store
            .instances
            .values()
            .map(|managed| managed.record.clone())
            .collect())
    }

    /// Returns instances eligible for ordinary discovery and reuse. Resource-use
    /// reservations stay private until their owner completes dispatch.
    pub fn list_available(
        &self,
    ) -> Result<Vec<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        Ok(store
            .instances
            .values()
            .filter(|managed| managed.reservation_owner.is_none())
            .map(|managed| managed.record.clone())
            .collect())
    }

    pub fn update_metadata(
        &self,
        instance_id: &str,
        expected_revision: u64,
        instance_label: Option<&str>,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let instance_label = normalize_instance_label(instance_label)?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = get_for_update(&mut store, instance_id, expected_revision)?;
        if matches!(
            managed.record.state,
            ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
        ) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        if managed.record.instance_label == instance_label {
            return Ok(managed.record.clone());
        }
        increment_revision(&mut managed.record)?;
        managed.record.instance_label = instance_label;
        Ok(managed.record.clone())
    }

    pub fn persistence_records_for_person(
        &self,
        person_id: &str,
    ) -> Result<Vec<ComponentInstancePersistenceRecord>, ComponentInstanceManagerError> {
        if !valid_context_identifier(person_id) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let mut records = store
            .instances
            .values()
            .filter(|managed| {
                managed.record.person_id == person_id
                    && managed.persistence == ManagedInstancePersistence::Persistent
            })
            .map(|managed| ComponentInstancePersistenceRecord {
                record: managed.record.clone(),
                desired_state: managed.desired_state,
            })
            .collect::<Vec<_>>();
        records.sort_by(|left, right| left.record.instance_id.cmp(&right.record.instance_id));
        Ok(records)
    }

    pub fn observable_records_for_person(
        &self,
        person_id: &str,
    ) -> Result<Vec<ComponentInstancePersistenceRecord>, ComponentInstanceManagerError> {
        if !valid_context_identifier(person_id) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let mut records = store
            .instances
            .values()
            .filter(|managed| {
                managed.record.person_id == person_id
                    && managed.persistence == ManagedInstancePersistence::Persistent
                    && managed.reservation_owner.is_none()
            })
            .map(|managed| ComponentInstancePersistenceRecord {
                record: managed.record.clone(),
                desired_state: managed.desired_state,
            })
            .collect::<Vec<_>>();
        records.sort_by(|left, right| left.record.instance_id.cmp(&right.record.instance_id));
        Ok(records)
    }

    pub fn snapshot_person(
        &self,
        person_id: &str,
    ) -> Result<ComponentInstancePersonSnapshot, ComponentInstanceManagerError> {
        if !valid_context_identifier(person_id) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        Ok(ComponentInstancePersonSnapshot {
            instances: store
                .instances
                .values()
                .filter(|managed| managed.record.person_id == person_id)
                .cloned()
                .collect(),
        })
    }

    pub fn restore_person_snapshot(
        &self,
        person_id: &str,
        snapshot: ComponentInstancePersonSnapshot,
    ) -> Result<(), ComponentInstanceManagerError> {
        if !valid_context_identifier(person_id)
            || snapshot
                .instances
                .iter()
                .any(|managed| managed.record.person_id != person_id)
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .retain(|_, managed| managed.record.person_id != person_id);
        store.instances.extend(
            snapshot
                .instances
                .into_iter()
                .map(|managed| (managed.record.instance_id.clone(), managed)),
        );
        Ok(())
    }

    /// Makes a transient instance eligible for normal metadata persistence.
    /// Returns false when the instance was already persistent.
    pub fn promote_reserved(
        &self,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<bool, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store.instances.get_mut(instance_id).ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
        })?;
        if managed.reservation_owner.as_deref() != Some(reservation_owner) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        if managed.persistence == ManagedInstancePersistence::Persistent {
            return Ok(false);
        }
        managed.persistence = ManagedInstancePersistence::Persistent;
        Ok(true)
    }

    pub fn is_transient(&self, instance_id: &str) -> Result<bool, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .get(instance_id)
            .map(|managed| managed.persistence == ManagedInstancePersistence::Transient)
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })
    }

    pub fn rollback_reserved_promotion(
        &self,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<(), ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store.instances.get_mut(instance_id).ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
        })?;
        if managed.reservation_owner.as_deref() != Some(reservation_owner) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        managed.persistence = ManagedInstancePersistence::Transient;
        Ok(())
    }

    pub fn is_reserved_for(
        &self,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<bool, ComponentInstanceManagerError> {
        let store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .get(instance_id)
            .map(|managed| managed.reservation_owner.as_deref() == Some(reservation_owner))
            .ok_or_else(|| {
                ComponentInstanceManagerError::new(
                    ComponentInstanceManagerErrorKind::InstanceUnknown,
                )
            })
    }

    /// Executes the externally visible commit while the reservation is still
    /// hidden, then publishes the instance by clearing its owner before the
    /// manager lock is released. A failed commit leaves ownership unchanged.
    pub fn commit_reserved<T, E>(
        &self,
        instance_id: &str,
        reservation_owner: &str,
        commit: impl FnOnce() -> Result<T, E>,
    ) -> Result<Result<T, E>, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = store.instances.get_mut(instance_id).ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
        })?;
        if managed.reservation_owner.as_deref() != Some(reservation_owner)
            || managed.persistence != ManagedInstancePersistence::Persistent
        {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        let result = commit();
        if result.is_ok() {
            managed.reservation_owner = None;
        }
        Ok(result)
    }

    pub fn destroy_reserved(
        &self,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<Option<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let Some(managed) = store.instances.get(instance_id) else {
            return Ok(None);
        };
        if managed.reservation_owner.as_deref() != Some(reservation_owner) {
            return Ok(None);
        }
        let mut destroyed = store.instances.remove(instance_id).ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
        })?;
        destroyed.record.state = ComponentInstanceState::Destroyed;
        destroyed.record.revision = destroyed.record.revision.saturating_add(1);
        Ok(Some(destroyed.record))
    }

    pub fn restore_person(
        &self,
        registry: &ComponentRegistry,
        records: Vec<ComponentInstancePersistenceRecord>,
        context: &TrustedComponentInstanceContext,
        dependencies: &ComponentDependencyInventory,
    ) -> Result<ComponentInstanceRestoreReport, ComponentInstanceManagerError> {
        validate_context(context)?;
        let catalog = registry.snapshot().map_err(|_| {
            ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::ComponentUnavailable,
            )
        })?;
        let mut ordered = records;
        ordered.sort_by(|left, right| {
            (
                left.record.created_at_unix_ms,
                left.record.instance_id.as_str(),
            )
                .cmp(&(
                    right.record.created_at_unix_ms,
                    right.record.instance_id.as_str(),
                ))
        });
        let mut restored = Vec::new();
        let mut rejected = Vec::new();
        let mut accepted = Vec::<ManagedInstance>::new();
        let mut seen_ids = BTreeSet::new();
        let mut scope_counts = BTreeMap::<(String, String), usize>::new();

        for persisted in ordered {
            let instance_id = Some(persisted.record.instance_id.clone());
            let component_id = Some(persisted.record.component_id.clone());
            let reject = |reason| ComponentInstanceRestoreRejection {
                instance_id: instance_id.clone(),
                component_id: component_id.clone(),
                reason,
            };
            if persisted.record.validate().is_err()
                || !matches!(
                    persisted.desired_state,
                    ComponentInstanceState::Active | ComponentInstanceState::Suspended
                )
            {
                rejected.push(reject(
                    ComponentInstanceRestoreRejectionReason::InvalidRecord,
                ));
                continue;
            }
            if persisted.record.person_id != context.person_id
                || persisted.record.workspace_id != context.workspace_id
                || persisted.record.desktop_session_id != context.desktop_session_id
            {
                rejected.push(reject(
                    ComponentInstanceRestoreRejectionReason::ContextMismatch,
                ));
                continue;
            }
            if !seen_ids.insert(persisted.record.instance_id.clone()) {
                rejected.push(reject(
                    ComponentInstanceRestoreRejectionReason::DuplicateInstance,
                ));
                continue;
            }
            if matches!(
                persisted.record.state,
                ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
            ) {
                rejected.push(reject(
                    ComponentInstanceRestoreRejectionReason::TerminalLifecycle,
                ));
                continue;
            }
            let registered =
                match registry.resolve(&catalog.catalog, &persisted.record.component_id) {
                    Ok(registered) if registered.enabled => registered,
                    _ => {
                        rejected.push(reject(
                            ComponentInstanceRestoreRejectionReason::ComponentUnavailable,
                        ));
                        continue;
                    }
                };
            let scope_key =
                restore_scope_key(&persisted.record, registered.manifest.instance_scope);
            let count_key = (persisted.record.component_id.clone(), scope_key);
            let limit = instance_policy_limit(&registered.manifest.instance_policy);
            let current = scope_counts.get(&count_key).copied().unwrap_or_default();
            if current >= limit {
                rejected.push(reject(
                    ComponentInstanceRestoreRejectionReason::InstanceLimitReached,
                ));
                continue;
            }
            let resolution = match dependencies.resolve(&registered.manifest) {
                Ok(resolution) => resolution,
                Err(_) => {
                    rejected.push(reject(
                        ComponentInstanceRestoreRejectionReason::DependencyUnavailable,
                    ));
                    continue;
                }
            };
            let mut record = persisted.record;
            let observed_state = if resolution.ready {
                persisted.desired_state
            } else {
                ComponentInstanceState::BlockedDependency
            };
            // Local metadata keeps its identity; the trusted catalog selects the release.
            if record.state != observed_state
                || record.component_version != registered.manifest.component_version
            {
                if increment_revision(&mut record).is_err() {
                    rejected.push(reject(
                        ComponentInstanceRestoreRejectionReason::RevisionExhausted,
                    ));
                    continue;
                }
                record.state = observed_state;
                record.component_version = registered.manifest.component_version.clone();
            }
            *scope_counts.entry(count_key).or_default() += 1;
            restored.push(record.clone());
            accepted.push(ManagedInstance {
                record,
                manifest: registered.manifest,
                desired_state: persisted.desired_state,
                persistence: ManagedInstancePersistence::Persistent,
                reservation_owner: None,
            });
        }

        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        store
            .instances
            .retain(|_, managed| managed.record.person_id != context.person_id);
        for managed in accepted {
            if store.instances.contains_key(&managed.record.instance_id) {
                rejected.push(ComponentInstanceRestoreRejection {
                    instance_id: Some(managed.record.instance_id.clone()),
                    component_id: Some(managed.record.component_id.clone()),
                    reason: ComponentInstanceRestoreRejectionReason::DuplicateInstance,
                });
                restored.retain(|record| record.instance_id != managed.record.instance_id);
                continue;
            }
            store
                .instances
                .insert(managed.record.instance_id.clone(), managed);
        }
        Ok(ComponentInstanceRestoreReport { restored, rejected })
    }

    pub fn remove_person(
        &self,
        person_id: &str,
    ) -> Result<Vec<String>, ComponentInstanceManagerError> {
        if !valid_context_identifier(person_id) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidContext,
            ));
        }
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let removed = store
            .instances
            .values()
            .filter(|managed| managed.record.person_id == person_id)
            .map(|managed| managed.record.instance_id.clone())
            .collect::<Vec<_>>();
        for instance_id in &removed {
            store.instances.remove(instance_id);
        }
        Ok(removed)
    }

    pub fn suspend(
        &self,
        instance_id: &str,
        expected_revision: u64,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        self.set_desired_state(
            instance_id,
            expected_revision,
            ComponentInstanceState::Suspended,
        )
    }

    pub fn resume(
        &self,
        instance_id: &str,
        expected_revision: u64,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        self.set_desired_state(
            instance_id,
            expected_revision,
            ComponentInstanceState::Active,
        )
    }

    pub fn mark_pending_destroy(
        &self,
        instance_id: &str,
        expected_revision: u64,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = get_for_update(&mut store, instance_id, expected_revision)?;
        if matches!(
            managed.record.state,
            ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
        ) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        set_observed_state(managed, ComponentInstanceState::PendingDestroy)?;
        Ok(managed.record.clone())
    }

    pub fn commit_destroy(
        &self,
        instance_id: &str,
        expected_revision: u64,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = get_for_update(&mut store, instance_id, expected_revision)?;
        if managed.record.state != ComponentInstanceState::PendingDestroy {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        set_observed_state(managed, ComponentInstanceState::Destroyed)?;
        Ok(managed.record.clone())
    }

    pub fn reconcile(
        &self,
        registry: &ComponentRegistry,
        dependencies: &ComponentDependencyInventory,
    ) -> Result<Vec<ComponentInstanceRecord>, ComponentInstanceManagerError> {
        let catalog = registry.snapshot().map_err(|_| {
            ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::ComponentUnavailable,
            )
        })?;
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let mut changed = Vec::new();
        for managed in store.instances.values_mut() {
            if matches!(
                managed.record.state,
                ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
            ) {
                continue;
            }
            let next_state = match registry.resolve(&catalog.catalog, &managed.record.component_id)
            {
                Ok(component) if component.enabled => {
                    let resolution = dependencies.resolve(&managed.manifest)?;
                    if resolution.ready {
                        managed.desired_state
                    } else {
                        ComponentInstanceState::BlockedDependency
                    }
                }
                Ok(_) => ComponentInstanceState::DisabledComponent,
                Err(error) if error.kind() == ComponentRegistryErrorKind::ComponentUnknown => {
                    ComponentInstanceState::DisabledComponent
                }
                Err(_) => {
                    return Err(ComponentInstanceManagerError::new(
                        ComponentInstanceManagerErrorKind::ComponentUnavailable,
                    ));
                }
            };
            if managed.record.state != next_state {
                set_observed_state(managed, next_state)?;
                changed.push(managed.record.clone());
            }
        }
        Ok(changed)
    }

    fn set_desired_state(
        &self,
        instance_id: &str,
        expected_revision: u64,
        desired_state: ComponentInstanceState,
    ) -> Result<ComponentInstanceRecord, ComponentInstanceManagerError> {
        let mut store = self.store.lock().map_err(|_| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::LockPoisoned)
        })?;
        let managed = get_for_update(&mut store, instance_id, expected_revision)?;
        if matches!(
            managed.record.state,
            ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
        ) {
            return Err(ComponentInstanceManagerError::new(
                ComponentInstanceManagerErrorKind::InvalidTransition,
            ));
        }
        managed.desired_state = desired_state;
        if matches!(
            managed.record.state,
            ComponentInstanceState::Active | ComponentInstanceState::Suspended
        ) {
            set_observed_state(managed, desired_state)?;
        } else {
            increment_revision(&mut managed.record)?;
        }
        Ok(managed.record.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentInstanceManagerErrorKind {
    InvalidRequest,
    InvalidContext,
    InvalidDependencyInventory,
    ComponentUnavailable,
    ComponentDisabled,
    InstanceLimitReached,
    InstanceUnknown,
    InstanceNotActive,
    ViewUnknown,
    InstanceIdCollision,
    RevisionConflict,
    RevisionExhausted,
    InvalidTransition,
    LockPoisoned,
}

pub struct ComponentInstanceManagerError {
    kind: ComponentInstanceManagerErrorKind,
}

impl ComponentInstanceManagerError {
    const fn new(kind: ComponentInstanceManagerErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ComponentInstanceManagerErrorKind {
        self.kind
    }
}

impl fmt::Debug for ComponentInstanceManagerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComponentInstanceManagerError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ComponentInstanceManagerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen component instance error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ComponentInstanceManagerError {}

fn issue_with_available(
    dependency: &yichen_contracts::ComponentDependency,
    available: &ComponentDependencyAvailability,
    issue: ComponentDependencyIssueKind,
    missing_feature_slices: Vec<String>,
) -> ComponentDependencyIssue {
    ComponentDependencyIssue {
        kind: dependency.kind,
        dependency_id: dependency.dependency_id.clone(),
        requirement: dependency.requirement,
        issue,
        requested_version: dependency.version_requirement.clone(),
        available_version: Some(available.version.clone()),
        missing_feature_slices,
    }
}

fn validate_context(
    context: &TrustedComponentInstanceContext,
) -> Result<(), ComponentInstanceManagerError> {
    let values = [
        context.person_id.as_str(),
        context.workspace_id.as_str(),
        context.desktop_session_id.as_str(),
    ];
    if context.created_at_unix_ms == 0
        || values.iter().any(|value| {
            value.is_empty()
                || value.len() > 128
                || !value.is_ascii()
                || value.chars().any(char::is_whitespace)
        })
    {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InvalidContext,
        ));
    }
    Ok(())
}

fn resolve_managed_active_view(
    managed: &ManagedInstance,
    expected_revision: u64,
    view_id: &str,
) -> Result<ResolvedComponentView, ComponentInstanceManagerError> {
    if managed.record.revision != expected_revision {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::RevisionConflict,
        ));
    }
    if managed.record.state != ComponentInstanceState::Active {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InstanceNotActive,
        ));
    }
    let view = managed
        .manifest
        .views
        .iter()
        .find(|view| view.view_id == view_id)
        .cloned()
        .ok_or_else(|| {
            ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::ViewUnknown)
        })?;
    Ok(ResolvedComponentView {
        record: managed.record.clone(),
        title: managed
            .record
            .instance_label
            .clone()
            .unwrap_or_else(|| managed.manifest.display_name.clone()),
        trust_level: managed.manifest.trust_level,
        view,
    })
}

fn validate_network_owner(
    owner: &NetworkComponentInstanceOwner,
) -> Result<(), ComponentInstanceManagerError> {
    if [
        owner.workspace_id.as_str(),
        owner.person_id.as_str(),
        owner.device_id.as_str(),
        owner.client_session_id.as_str(),
        owner.component_id.as_str(),
    ]
    .iter()
    .any(|value| !valid_context_identifier(value) || value.chars().any(char::is_control))
        || owner.member_id.as_ref().is_some_and(|member| {
            member.len() != 32
                || !member
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
                || member.bytes().all(|byte| byte == b'0')
        })
    {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InvalidContext,
        ));
    }
    Ok(())
}

fn validate_network_time(now_ms: u64) -> Result<(), ComponentInstanceManagerError> {
    if now_ms == 0 {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InvalidContext,
        ));
    }
    Ok(())
}

fn same_network_client_session(
    left: &NetworkComponentInstanceOwner,
    right: &NetworkComponentInstanceOwner,
) -> bool {
    same_network_device(left, right)
        && left.member_id == right.member_id
        && left.client_session_id == right.client_session_id
}

fn same_network_member(
    left: &NetworkComponentInstanceOwner,
    right: &NetworkComponentInstanceOwner,
) -> bool {
    left.workspace_id == right.workspace_id
        && left.member_id.is_some()
        && left.member_id == right.member_id
}

fn same_network_device(
    left: &NetworkComponentInstanceOwner,
    right: &NetworkComponentInstanceOwner,
) -> bool {
    left.workspace_id == right.workspace_id
        && left.person_id == right.person_id
        && left.device_id == right.device_id
}

fn destroyed_network_record(managed: ManagedNetworkInstance) -> ComponentInstanceRecord {
    let mut record = managed.managed.record;
    record.state = ComponentInstanceState::Destroyed;
    record.revision = record.revision.saturating_add(1);
    record
}

fn valid_context_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn normalize_instance_label(
    value: Option<&str>,
) -> Result<Option<String>, ComponentInstanceManagerError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.chars().any(char::is_control) {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InvalidRequest,
        ));
    }
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > COMPONENT_INSTANCE_LABEL_MAX_CHARS {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::InvalidRequest,
        ));
    }
    Ok(Some(value.to_owned()))
}

fn matching_instance_ids(
    store: &InstanceStore,
    component_id: &str,
    scope: ComponentInstanceScope,
    context: &TrustedComponentInstanceContext,
) -> Vec<String> {
    store
        .instances
        .values()
        .filter(|managed| {
            managed.record.component_id == component_id
                && managed.record.state != ComponentInstanceState::Destroyed
                && same_scope(&managed.record, scope, context)
        })
        .map(|managed| managed.record.instance_id.clone())
        .collect()
}

fn instance_policy_limit(policy: &ComponentInstancePolicy) -> usize {
    match policy {
        ComponentInstancePolicy::Singleton => 1,
        ComponentInstancePolicy::Multi => COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE,
        ComponentInstancePolicy::Limited { max_instances } => usize::from(*max_instances),
    }
}

fn restore_scope_key(record: &ComponentInstanceRecord, scope: ComponentInstanceScope) -> String {
    match scope {
        ComponentInstanceScope::Person => record.person_id.clone(),
        ComponentInstanceScope::Workspace => {
            format!("{}\0{}", record.person_id, record.workspace_id)
        }
        ComponentInstanceScope::DesktopSession => format!(
            "{}\0{}\0{}",
            record.person_id, record.workspace_id, record.desktop_session_id
        ),
    }
}

fn same_scope(
    record: &ComponentInstanceRecord,
    scope: ComponentInstanceScope,
    context: &TrustedComponentInstanceContext,
) -> bool {
    match scope {
        ComponentInstanceScope::Person => record.person_id == context.person_id,
        ComponentInstanceScope::Workspace => record.workspace_id == context.workspace_id,
        ComponentInstanceScope::DesktopSession => {
            record.desktop_session_id == context.desktop_session_id
        }
    }
}

fn apply_dependency_state(
    managed: &mut ManagedInstance,
    resolution: &ComponentDependencyResolution,
) -> Result<(), ComponentInstanceManagerError> {
    let next = if resolution.ready {
        managed.desired_state
    } else {
        ComponentInstanceState::BlockedDependency
    };
    if managed.record.state != next {
        set_observed_state(managed, next)?;
    }
    Ok(())
}

fn get_for_update<'a>(
    store: &'a mut InstanceStore,
    instance_id: &str,
    expected_revision: u64,
) -> Result<&'a mut ManagedInstance, ComponentInstanceManagerError> {
    let managed = store.instances.get_mut(instance_id).ok_or_else(|| {
        ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InstanceUnknown)
    })?;
    if managed.record.revision != expected_revision {
        return Err(ComponentInstanceManagerError::new(
            ComponentInstanceManagerErrorKind::RevisionConflict,
        ));
    }
    Ok(managed)
}

fn set_observed_state(
    managed: &mut ManagedInstance,
    state: ComponentInstanceState,
) -> Result<(), ComponentInstanceManagerError> {
    managed.record.state = state;
    increment_revision(&mut managed.record)
}

fn increment_revision(
    record: &mut ComponentInstanceRecord,
) -> Result<(), ComponentInstanceManagerError> {
    record.revision = record.revision.checked_add(1).ok_or_else(|| {
        ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::RevisionExhausted)
    })?;
    Ok(())
}

fn validate_result(
    result: &ComponentInstanceCreateResult,
) -> Result<(), ComponentInstanceManagerError> {
    result.validate().map_err(|_| {
        ComponentInstanceManagerError::new(ComponentInstanceManagerErrorKind::InvalidRequest)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use yichen_contracts::{
        COMPONENT_MANIFEST_VERSION, ComponentBackgroundPolicy, ComponentDependency,
        ComponentRenderTarget, ComponentTrustLevel, ComponentViewDefinition, ComponentViewGeometry,
        ComponentViewKind, ComponentWorkspaceApplicability,
    };

    use super::*;
    use crate::{
        ComponentRegistrationCandidate, ComponentRegistrationSource, ComponentRegistryReloadOutcome,
    };

    fn candidate(
        policy: ComponentInstancePolicy,
        requirement: ComponentDependencyRequirement,
    ) -> ComponentRegistrationCandidate {
        ComponentRegistrationCandidate {
            manifest: ComponentManifest {
                task_types: Vec::new(),
                manifest_version: COMPONENT_MANIFEST_VERSION,
                component_id: "yichen.journal".to_owned(),
                component_version: "1.0.0".to_owned(),
                display_name: "Journal".to_owned(),
                summary: "Journal instance test fixture.".to_owned(),
                icon_ref: "icon.journal".to_owned(),
                provider_id: "yichen.system".to_owned(),
                trust_level: ComponentTrustLevel::System,
                instance_policy: policy,
                instance_scope: ComponentInstanceScope::Person,
                workspace_applicability: ComponentWorkspaceApplicability::PersonalOnly,
                service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
                temporary_identity_allowed: false,
                dependencies: vec![ComponentDependency {
                    kind: ComponentDependencyKind::StandardTool,
                    dependency_id: "yichen.text_editor".to_owned(),
                    version_requirement: ">=1.0, <2.0".to_owned(),
                    requirement,
                    feature_slices: vec!["text.markdown".to_owned()],
                    optional_feature_slices: Vec::new(),
                }],
                views: vec![ComponentViewDefinition {
                    view_id: "yichen.journal.view.main".to_owned(),
                    component_version_requirement: "^1.0".to_owned(),
                    kind: ComponentViewKind::Window,
                    geometry: ComponentViewGeometry {
                        min_width: 320,
                        min_height: 240,
                        default_width: 640,
                        default_height: 480,
                        max_width: None,
                        max_height: None,
                        resizable: true,
                    },
                    render_target: ComponentRenderTarget::HostBuiltin {
                        renderer_id: "renderer.journal".to_owned(),
                    },
                    tool_feature_slices: vec!["text.markdown".to_owned()],
                    visible_fields: Vec::new(),
                    submit_commands: Vec::new(),
                    style_profile_ref: "style.component_default".to_owned(),
                    background_policy: ComponentBackgroundPolicy::None,
                    effect_ids: Vec::new(),
                    activity_projection: Vec::new(),
                    extension_slot_ids: Vec::new(),
                }],
                migration_ref: None,
                resource_refs: Vec::new(),
            },
            source: ComponentRegistrationSource::SystemRelease {
                release_id: "release-01".to_owned(),
                provider_id: "yichen.system".to_owned(),
            },
            enabled: true,
        }
    }

    fn registry(
        policy: ComponentInstancePolicy,
        requirement: ComponentDependencyRequirement,
    ) -> ComponentRegistry {
        let mut registry = ComponentRegistry::default();
        assert_eq!(
            registry
                .replace_all(vec![candidate(policy, requirement)])
                .expect("register component"),
            ComponentRegistryReloadOutcome::Replaced
        );
        registry
    }

    fn trusted_local_candidate() -> ComponentRegistrationCandidate {
        let mut registration = candidate(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        registration.manifest.component_id = "addon.journal".to_owned();
        registration.manifest.provider_id = "provider.journal".to_owned();
        registration.manifest.trust_level = ComponentTrustLevel::TrustedLocal;
        registration.manifest.views[0].view_id = "addon.journal.view.main".to_owned();
        registration.manifest.views[0].render_target = ComponentRenderTarget::TrustedLocalBundle {
            bundle_id: "bundle.journal".to_owned(),
            export_id: "render".to_owned(),
        };
        registration.source = ComponentRegistrationSource::TrustedLocal {
            installation_id: "install-journal".to_owned(),
            provider_id: "provider.journal".to_owned(),
            package_hash: "a".repeat(64),
            bundle_id: "bundle.journal".to_owned(),
        };
        registration
    }

    fn request(registry: &ComponentRegistry) -> ComponentInstanceCreateRequest {
        ComponentInstanceCreateRequest {
            catalog: registry.snapshot().expect("catalog").catalog,
            component_id: "yichen.journal".to_owned(),
        }
    }

    fn context(person: &str) -> TrustedComponentInstanceContext {
        TrustedComponentInstanceContext {
            person_id: person.to_owned(),
            workspace_id: "workspace-01".to_owned(),
            desktop_session_id: "desktop-01".to_owned(),
            created_at_unix_ms: 1_750_000_000_000,
        }
    }

    fn available() -> ComponentDependencyInventory {
        ComponentDependencyInventory::try_new(vec![ComponentDependencyAvailability {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: "yichen.text_editor".to_owned(),
            version: "1.4.0".to_owned(),
            enabled: true,
            feature_slices: vec!["text.markdown".to_owned()],
        }])
        .expect("dependency inventory")
    }

    fn media_candidate() -> ComponentRegistrationCandidate {
        let mut registration = candidate(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let dependency = &mut registration.manifest.dependencies[0];
        dependency.dependency_id = "yichen.music".to_owned();
        dependency.version_requirement = "^0.1".to_owned();
        dependency.feature_slices =
            vec!["music.playback".to_owned(), "music.source.local".to_owned()];
        dependency.optional_feature_slices = vec!["music.source.network".to_owned()];
        registration.manifest.views[0].tool_feature_slices = dependency
            .declared_feature_slices()
            .map(str::to_owned)
            .collect();
        registration
    }

    fn media_inventory(
        enabled: bool,
        version: &str,
        slices: &[&str],
    ) -> ComponentDependencyInventory {
        ComponentDependencyInventory::try_new(vec![ComponentDependencyAvailability {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: "yichen.music".to_owned(),
            version: version.to_owned(),
            enabled,
            feature_slices: slices.iter().map(|slice| (*slice).to_owned()).collect(),
        }])
        .expect("known media availability")
    }

    fn network_registry() -> ComponentRegistry {
        let mut registration = candidate(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        registration.manifest.service_mode =
            yichen_contracts::ComponentServiceMode::WorkspaceService;
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![registration])
            .expect("network registry");
        registry
    }

    fn network_owner() -> NetworkComponentInstanceOwner {
        NetworkComponentInstanceOwner {
            workspace_id: "workspace-01".to_owned(),
            person_id: "person-network".to_owned(),
            device_id: "device-01".to_owned(),
            member_id: None,
            client_session_id: "client-process-01".to_owned(),
            component_id: "yichen.journal".to_owned(),
        }
    }

    fn network_context(owner: &NetworkComponentInstanceOwner) -> TrustedComponentInstanceContext {
        TrustedComponentInstanceContext {
            person_id: owner.person_id.clone(),
            workspace_id: owner.workspace_id.clone(),
            desktop_session_id: owner.client_session_id.clone(),
            created_at_unix_ms: 1_000,
        }
    }

    fn create_network_instance(
        manager: &ComponentInstanceManager,
        registry: &ComponentRegistry,
        owner: &NetworkComponentInstanceOwner,
        now_ms: u64,
    ) -> ComponentInstanceRecord {
        let request = ComponentInstanceCreateRequest {
            catalog: registry.snapshot().expect("catalog").catalog,
            component_id: owner.component_id.clone(),
        };
        manager
            .create_network_transient(
                registry,
                &request,
                &network_context(owner),
                &available(),
                owner,
                now_ms,
            )
            .expect("network instance")
            .instance
            .expect("record")
    }

    #[test]
    fn network_accounts_share_native_device_limits_but_not_instances_or_session_release() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner_a = NetworkComponentInstanceOwner {
            member_id: Some("a".repeat(32)),
            ..network_owner()
        };
        let owner_b = NetworkComponentInstanceOwner {
            member_id: Some("b".repeat(32)),
            ..owner_a.clone()
        };
        assert!(same_network_device(&owner_a, &owner_b));
        assert!(!same_network_client_session(&owner_a, &owner_b));
        let instance_a = create_network_instance(&manager, &registry, &owner_a, 1_000);
        let reused_a = create_network_instance(&manager, &registry, &owner_a, 1_001);
        assert_eq!(instance_a.instance_id, reused_a.instance_id);
        assert_eq!(instance_a.person_id, owner_a.person_id);
        assert_eq!(instance_a.desktop_session_id, owner_a.client_session_id);
        let instance_b = create_network_instance(&manager, &registry, &owner_b, 1_002);
        assert_ne!(instance_a.instance_id, instance_b.instance_id);
        assert_eq!(
            manager
                .get_network_instance(&instance_a.instance_id, &owner_b)
                .expect_err("another account cannot read the original instance")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceUnknown,
        );
        assert!(
            manager
                .begin_network_operation(&instance_a.instance_id, &owner_b, 1_003)
                .is_err()
        );
        assert!(
            manager
                .release_network_instance(&instance_a.instance_id, &owner_b)
                .unwrap()
                .is_none()
        );
        let removed = manager.release_network_session(&owner_b).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].instance_id, instance_b.instance_id);
        assert!(
            manager
                .get_network_instance(&instance_a.instance_id, &owner_a)
                .is_ok()
        );
    }

    #[test]
    fn network_account_owner_rejects_invalid_member_ids() {
        for member in [
            String::new(),
            "a".repeat(31),
            "A".repeat(32),
            "0".repeat(32),
        ] {
            let owner = NetworkComponentInstanceOwner {
                member_id: Some(member),
                ..network_owner()
            };
            assert_eq!(
                owner.validate().unwrap_err().kind(),
                ComponentInstanceManagerErrorKind::InvalidContext,
            );
        }
        assert!(network_owner().validate().is_ok());
    }

    #[test]
    fn network_instances_are_private_and_do_not_change_local_singleton_or_snapshots() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let local = manager
            .create(
                &registry,
                &request(&registry),
                &network_context(&owner),
                &available(),
            )
            .expect("local singleton")
            .instance
            .expect("local record");
        let network = create_network_instance(&manager, &registry, &owner, 1_000);
        assert!(network.instance_id.starts_with("network-instance-"));
        assert_ne!(network.instance_id, local.instance_id);
        assert_eq!(
            manager.list().expect("ordinary instances"),
            vec![local.clone()]
        );
        assert_eq!(
            manager.list_available().expect("ordinary discovery"),
            vec![local.clone()]
        );
        assert_eq!(
            manager
                .persistence_records_for_person(&owner.person_id)
                .expect("persisted")
                .len(),
            1
        );
        assert_eq!(
            manager
                .observable_records_for_person(&owner.person_id)
                .expect("observable")
                .len(),
            1
        );
        assert_eq!(
            manager
                .get(&network.instance_id)
                .expect_err("no ordinary read")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceUnknown
        );
        assert_eq!(
            manager
                .get_available(&network.instance_id)
                .expect_err("no ordinary reuse")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceUnknown
        );
        let snapshot = manager.snapshot_person(&owner.person_id).expect("snapshot");
        manager
            .suspend(&local.instance_id, local.revision)
            .expect("suspend local");
        manager
            .restore_person_snapshot(&owner.person_id, snapshot)
            .expect("restore only local snapshot");
        assert_eq!(
            manager
                .get_network_instance(&network.instance_id, &owner)
                .expect("network preserved"),
            network
        );
        assert_eq!(
            manager
                .create(
                    &registry,
                    &request(&registry),
                    &network_context(&owner),
                    &available()
                )
                .expect("local reuse")
                .instance
                .expect("local record")
                .instance_id,
            local.instance_id
        );

        let network_first = ComponentInstanceManager::default();
        create_network_instance(&network_first, &registry, &owner, 1_000);
        assert_eq!(
            network_first
                .create(
                    &registry,
                    &request(&registry),
                    &network_context(&owner),
                    &available()
                )
                .expect("network doesn't own local cardinality")
                .status,
            ComponentInstanceCreateStatus::Created
        );
    }

    #[test]
    fn network_ownership_is_exact_and_repeated_create_is_atomic() {
        let registry = Arc::new(network_registry());
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let handles = (0..12)
            .map(|_| {
                let manager = manager.clone();
                let registry = Arc::clone(&registry);
                let owner = owner.clone();
                thread::spawn(move || create_network_instance(&manager, &registry, &owner, 1_000))
            })
            .collect::<Vec<_>>();
        let records = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect::<Vec<_>>();
        assert!(
            records
                .iter()
                .all(|record| record.instance_id == records[0].instance_id)
        );
        let record = &records[0];
        let alternatives = [
            NetworkComponentInstanceOwner {
                workspace_id: "workspace-other".to_owned(),
                ..owner.clone()
            },
            NetworkComponentInstanceOwner {
                person_id: "person-other".to_owned(),
                ..owner.clone()
            },
            NetworkComponentInstanceOwner {
                device_id: "device-other".to_owned(),
                ..owner.clone()
            },
            NetworkComponentInstanceOwner {
                client_session_id: "process-other".to_owned(),
                ..owner.clone()
            },
            NetworkComponentInstanceOwner {
                component_id: "component.other".to_owned(),
                ..owner.clone()
            },
        ];
        for other in alternatives {
            assert_eq!(
                manager
                    .get_network_instance(&record.instance_id, &other)
                    .expect_err("wrong owner")
                    .kind(),
                ComponentInstanceManagerErrorKind::InstanceUnknown
            );
            assert!(
                manager
                    .release_network_instance(&record.instance_id, &other)
                    .expect("wrong owner release")
                    .is_none()
            );
            assert_eq!(
                manager
                    .begin_network_operation(&record.instance_id, &other, 2_000)
                    .expect_err("wrong owner operation")
                    .kind(),
                ComponentInstanceManagerErrorKind::InstanceUnknown
            );
        }
        let other_device = NetworkComponentInstanceOwner {
            device_id: "device-other".to_owned(),
            ..owner.clone()
        };
        assert_ne!(
            create_network_instance(&manager, &registry, &other_device, 1_000).instance_id,
            record.instance_id
        );
        let later_process = NetworkComponentInstanceOwner {
            client_session_id: "process-other".to_owned(),
            ..owner.clone()
        };
        assert_ne!(
            create_network_instance(&manager, &registry, &later_process, 1_000).instance_id,
            record.instance_id
        );
    }

    #[test]
    fn network_operations_defer_release_and_return_destroyed_records_only_from_cleanup() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let record = create_network_instance(&manager, &registry, &owner, 1_000);
        let first = manager
            .begin_network_operation(&record.instance_id, &owner, 2_000)
            .expect("first guard");
        let second = manager
            .begin_network_operation(&record.instance_id, &owner, 3_000)
            .expect("second guard");
        assert_eq!(first.record(), &record);
        assert!(
            manager
                .release_network_instance(&record.instance_id, &owner)
                .expect("pending release")
                .is_none()
        );
        assert!(
            manager
                .release_network_instance(&record.instance_id, &owner)
                .expect("repeat pending release")
                .is_none()
        );
        assert!(
            manager
                .cleanup_idle_network_instances(COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS * 2)
                .expect("active TTL")
                .is_empty()
        );
        assert_eq!(
            manager
                .begin_network_operation(&record.instance_id, &owner, 4_000)
                .expect_err("no new work after release")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceNotActive
        );
        first.finish(5_000).expect("finish first");
        assert!(
            manager
                .cleanup_idle_network_instances(5_000)
                .expect("second still active")
                .is_empty()
        );
        drop(second);
        assert!(
            manager
                .get_network_instance(&record.instance_id, &owner)
                .is_ok(),
            "drop must not silently remove companion runtime state"
        );
        let destroyed = manager
            .cleanup_idle_network_instances(5_000)
            .expect("collect pending release");
        assert_eq!(destroyed.len(), 1);
        assert_eq!(destroyed[0].instance_id, record.instance_id);
        assert_eq!(destroyed[0].state, ComponentInstanceState::Destroyed);
        assert!(
            manager
                .cleanup_idle_network_instances(5_000)
                .expect("repeat cleanup")
                .is_empty()
        );
        assert!(
            manager
                .release_network_instance(&record.instance_id, &owner)
                .expect("repeat final release")
                .is_none()
        );
    }

    #[test]
    fn network_idle_cleanup_uses_last_effective_use_and_ignores_backward_clocks_and_reads() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let record = create_network_instance(&manager, &registry, &owner, 1_000);
        let ttl = COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS;
        assert!(
            manager
                .cleanup_idle_network_instances(1_000 + ttl - 1)
                .expect("before TTL")
                .is_empty()
        );
        let operation = manager
            .begin_network_operation(&record.instance_id, &owner, 2_000)
            .expect("operation");
        assert!(
            manager
                .cleanup_idle_network_instances(2_000 + ttl * 2)
                .expect("active protected")
                .is_empty()
        );
        operation.finish(10_000).expect("operation ends later");
        let backward = manager
            .begin_network_operation(&record.instance_id, &owner, 5_000)
            .expect("backward clock");
        backward.finish(6_000).expect("finish backward");
        assert!(
            manager
                .cleanup_idle_network_instances(8_000)
                .expect("clock below last use")
                .is_empty()
        );
        manager
            .get_network_instance(&record.instance_id, &owner)
            .expect("metadata read");
        assert!(
            manager
                .cleanup_idle_network_instances(10_000 + ttl - 1)
                .expect("TTL since finish")
                .is_empty()
        );
        assert_eq!(
            manager
                .cleanup_idle_network_instances(10_000 + ttl)
                .expect("exact TTL")[0]
                .instance_id,
            record.instance_id
        );
    }

    #[test]
    fn network_session_release_does_not_touch_other_devices_or_later_processes() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let own = create_network_instance(&manager, &registry, &owner, 1_000);
        let device = NetworkComponentInstanceOwner {
            device_id: "device-other".to_owned(),
            ..owner.clone()
        };
        let other_device = create_network_instance(&manager, &registry, &device, 1_000);
        let process = NetworkComponentInstanceOwner {
            client_session_id: "client-process-other".to_owned(),
            ..owner.clone()
        };
        let other_process = create_network_instance(&manager, &registry, &process, 1_000);
        let removed = manager
            .release_network_session(&owner)
            .expect("release exact client session");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].instance_id, own.instance_id);
        assert!(
            manager
                .release_network_session(&owner)
                .expect("idempotent session release")
                .is_empty()
        );
        assert!(
            manager
                .get_network_instance(&other_device.instance_id, &device)
                .is_ok()
        );
        assert!(
            manager
                .get_network_instance(&other_process.instance_id, &process)
                .is_ok()
        );
        let fresh = create_network_instance(&manager, &registry, &owner, 1_500);
        assert_ne!(fresh.instance_id, own.instance_id);
    }

    #[test]
    fn network_creation_validates_trusted_context_export_and_dependencies() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let ctx = network_context(&owner);
        let wrong_context = TrustedComponentInstanceContext {
            desktop_session_id: "other-session".to_owned(),
            ..ctx.clone()
        };
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &wrong_context,
                    &available(),
                    &owner,
                    1_000
                )
                .expect_err("session mismatch")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidContext
        );
        let wrong_component = NetworkComponentInstanceOwner {
            component_id: "component.other".to_owned(),
            ..owner.clone()
        };
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &ctx,
                    &available(),
                    &wrong_component,
                    1_000
                )
                .expect_err("component mismatch")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidContext
        );
        let invalid_owner = NetworkComponentInstanceOwner {
            device_id: "device\0bad".to_owned(),
            ..owner.clone()
        };
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &ctx,
                    &available(),
                    &invalid_owner,
                    1_000
                )
                .expect_err("control character")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidContext
        );
        let local_registry = self::registry(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        assert_eq!(
            manager
                .create_network_transient(
                    &local_registry,
                    &request(&local_registry),
                    &ctx,
                    &available(),
                    &owner,
                    1_000
                )
                .expect_err("local only component")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidRequest
        );
        let blocked = manager
            .create_network_transient(
                &registry,
                &request(&registry),
                &ctx,
                &ComponentDependencyInventory::default(),
                &owner,
                1_000,
            )
            .expect("missing dependency");
        assert_eq!(
            blocked.status,
            ComponentInstanceCreateStatus::BlockedDependency
        );
        assert!(blocked.instance.is_none());
        let record = create_network_instance(&manager, &registry, &owner, 1_000);
        let blocked = manager
            .create_network_transient(
                &registry,
                &request(&registry),
                &ctx,
                &ComponentDependencyInventory::default(),
                &owner,
                2_000,
            )
            .expect("dependency fails later");
        assert_eq!(
            blocked.instance.expect("record").instance_id,
            record.instance_id
        );
        assert_eq!(
            manager
                .begin_network_operation(&record.instance_id, &owner, 2_000)
                .expect_err("blocked operation")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceNotActive
        );
        assert_eq!(
            create_network_instance(&manager, &registry, &owner, 3_000).instance_id,
            record.instance_id
        );
    }

    #[test]
    fn network_active_views_are_exact_owner_and_revision_guarded() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let record = create_network_instance(&manager, &registry, &owner, 1_000);
        let view = manager
            .resolve_network_active_view(
                &record.instance_id,
                &owner,
                record.revision,
                "yichen.journal.view.main",
            )
            .expect("network view");
        assert_eq!(view.title, "Journal");
        assert_eq!(
            manager
                .resolve_network_active_view(
                    &record.instance_id,
                    &owner,
                    record.revision + 1,
                    "yichen.journal.view.main"
                )
                .expect_err("stale revision")
                .kind(),
            ComponentInstanceManagerErrorKind::RevisionConflict
        );
        let wrong = NetworkComponentInstanceOwner {
            device_id: "other-device".to_owned(),
            ..owner.clone()
        };
        assert_eq!(
            manager
                .resolve_network_active_view(
                    &record.instance_id,
                    &wrong,
                    record.revision,
                    "yichen.journal.view.main"
                )
                .expect_err("wrong owner")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceUnknown
        );
        assert_eq!(
            manager
                .resolve_network_active_view(
                    &record.instance_id,
                    &owner,
                    record.revision,
                    "unknown.view"
                )
                .expect_err("unknown view")
                .kind(),
            ComponentInstanceManagerErrorKind::ViewUnknown
        );
        let guard = manager
            .begin_network_operation(&record.instance_id, &owner, 2_000)
            .expect("guard");
        manager
            .release_network_instance(&record.instance_id, &owner)
            .expect("pending release");
        assert_eq!(
            manager
                .resolve_network_active_view(
                    &record.instance_id,
                    &owner,
                    record.revision,
                    "yichen.journal.view.main"
                )
                .expect_err("released view")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceNotActive
        );
        guard.finish(2_000).expect("finish");
    }

    #[test]
    fn network_global_capacity_is_independent_and_released_by_cleanup() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let mut records = Vec::new();
        for index in 0..COMPONENT_NETWORK_INSTANCE_LIMIT {
            let owner = NetworkComponentInstanceOwner {
                client_session_id: format!("client-{index}"),
                device_id: format!("device-{index}"),
                ..owner.clone()
            };
            records.push(create_network_instance(&manager, &registry, &owner, 1_000));
        }
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &network_context(&owner),
                    &available(),
                    &owner,
                    1_000
                )
                .expect_err("network capacity")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );
        assert_eq!(
            manager
                .create(
                    &registry,
                    &request(&registry),
                    &network_context(&owner),
                    &available()
                )
                .expect("local capacity unchanged")
                .status,
            ComponentInstanceCreateStatus::Created
        );
        assert_eq!(
            manager
                .cleanup_idle_network_instances(1_000 + COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS)
                .expect("TTL releases network capacity")
                .len(),
            records.len()
        );
        create_network_instance(&manager, &registry, &owner, 1_001);
    }

    #[test]
    fn network_device_quota_prevents_process_nonce_churn_without_blocking_other_devices() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let mut entries = Vec::new();
        for index in 0..COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE {
            let owner = NetworkComponentInstanceOwner {
                client_session_id: format!("nonce-{index}"),
                ..owner.clone()
            };
            let record = create_network_instance(&manager, &registry, &owner, 1_000);
            entries.push((owner, record));
        }
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &network_context(&owner),
                    &available(),
                    &owner,
                    1_000
                )
                .expect_err("new process nonces cannot evade authenticated device quota")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );
        let other_device = NetworkComponentInstanceOwner {
            device_id: "another-authenticated-device".to_owned(),
            ..owner.clone()
        };
        let other_record = create_network_instance(&manager, &registry, &other_device, 1_000);
        let (released_owner, released_record) = &entries[0];
        assert_eq!(
            manager
                .release_network_instance(&released_record.instance_id, released_owner)
                .expect("release one exact owner")
                .expect("destroyed")
                .instance_id,
            released_record.instance_id
        );
        create_network_instance(&manager, &registry, &owner, 1_000);
        assert!(
            manager
                .get_network_instance(&other_record.instance_id, &other_device)
                .is_ok()
        );
        for (entry_owner, entry_record) in entries.iter().skip(1) {
            assert!(
                manager
                    .get_network_instance(&entry_record.instance_id, entry_owner)
                    .is_ok()
            );
        }
    }

    #[test]
    fn network_member_quota_spans_credentials_devices_and_releases_exactly() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let mut entries = Vec::new();
        for index in 0..COMPONENT_NETWORK_INSTANCE_LIMIT_PER_MEMBER {
            let owner = NetworkComponentInstanceOwner {
                member_id: Some("a".repeat(32)),
                person_id: format!("credential-{}", index % 2),
                device_id: format!("device-{}", index % 2),
                client_session_id: format!("client-{index}"),
                ..network_owner()
            };
            let instance = create_network_instance(&manager, &registry, &owner, 1000);
            entries.push((owner, instance));
        }
        let caller = NetworkComponentInstanceOwner {
            member_id: Some("a".repeat(32)),
            person_id: "third-credential".into(),
            device_id: "third-device".into(),
            client_session_id: "new-client".into(),
            ..network_owner()
        };
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &request(&registry),
                    &network_context(&caller),
                    &available(),
                    &caller,
                    1000
                )
                .expect_err("same member has no new allowance")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );
        let other = NetworkComponentInstanceOwner {
            member_id: Some("b".repeat(32)),
            ..caller.clone()
        };
        create_network_instance(&manager, &registry, &other, 1000);
        let (exact_owner, instance) = &entries[0];
        assert!(
            manager
                .release_network_instance(&instance.instance_id, &caller)
                .expect("wrong owner has no effect")
                .is_none(),
            "another device/session cannot release it"
        );
        // Release has no use-grant argument: cleanup remains valid after caller use revocation.
        manager
            .release_network_instance(&instance.instance_id, exact_owner)
            .expect("exact cleanup independent of use grant")
            .expect("released");
        create_network_instance(&manager, &registry, &caller, 1000);
    }

    #[test]
    fn network_unfinished_operation_drop_does_not_renew_ttl_after_failed_work() {
        let registry = network_registry();
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        let record = create_network_instance(&manager, &registry, &owner, 1_000);
        let operation = manager
            .begin_network_operation(&record.instance_id, &owner, 2_000)
            .expect("admitted operation");
        assert!(
            manager
                .cleanup_idle_network_instances(2_000 + COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS)
                .expect("active protected")
                .is_empty()
        );
        drop(operation);
        assert_eq!(
            manager
                .cleanup_idle_network_instances(2_000 + COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS)
                .expect("failed operation did not renew beyond admission")[0]
                .instance_id,
            record.instance_id
        );
    }

    #[test]
    fn network_per_client_session_capacity_spans_components_not_devices() {
        let mut registry = ComponentRegistry::default();
        let candidates = (0..=COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION)
            .map(|index| {
                let mut candidate = candidate(
                    ComponentInstancePolicy::Singleton,
                    ComponentDependencyRequirement::Required,
                );
                candidate.manifest.component_id = format!("yichen.component_{index}");
                candidate.manifest.views[0].view_id = format!("yichen.component_{index}.view.main");
                candidate.manifest.service_mode =
                    yichen_contracts::ComponentServiceMode::WorkspaceService;
                candidate
            })
            .collect();
        registry
            .replace_all(candidates)
            .expect("many exported components");
        let manager = ComponentInstanceManager::default();
        let owner = network_owner();
        for index in 0..COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION {
            let owner = NetworkComponentInstanceOwner {
                component_id: format!("yichen.component_{index}"),
                ..owner.clone()
            };
            create_network_instance(&manager, &registry, &owner, 1_000);
        }
        let final_owner = NetworkComponentInstanceOwner {
            component_id: format!(
                "yichen.component_{}",
                COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION
            ),
            ..owner.clone()
        };
        let final_request = ComponentInstanceCreateRequest {
            catalog: registry.snapshot().expect("catalog").catalog,
            component_id: final_owner.component_id.clone(),
        };
        assert_eq!(
            manager
                .create_network_transient(
                    &registry,
                    &final_request,
                    &network_context(&final_owner),
                    &available(),
                    &final_owner,
                    1_000
                )
                .expect_err("client session capacity")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );
        let other_device = NetworkComponentInstanceOwner {
            device_id: "other-device".to_owned(),
            ..final_owner.clone()
        };
        create_network_instance(&manager, &registry, &other_device, 1_000);
        assert_eq!(
            manager
                .release_network_session(&owner)
                .expect("session all components")
                .len(),
            COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION
        );
        create_network_instance(&manager, &registry, &final_owner, 1_000);
    }

    #[test]
    fn singleton_creation_is_atomic_under_concurrency() {
        let registry = Arc::new(registry(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        ));
        let manager = Arc::new(ComponentInstanceManager::default());
        let request = Arc::new(request(&registry));
        let context = Arc::new(context("person-01"));
        let dependencies = Arc::new(available());
        let handles = (0..12)
            .map(|_| {
                let registry = Arc::clone(&registry);
                let manager = Arc::clone(&manager);
                let request = Arc::clone(&request);
                let context = Arc::clone(&context);
                let dependencies = Arc::clone(&dependencies);
                thread::spawn(move || {
                    manager
                        .create(&registry, &request, &context, &dependencies)
                        .expect("create")
                })
            })
            .collect::<Vec<_>>();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect::<Vec<_>>();
        assert_eq!(
            results
                .iter()
                .filter(|result| result.status == ComponentInstanceCreateStatus::Created)
                .count(),
            1
        );
        assert_eq!(manager.list().expect("instances").len(), 1);
        let ids = results
            .iter()
            .map(|result| {
                result
                    .instance
                    .as_ref()
                    .expect("instance")
                    .instance_id
                    .as_str()
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn singleton_scope_is_selected_from_trusted_context() {
        let registry = registry(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let request = request(&registry);
        let first = manager
            .create(&registry, &request, &context("person-01"), &available())
            .expect("first");
        let second = manager
            .create(&registry, &request, &context("person-02"), &available())
            .expect("second person");
        assert_eq!(first.status, ComponentInstanceCreateStatus::Created);
        assert_eq!(second.status, ComponentInstanceCreateStatus::Created);
        assert_ne!(
            first.instance.expect("first record").instance_id,
            second.instance.expect("second record").instance_id
        );
    }

    #[test]
    fn metadata_update_normalizes_label_and_uses_revision_cas() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let created = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-label"),
                &available(),
            )
            .expect("create")
            .instance
            .expect("instance");
        assert_eq!(created.instance_label, None);

        let labeled = manager
            .update_metadata(&created.instance_id, created.revision, Some("  我的日志  "))
            .expect("label");
        assert_eq!(labeled.instance_label.as_deref(), Some("我的日志"));
        assert_eq!(labeled.revision, created.revision + 1);

        let stale = manager
            .update_metadata(&created.instance_id, created.revision, Some("旧写入"))
            .expect_err("stale CAS");
        assert_eq!(
            stale.kind(),
            ComponentInstanceManagerErrorKind::RevisionConflict
        );
        assert_eq!(
            manager.get(&created.instance_id).expect("unchanged"),
            labeled
        );

        let unchanged = manager
            .update_metadata(&labeled.instance_id, labeled.revision, Some("我的日志"))
            .expect("idempotent update");
        assert_eq!(unchanged.revision, labeled.revision);

        let cleared = manager
            .update_metadata(&labeled.instance_id, labeled.revision, Some("   "))
            .expect("blank clears");
        assert_eq!(cleared.instance_label, None);
        assert_eq!(cleared.revision, labeled.revision + 1);
    }

    #[test]
    fn metadata_update_enforces_unicode_and_control_boundaries() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let created = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-label-limits"),
                &available(),
            )
            .expect("create")
            .instance
            .expect("instance");
        let accepted = manager
            .update_metadata(
                &created.instance_id,
                created.revision,
                Some(&"界".repeat(COMPONENT_INSTANCE_LABEL_MAX_CHARS)),
            )
            .expect("96 Unicode code points");
        for invalid in [
            "界".repeat(COMPONENT_INSTANCE_LABEL_MAX_CHARS + 1),
            "bad\nlabel".to_owned(),
        ] {
            let error = manager
                .update_metadata(&accepted.instance_id, accepted.revision, Some(&invalid))
                .expect_err("invalid label");
            assert_eq!(
                error.kind(),
                ComponentInstanceManagerErrorKind::InvalidRequest
            );
        }
        assert_eq!(
            manager.get(&accepted.instance_id).expect("label remains"),
            accepted
        );
    }

    #[test]
    fn resolved_view_title_prefers_instance_label() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let created = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-view-label"),
                &available(),
            )
            .expect("create")
            .instance
            .expect("instance");
        assert_eq!(
            manager
                .resolve_active_view(
                    &created.instance_id,
                    created.revision,
                    "yichen.journal.view.main",
                    None,
                )
                .expect("default view")
                .title,
            "Journal"
        );
        let labeled = manager
            .update_metadata(&created.instance_id, created.revision, Some("晨间日志"))
            .expect("label");
        assert_eq!(
            manager
                .resolve_active_view(
                    &labeled.instance_id,
                    labeled.revision,
                    "yichen.journal.view.main",
                    None,
                )
                .expect("labeled view")
                .title,
            "晨间日志"
        );
    }

    #[test]
    fn limited_and_multi_policies_are_enforced_by_the_backend() {
        let limited_registry = registry(
            ComponentInstancePolicy::Limited { max_instances: 2 },
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let limited_request = request(&limited_registry);
        for _ in 0..2 {
            manager
                .create(
                    &limited_registry,
                    &limited_request,
                    &context("person-01"),
                    &available(),
                )
                .expect("within limit");
        }
        assert_eq!(
            manager
                .create(
                    &limited_registry,
                    &limited_request,
                    &context("person-01"),
                    &available(),
                )
                .expect_err("over limit")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );

        let multi_registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let multi_manager = ComponentInstanceManager::default();
        let multi_request = request(&multi_registry);
        let first = multi_manager
            .create(
                &multi_registry,
                &multi_request,
                &context("person-01"),
                &available(),
            )
            .expect("multi first");
        let second = multi_manager
            .create(
                &multi_registry,
                &multi_request,
                &context("person-01"),
                &available(),
            )
            .expect("multi second");
        assert_ne!(
            first.instance.expect("first").instance_id,
            second.instance.expect("second").instance_id
        );
    }

    #[test]
    fn transient_instances_count_toward_capacity_but_persist_only_after_promotion() {
        let registry = registry(
            ComponentInstancePolicy::Limited { max_instances: 1 },
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let request = request(&registry);
        let transient = manager
            .create_transient(
                &registry,
                &request,
                &context("person-transient"),
                &available(),
                "resource-use-test",
            )
            .expect("create transient")
            .instance
            .expect("transient instance");

        assert!(manager.is_transient(&transient.instance_id).expect("kind"));
        assert!(
            manager
                .persistence_records_for_person("person-transient")
                .expect("persistence projection")
                .is_empty()
        );
        assert_eq!(
            manager
                .create(
                    &registry,
                    &request,
                    &context("person-transient"),
                    &available(),
                )
                .expect_err("transient still owns capacity")
                .kind(),
            ComponentInstanceManagerErrorKind::InstanceLimitReached
        );

        let transaction_snapshot = manager
            .snapshot_person("person-transient")
            .expect("transaction snapshot");
        assert!(
            manager
                .promote_reserved(&transient.instance_id, "resource-use-test")
                .expect("promote")
        );
        assert!(!manager.is_transient(&transient.instance_id).expect("kind"));
        assert_eq!(
            manager
                .persistence_records_for_person("person-transient")
                .expect("persistence projection")
                .len(),
            1
        );
        manager
            .restore_person_snapshot("person-transient", transaction_snapshot)
            .expect("rollback preserves private persistence kind");
        assert!(manager.is_transient(&transient.instance_id).expect("kind"));
        assert!(
            manager
                .persistence_records_for_person("person-transient")
                .expect("rolled back persistence projection")
                .is_empty()
        );
        assert!(
            manager
                .promote_reserved(&transient.instance_id, "resource-use-test")
                .expect("promote after rollback")
        );
        assert!(
            !manager
                .promote_reserved(&transient.instance_id, "resource-use-test")
                .expect("idempotent promotion")
        );
    }

    #[test]
    fn required_dependency_blocks_creation_without_creating_a_fake_instance() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let result = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-01"),
                &ComponentDependencyInventory::default(),
            )
            .expect("blocked result");
        assert_eq!(
            result.status,
            ComponentInstanceCreateStatus::BlockedDependency
        );
        assert!(result.instance.is_none());
        assert!(manager.list().expect("instances").is_empty());
    }

    #[test]
    fn optional_dependency_only_degrades_the_created_instance() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Optional,
        );
        let manager = ComponentInstanceManager::default();
        let result = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-01"),
                &ComponentDependencyInventory::default(),
            )
            .expect("optional dependency");
        assert_eq!(result.status, ComponentInstanceCreateStatus::Created);
        assert!(result.dependencies.ready);
        assert_eq!(result.dependencies.issues.len(), 1);
        assert_eq!(
            result.instance.expect("instance").state,
            ComponentInstanceState::Active
        );
    }

    #[test]
    fn optional_network_features_allow_core_creation_without_advertising_availability() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![media_candidate()])
            .expect("media registry");
        let manager = ComponentInstanceManager::default();
        let inventory = media_inventory(true, "0.1.0", &["music.playback", "music.source.local"]);
        let result = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-01"),
                &inventory,
            )
            .expect("local core is usable");
        assert_eq!(result.status, ComponentInstanceCreateStatus::Created);
        assert_eq!(
            result.instance.expect("instance").state,
            ComponentInstanceState::Active
        );
        assert!(result.dependencies.ready);
        assert_eq!(result.dependencies.issues.len(), 1);
        let issue = &result.dependencies.issues[0];
        assert_eq!(issue.requirement, ComponentDependencyRequirement::Optional);
        assert_eq!(issue.issue, ComponentDependencyIssueKind::MissingFeature);
        assert_eq!(issue.missing_feature_slices, vec!["music.source.network"]);
        assert_eq!(
            inventory
                .entries
                .values()
                .next()
                .expect("availability")
                .feature_slices,
            vec!["music.playback", "music.source.local"]
        );

        let complete = media_inventory(
            true,
            "0.1.0",
            &[
                "music.playback",
                "music.source.local",
                "music.source.network",
            ],
        )
        .resolve(&media_candidate().manifest)
        .expect("fully bound media");
        assert!(complete.ready);
        assert!(complete.issues.is_empty());
    }

    #[test]
    fn missing_core_takes_precedence_over_optional_slices_and_blocks_creation() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![media_candidate()])
            .expect("media registry");
        let manager = ComponentInstanceManager::default();
        for slices in [&[][..], &["music.source.network"][..]] {
            let result = manager
                .create(
                    &registry,
                    &request(&registry),
                    &context("person-01"),
                    &media_inventory(true, "0.1.0", slices),
                )
                .expect("blocked media");
            assert_eq!(
                result.status,
                ComponentInstanceCreateStatus::BlockedDependency
            );
            assert!(result.instance.is_none());
            assert!(!result.dependencies.ready);
            assert_eq!(result.dependencies.issues.len(), 1);
            let issue = &result.dependencies.issues[0];
            assert_eq!(issue.requirement, ComponentDependencyRequirement::Required);
            assert_eq!(issue.issue, ComponentDependencyIssueKind::MissingFeature);
            assert_eq!(
                issue.missing_feature_slices,
                vec!["music.playback", "music.source.local"]
            );
        }
        assert!(manager.list().expect("no fake instances").is_empty());
    }

    #[test]
    fn optional_slices_do_not_weaken_package_presence_enabled_or_version_requirements() {
        for requirement in [
            ComponentDependencyRequirement::Required,
            ComponentDependencyRequirement::Optional,
        ] {
            let mut manifest = media_candidate().manifest;
            manifest.dependencies[0].requirement = requirement;
            for (inventory, expected_issue) in [
                (
                    ComponentDependencyInventory::default(),
                    ComponentDependencyIssueKind::Missing,
                ),
                (
                    media_inventory(false, "0.1.0", &["music.playback", "music.source.local"]),
                    ComponentDependencyIssueKind::Disabled,
                ),
                (
                    media_inventory(true, "1.0.0", &["music.playback", "music.source.local"]),
                    ComponentDependencyIssueKind::VersionMismatch,
                ),
                (
                    media_inventory(true, "0.1.0", &[]),
                    ComponentDependencyIssueKind::MissingFeature,
                ),
            ] {
                let resolution = inventory
                    .resolve(&manifest)
                    .expect("original package semantics");
                assert_eq!(
                    resolution.ready,
                    requirement == ComponentDependencyRequirement::Optional
                );
                assert_eq!(resolution.issues.len(), 1);
                assert_eq!(resolution.issues[0].requirement, requirement);
                assert_eq!(resolution.issues[0].issue, expected_issue);
            }
        }
    }

    #[test]
    fn optional_availability_changes_do_not_recreate_or_block_an_active_core_instance() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![media_candidate()])
            .expect("media registry");
        let manager = ComponentInstanceManager::default();
        let local = media_inventory(true, "0.1.0", &["music.playback", "music.source.local"]);
        let full = media_inventory(
            true,
            "0.1.0",
            &[
                "music.playback",
                "music.source.local",
                "music.source.network",
            ],
        );
        let created = manager
            .create(&registry, &request(&registry), &context("person-01"), &full)
            .expect("create")
            .instance
            .expect("record");
        assert!(
            manager
                .reconcile(&registry, &local)
                .expect("optional degradation")
                .is_empty()
        );
        let unchanged = manager.get(&created.instance_id).expect("same record");
        assert_eq!(unchanged.state, ComponentInstanceState::Active);
        assert_eq!(unchanged.revision, created.revision);
        let blocked = manager
            .reconcile(&registry, &media_inventory(true, "0.1.0", &[]))
            .expect("core removal blocks");
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].state, ComponentInstanceState::BlockedDependency);
        let recovered = manager.reconcile(&registry, &local).expect("core recovery");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].instance_id, created.instance_id);
        assert_eq!(recovered[0].state, ComponentInstanceState::Active);
    }

    #[test]
    fn existing_instance_blocks_and_recovers_without_recreation() {
        let registry = registry(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let created = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-01"),
                &available(),
            )
            .expect("create")
            .instance
            .expect("record");
        let blocked = manager
            .reconcile(&registry, &ComponentDependencyInventory::default())
            .expect("block");
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].state, ComponentInstanceState::BlockedDependency);
        let recovered = manager.reconcile(&registry, &available()).expect("recover");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].state, ComponentInstanceState::Active);
        assert_eq!(recovered[0].instance_id, created.instance_id);
    }

    #[test]
    fn destroy_requires_pending_state_and_revision_match() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let created = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-01"),
                &available(),
            )
            .expect("create")
            .instance
            .expect("record");
        assert_eq!(
            manager
                .commit_destroy(&created.instance_id, created.revision)
                .expect_err("must prepare")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidTransition
        );
        let pending = manager
            .mark_pending_destroy(&created.instance_id, created.revision)
            .expect("pending");
        assert_eq!(
            manager
                .mark_pending_destroy(&pending.instance_id, pending.revision)
                .expect_err("already pending")
                .kind(),
            ComponentInstanceManagerErrorKind::InvalidTransition
        );
        assert_eq!(
            manager
                .commit_destroy(&pending.instance_id, created.revision)
                .expect_err("stale revision")
                .kind(),
            ComponentInstanceManagerErrorKind::RevisionConflict
        );
        let destroyed = manager
            .commit_destroy(&pending.instance_id, pending.revision)
            .expect("destroy");
        assert_eq!(destroyed.state, ComponentInstanceState::Destroyed);
    }

    #[test]
    fn remove_person_is_scoped_and_releases_cardinality() {
        let registry = registry(
            ComponentInstancePolicy::Singleton,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let request = request(&registry);
        let first = manager
            .create(&registry, &request, &context("person-01"), &available())
            .expect("first person")
            .instance
            .expect("first record");
        let second = manager
            .create(&registry, &request, &context("person-02"), &available())
            .expect("second person")
            .instance
            .expect("second record");

        assert_eq!(
            manager.remove_person("person-01").expect("remove person"),
            vec![first.instance_id.clone()]
        );
        assert_eq!(
            manager
                .list()
                .expect("remaining instances")
                .into_iter()
                .map(|record| record.instance_id)
                .collect::<Vec<_>>(),
            vec![second.instance_id]
        );
        assert_eq!(
            manager
                .create(&registry, &request, &context("person-01"), &available())
                .expect("person can create after clear")
                .status,
            ComponentInstanceCreateStatus::Created
        );
    }

    #[test]
    fn persisted_lifecycle_restores_active_suspended_and_repairable_blocked_records() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let source = ComponentInstanceManager::default();
        let request = request(&registry);
        let ctx = context("person-restore");
        let active = source
            .create(&registry, &request, &ctx, &available())
            .expect("active")
            .instance
            .expect("active record");
        let suspended_created = source
            .create(&registry, &request, &ctx, &available())
            .expect("suspended")
            .instance
            .expect("suspended record");
        source
            .suspend(&suspended_created.instance_id, suspended_created.revision)
            .expect("suspend");
        let records = source
            .persistence_records_for_person(&ctx.person_id)
            .expect("snapshot");

        let restored = ComponentInstanceManager::default();
        let report = restored
            .restore_person(&registry, records.clone(), &ctx, &available())
            .expect("restore ready");
        assert!(report.rejected.is_empty());
        assert_eq!(report.restored.len(), 2);
        assert_eq!(
            restored
                .get(&active.instance_id)
                .expect("active restored")
                .state,
            ComponentInstanceState::Active
        );
        assert_eq!(
            restored
                .get(&suspended_created.instance_id)
                .expect("suspended restored")
                .state,
            ComponentInstanceState::Suspended
        );

        let blocked = ComponentInstanceManager::default();
        let blocked_report = blocked
            .restore_person(
                &registry,
                records,
                &ctx,
                &ComponentDependencyInventory::default(),
            )
            .expect("restore blocked");
        assert!(blocked_report.rejected.is_empty());
        assert!(
            blocked_report
                .restored
                .iter()
                .all(|record| record.state == ComponentInstanceState::BlockedDependency)
        );
        assert!(
            blocked
                .persistence_records_for_person(&ctx.person_id)
                .expect("blocked intent")
                .iter()
                .all(|persisted| matches!(
                    persisted.desired_state,
                    ComponentInstanceState::Active | ComponentInstanceState::Suspended
                ))
        );
    }

    #[test]
    fn persisted_same_registration_refreshes_release_in_both_directions() {
        let initial = trusted_local_candidate();
        let component_id = initial.manifest.component_id.clone();
        let view_id = initial.manifest.views[0].view_id.clone();
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![initial])
            .expect("initial release");
        let manager = ComponentInstanceManager::default();
        let ctx = context("person-release-refresh");
        let created = manager
            .create(
                &registry,
                &ComponentInstanceCreateRequest {
                    catalog: registry.snapshot().expect("catalog").catalog,
                    component_id: component_id.clone(),
                },
                &ctx,
                &available(),
            )
            .expect("create original instance")
            .instance
            .expect("record");
        let mut expected = manager
            .update_metadata(&created.instance_id, created.revision, Some("Kept label"))
            .expect("label");
        let mut persisted = manager
            .persistence_records_for_person(&ctx.person_id)
            .expect("original metadata");

        for (version, package_hash) in [("1.2.0", "b"), ("0.8.0", "c")] {
            let mut replacement = trusted_local_candidate();
            replacement.manifest.component_version = version.to_owned();
            replacement.manifest.views[0].component_version_requirement = format!("={version}");
            if let ComponentRegistrationSource::TrustedLocal {
                package_hash: hash, ..
            } = &mut replacement.source
            {
                *hash = package_hash.repeat(64);
            }
            registry
                .replace_all(vec![replacement])
                .expect("same installation can replace its release");
            let report = manager
                .restore_person(&registry, persisted, &ctx, &available())
                .expect("load current trusted release");
            expected.component_version = version.to_owned();
            expected.revision += 1;
            assert!(report.rejected.is_empty());
            assert_eq!(report.restored, vec![expected.clone()]);
            let view = manager
                .resolve_active_view(&created.instance_id, expected.revision, &view_id, None)
                .expect("current release view");
            assert_eq!(view.record, expected);
            assert_eq!(
                view.view.component_version_requirement,
                format!("={version}")
            );
            assert_eq!(view.title, "Kept label");
            let reused = manager
                .create(
                    &registry,
                    &ComponentInstanceCreateRequest {
                        catalog: registry.snapshot().expect("current catalog").catalog,
                        component_id: component_id.clone(),
                    },
                    &ctx,
                    &available(),
                )
                .expect("normal singleton reuse");
            assert_eq!(reused.status, ComponentInstanceCreateStatus::Existing);
            assert_eq!(reused.instance, Some(expected.clone()));
            persisted = manager
                .persistence_records_for_person(&ctx.person_id)
                .expect("refreshed metadata");
            assert_eq!(
                persisted,
                vec![ComponentInstancePersistenceRecord {
                    record: expected.clone(),
                    desired_state: ComponentInstanceState::Active,
                }]
            );
        }
    }

    #[test]
    fn persisted_release_refresh_preserves_record_context_and_catalog_checks() {
        let mut registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let source = ComponentInstanceManager::default();
        let ctx = context("person-release-validation");
        source
            .create(&registry, &request(&registry), &ctx, &available())
            .expect("original instance");
        let persisted = source
            .persistence_records_for_person(&ctx.person_id)
            .expect("original metadata")
            .pop()
            .expect("record");
        let mut replacement = candidate(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        replacement.manifest.component_version = "1.1.0".to_owned();
        registry
            .replace_all(vec![replacement])
            .expect("current release");
        let cases: &[(
            fn(&mut ComponentInstanceRecord),
            ComponentInstanceRestoreRejectionReason,
        )] = &[
            (
                |record| record.component_id = "yichen.other".to_owned(),
                ComponentInstanceRestoreRejectionReason::ComponentUnavailable,
            ),
            (
                |record| record.person_id = "person-other".to_owned(),
                ComponentInstanceRestoreRejectionReason::ContextMismatch,
            ),
            (
                |record| record.workspace_id = "workspace-other".to_owned(),
                ComponentInstanceRestoreRejectionReason::ContextMismatch,
            ),
            (
                |record| record.desktop_session_id = "desktop-other".to_owned(),
                ComponentInstanceRestoreRejectionReason::ContextMismatch,
            ),
            (
                |record| record.instance_id.clear(),
                ComponentInstanceRestoreRejectionReason::InvalidRecord,
            ),
            (
                |record| record.contract_version += 1,
                ComponentInstanceRestoreRejectionReason::InvalidRecord,
            ),
            (
                |record| record.component_version.clear(),
                ComponentInstanceRestoreRejectionReason::InvalidRecord,
            ),
        ];
        for &(mutate, reason) in cases {
            let mut invalid = persisted.clone();
            mutate(&mut invalid.record);
            let manager = ComponentInstanceManager::default();
            let report = manager
                .restore_person(&registry, vec![invalid], &ctx, &available())
                .expect("reject invalid metadata without accepting code");
            assert!(report.restored.is_empty());
            assert_eq!(report.rejected.len(), 1);
            assert_eq!(report.rejected[0].reason, reason);
            assert!(manager.list().expect("no restored instance").is_empty());
        }
        let manager = ComponentInstanceManager::default();
        let report = manager
            .restore_person(
                &ComponentRegistry::default(),
                vec![persisted],
                &ctx,
                &available(),
            )
            .expect("missing trusted catalog does not load unknown code");
        assert!(report.restored.is_empty());
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(
            report.rejected[0].reason,
            ComponentInstanceRestoreRejectionReason::ComponentUnavailable
        );
        assert!(manager.list().expect("no fallback instance").is_empty());
    }

    #[test]
    fn persisted_release_refresh_cannot_replace_registered_installation_or_provider() {
        let registration = trusted_local_candidate();
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![registration.clone()])
            .expect("registered installation");
        let original_catalog = registry.snapshot().expect("original catalog");
        let manager = ComponentInstanceManager::default();
        let ctx = context("person-registration-owner");
        let created = manager
            .create(
                &registry,
                &ComponentInstanceCreateRequest {
                    catalog: original_catalog.catalog.clone(),
                    component_id: registration.manifest.component_id.clone(),
                },
                &ctx,
                &available(),
            )
            .expect("original instance")
            .instance
            .expect("record");
        let persisted = manager
            .persistence_records_for_person(&ctx.person_id)
            .expect("original metadata");
        for change_installation in [true, false] {
            let mut impostor = registration.clone();
            impostor.manifest.component_version = "1.1.0".to_owned();
            if let ComponentRegistrationSource::TrustedLocal {
                installation_id,
                provider_id,
                ..
            } = &mut impostor.source
            {
                if change_installation {
                    *installation_id = "install-impostor".to_owned();
                } else {
                    *provider_id = "provider.impostor".to_owned();
                    impostor.manifest.provider_id = provider_id.clone();
                }
            }
            assert_eq!(
                registry
                    .replace_all(vec![impostor])
                    .expect_err("same component ID is not registration authority")
                    .kind(),
                ComponentRegistryErrorKind::OwnershipChanged
            );
            assert_eq!(
                registry.snapshot().expect("unchanged catalog"),
                original_catalog
            );
        }
        let report = manager
            .restore_person(&registry, persisted, &ctx, &available())
            .expect("only original trusted registration remains available");
        assert!(report.rejected.is_empty());
        assert_eq!(report.restored, vec![created]);
    }

    #[test]
    fn persisted_release_refresh_failure_keeps_quota_and_snapshot_rollback_atomic() {
        let mut registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let manager = ComponentInstanceManager::default();
        let ctx = context("person-release-rollback");
        let created = manager
            .create(&registry, &request(&registry), &ctx, &available())
            .expect("original instance")
            .instance
            .expect("record");
        let other = manager
            .create(
                &registry,
                &request(&registry),
                &context("person-unaffected"),
                &available(),
            )
            .expect("another person")
            .instance
            .expect("other record");
        let original = manager
            .persistence_records_for_person(&ctx.person_id)
            .expect("original metadata");
        let before = manager
            .snapshot_person(&ctx.person_id)
            .expect("rollback snapshot");
        let mut exhausted = original[0].clone();
        exhausted.record.instance_id = "instance-release-exhausted".to_owned();
        exhausted.record.revision = u64::MAX;
        exhausted.record.created_at_unix_ms = 1;
        let mut over_limit = original[0].clone();
        over_limit.record.instance_id = "instance-release-over-limit".to_owned();
        over_limit.record.created_at_unix_ms += 1;
        let mut replacement = candidate(
            ComponentInstancePolicy::Limited { max_instances: 1 },
            ComponentDependencyRequirement::Required,
        );
        replacement.manifest.component_version = "1.1.0".to_owned();
        replacement.manifest.views[0].component_version_requirement = "=1.1.0".to_owned();
        registry
            .replace_all(vec![replacement])
            .expect("current release");
        let report = manager
            .restore_person(
                &registry,
                vec![over_limit.clone(), original[0].clone(), exhausted.clone()],
                &ctx,
                &available(),
            )
            .expect("isolate release refresh failures");
        let mut expected = created.clone();
        expected.component_version = "1.1.0".to_owned();
        expected.revision += 1;
        assert_eq!(report.restored, vec![expected.clone()]);
        assert_eq!(
            manager
                .get(&created.instance_id)
                .expect("refreshed instance"),
            expected
        );
        assert_eq!(report.rejected.len(), 2);
        assert!(report.rejected.iter().any(|rejection| {
            rejection.instance_id.as_ref() == Some(&exhausted.record.instance_id)
                && rejection.reason == ComponentInstanceRestoreRejectionReason::RevisionExhausted
        }));
        assert!(report.rejected.iter().any(|rejection| {
            rejection.instance_id.as_ref() == Some(&over_limit.record.instance_id)
                && rejection.reason == ComponentInstanceRestoreRejectionReason::InstanceLimitReached
        }));
        assert!(manager.get(&exhausted.record.instance_id).is_err());
        assert_eq!(
            manager
                .get(&other.instance_id)
                .expect("other person unchanged"),
            other
        );
        manager
            .restore_person_snapshot(&ctx.person_id, before)
            .expect("host rollback restores original metadata and manifest");
        assert_eq!(
            manager
                .persistence_records_for_person(&ctx.person_id)
                .expect("rolled back metadata"),
            original
        );
        let original_view = manager
            .resolve_active_view(
                &created.instance_id,
                created.revision,
                "yichen.journal.view.main",
                None,
            )
            .expect("original managed manifest restored");
        assert_eq!(original_view.view.component_version_requirement, "^1.0");
        assert_eq!(
            manager
                .get(&other.instance_id)
                .expect("other person retained"),
            other
        );
    }

    #[test]
    fn pending_destroy_is_rejected_and_cardinality_keeps_the_oldest_record() {
        let registry = registry(
            ComponentInstancePolicy::Limited { max_instances: 1 },
            ComponentDependencyRequirement::Required,
        );
        let ctx = context("person-bounded-restore");
        let first = ComponentInstanceRecord {
            contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: "instance-oldest".to_owned(),
            component_id: "yichen.journal".to_owned(),
            component_version: "1.0.0".to_owned(),
            person_id: ctx.person_id.clone(),
            workspace_id: ctx.workspace_id.clone(),
            desktop_session_id: ctx.desktop_session_id.clone(),
            instance_label: None,
            state: ComponentInstanceState::Active,
            revision: 1,
            created_at_unix_ms: 10,
        };
        let mut second = first.clone();
        second.instance_id = "instance-newer".to_owned();
        second.created_at_unix_ms = 20;
        let mut pending = first.clone();
        pending.instance_id = "instance-pending".to_owned();
        pending.created_at_unix_ms = 30;
        pending.state = ComponentInstanceState::PendingDestroy;
        let manager = ComponentInstanceManager::default();
        let report = manager
            .restore_person(
                &registry,
                vec![
                    ComponentInstancePersistenceRecord {
                        record: second,
                        desired_state: ComponentInstanceState::Active,
                    },
                    ComponentInstancePersistenceRecord {
                        record: pending,
                        desired_state: ComponentInstanceState::Active,
                    },
                    ComponentInstancePersistenceRecord {
                        record: first.clone(),
                        desired_state: ComponentInstanceState::Active,
                    },
                ],
                &ctx,
                &available(),
            )
            .expect("restore");
        assert_eq!(report.restored, vec![first]);
        assert!(report.rejected.iter().any(|rejection| {
            rejection.reason == ComponentInstanceRestoreRejectionReason::TerminalLifecycle
        }));
        assert!(report.rejected.iter().any(|rejection| {
            rejection.reason == ComponentInstanceRestoreRejectionReason::InstanceLimitReached
        }));
    }

    #[test]
    fn one_revision_exhausted_record_does_not_block_other_restores() {
        let registry = registry(
            ComponentInstancePolicy::Multi,
            ComponentDependencyRequirement::Required,
        );
        let ctx = context("person-isolated-restore");
        let exhausted = ComponentInstanceRecord {
            contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: "instance-exhausted".to_owned(),
            component_id: "yichen.journal".to_owned(),
            component_version: "1.0.0".to_owned(),
            person_id: ctx.person_id.clone(),
            workspace_id: ctx.workspace_id.clone(),
            desktop_session_id: ctx.desktop_session_id.clone(),
            instance_label: None,
            state: ComponentInstanceState::BlockedDependency,
            revision: u64::MAX,
            created_at_unix_ms: 10,
        };
        let mut healthy = exhausted.clone();
        healthy.instance_id = "instance-healthy".to_owned();
        healthy.state = ComponentInstanceState::Active;
        healthy.revision = 1;
        healthy.created_at_unix_ms = 20;
        let manager = ComponentInstanceManager::default();

        let report = manager
            .restore_person(
                &registry,
                vec![
                    ComponentInstancePersistenceRecord {
                        record: exhausted.clone(),
                        desired_state: ComponentInstanceState::Active,
                    },
                    ComponentInstancePersistenceRecord {
                        record: healthy.clone(),
                        desired_state: ComponentInstanceState::Active,
                    },
                ],
                &ctx,
                &available(),
            )
            .expect("record failures are isolated");

        assert_eq!(report.restored, vec![healthy]);
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(
            report.rejected[0].reason,
            ComponentInstanceRestoreRejectionReason::RevisionExhausted
        );
        assert!(manager.get(&exhausted.instance_id).is_err());
    }
}
