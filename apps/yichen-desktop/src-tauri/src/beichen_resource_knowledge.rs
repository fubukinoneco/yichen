use super::*;
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::resource_index_commands::{
    observe_knowledge_materials, prepare_knowledge_material, read_knowledge_material,
    read_knowledge_resource_catalog, require_owner,
};
use std::collections::{BTreeMap, BTreeSet};
use tauri::{AppHandle, Manager};
use yichen_contracts::{ExternalIndexV2Role, ExternalIndexV2UsagePipeline, SidecarHostRequest};
use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;
use yichen_xingshi_runtime::{KnowledgeListRequest, KnowledgeScope};

const UNAVAILABLE: &str = "knowledge.native_route_unavailable";
const INVALID: &str = "knowledge.request_invalid";
const FORBIDDEN: &str = "knowledge.native_run_scope_mismatch";
const RESPONSE_INVALID: &str = "knowledge.native_response_invalid";
const UNKNOWN: &str = "knowledge.native_response_unconfirmed";
const CATALOG_INVALID: &str = "knowledge.source_catalog_invalid";
const CATALOG_LIMIT: &str = "knowledge.source_catalog_too_large";
const REQUEST_WAIT: Duration = Duration::from_secs(20);
const RUN_LEASE: Duration = Duration::from_secs(600);
const RELEASE_GRACE: Duration = Duration::from_secs(2);
const MAX_AUTHORITIES: usize = 16;
const MAX_SOURCES: usize = 4_000;
const MAX_SOURCE_REPLY_BYTES: usize = 768 * 1024;
const MAX_SELECTED: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KnowledgeAction {
    Workspace,
    Entries,
    Learn,
    Internalize,
    SettingsRead,
    SettingsWrite,
}

impl KnowledgeAction {
    fn parse(action: &str) -> Result<Self, &'static str> {
        match action {
            "workspace_load" => Ok(Self::Workspace),
            "entries" => Ok(Self::Entries),
            "learning_start" => Ok(Self::Learn),
            "internalize_start" => Ok(Self::Internalize),
            "settings_load" | "settings_framework" => Ok(Self::SettingsRead),
            "settings_save" => Ok(Self::SettingsWrite),
            _ => Err(INVALID),
        }
    }

    fn owns_run(self) -> bool {
        matches!(self, Self::Learn | Self::Internalize)
    }

    fn allows(self, operation: &str, run_bound: bool) -> bool {
        match operation {
            "resource.knowledge.bind_run" => self.owns_run() && !run_bound,
            "resource.knowledge.release" => self.owns_run() && run_bound,
            "resource.knowledge.sources" => {
                self == Self::Workspace || self == Self::Learn && !run_bound
            }
            "resource.knowledge.prepare" | "resource.knowledge.read" => {
                self == Self::Learn && run_bound
            }
            "resource.knowledge.list_full" => self == Self::Entries,
            XINGSHI_KNOWLEDGE_LIST_OPERATION => {
                matches!(self, Self::Workspace | Self::Learn | Self::Internalize)
            }
            XINGSHI_KNOWLEDGE_READ_OPERATION => self.owns_run() && run_bound,
            XINGSHI_IDENTITY_RESOLVE_OPERATION | BEICHEN_GOVERNANCE_PROJECT_OPERATION => {
                self.owns_run() && run_bound
            }
            XINGSHI_KNOWLEDGE_WRITE_OPERATION => self == Self::Learn && run_bound,
            XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION => self == Self::Internalize && run_bound,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum SelectedKind {
    Local,
    External,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    kind: SelectedKind,
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LearningArgs {
    sources: Vec<Selection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunRequest {
    beichen_run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadSourceRequest {
    kind: SelectedKind,
    id: String,
    offset: u32,
    preparation_ref: String,
}

struct LocalSourceLease {
    target: Value,
    preparation: Option<Option<String>>,
}

#[derive(Default)]
struct RunBinding {
    id: Option<String>,
    released_at: Option<Instant>,
    local_sources: Option<BTreeMap<String, LocalSourceLease>>,
    sources_authorized: bool,
}

impl RunBinding {
    fn active_source(&self, id: &str) -> Result<(&str, &LocalSourceLease), &'static str> {
        let run = self
            .id
            .as_deref()
            .filter(|_| self.released_at.is_none())
            .ok_or(FORBIDDEN)?;
        let source = self
            .local_sources
            .as_ref()
            .and_then(|sources| sources.get(id))
            .ok_or(FORBIDDEN)?;
        Ok((run, source))
    }
}

pub(super) struct KnowledgeHostAuthority {
    parent: String,
    owner: AuthenticatedInterconnectScope,
    witness: ManagedSidecarRuntimeWitness,
    expires: Instant,
    action: KnowledgeAction,
    selection: BTreeSet<(SelectedKind, String)>,
    binding: Mutex<RunBinding>,
}

impl KnowledgeHostAuthority {
    fn validate(&self, app: &AppHandle, request: &SidecarHostRequest) -> Result<(), &'static str> {
        require_owner(app, &self.owner)?;
        if request.parent_request_id != self.parent
            || !self.witness.is_current()
            || Instant::now() >= self.expires
            || !request.payload.is_object()
        {
            return Err(FORBIDDEN);
        }
        let run = self.binding.lock().map_err(|_| UNAVAILABLE)?;
        if run.released_at.is_some() || !self.action.allows(&request.operation, run.id.is_some()) {
            return Err(FORBIDDEN);
        }
        Ok(())
    }

    fn claim_or_release(&self, operation: &str, payload: Value) -> Result<Value, &'static str> {
        let request: RunRequest = serde_json::from_value(payload).map_err(|_| INVALID)?;
        if !is_ref(&request.beichen_run_id, "run_", 32) {
            return Err(INVALID);
        }
        let mut binding = self.binding.lock().map_err(|_| UNAVAILABLE)?;
        match operation {
            "resource.knowledge.bind_run"
                if binding.id.is_none()
                    && binding.released_at.is_none()
                    && (self.action != KnowledgeAction::Learn || binding.sources_authorized) =>
            {
                binding.id = Some(request.beichen_run_id.clone());
            }
            "resource.knowledge.release"
                if binding.id.as_deref() == Some(request.beichen_run_id.as_str())
                    && binding.released_at.is_none() =>
            {
                binding.released_at = Some(Instant::now());
                binding.local_sources = None;
            }
            _ => return Err(FORBIDDEN),
        }
        Ok(json!({"beichen_run_id": request.beichen_run_id}))
    }

    fn sources(&self, app: &AppHandle, payload: &Value) -> Result<Value, &'static str> {
        if !payload.as_object().is_some_and(serde_json::Map::is_empty) {
            return Err(INVALID);
        }
        let local = local_sources(app, &self.owner);
        let external = external_sources(app, &self.owner, &self.selection);
        let mut selected_locators = BTreeMap::new();
        let local_table = match local {
            Ok((rows, locators)) => {
                if self.action == KnowledgeAction::Learn {
                    selected_locators = locators
                        .into_iter()
                        .filter(|(id, _)| {
                            self.selection.contains(&(SelectedKind::Local, id.clone()))
                        })
                        .map(|(id, target)| {
                            (
                                id,
                                LocalSourceLease {
                                    target,
                                    preparation: None,
                                },
                            )
                        })
                        .collect();
                }
                json!({"state":"ready", "rows": rows})
            }
            Err(code) => unavailable_table(code),
        };
        let selected_external = external.as_ref().map_or(0, |rows| {
            rows.iter()
                .filter(|row| row["canonical_url"].is_string())
                .count()
        });
        let external_table = external.map_or_else(
            unavailable_table,
            |rows| json!({"state":"ready", "rows": rows}),
        );
        let tables = json!({"local": local_table, "external": external_table});
        if serde_json::to_vec(&tables)
            .map_err(|_| CATALOG_INVALID)?
            .len()
            > MAX_SOURCE_REPLY_BYTES
        {
            return Err(CATALOG_LIMIT);
        }
        require_owner(app, &self.owner)?;
        if self.action == KnowledgeAction::Learn {
            let mut binding = self.binding.lock().map_err(|_| UNAVAILABLE)?;
            if binding.id.is_some() || binding.local_sources.is_some() {
                return Err(FORBIDDEN);
            }
            binding.sources_authorized =
                selected_locators.len() + selected_external == self.selection.len();
            binding.local_sources = Some(selected_locators);
        }
        Ok(tables)
    }

    fn prepare_source(&self, app: &AppHandle, payload: Value) -> Result<Value, String> {
        let source: Selection = serde_json::from_value(payload).map_err(|_| INVALID)?;
        if source.kind != SelectedKind::Local || !is_ref(&source.id, "local_", 64) {
            return Err(INVALID.into());
        }
        let (run, target) = {
            let binding = self.binding.lock().map_err(|_| UNAVAILABLE)?;
            let (run, source) = binding.active_source(&source.id)?;
            (run.to_owned(), source.target.clone())
        };
        let value = prepare_knowledge_material(
            app,
            &self.owner,
            json!({"target": target, "run_ref": run}),
        )?;
        let (reference, mut response) = material_reply(&value, None)?;
        self.require_material_scope(app)?;
        let mut binding = self.binding.lock().map_err(|_| UNAVAILABLE)?;
        let (current, _) = binding.active_source(&source.id)?;
        if current != run {
            return Err(FORBIDDEN.into());
        }
        let lease = binding
            .local_sources
            .as_mut()
            .and_then(|sources| sources.get_mut(&source.id))
            .ok_or(FORBIDDEN)?;
        if lease
            .preparation
            .as_ref()
            .is_some_and(|previous| previous != &reference)
        {
            return Err(RESPONSE_INVALID.into());
        }
        lease.preparation = Some(reference);
        response["id"] = json!(source.id);
        Ok(response)
    }

    fn read_source(&self, app: &AppHandle, payload: Value) -> Result<Value, String> {
        let read: ReadSourceRequest = serde_json::from_value(payload).map_err(|_| INVALID)?;
        if read.kind != SelectedKind::Local
            || !is_ref(&read.id, "local_", 64)
            || !is_ref(&read.preparation_ref, "", 32)
        {
            return Err(INVALID.into());
        }
        let target = {
            let binding = self.binding.lock().map_err(|_| UNAVAILABLE)?;
            let (_, source) = binding.active_source(&read.id)?;
            if source.preparation.as_ref().and_then(Option::as_deref)
                != Some(read.preparation_ref.as_str())
            {
                return Err(FORBIDDEN.into());
            }
            source.target.clone()
        };
        let value = read_knowledge_material(
            app,
            &self.owner,
            json!({"target": target, "offset": read.offset, "preparation_ref": read.preparation_ref}),
        )?;
        let (reference, mut response) = material_reply(&value, Some(read.offset))?;
        if reference.as_deref() != Some(read.preparation_ref.as_str()) {
            return Err(RESPONSE_INVALID.into());
        }
        self.require_material_scope(app)?;
        self.binding
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .active_source(&read.id)?;
        response["id"] = json!(read.id);
        response["offset"] = json!(read.offset);
        Ok(response)
    }

    fn require_material_scope(&self, app: &AppHandle) -> Result<(), &'static str> {
        if !self.witness.is_current() || Instant::now() >= self.expires {
            return Err(FORBIDDEN);
        }
        require_owner(app, &self.owner)
    }
}

impl DesktopBeichenState {
    pub(crate) fn resource_knowledge_request(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        action: &str,
        args: Value,
        trace: &TraceContext,
    ) -> Result<Value, String> {
        let action_kind = KnowledgeAction::parse(action)?;
        let selection = parse_selection(action_kind, &args)?;
        require_owner(app, scope)?;
        let (owner, generation, manager) = self
            .xingshi_formal_active_manager()
            .map_err(|error| error.code)?;
        if owner.person_id != scope.native.owner_person_id {
            return Err(FORBIDDEN.into());
        }
        let person = &scope.native.owner_person_id;
        let workspace = &scope.native.personal_workspace_id;
        let visibility = self.personal_tool_visibility(person, Some(workspace))?;
        let parent = format!("resource-knowledge-{}", trace.span_id);
        let mut guard =
            lock_beichen_manager_until(&manager, Instant::now() + REQUEST_WAIT, UNAVAILABLE)?;
        let witness = guard.worker_generation_witness();
        if guard.readiness() != BeichenReadiness::RuntimeReady || !witness.is_current() {
            return Err(UNAVAILABLE.into());
        }
        let authority = Arc::new(KnowledgeHostAuthority {
            parent: parent.clone(),
            owner: scope.clone(),
            witness,
            expires: Instant::now() + RUN_LEASE,
            action: action_kind,
            selection,
            binding: Mutex::default(),
        });
        let gateway = Arc::clone(&self.tool_gateway);
        let reader = Arc::clone(&self.xingshi_cognition_reader);
        let diagnostics = Arc::clone(&self.cognition_chain_diagnostics);
        let formal = Arc::clone(&self.xingshi_formal_gateway);
        let outbound = Arc::clone(&self.desktop_outbound_sink);
        let delivery = self.workbench_delivery_store_path.clone();
        let trace_id = trace.trace_id.clone();
        let host_app = app.clone();
        let native = local_trusted_cognition(scope, &parent)?;
        let callback_authority = Arc::clone(&authority);
        let handler = Arc::new(
            move |request: &SidecarHostRequest| -> Result<Value, String> {
                callback_authority.validate(&host_app, request)?;
                match request.operation.as_str() {
                    "resource.knowledge.bind_run" | "resource.knowledge.release" => {
                        callback_authority
                            .claim_or_release(&request.operation, request.payload.clone())
                            .map_err(str::to_owned)
                    }
                    "resource.knowledge.sources" => callback_authority
                        .sources(&host_app, &request.payload)
                        .map_err(str::to_owned),
                    "resource.knowledge.prepare" => {
                        callback_authority.prepare_source(&host_app, request.payload.clone())
                    }
                    "resource.knowledge.read" => {
                        callback_authority.read_source(&host_app, request.payload.clone())
                    }
                    "resource.knowledge.list_full" => {
                        let payload: KnowledgeListRequest =
                            serde_json::from_value(request.payload.clone()).map_err(|_| INVALID)?;
                        if !matches!(
                            payload.scope,
                            KnowledgeScope::Temporary | KnowledgeScope::Formal
                        ) || !(1..=50).contains(&payload.limit)
                        {
                            return Err(INVALID.into());
                        }
                        let (store, db_workspace, _operation) = xingshi_reader_binding(
                            &reader,
                            &visibility.actor_id,
                            &visibility.workspace_id,
                            "xingshi.knowledge.unavailable",
                            "xingshi.knowledge.forbidden",
                        )?;
                        let page = store
                            .list_knowledge(&db_workspace, &payload, true)
                            .map_err(|error| error.diagnostic_code())?;
                        serde_json::to_value(page).map_err(|_| RESPONSE_INVALID.into())
                    }
                    XINGSHI_IDENTITY_RESOLVE_OPERATION => {
                        let payload: XingshiIdentityResolveGatewayRequest =
                            serde_json::from_value(request.payload.clone()).map_err(|_| INVALID)?;
                        if payload.channel_account_id
                            != callback_authority.owner.native.owner_person_id
                            || payload.ingress_domain != "system_internal"
                            || payload.stable_endpoint != "module:resource_knowledge"
                        {
                            return Err(FORBIDDEN.into());
                        }
                        let canonical = SidecarHostRequest {
                            payload: json!({"ingress_domain":native.source_adapter,
                        "stable_endpoint":native.source_instance_id,"channel_account_id":native.actor_external_id}),
                            ..request.clone()
                        };
                        let resolved = dispatch_host_gateway(
                            &gateway,
                            &reader,
                            &diagnostics,
                            &formal,
                            &outbound,
                            &visibility,
                            Some(&native),
                            None,
                            &|| None,
                            &trace_id,
                            &delivery,
                            &canonical,
                        )?;
                        project_internal_identity(resolved).map_err(str::to_owned)
                    }
                    _ => {
                        let identity = host_app.state::<DesktopIdentityState>();
                        let _commit = matches!(
                            request.operation.as_str(),
                            XINGSHI_KNOWLEDGE_WRITE_OPERATION
                                | XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION
                        )
                        .then(|| identity.enter_interconnect_commit(&callback_authority.owner))
                        .transpose()?;
                        let _run_effect = if _commit.is_some() {
                            callback_authority.validate(&host_app, request)?;
                            let run = callback_authority.binding.lock().map_err(|_| UNAVAILABLE)?;
                            if run.released_at.is_some()
                                || run.id.is_none()
                                || !callback_authority.witness.is_current()
                            {
                                return Err(FORBIDDEN.into());
                            }
                            Some(run)
                        } else {
                            None
                        };
                        dispatch_host_gateway(
                            &gateway,
                            &reader,
                            &diagnostics,
                            &formal,
                            &outbound,
                            &visibility,
                            Some(&native),
                            None,
                            &|| None,
                            &trace_id,
                            &delivery,
                            request,
                        )
                        .map_err(str::to_owned)
                    }
                }
            },
        );
        if action_kind.owns_run() {
            let mut authorities = self
                .resource_knowledge_host_authorities
                .lock()
                .map_err(|_| UNAVAILABLE)?;
            if authorities.len() >= MAX_AUTHORITIES || authorities.contains_key(&parent) {
                return Err(UNAVAILABLE.into());
            }
            let retained = Arc::clone(&handler);
            guard
                .register_conversation_host_request_handler(parent.clone(), move |request| {
                    retained(request)
                })
                .map_err(|_| UNAVAILABLE)?;
            authorities.insert(parent.clone(), Arc::clone(&authority));
        }
        let immediate = Arc::clone(&handler);
        let cancelled = AtomicBool::new(false);
        let identity = app.state::<DesktopIdentityState>();
        let settings_commit = (action_kind == KnowledgeAction::SettingsWrite)
            .then(|| identity.enter_interconnect_commit(scope))
            .transpose()?;
        let exchange = guard.execute_request_with_host_gateway_timeout(
            parent.clone(),
            format!("beichen.knowledge.{action}"),
            trace.clone(),
            json!({"person_id": person, "workspace_id": workspace, "args": args}),
            REQUEST_WAIT,
            &cancelled,
            (|_| {}, move |request| immediate(request)),
        );
        drop(settings_commit);
        let value = exchange.map_err(|error| {
            error
                .failure_code()
                .filter(|code| code.starts_with("knowledge."))
                .unwrap_or(
                    if action_kind.owns_run() || action_kind == KnowledgeAction::SettingsWrite {
                        UNKNOWN
                    } else {
                        UNAVAILABLE
                    },
                )
                .to_owned()
        });
        if action_kind.owns_run()
            && !value.as_ref().is_ok_and(|value| {
                let id = value.get("beichen_run_id").and_then(Value::as_str);
                id.is_some()
                    && authority
                        .binding
                        .lock()
                        .is_ok_and(|bound| bound.id.as_deref() == id)
            })
        {
            guard.unregister_background_host_request_handler(&parent);
            self.resource_knowledge_host_authorities
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .remove(&parent);
            return value.and(Err(RESPONSE_INVALID.into()));
        }
        drop(guard);
        if !authority.witness.is_current()
            || !self.inner.lock().is_ok_and(|inner| {
                inner.desired_owner.as_ref() == Some(&owner)
                    && inner.active.as_ref().is_some_and(|active| {
                        Self::active_matches_owner(active, &owner)
                            && active.worker_generation == generation
                            && Arc::ptr_eq(&active.manager, &manager)
                    })
            })
        {
            return Err(FORBIDDEN.into());
        }
        require_owner(app, scope)?;
        value
    }

    pub(super) fn reap_resource_knowledge_host_authorities(
        &self,
        manager: &mut BeichenSidecarManager,
    ) -> Result<(), &'static str> {
        let now = Instant::now();
        let mut authorities = self
            .resource_knowledge_host_authorities
            .lock()
            .map_err(|_| UNAVAILABLE)?;
        authorities.retain(|parent, authority| {
            let finished = authority.binding.lock().is_ok_and(|run| {
                run.released_at
                    .is_some_and(|time| now.saturating_duration_since(time) >= RELEASE_GRACE)
            });
            if finished || now >= authority.expires || !authority.witness.is_current() {
                manager.unregister_background_host_request_handler(parent);
                false
            } else {
                true
            }
        });
        Ok(())
    }
}

fn local_trusted_cognition(
    scope: &AuthenticatedInterconnectScope,
    parent: &str,
) -> Result<TrustedCognitionContext, &'static str> {
    let context = TrustedCognitionContext::new(
        "yichen_native".to_owned(),
        "beichen-global".to_owned(),
        scope.native.native_principal_id.clone(),
        parent.to_owned(),
    );
    *context.identity_lookup.lock().map_err(|_| UNAVAILABLE)? = Some(TrustedIdentityLookup {
        ingress_domain: context.source_adapter.clone(),
        stable_endpoint: context.source_instance_id.clone(),
        channel_account_id: context.actor_external_id.clone(),
        native_server_basis: None,
        native_pdi_basis: None,
    });
    Ok(context)
}

fn project_internal_identity(mut resolution: Value) -> Result<Value, &'static str> {
    let row = resolution.as_object_mut().ok_or(RESPONSE_INVALID)?;
    if row.get("status").and_then(Value::as_str) == Some("resolved") {
        // The native account binding is valid for the authenticated principal, not for
        // the internal event's actor alias. Retain the canonical person/group, not its profile.
        row.remove("person_profile");
    }
    Ok(resolution)
}

fn parse_selection(
    action: KnowledgeAction,
    args: &Value,
) -> Result<BTreeSet<(SelectedKind, String)>, &'static str> {
    if !args.is_object() || serde_json::to_vec(args).map_err(|_| INVALID)?.len() > 128 * 1024 {
        return Err(INVALID);
    }
    if action != KnowledgeAction::Learn {
        return Ok(BTreeSet::new());
    }
    let LearningArgs { sources } = serde_json::from_value(args.clone()).map_err(|_| INVALID)?;
    if sources.is_empty() {
        return Err("knowledge.no_sources_selected");
    }
    if sources.len() > MAX_SELECTED {
        return Err("knowledge.source_selection_too_large");
    }
    let mut result = BTreeSet::new();
    for source in sources {
        let prefix = match source.kind {
            SelectedKind::Local => "local_",
            SelectedKind::External => "external_",
        };
        if !is_ref(&source.id, prefix, 64) || !result.insert((source.kind, source.id)) {
            return Err("knowledge.source_selection_invalid");
        }
    }
    Ok(result)
}

fn is_ref(value: &str, prefix: &str, hex_len: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|encoded| {
        encoded.len() == hex_len
            && encoded
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

fn id_for(prefix: &str, target: &Value) -> String {
    format!(
        "{prefix}_{}",
        hex::encode(Sha256::digest(target.to_string()))
    )
}

fn material_reply(
    value: &Value,
    offset: Option<u32>,
) -> Result<(Option<String>, Value), &'static str> {
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or(RESPONSE_INVALID)?;
    let reference = match value.get("preparation_ref") {
        None | Some(Value::Null) if status == "failed" => None,
        Some(Value::String(id)) if is_ref(id, "", 32) => Some(id.clone()),
        _ => return Err(RESPONSE_INVALID),
    };
    let mut response = json!({"status": status, "preparation_ref": reference});
    match status {
        "ready" => {
            if let Some(offset) = offset {
                let text = value
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| text.len() <= 8192)
                    .ok_or(RESPONSE_INVALID)?;
                let next = value.get("next_offset").ok_or(RESPONSE_INVALID)?;
                let expected = u64::from(offset) + text.chars().count() as u64;
                if !next.is_null()
                    && (text.is_empty()
                        || expected > u64::from(u32::MAX)
                        || next.as_u64() != Some(expected))
                {
                    return Err(RESPONSE_INVALID);
                }
                response["text"] = json!(text);
                response["next_offset"] = next.clone();
            }
        }
        "preparing" => {
            let stage = value
                .get("stage")
                .and_then(Value::as_str)
                .filter(|stage| {
                    matches!(
                        *stage,
                        "queued" | "staging" | "converting" | "preparing_text" | "interrupted"
                    )
                })
                .ok_or(RESPONSE_INVALID)?;
            let done = material_progress(value, "done")?;
            let total = material_progress(value, "total")?;
            if done.zip(total).is_some_and(|(done, total)| done > total) {
                return Err(RESPONSE_INVALID);
            }
            response["stage"] = json!(stage);
            response["done"] = json!(done);
            response["total"] = json!(total);
        }
        "failed" => {
            let code = value
                .get("code")
                .and_then(Value::as_str)
                .filter(|code| {
                    code.len() <= 120
                        && (code.starts_with("knowledge.") || code.starts_with("resource_manager."))
                        && code.bytes().all(|byte| {
                            byte.is_ascii_lowercase()
                                || byte.is_ascii_digit()
                                || b"._".contains(&byte)
                        })
                })
                .ok_or(RESPONSE_INVALID)?;
            response["code"] = json!(code);
        }
        _ => return Err(RESPONSE_INVALID),
    }
    Ok((reference, response))
}

fn material_progress(value: &Value, field: &str) -> Result<Option<u64>, &'static str> {
    match value.get(field) {
        Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or(RESPONSE_INVALID),
        None => Err(RESPONSE_INVALID),
    }
}

fn unavailable_table(code: &'static str) -> Value {
    json!({"state":"unavailable", "reason":code, "rows":[]})
}

#[derive(Deserialize)]
struct CatalogProjection {
    resources: Vec<CatalogResource>,
}

#[derive(Deserialize)]
struct CatalogResource {
    entry_id: String,
    resource_id: u64,
    credential_revision: u64,
    package_name: String,
    items: Vec<CatalogItem>,
}

#[derive(Deserialize)]
struct CatalogItem {
    item_id: String,
    relative_ref: Option<String>,
    source_labels: Vec<String>,
    item_projection_sha256: Option<String>,
}

#[derive(Deserialize)]
struct MaterialObservation {
    entry_id: String,
    resource_id: u64,
    item_id: String,
    credential_revision: u64,
    relative_ref: Option<String>,
    item_projection_sha256: Option<String>,
    has_standard_material: Option<bool>,
}

fn local_source_id(
    entry_id: &str,
    resource_id: u64,
    item_id: &str,
    projection: Option<&str>,
) -> String {
    id_for(
        "local",
        &json!([entry_id, resource_id, item_id, projection]),
    )
}

fn observed_materials(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> BTreeMap<String, MaterialObservation> {
    let Ok(value) = observe_knowledge_materials(app, scope) else {
        return BTreeMap::new();
    };
    let Ok(rows) = serde_json::from_value::<Vec<MaterialObservation>>(value) else {
        return BTreeMap::new();
    };
    if rows.len() > MAX_SOURCES {
        return BTreeMap::new();
    }
    let mut observations = BTreeMap::new();
    for row in rows {
        let id = local_source_id(
            &row.entry_id,
            row.resource_id,
            &row.item_id,
            row.item_projection_sha256.as_deref(),
        );
        if observations.insert(id, row).is_some() {
            return BTreeMap::new();
        }
    }
    observations
}

fn local_sources(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(Vec<Value>, BTreeMap<String, Value>), &'static str> {
    let catalog: CatalogProjection =
        serde_json::from_value(read_knowledge_resource_catalog(app, scope)?)
            .map_err(|_| CATALOG_INVALID)?;
    let observations = observed_materials(app, scope);
    let mut rows = Vec::new();
    let mut locators = BTreeMap::new();
    for resource in catalog.resources {
        for item in resource.items {
            if rows.len() >= MAX_SOURCES {
                return Err(CATALOG_LIMIT);
            }
            let name = item
                .relative_ref
                .as_ref()
                .and_then(|relative| Path::new(relative).file_name())
                .and_then(|leaf| leaf.to_str())
                .or_else(|| item.source_labels.first().map(String::as_str))
                .unwrap_or(&item.item_id);
            let format = item
                .relative_ref
                .as_deref()
                .and_then(|relative| Path::new(relative).extension())
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "unknown".to_owned());
            let supported = item
                .item_projection_sha256
                .as_deref()
                .is_some_and(|value| is_ref(value, "", 64))
                && matches!(
                    format.as_str(),
                    "docx"
                        | "pdf"
                        | "txt"
                        | "mobi"
                        | "epub"
                        | "azw3"
                        | "wps"
                        | "doc"
                        | "odt"
                        | "rtf"
                        | "md"
                        | "csv"
                        | "html"
                        | "htm"
                        | "tex"
                );
            let id = local_source_id(
                &resource.entry_id,
                resource.resource_id,
                &item.item_id,
                item.item_projection_sha256.as_deref(),
            );
            let has_standard_material = observations
                .get(&id)
                .filter(|observed| {
                    supported
                        && observed.credential_revision == resource.credential_revision
                        && observed.relative_ref == item.relative_ref
                })
                .and_then(|observed| observed.has_standard_material);
            rows.push(json!({"id":id,"title":name,"kind":format,"package_name":resource.package_name,"supported":supported,
                "unsupported_reason":(!supported).then_some("knowledge.local_format_unavailable"), "has_standard_material":has_standard_material}));
            if supported && locators.insert(id, json!({"entry_id":resource.entry_id,"resource_id":resource.resource_id,
                "item_id":item.item_id,"credential_revision":resource.credential_revision,"relative_ref":item.relative_ref})).is_some() { return Err(CATALOG_INVALID); }
        }
    }
    Ok((rows, locators))
}

fn external_sources(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    selected: &BTreeSet<(SelectedKind, String)>,
) -> Result<Vec<Value>, &'static str> {
    // Use only the same warmed workspace DB chosen by the authenticated resource runtime.
    let owner = &scope.native.owner_person_id;
    crate::authenticated_resource_store_if_ready(app, owner)?;
    let store = app
        .state::<crate::postgres::DesktopPostgresState>()
        .external_collections()?;
    let mut rows = Vec::new();
    for module in yichen_resource::external_collection::EXTERNAL_INDEX_V2_MODULE_ORDER {
        require_owner(app, scope)?;
        let entries = store
            .external_index_v2_observe_module_sources(owner, module, MAX_SOURCES)
            .map_err(|_| "knowledge.external_catalog_unavailable")?;
        for entry in entries
            .into_iter()
            .filter(|entry| entry.role == ExternalIndexV2Role::Item)
        {
            if rows.len() >= MAX_SOURCES {
                return Err(CATALOG_LIMIT);
            }
            let kind = match entry.usage_pipeline {
                Some(ExternalIndexV2UsagePipeline::Web) => "web",
                Some(ExternalIndexV2UsagePipeline::Video) => "video",
                Some(ExternalIndexV2UsagePipeline::Audio) => "audio",
                None => "unknown",
            };
            let supported_url = entry.canonical_url.as_deref().filter(|url| {
                url.len() <= 4096
                    && tauri::Url::parse(url).is_ok_and(|parsed| {
                        matches!(parsed.scheme(), "http" | "https")
                            && parsed.host_str().is_some()
                            && parsed.username().is_empty()
                            && parsed.password().is_none()
                    })
            });
            let supported = matches!(kind, "web" | "video") && supported_url.is_some();
            let id = id_for(
                "external",
                &json!([
                    entry.module_id,
                    entry.module_resource_id,
                    entry.row_revision,
                    supported_url
                ]),
            );
            let mut row = json!({"id":id, "title":entry.user_display_name.as_ref().unwrap_or(&entry.mechanical_name), "kind":kind,
                "supported":supported,"unsupported_reason":(!supported).then_some("knowledge.external_format_unavailable"), "has_standard_material":false});
            if supported && selected.contains(&(SelectedKind::External, id)) {
                row["canonical_url"] = json!(supported_url);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_and_starting_runs_cannot_exercise_mutation_or_material_routes() {
        assert!(KnowledgeAction::Workspace.allows("resource.knowledge.sources", false));
        assert!(KnowledgeAction::Entries.allows("resource.knowledge.list_full", false));
        for action in [
            KnowledgeAction::Workspace,
            KnowledgeAction::Entries,
            KnowledgeAction::Learn,
            KnowledgeAction::Internalize,
        ] {
            for operation in [
                XINGSHI_KNOWLEDGE_WRITE_OPERATION,
                XINGSHI_KNOWLEDGE_INTERNALIZE_OPERATION,
                "resource.knowledge.prepare",
                "resource.knowledge.read",
                "xingshi.identity.resolve",
            ] {
                assert!(!action.allows(operation, false));
            }
        }
        assert!(KnowledgeAction::Learn.allows(XINGSHI_KNOWLEDGE_WRITE_OPERATION, true));
        assert!(KnowledgeAction::Learn.allows("resource.knowledge.prepare", true));
        assert!(!KnowledgeAction::Internalize.allows("resource.knowledge.prepare", true));
        assert!(!KnowledgeAction::Internalize.allows(XINGSHI_KNOWLEDGE_WRITE_OPERATION, true));
        assert!(!KnowledgeAction::Learn.allows("resource.knowledge.list_full", true));
    }

    #[test]
    fn cold_material_status_preserves_a_pinned_ref_and_only_actual_page_evidence() {
        let id = "a".repeat(32);
        let pending = json!({"status":"preparing", "preparation_ref":id, "stage":"converting", "done":null, "total":null});
        assert_eq!(
            material_reply(&pending, Some(0)).unwrap(),
            (Some(id.clone()), pending)
        );
        let ready = json!({"status":"ready", "preparation_ref":id, "text":"\u{6837}A", "next_offset":9,"relative_path":"private-cache"});
        let (_, begin) = material_reply(&ready, None).unwrap();
        assert_eq!(begin, json!({"status":"ready", "preparation_ref":id}));
        let (_, page) = material_reply(&ready, Some(7)).unwrap();
        assert_eq!(
            page,
            json!({"status":"ready", "preparation_ref":id,"text":"\u{6837}A", "next_offset":9})
        );
        assert!(material_reply(&ready, Some(5)).is_err());
        assert!(material_reply(&json!({"status":"ready", "preparation_ref":null}), None).is_err());
        assert!(
            material_reply(
                &json!({"status":"failed", "preparation_ref":id,"code":"I:/private/path"}),
                Some(7)
            )
            .is_err()
        );
    }

    #[test]
    fn material_source_requires_a_bound_run_and_an_exact_selected_id() {
        let mut binding = RunBinding {
            id: Some("run_owner".into()),
            local_sources: Some(BTreeMap::from([(
                "local_a".into(),
                LocalSourceLease {
                    target: json!({"item_id":"owned"}),
                    preparation: None,
                },
            )])),
            ..RunBinding::default()
        };
        let (run, owner_source) = binding.active_source("local_a").unwrap();
        assert_eq!(run, "run_owner");
        assert!(owner_source.preparation.is_none());
        assert!(binding.active_source("local_b").is_err());
        binding.released_at = Some(Instant::now());
        assert!(binding.active_source("local_a").is_err());
    }

    #[test]
    fn selected_sources_require_exact_opaque_and_distinct_current_locators() {
        let id = id_for("local", &json!(["entry", 9, "item", "hash"]));
        let row = json!({"kind":"local", "id":id});
        assert_eq!(
            parse_selection(KnowledgeAction::Learn, &json!({"sources":[row]}))
                .unwrap()
                .len(),
            1
        );
        assert!(parse_selection(KnowledgeAction::Learn, &json!({"sources":[row,row]})).is_err());
        assert!(
            parse_selection(
                KnowledgeAction::Learn,
                &json!({"sources":[{"kind":"local", "id":id,"path":"x"}]})
            )
            .is_err()
        );
        assert!(
            parse_selection(
                KnowledgeAction::Learn,
                &json!({"sources":[{"kind":"external", "id":id}]})
            )
            .is_err()
        );
    }

    #[test]
    fn internal_actor_projection_does_not_relabel_the_native_account_profile() {
        let result = project_internal_identity(json!({"status":"resolved","person_id":"canonical-person",
            "permission_group_id":"current-group","record_id":"current-record","revision":4,
            "account_key":"native-account","person_profile":{"channel_identity_index":{"native-account":"native-principal"}}})).unwrap();
        assert_eq!(result["person_id"], "canonical-person");
        assert_eq!(result["permission_group_id"], "current-group");
        assert!(result.get("person_profile").is_none());
        assert_eq!(
            project_internal_identity(json!({"status":"unresolved"})).unwrap()["status"],
            "unresolved"
        );
    }
}
