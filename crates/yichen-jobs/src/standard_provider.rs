use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use yichen_contracts::{
    STANDARD_TASK_MAX_PAGE, STANDARD_TASK_PROJECTION_VERSION, StandardTaskAction,
    StandardTaskControlRequest, StandardTaskListRequest, StandardTaskListResult,
    StandardTaskProjection, StandardTaskProviderReadStatus, StandardTaskReference,
    StandardTaskTypeDeclaration, validate_standard_task_types,
};

const MAX_PROVIDERS: usize = 256;

/// The native entry must authenticate this scope before and after a call.
/// It is routing context, never a grant to submit tasks or run tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTaskOwnerScope {
    pub principal_id: String,
    pub workspace_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandardTaskProviderRegistration {
    pub provider_id: String,
    pub display_name: String,
    pub task_types: Vec<StandardTaskTypeDeclaration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandardTaskProviderError {
    InvalidRequest,
    InvalidDeclaration,
    DuplicateProvider,
    AdapterUnavailable,
    RegistryUnavailable,
    ProviderUnavailable,
    InvalidProjection,
    TaskNotFound,
    ActionUnavailable,
    OwnerDenied,
    OwnerBusy,
    OwnerNotReady,
    OwnerUnavailable,
    RevisionConflict,
    ReceiptUnavailable,
}

impl StandardTaskProviderError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "standard_task.request_invalid",
            Self::InvalidDeclaration => "standard_task.declaration_invalid",
            Self::DuplicateProvider => "standard_task.provider_duplicate",
            Self::AdapterUnavailable => "standard_task.adapter_unavailable",
            Self::RegistryUnavailable => "standard_task.registry_unavailable",
            Self::ProviderUnavailable => "standard_task.provider_unavailable",
            Self::InvalidProjection => "standard_task.projection_invalid",
            Self::TaskNotFound => "standard_task.not_found",
            Self::ActionUnavailable => "standard_task.action_unavailable",
            Self::OwnerDenied => "standard_task.owner_denied",
            Self::OwnerBusy => "standard_task.owner_busy",
            Self::OwnerNotReady => "standard_task.owner_not_ready",
            Self::OwnerUnavailable => "standard_task.owner_unavailable",
            Self::RevisionConflict => "standard_task.revision_conflict",
            Self::ReceiptUnavailable => "standard_task.receipt_unavailable",
        }
    }
}

pub struct StandardTaskProviderPage {
    pub tasks: Vec<StandardTaskProjection>,
    pub has_more: bool,
}

/// Implementations read and control the original owner on every call.
/// Registry removal must not remove tasks, receipts or execution authority.
pub trait StandardTaskOwnerAdapter: Send + Sync + 'static {
    fn supported_actions(&self) -> &[StandardTaskAction];

    fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        provider: &StandardTaskProviderRegistration,
        request: &StandardTaskListRequest,
    ) -> Result<StandardTaskProviderPage, StandardTaskProviderError>;

    fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError>;

    fn control(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError>;

    fn read_receipt(
        &self,
        _scope: &LocalTaskOwnerScope,
        _reference: &StandardTaskReference,
    ) -> Result<serde_json::Value, StandardTaskProviderError> {
        Err(StandardTaskProviderError::ReceiptUnavailable)
    }
}

#[derive(Default)]
struct RegistryData {
    adapters: BTreeMap<String, Arc<dyn StandardTaskOwnerAdapter>>,
    providers: BTreeMap<String, StandardTaskProviderRegistration>,
}

/// RAM declarations and trusted callbacks only; no task state or second queue.
#[derive(Default)]
pub struct StandardTaskProviderRegistry {
    data: RwLock<RegistryData>,
}

impl StandardTaskProviderRegistry {
    pub fn install_adapter(
        &self,
        adapter_id: &str,
        adapter: Arc<dyn StandardTaskOwnerAdapter>,
    ) -> Result<(), StandardTaskProviderError> {
        StandardTaskTypeDeclaration {
            type_id: "native.validation".to_owned(),
            type_version: 1,
            owner_adapter: adapter_id.to_owned(),
            display_name: "native".to_owned(),
            actions: adapter.supported_actions().to_vec(),
        }
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidDeclaration)?;
        let mut data = self
            .data
            .write()
            .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?;
        if data.adapters.contains_key(adapter_id) {
            return Err(StandardTaskProviderError::DuplicateProvider);
        }
        data.adapters.insert(adapter_id.to_owned(), adapter);
        Ok(())
    }

    pub fn uninstall_adapter(&self, adapter_id: &str) -> Result<(), StandardTaskProviderError> {
        self.data
            .write()
            .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?
            .adapters
            .remove(adapter_id);
        Ok(())
    }

    /// Probe a legal source declaration without registering it or calling its owner.
    pub fn validate_registration(
        &self,
        registration: &StandardTaskProviderRegistration,
    ) -> Result<(), StandardTaskProviderError> {
        let data = self
            .data
            .read()
            .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?;
        validate_registration(registration, &data.adapters)
    }

    /// Called by the legal component/module registries, not by manifest IPC.
    /// Validate the whole replacement before changing any registration.
    pub fn replace_providers(
        &self,
        registrations: Vec<StandardTaskProviderRegistration>,
    ) -> Result<(), StandardTaskProviderError> {
        if registrations.len() > MAX_PROVIDERS {
            return Err(StandardTaskProviderError::InvalidDeclaration);
        }
        let mut data = self
            .data
            .write()
            .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?;
        let mut next = BTreeMap::new();
        for registration in registrations {
            validate_registration(&registration, &data.adapters)?;
            if next
                .insert(registration.provider_id.clone(), registration)
                .is_some()
            {
                return Err(StandardTaskProviderError::DuplicateProvider);
            }
        }
        data.providers = next;
        Ok(())
    }

    pub fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskListRequest,
    ) -> Result<StandardTaskListResult, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        let (providers, adapters) = {
            let data = self
                .data
                .read()
                .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?;
            if request
                .provider_id
                .as_ref()
                .is_some_and(|id| !data.providers.contains_key(id))
            {
                return Err(StandardTaskProviderError::ProviderUnavailable);
            }
            (
                data.providers
                    .values()
                    .filter(|provider| {
                        request
                            .provider_id
                            .as_ref()
                            .is_none_or(|id| id == &provider.provider_id)
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
                data.adapters.clone(),
            )
        };
        let mut tasks = Vec::new();
        let mut statuses = Vec::new();
        let mut refs = BTreeSet::new();
        for provider in providers {
            if request.type_id.as_ref().is_some_and(|id| {
                !provider
                    .task_types
                    .iter()
                    .any(|declaration| &declaration.type_id == id)
            }) {
                continue;
            }
            let mut status = StandardTaskProviderReadStatus {
                provider_id: provider.provider_id.clone(),
                display_name: provider.display_name.clone(),
                task_types: provider.task_types.clone(),
                available: true,
                has_more: false,
                error_code: None,
            };
            let mut source_tasks = Vec::new();
            for adapter_id in provider
                .task_types
                .iter()
                .map(|item| &item.owner_adapter)
                .collect::<BTreeSet<_>>()
            {
                let page = adapters
                    .get(adapter_id)
                    .ok_or(StandardTaskProviderError::AdapterUnavailable)
                    .and_then(|adapter| adapter.list(scope, &provider, request));
                match page {
                    Ok(page)
                        if page.tasks.len() <= STANDARD_TASK_MAX_PAGE as usize
                            && page.tasks.iter().all(|task| {
                                validate_projection(scope, &provider, adapter_id, task).is_ok()
                            }) =>
                    {
                        status.has_more |= page.has_more;
                        source_tasks.extend(
                            page.tasks
                                .into_iter()
                                .map(|task| (adapter_id.clone(), task)),
                        );
                    }
                    result => {
                        let error = result
                            .err()
                            .unwrap_or(StandardTaskProviderError::InvalidProjection);
                        status.available = false;
                        status.error_code = Some(error.code().to_owned());
                        source_tasks.clear();
                        break;
                    }
                }
            }
            for (adapter_id, task) in source_tasks {
                if request
                    .type_id
                    .as_ref()
                    .is_some_and(|id| id != &task.type_id)
                {
                    continue;
                }
                if !refs.insert((adapter_id, task.task_ref.clone())) {
                    continue;
                }
                if tasks.len() >= request.limit as usize {
                    status.has_more = true;
                } else {
                    tasks.push(task);
                }
            }
            statuses.push(status);
        }
        tasks.sort_by(|left, right| {
            (right.created_at_unix_ms, &right.task_ref)
                .cmp(&(left.created_at_unix_ms, &left.task_ref))
        });
        Ok(StandardTaskListResult {
            schema_version: STANDARD_TASK_PROJECTION_VERSION,
            tasks,
            providers: statuses,
        })
    }

    pub fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        reference
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        let (provider, declaration, adapter) = self.resolve(reference)?;
        let task = adapter.get(scope, reference)?;
        validate_projection(scope, &provider, &declaration.owner_adapter, &task)?;
        if task.task_ref != reference.task_ref
            || task.type_id != reference.type_id
            || task.owner_locator != reference.owner_locator
        {
            return Err(StandardTaskProviderError::InvalidProjection);
        }
        Ok(task)
    }

    pub fn control(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        let (provider, declaration, adapter) = self.resolve(&request.reference)?;
        if !declaration.actions.contains(&request.action) {
            return Err(StandardTaskProviderError::ActionUnavailable);
        }
        let current = self.get(scope, &request.reference)?;
        if current.revision != request.expected_revision {
            return Err(StandardTaskProviderError::RevisionConflict);
        }
        if !current.available_actions.contains(&request.action) {
            return Err(StandardTaskProviderError::ActionUnavailable);
        }
        let task = adapter.control(scope, request)?;
        validate_projection(scope, &provider, &declaration.owner_adapter, &task)?;
        if task.task_ref != request.reference.task_ref
            || task.type_id != request.reference.type_id
            || task.owner_locator != request.reference.owner_locator
        {
            return Err(StandardTaskProviderError::InvalidProjection);
        }
        Ok(task)
    }

    pub fn read_receipt(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<serde_json::Value, StandardTaskProviderError> {
        let current = self.get(scope, reference)?;
        if current.receipt.is_none() {
            return Err(StandardTaskProviderError::ReceiptUnavailable);
        }
        let (_, _, adapter) = self.resolve(reference)?;
        adapter.read_receipt(scope, reference)
    }

    fn resolve(
        &self,
        reference: &StandardTaskReference,
    ) -> Result<
        (
            StandardTaskProviderRegistration,
            StandardTaskTypeDeclaration,
            Arc<dyn StandardTaskOwnerAdapter>,
        ),
        StandardTaskProviderError,
    > {
        let data = self
            .data
            .read()
            .map_err(|_| StandardTaskProviderError::RegistryUnavailable)?;
        let provider = data
            .providers
            .get(&reference.provider_id)
            .ok_or(StandardTaskProviderError::ProviderUnavailable)?;
        let declaration = provider
            .task_types
            .iter()
            .find(|item| item.type_id == reference.type_id)
            .ok_or(StandardTaskProviderError::InvalidRequest)?;
        let adapter = data
            .adapters
            .get(&declaration.owner_adapter)
            .ok_or(StandardTaskProviderError::AdapterUnavailable)?;
        Ok((provider.clone(), declaration.clone(), Arc::clone(adapter)))
    }
}

fn validate_registration(
    registration: &StandardTaskProviderRegistration,
    adapters: &BTreeMap<String, Arc<dyn StandardTaskOwnerAdapter>>,
) -> Result<(), StandardTaskProviderError> {
    if registration.display_name.is_empty()
        || registration.display_name.len() > 256
        || registration.display_name.chars().any(char::is_control)
        || registration.task_types.is_empty()
    {
        return Err(StandardTaskProviderError::InvalidDeclaration);
    }
    validate_standard_task_types(&registration.provider_id, &registration.task_types)
        .map_err(|_| StandardTaskProviderError::InvalidDeclaration)?;
    for declaration in &registration.task_types {
        let adapter = adapters
            .get(&declaration.owner_adapter)
            .ok_or(StandardTaskProviderError::AdapterUnavailable)?;
        if declaration
            .actions
            .iter()
            .any(|action| !adapter.supported_actions().contains(action))
        {
            return Err(StandardTaskProviderError::InvalidDeclaration);
        }
    }
    Ok(())
}

fn validate_projection(
    scope: &LocalTaskOwnerScope,
    provider: &StandardTaskProviderRegistration,
    adapter_id: &str,
    task: &StandardTaskProjection,
) -> Result<(), StandardTaskProviderError> {
    task.validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    let declaration = provider
        .task_types
        .iter()
        .find(|item| {
            item.type_id == task.type_id
                && item.type_version == task.type_version
                && item.owner_adapter == adapter_id
        })
        .ok_or(StandardTaskProviderError::InvalidProjection)?;
    if task.provider_id != provider.provider_id
        || task.workspace_id != scope.workspace_id
        || task
            .available_actions
            .iter()
            .any(|action| !declaration.actions.contains(action))
    {
        return Err(StandardTaskProviderError::InvalidProjection);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Adapter {
        control_calls: AtomicUsize,
        invalid_workspace: bool,
    }

    impl StandardTaskOwnerAdapter for Adapter {
        fn supported_actions(&self) -> &[StandardTaskAction] {
            &[StandardTaskAction::Cancel]
        }

        fn list(
            &self,
            scope: &LocalTaskOwnerScope,
            provider: &StandardTaskProviderRegistration,
            _request: &StandardTaskListRequest,
        ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
            if provider.provider_id == "test.unavailable" {
                return Err(StandardTaskProviderError::OwnerUnavailable);
            }
            Ok(StandardTaskProviderPage {
                tasks: vec![self.get(scope, &reference(&provider.provider_id))?],
                has_more: false,
            })
        }

        fn get(
            &self,
            scope: &LocalTaskOwnerScope,
            reference: &StandardTaskReference,
        ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
            if scope.principal_id != "native-owner" {
                return Err(StandardTaskProviderError::OwnerDenied);
            }
            if reference.task_ref != "original-task-ref" {
                return Err(StandardTaskProviderError::TaskNotFound);
            }
            Ok(StandardTaskProjection {
                schema_version: 1,
                provider_id: reference.provider_id.clone(),
                type_id: format!("{}.work", reference.provider_id),
                type_version: 1,
                task_ref: "original-task-ref".to_owned(),
                owner_locator: None,
                revision: "owner-revision-7".to_owned(),
                workspace_id: if self.invalid_workspace {
                    "other".to_owned()
                } else {
                    scope.workspace_id.clone()
                },
                title: "Original task".to_owned(),
                state: "review_pending".to_owned(),
                phase: None,
                terminal: Some(false),
                progress: None,
                available_actions: vec![StandardTaskAction::Cancel],
                receipt: None,
                owner_detail: None,
                presentation_provenance: None,
                created_at_unix_ms: Some(1),
                updated_at_unix_ms: Some(2),
            })
        }

        fn control(
            &self,
            scope: &LocalTaskOwnerScope,
            request: &StandardTaskControlRequest,
        ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
            let mut task = self.get(scope, &request.reference)?;
            self.control_calls.fetch_add(1, Ordering::Relaxed);
            task.state = "cancel_requested".to_owned();
            task.revision = "owner-revision-8".to_owned();
            Ok(task)
        }
    }

    fn provider(id: &str) -> StandardTaskProviderRegistration {
        StandardTaskProviderRegistration {
            provider_id: id.to_owned(),
            display_name: id.to_owned(),
            task_types: vec![StandardTaskTypeDeclaration {
                type_id: format!("{id}.work"),
                type_version: 1,
                owner_adapter: "native.test".to_owned(),
                display_name: "Work".to_owned(),
                actions: vec![StandardTaskAction::Cancel],
            }],
        }
    }

    fn reference(id: &str) -> StandardTaskReference {
        StandardTaskReference {
            schema_version: 1,
            provider_id: id.to_owned(),
            type_id: format!("{id}.work"),
            task_ref: "original-task-ref".to_owned(),
            owner_locator: None,
        }
    }

    fn scope() -> LocalTaskOwnerScope {
        LocalTaskOwnerScope {
            principal_id: "native-owner".to_owned(),
            workspace_id: "workspace".to_owned(),
        }
    }

    #[test]
    fn task_registry_validates_replacement_before_registration_and_unknowns_execute_nothing() {
        let registry = StandardTaskProviderRegistry::default();
        let adapter = Arc::new(Adapter {
            control_calls: AtomicUsize::new(0),
            invalid_workspace: false,
        });
        registry
            .install_adapter("native.test", adapter.clone())
            .expect("install native adapter");
        registry
            .replace_providers(vec![provider("test.good")])
            .expect("register provider");
        assert_eq!(
            registry.replace_providers(vec![provider("test.good"), provider("test.good")]),
            Err(StandardTaskProviderError::DuplicateProvider)
        );
        let mut unknown = provider("test.unknown");
        unknown.task_types[0].owner_adapter = "native.uninstalled".to_owned();
        assert_eq!(
            registry.replace_providers(vec![unknown]),
            Err(StandardTaskProviderError::AdapterUnavailable)
        );
        registry
            .get(&scope(), &reference("test.good"))
            .expect("old registration preserved");
        let mut control = StandardTaskControlRequest {
            reference: reference("test.good"),
            expected_revision: "stale-revision".to_owned(),
            caller_idempotency_key: "original-operation".to_owned(),
            action: StandardTaskAction::Cancel,
        };
        assert_eq!(
            registry.control(&scope(), &control),
            Err(StandardTaskProviderError::RevisionConflict)
        );
        control.expected_revision = "owner-revision-7".to_owned();
        control.reference.task_ref = "unknown-task-ref".to_owned();
        assert_eq!(
            registry.control(&scope(), &control),
            Err(StandardTaskProviderError::TaskNotFound)
        );
        control.reference = reference("test.good");
        control.action = StandardTaskAction::Pause;
        assert_eq!(
            registry.control(&scope(), &control),
            Err(StandardTaskProviderError::ActionUnavailable)
        );
        assert_eq!(adapter.control_calls.load(Ordering::Relaxed), 0);
        control.action = StandardTaskAction::Cancel;
        assert_eq!(
            registry
                .control(&scope(), &control)
                .expect("original adapter control")
                .state,
            "cancel_requested"
        );
        assert_eq!(adapter.control_calls.load(Ordering::Relaxed), 1);
        registry
            .replace_providers(Vec::new())
            .expect("unregister declarations");
        assert_eq!(
            registry.get(&scope(), &reference("test.good")),
            Err(StandardTaskProviderError::ProviderUnavailable)
        );
        adapter
            .get(&scope(), &reference("test.good"))
            .expect("original task still exists");
    }

    #[test]
    fn task_registry_isolates_source_failure_deduplicates_original_refs_and_preserves_unknown_progress()
     {
        let registry = StandardTaskProviderRegistry::default();
        registry
            .install_adapter(
                "native.test",
                Arc::new(Adapter {
                    control_calls: AtomicUsize::new(0),
                    invalid_workspace: false,
                }),
            )
            .expect("adapter");
        registry
            .replace_providers(vec![
                provider("test.good"),
                provider("test.duplicate"),
                provider("test.unavailable"),
            ])
            .expect("providers");
        let request = StandardTaskListRequest {
            schema_version: 1,
            provider_id: None,
            type_id: None,
            limit: 200,
        };
        let result = registry
            .list(&scope(), &request)
            .expect("independent sources");
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].state, "review_pending");
        assert!(result.tasks[0].progress.is_none());
        assert!(result.providers.iter().any(|source| !source.available
            && source.error_code.as_deref() == Some("standard_task.owner_unavailable")));
        registry
            .uninstall_adapter("native.test")
            .expect("adapter unavailable");
        let result = registry
            .list(&scope(), &request)
            .expect("explicit unavailable sources");
        assert!(result.tasks.is_empty());
        assert!(result.providers.iter().all(|source| !source.available));
    }

    #[test]
    fn task_registry_rejects_projection_from_a_different_original_workspace() {
        let registry = StandardTaskProviderRegistry::default();
        let adapter = Arc::new(Adapter {
            control_calls: AtomicUsize::new(0),
            invalid_workspace: true,
        });
        registry
            .install_adapter("native.test", adapter.clone())
            .expect("adapter");
        registry
            .replace_providers(vec![provider("test.good")])
            .expect("provider");
        assert_eq!(
            registry.get(&scope(), &reference("test.good")),
            Err(StandardTaskProviderError::InvalidProjection)
        );
        assert_eq!(adapter.control_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn task_registry_rejects_mismatched_owner_locator_before_any_control() {
        let registry = StandardTaskProviderRegistry::default();
        let adapter = Arc::new(Adapter {
            control_calls: AtomicUsize::new(0),
            invalid_workspace: false,
        });
        registry
            .install_adapter("native.test", adapter.clone())
            .expect("adapter");
        registry
            .replace_providers(vec![provider("test.good")])
            .expect("provider");
        let mut query = reference("test.good");
        query.owner_locator = Some("resource:9".to_owned());
        assert_eq!(
            registry.get(&scope(), &query),
            Err(StandardTaskProviderError::InvalidProjection)
        );
        let control = StandardTaskControlRequest {
            reference: query,
            expected_revision: "owner-revision-7".to_owned(),
            caller_idempotency_key: "original-operation".to_owned(),
            action: StandardTaskAction::Cancel,
        };
        assert_eq!(
            registry.control(&scope(), &control),
            Err(StandardTaskProviderError::InvalidProjection)
        );
        assert_eq!(adapter.control_calls.load(Ordering::Relaxed), 0);
    }
}
