use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::llm_workbench::DesktopLlmWorkbenchState;

fn registered_chat_models(snapshot: &Value) -> Option<Value> {
    let catalog_revision = snapshot.get("catalog_revision")?.as_u64()?;
    let mut models = Vec::new();
    for row in snapshot.get("channels")?.as_array()? {
        let channel = row.get("channel")?;
        let channel_id = channel.get("channel_id")?.as_str()?;
        for model in channel.get("models")?.as_array()? {
            let model_id = model.get("model_id")?.as_str()?;
            if model.get("operations")?.as_array()?.iter().any(|op| op.as_str() == Some("chat")) {
                models.push([channel_id, model_id]);
            }
        }
    }
    Some(json!({"catalog_revision": catalog_revision, "registered_chat_models": models}))
}

async fn invoke(
    app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>, operation: &'static str,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    if webview.label() != "main" {
        return Err("llm.workbench.settings.local_owner_required");
    }
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != operation || !request.payload.is_object() {
        return Err("desktop.invalid_command_name");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let trace = request.trace.child(crate::ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        identity.check_interconnect_scope(&scope)?;
        let value = match operation {
            "llm.management.channel_cache.status" | "llm.management.channel_cache.refresh" => {
                if request.payload != json!({}) {
                    return Err("desktop.invalid_command_payload");
                }
                let workbench = app.state::<DesktopLlmWorkbenchState>();
                workbench.ensure_person_active(&scope.native.owner_person_id)?;
                if operation.ends_with(".status") {
                    workbench.channel_cache_status(&scope.native.owner_person_id, trace.clone())?
                } else {
                    workbench.channel_cache_refresh(&scope.native.owner_person_id, trace.clone())?
                }
            }
            "llm.management.child_model_notes.get" | "llm.management.child_model_notes.set" => {
                let mut payload = request.payload;
                let fields = payload.as_object_mut().ok_or("desktop.invalid_command_payload")?;
                if (operation.ends_with(".get") && !fields.is_empty()) ||
                    (operation.ends_with(".set") && (!fields.contains_key("expected_revision") || !fields.contains_key("notes")
                        || fields.keys().any(|key| !matches!(key.as_str(), "expected_revision" | "notes" | "enabled"))))
                {
                    return Err("desktop.invalid_command_payload");
                }
                let owner = &scope.native.owner_person_id;
                let catalog = app.state::<DesktopBeichenState>()
                    .channel_management_operation(owner, "beichen.channels.snapshot", json!({}), trace.clone())
                    .ok().as_ref().and_then(registered_chat_models).unwrap_or(Value::Null);
                fields.insert("catalog".to_owned(), catalog);
                identity.check_interconnect_scope(&scope)?;
                let workbench = app.state::<DesktopLlmWorkbenchState>();
                workbench.ensure_person_active(owner)?;
                workbench.child_model_notes(owner, operation, trace.clone(), payload)?
            }
            "beichen.channels.snapshot" | "beichen.channels.apply" | "beichen.channels.test"
            | "beichen.search.channels.snapshot" | "beichen.search.channels.apply" => {
                let mut payload = request.payload;
                if operation == "beichen.channels.apply" {
                    payload.as_object_mut().ok_or("desktop.invalid_command_payload")?
                        .entry("caller_idempotency_key").or_insert_with(|| json!(format!("desktop-provider-{}", request.command_id)));
                }
                let result = app.state::<DesktopBeichenState>().channel_management_operation(
                    &scope.native.owner_person_id, operation, payload, trace.clone(),
                )?;
                if operation == "beichen.channels.apply" && result.pointer("/catalog/disposition").and_then(Value::as_str) == Some("applied") {
                    if let Some(catalog) = result.pointer("/catalog/snapshot").and_then(registered_chat_models) {
                        identity.check_interconnect_scope(&scope)?;
                        let app = app.clone();
                        let scope = scope.clone();
                        let trace = trace.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            if app.state::<DesktopIdentityState>().check_interconnect_scope(&scope).is_ok() {
                                let _ = app.state::<DesktopLlmWorkbenchState>().child_model_notes(&scope.native.owner_person_id,
                                    "llm.management.child_model_notes.get", trace, json!({"catalog": catalog}));
                            }
                        });
                    }
                }
                result
            }
            _ => return Err("desktop.invalid_command_name"),
        };
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, value)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }).await.map_err(|_| "llm.workbench.settings.worker_unavailable")?
}

macro_rules! settings_command {
    ($name:ident, $operation:literal) => {
        #[tauri::command]
        pub(crate) async fn $name(app: AppHandle, webview: tauri::Webview, request: CommandEnvelope<Value>)
            -> Result<CommandResponseEnvelope<Value>, &'static str>
        {
            invoke(app, webview, request, $operation).await
        }
    };
}

settings_command!(llm_workbench_channel_cache_status, "llm.management.channel_cache.status");
settings_command!(llm_workbench_channel_cache_refresh, "llm.management.channel_cache.refresh");
settings_command!(llm_workbench_child_model_notes_get, "llm.management.child_model_notes.get");
settings_command!(llm_workbench_child_model_notes_set, "llm.management.child_model_notes.set");
settings_command!(beichen_channels_snapshot, "beichen.channels.snapshot");
settings_command!(beichen_channels_apply, "beichen.channels.apply");
settings_command!(beichen_channels_test, "beichen.channels.test");
settings_command!(beichen_search_channels_snapshot, "beichen.search.channels.snapshot");
settings_command!(beichen_search_channels_apply, "beichen.search.channels.apply");

#[cfg(test)]
mod child_model_notes_tests {
    use super::*;

    #[test]
    fn projects_only_registered_chat_ids_even_when_the_channel_is_disabled() {
        let row = json!({"catalog_revision": 7, "channels": [{"channel": {"channel_id": "ark", "enabled": false,
            "models": [{"model_id": "chat", "operations": ["chat"]}, {"model_id": "embed", "operations": ["embed"]}]},
            "credential": {"credential_ref": "not-forwarded"}}]});
        assert_eq!(registered_chat_models(&row), Some(json!({"catalog_revision": 7, "registered_chat_models": [["ark", "chat"]]})));
        assert_eq!(registered_chat_models(&json!({"catalog_revision": 7, "channels": [{}]})), None);
    }
}
