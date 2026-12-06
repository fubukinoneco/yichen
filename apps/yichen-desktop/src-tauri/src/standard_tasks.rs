//! Owner-local discovery and original-owner controls. No task state is stored here.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime, Webview};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, StandardTaskAction, StandardTaskControlRequest,
    StandardTaskListRequest, StandardTaskListResult, StandardTaskProjection,
    StandardTaskProviderReadStatus, StandardTaskReference,
};
use yichen_jobs::{
    LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
    StandardTaskProviderPage, StandardTaskProviderRegistration, StandardTaskProviderRegistry,
};

use crate::auth::{AuthenticatedNativeIdentityContext, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::component_llm_workbench::COMPONENT_WORKBENCH_TASK_ADAPTER;
use crate::framework_standard_tasks::{self, FRAMEWORK_TASK_ADAPTER, FrameworkTaskOwnerAdapter};
use crate::ipc;
use crate::ipc_caller::is_main_renderer;
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::local_file_recycle_tasks::{self, RECYCLE_TASK_ADAPTER, RecycleTaskOwnerAdapter};
use crate::local_file_move_tasks::{self, MOVE_TASK_ADAPTER, MoveTaskOwnerAdapter};
use crate::resource_standard_tasks::{self, RESOURCE_TASK_ADAPTER, ResourceTaskOwnerAdapter};

pub(crate) const STANDARD_TASK_LIST_COMMAND: &str = "standard_task.list";
pub(crate) const STANDARD_TASK_GET_COMMAND: &str = "standard_task.get";
pub(crate) const STANDARD_TASK_CONTROL_COMMAND: &str = "standard_task.control";
pub(crate) const STANDARD_TASK_REPORT_COMMAND: &str = "standard_task.report";

#[derive(Default)]
pub(crate) struct DesktopStandardTaskState {
    registry: StandardTaskProviderRegistry,
    installed: Mutex<BTreeSet<&'static str>>,
}

struct UnavailableTaskSource {
    status: StandardTaskProviderReadStatus,
    error: StandardTaskProviderError,
}

impl DesktopStandardTaskState {
    fn refresh(&self, app: &AppHandle) -> Result<Vec<UnavailableTaskSource>, &'static str> {
        let mut installed = self
            .installed
            .lock()
            .map_err(|_| "standard_task.registry_unavailable")?;
        if !installed.contains(COMPONENT_WORKBENCH_TASK_ADAPTER) {
            self.registry
                .install_adapter(
                    COMPONENT_WORKBENCH_TASK_ADAPTER,
                    Arc::new(WorkbenchTaskOwnerAdapter { app: app.clone() }),
                )
                .map_err(StandardTaskProviderError::code)?;
            installed.insert(COMPONENT_WORKBENCH_TASK_ADAPTER);
        }
        if !installed.contains(RESOURCE_TASK_ADAPTER) {
            self.registry
                .install_adapter(
                    RESOURCE_TASK_ADAPTER,
                    Arc::new(ResourceTaskOwnerAdapter { app: app.clone() }),
                )
                .map_err(StandardTaskProviderError::code)?;
            installed.insert(RESOURCE_TASK_ADAPTER);
        }
        if !installed.contains(FRAMEWORK_TASK_ADAPTER) {
            self.registry
                .install_adapter(
                    FRAMEWORK_TASK_ADAPTER,
                    Arc::new(FrameworkTaskOwnerAdapter { app: app.clone() }),
                )
                .map_err(StandardTaskProviderError::code)?;
            installed.insert(FRAMEWORK_TASK_ADAPTER);
        }
        if !installed.contains(RECYCLE_TASK_ADAPTER) {
            self.registry
                .install_adapter(
                    RECYCLE_TASK_ADAPTER,
                    Arc::new(RecycleTaskOwnerAdapter { app: app.clone() }),
                )
                .map_err(StandardTaskProviderError::code)?;
            installed.insert(RECYCLE_TASK_ADAPTER);
        }
        if !installed.contains(MOVE_TASK_ADAPTER) {
            self.registry.install_adapter(MOVE_TASK_ADAPTER, Arc::new(MoveTaskOwnerAdapter { app: app.clone() }))
                .map_err(StandardTaskProviderError::code)?;
            installed.insert(MOVE_TASK_ADAPTER);
        }
        drop(installed);
        let mut unavailable = Vec::new();
        let mut providers = match app
            .try_state::<DesktopComponentState>()
            .ok_or("component.catalog_unavailable")
            .and_then(|state| state.standard_task_provider_registrations())
        {
            Ok(providers) => providers,
            Err(_) => {
                unavailable.push(UnavailableTaskSource {
                    status: StandardTaskProviderReadStatus {
                        provider_id: "yichen.component_catalog".to_owned(),
                        display_name: "Components".to_owned(),
                        task_types: Vec::new(),
                        available: false,
                        has_more: false,
                        error_code: Some(
                            StandardTaskProviderError::OwnerUnavailable
                                .code()
                                .to_owned(),
                        ),
                    },
                    error: StandardTaskProviderError::OwnerUnavailable,
                });
                Vec::new()
            }
        };
        providers.extend(resource_standard_tasks::registration(app));
        providers.extend(framework_standard_tasks::registration(app));
        providers.extend(local_file_recycle_tasks::registration(app));
        providers.extend(local_file_move_tasks::registration(app));
        let (providers, failed) = available_registrations(&self.registry, providers);
        unavailable.extend(failed);
        self.registry
            .replace_providers(providers)
            .map_err(StandardTaskProviderError::code)?;
        Ok(unavailable)
    }

    fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskListRequest,
        unavailable: Vec<UnavailableTaskSource>,
    ) -> Result<StandardTaskListResult, &'static str> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest.code())?;
        let unavailable = unavailable
            .into_iter()
            .filter(|source| {
                request
                    .provider_id
                    .as_ref()
                    .is_none_or(|id| id == &source.status.provider_id)
                    && request.type_id.as_ref().is_none_or(|id| {
                        source
                            .status
                            .task_types
                            .iter()
                            .any(|task_type| &task_type.type_id == id)
                    })
            })
            .map(|source| source.status)
            .collect::<Vec<_>>();
        let mut result = if request.provider_id.is_some() && !unavailable.is_empty() {
            StandardTaskListResult {
                schema_version: 1,
                tasks: Vec::new(),
                providers: Vec::new(),
            }
        } else {
            self.registry
                .list(scope, request)
                .map_err(StandardTaskProviderError::code)?
        };
        result.providers.extend(unavailable);
        Ok(result)
    }
}

fn available_registrations(
    registry: &StandardTaskProviderRegistry,
    providers: Vec<StandardTaskProviderRegistration>,
) -> (
    Vec<StandardTaskProviderRegistration>,
    Vec<UnavailableTaskSource>,
) {
    let mut grouped = BTreeMap::<String, Vec<StandardTaskProviderRegistration>>::new();
    for provider in providers {
        grouped
            .entry(provider.provider_id.clone())
            .or_default()
            .push(provider);
    }
    let mut available = Vec::new();
    let mut unavailable = Vec::new();
    for (_, mut group) in grouped {
        let duplicate = group.len() != 1;
        let provider = group.remove(0);
        let validation = if duplicate {
            Err(StandardTaskProviderError::DuplicateProvider)
        } else {
            registry.validate_registration(&provider)
        };
        match validation {
            Ok(()) => available.push(provider),
            Err(error) => unavailable.push(UnavailableTaskSource {
                status: StandardTaskProviderReadStatus {
                    provider_id: provider.provider_id,
                    display_name: provider.display_name,
                    task_types: provider.task_types,
                    available: false,
                    has_more: false,
                    error_code: Some(error.code().to_owned()),
                },
                error,
            }),
        }
    }
    (available, unavailable)
}

fn require_available_source(
    reference: &StandardTaskReference,
    unavailable: &[UnavailableTaskSource],
) -> Result<(), &'static str> {
    reference
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidRequest.code())?;
    if let Some(source) = unavailable
        .iter()
        .find(|source| source.status.provider_id == reference.provider_id)
    {
        return Err(source.error.code());
    }
    Ok(())
}

pub(crate) fn authenticated_task_owner(
    app: &AppHandle,
    scope: &LocalTaskOwnerScope,
) -> Result<AuthenticatedNativeIdentityContext, StandardTaskProviderError> {
    let native = app
        .state::<DesktopIdentityState>()
        .authenticated_native_identity_context()
        .map_err(|_| StandardTaskProviderError::OwnerDenied)?
        .ok_or(StandardTaskProviderError::OwnerDenied)?;
    if native.native_principal_id != scope.principal_id
        || native.personal_workspace_id != scope.workspace_id
    {
        return Err(StandardTaskProviderError::OwnerDenied);
    }
    Ok(native)
}

struct WorkbenchTaskOwnerAdapter {
    app: AppHandle,
}

impl WorkbenchTaskOwnerAdapter {
    fn call(
        &self,
        scope: &LocalTaskOwnerScope,
        operation: &str,
        request: impl Serialize,
    ) -> Result<serde_json::Value, StandardTaskProviderError> {
        let native = authenticated_task_owner(&self.app, scope)?;
        let payload =
            serde_json::to_value(request).map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        let value = self
            .app
            .state::<DesktopLlmWorkbenchState>()
            .local_task_projection_request(
                &native.owner_person_id,
                &scope.principal_id,
                &scope.workspace_id,
                operation,
                payload,
            )
            .map_err(workbench_projection_error)?;
        if authenticated_task_owner(&self.app, scope)? != native {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        if let Some(error) = value.get("error") {
            return Err(
                match error.get("code").and_then(serde_json::Value::as_str) {
                    Some("standard_task.task_not_found") => StandardTaskProviderError::TaskNotFound,
                    Some(
                        "standard_task.revision_conflict" | "standard_task.idempotency_conflict",
                    ) => StandardTaskProviderError::RevisionConflict,
                    Some("standard_task.action_unavailable") => {
                        StandardTaskProviderError::ActionUnavailable
                    }
                    Some("standard_task.owner_denied") => StandardTaskProviderError::OwnerDenied,
                    Some("standard_task.receipt_unavailable") => {
                        StandardTaskProviderError::ReceiptUnavailable
                    }
                    _ => StandardTaskProviderError::OwnerUnavailable,
                },
            );
        }
        Ok(value)
    }
}

fn workbench_projection_error(code: &str) -> StandardTaskProviderError {
    match code {
        "standard_task.owner_busy" => StandardTaskProviderError::OwnerBusy,
        "standard_task.owner_not_ready" => StandardTaskProviderError::OwnerNotReady,
        "standard_task.owner_denied" | "llm.workbench.identity_changed" => StandardTaskProviderError::OwnerDenied,
        _ => StandardTaskProviderError::OwnerUnavailable,
    }
}

impl StandardTaskOwnerAdapter for WorkbenchTaskOwnerAdapter {
    fn supported_actions(&self) -> &[StandardTaskAction] {
        &[StandardTaskAction::Cancel]
    }

    fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        provider: &StandardTaskProviderRegistration,
        request: &StandardTaskListRequest,
    ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Page {
            tasks: Vec<StandardTaskProjection>,
            has_more: bool,
        }
        let value = self.call(
            scope,
            "local.standard_task.list",
            StandardTaskListRequest {
                provider_id: Some(provider.provider_id.clone()),
                ..request.clone()
            },
        )?;
        let page: Page = serde_json::from_value(value)
            .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
        Ok(StandardTaskProviderPage {
            tasks: page.tasks,
            has_more: page.has_more,
        })
    }

    fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        if reference.owner_locator.is_some() {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        serde_json::from_value(self.call(scope, "local.standard_task.get", reference)?)
            .map_err(|_| StandardTaskProviderError::InvalidProjection)
    }

    fn control(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        if request.reference.owner_locator.is_some() {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        serde_json::from_value(self.call(scope, "local.standard_task.control", request)?)
            .map_err(|_| StandardTaskProviderError::InvalidProjection)
    }

    fn read_receipt(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<serde_json::Value, StandardTaskProviderError> {
        if reference.owner_locator.is_some() {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        self.call(scope, "local.standard_task.report", reference)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalStandardTaskCommand<T> {
    workspace_id: String,
    request: T,
}

pub(crate) fn require_local_owner_surface(label: &str, url: &tauri::Url) -> Result<(), &'static str> {
    let packaged =
        (url.scheme() == "tauri" && url.host_str() == Some("localhost") && url.port().is_none())
            || (url.scheme() == "http"
                && url.host_str() == Some("tauri.localhost")
                && url.port().is_none());
    let development = cfg!(debug_assertions)
        && url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port() == Some(1420);
    if label != "main"
        || !url.username().is_empty()
        || url.password().is_some()
        || !(packaged || development)
    {
        return Err("standard_task.local_owner_surface_required");
    }
    Ok(())
}

pub(crate) fn require_local_owner_webview<R: Runtime>(
    caller: &Webview<R>,
    url_unavailable: &'static str,
) -> Result<(), &'static str> {
    if !is_main_renderer(caller) {
        return Err("standard_task.local_owner_surface_required");
    }
    require_local_owner_surface(caller.label(), &caller.url().map_err(|_| url_unavailable)?)
}

fn scope(app: &AppHandle, workspace_id: &str) -> Result<LocalTaskOwnerScope, &'static str> {
    let native = app
        .state::<DesktopIdentityState>()
        .authenticated_native_identity_context()?
        .ok_or("identity.authentication_required")?;
    if native.personal_workspace_id != workspace_id {
        return Err("standard_task.source_changed");
    }
    Ok(LocalTaskOwnerScope {
        principal_id: native.native_principal_id,
        workspace_id: native.personal_workspace_id,
    })
}

async fn local_call<T, R>(
    caller: Webview,
    request: CommandEnvelope<LocalStandardTaskCommand<T>>,
    command: &'static str,
    operation: impl FnOnce(
        &DesktopStandardTaskState,
        &LocalTaskOwnerScope,
        T,
        Vec<UnavailableTaskSource>,
    ) -> Result<R, &'static str>
    + Send
    + 'static,
) -> Result<CommandResponseEnvelope<R>, &'static str>
where
    T: Send + 'static,
    R: Send + 'static,
{
    require_local_owner_webview(&caller, "standard_task.local_owner_surface_required")?;
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    let app = caller.app_handle().clone();
    let admitted_scope = scope(&app, &request.payload.workspace_id)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let worker_caller = caller.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let current = scope(&app, &admitted_scope.workspace_id)?;
        if current != admitted_scope {
            return Err("standard_task.source_changed");
        }
        let state = app.state::<DesktopStandardTaskState>();
        let unavailable = state.refresh(&app)?;
        require_local_owner_webview(&worker_caller, "standard_task.local_owner_surface_required")?;
        let result = operation(
            &state,
            &admitted_scope,
            request.payload.request,
            unavailable,
        )?;
        if scope(&app, &admitted_scope.workspace_id)? != admitted_scope {
            return Err("standard_task.source_changed");
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "standard_task.owner_unavailable")??;
    require_local_owner_webview(&caller, "standard_task.local_owner_surface_required")?;
    Ok(result)
}

#[tauri::command]
pub(crate) async fn standard_task_list(
    caller: Webview,
    request: CommandEnvelope<LocalStandardTaskCommand<StandardTaskListRequest>>,
) -> Result<CommandResponseEnvelope<StandardTaskListResult>, &'static str> {
    local_call(
        caller,
        request,
        STANDARD_TASK_LIST_COMMAND,
        |state, scope, request, unavailable| state.list(scope, &request, unavailable),
    )
    .await
}

#[tauri::command]
pub(crate) async fn standard_task_get(
    caller: Webview,
    request: CommandEnvelope<LocalStandardTaskCommand<StandardTaskReference>>,
) -> Result<CommandResponseEnvelope<StandardTaskProjection>, &'static str> {
    local_call(
        caller,
        request,
        STANDARD_TASK_GET_COMMAND,
        |state, scope, reference, unavailable| {
            require_available_source(&reference, &unavailable)?;
            state
                .registry
                .get(scope, &reference)
                .map_err(StandardTaskProviderError::code)
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn standard_task_control(
    caller: Webview,
    request: CommandEnvelope<LocalStandardTaskCommand<StandardTaskControlRequest>>,
) -> Result<CommandResponseEnvelope<StandardTaskProjection>, &'static str> {
    local_call(
        caller,
        request,
        STANDARD_TASK_CONTROL_COMMAND,
        |state, scope, request, unavailable| {
            require_available_source(&request.reference, &unavailable)?;
            state
                .registry
                .control(scope, &request)
                .map_err(StandardTaskProviderError::code)
        },
    )
    .await
}

#[tauri::command]
pub(crate) async fn standard_task_report(
    caller: Webview,
    request: CommandEnvelope<LocalStandardTaskCommand<StandardTaskReference>>,
) -> Result<CommandResponseEnvelope<serde_json::Value>, &'static str> {
    local_call(
        caller,
        request,
        STANDARD_TASK_REPORT_COMMAND,
        |state, scope, reference, unavailable| {
            require_available_source(&reference, &unavailable)?;
            state
                .registry
                .read_receipt(scope, &reference)
                .map_err(StandardTaskProviderError::code)
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use yichen_contracts::StandardTaskTypeDeclaration;

    struct ReadOnlyOwner {
        reads: Arc<AtomicUsize>,
    }

    impl StandardTaskOwnerAdapter for ReadOnlyOwner {
        fn supported_actions(&self) -> &[StandardTaskAction] {
            &[]
        }

        fn list(
            &self,
            _scope: &LocalTaskOwnerScope,
            _provider: &StandardTaskProviderRegistration,
            _request: &StandardTaskListRequest,
        ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(StandardTaskProviderPage {
                tasks: Vec::new(),
                has_more: false,
            })
        }

        fn get(
            &self,
            _scope: &LocalTaskOwnerScope,
            _reference: &StandardTaskReference,
        ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
            panic!("registration probes must not read tasks")
        }

        fn control(
            &self,
            _scope: &LocalTaskOwnerScope,
            _request: &StandardTaskControlRequest,
        ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
            panic!("registration probes must not control tasks")
        }
    }

    fn provider(id: &str) -> StandardTaskProviderRegistration {
        StandardTaskProviderRegistration {
            provider_id: id.to_owned(),
            display_name: id.to_owned(),
            task_types: vec![StandardTaskTypeDeclaration {
                type_id: format!("{id}.work"),
                type_version: 1,
                owner_adapter: "native.readonly".to_owned(),
                display_name: "Work".to_owned(),
                actions: Vec::new(),
            }],
        }
    }

    #[test]
    fn standard_task_workbench_observation_errors_preserve_busy_not_ready_and_source_denial() {
        for (code, expected) in [
            ("standard_task.owner_busy", StandardTaskProviderError::OwnerBusy),
            ("standard_task.owner_not_ready", StandardTaskProviderError::OwnerNotReady),
            ("standard_task.owner_denied", StandardTaskProviderError::OwnerDenied),
            ("llm.workbench.identity_changed", StandardTaskProviderError::OwnerDenied),
            ("llm.workbench.state_unavailable", StandardTaskProviderError::OwnerUnavailable),
        ] {
            assert_eq!(workbench_projection_error(code), expected);
        }
        assert_eq!(StandardTaskProviderError::OwnerBusy.code(), "standard_task.owner_busy");
        assert_eq!(StandardTaskProviderError::OwnerNotReady.code(), "standard_task.owner_not_ready");
    }

    #[test]
    fn standard_tasks_require_the_existing_local_main_window_and_fixed_url() {
        let local = tauri::Url::parse("http://tauri.localhost/index.html").expect("local URL");
        assert_eq!(require_local_owner_surface("main", &local), Ok(()));
        for (label, url) in [
            ("component", "http://tauri.localhost/"),
            ("main", "https://example.org/"),
            ("main", "http://127.0.0.1:9999/"),
            ("main", "http://tauri.localhost.evil/"),
            ("main", "http://caller@tauri.localhost/"),
        ] {
            assert!(
                require_local_owner_surface(label, &tauri::Url::parse(url).expect("URL")).is_err()
            );
        }
    }

    #[test]
    fn standard_task_local_ipc_authorizes_the_main_renderer_with_a_browser_child() {
        use crate::ipc_caller::mock_main_with_child;
        use tauri::ipc::{CallbackFn, InvokeBody};
        use tauri::test::{
            INVOKE_KEY, MockRuntime, assert_ipc_response, mock_builder, mock_context, noop_assets,
        };
        use tauri::webview::InvokeRequest;

        #[tauri::command]
        fn owner_surface_probe(caller: Webview<MockRuntime>) -> Result<&'static str, &'static str> {
            require_local_owner_webview(&caller, "standard_task.local_owner_surface_required")?;
            Ok("admitted")
        }

        struct Caller<'a>(&'a Webview<MockRuntime>);

        impl AsRef<Webview<MockRuntime>> for Caller<'_> {
            fn as_ref(&self) -> &Webview<MockRuntime> {
                self.0
            }
        }

        let app = mock_builder()
            .invoke_handler(tauri::generate_handler![owner_surface_probe])
            .build(mock_context(noop_assets()))
            .expect("mock app");
        let (main, child) = mock_main_with_child(&app);
        let local_url = main.url().expect("packaged renderer URL");
        assert_eq!(child.url().expect("child URL"), local_url);
        let request = || InvokeRequest {
            cmd: "owner_surface_probe".into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: local_url.clone(),
            body: InvokeBody::default(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_owned(),
        };
        assert_ipc_response(&main, request(), Ok("admitted"));
        assert_ipc_response(
            &Caller(&child),
            request(),
            Err("standard_task.local_owner_surface_required"),
        );

        main.navigate("https://outside.invalid/".parse().expect("external URL"))
            .expect("navigate mock renderer");
        // Keep the IPC origin local to exercise the live URL guard independently of Tauri's ACL.
        assert_ipc_response(
            &main,
            request(),
            Err("standard_task.local_owner_surface_required"),
        );

        main.navigate(local_url.clone()).expect("restore local URL");
        let other_window = tauri::window::WindowBuilder::new(&app, "other")
            .build()
            .expect("other native window");
        main.as_ref()
            .reparent(&other_window)
            .expect("reparent renderer");
        assert_eq!(main.label(), "main");
        assert_eq!(main.url().expect("restored local URL"), local_url);
        assert_ipc_response(
            &main,
            request(),
            Err("standard_task.local_owner_surface_required"),
        );
    }

    #[test]
    fn standard_task_registration_probe_isolates_unknown_adapters_and_invalid_actions_without_owner_calls()
     {
        let state = DesktopStandardTaskState::default();
        let reads = Arc::new(AtomicUsize::new(0));
        state
            .registry
            .install_adapter(
                "native.readonly",
                Arc::new(ReadOnlyOwner {
                    reads: reads.clone(),
                }),
            )
            .expect("adapter");
        let mut unknown = provider("test.uninstalled");
        unknown.task_types[0].owner_adapter = "native.missing".to_owned();
        let mut invalid = provider("test.invalid");
        invalid.task_types[0]
            .actions
            .push(StandardTaskAction::Cancel);
        let (valid, unavailable) = available_registrations(
            &state.registry,
            vec![
                provider("test.resource"),
                unknown,
                invalid,
                provider("test.duplicate"),
                provider("test.duplicate"),
            ],
        );
        assert_eq!(valid.len(), 1);
        assert_eq!(unavailable.len(), 3);
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        state
            .registry
            .replace_providers(valid)
            .expect("valid independent source");
        let scope = LocalTaskOwnerScope {
            principal_id: "native-owner".to_owned(),
            workspace_id: "source".to_owned(),
        };
        let request = StandardTaskListRequest {
            schema_version: 1,
            provider_id: None,
            type_id: None,
            limit: 20,
        };
        let result = state
            .list(&scope, &request, unavailable)
            .expect("source failure stays local");
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(
            result
                .providers
                .iter()
                .filter(|source| source.available)
                .count(),
            1
        );
        assert_eq!(
            result
                .providers
                .iter()
                .filter(|source| !source.available)
                .count(),
            3
        );
        assert!(result.providers.iter().any(
            |source| source.error_code.as_deref() == Some("standard_task.adapter_unavailable")
        ));
        let (_, unavailable) = available_registrations(
            &state.registry,
            vec![{
                let mut provider = provider("test.uninstalled");
                provider.task_types[0].owner_adapter = "native.missing".to_owned();
                provider
            }],
        );
        let reference = StandardTaskReference {
            schema_version: 1,
            provider_id: "test.uninstalled".to_owned(),
            type_id: "test.uninstalled.work".to_owned(),
            task_ref: "original-ref".to_owned(),
            owner_locator: None,
        };
        assert_eq!(
            require_available_source(&reference, &unavailable),
            Err("standard_task.adapter_unavailable")
        );
        let request = StandardTaskListRequest {
            provider_id: Some(reference.provider_id),
            ..request
        };
        let result = state
            .list(&scope, &request, unavailable)
            .expect("explicit failed source");
        assert_eq!(result.providers.len(), 1);
        assert!(!result.providers[0].available);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }
}
