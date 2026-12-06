use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_components::{
    COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID, COMPONENT_INSTANCE_LIST_TOOL_ID,
    COMPONENT_INSTANCE_STATUS_TOOL_ID, ComponentContentToolRuntimeBinding,
    ComponentInstanceManager, embedded_author_manifests, normalize_author_component_status,
};
use yichen_contracts::{
    COMPONENT_CONTENT_CONTRACT_VERSION, COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES,
    ComponentAuthorManifest, ComponentContentGetRequest, ComponentContentPatch,
    ComponentContentPatchEnvelope, ComponentContentPatchStatusRequest,
    ComponentContentToolRuntimeKind, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceAccessRequest, InstanceLifecycle,
    InstanceListRequest, InstanceOwnerKind, InstanceOwnerRef, NormalizedAuthorComponentStatus,
    Retryability, YichenToolCallStatus, YichenToolPackage,
};
use yichen_instance_runtime::InstanceRuntime;
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};

use crate::component_commands::ComponentInstanceCommandService;
use crate::component_content::ComponentContentService;
use crate::ipc::random_hex;

const RICH_DOCUMENT_INSPECT_MAX_SERIALIZED_TEXT_BYTES: usize = 48 * 1024;
const COMPONENT_INSTANCE_LIST_DEFAULT_LIMIT: u16 = 32;
const COMPONENT_INSTANCE_LIST_MAX_LIMIT: u16 = 64;

#[derive(Clone)]
pub struct ComponentPatchPublisher {
    publish: Arc<PublishPatch>,
}

type PublishPatch =
    dyn Fn(&ComponentContentPatchEnvelope) -> Result<(), &'static str> + Send + Sync;
type ComponentToolHandlerEntry = (String, Box<dyn YichenToolHandler>);

impl ComponentPatchPublisher {
    pub fn new(
        publish: impl Fn(&ComponentContentPatchEnvelope) -> Result<(), &'static str>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            publish: Arc::new(publish),
        }
    }

    fn emit(&self, patch: &ComponentContentPatchEnvelope) -> Result<(), &'static str> {
        (self.publish)(patch)
    }
}

pub fn component_tool_handlers(
    packages: &[YichenToolPackage],
    runtime_bindings: &[ComponentContentToolRuntimeBinding],
    instances: ComponentInstanceManager,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    patch_publisher: ComponentPatchPublisher,
) -> Result<Vec<ComponentToolHandlerEntry>, &'static str> {
    component_tool_handlers_with_access(
        packages,
        runtime_bindings,
        ComponentToolInstanceAccess::new(instances),
        runtime,
        content,
        commands,
        patch_publisher,
    )
}

fn component_tool_handlers_with_access(
    packages: &[YichenToolPackage],
    runtime_bindings: &[ComponentContentToolRuntimeBinding],
    instance_access: ComponentToolInstanceAccess,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    patch_publisher: ComponentPatchPublisher,
) -> Result<Vec<ComponentToolHandlerEntry>, &'static str> {
    let authors = Arc::new(
        embedded_author_manifests()
            .map_err(|_| "yichen.component_author_manifest_invalid")?
            .into_iter()
            .map(|manifest| (manifest.component_id.clone(), manifest))
            .collect::<BTreeMap<_, _>>(),
    );
    let services = ComponentToolHandlerServices {
        instance_access,
        runtime,
        content,
        commands,
        patch_publisher,
        authors,
    };
    let mut handlers: Vec<ComponentToolHandlerEntry> = vec![
        (
            COMPONENT_INSTANCE_LIST_TOOL_ID.to_owned(),
            Box::new(ComponentToolHandler::new(
                COMPONENT_INSTANCE_LIST_TOOL_ID.to_owned(),
                None,
                ComponentToolOperation::ListInstances,
                services.clone(),
            )),
        ),
        (
            COMPONENT_INSTANCE_STATUS_TOOL_ID.to_owned(),
            Box::new(ComponentToolHandler::new(
                COMPONENT_INSTANCE_STATUS_TOOL_ID.to_owned(),
                None,
                ComponentToolOperation::ReadStatus,
                services.clone(),
            )),
        ),
        (
            COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID.to_owned(),
            Box::new(ComponentToolHandler::new(
                COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID.to_owned(),
                None,
                ComponentToolOperation::ReadPatchStatus,
                services.clone(),
            )),
        ),
    ];
    for binding in runtime_bindings {
        let operation = match binding.runtime_kind {
            ComponentContentToolRuntimeKind::RichDocumentInspect => {
                ComponentToolOperation::RichDocumentInspect
            }
            ComponentContentToolRuntimeKind::RichDocumentPatch => {
                ComponentToolOperation::RichDocumentPatch
            }
            ComponentContentToolRuntimeKind::InstanceCommand => {
                ComponentToolOperation::InstanceCommand
            }
        };
        handlers.push((
            binding.tool_id.clone(),
            Box::new(ComponentToolHandler::new(
                binding.tool_id.clone(),
                Some(binding.component_id.clone()),
                operation,
                services.clone(),
            )),
        ));
    }
    validate_handler_coverage(
        packages,
        handlers.iter().map(|(tool_id, _)| tool_id.as_str()),
    )?;
    Ok(handlers)
}

fn validate_handler_coverage<'a>(
    packages: &[YichenToolPackage],
    handler_ids: impl IntoIterator<Item = &'a str>,
) -> Result<(), &'static str> {
    let mut declared = BTreeSet::new();
    for tool_id in packages
        .iter()
        .flat_map(|package| package.tools.iter().map(|tool| tool.tool_id.as_str()))
    {
        if !declared.insert(tool_id) {
            return Err("yichen.component_tool_definition_duplicate");
        }
    }
    let mut handlers = BTreeSet::new();
    for tool_id in handler_ids {
        if !handlers.insert(tool_id) {
            return Err("yichen.component_tool_handler_duplicate");
        }
    }
    if declared != handlers {
        return Err("yichen.component_tool_handler_coverage_invalid");
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ComponentToolOperation {
    ListInstances,
    ReadStatus,
    ReadPatchStatus,
    RichDocumentInspect,
    RichDocumentPatch,
    InstanceCommand,
}

struct ComponentToolHandler {
    tool_id: String,
    component_id: Option<String>,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    patch_publisher: ComponentPatchPublisher,
    operation: ComponentToolOperation,
    authors: Arc<BTreeMap<String, ComponentAuthorManifest>>,
    instance_access: ComponentToolInstanceAccess,
}

#[derive(Clone)]
struct ComponentToolHandlerServices {
    instance_access: ComponentToolInstanceAccess,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    patch_publisher: ComponentPatchPublisher,
    authors: Arc<BTreeMap<String, ComponentAuthorManifest>>,
}

#[derive(Clone)]
struct ComponentToolInstanceAccess {
    instances: Option<ComponentInstanceManager>,
}

impl ComponentToolInstanceAccess {
    fn new(instances: ComponentInstanceManager) -> Self {
        Self {
            instances: Some(instances),
        }
    }

    #[cfg(test)]
    fn unrestricted() -> Self {
        Self { instances: None }
    }

    fn available_ids(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Option<BTreeSet<String>>, &'static str> {
        let Some(instances) = &self.instances else {
            return Ok(None);
        };
        let ids = instances
            .list_available()
            .map_err(|_| "component.instance_status_unavailable")?
            .into_iter()
            .filter(|instance| {
                instance.person_id == person_id && instance.workspace_id == workspace_id
            })
            .map(|instance| instance.instance_id)
            .collect();
        Ok(Some(ids))
    }

    fn require_available(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
        unavailable_code: &'static str,
    ) -> Result<(), &'static str> {
        let Some(instances) = &self.instances else {
            return Ok(());
        };
        let instance = instances
            .get_available(instance_id)
            .map_err(|_| unavailable_code)?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err(unavailable_code);
        }
        Ok(())
    }
}

impl ComponentToolHandler {
    fn new(
        tool_id: String,
        component_id: Option<String>,
        operation: ComponentToolOperation,
        services: ComponentToolHandlerServices,
    ) -> Self {
        Self {
            tool_id,
            component_id,
            runtime: services.runtime,
            content: services.content,
            commands: services.commands,
            patch_publisher: services.patch_publisher,
            operation,
            authors: services.authors,
            instance_access: services.instance_access,
        }
    }

    fn execute_operation(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        match self.operation {
            ComponentToolOperation::ListInstances => self.list_instances(context, arguments),
            ComponentToolOperation::ReadStatus => self.read_status(context, arguments),
            ComponentToolOperation::ReadPatchStatus => self.read_patch_status(context, arguments),
            ComponentToolOperation::RichDocumentInspect => {
                self.inspect_rich_document(context, arguments)
            }
            ComponentToolOperation::RichDocumentPatch => {
                self.patch_rich_document(context, arguments)
            }
            ComponentToolOperation::InstanceCommand => {
                self.queue_instance_command(context, arguments)
            }
        }
    }

    fn list_instances(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: ListArguments = parse(arguments)?;
        let owner = arguments.component_id.map(|owner_id| InstanceOwnerRef {
            owner_kind: InstanceOwnerKind::Component,
            owner_id,
        });
        if arguments.limit == 0 || arguments.limit > COMPONENT_INSTANCE_LIST_MAX_LIMIT {
            return Err("component.tool_request_invalid");
        }
        if arguments
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.is_empty() || cursor.len() > 192 || !cursor.is_ascii())
        {
            return Err("component.tool_request_invalid");
        }
        let available_ids = self
            .instance_access
            .available_ids(&context.actor_id, &context.workspace_id)?;
        let mut entries = self
            .runtime
            .list(&InstanceListRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                person_id: context.actor_id.clone(),
                workspace_id: Some(context.workspace_id.clone()),
                owner,
                include_destroyed: false,
            })
            .map_err(|_| "component.instance_status_unavailable")?
            .into_iter()
            .filter(|entry| {
                available_ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&entry.instance.instance_id))
            })
            .filter(|entry| entry.instance.owner_kind == InstanceOwnerKind::Component)
            .filter(|entry| {
                arguments.include_suspended
                    || entry.instance.lifecycle != InstanceLifecycle::Suspended
            })
            .filter(|entry| self.authors.contains_key(&entry.instance.owner_id))
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| left.instance.instance_id.cmp(&right.instance.instance_id));
        let mut page = entries
            .into_iter()
            .filter(|entry| {
                arguments
                    .cursor
                    .as_ref()
                    .is_none_or(|cursor| entry.instance.instance_id.as_str() > cursor.as_str())
            })
            .take(usize::from(arguments.limit) + 1)
            .collect::<Vec<_>>();
        let has_more = page.len() > usize::from(arguments.limit);
        if has_more {
            page.truncate(usize::from(arguments.limit));
        }
        let next_cursor = has_more.then(|| {
            page.last()
                .expect("a page with a successor cannot be empty")
                .instance
                .instance_id
                .clone()
        });
        let mut instances = Vec::with_capacity(page.len());
        for entry in page {
            let manifest = self
                .authors
                .get(&entry.instance.owner_id)
                .ok_or("component.instance_author_manifest_missing")?;
            instances.push(ComponentInstanceListItem {
                schema_version: manifest.instance_rules.status_summary.schema_version,
                component_id: entry.instance.owner_id,
                instance_id: entry.instance.instance_id,
                instance_revision: entry.instance.revision,
                lifecycle_state: entry.instance.lifecycle,
                status_revision: entry.status.map(|status| status.revision),
            });
        }
        let output = json!({"instances": instances, "next_cursor": next_cursor});
        if serde_json::to_vec(&output)
            .map_err(|_| "component.instance_status_unavailable")?
            .len()
            > COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES as usize
        {
            return Err("component.instance_status_projection_invalid");
        }
        Ok(output)
    }

    fn read_status(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: InstanceArguments = parse(arguments)?;
        self.instance_access.require_available(
            &arguments.instance_id,
            &context.actor_id,
            &context.workspace_id,
            "component.instance_status_unavailable",
        )?;
        let entry = self
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: arguments.instance_id,
                person_id: context.actor_id.clone(),
                workspace_id: context.workspace_id.clone(),
            })
            .map_err(|_| "component.instance_status_unavailable")?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component {
            return Err("component.instance_not_author_component");
        }
        let manifest = self
            .authors
            .get(&entry.instance.owner_id)
            .ok_or("component.instance_author_manifest_missing")?;
        let projection: NormalizedAuthorComponentStatus =
            normalize_author_component_status(manifest, &entry)
                .map_err(|_| "component.instance_status_projection_invalid")?;
        serde_json::to_value(&projection).map_err(|_| "component.tool_response_invalid")
    }

    fn read_patch_status(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: PatchStatusArguments = parse(arguments)?;
        self.instance_access.require_available(
            &arguments.instance_id,
            &context.actor_id,
            &context.workspace_id,
            "component.content_instance_unavailable",
        )?;
        let outcome = self.content.patch_status(
            &ComponentContentPatchStatusRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                instance_id: arguments.instance_id,
                patch_id: arguments.patch_id,
            },
            &context.actor_id,
            &context.workspace_id,
        )?;
        serde_json::to_value(outcome).map_err(|_| "component.tool_response_invalid")
    }

    fn inspect_rich_document(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: InspectArguments = parse(arguments)?;
        self.instance_access.require_available(
            &arguments.instance_id,
            &context.actor_id,
            &context.workspace_id,
            "component.content_instance_unavailable",
        )?;
        let state = self.content.get(
            &ComponentContentGetRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                instance_id: arguments.instance_id.clone(),
            },
            &context.actor_id,
            &context.workspace_id,
        )?;
        let snapshot = state
            .snapshot
            .ok_or("component.content_snapshot_unavailable")?;
        if snapshot.component_id != self.required_component_id()? {
            return Err("component.content_owner_invalid");
        }
        let document_text = snapshot.document.text.as_str();
        let character_count = document_text.chars().count();
        let start = arguments.start.unwrap_or(0).min(character_count);
        let requested_end = arguments.end.unwrap_or(character_count);
        if requested_end < start {
            return Err("component.content_range_invalid");
        }
        let maximum = arguments.max_chars.unwrap_or(8_192).min(32_768);
        let candidate_end = requested_end
            .min(character_count)
            .min(start.saturating_add(maximum));
        let start_byte = byte_offset_at_character(document_text, start);
        let candidate_end_byte = byte_offset_at_character(document_text, candidate_end);
        let (end_byte, included_characters) = bounded_json_text_end(
            document_text,
            start_byte,
            candidate_end_byte,
            RICH_DOCUMENT_INSPECT_MAX_SERIALIZED_TEXT_BYTES,
        );
        let end = start.saturating_add(included_characters);
        let text = &document_text[start_byte..end_byte];
        Ok(json!({
            "instance_id": snapshot.instance_id,
            "revision": snapshot.revision,
            "title": snapshot.document.title,
            "format_id": snapshot.document.format_id,
            "text": text,
            "truncated": end < requested_end.min(character_count) || requested_end > character_count,
        }))
    }

    fn patch_rich_document(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: PatchArguments = parse(arguments)?;
        self.instance_access.require_available(
            &arguments.instance_id,
            &context.actor_id,
            &context.workspace_id,
            "component.content_instance_unavailable",
        )?;
        let patch = ComponentContentPatchEnvelope {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            patch_id: format!("patch-{}", random_hex(12)?),
            component_id: self.required_component_id()?.to_owned(),
            instance_id: arguments.instance_id.clone(),
            expected_revision: arguments.expected_revision,
            patch: arguments.patch,
        };
        self.content
            .queue_patch(patch.clone(), &context.actor_id, &context.workspace_id)?;
        // Delivery is only a wake-up hint. The scoped pending queue remains
        // the source of truth when no renderer is mounted or event delivery
        // is temporarily unavailable.
        let _ = self.patch_publisher.emit(&patch);
        Ok(json!({
            "status": "queued",
            "instance_id": patch.instance_id,
            "expected_revision": patch.expected_revision,
            "patch_id": patch.patch_id,
        }))
    }

    fn queue_instance_command(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        let arguments: InstanceCommandArguments = parse(arguments)?;
        self.instance_access.require_available(
            &arguments.instance_id,
            &context.actor_id,
            &context.workspace_id,
            "component.instance_command_instance_unavailable",
        )?;
        let command = self.commands.enqueue(
            self.required_component_id()?,
            &self.tool_id,
            &arguments.instance_id,
            arguments.expected_revision,
            arguments.command,
            &context.actor_id,
            &context.workspace_id,
        )?;
        Ok(json!({
            "status": "queued",
            "component_id": command.component_id,
            "instance_id": command.instance_id,
            "expected_revision": command.expected_revision,
            "command_id": command.command_id,
        }))
    }

    fn required_component_id(&self) -> Result<&str, &'static str> {
        self.component_id
            .as_deref()
            .ok_or("component.tool_binding_invalid")
    }
}

fn byte_offset_at_character(text: &str, character_index: usize) -> usize {
    text.char_indices()
        .nth(character_index)
        .map_or(text.len(), |(byte_index, _)| byte_index)
}

fn bounded_json_text_end(
    text: &str,
    start_byte: usize,
    candidate_end_byte: usize,
    maximum_serialized_bytes: usize,
) -> (usize, usize) {
    let mut serialized_bytes = 0usize;
    let mut included_characters = 0usize;
    let mut end_byte = start_byte;
    for (relative_byte, character) in text[start_byte..candidate_end_byte].char_indices() {
        let character_bytes = json_escaped_character_len(character);
        if serialized_bytes.saturating_add(character_bytes) > maximum_serialized_bytes {
            break;
        }
        serialized_bytes += character_bytes;
        included_characters += 1;
        end_byte = start_byte + relative_byte + character.len_utf8();
    }
    (end_byte, included_characters)
}

fn json_escaped_character_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{0008}' | '\t' | '\n' | '\u{000c}' | '\r' => 2,
        '\u{0000}'..='\u{001f}' => 6,
        _ => character.len_utf8(),
    }
}

impl YichenToolHandler for ComponentToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        match self.execute_operation(context, arguments) {
            Ok(output) => YichenToolHandlerOutcome::Succeeded(output),
            Err(code) => failure(context, code),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    #[serde(default)]
    component_id: Option<String>,
    #[serde(default)]
    include_suspended: bool,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_component_instance_list_limit")]
    limit: u16,
}

const fn default_component_instance_list_limit() -> u16 {
    COMPONENT_INSTANCE_LIST_DEFAULT_LIMIT
}

#[derive(Serialize)]
struct ComponentInstanceListItem {
    schema_version: u16,
    component_id: String,
    instance_id: String,
    instance_revision: u64,
    lifecycle_state: InstanceLifecycle,
    status_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceArguments {
    instance_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchStatusArguments {
    instance_id: String,
    patch_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectArguments {
    instance_id: String,
    #[serde(default)]
    start: Option<usize>,
    #[serde(default)]
    end: Option<usize>,
    #[serde(default)]
    max_chars: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchArguments {
    instance_id: String,
    expected_revision: u64,
    patch: ComponentContentPatch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceCommandArguments {
    instance_id: String,
    expected_revision: u64,
    command: Value,
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> Result<T, &'static str> {
    serde_json::from_value(value.clone()).map_err(|_| "component.tool_request_invalid")
}

fn failure(context: &YichenToolExecutionContext, code: &'static str) -> YichenToolHandlerOutcome {
    let (category, retryability) = match code {
        "component.tool_request_invalid"
        | "component.content_range_invalid"
        | "component.instance_command_invalid" => (ErrorCategory::Validation, Retryability::Never),
        "component.content_revision_conflict"
        | "component.content_patch_duplicate"
        | "component.instance_command_revision_conflict"
        | "component.instance_command_duplicate"
        | "component.instance_command_revision_busy" => {
            (ErrorCategory::Conflict, Retryability::Manual)
        }
        "component.instance_command_future_revision_cleared"
        | "component.instance_command_control_revision_mismatch_cleared" => {
            (ErrorCategory::Integrity, Retryability::Manual)
        }
        "component.content_patch_busy"
        | "component.instance_command_capacity_reached"
        | "component.instance_command_global_capacity_reached" => (
            ErrorCategory::DependencyUnavailable,
            Retryability::Automatic,
        ),
        "component.content_owner_invalid"
        | "component.content_scope_mismatch"
        | "component.instance_command_owner_invalid"
        | "component.instance_command_scope_mismatch" => {
            (ErrorCategory::Authorization, Retryability::Never)
        }
        "component.content_instance_unavailable"
        | "component.content_snapshot_unavailable"
        | "component.content_patch_status_unknown"
        | "component.instance_status_unavailable"
        | "component.instance_command_instance_unavailable"
        | "component.instance_command_control_revision_unavailable" => {
            (ErrorCategory::NotFound, Retryability::AfterCondition)
        }
        _ => (ErrorCategory::DependencyUnavailable, Retryability::Manual),
    };
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        context.trace_id.clone(),
    )
    .expect("static component tool error must be valid");
    YichenToolHandlerOutcome::Failed {
        status: YichenToolCallStatus::Failed,
        error,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        COMPONENT_CONTENT_MAX_TEXT_BYTES, CommandEnvelope, CommandOutcome,
        ComponentContentDocument, ComponentContentPublishRequest, ComponentInstanceCreateRequest,
        InstanceCreateRequest, InstanceObjectRef, InstanceSafeField, InstanceSafeFieldValue,
        InstanceStatusDraft, InstanceStatusPublishRequest, TraceContext,
    };

    use super::*;
    use crate::component_content::ComponentContentStore;
    use crate::component_host::{COMPONENT_INSTANCE_CREATE_COMMAND, DesktopComponentState};

    fn caller_principal() -> yichen_tool_registry::YichenToolCallerPrincipal {
        yichen_tool_registry::YichenToolCallerPrincipal::system("module.component_tools_test")
            .expect("test caller principal")
    }

    fn services() -> (InstanceRuntime, ComponentContentService) {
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
            .expect("instance");
        let content =
            ComponentContentService::new(runtime.clone(), ComponentContentStore::default());
        content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 0,
                    document: ComponentContentDocument {
                        title: Some("Draft".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "hello world".to_owned(),
                        rich_document: Some(json!({"root": {}})),
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("content");
        (runtime, content)
    }

    fn authors() -> Arc<BTreeMap<String, ComponentAuthorManifest>> {
        Arc::new(
            embedded_author_manifests()
                .expect("embedded author manifests")
                .into_iter()
                .map(|manifest| (manifest.component_id.clone(), manifest))
                .collect(),
        )
    }

    #[test]
    fn reserved_resource_instance_is_invisible_to_ordinary_component_tools() {
        let host = DesktopComponentState::new().expect("component host");
        let create = CommandEnvelope::new(
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            "create-reserved-reader",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: host.catalog_snapshot().expect("catalog").catalog,
                component_id: "yichen.reader".to_owned(),
            },
        )
        .expect("create envelope");
        let created = host
            .handle_transient_create(
                create,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
                "resource-use-owner",
            )
            .expect("reserved create");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("reserved reader creation must succeed")
        };
        let instance_id = data.instance.expect("reserved reader").instance_id;
        let services = ComponentToolHandlerServices {
            instance_access: ComponentToolInstanceAccess::new(host.instance_manager_service()),
            runtime: host.runtime_service(),
            content: host.content_service(),
            commands: host.command_service(),
            patch_publisher: ComponentPatchPublisher::new(|_| Ok(())),
            authors: authors(),
        };
        let context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: caller_principal(),
            call_id: "1".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        let list = ComponentToolHandler::new(
            COMPONENT_INSTANCE_LIST_TOOL_ID.to_owned(),
            None,
            ComponentToolOperation::ListInstances,
            services.clone(),
        )
        .execute_operation(&context, &json!({}))
        .expect("ordinary list");
        assert!(list["instances"].as_array().expect("instances").is_empty());

        let status = ComponentToolHandler::new(
            COMPONENT_INSTANCE_STATUS_TOOL_ID.to_owned(),
            None,
            ComponentToolOperation::ReadStatus,
            services.clone(),
        );
        assert_eq!(
            status.execute_operation(&context, &json!({"instance_id": instance_id})),
            Err("component.instance_status_unavailable")
        );

        let command = ComponentToolHandler::new(
            "yichen.reader.content.open_local".to_owned(),
            Some("yichen.reader".to_owned()),
            ComponentToolOperation::InstanceCommand,
            services,
        );
        assert_eq!(
            command.execute_operation(
                &context,
                &json!({
                    "instance_id": instance_id,
                    "expected_revision": 1,
                    "command": {"kind": "open_local"}
                }),
            ),
            Err("component.instance_command_instance_unavailable")
        );
    }

    fn test_handler(
        tool_id: &str,
        component_id: Option<&str>,
        operation: ComponentToolOperation,
        runtime: InstanceRuntime,
        content: ComponentContentService,
    ) -> ComponentToolHandler {
        test_handler_with_patch_publisher(
            tool_id,
            component_id,
            operation,
            runtime,
            content,
            ComponentPatchPublisher::new(|_| Ok(())),
        )
    }

    fn test_handler_with_patch_publisher(
        tool_id: &str,
        component_id: Option<&str>,
        operation: ComponentToolOperation,
        runtime: InstanceRuntime,
        content: ComponentContentService,
        patch_publisher: ComponentPatchPublisher,
    ) -> ComponentToolHandler {
        let commands = ComponentInstanceCommandService::new(runtime.clone());
        ComponentToolHandler::new(
            tool_id.to_owned(),
            component_id.map(str::to_owned),
            operation,
            ComponentToolHandlerServices {
                instance_access: ComponentToolInstanceAccess::unrestricted(),
                runtime,
                content,
                commands,
                patch_publisher,
                authors: authors(),
            },
        )
    }

    #[test]
    fn inspect_is_bounded_and_patch_is_queued_for_the_renderer() {
        let (runtime, content) = services();
        let handler = test_handler(
            "yichen.journal.content.inspect",
            Some("yichen.journal"),
            ComponentToolOperation::RichDocumentInspect,
            runtime.clone(),
            content.clone(),
        );
        let context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: caller_principal(),
            call_id: "1".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        let value = handler
            .execute_operation(
                &context,
                &json!({"instance_id": "instance-01", "start": 0, "max_chars": 5}),
            )
            .expect("inspect");
        assert_eq!(value["text"], "hello");
        assert_eq!(value["truncated"], true);

        let patch = test_handler(
            "yichen.journal.content.patch",
            Some("yichen.journal"),
            ComponentToolOperation::RichDocumentPatch,
            runtime,
            content.clone(),
        );
        patch
            .execute_operation(
                &context,
                &json!({
                    "instance_id": "instance-01",
                    "expected_revision": 1,
                    "patch": {"kind": "append_text", "text": " again"}
                }),
            )
            .expect("patch");
        assert_eq!(
            content
                .get(
                    &ComponentContentGetRequest {
                        contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                        instance_id: "instance-01".to_owned(),
                    },
                    "person-01",
                    "workspace-01",
                )
                .expect("state")
                .pending_patches
                .len(),
            1
        );
    }

    #[test]
    fn inspect_large_document_materializes_only_the_requested_character_window() {
        let (runtime, content) = services();
        let suffix = "界终";
        let prefix_length = COMPONENT_CONTENT_MAX_TEXT_BYTES - suffix.len();
        let text = format!("{}{}", "a".repeat(prefix_length), suffix);
        content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 1,
                    document: ComponentContentDocument {
                        title: Some("Large draft".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text,
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("large content");
        let handler = test_handler(
            "yichen.journal.content.inspect",
            Some("yichen.journal"),
            ComponentToolOperation::RichDocumentInspect,
            runtime,
            content,
        );
        let value = handler
            .execute_operation(
                &YichenToolExecutionContext {
                    actor_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    caller_principal: caller_principal(),
                    call_id: "1".repeat(32),
                    trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    deadline_unix_ms: u64::MAX,
                },
                &json!({
                    "instance_id": "instance-01",
                    "start": prefix_length,
                    "max_chars": 2
                }),
            )
            .expect("bounded large inspect");

        assert_eq!(value["text"], suffix);
        assert_eq!(value["truncated"], false);
    }

    #[test]
    fn inspect_caps_the_json_encoded_utf8_window_below_the_tool_result_limit() {
        let (runtime, content) = services();
        let text = "\u{1f600}".repeat(32_768);
        content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 1,
                    document: ComponentContentDocument {
                        title: Some("Emoji draft".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text,
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("emoji content");
        let handler = test_handler(
            "yichen.journal.content.inspect",
            Some("yichen.journal"),
            ComponentToolOperation::RichDocumentInspect,
            runtime,
            content,
        );
        let value = handler
            .execute_operation(
                &YichenToolExecutionContext {
                    actor_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    caller_principal: caller_principal(),
                    call_id: "1".repeat(32),
                    trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    deadline_unix_ms: u64::MAX,
                },
                &json!({"instance_id": "instance-01", "max_chars": 32_768}),
            )
            .expect("bounded emoji inspect");

        let returned_text = value["text"].as_str().expect("text");
        assert!(returned_text.chars().count() < 32_768);
        assert!(returned_text.len() <= RICH_DOCUMENT_INSPECT_MAX_SERIALIZED_TEXT_BYTES);
        assert_eq!(value["truncated"], true);
        assert!(serde_json::to_vec(&value).expect("serialized output").len() <= 65_536);
    }

    #[test]
    fn json_text_budget_counts_escaped_control_characters() {
        let text = "\u{0001}".repeat(10_000);
        let (end_byte, included_characters) = bounded_json_text_end(&text, 0, text.len(), 48);

        assert_eq!(end_byte, 8);
        assert_eq!(included_characters, 8);
        assert_eq!(
            serde_json::to_vec(&text[..end_byte])
                .expect("encoded")
                .len(),
            50
        );
    }

    #[test]
    fn patch_event_failure_keeps_the_successful_durable_admission() {
        let (runtime, content) = services();
        let handler = test_handler_with_patch_publisher(
            "yichen.journal.content.patch",
            Some("yichen.journal"),
            ComponentToolOperation::RichDocumentPatch,
            runtime,
            content.clone(),
            ComponentPatchPublisher::new(|_| Err("component.patch_event_delivery_failed")),
        );
        let context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: caller_principal(),
            call_id: "1".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };

        let result = handler
            .execute_operation(
                &context,
                &json!({
                    "instance_id": "instance-01",
                    "expected_revision": 1,
                    "patch": {"kind": "append_text", "text": " again"}
                }),
            )
            .expect("durable queue admission remains successful");
        assert_eq!(result["status"], "queued");
        let state = content
            .get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: "instance-01".to_owned(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("pending queue");
        assert_eq!(state.pending_patches.len(), 1);
        assert_eq!(state.pending_patches[0].patch_id, result["patch_id"]);
    }

    #[test]
    fn patch_status_tool_reads_only_the_scoped_bounded_outcome() {
        let (runtime, content) = services();
        let status = test_handler(
            COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID,
            None,
            ComponentToolOperation::ReadPatchStatus,
            runtime,
            content.clone(),
        );
        let context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: caller_principal(),
            call_id: "1".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        content
            .queue_patch(
                ComponentContentPatchEnvelope {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    patch_id: "patch-status-01".to_owned(),
                    component_id: "yichen.journal".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 1,
                    patch: ComponentContentPatch::AppendText {
                        text: " again".to_owned(),
                    },
                },
                "person-01",
                "workspace-01",
            )
            .expect("queue patch");

        let queued = status
            .execute_operation(
                &context,
                &json!({"instance_id": "instance-01", "patch_id": "patch-status-01"}),
            )
            .expect("queued status");
        assert_eq!(queued["status"], "queued");
        assert_eq!(queued["resulting_revision"], Value::Null);
        assert_eq!(queued["cause"], Value::Null);
        assert_eq!(
            status.execute_operation(
                &YichenToolExecutionContext {
                    actor_id: "person-other".to_owned(),
                    ..context.clone()
                },
                &json!({"instance_id": "instance-01", "patch_id": "patch-status-01"}),
            ),
            Err("component.content_instance_unavailable")
        );

        content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: "instance-01".to_owned(),
                    expected_revision: 1,
                    document: ComponentContentDocument {
                        title: Some("Draft".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "hello world again".to_owned(),
                        rich_document: None,
                    },
                    applied_patch_ids: vec!["patch-status-01".to_owned()],
                },
                "person-01",
                "workspace-01",
            )
            .expect("apply patch");
        let applied = status
            .execute_operation(
                &context,
                &json!({"instance_id": "instance-01", "patch_id": "patch-status-01"}),
            )
            .expect("applied status");
        assert_eq!(applied["status"], "applied");
        assert_eq!(applied["expected_revision"], 1);
        assert_eq!(applied["resulting_revision"], 2);
    }

    #[test]
    fn author_status_tool_returns_the_normalized_manifest_projection() {
        let (runtime, content) = services();
        runtime
            .publish_status(&InstanceStatusPublishRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 1,
                status: InstanceStatusDraft {
                    title: Some("Journal".to_owned()),
                    summary: Some("Editing a journal".to_owned()),
                    dirty: true,
                    current_object_ref: None,
                    selection_ref: None,
                    safe_fields: vec![
                        InstanceSafeField {
                            key: "yichen.journal.active_surface_id".to_owned(),
                            value: InstanceSafeFieldValue::String(
                                "yichen.journal.surface.document".to_owned(),
                            ),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.document_format".to_owned(),
                            value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.has_unsaved_changes".to_owned(),
                            value: InstanceSafeFieldValue::Boolean(true),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.word_count".to_owned(),
                            value: InstanceSafeFieldValue::Integer(12),
                        },
                    ],
                    available_commands: vec!["yichen.journal.content.inspect".to_owned()],
                },
            })
            .expect("journal status");
        let handler = test_handler(
            COMPONENT_INSTANCE_STATUS_TOOL_ID,
            None,
            ComponentToolOperation::ReadStatus,
            runtime,
            content,
        );
        let value = handler
            .execute_operation(
                &YichenToolExecutionContext {
                    actor_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    caller_principal: caller_principal(),
                    call_id: "1".repeat(32),
                    trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    deadline_unix_ms: u64::MAX,
                },
                &json!({"instance_id": "instance-01"}),
            )
            .expect("normalized status");

        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["component_id"], "yichen.journal");
        assert_eq!(value["projection"]["draft_presence"], true);
        assert_eq!(value["projection"]["has_unsaved_changes"], true);
        assert!(value["projection"].get("safe_fields").is_none());
        let normalized = serde_json::from_value::<NormalizedAuthorComponentStatus>(value)
            .expect("public normalized status contract");
        normalized.validate().expect("valid normalized status");
    }

    #[test]
    fn instance_list_returns_only_lightweight_manifest_metadata() {
        let (runtime, content) = services();
        runtime
            .publish_status(&InstanceStatusPublishRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                expected_revision: 1,
                status: InstanceStatusDraft {
                    title: Some("Journal".to_owned()),
                    summary: Some("private raw summary".to_owned()),
                    dirty: true,
                    current_object_ref: Some(InstanceObjectRef {
                        object_type: "journal.private_object".to_owned(),
                        object_id: "private-object-id".to_owned(),
                        committed_revision: Some(1),
                    }),
                    selection_ref: None,
                    safe_fields: vec![
                        InstanceSafeField {
                            key: "yichen.journal.active_surface_id".to_owned(),
                            value: InstanceSafeFieldValue::String(
                                "yichen.journal.surface.document".to_owned(),
                            ),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.document_format".to_owned(),
                            value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.has_unsaved_changes".to_owned(),
                            value: InstanceSafeFieldValue::Boolean(true),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.word_count".to_owned(),
                            value: InstanceSafeFieldValue::Integer(12),
                        },
                    ],
                    available_commands: vec!["yichen.journal.private_command".to_owned()],
                },
            })
            .expect("journal status");
        let handler = test_handler(
            COMPONENT_INSTANCE_LIST_TOOL_ID,
            None,
            ComponentToolOperation::ListInstances,
            runtime,
            content,
        );
        let value = handler
            .execute_operation(
                &YichenToolExecutionContext {
                    actor_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    caller_principal: caller_principal(),
                    call_id: "1".repeat(32),
                    trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    deadline_unix_ms: u64::MAX,
                },
                &json!({"component_id": "yichen.journal"}),
            )
            .expect("bounded list");

        let item = value["instances"][0].as_object().expect("list item");
        assert_eq!(
            item.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "component_id",
                "instance_id",
                "instance_revision",
                "lifecycle_state",
                "schema_version",
                "status_revision",
            ])
        );
        assert_eq!(value["next_cursor"], Value::Null);
        let encoded = serde_json::to_string(&value).expect("serialized list");
        assert!(!encoded.contains("private raw summary"));
        assert!(!encoded.contains("private-object-id"));
        assert!(!encoded.contains("private_command"));
        assert!(!encoded.contains("safe_fields"));
        assert!(!encoded.contains("projection"));
    }

    #[test]
    fn instance_list_pages_256_large_runtime_statuses_below_the_result_cap() {
        let runtime = InstanceRuntime::default();
        for index in 0..256 {
            let instance_id = format!("instance-{index:03}");
            runtime
                .create_or_reuse(&InstanceCreateRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    owner_kind: InstanceOwnerKind::Component,
                    owner_id: "yichen.journal".to_owned(),
                    instance_id: instance_id.clone(),
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                })
                .expect("instance");
            runtime
                .publish_status(&InstanceStatusPublishRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    instance_id,
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    expected_revision: 1,
                    status: InstanceStatusDraft {
                        title: Some("t".repeat(256)),
                        summary: Some("s".repeat(1_024)),
                        dirty: false,
                        current_object_ref: None,
                        selection_ref: None,
                        safe_fields: (0..32)
                            .map(|field| InstanceSafeField {
                                key: format!("yichen.journal.metric_{field:02}"),
                                value: InstanceSafeFieldValue::String("x".repeat(256)),
                            })
                            .collect(),
                        available_commands: Vec::new(),
                    },
                })
                .expect("maximum runtime status");
        }
        let content =
            ComponentContentService::new(runtime.clone(), ComponentContentStore::default());
        let handler = test_handler(
            COMPONENT_INSTANCE_LIST_TOOL_ID,
            None,
            ComponentToolOperation::ListInstances,
            runtime,
            content,
        );
        let context = YichenToolExecutionContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: caller_principal(),
            call_id: "1".repeat(32),
            trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
            deadline_unix_ms: u64::MAX,
        };
        let mut cursor: Option<String> = None;
        let mut seen = BTreeSet::new();
        loop {
            let value = handler
                .execute_operation(&context, &json!({"cursor": cursor, "limit": 64}))
                .expect("bounded page");
            let encoded = serde_json::to_vec(&value).expect("serialized page");
            assert!(encoded.len() <= COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES as usize);
            let page = value["instances"].as_array().expect("instances");
            assert!(!page.is_empty());
            assert!(page.len() <= 64);
            for item in page {
                assert!(item.get("projection").is_none());
                seen.insert(
                    item["instance_id"]
                        .as_str()
                        .expect("instance id")
                        .to_owned(),
                );
            }
            cursor = value["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen.len(), 256);
    }

    #[test]
    fn generated_component_tools_have_exactly_one_desktop_handler() {
        let (runtime, content) = services();
        let packages = yichen_components::component_tool_packages()
            .expect("generated component tool packages");
        let bindings = yichen_components::component_content_tool_runtime_bindings()
            .expect("generated runtime bindings");
        let commands = ComponentInstanceCommandService::new(runtime.clone());
        let handlers = component_tool_handlers_with_access(
            &packages,
            &bindings,
            ComponentToolInstanceAccess::unrestricted(),
            runtime,
            content,
            commands,
            ComponentPatchPublisher::new(|_| Ok(())),
        )
        .expect("complete component handler coverage");
        let declared = packages
            .iter()
            .flat_map(|package| package.tools.iter().map(|tool| tool.tool_id.as_str()))
            .collect::<BTreeSet<_>>();
        let registered = handlers
            .iter()
            .map(|(tool_id, _)| tool_id.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(registered, declared);
    }

    #[test]
    fn a_second_author_instance_command_gets_a_dynamic_working_handler() {
        let mut packages = yichen_components::component_tool_packages()
            .expect("generated component tool packages");
        let template = packages
            .iter()
            .find(|package| package.package_id == "yichen.journal.content")
            .expect("journal package")
            .tools
            .iter()
            .find(|tool| tool.side_effect == yichen_contracts::YichenToolSideEffect::Write)
            .expect("write template")
            .clone();
        let mut command_tool = template;
        command_tool.tool_id = "yichen.synthetic.content.command".to_owned();
        command_tool.package_id = "yichen.synthetic.content".to_owned();
        command_tool.display_name = "Synthetic instance command".to_owned();
        command_tool.summary = "Queue one synthetic command for its owning instance.".to_owned();
        command_tool.input_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["instance_id", "expected_revision", "command"],
            "properties": {
                "instance_id": {"type": "string"},
                "expected_revision": {"type": "integer", "minimum": 1},
                "command": {"type": "object"}
            }
        });
        command_tool.output_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["status", "component_id", "instance_id", "expected_revision", "command_id"],
            "properties": {
                "status": {"const": "queued"},
                "component_id": {"type": "string"},
                "instance_id": {"type": "string"},
                "expected_revision": {"type": "integer", "minimum": 1},
                "command_id": {"type": "string"}
            }
        });
        command_tool.required_permissions = vec!["component.synthetic.command.write".to_owned()];
        command_tool.manual_ref = "manual.component.yichen_synthetic".to_owned();
        command_tool.provider_module = "component.yichen_synthetic".to_owned();
        let synthetic_package = YichenToolPackage {
            package_id: "yichen.synthetic.content".to_owned(),
            version: "0.2.0".to_owned(),
            display_name: "Synthetic component".to_owned(),
            summary: "A second author fixture for dynamic handler construction.".to_owned(),
            manual_ref: "manual.component.yichen_synthetic".to_owned(),
            provider_module: "component.yichen_synthetic".to_owned(),
            tools: vec![command_tool],
        };
        synthetic_package.validate().expect("synthetic package");
        packages.push(synthetic_package);
        packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));

        let mut bindings = yichen_components::component_content_tool_runtime_bindings()
            .expect("generated runtime bindings");
        bindings.push(ComponentContentToolRuntimeBinding {
            component_id: "yichen.synthetic".to_owned(),
            tool_id: "yichen.synthetic.content.command".to_owned(),
            runtime_kind: ComponentContentToolRuntimeKind::InstanceCommand,
        });
        bindings.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));

        let runtime = InstanceRuntime::default();
        runtime
            .create_or_reuse(&yichen_contracts::InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.synthetic".to_owned(),
                instance_id: "synthetic-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
            })
            .expect("synthetic runtime instance");
        let content =
            ComponentContentService::new(runtime.clone(), ComponentContentStore::default());
        let commands = ComponentInstanceCommandService::new(runtime.clone());
        let mut handlers = component_tool_handlers_with_access(
            &packages,
            &bindings,
            ComponentToolInstanceAccess::unrestricted(),
            runtime,
            content,
            commands.clone(),
            ComponentPatchPublisher::new(|_| Ok(())),
        )
        .expect("dynamic handlers");
        let (_, handler) = handlers
            .iter_mut()
            .find(|(tool_id, _)| tool_id == "yichen.synthetic.content.command")
            .expect("synthetic handler");
        let outcome = handler.execute(
            &YichenToolExecutionContext {
                actor_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                caller_principal: caller_principal(),
                call_id: "1".repeat(32),
                trace_id: "0123456789abcdef0123456789abcdef".to_owned(),
                deadline_unix_ms: u64::MAX,
            },
            &json!({
                "instance_id": "synthetic-01",
                "expected_revision": 1,
                "command": {"kind": "play"}
            }),
        );
        assert!(matches!(outcome, YichenToolHandlerOutcome::Succeeded(_)));
        let pulled = commands
            .pull(
                &yichen_contracts::ComponentInstanceCommandPullRequest {
                    contract_version: yichen_contracts::COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: "synthetic-01".to_owned(),
                    limit: 8,
                },
                "person-01",
                "workspace-01",
            )
            .expect("pull synthetic command");
        assert_eq!(pulled.commands.len(), 1);
        assert_eq!(pulled.commands[0].component_id, "yichen.synthetic");
        assert_eq!(pulled.commands[0].command["kind"], "play");
    }

    #[test]
    fn handler_coverage_rejects_missing_orphan_and_duplicate_ids() {
        let packages = yichen_components::component_tool_packages()
            .expect("generated component tool packages");
        let declared = packages
            .iter()
            .flat_map(|package| package.tools.iter().map(|tool| tool.tool_id.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            validate_handler_coverage(&packages, declared.iter().copied()),
            Ok(())
        );
        assert_eq!(
            validate_handler_coverage(&packages, declared.iter().copied().skip(1)),
            Err("yichen.component_tool_handler_coverage_invalid")
        );
        assert_eq!(
            validate_handler_coverage(
                &packages,
                declared.iter().copied().chain(["yichen.orphan.execute"]),
            ),
            Err("yichen.component_tool_handler_coverage_invalid")
        );
        assert_eq!(
            validate_handler_coverage(
                &packages,
                declared.iter().copied().chain(declared.first().copied()),
            ),
            Err("yichen.component_tool_handler_duplicate")
        );
    }
}
