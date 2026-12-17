use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use yichen_contracts::{
    BrowserServiceGeneration, BrowserServiceLeaseRef, BrowserServiceOperationCorrelationRef,
    BrowserServicePageRef, CommandEnvelope, CommandResponseEnvelope, SidecarHostRequest,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::conversation_attachment_ingress::{self, ConversationAttachmentIngress, WORKBENCH_SELECT};
use crate::llm_workbench::DesktopLlmWorkbenchState;

#[path = "conversation_permission_roster.rs"]
mod permission_roster;
#[path = "conversation_engineering_backup.rs"]
mod engineering_backup;
#[path = "conversation_engineering_original.rs"]
mod engineering_original;
#[path = "conversation_project_plugin.rs"]
mod project_plugin;
#[path = "conversation_computer_use.rs"]
mod computer_use;
pub(crate) use project_plugin::ProjectPluginTaskState;

pub(crate) const NATIVE_ROUTE: &str = "conversation-framework-native";
pub(crate) const NATIVE_DIALOG_ROUTE: &str = "conversation-native-dialog";
pub(crate) const PROJECT_ARCHIVE_DIALOG_ROUTE: &str = "conversation-project-archive-dialog";
pub(crate) const ATTACHMENT_PICKER_ROUTE: &str = "conversation-attachment-picker";
const NATIVE_CALLBACK: &str = "conversation.framework.native";
const PROJECT_ARCHIVE_DIALOG_BUSY: &str = "conversation.framework.project_plugin_archive_dialog_busy";
static NATIVE_DIALOG: Mutex<()> = Mutex::new(());
static PROJECT_ARCHIVE_DIALOG: Mutex<()> = Mutex::new(());
static ATTACHMENT_PICKER_DIALOG: Mutex<()> = Mutex::new(());
const BUILTIN_INSPIRATION_PLUGIN: &str = include_str!("../../../../components/system/yichen.inspiration_generator/workbench-plugin/yichen-plugin.json");
pub(crate) const DIRECTORY_MUTATION_RECEIPT: &str = "conversation.framework.mutation.receipt";
pub(crate) const SESSION_BRANCH: &str = "conversation.framework.session.branch";
const COPY_SESSION_LINK: &str = "conversation.framework.session.link.copy";
const RESOLVE_SESSION_LINK: &str = "conversation.framework.session.link.resolve";
const LIST_CITATIONS: &str = "conversation.framework.citations.list";
const OPEN_ORIGINAL: &str = "conversation.framework.engineering.original.open";
const DESIGN_MATERIALS_LIST: &str = "conversation.framework.design.materials.list";
const DESIGN_MATERIALS_SELECT: &str = "conversation.framework.design.materials.select";
const DESIGN_MATERIALS_REMOVE: &str = "conversation.framework.design.materials.remove";
const DESIGN_MATERIALS_READ: &str = "conversation.framework.design.materials.read";
const DESIGN_VIDEO_PICKER: &str = "design.materials.select";
const DESIGN_VIDEO_CURRENT: &str = "design.materials.current";
const DESIGN_VIDEO_PICKER_BUSY: &str = "conversation.framework.design_material_picker_busy";
const DESIGN_VIDEO_INVALID: &str = "conversation.framework.design_material_invalid";

pub(crate) fn is_design_material_operation(operation: &str) -> bool {
    matches!(operation, DESIGN_MATERIALS_LIST | DESIGN_MATERIALS_SELECT | DESIGN_MATERIALS_REMOVE | DESIGN_MATERIALS_READ)
}

pub(crate) fn design_material_failure_code(is_design_material: bool, code: &str) -> Option<&'static str> {
    if !is_design_material {
        return None;
    }
    [DESIGN_VIDEO_INVALID, DESIGN_VIDEO_PICKER_BUSY, "conversation.framework.design_material_limit",
        "conversation.framework.design_material_unavailable", "conversation.framework.design_material_picker_timed_out"]
        .into_iter().find(|known| *known == code)
}

pub(crate) fn plugin_failure_code(code: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "conversation.framework.plugin_access_denied",
        "conversation.framework.plugin_catalog_capacity",
        "conversation.framework.plugin_catalog_unavailable",
        "conversation.framework.plugin_cleanup_pending",
        "conversation.framework.plugin_exists",
        "conversation.framework.plugin_import_busy",
        "conversation.framework.plugin_import_unavailable",
        "conversation.framework.plugin_generic_name_invalid",
        "conversation.framework.plugin_data_unavailable",
        "conversation.framework.plugin_data_not_found",
        "conversation.framework.plugin_mutation_conflict",
        "conversation.framework.plugin_not_enabled",
        "conversation.framework.plugin_not_found",
        "conversation.framework.plugin_object_unavailable",
        "conversation.framework.plugin_owner_admission_required",
        "conversation.framework.plugin_preview_expired",
        "conversation.framework.plugin_repository_review_required",
        "conversation.framework.plugin_result_unknown",
        "conversation.framework.plugin_upgrade_busy",
        "conversation.framework.plugin_upgrade_cancelled",
        "conversation.framework.plugin_upgrade_confirmation_failed",
        "conversation.framework.plugin_upgrade_confirmation_too_large",
        "conversation.framework.plugin_upgrade_data_conflict",
        "conversation.framework.plugin_upgrade_data_incompatible",
        "conversation.framework.plugin_upgrade_local_capture_required",
        "conversation.framework.plugin_upgrade_mcp_admission_unavailable",
        "conversation.framework.plugin_upgrade_not_committed",
        "conversation.framework.plugin_upgrade_unavailable",
        "conversation.framework.plugin_upgrade_unchanged",
        "conversation.framework.plugin_revision_conflict",
        "conversation.framework.plugin_workspace_denied",
        "conversation.framework.plugin_compatibility_unverified",
        "conversation.framework.plugin_compatibility_incompatible",
        "conversation.framework.plugin_data_schema_unsupported",
        "conversation.framework.plugin_component_adapter_unavailable",
        "conversation.framework.plugin_component_instance_unavailable",
        "conversation.framework.plugin_dependency_missing",
        "conversation.framework.plugin_dependency_not_enabled",
        "conversation.framework.plugin_dependency_version_mismatch",
        "conversation.framework.plugin_dependency_cycle",
        "conversation.framework.plugin_dependency_check_limit",
        "conversation.framework.plugin_dependency_unavailable",
        "conversation.framework.plugin_dependency_component_owner_unavailable",
        "conversation.framework.plugin_dependency_channel_owner_unavailable",
        "conversation.framework.plugin_dependency_tool_group_owner_unavailable",
        "conversation.framework.plugin_dependency_mcp_owner_unavailable",
        "conversation.framework.plugin_dependency_skill_owner_unavailable",
        "conversation.framework.plugin_interactive_change_invalid",
        "conversation.framework.plugin_interactive_data_capacity",
        "conversation.framework.plugin_interactive_data_unavailable",
        "conversation.framework.plugin_interactive_instance_unavailable",
        "conversation.framework.plugin_interactive_page_invalid",
        "conversation.framework.plugin_interactive_page_unavailable",
        "conversation.framework.plugin_interactive_session_denied",
        "conversation.framework.plugin_mcp_access_denied",
        "conversation.framework.plugin_mcp_already_approved",
        "conversation.framework.plugin_mcp_declaration_invalid",
        "conversation.framework.plugin_mcp_endpoint_denied",
        "conversation.framework.plugin_mcp_endpoint_invalid",
        "conversation.framework.plugin_mcp_probe_failed",
        "conversation.framework.plugin_mcp_program_invalid",
        "conversation.framework.plugin_mcp_registry_capacity",
        "conversation.framework.plugin_mcp_registry_unavailable",
        "conversation.framework.plugin_mcp_request_conflict",
        "conversation.framework.plugin_mcp_result_unknown",
        "conversation.framework.plugin_mcp_review_busy",
        "conversation.framework.plugin_mcp_review_expired",
        "conversation.framework.plugin_mcp_review_unavailable",
        "conversation.framework.plugin_mcp_revision_conflict",
        "conversation.framework.plugin_mcp_sdk_unavailable",
        "conversation.framework.plugin_mcp_tool_not_exported",
        "conversation.framework.project_plugin_management_denied",
        "conversation.framework.project_plugin_binding_conflict",
        "conversation.framework.project_plugin_directory_mismatch",
        "conversation.framework.project_plugin_skill_unavailable",
        "conversation.framework.project_plugin_skill_conflict",
        "conversation.framework.project_plugin_skill_kind_conflict",
        "conversation.framework.project_plugin_skill_not_applied",
        "conversation.framework.project_plugin_operation_pending",
        "conversation.framework.project_plugin_task_pending",
        "conversation.framework.project_plugin_task_unconfirmed",
        "conversation.framework.project_plugin_task_not_completed",
        "conversation.framework.project_plugin_model_unavailable",
        "conversation.framework.project_plugin_channel_unavailable",
        "conversation.framework.project_plugin_source_changed",
        "conversation.framework.project_plugin_source_unavailable",
        "conversation.framework.project_plugin_page_invalid",
        "conversation.framework.project_plugin_page_conflict",
        "conversation.framework.project_plugin_page_source_unavailable",
        "conversation.framework.project_plugin_page_picker_busy",
        "conversation.framework.project_plugin_pages_unavailable",
        "conversation.framework.project_plugin_page_result_unknown",
        PROJECT_ARCHIVE_DIALOG_BUSY,
        "conversation.framework.project_plugin_archive_dialog_timed_out",
        "conversation.framework.project_plugin_archive_busy",
        "conversation.framework.project_plugin_archive_invalid",
        "conversation.framework.project_plugin_archive_partial_retained",
        "conversation.framework.project_plugin_archive_complete_selection_required",
        "conversation.framework.project_plugin_archive_complete_material_unavailable",
        "conversation.framework.project_plugin_archive_legacy_material_conflict",
        "conversation.framework.project_plugin_archive_preview_changed",
        "conversation.framework.project_plugin_archive_skill_limit_exceeded",
        "conversation.framework.project_plugin_archive_skill_not_applied",
        "conversation.framework.project_plugin_archive_skill_result_unknown",
    ];
    KNOWN.iter().copied().find(|known| *known == code)
}

pub(crate) fn schedule_failure_code(code: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "conversation.framework.schedule_request_invalid",
        "conversation.framework.schedule_model_denied",
        "conversation.framework.schedule_not_found",
        "conversation.framework.schedule_operation_conflict",
        "conversation.framework.schedule_revision_conflict",
        "conversation.framework.schedule_clock_regressed",
        "conversation.framework.schedule_capacity",
        "conversation.framework.schedule_id_conflict",
        "conversation.framework.schedule_state_invalid",
        "conversation.framework.schedule_generation_conflict",
        "conversation.framework.storage_unavailable",
        "conversation.framework.storage_result_unknown",
    ];
    KNOWN.iter().copied().find(|known| *known == code)
}

pub(crate) fn directory_receipt_failure_code(is_directory_receipt: bool, code: &str) -> Option<&'static str> {
    (is_directory_receipt && code == "conversation.framework.mutation_conflict")
        .then_some("conversation.framework.mutation_conflict")
}

pub(crate) fn control_failure_code(code: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "conversation.framework.actor_denied",
        "conversation.framework.agent_safe_boundary_required",
        "conversation.framework.agent_source_unavailable",
        "conversation.framework.approval_expired",
        "conversation.framework.approval_invalidated",
        "conversation.framework.approval_stopped",
        "conversation.framework.binding_denied",
        "conversation.framework.cursor_invalid",
        "conversation.framework.directory_capacity",
        "conversation.framework.directory_grant_conflict",
        "conversation.framework.directory_selection_changed",
        // Cold recovery blocked new admission on an earlier effect, not this request.
        "conversation.framework.effect_result_unknown",
        "conversation.framework.history_unavailable",
        "conversation.framework.mutation_conflict",
        "conversation.framework.mutation_denied",
        "conversation.framework.native_authority_unavailable",
        "conversation.framework.native_identity_changed",
        "conversation.framework.native_identity_invalid",
        "conversation.framework.native_operation_denied",
        "conversation.framework.native_request_invalid",
        "conversation.framework.project_closed",
        "conversation.framework.project_depth_exceeded",
        "conversation.framework.project_directory_cleanup_busy",
        "conversation.framework.project_directory_write_failed",
        "conversation.framework.queue_conflict",
        "conversation.framework.request_invalid",
        "conversation.framework.revision_conflict",
        "conversation.framework.session_busy",
        "conversation.framework.session_closed",
        "conversation.framework.source_unavailable",
        "llm.interactive.authority_unavailable",
        "llm.interactive.input_invalid",
        "llm.interactive.model_denied",
        "llm.interactive.model_unavailable",
        "llm.interactive.queue_conflict",
        "llm.interactive.queue_entry_interrupted",
        "llm.interactive.queue_entry_missing",
        "llm.interactive.queue_full",
        "llm.interactive.queue_steer_has_attachments",
        "llm.interactive.queue_steer_incompatible",
        "llm.interactive.queue_steer_policy_changed",
        "llm.interactive.request_conflict",
        "llm.interactive.request_invalid",
        "llm.interactive.runtime_unavailable",
        "llm.interactive.scope_denied",
        // A regular queue.start and context.compact still reject a live turn.
        "llm.interactive.turn_busy",
        "llm.interactive.turn_compacting",
        "llm.interactive.turn_stale",
    ];
    KNOWN.iter().copied().find(|known| *known == code)
}

pub(crate) fn branch_failure_code(code: &str) -> Option<&'static str> {
    [
        "conversation.framework.branch_boundary_invalid",
        "conversation.framework.branch_denied",
        "conversation.framework.branch_history_too_large",
        "conversation.framework.branch_history_unavailable",
        "conversation.framework.branch_result_unknown",
    ].into_iter().find(|known| *known == code)
}

pub(crate) fn permission_failure_code(code: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "conversation.framework.permission_request_invalid",
        "conversation.framework.permission_settings_denied",
        "conversation.framework.permission_mode_denied",
        "conversation.framework.permission_roster_unavailable",
        "conversation.framework.permission_subject_unavailable",
        "conversation.framework.permission_subject_denied",
        "conversation.framework.permission_catalog_unavailable",
        "conversation.framework.permission_revision_conflict",
        "conversation.framework.permission_option_unavailable",
        "conversation.framework.permission_capacity",
        "conversation.framework.grant_denied",
        "conversation.framework.project_denied",
        "conversation.framework.project_usage_unavailable",
        "conversation.framework.session_denied",
        "conversation.framework.session_link_invalid",
        "conversation.framework.session_link_unavailable",
        "conversation.framework.directory_access_request_invalid",
        "conversation.framework.directory_access_denied",
        "conversation.framework.directory_access_conflict",
        "conversation.framework.directory_selection_busy",
        "conversation.framework.directory_selection_denied",
        "conversation.framework.directory_selection_expired",
        "conversation.framework.directory_selection_invalid",
        "conversation.framework.directory_selection_stale",
        "conversation.framework.project_directory_capacity_invalid",
        "conversation.framework.project_directory_denied",
        "conversation.framework.project_directory_duplicate_invalid",
        "conversation.framework.project_directory_preview_busy",
        "conversation.framework.project_directory_request_invalid",
        "conversation.framework.project_directory_revision_conflict",
        "conversation.framework.browser_document_revoke_unconfirmed",
        "conversation.framework.storage_result_unknown",
        "conversation.framework.engineering_backup_denied",
        "conversation.framework.engineering_backup_unavailable",
        "conversation.framework.engineering_backup_request_invalid",
        "conversation.framework.engineering_backup_request_conflict",
        "conversation.framework.engineering_backup_export_unknown",
        "conversation.framework.engineering_backup_export_capacity",
        "conversation.framework.engineering_original_denied",
        "conversation.framework.engineering_original_request_invalid",
        "conversation.framework.engineering_original_reveal_unknown",
        "conversation.framework.engineering_original_open_unknown",
        "conversation.framework.engineering_original_unavailable",
    ];
    KNOWN.iter().copied().find(|known| *known == code)
}

pub(crate) fn voice_failure_code(code: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "llm.interactive.voice.busy",
        "llm.interactive.voice.model_unavailable",
        "llm.interactive.voice.stt_disabled",
        "llm.interactive.voice.tts_disabled",
        "llm.interactive.voice.settings_cancelled",
        "llm.interactive.voice.settings_conflict",
        "llm.interactive.voice.settings_model_unavailable",
        "llm.interactive.voice.settings_request_invalid",
        "llm.interactive.voice.settings_unavailable",
    ];
    KNOWN.iter().copied().find(|known| *known == code)
}

pub(crate) fn compaction_preference_failure_code(code: &str) -> Option<&'static str> {
    [
        "conversation.framework.compaction_preference_denied",
        "conversation.framework.compaction_preference_invalid",
        "conversation.framework.compaction_preference_conflict",
        "conversation.framework.compaction_preference_unavailable",
        "conversation.framework.compaction_preference_result_unknown",
    ].into_iter().find(|known| *known == code)
}

pub(crate) fn identity_payload(scope: &AuthenticatedInterconnectScope, operation: &str, payload: Value) -> Value {
    json!({
        "owner_person_id": scope.native.owner_person_id,
        "subject_id": scope.native.native_principal_id,
        "workspace_id": scope.native.personal_workspace_id,
        "identity_epoch": scope.epoch,
        "host_version": env!("CARGO_PKG_VERSION"),
        "operation": operation,
        "payload": payload,
    })
}

/// A private feature may verify one exact session without making a design
/// discoverable in the ordinary sidebar. Never fall back between these routes.
pub(crate) struct LocalSessionPin<'a> {
    pub workspace: &'a str,
    pub project: &'a str,
    pub conversation: &'a str,
    pub owner_epoch: u64,
    pub design: bool,
}

impl LocalSessionPin<'_> {
    pub fn lookup(&self) -> (&'static str, Value) {
        let target = json!({
            "project_id": self.project,
            "conversation_id": self.conversation,
            "owner_epoch": self.owner_epoch,
        });
        if self.design {
            ("conversation.framework.design.session", target)
        } else {
            ("conversation.framework.session.sidebar", json!({"pins":[target]}))
        }
    }

    pub fn verified<'r>(&self, response: &'r Value) -> Option<&'r Value> {
        let row = if self.design {
            if response["logical_project"] != true || response["target"]["kind"] != "workbench" {
                return None;
            }
            response
        } else {
            if response["workspace_id"] != self.workspace {
                return None;
            }
            let [row] = response["pinned"].as_array()?.as_slice() else { return None; };
            row
        };
        (row["state"] == "open"
            && row["session"]["authority"] == "workbench"
            && row["session"]["source_workspace_id"] == self.workspace
            && row["project_id"] == self.project
            && row["session"]["conversation_id"] == self.conversation
            && row["owner_epoch"] == self.owner_epoch)
            .then_some(row)
    }
}

async fn invoke(
    app: AppHandle,
    webview: tauri::Webview,
    request: CommandEnvelope<Value>,
    operation: &'static str,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    if webview.label() != "main" || (operation.starts_with("conversation.framework.project.plugin.pages.")
        || operation.starts_with("conversation.framework.design.")
        || operation == LIST_CITATIONS) && !crate::ipc_caller::is_main_renderer(&webview) {
        return Err("conversation.framework.local_owner_required");
    }
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != operation || !request.payload.is_object() {
        return Err("desktop.invalid_command_name");
    }
    let design_materials = is_design_material_operation(operation);
    if design_materials {
        crate::standard_tasks::require_local_owner_webview(&webview, "conversation.framework.local_owner_required")
            .map_err(|_| "conversation.framework.local_owner_required")?;
    }
    if operation == RESOLVE_SESSION_LINK && !request.payload.get("link").and_then(Value::as_str)
        .is_some_and(|link| !link.is_empty() && link.len() <= 4096)
    {
        return Err("conversation.framework.session_link_invalid");
    }
    tauri::async_runtime::spawn_blocking(move || {
        if design_materials {
            crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
        }
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        workbench.ensure_person_active(&scope.native.owner_person_id)?;
        let trace = request.trace.child(crate::ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        identity.check_interconnect_scope(&scope)?;
        let mut payload = request.payload;
        let ingress = app.try_state::<ConversationAttachmentIngress>();
        let _selection = if operation == WORKBENCH_SELECT {
            if payload.get("shortcut_ref").is_some() {
                return Err("conversation.framework.attachment_selection_invalid");
            }
            if payload.get("shortcut").is_some() {
                Some(ingress.as_ref().ok_or("conversation.framework.attachment_selection_invalid")?.bind(&scope, &mut payload)?)
            } else { None }
        } else { None };
        let mut native = identity_payload(&scope, operation, payload);
        if !matches!(operation, "conversation.framework.session.sidebar" | "conversation.framework.session.history.read"
            | COPY_SESSION_LINK | RESOLVE_SESSION_LINK | LIST_CITATIONS)
            && !operation.starts_with("conversation.framework.design.") {
            native["local_document_available"] = json!(crate::browser::local_document::can_accept_document(&app) == Ok(true));
            native["computer_use_capture_available"] = json!(computer_use::is_local_available(&app));
        }
        if matches!(operation, "conversation.framework.project.list" | "conversation.framework.session.sidebar") {
            native["project_plugin_coordinator"] = json!(true);
        }
        let page_effect = if matches!(operation, "conversation.framework.project.plugin.pages.commit" | "conversation.framework.project.plugin.pages.remove"
            | "conversation.framework.project.plugin.release" | "conversation.framework.project.plugin.delete" | "conversation.framework.project.delete")
        {
            native.pointer("/payload/project_id").and_then(Value::as_str).filter(|id| object_id(id)).map(str::to_owned)
        } else { None };
        let value = if project_plugin::handles(operation) {
            project_plugin::coordinate(&app, &scope, operation, &native)
        } else { workbench.native_conversation_request(
            &scope.native.owner_person_id, trace.clone(),
            native,
        ) };
        if let Some(project) = page_effect {
            crate::conversation_project_pages::invalidate_project(&app, project);
        }
        let value = value?;
        identity.check_interconnect_scope(&scope)?;
        if design_materials {
            crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, value)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }).await.map_err(|_| "conversation.framework.worker_unavailable")?
}

macro_rules! conversation_command {
    ($name:ident, $operation:expr) => {
        #[tauri::command]
        pub(crate) async fn $name(app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>)
            -> Result<CommandResponseEnvelope<Value>, &'static str>
        {
            invoke(app, webview, request, $operation).await
        }
    };
}

conversation_command!(conversation_framework_project_directory_select, "conversation.framework.project.directory.select");
conversation_command!(conversation_framework_project_directory_update, "conversation.framework.project.directory.update");
conversation_command!(conversation_framework_project_list, "conversation.framework.project.list");
conversation_command!(conversation_framework_project_create, "conversation.framework.project.create");
conversation_command!(conversation_framework_project_rename, "conversation.framework.project.rename");
conversation_command!(conversation_framework_project_delete, "conversation.framework.project.delete");
conversation_command!(conversation_framework_project_usage, "conversation.framework.project.usage");
// Project-plugin lifecycle uses only the local main-webview owner ingress.
conversation_command!(conversation_framework_project_plugin_view, "conversation.framework.project.plugin.view");
conversation_command!(conversation_framework_project_plugin_create, "conversation.framework.project.plugin.create");
conversation_command!(conversation_framework_project_plugin_convert, "conversation.framework.project.plugin.convert");
conversation_command!(conversation_framework_project_plugin_update, "conversation.framework.project.plugin.update");
conversation_command!(conversation_framework_project_plugin_release, "conversation.framework.project.plugin.release");
conversation_command!(conversation_framework_project_plugin_delete, "conversation.framework.project.plugin.delete");
conversation_command!(conversation_framework_project_plugin_receipt, "conversation.framework.project.plugin.receipt");
conversation_command!(conversation_framework_project_plugin_skill_limit_get, "conversation.framework.project.plugin.skill_limit.get");
conversation_command!(conversation_framework_project_plugin_skill_limit_set, "conversation.framework.project.plugin.skill_limit.set");
conversation_command!(conversation_framework_project_plugin_skill_add, "conversation.framework.project.plugin.skill.add");
conversation_command!(conversation_framework_project_plugin_skill_remove, "conversation.framework.project.plugin.skill.remove");
conversation_command!(conversation_framework_project_plugin_skill_receipt, "conversation.framework.project.plugin.skill.receipt");
conversation_command!(conversation_framework_project_plugin_pages_list, "conversation.framework.project.plugin.pages.list");
conversation_command!(conversation_framework_project_plugin_pages_preview, "conversation.framework.project.plugin.pages.preview");
conversation_command!(conversation_framework_project_plugin_pages_commit, "conversation.framework.project.plugin.pages.commit");
conversation_command!(conversation_framework_project_plugin_pages_reorder, "conversation.framework.project.plugin.pages.reorder");
conversation_command!(conversation_framework_project_plugin_pages_remove, "conversation.framework.project.plugin.pages.remove");
conversation_command!(conversation_framework_project_plugin_archive_preview_export, "conversation.framework.project.plugin.archive.preview_export");
conversation_command!(conversation_framework_project_plugin_archive_inspect_skill, "conversation.framework.project.plugin.archive.inspect_skill");
conversation_command!(conversation_framework_project_plugin_archive_export, "conversation.framework.project.plugin.archive.export");
conversation_command!(conversation_framework_project_plugin_archive_preview_import, "conversation.framework.project.plugin.archive.preview_import");
conversation_command!(conversation_framework_project_plugin_archive_import, "conversation.framework.project.plugin.archive.import");
conversation_command!(conversation_framework_schedule_list, "conversation.framework.schedule.list");
conversation_command!(conversation_framework_schedule_get, "conversation.framework.schedule.get");
conversation_command!(conversation_framework_schedule_create, "conversation.framework.schedule.create");
conversation_command!(conversation_framework_schedule_update, "conversation.framework.schedule.update");
conversation_command!(conversation_framework_schedule_set_enabled, "conversation.framework.schedule.set_enabled");
conversation_command!(conversation_framework_schedule_remove, "conversation.framework.schedule.remove");
conversation_command!(conversation_framework_session_list, "conversation.framework.session.list");
conversation_command!(conversation_framework_session_link_copy, COPY_SESSION_LINK);
conversation_command!(conversation_framework_session_link_resolve, RESOLVE_SESSION_LINK);
conversation_command!(conversation_framework_session_sidebar, "conversation.framework.session.sidebar");
conversation_command!(conversation_framework_session_history_read, "conversation.framework.session.history.read");
conversation_command!(conversation_framework_citations_list, LIST_CITATIONS);
conversation_command!(conversation_framework_design_list, "conversation.framework.design.list");
conversation_command!(conversation_framework_design_create, "conversation.framework.design.create");
conversation_command!(conversation_framework_design_view, "conversation.framework.design.view");
conversation_command!(conversation_framework_design_select, "conversation.framework.design.select");
conversation_command!(conversation_framework_design_session, "conversation.framework.design.session");
conversation_command!(conversation_framework_design_sessions_list, "conversation.framework.design.sessions.list");
conversation_command!(conversation_framework_design_sessions_create, "conversation.framework.design.sessions.create");
conversation_command!(conversation_framework_design_settings_get, "conversation.framework.design.settings.get");
conversation_command!(conversation_framework_design_settings_save, "conversation.framework.design.settings.save");
conversation_command!(conversation_framework_design_materials_list, DESIGN_MATERIALS_LIST);
conversation_command!(conversation_framework_design_materials_select, DESIGN_MATERIALS_SELECT);
conversation_command!(conversation_framework_design_materials_remove, DESIGN_MATERIALS_REMOVE);
conversation_command!(conversation_framework_design_materials_read, DESIGN_MATERIALS_READ);
conversation_command!(conversation_framework_session_create, "conversation.framework.session.create");
conversation_command!(conversation_framework_session_branch, SESSION_BRANCH);
conversation_command!(conversation_framework_session_rename, "conversation.framework.session.rename");
conversation_command!(conversation_framework_session_delete, "conversation.framework.session.delete");
conversation_command!(conversation_framework_session_policy_update, "conversation.framework.session.policy.update");
conversation_command!(conversation_framework_mutation_receipt, DIRECTORY_MUTATION_RECEIPT);
conversation_command!(conversation_framework_approval_resolve, "conversation.framework.approval.resolve");
conversation_command!(conversation_framework_agent_view, "conversation.framework.agent.view");
conversation_command!(conversation_framework_plugin_list, "conversation.framework.plugin.list");
conversation_command!(conversation_framework_plugin_import_preview, "conversation.framework.plugin.import.preview");
conversation_command!(conversation_framework_plugin_builtin_preview, "conversation.framework.plugin.builtin.preview");
conversation_command!(conversation_framework_plugin_create_generic, "conversation.framework.plugin.create.generic");
conversation_command!(conversation_framework_plugin_environment_get, "conversation.framework.plugin.environment.get");
conversation_command!(conversation_framework_plugin_environment_update, "conversation.framework.plugin.environment.update");
conversation_command!(conversation_framework_plugin_import_commit, "conversation.framework.plugin.import.commit");
conversation_command!(conversation_framework_plugin_upgrade_commit, "conversation.framework.plugin.upgrade.commit");
conversation_command!(conversation_framework_plugin_enable, "conversation.framework.plugin.enable");
conversation_command!(conversation_framework_plugin_remove, "conversation.framework.plugin.remove");
conversation_command!(conversation_framework_plugin_page, "conversation.framework.plugin.page");
conversation_command!(conversation_framework_plugin_interactive_open, "conversation.framework.plugin.interactive.open");
conversation_command!(conversation_framework_plugin_interactive_update, "conversation.framework.plugin.interactive.update");
conversation_command!(conversation_framework_plugin_interactive_session, "conversation.framework.plugin.interactive.session");
conversation_command!(conversation_framework_plugin_interactive_close, "conversation.framework.plugin.interactive.close");
conversation_command!(conversation_framework_plugin_component_open, "conversation.framework.plugin.component.open");
conversation_command!(conversation_framework_plugin_component_check, "conversation.framework.plugin.component.check");
conversation_command!(conversation_framework_plugin_component_close, "conversation.framework.plugin.component.close");
conversation_command!(conversation_framework_plugin_selection_read, "conversation.framework.plugin.selection.read");
conversation_command!(conversation_framework_plugin_selection_update, "conversation.framework.plugin.selection.update");
conversation_command!(conversation_framework_plugin_mutation_receipt, "conversation.framework.plugin.mutation.receipt");
conversation_command!(conversation_framework_plugin_mcp_list, "conversation.framework.plugin.mcp.list");
conversation_command!(conversation_framework_plugin_mcp_probe, "conversation.framework.plugin.mcp.probe");
conversation_command!(conversation_framework_plugin_mcp_commit, "conversation.framework.plugin.mcp.commit");
conversation_command!(conversation_framework_plugin_mcp_revoke, "conversation.framework.plugin.mcp.revoke");
conversation_command!(conversation_framework_sequence_preferences_get, "conversation.framework.sequence.preferences.get");
conversation_command!(conversation_framework_sequence_preferences_set, "conversation.framework.sequence.preferences.set");
conversation_command!(conversation_framework_compaction_preferences_get, "conversation.framework.compaction.preferences.get");
conversation_command!(conversation_framework_compaction_preferences_set, "conversation.framework.compaction.preferences.set");
conversation_command!(conversation_framework_permissions_get, "conversation.framework.permissions.get");
conversation_command!(conversation_framework_permissions_set, "conversation.framework.permissions.set");
conversation_command!(conversation_framework_permissions_defaults, "conversation.framework.permissions.defaults");
conversation_command!(conversation_framework_session_directories_list, "conversation.framework.session.directories.list");
conversation_command!(conversation_framework_session_directories_revoke, "conversation.framework.session.directories.revoke");
conversation_command!(conversation_framework_attachment_select, WORKBENCH_SELECT);
conversation_command!(conversation_framework_attachment_add, "conversation.framework.attachment.add");
conversation_command!(conversation_framework_attachment_list, "conversation.framework.attachment.list");
conversation_command!(conversation_framework_attachment_remove, "conversation.framework.attachment.remove");
conversation_command!(conversation_framework_attachment_preview, "conversation.framework.attachment.preview");
conversation_command!(conversation_framework_attachment_visual_preview, "conversation.framework.attachment.visual_preview");
conversation_command!(conversation_framework_presentation_read, "conversation.framework.presentation.read");
conversation_command!(conversation_framework_presentation_ack, "conversation.framework.presentation.ack");
conversation_command!(conversation_framework_presentation_close, "conversation.framework.presentation.close");
conversation_command!(conversation_framework_engineering_backups_list, "conversation.framework.engineering.backups.list");
conversation_command!(conversation_framework_engineering_backup_export, "conversation.framework.engineering.backup.export");
conversation_command!(conversation_framework_engineering_originals_list, "conversation.framework.engineering.originals.list");
conversation_command!(conversation_framework_engineering_original_reveal, "conversation.framework.engineering.original.reveal");

#[tauri::command]
pub(crate) async fn conversation_framework_engineering_original_open(
    app: AppHandle,
    caller: tauri::Webview,
    request: CommandEnvelope<engineering_original::OpenTarget>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    crate::conversation_desktop_targets::dispatch(app, caller, request, OPEN_ORIGINAL, |app, _, scope, trace, target| {
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        workbench.ensure_person_active(&scope.native.owner_person_id)?;
        let (_admission, payload) = engineering_original::admit_open(&scope.epoch, target)?;
        workbench.native_conversation_request(&scope.native.owner_person_id, trace,
            identity_payload(scope, OPEN_ORIGINAL, payload))
    }).await
}

conversation_command!(conversation_framework_engineering_command_status, "conversation.framework.engineering.command.status");
conversation_command!(llm_interactive_model_options, "llm.interactive.model_options");
conversation_command!(llm_interactive_turn_start, "llm.interactive.turn.start");
conversation_command!(llm_interactive_turn_queue, "llm.interactive.turn.queue");
conversation_command!(llm_interactive_turn_steer, "llm.interactive.turn.steer");
conversation_command!(llm_interactive_turn_interrupt, "llm.interactive.turn.interrupt");
conversation_command!(llm_interactive_events_read, "llm.interactive.events.read");
conversation_command!(llm_interactive_queue_list, "llm.interactive.queue.list");
conversation_command!(llm_interactive_queue_receipt, "llm.interactive.queue.receipt");
conversation_command!(llm_interactive_context_compact, "llm.interactive.context.compact");
conversation_command!(llm_interactive_context_receipt, "llm.interactive.context.receipt");
conversation_command!(llm_interactive_queue_update, "llm.interactive.queue.update");
conversation_command!(llm_interactive_queue_remove, "llm.interactive.queue.remove");
conversation_command!(llm_interactive_queue_reorder, "llm.interactive.queue.reorder");
conversation_command!(llm_interactive_queue_start, "llm.interactive.queue.start");
conversation_command!(llm_interactive_voice_status, "llm.interactive.voice.status");
conversation_command!(llm_interactive_voice_stage_chunk, "llm.interactive.voice.stage_chunk");
conversation_command!(llm_interactive_voice_transcribe, "llm.interactive.voice.transcribe");
conversation_command!(llm_interactive_voice_discard, "llm.interactive.voice.discard");
conversation_command!(llm_interactive_voice_speak, "llm.interactive.voice.speak");
conversation_command!(llm_interactive_voice_settings_get, "llm.interactive.voice.settings.get");
conversation_command!(llm_interactive_voice_settings_set, "llm.interactive.voice.settings.set");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeCallback {
    owner_person_id: String,
    subject_id: String,
    workspace_id: String,
    identity_epoch: String,
    action: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdditionalDirectorySelection {
    directory: String,
    access: AdditionalDirectoryAccess,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AdditionalDirectoryAccess {
    Read,
    Write,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserCleanup {
    project_id: String,
    conversation_id: String,
    owner_epoch: u64,
}

const BROWSER_OFFER_UNAVAILABLE: &str = "browser_service.conversation_offer_unavailable";
const BROWSER_OFFER_WINDOW_MS: u64 = 6_000;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserPageOfferRequest {
    scope: BrowserCleanup,
    operation_id: String,
    sequence_revision: u64,
    deadline_unix_ms: u64,
    lease: BrowserServiceLeaseRef,
    page: BrowserServicePageRef,
    document_generation: BrowserServiceGeneration,
}

impl BrowserPageOfferRequest {
    fn validate(&self, now: u64) -> Result<Duration, &'static str> {
        if !object_id(&self.operation_id) || self.sequence_revision > MAX_SAFE_INTEGER
            || self.lease.validate().is_err() || self.page.validate().is_err()
            || self.document_generation.validate().is_err()
        {
            return Err(BROWSER_OFFER_UNAVAILABLE);
        }
        self.deadline_unix_ms.checked_sub(now)
            .filter(|remaining| (1..=BROWSER_OFFER_WINDOW_MS).contains(remaining))
            .map(Duration::from_millis).ok_or(BROWSER_OFFER_UNAVAILABLE)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfirmation {
    phase: String,
    transport: String,
    target: String,
    program_sha256: Option<String>,
    arguments: Vec<String>,
    plugin: String,
    package_digest: String,
    tools: Vec<McpToolConfirmation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpToolConfirmation {
    name: String,
    sha256: Option<String>,
    approval: String,
}

fn mcp_confirmation(value: Value) -> Result<(String, &'static str), &'static str> {
    let invalid = "conversation.framework.plugin_mcp_review_unavailable";
    let request: McpConfirmation = serde_json::from_value(value).map_err(|_| invalid)?;
    let digest = |text: &str| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let visible = |text: &str, max| !text.is_empty() && text.len() <= max
        && !text.chars().any(|ch| ch.is_control() || matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069));
    let probe = match request.phase.as_str() {
        "probe" => true,
        "commit" => false,
        _ => return Err(invalid),
    };
    let program = match request.transport.as_str() {
        "stdio" if request.program_sha256.as_deref().is_some_and(digest) => true,
        "streamable_http" if request.program_sha256.is_none() && request.arguments.is_empty() => false,
        _ => return Err(invalid),
    };
    if !visible(&request.plugin, 96) || !digest(&request.package_digest) || !visible(&request.target, 2048)
        || request.arguments.len() > 16 || request.arguments.iter().map(String::len).sum::<usize>() > 4096
        || request.arguments.iter().any(|arg| !arg.is_empty() && !visible(arg, 2048))
        || !(1..=16).contains(&request.tools.len()) || request.tools.iter().any(|tool|
            !visible(&tool.name, 96) || (probe && tool.sha256.is_some()) || (!probe && !tool.sha256.as_deref().is_some_and(digest))
            || !matches!(tool.approval.as_str(), "human" | "conversation") || (program && tool.approval != "human")) {
        return Err(invalid);
    }
    let (action, title) = if probe {
        ("仅启动或连接服务并读取工具清单，不发送对话内容，也不运行工具。", "批准 MCP 工具发现")
    } else {
        ("登记下列服务和精确的工具版本。仍须在对话中选用该插件；工具按标明的方式审批。", "批准 MCP 服务登记")
    };
    let route = if program { "本机程序以当前 Windows 用户权限运行。" } else { "会向下列地址发送 MCP 请求。" };
    let mut message = format!("{action}\n{route}\n\n插件：{}\n包摘要：{}\n目标：{}", request.plugin,
        request.package_digest, request.target);
    if let Some(hash) = request.program_sha256 {
        let args = serde_json::to_string(&request.arguments).map_err(|_| invalid)?;
        message.push_str(&format!("\n程序摘要：{hash}\n参数：{args}"));
    }
    message.push_str("\n\n工具：");
    for tool in request.tools {
        let approval = if tool.approval == "human" { "每次由本人批准" } else { "按对话权限模式" };
        message.push_str(&format!("\n{} · {approval}", tool.name));
        if let Some(hash) = tool.sha256 {
            message.push_str(&format!("\n{hash}"));
        }
    }
    Ok((message, title))
}

fn object_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginUpgradeConfirmation {
    plugin_id: String,
    display_name: String,
    previous_version: String,
    previous_digest: String,
    next_version: String,
    next_digest: String,
    expected_revision: u64,
    added_features: Vec<String>,
    retained_features: Vec<String>,
    removed_features: Vec<String>,
}

fn plugin_upgrade_confirmation(value: Value) -> Result<String, &'static str> {
    let invalid = "conversation.framework.plugin_upgrade_confirmation_failed";
    if serde_json::to_vec(&value).map_err(|_| invalid)?.len() > 65_536 {
        return Err(invalid);
    }
    let request: PluginUpgradeConfirmation = serde_json::from_value(value).map_err(|_| invalid)?;
    let id = |value: &str| value.len() <= 128 && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value.bytes().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || b"_.-".contains(&ch));
    let version = |value: &str| value.len() <= 64 && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|ch| ch.is_ascii_alphanumeric() || b"_.+-".contains(&ch));
    let digest = |value: &str| value.len() == 64 && value.bytes().all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch));
    let visible = |value: &str| !value.trim().is_empty() && value.len() <= 512
        && !value.chars().any(|ch| ch.is_control() || matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069));
    let features = |values: &[String]| values.len() <= 1024 && values.iter().all(|value| visible(value));
    if !id(&request.plugin_id) || !visible(&request.display_name) || !version(&request.previous_version)
        || !version(&request.next_version) || !digest(&request.previous_digest) || !digest(&request.next_digest)
        || request.previous_digest == request.next_digest || request.expected_revision > 9_007_199_254_740_991
        || !features(&request.added_features) || !features(&request.retained_features) || !features(&request.removed_features)
    {
        return Err(invalid);
    }
    let describe = |values: &[String]| if values.is_empty() { "无".to_owned() } else { values.join("\n") };
    Ok(format!(
        "确认延续该本机插件安装的业务资料？请确认新版来源。相同插件标识并不证明来源相同。\n\n插件：{} ({})\n安装修订：{}\n旧版：{}\n{}\n新版：{}\n{}\n\n新增请求：\n{}\n\n保留请求：\n{}\n\n移除请求：\n{}",
        request.display_name, request.plugin_id, request.expected_revision,
        request.previous_version, request.previous_digest, request.next_version, request.next_digest,
        describe(&request.added_features), describe(&request.retained_features), describe(&request.removed_features)
    ))
}

fn browser_cleanup(value: Value) -> Result<BrowserCleanup, &'static str> {
    let target: BrowserCleanup = serde_json::from_value(value)
        .map_err(|_| "conversation.framework.browser_scope_invalid")?;
    if !object_id(&target.project_id) || !object_id(&target.conversation_id) {
        return Err("conversation.framework.browser_scope_invalid");
    }
    Ok(target)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginComponentProjectionCheck {
    projection_id: String,
    mapping: crate::inspiration_owner::InstalledMapping,
    issue_proof: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginComponentProjectionClose { projection_id: String }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginMcpDependencyCheck {
    package_id: String,
    version: String,
    resource_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginSequenceDependencyCheck {
    kind: PluginSequenceDependencyKind,
    ref_id: String,
    version: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum PluginSequenceDependencyKind { ToolGroup, Skill }

fn observe_sequence_resource(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope,
    witness: &yichen_managed_sidecar::ManagedSidecarRuntimeWitness,
    exact: &PluginSequenceDependencyCheck,
) -> Result<Value, &'static str> {
    const UNAVAILABLE: &str = "conversation.framework.plugin_sequence_resource_unavailable";
    use yichen_managed_sidecar::ManagedSidecarSequenceOperation::McpOffer;

    if !witness.is_current() {
        return Err(UNAVAILABLE);
    }
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let port = beichen.workbench_sequence_port(&scope.native.owner_person_id).ok_or(UNAVAILABLE)?;
    let result = port.request(McpOffer, json!({"plugin_resource_dependency": {
        "owner_person_id": scope.native.owner_person_id, "subject_id": scope.native.native_principal_id,
        "workspace_id": scope.native.personal_workspace_id, "identity_epoch": scope.epoch,
        "workbench_worker_generation": witness.worker_generation(),
        "kind": exact.kind, "ref_id": exact.ref_id, "version": exact.version,
    }}), Duration::from_millis(650)).map_err(|_| UNAVAILABLE)?;
    if !witness.is_current() || !port.is_current() {
        return Err(UNAVAILABLE);
    }
    Ok(result)
}

fn offer_browser_page(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope,
    witness: &yichen_managed_sidecar::ManagedSidecarRuntimeWitness, payload: Value,
) -> Result<Value, &'static str> {
    use crate::browser_service::{
        BrowserServiceAuthenticatedCaller, BrowserServiceHost, ConversationBrowserScope,
    };

    let request: BrowserPageOfferRequest = serde_json::from_value(payload).map_err(|_| BROWSER_OFFER_UNAVAILABLE)?;
    let window = request.validate(crate::ipc::unix_time_ms().map_err(|_| BROWSER_OFFER_UNAVAILABLE)?)?;
    let deadline = Instant::now() + window;
    let identity = app.state::<DesktopIdentityState>();
    let current = || {
        if !witness.is_current() || Instant::now() >= deadline
            || crate::ipc::unix_time_ms().map_err(|_| BROWSER_OFFER_UNAVAILABLE)? >= request.deadline_unix_ms
            || identity.check_interconnect_scope(scope).is_err()
        {
            return Err(BROWSER_OFFER_UNAVAILABLE);
        }
        Ok(())
    };
    current()?;
    let conversation = ConversationBrowserScope::from_authenticated(
        scope, &request.scope.project_id, &request.scope.conversation_id, request.scope.owner_epoch,
    ).map_err(|_| BROWSER_OFFER_UNAVAILABLE)?;
    let correlation = BrowserServiceOperationCorrelationRef::new(format!("offer-{}", request.operation_id))
        .map_err(|_| BROWSER_OFFER_UNAVAILABLE)?;
    let callback_witness = witness.clone();
    let caller = BrowserServiceAuthenticatedCaller::from_conversation_adapter(conversation, correlation)
        .map_err(|_| BROWSER_OFFER_UNAVAILABLE)?
        .with_callback_lifetime(request.deadline_unix_ms,
            move || callback_witness.is_current() && Instant::now() < deadline);
    let before_publish = || {
        for (ref_id, pin) in [
            ("workbench.tools.engineering", None),
            ("workbench.tools.browser", Some(crate::llm_workbench::BROWSER_SERVICE_PACKAGE_DIGEST)),
        ] {
            current()?;
            let result = observe_sequence_resource(app, scope, witness, &PluginSequenceDependencyCheck {
                kind: PluginSequenceDependencyKind::ToolGroup, ref_id: ref_id.to_owned(), version: None,
            }).map_err(|_| BROWSER_OFFER_UNAVAILABLE)?;
            if result["state"] != "current" || result["availability_revision"].as_u64() != Some(request.sequence_revision)
                || !match pin {
                    Some(pin) => result["content_pin"].as_str() == Some(pin),
                    None => result.get("content_pin").is_some_and(Value::is_null),
                }
            {
                return Err(BROWSER_OFFER_UNAVAILABLE);
            }
        }
        current()
    };
    let host = app.state::<BrowserServiceHost>();
    let offer = tauri::async_runtime::block_on(async {
        tokio::time::timeout(window, host.offer_conversation_tool_page(app, caller, &request.lease,
            &request.page, request.document_generation.get(), before_publish))
            .await.map_err(|_| BROWSER_OFFER_UNAVAILABLE)?
    }).map_err(|_| BROWSER_OFFER_UNAVAILABLE)?;
    if !witness.is_current() {
        return Err("browser_service.conversation_offer_unconfirmed");
    }
    Ok(json!({"offer_ref": offer.id, "origin": offer.origin}))
}

fn voice_default_pair(role: yichen_contracts::BeichenModelRoleStatus) -> Option<(String, String)> {
    role.channel_id.zip(role.model_id)
}

fn native_dialog_busy_code(action: &str) -> Option<&'static str> {
    Some(match action {
        "directory.access.select" | "directory.select" => "conversation.framework.directory_selection_busy",
        "plugin.select-directory" => "conversation.framework.plugin_import_busy",
        "plugin.mcp.select-program" | "plugin.mcp.confirm" => "conversation.framework.plugin_mcp_review_busy",
        "plugin.upgrade.confirm" => "conversation.framework.plugin_upgrade_busy",
        _ => return None,
    })
}

fn native_callback_route(action: &str, payload: &Value) -> &'static str {
    match action {
        "project.archive.open" | "project.archive.save" | "project.archive.parent"
        | "project.archive.bind" | "project.archive.confirm" | "project.archive.skill_open" => PROJECT_ARCHIVE_DIALOG_ROUTE,
        DESIGN_VIDEO_PICKER if payload.as_object().is_some_and(|object| object.is_empty()) => ATTACHMENT_PICKER_ROUTE,
        "attachment.select" if conversation_attachment_ingress::uses_workbench_picker(payload) => ATTACHMENT_PICKER_ROUTE,
        action if native_dialog_busy_code(action).is_some() => NATIVE_DIALOG_ROUTE,
        _ => NATIVE_ROUTE,
    }
}

fn bound_skill_packet(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    let exact = |extra: &[&str]| {
        object.len() == 3 + extra.len() && ["action", "plugin_id", "project_id"].into_iter()
            .chain(extra.iter().copied()).all(|key| object.contains_key(key))
    };
    match value["action"].as_str() {
        Some("bound_stage" | "bound_register" | "bound_receipt") => exact(&["origin_ref", "sources"]),
        Some("bound_status") => exact(&["skills"]),
        Some("bound_withdraw" | "bound_withdraw_receipt") => exact(&["mutation_ref", "skills"]),
        _ => false,
    }
}

fn claim_native_dialog<'a>(gate: &'a Mutex<()>, busy: &'static str) -> Result<MutexGuard<'a, ()>, &'static str> {
    match gate.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::Poisoned(error)) => Ok(error.into_inner()),
        Err(TryLockError::WouldBlock) => Err(busy),
    }
}

fn pick_native_directory(
    app: &AppHandle, witness: &yichen_managed_sidecar::ManagedSidecarRuntimeWitness,
    title: &str, directory: Option<&Path>, invalid: &'static str,
) -> Result<Option<PathBuf>, &'static str> {
    #[cfg(windows)]
    {
        let _ = app;
        directory_picker::pick(title, directory, witness).map_err(|_| invalid)
    }
    #[cfg(not(windows))]
    {
        let _ = witness;
        let mut picker = app.dialog().file().set_title(title);
        if let Some(directory) = directory {
            picker = picker.set_directory(directory);
        }
        picker.blocking_pick_folder().map(|file| file.into_path()).transpose().map_err(|_| invalid)
    }
}

#[cfg(windows)]
mod directory_picker {
    use base64ct::{Base64, Encoding};
    use std::io::{self, Read, Write};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;
    use yichen_webview_native::KillOnCloseJob;

    // The sidecar's 90-second waiter cannot signal abandonment to this route.
    // Leave time for native teardown and the cancellation reply before it expires.
    const PICKER_WINDOW: Duration = Duration::from_secs(89);
    const MAX_OUTPUT: u64 = 256 * 1024;
    const SCRIPT: &str = r#"
if ([Console]::ReadLine() -ne 'show') { exit 1 }
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
$picker = [System.Windows.Forms.FolderBrowserDialog]::new()
try {
    $picker.Description = $env:YICHEN_PICKER_TITLE
    if ($env:YICHEN_PICKER_DIRECTORY) { $picker.SelectedPath = $env:YICHEN_PICKER_DIRECTORY }
    if ($picker.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        [Console]::WriteLine((ConvertTo-Json -InputObject $picker.SelectedPath -Compress))
    } else {
        [Console]::WriteLine('null')
    }
} finally {
    $picker.Dispose()
}
"#;

    pub(super) fn pick(
        title: &str, directory: Option<&Path>, witness: &ManagedSidecarRuntimeWitness,
    ) -> io::Result<Option<PathBuf>> {
        let deadline = Instant::now() + PICKER_WINDOW;
        let mut command = picker_command(SCRIPT)?;
        command.env("YICHEN_PICKER_TITLE", title).env_remove("YICHEN_PICKER_DIRECTORY");
        if let Some(directory) = directory {
            command.env("YICHEN_PICKER_DIRECTORY", directory);
        }
        let (mut child, job) = start_picker(command)?;
        wait_for_picker(&mut child, job, deadline, Some(witness))
    }

    fn picker_command(script: &str) -> io::Result<Command> {
        let system_root = std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Windows root unavailable"))?;
        let mut command = Command::new(PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe"));
        let source: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-STA", "-EncodedCommand", &Base64::encode_string(&source)]);
        Ok(command)
    }

    fn start_picker(mut command: Command) -> io::Result<(Child, KillOnCloseJob)> {
        let mut child = command
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW: hide the shell, not its folder dialog.
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        match KillOnCloseJob::assign(&child) {
            Ok(job) => Ok((child, job)),
            Err(error) => {
                let _ = child.kill();
                child.wait()?;
                Err(io::Error::other(error))
            }
        }
    }

    enum PickerEvent { Exited, Invalidated }

    fn wait_for_picker(
        child: &mut Child, job: KillOnCloseJob, deadline: Instant,
        witness: Option<&ManagedSidecarRuntimeWitness>,
    ) -> io::Result<Option<PathBuf>> {
        let (send, receive) = mpsc::sync_channel(1);
        let _subscription = witness.map(|witness| {
            let send = send.clone();
            witness.subscribe_invalidation(move || { let _ = send.try_send(PickerEvent::Invalidated); })
        });
        let current = || Instant::now() < deadline && witness.is_none_or(|witness| witness.is_current());
        let streams = (|| {
            let mut stdin = child.stdin.take().ok_or_else(|| io::Error::other("picker input unavailable"))?;
            let stdout = child.stdout.take().ok_or_else(|| io::Error::other("picker output unavailable"))?;
            if !current() { return Ok(None); }
            // The dialog cannot open until its original process is in our job.
            stdin.write_all(b"show\n")?;
            Ok(Some(stdout))
        })();
        let stdout = match streams {
            Ok(Some(stdout)) => stdout,
            other => {
                drop(job);
                child.wait()?;
                return other.map(|_| None);
            }
        };
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let mut bytes = Vec::new();
                let read = stdout.take(MAX_OUTPUT + 1).read_to_end(&mut bytes);
                let status = child.wait();
                let _ = send.try_send(PickerEvent::Exited);
                (status, read, bytes)
            });
            let completed = matches!(
                receive.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                Ok(PickerEvent::Exited)
            ) && current();
            // Close the exact picker process on abandonment, then join its reaper
            // before returning to the caller that owns the native-dialog slot.
            drop(job);
            let (status, read, bytes) = worker.join().map_err(|_| io::Error::other("picker wait failed"))?;
            let status = status?;
            if !completed { return Ok(None); }
            if !status.success() || read? as u64 > MAX_OUTPUT {
                return Err(io::Error::other("invalid picker output"));
            }
            serde_json::from_slice(&bytes).map_err(io::Error::other)
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use super::super::{claim_native_dialog, native_dialog_busy_code};
        use std::sync::Mutex;

        #[test]
        fn native_directory_picker_timeout_reaps_process_before_slot_can_be_reused() {
            let gate = Mutex::new(());
            let busy = native_dialog_busy_code("directory.select").unwrap();
            let original = claim_native_dialog(&gate, busy).unwrap();
            let command = picker_command(
                r#"
if ([Console]::ReadLine() -ne 'show') { exit 1 }
[System.Threading.Thread]::Sleep(60000)
[Console]::WriteLine('"late selection"')
"#,
            ).unwrap();
            let (mut child, job) = start_picker(command).unwrap();
            assert!(child.try_wait().unwrap().is_none());
            let started = Instant::now();
            let deadline = started + Duration::from_millis(100);
            assert_eq!(wait_for_picker(&mut child, job, deadline, None).unwrap(), None);
            assert!(child.try_wait().unwrap().is_some());
            assert!(Instant::now() >= deadline);
            assert!(started.elapsed() < Duration::from_secs(60), "picker completed its normal workflow");
            assert_eq!(claim_native_dialog(&gate, busy).unwrap_err(), busy);
            drop(original);
            assert!(claim_native_dialog(&gate, busy).is_ok());
        }

        #[test]
        fn native_directory_picker_returns_explicit_cancel_and_preserves_selected_path() {
            let directory = PathBuf::from(r"C:\实测 & 目录's");
            for (choice, expected) in [("Cancel", None), ("OK", Some(directory.clone()))] {
                // Exercise the helper wire and WinForms loading without opening a window.
                let script = SCRIPT.replace("$picker.ShowDialog()", &format!("[System.Windows.Forms.DialogResult]::{choice}"));
                let mut command = picker_command(&script).unwrap();
                command.env("YICHEN_PICKER_TITLE", "picker test").env("YICHEN_PICKER_DIRECTORY", &directory);
                let (mut child, job) = start_picker(command).unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                assert_eq!(wait_for_picker(&mut child, job, deadline, None).unwrap(), expected);
            }
        }
    }
}

pub(crate) fn dispatch_native_callback(
    app: &AppHandle, person_id: &str, witness: &yichen_managed_sidecar::ManagedSidecarRuntimeWitness,
    request: &SidecarHostRequest,
) -> Result<Value, String> {
    if request.operation != NATIVE_CALLBACK {
        return Err("conversation.framework.native_operation_denied".into());
    }
    let value: NativeCallback = serde_json::from_value(request.payload.clone())
        .map_err(|_| "conversation.framework.native_request_invalid")?;
    let route = native_callback_route(&value.action, &value.payload);
    if request.parent_request_id != route {
        return Err("conversation.framework.native_operation_denied".into());
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    if person_id != scope.native.owner_person_id || value.owner_person_id != person_id
        || value.subject_id != scope.native.native_principal_id
        || value.workspace_id != scope.native.personal_workspace_id || value.identity_epoch != scope.epoch
    {
        return Err("conversation.framework.native_identity_changed".into());
    }
    // Hold the gate until the original window closes, including timed-out
    // directory pickers that must terminate before the slot is reused.
    let dialog = match route {
        NATIVE_DIALOG_ROUTE => native_dialog_busy_code(&value.action).map(|busy| (&NATIVE_DIALOG, busy)),
        PROJECT_ARCHIVE_DIALOG_ROUTE => Some((&PROJECT_ARCHIVE_DIALOG, PROJECT_ARCHIVE_DIALOG_BUSY)),
        ATTACHMENT_PICKER_ROUTE => Some((&ATTACHMENT_PICKER_DIALOG, if value.action == DESIGN_VIDEO_PICKER {
            DESIGN_VIDEO_PICKER_BUSY
        } else {
            conversation_attachment_ingress::SELECTION_BUSY
        })),
        _ => None,
    };
    let _dialog_guard = if let Some((gate, busy)) = dialog {
        if !witness.is_current() {
            return Err("conversation.framework.native_identity_changed".into());
        }
        Some(claim_native_dialog(gate, busy)?)
    } else { None };
    let result = match value.action.as_str() {
        "project.archive.skill" if witness.is_current() && value.payload.as_object().is_some_and(|p|
            p.len()==2 && p.contains_key("plugin_id") && p.contains_key("registration")) => {
            let mut packet = value.payload;
            packet["action"] = json!("archive_material");
            app.state::<crate::beichen::DesktopBeichenState>().project_navigation_request(&identity, &scope, packet)?
        }
        "project.archive.bound_skills" if witness.is_current() && bound_skill_packet(&value.payload) => {
            app.state::<crate::beichen::DesktopBeichenState>().project_navigation_request(&identity, &scope, value.payload)?
        }
        "project.archive.current" if value.payload == json!({}) && witness.is_current() => json!({"current":true}),
        "project.pages.current" if value.payload == json!({}) && witness.is_current() => json!({"current":true}),
        "project.archive.open" | "project.archive.save" | "project.archive.parent" | "project.archive.skill_open"
            if value.payload == json!({}) => {
            let file = app.dialog().file();
            let selected = match value.action.as_str() {
                "project.archive.open" => file.set_title("导入易辰项目插件").add_filter("项目 ZIP", &["zip"]).blocking_pick_file(),
                "project.archive.skill_open" => file.set_title("选择完整 Agent Skill 包").add_filter("Skill ZIP", &["zip"]).blocking_pick_file(),
                "project.archive.save" => file.set_title("仅新建易辰项目插件 ZIP").set_file_name("yichen-project.zip")
                    .add_filter("项目 ZIP", &["zip"]).blocking_save_file(),
                _ => file.set_title("选择新项目文件夹的父目录").blocking_pick_folder(),
            };
            json!({"path":selected.map(|f| f.into_path()).transpose().map_err(|_| "conversation.framework.project_plugin_archive_invalid")?})
        }
        "project.archive.bind" if value.payload.as_object().is_some_and(|p| p.len()==1)
            && value.payload["slot"].as_u64().is_some_and(|n| (1..=64).contains(&n)) => {
            let file = app.dialog().file().set_title(format!("将项目目录 {} 绑定到本机已有文件夹", value.payload["slot"])).blocking_pick_folder();
            json!({"path":file.map(|f| f.into_path()).transpose().map_err(|_| "conversation.framework.project_plugin_archive_invalid")?})
        }
        "project.archive.confirm" if value.payload.as_object().is_some_and(|p| p.len()==1)
            && value.payload["message"].as_str().is_some_and(|s| s.len()<=4096) => {
            json!({"approved":app.dialog().message(value.payload["message"].as_str().unwrap_or_default()).title("确认易辰项目插件")
                .kind(MessageDialogKind::Warning).buttons(MessageDialogButtons::YesNo).blocking_show()})
        }
        "permission.roster" if value.payload == json!({}) => permission_roster::read(app, &scope)?,
        "directory.access.select" => {
            let selection: AdditionalDirectorySelection = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.directory_selection_invalid")?;
            let directory = PathBuf::from(selection.directory);
            if !directory.is_absolute() {
                return Err("conversation.framework.directory_selection_invalid".into());
            }
            let title = match selection.access {
                AdditionalDirectoryAccess::Read => "选择会话只读目录",
                AdditionalDirectoryAccess::Write => "选择会话读写目录",
            };
            let path = pick_native_directory(app, witness, title, Some(&directory),
                "conversation.framework.directory_selection_invalid")?;
            json!({"path": path})
        }
        "directory.select" if value.payload == json!({}) => {
            let path = pick_native_directory(app, witness, "选择项目工作目录", None,
                "conversation.framework.directory_selection_invalid")?;
            json!({"path": path})
        }
        "plugin.select-directory" if value.payload == json!({}) => {
            let path = pick_native_directory(app, witness, "选择工作台插件目录", None,
                "conversation.framework.plugin_directory_selection_invalid")?;
            json!({"path": path})
        }
        "plugin.mcp.select-program" if value.payload == json!({}) => {
            let selection = app.dialog().file().set_title("选择已安装的 MCP 程序")
                .add_filter("Windows 程序", &["exe"]).blocking_pick_file();
            let path = selection.map(|value| value.into_path()).transpose()
                .map_err(|_| "conversation.framework.plugin_mcp_program_invalid")?;
            json!({"path": path})
        }
        "plugin.mcp.confirm" => {
            let (message, title) = mcp_confirmation(value.payload)?;
            let approved = app.dialog().message(message).title(title).kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::YesNo).blocking_show();
            json!({"approved": approved})
        }
        "plugin.upgrade.confirm" => {
            let message = plugin_upgrade_confirmation(value.payload)?;
            let approved = app.dialog().message(message).title("确认工作台插件升级")
                .kind(MessageDialogKind::Warning).buttons(MessageDialogButtons::YesNo).blocking_show();
            if !witness.is_current() {
                return Err("conversation.framework.plugin_upgrade_confirmation_failed".into());
            }
            json!({"approved": approved})
        }
        "plugin.channel-catalog" if value.payload == json!({}) => {
            let trace = crate::ipc::fresh_trace()?;
            app.state::<crate::beichen::DesktopBeichenState>()
                .plugin_channel_catalog_observation(person_id, &trace)
                .map_err(|_| "conversation.framework.plugin_dependency_channel_owner_unavailable")?
        }
        "voice.shared-defaults.read" if value.payload == json!({}) && witness.is_current() => {
            let trace = crate::ipc::fresh_trace()?;
            let status = app.state::<crate::beichen::DesktopBeichenState>()
                .llm_role_status_observation(person_id, &trace)?;
            if !witness.is_current() {
                return Err("conversation.framework.native_identity_changed".into());
            }
            json!({"speech_to_text": voice_default_pair(status.roles.stt),
                   "text_to_speech": voice_default_pair(status.roles.tts)})
        }
        "plugin.sequence-mcp.current" => {
            let exact: PluginMcpDependencyCheck = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.plugin_dependency_mcp_owner_unavailable")?;
            if !witness.is_current()
                || !exact.package_id.starts_with("user.tools.") || exact.package_id.len() > 128
                || !exact.package_id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_'))
                || exact.version.is_empty() || exact.version.len() > 128
                || exact.resource_sha256.len() != 64 || !exact.resource_sha256.bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err("conversation.framework.plugin_dependency_mcp_owner_unavailable".into());
            }
            use yichen_managed_sidecar::ManagedSidecarSequenceOperation::McpOffer;
            let beichen = app.state::<crate::beichen::DesktopBeichenState>();
            let port = beichen.workbench_sequence_port(person_id)
                .ok_or("conversation.framework.plugin_dependency_mcp_owner_unavailable")?;
            let result = port.request(McpOffer, json!({"plugin_dependency": {
                "owner_person_id": person_id, "subject_id": scope.native.native_principal_id,
                "workspace_id": scope.native.personal_workspace_id, "identity_epoch": scope.epoch,
                "workbench_worker_generation": witness.worker_generation(),
                "package_id": exact.package_id, "version": exact.version, "resource_sha256": exact.resource_sha256,
            }}), std::time::Duration::from_millis(650))
                .map_err(|_| "conversation.framework.plugin_dependency_mcp_owner_unavailable")?;
            if !witness.is_current() || !port.is_current() {
                return Err("conversation.framework.plugin_dependency_mcp_owner_unavailable".into());
            }
            if result["state"] == "current" {
                let revision = result["availability_revision"].as_u64()
                    .ok_or("conversation.framework.plugin_dependency_mcp_owner_unavailable")?;
                json!({"current": true, "availability_revision": revision})
            } else {
                json!({"current": false})
            }
        }
        "plugin.sequence-resource.current" => {
            const UNAVAILABLE: &str = "conversation.framework.plugin_sequence_resource_unavailable";
            let exact: PluginSequenceDependencyCheck = serde_json::from_value(value.payload).map_err(|_| UNAVAILABLE)?;
            if !witness.is_current() || exact.ref_id.is_empty() || exact.ref_id.len() > 128
                || !exact.ref_id.as_bytes()[0].is_ascii_lowercase()
                || !exact.ref_id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-'))
                || exact.version.as_ref().is_some_and(|version| version.is_empty() || version.len() > 64
                    || !version.as_bytes()[0].is_ascii_alphanumeric()
                    || !version.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-')))
            {
                return Err(UNAVAILABLE.into());
            }
            observe_sequence_resource(app, &scope, witness, &exact)?
        }
        "plugin.builtin-inspiration" if value.payload == json!({}) => {
            json!({"manifest": BUILTIN_INSPIRATION_PLUGIN})
        }
        "plugin.component-catalog" if value.payload == json!({}) => {
            app.state::<crate::component_host::DesktopComponentState>()
                .inspiration_component_observation(&scope)?
        }
        "plugin.component-open" => {
            let mapping: crate::inspiration_owner::InstalledMapping = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.plugin_component_adapter_unavailable")?;
            mapping.validate()?;
            if !witness.is_current() { return Err("conversation.framework.native_identity_changed".into()); }
            let components = app.state::<crate::component_host::DesktopComponentState>();
            let (binding, activation) = components.open_inspiration_projection(&scope, mapping.instance())?;
            identity.check_interconnect_scope(&scope)?;
            let projection = components.inspiration_owner().publish_projection(&scope, mapping, activation, binding.clone())?;
            json!({"projection_id": projection, "binding": binding})
        }
        "plugin.component-check" => {
            let check: PluginComponentProjectionCheck = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.plugin_component_adapter_unavailable")?;
            let components = app.state::<crate::component_host::DesktopComponentState>();
            let activation = components.inspiration_activation(person_id)?;
            let proof = components.inspiration_owner().check_mapping(&scope, &check.projection_id, activation, &check.mapping, check.issue_proof)?;
            json!({"current": true, "admission_proof": proof})
        }
        "plugin.component-close" => {
            let close: PluginComponentProjectionClose = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.plugin_component_adapter_unavailable")?;
            let components = app.state::<crate::component_host::DesktopComponentState>();
            if let Some(projection) = components.inspiration_owner().release_projection(&scope, &close.projection_id)? {
                let _ = components.close_inspiration_projection(&scope, &projection.binding);
            }
            json!({"closed": true})
        }
        "plugin.component-task-current" => {
            let components = app.state::<crate::component_host::DesktopComponentState>();
            let activation = components.inspiration_activation(person_id).ok().filter(|generation|
                witness.is_current() && components.inspiration_owner().projection_task_current(&scope, &value.payload, *generation));
            match activation {
                Some(generation) => json!({"current": true, "activation_generation": generation}),
                None => json!({"current": false}),
            }
        }
        "plugin.component-task-admitted-current" => {
            let original = &value.payload["link"];
            let activation = value.payload["activation_generation"].as_u64();
            let components = app.state::<crate::component_host::DesktopComponentState>();
            let current = witness.is_current() && original["owner_person_id"].as_str() == Some(person_id)
                && original["subject_id"].as_str() == Some(scope.native.native_principal_id.as_str())
                && original["workspace_id"].as_str() == Some(scope.native.personal_workspace_id.as_str())
                && original["identity_epoch"].as_str() == Some(scope.epoch.as_str())
                && original["component_id"].as_str() == Some(crate::inspiration_owner::COMPONENT_ID)
                && activation.is_some() && components.inspiration_activation(person_id).ok() == activation
                && original["instance_id"].as_str().is_some_and(|instance_id|
                    components.with_inspiration_instance_locked(&scope, instance_id, false, |_, _| Ok(())).is_ok())
                && identity.check_interconnect_scope(&scope).is_ok() && witness.is_current();
            json!({"current": current})
        }
        "plugin.component-observe" => {
            let observation: crate::inspiration_owner::TaskPluginObservation = serde_json::from_value(value.payload)
                .map_err(|_| "conversation.framework.plugin_component_adapter_unavailable")?;
            let components = app.state::<crate::component_host::DesktopComponentState>();
            if witness.is_current() && components.inspiration_activation(person_id).is_ok_and(|generation|
                components.inspiration_owner().admit_plugin_notice(&scope, &observation, generation))
                && identity.check_interconnect_scope(&scope).is_ok()
            {
                let _ = app.emit_to("main", "component:plugin-task-notice", json!({
                    "projection_id": observation.link["projection_id"], "effect_id": observation.effect_id,
                    "phase": observation.phase, "outcome": observation.outcome, "notices": observation.notices,
                }));
            }
            json!({})
        }
        "attachment.select" => conversation_attachment_ingress::select_from_workbench(app, &scope, value.payload)?,
        DESIGN_VIDEO_PICKER if value.payload == json!({}) => {
            crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
            let selected = app.dialog().file().set_title("选择设计视频（保存本地副本）")
                .add_filter("MP4", &["mp4"]).blocking_pick_file();
            let path = selected.map(|file| file.into_path()).transpose().map_err(|_| DESIGN_VIDEO_INVALID)?;
            json!({"path": path})
        }
        DESIGN_VIDEO_CURRENT if value.payload == json!({}) && witness.is_current() => {
            crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
            json!({"current": true})
        }
        "attachment.desktop" => crate::conversation_desktop_targets::workbench_action_callback(app, &scope, value.payload, || {
            identity.check_interconnect_scope(&scope)?;
            crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
            witness.is_current().then_some(()).ok_or("conversation.framework.native_identity_changed")
        })?,
        computer_use::CAPTURE_ACTION => computer_use::capture(app, &scope, witness, value.payload)?,
        "engineering.backup.save" => engineering_backup::save(app, &scope, value.payload)?,
        "engineering.original.reveal" => {
            let current = || {
                identity.check_interconnect_scope(&scope)?;
                witness.is_current().then_some(()).ok_or("conversation.framework.native_identity_changed")
            };
            current()?;
            engineering_original::reveal(value.payload, current)?
        }
        "engineering.original.open" => {
            let current = || {
                identity.check_interconnect_scope(&scope)?;
                crate::ensure_personal_beichen_available(&app.state::<crate::DesktopModeState>())?;
                witness.is_current().then_some(()).ok_or("conversation.framework.native_identity_changed")
            };
            current()?;
            engineering_original::open(app, &scope.epoch, value.payload, current)?
        }
        "browser.document.status" if value.payload == json!({}) =>
            json!({"available": crate::browser::local_document::can_accept_document(app)?}),
        "browser.document.offer" => {
            let offer = serde_json::from_value(value.payload)
                .map_err(|_| "browser.document_manifest_invalid")?;
            json!(crate::browser::local_document::offer_workbench(app, &scope, witness, offer)?)
        }
        "browser.page.offer" => offer_browser_page(app, &scope, witness, value.payload)?,
        "browser.public_media_policy" if witness.is_current() => {
            let policy = crate::browser_service::public_read::public_media_policy(app, &scope, value.payload)?;
            if !witness.is_current() { return Err("conversation.framework.native_identity_changed".into()); }
            policy
        }
        "browser.document.offer_receipt" => {
            let lookup = serde_json::from_value(value.payload)
                .map_err(|_| "browser.document_manifest_invalid")?;
            json!({"receipt": crate::browser::local_document::lookup_workbench(app, &scope, lookup)?})
        }
        "browser.document.revoke" => {
            let request: crate::browser::local_document::WorkbenchDocumentRevoke =
                serde_json::from_value(value.payload).map_err(|_| "browser.document_manifest_invalid")?;
            crate::browser::local_document::revoke_workbench(app, &scope, &request.scope, Some(&request.grant_ref))?;
            json!({"revoked": true})
        }
        "browser.close_owned" => {
            let target = browser_cleanup(value.payload)?;
            crate::browser::local_document::revoke_workbench(app, &scope,
                &crate::browser::local_document::WorkbenchDocumentScope {
                    project_id: target.project_id.clone(), conversation_id: target.conversation_id.clone(),
                    owner_epoch: target.owner_epoch,
                }, None)?;
            let closed = tauri::async_runtime::block_on(crate::browser_service::close_conversation_browser(
                app, &scope, &target.project_id, &target.conversation_id, target.owner_epoch))?;
            json!({"closed": closed})
        }
        _ => return Err("conversation.framework.native_operation_denied".into()),
    };
    identity.check_interconnect_scope(&scope)?;
    if dialog.is_some() && !witness.is_current() {
        return Err("conversation.framework.native_identity_changed".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_control_rejections_are_projected_as_exact_public_codes() {
        for code in [
            "conversation.framework.agent_safe_boundary_required",
            "conversation.framework.approval_expired",
            "conversation.framework.approval_invalidated",
            "conversation.framework.approval_stopped",
            "conversation.framework.cursor_invalid",
            "conversation.framework.effect_result_unknown",
            "conversation.framework.mutation_conflict",
            "conversation.framework.native_request_invalid",
            "conversation.framework.project_depth_exceeded",
            "conversation.framework.queue_conflict",
            "conversation.framework.request_invalid",
            "conversation.framework.revision_conflict",
            "conversation.framework.session_busy",
            "conversation.framework.session_closed",
            "llm.interactive.input_invalid",
            "llm.interactive.model_denied",
            "llm.interactive.model_unavailable",
            "llm.interactive.queue_conflict",
            "llm.interactive.queue_entry_interrupted",
            "llm.interactive.queue_entry_missing",
            "llm.interactive.queue_full",
            "llm.interactive.request_conflict",
            "llm.interactive.request_invalid",
            "llm.interactive.runtime_unavailable",
            "llm.interactive.scope_denied",
            "llm.interactive.turn_busy",
            "llm.interactive.turn_compacting",
            "llm.interactive.turn_stale",
        ] {
            assert_eq!(control_failure_code(code), Some(code));
            for suffix in [": private", "\nprivate", "_extra"] {
                assert_eq!(control_failure_code(&format!("{code}{suffix}")), None);
            }
        }
    }

    #[test]
    fn conversation_control_does_not_widen_contextual_or_uncertain_codes() {
        for code in [
            "llm.workbench.request_timed_out",
            "llm.workbench.request_failed",
            "llm.interactive.operation_failed",
            "llm.interactive.result_unknown",
            "conversation.framework.approval_result_unknown",
            "conversation.framework.deletion_result_unknown",
            "conversation.framework.mutation_result_unknown",
            "conversation.framework.history_result_unknown",
            "conversation.framework.private_failure",
            // The native invocation already has dedicated guards for these codes.
            "llm.interactive.outcome_unknown",
            "llm.interactive.attachment_unavailable",
            "llm.interactive.attachment_media_unsupported",
            "llm.interactive.attachment_model_unsupported",
            "llm.interactive.attachment_too_large",
        ] {
            assert_eq!(control_failure_code(code), None);
        }
    }

    #[test]
    fn native_dialog_routes_accept_only_their_exact_actions() {
        let empty = json!({});
        for action in ["open", "save", "parent", "bind", "confirm"] {
            assert_eq!(native_callback_route(&format!("project.archive.{action}"), &empty), PROJECT_ARCHIVE_DIALOG_ROUTE);
        }
        for action in ["directory.access.select", "directory.select", "plugin.select-directory", "plugin.mcp.select-program",
            "plugin.mcp.confirm", "plugin.upgrade.confirm"]
        {
            assert_eq!(native_callback_route(action, &empty), NATIVE_DIALOG_ROUTE);
        }
        for action in ["project.archive.current", "project.archive.skill", "project.archive.open.extra", "plugin.upgrade.confirm.extra",
            "directory.access.select.extra", "plugin.channel-catalog", "attachment.desktop", "attachment.select.extra"]
        {
            assert_eq!(native_callback_route(action, &empty), NATIVE_ROUTE);
        }
        let mut selection = json!({"project_id": "p", "conversation_id": "c", "limit": 4});
        assert_eq!(native_callback_route("attachment.select", &selection), ATTACHMENT_PICKER_ROUTE);
        // A shortcut, including a malformed one, cannot acquire a dialog route.
        selection["request_id"] = json!("r");
        selection["shortcut_ref"] = json!("s");
        assert_eq!(native_callback_route("attachment.select", &selection), NATIVE_ROUTE);
        selection["shortcut_ref"] = Value::Null;
        assert_eq!(native_callback_route("attachment.select", &selection), NATIVE_ROUTE);
    }

    #[test]
    fn design_video_picker_and_errors_are_private_and_exact() {
        let empty = json!({});
        assert_eq!(native_callback_route(DESIGN_VIDEO_PICKER, &empty), ATTACHMENT_PICKER_ROUTE);
        assert_eq!(native_callback_route(DESIGN_VIDEO_PICKER, &json!({"path":"local.mp4"})), NATIVE_ROUTE);
        assert_eq!(native_callback_route(DESIGN_VIDEO_CURRENT, &empty), NATIVE_ROUTE);
        assert_eq!(design_material_failure_code(is_design_material_operation(DESIGN_MATERIALS_SELECT), DESIGN_VIDEO_PICKER_BUSY), Some(DESIGN_VIDEO_PICKER_BUSY));
        assert_eq!(design_material_failure_code(is_design_material_operation(WORKBENCH_SELECT), DESIGN_VIDEO_PICKER_BUSY), None);
        assert_eq!(design_material_failure_code(is_design_material_operation(DESIGN_MATERIALS_READ), "conversation.framework.design_material_unavailable: private"), None);
    }

    #[test]
    fn each_native_dialog_gate_is_held_until_its_original_window_closes() {
        for busy in [PROJECT_ARCHIVE_DIALOG_BUSY, conversation_attachment_ingress::SELECTION_BUSY] {
            let gate = Mutex::new(());
            let original = claim_native_dialog(&gate, busy).unwrap();
            assert_eq!(claim_native_dialog(&gate, busy).unwrap_err(), busy);
            drop(original);
            assert!(claim_native_dialog(&gate, busy).is_ok());
        }
    }

    #[test]
    fn native_dialog_route_rejects_other_legacy_dialogs_until_the_picker_exits() {
        let original = claim_native_dialog(&NATIVE_DIALOG, native_dialog_busy_code("directory.access.select").unwrap()).unwrap();
        for (action, busy) in [
            ("directory.select", "conversation.framework.directory_selection_busy"),
            ("plugin.select-directory", "conversation.framework.plugin_import_busy"),
            ("plugin.mcp.select-program", "conversation.framework.plugin_mcp_review_busy"),
            ("plugin.mcp.confirm", "conversation.framework.plugin_mcp_review_busy"),
            ("plugin.upgrade.confirm", "conversation.framework.plugin_upgrade_busy"),
        ] {
            assert_eq!(native_dialog_busy_code(action), Some(busy));
            assert_eq!(claim_native_dialog(&NATIVE_DIALOG, busy).unwrap_err(), busy);
        }
        drop(original);
        assert!(claim_native_dialog(&NATIVE_DIALOG, native_dialog_busy_code("directory.select").unwrap()).is_ok());
    }

    #[test]
    fn browser_page_offer_wire_accepts_only_bounded_ready_page_refs() {
        let valid = json!({
            "scope": {"project_id":"a".repeat(32), "conversation_id":"b".repeat(32), "owner_epoch":0},
            "operation_id":"c".repeat(32), "sequence_revision":0, "deadline_unix_ms":10_100,
            "lease":{"lease_ref":"lease-1", "generation":1}, "page":{"page_ref":"page-1", "generation":2},
            "document_generation":3,
        });
        let request: BrowserPageOfferRequest = serde_json::from_value(valid.clone()).unwrap();
        assert_eq!(request.validate(10_000), Ok(Duration::from_millis(100)));
        assert!(request.validate(10_100).is_err());
        assert!(request.validate(4_099).is_err());
        for (key, replacement) in [
            ("document_generation", json!(0)),
            ("sequence_revision", json!(MAX_SAFE_INTEGER + 1)),
            ("lease", json!({"lease_ref":"../outside", "generation":1})),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = replacement;
            let invalid: BrowserPageOfferRequest = serde_json::from_value(invalid).unwrap();
            assert!(invalid.validate(10_000).is_err());
        }
        for extra in ["destination", "path", "owner_person_id", "approved"] {
            let mut forged = valid.clone();
            forged[extra] = json!("forged");
            assert!(serde_json::from_value::<BrowserPageOfferRequest>(forged).is_err());
        }
    }

    #[test]
    fn plugin_builtin_inspiration_is_embedded_at_the_current_host_version_and_has_no_capabilities() {
        let manifest: Value = serde_json::from_str(BUILTIN_INSPIRATION_PLUGIN).unwrap();
        assert_eq!(manifest["plugin_id"], "yichen.inspiration_workbench");
        assert_eq!(manifest["compatible_host_versions"], json!([env!("CARGO_PKG_VERSION")]));
        let component: Value = serde_json::from_str(include_str!(
            "../../../../components/system/yichen.inspiration_generator/component.json"
        )).unwrap();
        assert_eq!(manifest["dependencies"][0]["version"], component["component_version"]);
        assert_eq!(manifest["files"], json!([]));
        let pages = manifest["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["presentation"]["component_id"], crate::inspiration_owner::COMPONENT_ID);
        assert_eq!(pages[0]["presentation"]["surface_id"], crate::inspiration_owner::SURFACE_ID);
        for key in ["mcp_configs", "tool_packages", "requested_features", "lifecycle", "prompt_contributions"] {
            assert!(manifest.get(key).is_none());
        }
    }

    #[test]
    fn plugin_extension_failure_projection_is_exact_and_does_not_forward_private_text() {
        for reason in [
            "compatibility_unverified", "compatibility_incompatible", "data_schema_unsupported", "component_adapter_unavailable",
            "upgrade_cancelled", "upgrade_confirmation_failed", "upgrade_data_incompatible", "upgrade_not_committed",
            "dependency_missing", "dependency_not_enabled", "dependency_version_mismatch",
            "dependency_cycle", "dependency_check_limit", "dependency_unavailable",
            "dependency_component_owner_unavailable", "dependency_channel_owner_unavailable",
            "dependency_tool_group_owner_unavailable", "dependency_mcp_owner_unavailable",
            "dependency_skill_owner_unavailable",
        ] {
            let code = format!("conversation.framework.plugin_{reason}");
            assert_eq!(plugin_failure_code(&code), Some(code.as_str()));
            for suffix in [": private", "\nprivate", ".private", "_extra"] {
                assert_eq!(plugin_failure_code(&format!("{code}{suffix}")), None);
            }
        }
        assert_eq!(plugin_failure_code("conversation.framework.plugin_dependency_private"), None);
    }

    #[test]
    fn plugin_upgrade_confirmation_uses_exact_versions_digests_and_permission_diff() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let valid = json!({
            "plugin_id": "example.notes", "display_name": "Notes",
            "previous_version": "1", "previous_digest": old,
            "next_version": "2", "next_digest": new,
            "expected_revision": 19, "added_features": ["feature:notes.share"],
            "retained_features": ["feature:notes.read"], "removed_features": ["feature:notes.archive"],
        });
        let message = plugin_upgrade_confirmation(valid.clone()).unwrap();
        for item in [old.as_str(), new.as_str(), "feature:notes.share", "feature:notes.read", "feature:notes.archive", "19"] {
            assert!(message.contains(item));
        }
        for (key, replacement) in [
            ("previous_digest", json!(new)), ("display_name", json!("Notes\nFORGED")),
            ("added_features", json!(["feature:notes.share\nFORGED"])), ("next_version", json!("../../3")),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = replacement;
            assert!(plugin_upgrade_confirmation(invalid).is_err());
        }
        let mut forged_consent = valid;
        forged_consent["approved"] = json!(true);
        assert!(plugin_upgrade_confirmation(forged_consent).is_err());
    }

    #[test]
    fn schedule_failure_projection_only_accepts_exact_public_codes() {
        for code in [
            "conversation.framework.schedule_request_invalid",
            "conversation.framework.schedule_model_denied",
            "conversation.framework.schedule_not_found",
            "conversation.framework.schedule_operation_conflict",
            "conversation.framework.schedule_revision_conflict",
            "conversation.framework.schedule_clock_regressed",
            "conversation.framework.schedule_capacity",
            "conversation.framework.schedule_id_conflict",
            "conversation.framework.schedule_state_invalid",
            "conversation.framework.schedule_generation_conflict",
            "conversation.framework.storage_unavailable",
            "conversation.framework.storage_result_unknown",
        ] {
            assert_eq!(schedule_failure_code(code), Some(code));
            for private in [
                format!("{code}: private"),
                format!("{code}.private"),
                format!("{code}\nprivate"),
                format!(" {code}"),
            ] {
                assert_eq!(schedule_failure_code(&private), None);
            }
        }
        for code in [
            "",
            "schedule_not_found",
            "conversation.framework.schedule_",
            "conversation.framework.schedule_private_failure",
            "conversation.framework.schedule_not_found_extra",
            "conversation.framework.permission_settings_denied",
            "llm.control.apply.failure",
        ] {
            assert_eq!(schedule_failure_code(code), None);
        }
    }

    #[test]
    fn permission_failure_projection_only_accepts_fixed_codes() {
        let code = "conversation.framework.permission_revision_conflict";
        assert_eq!(permission_failure_code(code), Some(code));
        assert_eq!(permission_failure_code("conversation.framework.permission_settings_denied: private"), None);
        assert_eq!(permission_failure_code("llm.control.apply.failure"), None);
    }

    #[test]
    fn directory_receipt_matcher_requires_exact_status_operation() {
        let code = "conversation.framework.mutation_conflict";
        assert_eq!(directory_receipt_failure_code(true, code), Some(code));
        assert_eq!(directory_receipt_failure_code(false, code), None);
        assert_eq!(directory_receipt_failure_code(true, "conversation.framework.mutation_conflict: private"), None);
    }

    #[test]
    fn cleanup_accepts_the_initial_zero_owner_epoch_but_not_forged_shapes() {
        let value = json!({"project_id": "a".repeat(32), "conversation_id": "b".repeat(32), "owner_epoch": 0});
        assert_eq!(browser_cleanup(value.clone()).unwrap().owner_epoch, 0);
        for invalid in [json!(-1), json!("0"), json!(true), Value::Null] {
            let mut candidate = value.clone();
            candidate["owner_epoch"] = invalid;
            assert!(browser_cleanup(candidate).is_err());
        }
        let mut candidate = value.clone();
        candidate["project_id"] = json!("../other");
        assert!(browser_cleanup(candidate).is_err());
        let mut candidate = value;
        candidate["all_conversations"] = json!(true);
        assert!(browser_cleanup(candidate).is_err());
    }
}
