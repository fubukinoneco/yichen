use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Instant;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_components::{
    ComponentAuthorCatalog, ComponentDependencyInventory, ComponentInstanceManager,
    ComponentInstanceManagerErrorKind, ComponentRegistry, ComponentViewBindingManager,
    NetworkComponentInstanceOwner, TrustedComponentInstanceContext, TrustedComponentViewContext,
    compile_author_manifest, embedded_author_manifests, validate_author_component_status,
};
use yichen_contracts::{
    ComponentAuthorManifest, ComponentAuthorRenderTarget, ComponentCatalogSnapshot,
    ComponentContentGetRequest, ComponentContentPatchRejectRequest, ComponentContentPublishRequest,
    ComponentInstanceCommandAckRequest, ComponentInstanceCommandPullRequest,
    ComponentInstanceCreateRequest, ComponentInstanceCreateStatus, ComponentInstanceRecord,
    ComponentInstanceStatusGetRequest, ComponentInstanceStatusPublishRequest,
    ComponentRenderTarget, ComponentServiceMode, ComponentViewActivateRequest,
    ComponentViewReleaseRequest, INSTANCE_RUNTIME_CONTRACT_VERSION, IdempotencyContext,
    IdempotencyResultOrigin, InstanceAccessRequest, InstanceCreateRequest, InstanceOwnerKind,
    InstanceStatusPublishRequest, RemoteRequestEffect,
    WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION, WorkspaceEntryKind, WorkspacePageAvailability,
    WorkspacePageDeclaration, WorkspaceRemoteCapabilityInvokeRequest,
    WorkspaceRemoteCapabilityInvokeResult,
};
use yichen_instance_runtime::InstanceRuntime;
use yichen_transfer::{ComponentUserDataFinalizationIntent, ComponentUserDataFinalizationPhase};

use crate::component_commands::ComponentInstanceCommandService;
use crate::component_content::{ComponentContentService, ComponentContentStore};
use crate::component_member_data::MemberComponentDataOperation;

#[path = "remote_component_member_data.rs"]
mod member_data;
#[path = "remote_component_standard_tools/mod.rs"]
mod standard_tools;

pub(crate) use member_data::MemberComponentDataStores;
pub(crate) use standard_tools::{
    PreparedRemoteComponentAssetContinuation, PreparedRemoteComponentStandardToolCall,
    PreparedRemoteComponentUserDataBulkCall, PreparedRemoteComponentUserDataContinuation,
    RemoteComponentClientFileBindings, RemoteComponentClientMediaBindings, RemoteComponentFrontendBindings,
    RemoteComponentStandardToolContext, RemoteComponentWorkbenchPorts,
};
use standard_tools::{
    PreparedRemoteComponentContinuation, RemoteComponentAdapterOutcome,
    RemoteComponentStandardToolOperation,
};

const IDLE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_SESSIONS: usize = 128;
const MAX_USE_KEYS: usize = 256;
const MAX_REPLAYS: usize = 256;

/// Dedicated, non-persistent component state. Callers supply authenticated actor
/// scope; none of the client arguments can select an actor or a local instance.
pub struct RemoteComponentService {
    registry: ComponentRegistry,
    network_registry: ComponentRegistry,
    authors: ComponentAuthorCatalog,
    dependencies: ComponentDependencyInventory,
    instances: ComponentInstanceManager,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    bindings: ComponentViewBindingManager,
    state: Mutex<RemoteState>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SessionKey {
    workspace: String,
    person: String,
    device: String,
    member: Option<String>,
    nonce: String,
}

impl SessionKey {
    fn owner(&self, component: &str) -> NetworkComponentInstanceOwner {
        NetworkComponentInstanceOwner {
            workspace_id: self.workspace.clone(),
            person_id: self.person.clone(),
            device_id: self.device.clone(),
            member_id: self.member.clone(),
            client_session_id: self.nonce.clone(),
            component_id: component.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct UseKey {
    session: SessionKey,
    component: String,
}

#[derive(Clone, Copy)]
enum UseState {
    Open {
        last_use: u64,
        active_operations: u32,
    },
    Retired {
        expires_at: u64,
        active_operations: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ReplayKey {
    session: SessionKey,
    key: String,
}

#[derive(Clone)]
struct Replay {
    component: String,
    fingerprint: String,
    transport_fingerprint: String,
    expires_at: u64,
    sequence: u64,
    created_at: u64,
    outcome: ReplayOutcome,
}

#[derive(Clone)]
enum ReplayOutcome {
    InFlight,
    RetryableNoDispatch,
    Complete(Result<WorkspaceRemoteCapabilityInvokeResult, &'static str>),
}

#[derive(Default)]
struct RemoteState {
    sessions: BTreeMap<SessionKey, UseState>,
    uses: BTreeMap<UseKey, UseState>,
    owners: BTreeMap<String, NetworkComponentInstanceOwner>,
    replays: BTreeMap<ReplayKey, Replay>,
    pending_purge: BTreeMap<String, ComponentInstanceRecord>,
    highwater: BTreeMap<SessionKey, u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionArguments {
    client_session_id: String,
    #[serde(default)]
    mutation_sequence: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestArguments<T> {
    client_session_id: String,
    #[serde(default)]
    mutation_sequence: Option<u64>,
    request: T,
}

enum Operation {
    Catalog,
    StandardToolSupport(ComponentInstanceStatusGetRequest),
    Create(ComponentInstanceCreateRequest),
    StatusGet(ComponentInstanceStatusGetRequest),
    StatusPublish(ComponentInstanceStatusPublishRequest),
    ContentGet(ComponentContentGetRequest),
    ContentPublish(ComponentContentPublishRequest),
    ContentPatchReject(ComponentContentPatchRejectRequest),
    CommandPull(ComponentInstanceCommandPullRequest),
    CommandAck(ComponentInstanceCommandAckRequest),
    ViewActivate(ComponentViewActivateRequest),
    ViewRelease(ComponentViewReleaseRequest),
    Close(ComponentInstanceStatusGetRequest),
    SessionClose,
    MemberData(MemberComponentDataOperation),
    StandardTool(RemoteComponentStandardToolOperation),
}

impl Operation {
    fn is_mutation(&self) -> bool {
        match self {
            Self::MemberData(operation) => return operation.is_mutation(),
            Self::StandardTool(operation) => return operation.is_mutation(),
            _ => {}
        }
        !matches!(
            self,
            Self::Catalog | Self::StandardToolSupport(_) | Self::StatusGet(_) | Self::ContentGet(_)
        )
    }

    fn can_replay_retired(&self) -> bool {
        matches!(self, Self::Close(_) | Self::SessionClose)
            || self.asset_reference_request().is_some()
            || self.user_data_reference_request().is_some()
    }

    fn asset_reference_request(
        &self,
    ) -> Option<&crate::remote_component_file_assets::ComponentAssetReferenceRequest> {
        match self {
            Self::StandardTool(operation) => operation.asset_reference_request(),
            _ => None,
        }
    }

    fn uses_external_adapter(&self) -> bool {
        matches!(
            self,
            Self::StandardToolSupport(_) | Self::MemberData(_) | Self::StandardTool(_)
        )
    }

    fn user_data_reference_request(
        &self,
    ) -> Option<&yichen_contracts::ComponentUserDataAtomicReplaceReferenceRequest> {
        match self {
            Self::StandardTool(operation) => operation.user_data_reference_request(),
            _ => None,
        }
    }
}

impl RemoteComponentService {
    pub fn new(
        registry: ComponentRegistry,
        dependencies: ComponentDependencyInventory,
        authors: Vec<ComponentAuthorManifest>,
    ) -> Result<Self, &'static str> {
        let mut author_catalog = ComponentAuthorCatalog::default();
        author_catalog
            .replace_all(authors)
            .map_err(|_| "remote.component_catalog_invalid")?;
        registry
            .snapshot()
            .map_err(|_| "remote.component_catalog_invalid")?;
        let network_registry = standard_tools::network_registry(&registry, &author_catalog)?;
        let runtime = InstanceRuntime::default();
        Ok(Self {
            registry,
            network_registry,
            authors: author_catalog,
            dependencies,
            instances: ComponentInstanceManager::default(),
            content: ComponentContentService::new(
                runtime.clone(),
                ComponentContentStore::default(),
            ),
            commands: ComponentInstanceCommandService::new(runtime.clone()),
            runtime,
            bindings: ComponentViewBindingManager::default(),
            state: Mutex::new(RemoteState::default()),
        })
    }

    pub fn is_component_action(action: &str) -> bool {
        MemberComponentDataOperation::is_action(action)
            || RemoteComponentStandardToolOperation::is_action(action)
            || matches!(
                action,
                "component.catalog"
                    | "component.standard_tool_support"
                    | "component.instance_create"
                    | "component.instance_status_get"
                    | "component.instance_status_publish"
                    | "component.content_get"
                    | "component.content_publish"
                    | "component.content_patch_reject"
                    | "component.instance_command_pull"
                    | "component.instance_command_ack"
                    | "component.view_activate"
                    | "component.view_release"
                    | "component.instance_close"
                    | "component.session_close"
            )
    }

    pub fn embedded_component_supported(component_id: &str) -> bool {
        static SUPPORTED: OnceLock<BTreeSet<String>> = OnceLock::new();
        SUPPORTED
            .get_or_init(|| {
                embedded_author_manifests()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(author_is_supported)
                    .map(|author| author.component_id)
                    .collect()
            })
            .contains(component_id)
    }

    /// Build eligibility only; callers still need the actual support projection.
    pub(crate) fn embedded_component_projection_candidate(component_id: &str) -> bool {
        embedded_author_manifests().is_ok_and(|authors| {
            authors.iter().any(|author| {
                author.component_id == component_id
                    && standard_tools::author_is_projection_candidate(author)
            })
        })
    }

    pub fn supports_component(&self, component_id: &str) -> bool {
        let Some(author) = self.authors.manifest(component_id) else {
            return false;
        };
        if !author_is_supported(author) {
            return false;
        }
        let Ok(snapshot) = self.registry.snapshot() else {
            return false;
        };
        let Ok(registered) = self.registry.resolve(&snapshot.catalog, component_id) else {
            return false;
        };
        registered.enabled
            && registered.manifest.service_mode == ComponentServiceMode::WorkspaceService
            && compile_author_manifest(author).is_ok_and(|manifest| manifest == registered.manifest)
            && self
                .dependencies
                .resolve(&registered.manifest)
                .is_ok_and(|resolution| resolution.ready)
    }

    pub fn catalog_for_page(
        &self,
        page: &WorkspacePageDeclaration,
    ) -> Result<ComponentCatalogSnapshot, &'static str> {
        self.catalog_for_page_internal(page, None)
    }

    pub(crate) fn supports_component_with_standard_tools(
        &self,
        component_id: &str,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> bool {
        self.standard_tool_support(component_id, context)
            .is_ok_and(|support| support.ready)
    }

    pub(crate) fn catalog_for_page_with_standard_tools(
        &self,
        page: &WorkspacePageDeclaration,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Result<ComponentCatalogSnapshot, &'static str> {
        self.catalog_for_page_internal(page, Some(context))
    }

    pub(crate) fn authorization_definitions(
        &self,
        published: &BTreeSet<String>,
    ) -> Result<Vec<yichen_server::ServerPermissionDefinition>, &'static str> {
        self.authorization_definitions_internal(published, None)
    }

    pub(crate) fn authorization_definitions_with_standard_tools(
        &self,
        published: &BTreeSet<String>,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Result<Vec<yichen_server::ServerPermissionDefinition>, &'static str> {
        context.verify_source()?;
        self.authorization_definitions_internal(published, Some(context))
    }

    fn authorization_definitions_internal(
        &self,
        published: &BTreeSet<String>,
        context: Option<&RemoteComponentStandardToolContext<'_>>,
    ) -> Result<Vec<yichen_server::ServerPermissionDefinition>, &'static str> {
        use yichen_components::ComponentRegistrationSource;
        let catalog = self
            .registry
            .snapshot()
            .map_err(|_| "remote.component_catalog_unavailable")?;
        catalog
            .components
            .into_iter()
            .map(|component| {
                let registered = self
                    .registry
                    .resolve(&catalog.catalog, &component.component_id)
                    .map_err(|_| "remote.component_catalog_unavailable")?;
                let provider = match &registered.source {
                    ComponentRegistrationSource::SystemRelease { provider_id, .. }
                    | ComponentRegistrationSource::TrustedLocal { provider_id, .. }
                    | ComponentRegistrationSource::DeclarativeLocal { provider_id, .. } => {
                        provider_id.clone()
                    }
                    ComponentRegistrationSource::RemoteWorkspace { .. } => {
                        return Err("remote.component_catalog_unavailable");
                    }
                };
                Ok(yichen_server::ServerPermissionDefinition {
                    permission_id: format!("component:{}:use", component.component_id),
                    display_name: Some(registered.manifest.display_name.clone()),
                    definition_version: 1,
                    security_epoch: 1,
                    trusted_provider_id: provider,
                    security_definition_id: component_security_fingerprint(&registered)?,
                    published: published.contains(&component.component_id),
                    adapter_available: context.map_or_else(
                        || self.supports_component(&component.component_id),
                        |context| {
                            self.supports_component_with_standard_tools(
                                &component.component_id,
                                context,
                            )
                        },
                    ),
                })
            })
            .collect()
    }

    fn catalog_for_page_internal(
        &self,
        page: &WorkspacePageDeclaration,
        context: Option<&RemoteComponentStandardToolContext<'_>>,
    ) -> Result<ComponentCatalogSnapshot, &'static str> {
        page.validate()
            .map_err(|_| "remote.component_page_invalid")?;
        let mut snapshot = self
            .authors
            .enrich_snapshot(
                context
                    .map_or(&self.registry, |_| &self.network_registry)
                    .snapshot()
                    .map_err(|_| "remote.component_catalog_unavailable")?,
            )
            .map_err(|_| "remote.component_catalog_unavailable")?;
        snapshot.components.retain(|component| {
            context.map_or_else(
                || self.supports_component(&component.component_id),
                |context| {
                    self.supports_component_with_standard_tools(&component.component_id, context)
                },
            ) && page.components.iter().any(|slot| {
                slot.component_id == component.component_id
                    && slot.availability == WorkspacePageAvailability::Available
                    && slot.service_mode == Some(ComponentServiceMode::WorkspaceService)
                    && slot.required_version == component.component_version
            })
        });
        snapshot.catalog.catalog_hash = fingerprint(&json!({
            "source_catalog": snapshot.catalog, "workspace_id": page.workspace_id,
            "components": snapshot.components,
        }))?;
        snapshot
            .validate()
            .map_err(|_| "remote.component_catalog_unavailable")?;
        Ok(snapshot)
    }

    pub fn invoke(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        person_id: &str,
        device_id: &str,
        member_id: Option<&str>,
        page: &WorkspacePageDeclaration,
        now: u64,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        self.invoke_internal(
            invocation,
            idempotency,
            person_id,
            device_id,
            member_id,
            page,
            now,
            None,
        )
    }

    pub(crate) fn invoke_with_standard_tools(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        person_id: &str,
        device_id: &str,
        member_id: Option<&str>,
        page: &WorkspacePageDeclaration,
        now: u64,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        context.verify_source()?;
        self.invoke_internal(
            invocation,
            idempotency,
            person_id,
            device_id,
            member_id,
            page,
            now,
            Some(context),
        )
    }

    fn invoke_internal(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        person_id: &str,
        device_id: &str,
        member_id: Option<&str>,
        page: &WorkspacePageDeclaration,
        now: u64,
        context: Option<&RemoteComponentStandardToolContext<'_>>,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        invocation
            .validate()
            .map_err(|_| "remote.capability_arguments_invalid")?;
        if invocation.workspace_id != page.workspace_id
            || now == 0
            || (page.kind == WorkspaceEntryKind::Server) != member_id.is_some()
        {
            return Err("remote.capability_forbidden");
        }
        let (nonce, sequence, operation) =
            parse_operation(&invocation.action, invocation.arguments.clone())?;
        let external_adapter = operation.uses_external_adapter();
        if external_adapter && context.is_none() {
            return Err("remote.component_tool_adapter_unavailable");
        }
        let cleanup = matches!(
            operation,
            Operation::ViewRelease(_) | Operation::Close(_) | Operation::SessionClose
        );
        let catalog = self.catalog_for_page_internal(page, context)?;
        if !cleanup
            && !catalog
                .components
                .iter()
                .any(|component| component.component_id == invocation.content_id)
        {
            return Err("remote.capability_forbidden");
        }
        validate_nonce(&nonce)?;
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: person_id.to_owned(),
            device: device_id.to_owned(),
            member: member_id.map(str::to_owned),
            nonce,
        };
        let owner = session.owner(&invocation.content_id);
        validate_owner_context(&owner, now)?;
        let mutation = operation.is_mutation();
        let sequence = if mutation {
            sequence
                .filter(|value| *value > 0 && *value <= 9_007_199_254_740_991)
                .ok_or("remote.component_sequence_invalid")?
        } else {
            if sequence.is_some() {
                return Err("remote.component_sequence_invalid");
            }
            0
        };
        if invocation.effect
            != if mutation {
                RemoteRequestEffect::Mutation
            } else {
                RemoteRequestEffect::ReadOnly
            }
        {
            return Err("remote.capability_effect_mismatch");
        }
        let invocation_fingerprint = fingerprint(invocation)?;
        let replay_key = if mutation {
            let context = idempotency.ok_or("remote.idempotency_required")?;
            context
                .validate()
                .map_err(|_| "remote.idempotency_invalid")?;
            if context.scope != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
                || invocation.idempotency_key.as_deref() != Some(context.key.as_str())
                || context.request_fingerprint != invocation_fingerprint
            {
                return Err("remote.idempotency_binding_invalid");
            }
            Some(ReplayKey {
                session: session.clone(),
                key: context.key.clone(),
            })
        } else {
            if idempotency.is_some() || invocation.idempotency_key.is_some() {
                return Err("remote.idempotency_invalid");
            }
            None
        };
        let expires_at = now
            .checked_add(IDLE_TTL_MS)
            .ok_or("remote.component_time_invalid")?;
        let use_key = UseKey {
            session: session.clone(),
            component: invocation.content_id.clone(),
        };
        let user_data_intent = if operation.user_data_reference_request().is_some() {
            Some(ComponentUserDataFinalizationIntent {
                client_session_id: session.nonce.clone(),
                control_idempotency_key: replay_key
                    .as_ref()
                    .ok_or("remote.idempotency_required")?
                    .key
                    .clone(),
                invocation_fingerprint: invocation_fingerprint.clone(),
                mutation_sequence: sequence,
            })
        } else {
            None
        };
        let mut user_data_observation: Option<
            standard_tools::RemoteComponentUserDataObservation<'_>,
        > = None;
        let mut continuation = None;
        let mut state = loop {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "remote.component_state_unavailable")?;
            self.cleanup_locked(&mut state, now)?;
            let retired =
                is_retired(state.sessions.get(&session)) || is_retired(state.uses.get(&use_key));
            if retired && !operation.can_replay_retired() {
                return Err("remote.component_session_closed");
            }
            let mut retrying_no_dispatch = false;
            let mut cached_unknown = false;
            if let Some(key) = &replay_key {
                if let Some(replay) = state.replays.get(key) {
                    if replay.fingerprint != invocation_fingerprint
                        || Some(replay.transport_fingerprint.as_str())
                            != idempotency.map(|value| value.request_fingerprint.as_str())
                        || replay.sequence != sequence
                    {
                        return Err("remote.idempotency_conflict");
                    }
                    match &replay.outcome {
                        ReplayOutcome::InFlight => {
                            return Err("remote.component_operation_pending");
                        }
                        ReplayOutcome::Complete(outcome) => {
                            if user_data_intent.is_some()
                                && matches!(outcome, Err("remote.mutation_effect_uncertain"))
                            {
                                cached_unknown = true;
                            } else {
                                return outcome
                                    .clone()
                                    .map(|result| (result, Some(IdempotencyResultOrigin::Reused)));
                            }
                        }
                        ReplayOutcome::RetryableNoDispatch => {
                            if sequence != state.highwater.get(&session).copied().unwrap_or(0) {
                                return Err("remote.idempotency_expired");
                            }
                            retrying_no_dispatch = true;
                        }
                    }
                }
            }
            if let Some(intent) = &user_data_intent {
                if user_data_observation.is_none() && continuation.is_none() {
                    drop(state);
                    let observed = self.observe_user_data_continuation(
                        context.ok_or("remote.component_tool_adapter_unavailable")?,
                        &owner,
                        operation
                            .user_data_reference_request()
                            .ok_or("remote.capability_arguments_invalid")?,
                        intent,
                    );
                    #[cfg(test)]
                    user_data_finalization_diagnostic("observe", &observed);
                    user_data_observation = Some(observed?);
                    continue;
                }
                if let Some(observation) = &user_data_observation {
                    if let Some(phase) = observation.phase() {
                        drop(state);
                        observation.verify_current(
                            context.ok_or("remote.component_tool_adapter_unavailable")?,
                        )?;
                        if cached_unknown && phase != ComponentUserDataFinalizationPhase::Applied {
                            return Err("remote.mutation_effect_uncertain");
                        }
                        let data = match standard_tools::phase_outcome(phase)? {
                            RemoteComponentAdapterOutcome::Complete(data) => data,
                            RemoteComponentAdapterOutcome::RetryableNoDispatch => {
                                return Err("remote.mutation_effect_uncertain");
                            }
                        };
                        let result = WorkspaceRemoteCapabilityInvokeResult {
                            content_id: invocation.content_id.clone(),
                            action: invocation.action.clone(),
                            data,
                        };
                        result
                            .validate()
                            .map_err(|_| "remote.component_result_invalid")?;
                        if let Some(key) = &replay_key {
                            let mut state = self
                                .state
                                .lock()
                                .map_err(|_| "remote.component_state_unavailable")?;
                            upgrade_unknown_replay(
                                &mut state,
                                key,
                                &invocation_fingerprint,
                                sequence,
                                &result,
                            );
                        }
                        return Ok((result, Some(IdempotencyResultOrigin::Reused)));
                    }
                }
                if cached_unknown {
                    return Err("remote.mutation_effect_uncertain");
                }
            }
            if replay_key.is_some()
                && !retrying_no_dispatch
                && sequence <= state.highwater.get(&session).copied().unwrap_or(0)
            {
                return Err("remote.idempotency_expired");
            }
            if continuation.is_none() {
                if let Some(request) = operation.asset_reference_request() {
                    // A stored result remains authoritative after display
                    // closure. New finalization first proves its accepted task
                    // outside this lock, then rechecks the original replay race.
                    drop(state);
                    let prepared = self.prepare_asset_continuation(
                        context.ok_or("remote.component_tool_adapter_unavailable")?,
                        &owner,
                        request,
                    );
                    #[cfg(test)]
                    asset_reference_diagnostic("asset_prepare", &prepared);
                    continuation = Some(PreparedRemoteComponentContinuation::Asset(prepared?));
                    continue;
                }
                if let Some(request) = operation.user_data_reference_request() {
                    drop(state);
                    let verified = self.verify_user_data_continuation(
                        context.ok_or("remote.component_tool_adapter_unavailable")?,
                        user_data_observation
                            .take()
                            .ok_or("component.user_data_bulk_binding_invalid")?,
                        request,
                    );
                    #[cfg(test)]
                    user_data_finalization_diagnostic("verify", &verified);
                    continuation = Some(PreparedRemoteComponentContinuation::UserData(verified?));
                    continue;
                }
            }
            if retired && continuation.is_none() {
                return Err("remote.component_session_closed");
            }
            break state;
        };
        if mutation && !cleanup && use_has_inflight_mutation(&state, &use_key) {
            return Err("remote.component_operation_pending");
        }
        if replay_key
            .as_ref()
            .is_some_and(|key| !state.replays.contains_key(key))
            && state.replays.len() >= MAX_REPLAYS
        {
            admit_replay_capacity(&mut state)?;
        }
        if continuation.is_some() {
            retain_accepted_use(&mut state.sessions, session.clone(), MAX_SESSIONS, now)?;
            retain_accepted_use(&mut state.uses, use_key.clone(), MAX_USE_KEYS, now)?;
        } else {
            admit_use(&mut state.sessions, session.clone(), MAX_SESSIONS, now)?;
            admit_use(&mut state.uses, use_key.clone(), MAX_USE_KEYS, now)?;
        }
        if mutation {
            state.highwater.insert(session.clone(), sequence);
        }
        let holds_instance_admission = external_adapter && continuation.is_none();
        if external_adapter {
            if holds_instance_admission {
                begin_use_operations(&mut state, &session, &use_key)?;
            }
            if let Some(key) = &replay_key {
                state.replays.insert(
                    key.clone(),
                    Replay {
                        component: invocation.content_id.clone(),
                        fingerprint: invocation_fingerprint.clone(),
                        transport_fingerprint: idempotency
                            .ok_or("remote.idempotency_required")?
                            .request_fingerprint
                            .clone(),
                        expires_at,
                        sequence,
                        created_at: now,
                        outcome: ReplayOutcome::InFlight,
                    },
                );
            }
        }
        let mut completed_at = now;
        let executed = if external_adapter {
            drop(state);
            let started = Instant::now();
            // The existing replay slot is reserved before I/O. A panicked
            // worker cannot leave an endlessly pending, redispatchable intent.
            let executed = execute_adapter_safely(mutation, || {
                self.execute_external_adapter(&operation, context, &owner, continuation.take(), now)
            });
            let mut finalization_failed = false;
            state = self.state.lock().unwrap_or_else(|poisoned| {
                finalization_failed = true;
                poisoned.into_inner()
            });
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            completed_at = now.saturating_add(elapsed);
            if holds_instance_admission {
                finish_use_operations(&mut state, &session, &use_key, completed_at);
            }
            if finalization_failed {
                Err(if mutation {
                    "remote.mutation_effect_uncertain"
                } else {
                    "remote.component_state_unavailable"
                })
            } else {
                let cleanup = self.cleanup_locked(&mut state, completed_at);
                executed.and_then(|data| {
                    cleanup.map_err(|error| {
                        if mutation && matches!(&data, RemoteComponentAdapterOutcome::Complete(_)) {
                            "remote.mutation_effect_uncertain"
                        } else {
                            error
                        }
                    })?;
                    Ok(data)
                })
            }
        } else {
            self.execute(
                &mut state, &operation, invocation, &owner, &session, &catalog, now,
            )
            .map(RemoteComponentAdapterOutcome::Complete)
        };
        let retryable_no_dispatch = mutation
            && matches!(
                &executed,
                Ok(RemoteComponentAdapterOutcome::RetryableNoDispatch)
            );
        let outcome = executed.and_then(|data| {
            let data = match data {
                RemoteComponentAdapterOutcome::Complete(value) => value,
                RemoteComponentAdapterOutcome::RetryableNoDispatch => {
                    return Err("remote.operation_pending");
                }
            };
            let result = WorkspaceRemoteCapabilityInvokeResult {
                content_id: invocation.content_id.clone(),
                action: invocation.action.clone(),
                data,
            };
            result.validate().map_err(|_| {
                if external_adapter && mutation {
                    "remote.mutation_effect_uncertain"
                } else {
                    "remote.component_result_too_large"
                }
            })?;
            Ok(result)
        });
        if let Some(key) = replay_key {
            state.replays.insert(
                key,
                Replay {
                    component: invocation.content_id.clone(),
                    fingerprint: invocation_fingerprint,
                    transport_fingerprint: idempotency
                        .ok_or("remote.idempotency_required")?
                        .request_fingerprint
                        .clone(),
                    expires_at: completed_at.saturating_add(IDLE_TTL_MS),
                    sequence,
                    created_at: now,
                    outcome: if retryable_no_dispatch {
                        ReplayOutcome::RetryableNoDispatch
                    } else {
                        ReplayOutcome::Complete(outcome.clone())
                    },
                },
            );
        }
        outcome.map(|result| {
            (
                result,
                mutation.then_some(IdempotencyResultOrigin::Executed),
            )
        })
    }

    pub fn close_request_session(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        person_id: &str,
        device_id: &str,
        member_id: Option<&str>,
        now: u64,
    ) -> Result<(), &'static str> {
        let nonce = invocation
            .arguments
            .get("client_session_id")
            .and_then(Value::as_str)
            .ok_or("remote.capability_arguments_invalid")?;
        validate_nonce(nonce)?;
        let session = SessionKey {
            workspace: invocation.workspace_id.clone(),
            person: person_id.to_owned(),
            device: device_id.to_owned(),
            member: member_id.map(str::to_owned),
            nonce: nonce.to_owned(),
        };
        validate_owner_context(&session.owner(&invocation.content_id), now)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "remote.component_state_unavailable")?;
        self.retire_session(&mut state, &session, &invocation.content_id, now)
    }

    pub fn cleanup_idle(&self, now: u64) -> Result<(), &'static str> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => return Err("remote.component_state_unavailable"),
        };
        self.cleanup_locked(&mut state, now)
    }

    #[cfg(test)]
    pub(crate) fn fixture_live_member_instances(
        &self,
        member_id: &str,
        component_id: &str,
    ) -> Result<usize, &'static str> {
        let state = self
            .state
            .lock()
            .map_err(|_| "remote.component_state_unavailable")?;
        let mut live = 0;
        for (instance_id, owner) in &state.owners {
            if owner.member_id.as_deref() != Some(member_id) || owner.component_id != component_id {
                continue;
            }
            match self.instances.get_network_instance(instance_id, owner) {
                Ok(_) => live += 1,
                Err(error)
                    if error.kind() == ComponentInstanceManagerErrorKind::InstanceUnknown => {}
                Err(_) => return Err("remote.component_state_unavailable"),
            }
        }
        Ok(live)
    }

    fn execute(
        &self,
        state: &mut RemoteState,
        operation: &Operation,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        owner: &NetworkComponentInstanceOwner,
        session: &SessionKey,
        catalog: &ComponentCatalogSnapshot,
        now: u64,
    ) -> Result<Value, &'static str> {
        match operation {
            Operation::Catalog => value(catalog),
            Operation::Create(request) => {
                request
                    .validate()
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                if request.component_id != owner.component_id || request.catalog != catalog.catalog
                {
                    return Err("component.catalog_stale");
                }
                let mut request = request.clone();
                request.catalog = self
                    .network_registry
                    .snapshot()
                    .map_err(|_| "remote.component_catalog_unavailable")?
                    .catalog;
                let created = self
                    .instances
                    .create_network_transient(
                        &self.network_registry,
                        &request,
                        &TrustedComponentInstanceContext {
                            person_id: owner.person_id.clone(),
                            workspace_id: owner.workspace_id.clone(),
                            desktop_session_id: owner.client_session_id.clone(),
                            created_at_unix_ms: now,
                        },
                        &self.dependencies,
                        owner,
                        now,
                    )
                    .map_err(|error| match error.kind() {
                        ComponentInstanceManagerErrorKind::InstanceLimitReached => {
                            "remote.component_instance_capacity_reached"
                        }
                        _ => "remote.component_create_failed",
                    })?;
                if let Some(record) = &created.instance {
                    state
                        .owners
                        .insert(record.instance_id.clone(), owner.clone());
                    let result = self.with_instance(&record.instance_id, owner, now, || {
                        self.runtime
                            .create_or_reuse(&InstanceCreateRequest {
                                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                                owner_kind: InstanceOwnerKind::Component,
                                owner_id: record.component_id.clone(),
                                instance_id: record.instance_id.clone(),
                                person_id: record.person_id.clone(),
                                workspace_id: record.workspace_id.clone(),
                            })
                            .map_err(|_| "remote.component_runtime_unavailable")?;
                        self.commands
                            .allow_instance(&record.instance_id, &record.person_id)?;
                        Ok(())
                    });
                    if let Err(error) = result {
                        if created.status == ComponentInstanceCreateStatus::Created {
                            retire_use(state, session, &owner.component_id, now)?;
                            if let Some(removed) = self
                                .instances
                                .release_network_instance(&record.instance_id, owner)
                                .map_err(|_| "remote.component_cleanup_unavailable")?
                            {
                                state
                                    .pending_purge
                                    .insert(removed.instance_id.clone(), removed);
                            }
                            self.purge_pending(state)?;
                        }
                        return Err(error);
                    }
                }
                value(&created)
            }
            Operation::StatusGet(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    request
                        .validate()
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                    value(
                        &self
                            .runtime
                            .get(&InstanceAccessRequest {
                                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                                instance_id: request.instance_id.clone(),
                                person_id: owner.person_id.clone(),
                                workspace_id: owner.workspace_id.clone(),
                            })
                            .map_err(|_| "remote.component_runtime_unavailable")?,
                    )
                })
            }
            Operation::StatusPublish(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    request
                        .validate()
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                    let author = self
                        .authors
                        .manifest(&owner.component_id)
                        .ok_or("remote.component_unavailable")?;
                    validate_author_component_status(author, &request.status)
                        .map_err(|_| "component.instance_status_request_invalid")?;
                    value(
                        &self
                            .runtime
                            .publish_status(&InstanceStatusPublishRequest {
                                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                                instance_id: request.instance_id.clone(),
                                person_id: owner.person_id.clone(),
                                workspace_id: owner.workspace_id.clone(),
                                expected_revision: request.expected_runtime_revision,
                                status: request.status.clone(),
                            })
                            .map_err(|_| "component.instance_status_revision_conflict")?,
                    )
                })
            }
            Operation::ContentGet(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    value(
                        &self
                            .content
                            .get(request, &owner.person_id, &owner.workspace_id)?,
                    )
                })
            }
            Operation::ContentPublish(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    if request.component_id != owner.component_id {
                        return Err("remote.component_access_denied");
                    }
                    value(
                        &self
                            .content
                            .publish(request, &owner.person_id, &owner.workspace_id)?,
                    )
                })
            }
            Operation::ContentPatchReject(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    if request.component_id != owner.component_id {
                        return Err("remote.component_access_denied");
                    }
                    value(&self.content.reject_patch(
                        request,
                        &owner.person_id,
                        &owner.workspace_id,
                    )?)
                })
            }
            Operation::CommandPull(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    value(
                        &self
                            .commands
                            .pull(request, &owner.person_id, &owner.workspace_id)?,
                    )
                })
            }
            Operation::CommandAck(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    value(&self.commands.acknowledge(
                        request,
                        &owner.person_id,
                        &owner.workspace_id,
                    )?)
                })
            }
            Operation::ViewActivate(request) => {
                self.with_instance(&request.instance_id, owner, now, || {
                    let style = self
                        .authors
                        .resolve_style(
                            &owner.component_id,
                            &request.view_id,
                            &request.viewport_style_id,
                        )
                        .map_err(|_| "component.view_style_not_found")?;
                    value(
                        &self
                            .bindings
                            .activate_network(
                                &self.instances,
                                request,
                                &view_context(owner),
                                &style,
                                owner,
                            )
                            .map_err(|error| {
                                crate::component_host::map_view_binding_error(error.kind())
                            })?,
                    )
                })
            }
            Operation::ViewRelease(request) => {
                let (component, instance) = self
                    .bindings
                    .diagnostic_owner(&request.binding_id)
                    .map_err(|_| "component.view_unavailable")?
                    .ok_or("component.view_binding_not_found")?;
                if component != owner.component_id {
                    return Err("remote.component_access_denied");
                }
                self.with_instance(&instance, owner, now, || {
                    value(
                        &self
                            .bindings
                            .release(request, &view_context(owner))
                            .map_err(|error| {
                                crate::component_host::map_view_binding_error(error.kind())
                            })?,
                    )
                })
            }
            Operation::Close(request) => {
                request
                    .validate()
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                self.instances
                    .get_network_instance(&request.instance_id, owner)
                    .map_err(|_| "remote.component_access_denied")?;
                retire_use(state, session, &owner.component_id, now)?;
                self.cleanup_locked(state, now)?;
                Ok(json!({"instance_id":request.instance_id,"closed":true}))
            }
            Operation::SessionClose => {
                self.retire_session(state, session, &invocation.content_id, now)?;
                Ok(json!({"closed":true}))
            }
            Operation::StandardToolSupport(_)
            | Operation::MemberData(_)
            | Operation::StandardTool(_) => Err("remote.component_tool_adapter_unavailable"),
        }
    }

    fn execute_external_adapter(
        &self,
        operation: &Operation,
        context: Option<&RemoteComponentStandardToolContext<'_>>,
        owner: &NetworkComponentInstanceOwner,
        continuation: Option<PreparedRemoteComponentContinuation<'_>>,
        now: u64,
    ) -> Result<RemoteComponentAdapterOutcome, &'static str> {
        let context = context.ok_or("remote.component_tool_adapter_unavailable")?;
        match operation {
            Operation::StandardToolSupport(request) => self
                .with_instance(&request.instance_id, owner, now, || {
                    request
                        .validate()
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                    value(&self.standard_tool_support(&owner.component_id, context)?)
                })
                .map(RemoteComponentAdapterOutcome::Complete),
            Operation::MemberData(operation) => {
                let stores = context
                    .member_data
                    .ok_or("remote.component_tool_adapter_unavailable")?;
                self.invoke_member_data(
                    stores,
                    context.identity,
                    context.captured_host,
                    owner,
                    operation,
                    now,
                )
                .map(RemoteComponentAdapterOutcome::Complete)
            }
            Operation::StandardTool(operation) => {
                if let Some(request) = operation.asset_reference_request() {
                    let Some(PreparedRemoteComponentContinuation::Asset(continuation)) =
                        continuation
                    else {
                        return Err("component.file_asset_scope_mismatch");
                    };
                    self.execute_asset_continuation(context, &continuation, request)
                } else if operation.user_data_reference_request().is_some() {
                    let Some(PreparedRemoteComponentContinuation::UserData(continuation)) =
                        continuation
                    else {
                        return Err("component.user_data_bulk_binding_invalid");
                    };
                    self.execute_user_data_continuation(context, continuation, now)
                } else {
                    self.execute_standard_tool(context, owner, operation, now)
                }
            }
            _ => Err("remote.capability_action_unavailable"),
        }
    }

    fn with_instance<T>(
        &self,
        instance_id: &str,
        owner: &NetworkComponentInstanceOwner,
        now: u64,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let guard = self
            .instances
            .begin_network_operation(instance_id, owner, now)
            .map_err(|_| "remote.component_access_denied")?;
        let started = Instant::now();
        let outcome = operation();
        if outcome.is_ok() {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            guard
                .finish(now.saturating_add(elapsed))
                .map_err(|_| "remote.component_state_unavailable")?;
        }
        outcome
    }

    fn retire_session(
        &self,
        state: &mut RemoteState,
        session: &SessionKey,
        component: &str,
        now: u64,
    ) -> Result<(), &'static str> {
        let expires_at = now
            .checked_add(IDLE_TTL_MS)
            .ok_or("remote.component_time_invalid")?;
        if !state.sessions.contains_key(session) && state.sessions.len() >= MAX_SESSIONS {
            return Err("remote.component_session_capacity_reached");
        }
        let active_operations = active_operations(state.sessions.get(session));
        state.sessions.insert(
            session.clone(),
            UseState::Retired {
                expires_at,
                active_operations,
            },
        );
        for (key, use_state) in &mut state.uses {
            if &key.session == session {
                *use_state = UseState::Retired {
                    expires_at,
                    active_operations: active_operations_of(*use_state),
                };
            }
        }
        if active_operations == 0 {
            let removed = self
                .instances
                .release_network_session(&session.owner(component))
                .map_err(|_| "remote.component_cleanup_unavailable")?;
            for record in removed {
                state
                    .pending_purge
                    .insert(record.instance_id.clone(), record);
            }
        }
        self.cleanup_locked(state, now)
    }

    fn release_retired_uses(&self, state: &mut RemoteState) -> Result<(), &'static str> {
        for (instance_id, owner) in &state.owners {
            let session = SessionKey {
                workspace: owner.workspace_id.clone(),
                person: owner.person_id.clone(),
                device: owner.device_id.clone(),
                member: owner.member_id.clone(),
                nonce: owner.client_session_id.clone(),
            };
            let key = UseKey {
                session: session.clone(),
                component: owner.component_id.clone(),
            };
            if (is_retired(state.sessions.get(&session)) || is_retired(state.uses.get(&key)))
                && active_operations(state.uses.get(&key)) == 0
            {
                if let Some(record) = self
                    .instances
                    .release_network_instance(instance_id, owner)
                    .map_err(|_| "remote.component_cleanup_unavailable")?
                {
                    state
                        .pending_purge
                        .insert(record.instance_id.clone(), record);
                }
            }
        }
        Ok(())
    }

    fn cleanup_locked(&self, state: &mut RemoteState, now: u64) -> Result<(), &'static str> {
        if now == 0 {
            return Err("remote.component_time_invalid");
        }
        let expires_at = now
            .checked_add(IDLE_TTL_MS)
            .ok_or("remote.component_time_invalid")?;
        state.replays.retain(|_, replay| {
            matches!(replay.outcome, ReplayOutcome::InFlight) || replay.expires_at > now
        });
        expire_uses(&mut state.sessions, now, expires_at);
        expire_uses(&mut state.uses, now, expires_at);
        let sessions = &state.sessions;
        let replays = &state.replays;
        state.highwater.retain(|session, _| {
            sessions.contains_key(session)
                || replays.iter().any(|(key, replay)| {
                    &key.session == session && matches!(replay.outcome, ReplayOutcome::InFlight)
                })
        });
        self.release_retired_uses(state)?;
        // An admitted call can be between the replay reservation and its sole
        // child-owned lease. Maintenance must not delete that current instance.
        let removed = if state
            .uses
            .values()
            .any(|state| active_operations_of(*state) > 0)
        {
            Vec::new()
        } else {
            self.instances
                .cleanup_idle_network_instances(now)
                .map_err(|_| "remote.component_cleanup_unavailable")?
        };
        for record in removed {
            if let Some(owner) = state.owners.get(&record.instance_id).cloned() {
                let session = SessionKey {
                    workspace: owner.workspace_id.clone(),
                    person: owner.person_id.clone(),
                    device: owner.device_id.clone(),
                    member: owner.member_id.clone(),
                    nonce: owner.client_session_id.clone(),
                };
                retire_use(state, &session, &owner.component_id, now)?;
            }
            state
                .pending_purge
                .insert(record.instance_id.clone(), record);
        }
        self.purge_pending(state)
    }

    fn purge_pending(&self, state: &mut RemoteState) -> Result<(), &'static str> {
        let mut failed = false;
        let owners = &mut state.owners;
        state.pending_purge.retain(|id, record| {
            let runtime = self
                .runtime
                .remove_instance(id, &record.person_id, &record.workspace_id);
            let content = self.content.clear_instance(id);
            let bindings = self.bindings.purge_instances(std::slice::from_ref(id));
            let commands =
                self.commands
                    .purge_retired_instance(id, &record.person_id, &record.workspace_id);
            let preserve =
                runtime.is_err() || content.is_err() || bindings.is_err() || commands.is_err();
            if !preserve {
                owners.remove(id);
            }
            failed |= preserve;
            preserve
        });
        if failed {
            Err("remote.component_cleanup_unavailable")
        } else {
            Ok(())
        }
    }
}

pub(crate) fn is_cleanup_action(action: &str) -> bool {
    matches!(
        action,
        "component.view_release" | "component.instance_close" | "component.session_close"
    )
}

pub fn is_component_action(action: &str) -> bool {
    RemoteComponentService::is_component_action(action)
}

pub fn embedded_component_supported(component_id: &str) -> bool {
    RemoteComponentService::embedded_component_supported(component_id)
}

pub(crate) fn embedded_component_projection_candidate(component_id: &str) -> bool {
    RemoteComponentService::embedded_component_projection_candidate(component_id)
}

fn component_security_fingerprint(
    registered: &yichen_components::RegisteredComponent,
) -> Result<String, &'static str> {
    let manifest = &registered.manifest;
    fingerprint(
        &json!({"source": registered.source, "provider_id": manifest.provider_id,
        "trust_level": manifest.trust_level, "instance_policy": manifest.instance_policy,
        "instance_scope": manifest.instance_scope, "workspace_applicability": manifest.workspace_applicability,
        "service_mode": manifest.service_mode, "temporary_identity_allowed": manifest.temporary_identity_allowed,
        "dependencies": manifest.dependencies,
        "execution": manifest.views.iter().map(|view| (&view.render_target, &view.tool_feature_slices, &view.submit_commands)).collect::<Vec<_>>() }),
    )
}

fn author_is_supported(author: &ComponentAuthorManifest) -> bool {
    author.instance_rules.service_mode == ComponentServiceMode::WorkspaceService
        && author.content.backend_capability_requirements.is_empty()
        && author.content.tool_requirements.is_empty()
        && author.content.surfaces.iter().all(|surface| {
            surface.submit_commands.is_empty() && surface.tool_feature_slices.is_empty()
        })
        && author
            .content
            .render_targets
            .iter()
            .all(|target| matches!(target, ComponentAuthorRenderTarget::HostBuiltin { .. }))
        && compile_author_manifest(author).is_ok_and(|manifest| {
            manifest.dependencies.is_empty()
                && manifest.views.iter().all(|view| {
                    matches!(
                        view.render_target,
                        ComponentRenderTarget::HostBuiltin { .. }
                    )
                })
        })
}

fn view_context(owner: &NetworkComponentInstanceOwner) -> TrustedComponentViewContext {
    TrustedComponentViewContext {
        person_id: owner.person_id.clone(),
        workspace_id: owner.workspace_id.clone(),
        desktop_session_id: owner.client_session_id.clone(),
    }
}

fn validate_owner_context(
    owner: &NetworkComponentInstanceOwner,
    now: u64,
) -> Result<(), &'static str> {
    owner
        .validate()
        .map_err(|_| "remote.component_actor_invalid")?;
    InstanceCreateRequest {
        contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
        owner_kind: InstanceOwnerKind::Component,
        owner_id: owner.component_id.clone(),
        instance_id: "remote-validation".to_owned(),
        person_id: owner.person_id.clone(),
        workspace_id: owner.workspace_id.clone(),
    }
    .validate()
    .map_err(|_| "remote.component_actor_invalid")?;
    if owner.device_id.trim().is_empty()
        || owner.device_id.len() > 160
        || now == 0
        || now > 9_007_199_254_740_991
    {
        return Err("remote.component_actor_invalid");
    }
    Ok(())
}

fn validate_nonce(nonce: &str) -> Result<(), &'static str> {
    if nonce.len() == 32
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err("remote.component_client_session_invalid")
    }
}

fn parse_operation(
    action: &str,
    arguments: Value,
) -> Result<(String, Option<u64>, Operation), &'static str> {
    fn request<T: DeserializeOwned>(
        arguments: Value,
        wrap: impl FnOnce(T) -> Operation,
    ) -> Result<(String, Option<u64>, Operation), &'static str> {
        let value: RequestArguments<T> =
            serde_json::from_value(arguments).map_err(|_| "remote.capability_arguments_invalid")?;
        Ok((
            value.client_session_id,
            value.mutation_sequence,
            wrap(value.request),
        ))
    }
    match action {
        "component.catalog" | "component.session_close" => {
            let value: SessionArguments = serde_json::from_value(arguments)
                .map_err(|_| "remote.capability_arguments_invalid")?;
            Ok((
                value.client_session_id,
                value.mutation_sequence,
                if action == "component.catalog" {
                    Operation::Catalog
                } else {
                    Operation::SessionClose
                },
            ))
        }
        "component.instance_create" => request(arguments, Operation::Create),
        "component.standard_tool_support" => request(arguments, Operation::StandardToolSupport),
        "component.instance_status_get" => request(arguments, Operation::StatusGet),
        "component.instance_status_publish" => request(arguments, Operation::StatusPublish),
        "component.content_get" => request(arguments, Operation::ContentGet),
        "component.content_publish" => request(arguments, Operation::ContentPublish),
        "component.content_patch_reject" => request(arguments, Operation::ContentPatchReject),
        "component.instance_command_pull" => request(arguments, Operation::CommandPull),
        "component.instance_command_ack" => request(arguments, Operation::CommandAck),
        "component.view_activate" => request(arguments, Operation::ViewActivate),
        "component.view_release" => request(arguments, Operation::ViewRelease),
        "component.instance_close" => request(arguments, Operation::Close),
        _ if MemberComponentDataOperation::is_action(action) => {
            let (nonce, sequence, request): (String, Option<u64>, Value) = {
                let value: RequestArguments<Value> = serde_json::from_value(arguments)
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                (
                    value.client_session_id,
                    value.mutation_sequence,
                    value.request,
                )
            };
            Ok((
                nonce,
                sequence,
                Operation::MemberData(MemberComponentDataOperation::parse(action, request)?),
            ))
        }
        _ if RemoteComponentStandardToolOperation::is_action(action) => {
            let value: RequestArguments<Value> = serde_json::from_value(arguments)
                .map_err(|_| "remote.capability_arguments_invalid")?;
            Ok((
                value.client_session_id,
                value.mutation_sequence,
                Operation::StandardTool(RemoteComponentStandardToolOperation::parse(
                    action,
                    value.request,
                )?),
            ))
        }
        _ => Err("remote.capability_action_unavailable"),
    }
}

fn value(value: &impl Serialize) -> Result<Value, &'static str> {
    serde_json::to_value(value).map_err(|_| "remote.component_result_invalid")
}

#[cfg(test)]
fn user_data_finalization_diagnostic<T>(phase: &'static str, result: &Result<T, &'static str>) {
    eprintln!(
        "component userdata finalize evidence: phase={} outcome={} code={}",
        phase,
        if result.is_ok() { "Succeeded" } else { "Failed" },
        result.as_ref().err().copied().unwrap_or("none"),
    );
}

#[cfg(test)]
pub(crate) fn asset_reference_diagnostic<T>(phase: &'static str, result: &Result<T, &'static str>) {
    let code = match result.as_ref().err().copied() {
        Some(code @ ("remote.component_access_denied"
        | "remote.component_tool_adapter_unavailable"
        | "remote.mutation_effect_uncertain"
        | "component.standard_tool_scope_denied"
        | "component.file_asset_scope_mismatch"
        | "component.file_asset_transfer_unavailable"
        | "component.file_asset_transfer_invalid"
        | "component.file_asset_content_unavailable"
        | "llm.workbench.caller_scope_invalid"
        | "llm.workbench.asset_binding_invalid"
        | "llm.workbench.asset_identifier_invalid"
        | "llm.workbench.asset_name_invalid"
        | "llm.workbench.asset_size_invalid"
        | "llm.workbench.asset_time_invalid"
        | "llm.workbench.asset_source_unavailable"
        | "llm.workbench.asset_content_unavailable"
        | "llm.workbench.asset_content_mismatch"
        | "llm.workbench.asset_store_unavailable"
        | "llm.workbench.asset_store_conflict"
        | "llm.workbench.asset_path_invalid"
        | "llm.workbench.asset_path_rejected")) => code,
        Some(_) => "other",
        None => "none",
    };
    eprintln!(
        "component asset finalize evidence: phase={} outcome={} code={}",
        phase,
        if result.is_ok() { "Succeeded" } else { "Failed" },
        code,
    );
}

pub(crate) fn fingerprint(value: &impl Serialize) -> Result<String, &'static str> {
    let canonical = serde_json::to_value(value).map_err(|_| "remote.component_result_invalid")?;
    Ok(format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&canonical).map_err(|_| "remote.component_result_invalid")?
        )
    ))
}

fn execute_adapter_safely<T>(
    mutation: bool,
    operation: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)).unwrap_or(Err(if mutation {
        "remote.mutation_effect_uncertain"
    } else {
        "remote.component_adapter_unavailable"
    }))
}

fn upgrade_unknown_replay(
    state: &mut RemoteState,
    key: &ReplayKey,
    invocation_fingerprint: &str,
    sequence: u64,
    result: &WorkspaceRemoteCapabilityInvokeResult,
) {
    if let Some(replay) = state.replays.get_mut(key) {
        if replay.fingerprint == invocation_fingerprint
            && replay.transport_fingerprint == invocation_fingerprint
            && replay.sequence == sequence
            && replay.component == result.content_id
            && matches!(
                &replay.outcome,
                ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain"))
            )
        {
            replay.outcome = ReplayOutcome::Complete(Ok(result.clone()));
        }
    }
}

fn admit_replay_capacity(state: &mut RemoteState) -> Result<(), &'static str> {
    if state.replays.len() < MAX_REPLAYS {
        return Ok(());
    }
    let oldest = state
        .replays
        .iter()
        .filter(|(_, replay)| !matches!(replay.outcome, ReplayOutcome::InFlight))
        .min_by_key(|(_, replay)| (replay.created_at, replay.sequence))
        .map(|(key, _)| key.clone())
        .ok_or("remote.component_operation_capacity_reached")?;
    state.replays.remove(&oldest);
    Ok(())
}

fn use_has_inflight_mutation(state: &RemoteState, key: &UseKey) -> bool {
    state.replays.iter().any(|(replay_key, replay)| {
        replay_key.session == key.session
            && replay.component == key.component
            && matches!(replay.outcome, ReplayOutcome::InFlight)
    })
}

fn is_retired(state: Option<&UseState>) -> bool {
    matches!(state, Some(UseState::Retired { .. }))
}

fn admit_use<K: Ord>(
    map: &mut BTreeMap<K, UseState>,
    key: K,
    limit: usize,
    now: u64,
) -> Result<(), &'static str> {
    if !map.contains_key(&key) && map.len() >= limit {
        return Err("remote.component_session_capacity_reached");
    }
    let active_operations = active_operations(map.get(&key));
    map.insert(
        key,
        UseState::Open {
            last_use: now,
            active_operations,
        },
    );
    Ok(())
}

fn retain_accepted_use<K: Ord>(
    map: &mut BTreeMap<K, UseState>,
    key: K,
    limit: usize,
    now: u64,
) -> Result<(), &'static str> {
    if map.contains_key(&key) {
        return Ok(());
    }
    if map.len() >= limit {
        return Err("remote.component_session_capacity_reached");
    }
    // A task receipt can retain a closed tombstone, never a new window grant.
    map.insert(
        key,
        UseState::Retired {
            expires_at: now
                .checked_add(IDLE_TTL_MS)
                .ok_or("remote.component_time_invalid")?,
            active_operations: 0,
        },
    );
    Ok(())
}

fn retire_use(
    state: &mut RemoteState,
    session: &SessionKey,
    component: &str,
    now: u64,
) -> Result<(), &'static str> {
    let key = UseKey {
        session: session.clone(),
        component: component.to_owned(),
    };
    if !state.uses.contains_key(&key) && state.uses.len() >= MAX_USE_KEYS {
        return Err("remote.component_session_capacity_reached");
    }
    let active_operations = active_operations(state.uses.get(&key));
    state.uses.insert(
        key,
        UseState::Retired {
            active_operations,
            expires_at: now
                .checked_add(IDLE_TTL_MS)
                .ok_or("remote.component_time_invalid")?,
        },
    );
    Ok(())
}

fn expire_uses<K: Ord>(map: &mut BTreeMap<K, UseState>, now: u64, expires_at: u64) {
    map.retain(|_, state| match state {
        UseState::Open {
            last_use,
            active_operations: 0,
        } if now.saturating_sub(*last_use) >= IDLE_TTL_MS => {
            *state = UseState::Retired {
                expires_at,
                active_operations: 0,
            };
            true
        }
        UseState::Retired {
            expires_at,
            active_operations,
        } => *active_operations > 0 || *expires_at > now,
        UseState::Open { .. } => true,
    });
}

fn active_operations(state: Option<&UseState>) -> u32 {
    state.copied().map(active_operations_of).unwrap_or(0)
}

fn active_operations_of(state: UseState) -> u32 {
    match state {
        UseState::Open {
            active_operations, ..
        }
        | UseState::Retired {
            active_operations, ..
        } => active_operations,
    }
}

fn change_active_operations(state: &mut UseState, active: u32) {
    match state {
        UseState::Open {
            active_operations, ..
        }
        | UseState::Retired {
            active_operations, ..
        } => *active_operations = active,
    }
}

fn begin_use_operations(
    state: &mut RemoteState,
    session: &SessionKey,
    use_key: &UseKey,
) -> Result<(), &'static str> {
    let session_active = active_operations(state.sessions.get(session))
        .checked_add(1)
        .ok_or("remote.component_operation_capacity_reached")?;
    let use_active = active_operations(state.uses.get(use_key))
        .checked_add(1)
        .ok_or("remote.component_operation_capacity_reached")?;
    if let Some(use_state) = state.sessions.get_mut(session) {
        change_active_operations(use_state, session_active);
    }
    if let Some(use_state) = state.uses.get_mut(use_key) {
        change_active_operations(use_state, use_active);
    }
    Ok(())
}

fn finish_use_operations(
    state: &mut RemoteState,
    session: &SessionKey,
    use_key: &UseKey,
    now: u64,
) {
    if let Some(use_state) = state.sessions.get_mut(session) {
        let active = active_operations_of(*use_state).saturating_sub(1);
        change_active_operations(use_state, active);
        match use_state {
            UseState::Open { last_use, .. } => *last_use = (*last_use).max(now),
            UseState::Retired { expires_at, .. } => {
                *expires_at = (*expires_at).max(now.saturating_add(IDLE_TTL_MS))
            }
        }
    }
    if let Some(use_state) = state.uses.get_mut(use_key) {
        let active = active_operations_of(*use_state).saturating_sub(1);
        change_active_operations(use_state, active);
        match use_state {
            UseState::Open { last_use, .. } => *last_use = (*last_use).max(now),
            UseState::Retired { expires_at, .. } => {
                *expires_at = (*expires_at).max(now.saturating_add(IDLE_TTL_MS))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_components::{ComponentRegistrationCandidate, ComponentRegistrationSource};
    use yichen_contracts::{
        COMPONENT_CONTENT_CONTRACT_VERSION, COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
        ComponentContentDocument, ComponentInstanceCreateResult, ComponentViewBinding,
        InstanceRuntimeEntry, InstanceSafeField, InstanceSafeFieldValue, InstanceStatusDraft,
        WORKSPACE_PAGE_SCHEMA_VERSION, WorkspaceComponentSlot, WorkspaceEntryKind,
    };

    const PERSON: &str = "remote-person";
    const DEVICE: &str = "remote-device";
    const COMPONENT: &str = "yichen.journal";
    const NOW: u64 = 100_000;
    const NONCE: &str = "11111111111111111111111111111111";

    fn fixture() -> (RemoteComponentService, WorkspacePageDeclaration) {
        let mut author = embedded_author_manifests()
            .unwrap()
            .into_iter()
            .find(|author| author.component_id == COMPONENT)
            .unwrap();
        // An isolated, explicitly opted-in fixture, not a product manifest edit.
        author.instance_rules.service_mode = ComponentServiceMode::WorkspaceService;
        author.content.tool_requirements.clear();
        author.content.backend_capability_requirements.clear();
        for surface in &mut author.content.surfaces {
            surface.tool_feature_slices.clear();
            surface.submit_commands.clear();
        }
        let manifest = compile_author_manifest(&author).unwrap();
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![ComponentRegistrationCandidate {
                source: ComponentRegistrationSource::SystemRelease {
                    release_id: "remote-fixture".to_owned(),
                    provider_id: manifest.provider_id.clone(),
                },
                manifest,
                enabled: true,
            }])
            .unwrap();
        let page = WorkspacePageDeclaration {
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "remote-workspace".to_owned(),
            display_name: "Remote fixture".to_owned(),
            public_description: None,
            kind: WorkspaceEntryKind::TrustedDevice,
            fixed_modules: vec![],
            channels: vec![],
            missing_components: vec![],
            components: vec![WorkspaceComponentSlot {
                component_id: COMPONENT.to_owned(),
                required_version: author.component_version.clone(),
                display_name: author.display_name.clone(),
                default_view_id: "yichen.journal.view.document.window".to_owned(),
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(ComponentServiceMode::WorkspaceService),
            }],
        };
        (
            RemoteComponentService::new(
                registry,
                ComponentDependencyInventory::default(),
                vec![author],
            )
            .unwrap(),
            page,
        )
    }

    fn invocation(
        action: &str,
        request: Option<Value>,
        sequence: Option<u64>,
    ) -> WorkspaceRemoteCapabilityInvokeRequest {
        let mut arguments = json!({"client_session_id":NONCE});
        if let Some(request) = request {
            arguments["request"] = request;
        }
        if let Some(sequence) = sequence {
            arguments["mutation_sequence"] = json!(sequence);
        }
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "remote-workspace".to_owned(),
            content_id: COMPONENT.to_owned(),
            action: action.to_owned(),
            effect: if sequence.is_some() {
                RemoteRequestEffect::Mutation
            } else {
                RemoteRequestEffect::ReadOnly
            },
            idempotency_key: sequence.map(|value| format!("{value:032x}")),
            arguments,
        }
    }

    fn invoke(
        service: &RemoteComponentService,
        page: &WorkspacePageDeclaration,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        now: u64,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        invoke_as_member(service, page, request, None, now)
    }

    fn invoke_as_member(
        service: &RemoteComponentService,
        page: &WorkspacePageDeclaration,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        member_id: Option<&str>,
        now: u64,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        let context = request.idempotency_key.as_ref().map(|key| {
            IdempotencyContext::new(
                key.clone(),
                fingerprint(request).unwrap(),
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            )
            .unwrap()
        });
        service.invoke(
            request,
            context.as_ref(),
            PERSON,
            DEVICE,
            member_id,
            page,
            now,
        )
    }

    fn create(
        service: &RemoteComponentService,
        page: &WorkspacePageDeclaration,
        sequence: u64,
    ) -> (
        ComponentInstanceRecord,
        WorkspaceRemoteCapabilityInvokeRequest,
    ) {
        let catalog = service.catalog_for_page(page).unwrap();
        let request = invocation(
            "component.instance_create",
            Some(json!({"catalog":catalog.catalog,"component_id":COMPONENT})),
            Some(sequence),
        );
        let result = invoke(service, page, &request, NOW + sequence).unwrap().0;
        let created: ComponentInstanceCreateResult = serde_json::from_value(result.data).unwrap();
        (created.instance.unwrap(), request)
    }

    fn publish_request(
        instance: &ComponentInstanceRecord,
        revision: u64,
        sequence: u64,
        text: &str,
    ) -> WorkspaceRemoteCapabilityInvokeRequest {
        invocation(
            "component.content_publish",
            Some(json!(ComponentContentPublishRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: COMPONENT.to_owned(),
                instance_id: instance.instance_id.clone(),
                expected_revision: revision,
                document: ComponentContentDocument {
                    title: Some("Remote document".to_owned()),
                    format_id: "text/plain".to_owned(),
                    text: text.to_owned(),
                    rich_document: None
                },
                applied_patch_ids: vec![],
            })),
            Some(sequence),
        )
    }

    #[test]
    fn all_actual_local_only_authors_stay_denied_and_page_cannot_opt_them_in() {
        let authors = embedded_author_manifests().unwrap();
        assert!(!authors.is_empty());
        for author in &authors {
            assert_eq!(
                author.instance_rules.service_mode,
                ComponentServiceMode::LocalOnly
            );
            assert!(!embedded_component_supported(&author.component_id));
        }
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(
                authors
                    .iter()
                    .map(|author| {
                        let manifest = compile_author_manifest(author).unwrap();
                        ComponentRegistrationCandidate {
                            source: ComponentRegistrationSource::SystemRelease {
                                release_id: "remote-actual-authors".to_owned(),
                                provider_id: manifest.provider_id.clone(),
                            },
                            manifest,
                            enabled: true,
                        }
                    })
                    .collect(),
            )
            .unwrap();
        let actual_service =
            RemoteComponentService::new(registry, ComponentDependencyInventory::default(), authors)
                .unwrap();
        let (service, mut page) = fixture();
        assert!(service.supports_component(COMPONENT));
        assert!(
            actual_service
                .catalog_for_page(&page)
                .unwrap()
                .components
                .is_empty()
        );
        let request = invocation("component.catalog", None, None);
        assert_eq!(
            invoke(&actual_service, &page, &request, NOW).unwrap_err(),
            "remote.capability_forbidden"
        );
        page.components[0].service_mode = Some(ComponentServiceMode::LocalOnly);
        assert_eq!(
            service.catalog_for_page(&page).unwrap_err(),
            "remote.component_page_invalid"
        );
        assert_eq!(
            invoke(&service, &page, &request, NOW).unwrap_err(),
            "remote.component_page_invalid"
        );
    }

    #[test]
    fn canonical_transport_fingerprint_is_checked_before_first_mutation_or_replay() {
        let (service, page) = fixture();
        let catalog = service.catalog_for_page(&page).unwrap();
        let request = invocation(
            "component.instance_create",
            Some(json!({"catalog":catalog.catalog,"component_id":COMPONENT})),
            Some(1),
        );
        let payload = serde_json::to_value(&request).unwrap();
        let wire_fingerprint = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&payload).unwrap())
        );
        assert_eq!(fingerprint(&request).unwrap(), wire_fingerprint);
        let mut context = IdempotencyContext::new(
            request.idempotency_key.clone().unwrap(),
            "1".repeat(64),
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        )
        .unwrap();
        assert_eq!(
            service
                .invoke(&request, Some(&context), PERSON, DEVICE, None, &page, NOW)
                .unwrap_err(),
            "remote.idempotency_binding_invalid"
        );
        {
            let state = service.state.lock().unwrap();
            assert!(state.sessions.is_empty());
            assert!(state.owners.is_empty());
            assert!(state.highwater.is_empty());
            assert!(state.replays.is_empty());
        }
        context.request_fingerprint = wire_fingerprint;
        assert_eq!(
            service
                .invoke(
                    &request,
                    Some(&context),
                    PERSON,
                    DEVICE,
                    None,
                    &page,
                    NOW + 1
                )
                .unwrap()
                .1,
            Some(IdempotencyResultOrigin::Executed)
        );
        assert_eq!(
            service
                .invoke(
                    &request,
                    Some(&context),
                    PERSON,
                    DEVICE,
                    None,
                    &page,
                    NOW + 2
                )
                .unwrap()
                .1,
            Some(IdempotencyResultOrigin::Reused)
        );
        context.request_fingerprint = "1".repeat(64);
        assert_eq!(
            service
                .invoke(
                    &request,
                    Some(&context),
                    PERSON,
                    DEVICE,
                    None,
                    &page,
                    NOW + 3
                )
                .unwrap_err(),
            "remote.idempotency_binding_invalid"
        );
        assert_eq!(service.state.lock().unwrap().owners.len(), 1);
    }

    #[test]
    fn component_authorization_fingerprint_ignores_names_not_execution_boundaries() {
        let (service, _page) = fixture();
        let catalog = service.registry.snapshot().unwrap();
        let registered = service
            .registry
            .resolve(&catalog.catalog, COMPONENT)
            .unwrap();
        let original = component_security_fingerprint(&registered).unwrap();
        let mut renamed = registered.clone();
        renamed.manifest.display_name = "Display rename".into();
        renamed.manifest.summary = "Updated description".into();
        renamed.manifest.icon_ref = "changed-icon".into();
        assert_eq!(component_security_fingerprint(&renamed).unwrap(), original);
        let mut changed = registered.clone();
        changed.manifest.temporary_identity_allowed = !changed.manifest.temporary_identity_allowed;
        assert_ne!(component_security_fingerprint(&changed).unwrap(), original);
        changed = registered.clone();
        changed.manifest.service_mode = ComponentServiceMode::LocalOnly;
        assert_ne!(component_security_fingerprint(&changed).unwrap(), original);
        changed = registered.clone();
        changed
            .manifest
            .dependencies
            .push(yichen_contracts::ComponentDependency {
                kind: yichen_contracts::ComponentDependencyKind::StandardTool,
                dependency_id: "fixture.tool".into(),
                version_requirement: "*".into(),
                requirement: yichen_contracts::ComponentDependencyRequirement::Required,
                feature_slices: vec![],
                optional_feature_slices: Vec::new(),
            });
        assert_ne!(component_security_fingerprint(&changed).unwrap(), original);
        changed = registered.clone();
        changed.source = ComponentRegistrationSource::SystemRelease {
            release_id: "different-release".into(),
            provider_id: "different-provider".into(),
        };
        assert_ne!(component_security_fingerprint(&changed).unwrap(), original);
    }

    #[test]
    fn revoked_component_stops_use_but_exact_cleanup_still_releases() {
        let (service, mut page) = fixture();
        let catalog = service.catalog_for_page(&page).unwrap();
        let create = invocation(
            "component.instance_create",
            Some(json!({"catalog":catalog.catalog,"component_id":COMPONENT})),
            Some(1),
        );
        let created: ComponentInstanceCreateResult =
            serde_json::from_value(invoke(&service, &page, &create, NOW).unwrap().0.data).unwrap();
        let instance = created.instance.unwrap();
        page.components.clear();
        let read = invocation(
            "component.instance_status_get",
            Some(json!({"instance_id":instance.instance_id})),
            None,
        );
        assert_eq!(
            invoke(&service, &page, &read, NOW + 1).unwrap_err(),
            "remote.capability_forbidden"
        );
        let close = invocation(
            "component.instance_close",
            Some(json!({"instance_id":instance.instance_id})),
            Some(2),
        );
        let context = IdempotencyContext::new(
            close.idempotency_key.clone().unwrap(),
            fingerprint(&close).unwrap(),
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        )
        .unwrap();
        assert_eq!(
            service
                .invoke(
                    &close,
                    Some(&context),
                    PERSON,
                    "another-device",
                    None,
                    &page,
                    NOW + 2
                )
                .unwrap_err(),
            "remote.component_access_denied"
        );
        let result = invoke(&service, &page, &close, NOW + 3).unwrap();
        assert_eq!(
            result.0.data,
            json!({"instance_id":instance.instance_id,"closed":true})
        );
        assert!(service.state.lock().unwrap().owners.is_empty());
    }

    #[test]
    fn per_device_capacity_is_explicit_and_failed_creation_replays_without_effects() {
        let (service, page) = fixture();
        let catalog = service.catalog_for_page(&page).unwrap();
        let request_body = json!({"catalog":catalog.catalog,"component_id":COMPONENT});
        let mut first_instance = None;
        for index in 1..=yichen_components::COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE {
            let mut request = invocation(
                "component.instance_create",
                Some(request_body.clone()),
                Some(1),
            );
            request.arguments["client_session_id"] = json!(format!("{index:032x}"));
            let created: ComponentInstanceCreateResult = serde_json::from_value(
                invoke(&service, &page, &request, NOW + index as u64)
                    .unwrap()
                    .0
                    .data,
            )
            .unwrap();
            first_instance.get_or_insert(created.instance.unwrap());
        }
        let exhausted = invocation(
            "component.instance_create",
            Some(request_body.clone()),
            Some(1),
        );
        assert_eq!(
            invoke(&service, &page, &exhausted, NOW + 100).unwrap_err(),
            "remote.component_instance_capacity_reached"
        );
        assert_eq!(
            service.state.lock().unwrap().owners.len(),
            yichen_components::COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE
        );
        let first_instance = first_instance.unwrap();
        let mut close = invocation(
            "component.instance_close",
            Some(json!({"instance_id":first_instance.instance_id})),
            Some(2),
        );
        close.arguments["client_session_id"] = json!(format!("{:032x}", 1));
        invoke(&service, &page, &close, NOW + 101).unwrap();
        assert_eq!(
            invoke(&service, &page, &exhausted, NOW + 102).unwrap_err(),
            "remote.component_instance_capacity_reached"
        );
        let next_intent = invocation("component.instance_create", Some(request_body), Some(2));
        assert_eq!(
            invoke(&service, &page, &next_intent, NOW + 103).unwrap().1,
            Some(IdempotencyResultOrigin::Executed)
        );
        assert_eq!(
            service.state.lock().unwrap().owners.len(),
            yichen_components::COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE
        );
    }

    #[test]
    fn server_accounts_isolate_instances_content_replay_and_session_retirement() {
        let (service, mut page) = fixture();
        page.kind = WorkspaceEntryKind::Server;
        let account_a = "a".repeat(32);
        let account_b = "b".repeat(32);
        let catalog = service.catalog_for_page(&page).unwrap();
        let create_request = invocation(
            "component.instance_create",
            Some(json!({"catalog":catalog.catalog,"component_id":COMPONENT})),
            Some(1),
        );
        let created_a =
            invoke_as_member(&service, &page, &create_request, Some(&account_a), NOW + 1).unwrap();
        assert_eq!(created_a.1, Some(IdempotencyResultOrigin::Executed));
        let instance_a: ComponentInstanceCreateResult =
            serde_json::from_value(created_a.0.data).unwrap();
        let instance_a = instance_a.instance.unwrap();
        assert_eq!(instance_a.person_id, PERSON);
        assert_eq!(instance_a.desktop_session_id, NONCE);
        let publish_a = publish_request(&instance_a, 0, 2, "Private account A data");
        invoke_as_member(&service, &page, &publish_a, Some(&account_a), NOW + 2).unwrap();
        let created_b =
            invoke_as_member(&service, &page, &create_request, Some(&account_b), NOW + 3).unwrap();
        assert_eq!(
            created_b.1,
            Some(IdempotencyResultOrigin::Executed),
            "the same mutation key cannot replay another account's result",
        );
        let instance_b: ComponentInstanceCreateResult =
            serde_json::from_value(created_b.0.data).unwrap();
        assert_ne!(
            instance_a.instance_id,
            instance_b.instance.unwrap().instance_id,
        );
        let replay_a =
            invoke_as_member(&service, &page, &create_request, Some(&account_a), NOW + 4).unwrap();
        assert_eq!(replay_a.1, Some(IdempotencyResultOrigin::Reused));
        let get_a = invocation(
            "component.content_get",
            Some(json!({"contract_version":1,"instance_id":instance_a.instance_id})),
            None,
        );
        assert_eq!(
            invoke_as_member(&service, &page, &get_a, Some(&account_b), NOW + 5).unwrap_err(),
            "remote.component_access_denied",
        );
        assert_eq!(
            invoke_as_member(&service, &page, &publish_a, Some(&account_b), NOW + 6).unwrap_err(),
            "remote.component_access_denied",
        );
        let close_a = invocation(
            "component.instance_close",
            Some(json!({"instance_id":instance_a.instance_id})),
            Some(3),
        );
        assert_eq!(
            invoke_as_member(&service, &page, &close_a, Some(&account_b), NOW + 7).unwrap_err(),
            "remote.component_access_denied",
        );
        let close_b_session = invocation("component.session_close", None, Some(4));
        invoke_as_member(&service, &page, &close_b_session, Some(&account_b), NOW + 8).unwrap();
        assert_eq!(
            invoke_as_member(&service, &page, &get_a, Some(&account_a), NOW + 9)
                .unwrap()
                .0
                .data["snapshot"]["document"]["text"],
            "Private account A data",
            "retiring B's session must preserve A's private content",
        );
        assert_eq!(
            invoke_as_member(&service, &page, &get_a, None, NOW + 10).unwrap_err(),
            "remote.capability_forbidden",
            "server component calls cannot fall back to native-only ownership",
        );
        assert_eq!(
            invoke_as_member(&service, &page, &get_a, Some("invalid-member"), NOW + 11)
                .unwrap_err(),
            "remote.component_actor_invalid",
        );
    }

    #[test]
    fn exact_owner_content_status_view_and_close_remain_in_memory_and_fail_closed() {
        let (service, page) = fixture();
        let (instance, create_request) = create(&service, &page, 1);
        assert!(instance.instance_id.starts_with("network-instance-"));
        assert!(
            service.instances.get(&instance.instance_id).is_err(),
            "network instances never enter local get/persistence"
        );
        assert_eq!(
            invoke(&service, &page, &create_request, NOW + 2).unwrap().1,
            Some(IdempotencyResultOrigin::Reused)
        );
        let (same, _) = create(&service, &page, 2);
        assert_eq!(same.instance_id, instance.instance_id);
        let publish = publish_request(&instance, 0, 3, "Temporary remote data");
        invoke(&service, &page, &publish, NOW + 3).unwrap();
        let get = invocation(
            "component.content_get",
            Some(json!({"contract_version":1,"instance_id":instance.instance_id})),
            None,
        );
        assert_eq!(
            invoke(&service, &page, &get, NOW + 4).unwrap().0.data["snapshot"]["document"]["text"],
            "Temporary remote data"
        );
        assert_eq!(
            service
                .invoke(&get, None, "another-person", DEVICE, None, &page, NOW + 4)
                .unwrap_err(),
            "remote.component_access_denied"
        );
        assert_eq!(
            service
                .invoke(&get, None, PERSON, "another-device", None, &page, NOW + 4)
                .unwrap_err(),
            "remote.component_access_denied"
        );
        let status = InstanceStatusDraft {
            title: Some("Remote document".to_owned()),
            summary: Some("Temporary state".to_owned()),
            dirty: true,
            current_object_ref: None,
            selection_ref: None,
            available_commands: vec!["yichen.journal.content.inspect".to_owned()],
            safe_fields: vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("plain_text".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
                InstanceSafeField {
                    key: "yichen.journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(3),
                },
            ],
        };
        let status_publish = invocation(
            "component.instance_status_publish",
            Some(
                json!({"instance_id":instance.instance_id,"expected_runtime_revision":1,"status":status}),
            ),
            Some(4),
        );
        invoke(&service, &page, &status_publish, NOW + 5).unwrap();
        let status_get = invocation(
            "component.instance_status_get",
            Some(json!({"instance_id":instance.instance_id})),
            None,
        );
        let runtime: InstanceRuntimeEntry = serde_json::from_value(
            invoke(&service, &page, &status_get, NOW + 6)
                .unwrap()
                .0
                .data,
        )
        .unwrap();
        assert_eq!(runtime.instance.revision, 2);
        let activate = invocation(
            "component.view_activate",
            Some(
                json!({"instance_id":instance.instance_id,"view_id":"yichen.journal.view.document.window",
            "logical_desktop_id":"desktop.remote","viewport_style_id":"yichen.journal.style.quick_capture","expected_instance_revision":instance.revision}),
            ),
            Some(5),
        );
        let binding: ComponentViewBinding =
            serde_json::from_value(invoke(&service, &page, &activate, NOW + 7).unwrap().0.data)
                .unwrap();
        let release = invocation(
            "component.view_release",
            Some(
                json!({"binding_id":binding.binding_id,"expected_binding_revision":binding.revision}),
            ),
            Some(6),
        );
        invoke(&service, &page, &release, NOW + 8).unwrap();
        assert!(
            invoke(&service, &page, &get, NOW + 9).is_ok(),
            "view release does not destroy the temporary instance"
        );
        let close = invocation(
            "component.instance_close",
            Some(json!({"instance_id":instance.instance_id})),
            Some(7),
        );
        invoke(&service, &page, &close, NOW + 10).unwrap();
        assert_eq!(
            invoke(&service, &page, &close, NOW + 11).unwrap().1,
            Some(IdempotencyResultOrigin::Reused)
        );
        assert_eq!(
            invoke(&service, &page, &create_request, NOW + 12).unwrap_err(),
            "remote.component_session_closed"
        );
        assert_eq!(
            invoke(&service, &page, &get, NOW + 12).unwrap_err(),
            "remote.component_session_closed"
        );
        assert!(
            service
                .content
                .get(
                    &ComponentContentGetRequest {
                        contract_version: 1,
                        instance_id: instance.instance_id.clone()
                    },
                    PERSON,
                    &page.workspace_id
                )
                .is_err()
        );
        assert!(service.state.lock().unwrap().owners.is_empty());
        assert!(service.state.lock().unwrap().pending_purge.is_empty());
    }

    #[test]
    fn sustainable_replay_eviction_retains_highwater_and_never_reexecutes_old_mutations() {
        let (service, page) = fixture();
        let (instance, _) = create(&service, &page, 1);
        let original = publish_request(&instance, 0, 2, "first");
        invoke(&service, &page, &original, NOW + 2).unwrap();
        for sequence in 3..=270 {
            let request = publish_request(&instance, sequence - 2, sequence, "next");
            invoke(&service, &page, &request, NOW + sequence).unwrap();
        }
        assert_eq!(service.state.lock().unwrap().replays.len(), MAX_REPLAYS);
        assert_eq!(
            invoke(&service, &page, &original, NOW + 271).unwrap_err(),
            "remote.idempotency_expired"
        );
        let stale = publish_request(&instance, 269, 269, "late overwrite");
        assert!(matches!(
            invoke(&service, &page, &stale, NOW + 272),
            Err("remote.idempotency_conflict")
        ));
        let skipped = publish_request(&instance, 269, 300, "after uncertain transport");
        invoke(&service, &page, &skipped, NOW + 300).unwrap();
        let late = publish_request(&instance, 270, 299, "never arrive late");
        assert_eq!(
            invoke(&service, &page, &late, NOW + 301).unwrap_err(),
            "remote.idempotency_expired"
        );
    }

    #[test]
    fn cleanup_is_low_priority_retries_side_purge_and_session_close_prevents_resurrection() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let state = service.state.lock().unwrap();
        service.cleanup_idle(NOW + IDLE_TTL_MS + 1000).unwrap();
        drop(state);
        let owner = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        }
        .owner(COMPONENT);
        assert!(
            service
                .instances
                .get_network_instance(&instance.instance_id, &owner)
                .is_ok(),
            "busy maintenance skips without waiting"
        );
        service.commands.fail_next_clear_for_test();
        service
            .close_request_session(&request, PERSON, DEVICE, None, NOW + 2)
            .unwrap_err();
        assert_eq!(service.state.lock().unwrap().pending_purge.len(), 1);
        service.cleanup_idle(NOW + 3).unwrap();
        assert!(service.state.lock().unwrap().pending_purge.is_empty());
        assert_eq!(
            invoke(&service, &page, &request, NOW + 4).unwrap_err(),
            "remote.component_session_closed"
        );
        let (other, page) = fixture();
        let (idle, _) = create(&other, &page, 1);
        other.cleanup_idle(NOW + IDLE_TTL_MS + 1000).unwrap();
        assert!(
            other
                .instances
                .get_network_instance(&idle.instance_id, &owner)
                .is_err()
        );
        assert!(other.state.lock().unwrap().owners.is_empty());
    }

    #[test]
    fn strict_arguments_and_effect_checks_reject_actor_forgery_and_unroutable_mutations() {
        let (service, page) = fixture();
        let mut forged = invocation("component.catalog", None, None);
        forged.arguments["person_id"] = json!(PERSON);
        assert_eq!(
            invoke(&service, &page, &forged, NOW).unwrap_err(),
            "remote.capability_arguments_invalid"
        );
        let (instance, _) = create(&service, &page, 1);
        let mut get = invocation(
            "component.content_get",
            Some(json!({"contract_version":1,"instance_id":instance.instance_id})),
            None,
        );
        get.arguments["mutation_sequence"] = json!(2);
        assert_eq!(
            invoke(&service, &page, &get, NOW + 2).unwrap_err(),
            "remote.component_sequence_invalid"
        );
        let pull = invocation(
            "component.instance_command_pull",
            Some(
                json!({"contract_version":COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,"instance_id":instance.instance_id,"limit":8}),
            ),
            Some(2),
        );
        assert_eq!(
            invoke(&service, &page, &pull, NOW + 3).unwrap().0.data["commands"],
            json!([])
        );
        let close = invocation("component.session_close", None, Some(3));
        invoke(&service, &page, &close, NOW + 4).unwrap();
        assert_eq!(
            invoke(&service, &page, &pull, NOW + 5).unwrap_err(),
            "remote.component_session_closed"
        );
    }

    #[test]
    fn in_flight_replays_keep_the_original_capacity_fingerprint_and_sequence() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: request.idempotency_key.clone().unwrap(),
        };
        service
            .state
            .lock()
            .unwrap()
            .replays
            .get_mut(&key)
            .unwrap()
            .outcome = ReplayOutcome::InFlight;
        assert_eq!(
            invoke(&service, &page, &request, NOW + 2).unwrap_err(),
            "remote.component_operation_pending"
        );
        let mut changed = request.clone();
        changed.arguments["request"]["component_id"] = json!("other.component");
        assert_eq!(
            invoke(&service, &page, &changed, NOW + 3).unwrap_err(),
            "remote.idempotency_conflict"
        );

        let mut state = service.state.lock().unwrap();
        for sequence in 2..=MAX_REPLAYS {
            let mut replay = state.replays.get(&key).unwrap().clone();
            replay.sequence = sequence as u64;
            state.replays.insert(
                ReplayKey {
                    session: session.clone(),
                    key: format!("{sequence:032x}"),
                },
                replay,
            );
        }
        assert_eq!(
            admit_replay_capacity(&mut state),
            Err("remote.component_operation_capacity_reached")
        );
        state.replays.get_mut(&key).unwrap().outcome =
            ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain"));
        admit_replay_capacity(&mut state).unwrap();
        assert!(!state.replays.contains_key(&key));
        assert_eq!(state.replays.len(), MAX_REPLAYS - 1);
        assert!(
            state
                .replays
                .values()
                .all(|replay| matches!(replay.outcome, ReplayOutcome::InFlight))
        );
        drop(state);
        assert!(
            service
                .instances
                .get_network_instance(&instance.instance_id, &session.owner(COMPONENT))
                .is_ok()
        );
    }

    #[test]
    fn active_use_and_replay_survive_idle_cleanup_without_reopening_a_retired_scene() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let use_key = UseKey {
            session: session.clone(),
            component: COMPONENT.to_owned(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: request.idempotency_key.clone().unwrap(),
        };
        let lease = service
            .instances
            .begin_network_operation(&instance.instance_id, &session.owner(COMPONENT), NOW + 2)
            .unwrap();
        {
            let mut state = service.state.lock().unwrap();
            begin_use_operations(&mut state, &session, &use_key).unwrap();
            state.replays.get_mut(&key).unwrap().outcome = ReplayOutcome::InFlight;
        }
        service.cleanup_idle(NOW + IDLE_TTL_MS + 3).unwrap();
        {
            let mut state = service.state.lock().unwrap();
            assert!(matches!(
                state.sessions.get(&session),
                Some(UseState::Open {
                    active_operations: 1,
                    ..
                })
            ));
            assert!(state.replays.contains_key(&key));
            service
                .retire_session(&mut state, &session, COMPONENT, NOW + IDLE_TTL_MS + 4)
                .unwrap();
            finish_use_operations(&mut state, &session, &use_key, NOW + IDLE_TTL_MS + 5);
            assert!(matches!(
                state.sessions.get(&session),
                Some(UseState::Retired {
                    active_operations: 0,
                    ..
                })
            ));
            assert!(matches!(
                state.uses.get(&use_key),
                Some(UseState::Retired {
                    active_operations: 0,
                    ..
                })
            ));
        }
        lease.finish(NOW + IDLE_TTL_MS + 5).unwrap();
        service.cleanup_idle(NOW + IDLE_TTL_MS + 6).unwrap();
        assert!(
            service
                .instances
                .get_network_instance(&instance.instance_id, &session.owner(COMPONENT))
                .is_err()
        );
    }

    #[test]
    fn closing_between_admission_and_the_child_lease_cannot_cancel_or_readmit_work() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let use_key = UseKey {
            session: session.clone(),
            component: COMPONENT.to_owned(),
        };
        {
            let mut state = service.state.lock().unwrap();
            begin_use_operations(&mut state, &session, &use_key).unwrap();
            service
                .retire_session(&mut state, &session, COMPONENT, NOW + 2)
                .unwrap();
        }
        assert_eq!(
            invoke(&service, &page, &request, NOW + 3).unwrap_err(),
            "remote.component_session_closed"
        );
        service.cleanup_idle(NOW + IDLE_TTL_MS + 3).unwrap();
        // The already admitted child acquires its only exact-owner lease even
        // though the parent scene is retired; no new operation may be admitted.
        let lease = service
            .instances
            .begin_network_operation(
                &instance.instance_id,
                &session.owner(COMPONENT),
                NOW + IDLE_TTL_MS + 4,
            )
            .unwrap();
        let completed_at = NOW + IDLE_TTL_MS + 5;
        lease.finish(completed_at).unwrap();
        {
            let mut state = service.state.lock().unwrap();
            finish_use_operations(&mut state, &session, &use_key, completed_at);
            service.cleanup_locked(&mut state, completed_at).unwrap();
            assert!(matches!(state.sessions.get(&session),
                Some(UseState::Retired { expires_at, active_operations: 0 }) if *expires_at > completed_at));
        }
        assert!(
            service
                .instances
                .get_network_instance(&instance.instance_id, &session.owner(COMPONENT))
                .is_err()
        );
        let mut reopened = request.clone();
        reopened.arguments["client_session_id"] = json!("22222222222222222222222222222222");
        let created: ComponentInstanceCreateResult = serde_json::from_value(
            invoke(&service, &page, &reopened, completed_at + 1)
                .unwrap()
                .0
                .data,
        )
        .unwrap();
        assert_ne!(created.instance.unwrap().instance_id, instance.instance_id);
    }

    #[test]
    fn adapter_panic_is_unknown_for_a_mutation_and_does_not_redispatch() {
        assert_eq!(
            execute_adapter_safely::<Value>(true, || panic!("test adapter panic")),
            Err("remote.mutation_effect_uncertain")
        );
        assert_eq!(
            execute_adapter_safely::<Value>(false, || panic!("test reader panic")),
            Err("remote.component_adapter_unavailable")
        );
        assert_eq!(
            execute_adapter_safely::<Value>(true, || Err("component.user_data_store_busy")),
            Err("component.user_data_store_busy")
        );
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let mut state = service.state.lock().unwrap();
        state.replays.values_mut().next().unwrap().outcome =
            ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain"));
        drop(state);
        assert_eq!(
            invoke(&service, &page, &request, NOW + 2).unwrap_err(),
            "remote.mutation_effect_uncertain"
        );
        let state = service.state.lock().unwrap();
        assert_eq!(state.owners.len(), 1);
        assert!(state.owners.contains_key(&instance.instance_id));
    }

    #[test]
    fn an_unbound_adapter_cannot_admit_a_nonce_sequence_or_replay() {
        let (service, page) = fixture();
        let request = invocation(
            "component.user_data_atomic_replace",
            Some(json!({
                "contract_version":1, "component_id":COMPONENT,
                "instance_id":"network-instance-fixture", "relative_path":"notes.json", "bytes":[1, 2]
            })),
            Some(1),
        );
        assert_eq!(
            invoke(&service, &page, &request, NOW).unwrap_err(),
            "remote.component_tool_adapter_unavailable"
        );
        let state = service.state.lock().unwrap();
        assert!(state.sessions.is_empty() && state.uses.is_empty() && state.owners.is_empty());
        assert!(state.replays.is_empty() && state.highwater.is_empty());
    }

    #[test]
    fn typed_no_dispatch_can_retry_only_the_current_exact_intent() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: request.idempotency_key.clone().unwrap(),
        };
        // An untyped backend error cannot reopen a completed transport intent.
        service
            .state
            .lock()
            .unwrap()
            .replays
            .get_mut(&key)
            .unwrap()
            .outcome = ReplayOutcome::Complete(Err("remote.operation_pending"));
        assert_eq!(
            invoke(&service, &page, &request, NOW + 2).unwrap_err(),
            "remote.operation_pending"
        );
        service
            .state
            .lock()
            .unwrap()
            .replays
            .get_mut(&key)
            .unwrap()
            .outcome = ReplayOutcome::RetryableNoDispatch;
        let result = invoke(&service, &page, &request, NOW + 3).unwrap();
        assert_eq!(result.1, Some(IdempotencyResultOrigin::Executed));
        let reused: ComponentInstanceCreateResult = serde_json::from_value(result.0.data).unwrap();
        assert_eq!(reused.instance.unwrap().instance_id, instance.instance_id);
        let later = publish_request(&instance, 0, 2, "newer mutation");
        invoke(&service, &page, &later, NOW + 4).unwrap();
        service
            .state
            .lock()
            .unwrap()
            .replays
            .get_mut(&key)
            .unwrap()
            .outcome = ReplayOutcome::RetryableNoDispatch;
        assert_eq!(
            invoke(&service, &page, &request, NOW + 5).unwrap_err(),
            "remote.idempotency_expired"
        );
        assert_eq!(
            service.state.lock().unwrap().highwater.get(&session),
            Some(&2)
        );
    }

    #[test]
    fn retryable_intent_eviction_and_expiry_never_reconstruct_an_old_sequence() {
        let (service, page) = fixture();
        let (_, request) = create(&service, &page, 1);
        {
            let mut state = service.state.lock().unwrap();
            let replay = state.replays.values_mut().next().unwrap();
            replay.outcome = ReplayOutcome::RetryableNoDispatch;
            replay.expires_at = NOW + 2;
        }
        assert_eq!(
            invoke(&service, &page, &request, NOW + 3).unwrap_err(),
            "remote.idempotency_expired"
        );
        assert!(service.state.lock().unwrap().replays.is_empty());
    }

    #[test]
    fn admitted_mutations_serialize_one_use_but_reads_and_other_uses_remain_open() {
        let (service, page) = fixture();
        let (instance, request) = create(&service, &page, 1);
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let use_key = UseKey {
            session: session.clone(),
            component: COMPONENT.to_owned(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: request.idempotency_key.clone().unwrap(),
        };
        service
            .state
            .lock()
            .unwrap()
            .replays
            .get_mut(&key)
            .unwrap()
            .outcome = ReplayOutcome::InFlight;
        let next = publish_request(&instance, 0, 2, "second write");
        assert_eq!(
            invoke(&service, &page, &next, NOW + 2).unwrap_err(),
            "remote.component_operation_pending"
        );
        {
            let state = service.state.lock().unwrap();
            assert_eq!(state.highwater.get(&session), Some(&1));
            assert_eq!(state.replays.len(), 1);
            assert!(use_has_inflight_mutation(&state, &use_key));
            assert!(!use_has_inflight_mutation(
                &state,
                &UseKey {
                    session: session.clone(),
                    component: "other.component".to_owned(),
                }
            ));
        }
        let read = invocation(
            "component.instance_status_get",
            Some(json!({"instance_id":instance.instance_id})),
            None,
        );
        assert!(invoke(&service, &page, &read, NOW + 3).is_ok());
        {
            let mut state = service.state.lock().unwrap();
            state.replays.get_mut(&key).unwrap().outcome =
                ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain"));
            // Activity from a read alone is not a mutation-order reservation.
            begin_use_operations(&mut state, &session, &use_key).unwrap();
        }
        invoke(&service, &page, &next, NOW + 4).unwrap();
        let mut state = service.state.lock().unwrap();
        finish_use_operations(&mut state, &session, &use_key, NOW + 4);
        assert_eq!(state.highwater.get(&session), Some(&2));
    }

    #[test]
    fn closing_releases_the_live_member_quota_before_a_new_nonce_reopens() {
        let (service, mut page) = fixture();
        page.kind = WorkspaceEntryKind::Server;
        let member = "a".repeat(32);
        let catalog = service.catalog_for_page(&page).unwrap();
        let create_request = invocation(
            "component.instance_create",
            Some(json!({"catalog":catalog.catalog,"component_id":COMPONENT})),
            Some(1),
        );
        let created =
            invoke_as_member(&service, &page, &create_request, Some(&member), NOW + 1).unwrap();
        let created: ComponentInstanceCreateResult =
            serde_json::from_value(created.0.data).unwrap();
        let instance = created.instance.unwrap();
        assert_eq!(
            service.fixture_live_member_instances(&member, COMPONENT),
            Ok(1)
        );
        let close = invocation(
            "component.instance_close",
            Some(json!({"instance_id":instance.instance_id})),
            Some(2),
        );
        invoke_as_member(&service, &page, &close, Some(&member), NOW + 2).unwrap();
        assert_eq!(
            service.fixture_live_member_instances(&member, COMPONENT),
            Ok(0)
        );
        let read = invocation(
            "component.instance_status_get",
            Some(json!({"instance_id":instance.instance_id})),
            None,
        );
        assert_eq!(
            invoke_as_member(&service, &page, &read, Some(&member), NOW + 3).unwrap_err(),
            "remote.component_session_closed",
        );
        let mut reopen = create_request;
        reopen.arguments["client_session_id"] = json!("22222222222222222222222222222222");
        let reopened = invoke_as_member(&service, &page, &reopen, Some(&member), NOW + 4).unwrap();
        let reopened: ComponentInstanceCreateResult =
            serde_json::from_value(reopened.0.data).unwrap();
        assert_ne!(reopened.instance.unwrap().instance_id, instance.instance_id);
        assert_eq!(
            service.fixture_live_member_instances(&member, COMPONENT),
            Ok(1)
        );
        assert_eq!(
            invoke_as_member(&service, &page, &close, Some(&member), NOW + 5)
                .unwrap()
                .1,
            Some(IdempotencyResultOrigin::Reused),
        );
        assert_eq!(
            service.fixture_live_member_instances(&member, COMPONENT),
            Ok(1)
        );
    }

    #[test]
    fn accepted_use_metadata_never_reopens_or_reserves_a_window() {
        let mut uses = BTreeMap::new();
        retain_accepted_use(&mut uses, "closed", 2, NOW).unwrap();
        assert!(matches!(
            uses.get("closed"),
            Some(UseState::Retired {
                active_operations: 0,
                ..
            })
        ));
        retain_accepted_use(&mut uses, "closed", 2, NOW + 1).unwrap();
        assert!(is_retired(uses.get("closed")));
        assert_eq!(active_operations(uses.get("closed")), 0);
        admit_use(&mut uses, "open", 2, NOW).unwrap();
        retain_accepted_use(&mut uses, "open", 2, NOW + 2).unwrap();
        assert!(matches!(
            uses.get("open"),
            Some(UseState::Open {
                last_use: NOW,
                active_operations: 0
            })
        ));
        assert_eq!(
            retain_accepted_use(&mut uses, "extra", 2, NOW),
            Err("remote.component_session_capacity_reached")
        );
    }

    #[test]
    fn an_in_flight_continuation_keeps_highwater_without_an_instance_lease() {
        let (service, page) = fixture();
        let (instance, _) = create(&service, &page, 1);
        let close = invocation(
            "component.instance_close",
            Some(json!({"instance_id":instance.instance_id})),
            Some(2),
        );
        invoke(&service, &page, &close, NOW + 2).unwrap();
        let session = SessionKey {
            workspace: page.workspace_id.clone(),
            person: PERSON.to_owned(),
            device: DEVICE.to_owned(),
            member: None,
            nonce: NONCE.to_owned(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: close.idempotency_key.unwrap(),
        };
        let mut state = service.state.lock().unwrap();
        state.replays.get_mut(&key).unwrap().outcome = ReplayOutcome::InFlight;
        for use_state in state.sessions.values_mut() {
            *use_state = UseState::Retired {
                expires_at: NOW + 3,
                active_operations: 0,
            };
        }
        for use_state in state.uses.values_mut() {
            *use_state = UseState::Retired {
                expires_at: NOW + 3,
                active_operations: 0,
            };
        }
        service.cleanup_locked(&mut state, NOW + 4).unwrap();
        assert!(state.sessions.is_empty());
        assert!(state.uses.is_empty());
        assert!(state.owners.is_empty());
        assert_eq!(state.highwater.get(&session), Some(&2));
        assert!(matches!(
            state.replays.get(&key).unwrap().outcome,
            ReplayOutcome::InFlight
        ));
    }

    #[test]
    fn finite_standard_tool_actions_reuse_the_original_request_envelope() {
        let data = json!({"client_session_id": NONCE, "request": {
            "contract_version":1, "component_id":"yichen.entry_wordbook",
            "instance_id":"network-instance-fixture", "relative_path":"notes.json"
        }});
        let (_, sequence, operation) =
            parse_operation("component.user_data_read", data.clone()).unwrap();
        assert!(sequence.is_none());
        assert!(!operation.is_mutation());
        assert!(!operation.can_replay_retired());
        let mut forged = data;
        forged["request"]["host_person_id"] = json!(PERSON);
        assert!(parse_operation("component.user_data_read", forged).is_err());
        for action in [
            "component.tool_invoke",
            "component.browser",
            "component.owner_file",
            "component.llm_workbench.run.submit",
        ] {
            assert!(!is_component_action(action));
        }
        let task = json!({"client_session_id":NONCE, "mutation_sequence":2, "request": {
            "contract_version":2, "component_id":"yichen.entry_wordbook", "instance_id":"network-instance-fixture",
            "request": {"caller_idempotency_key":"same-task-key"}
        }});
        let (_, _, operation) =
            parse_operation("component.llm_workbench.task.admission_status", task).unwrap();
        assert!(!operation.is_mutation());
        assert!(!operation.can_replay_retired());
        let file = json!({"client_session_id":NONCE, "mutation_sequence":2, "request": {
            "contract_version":1, "instance_id":"network-instance-fixture", "asset_id":"input-1",
            "transfer_identity":{"protocol_version":1, "source_id":"host-1",
                "transfer_id":"transfer-1", "idempotency_key":"operation-1"}
        }});
        let (_, _, operation) = parse_operation(
            "component.file_picker.prepare_asset_reference",
            file.clone(),
        )
        .unwrap();
        assert!(operation.is_mutation());
        assert!(operation.can_replay_retired());
        assert!(operation.asset_reference_request().is_some());
        for field in ["member_id", "owner_person_id", "source_path", "bytes"] {
            let mut forged = file.clone();
            forged["request"][field] = json!("caller-claim");
            assert!(
                parse_operation("component.file_picker.prepare_asset_reference", forged).is_err()
            );
        }
    }

    #[test]
    fn durable_applied_recovery_only_upgrades_the_matching_cached_unknown_without_new_admission() {
        let session = SessionKey {
            workspace: "remote-workspace".into(),
            person: PERSON.into(),
            device: DEVICE.into(),
            member: Some("member".into()),
            nonce: NONCE.into(),
        };
        let key = ReplayKey {
            session: session.clone(),
            key: "original-control-key".into(),
        };
        let result = WorkspaceRemoteCapabilityInvokeResult {
            content_id: COMPONENT.into(),
            action: "component.user_data_atomic_replace_reference".into(),
            data: json!({"applied":true}),
        };
        let mut state = RemoteState::default();
        state.highwater.insert(session.clone(), 99);
        state.replays.insert(
            key.clone(),
            Replay {
                component: COMPONENT.into(),
                fingerprint: "original-fingerprint".into(),
                transport_fingerprint: "original-fingerprint".into(),
                sequence: 7,
                expires_at: NOW + IDLE_TTL_MS,
                created_at: NOW,
                outcome: ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain")),
            },
        );
        upgrade_unknown_replay(&mut state, &key, "changed-fingerprint", 7, &result);
        upgrade_unknown_replay(&mut state, &key, "original-fingerprint", 8, &result);
        assert!(matches!(
            &state.replays[&key].outcome,
            ReplayOutcome::Complete(Err("remote.mutation_effect_uncertain"))
        ));
        upgrade_unknown_replay(&mut state, &key, "original-fingerprint", 7, &result);
        assert!(matches!(&state.replays[&key].outcome,
            ReplayOutcome::Complete(Ok(value)) if value.content_id == result.content_id
                && value.action == result.action && value.data == result.data));
        assert_eq!(state.highwater[&session], 99);
        assert!(state.sessions.is_empty() && state.uses.is_empty() && state.owners.is_empty());
        state.replays.clear();
        upgrade_unknown_replay(&mut state, &key, "original-fingerprint", 7, &result);
        assert!(state.replays.is_empty());
        state.replays.insert(
            key.clone(),
            Replay {
                component: COMPONENT.into(),
                fingerprint: "original-fingerprint".into(),
                transport_fingerprint: "original-fingerprint".into(),
                sequence: 7,
                expires_at: NOW + IDLE_TTL_MS,
                created_at: NOW,
                outcome: ReplayOutcome::InFlight,
            },
        );
        upgrade_unknown_replay(&mut state, &key, "original-fingerprint", 7, &result);
        assert!(matches!(
            state.replays[&key].outcome,
            ReplayOutcome::InFlight
        ));
    }
}
