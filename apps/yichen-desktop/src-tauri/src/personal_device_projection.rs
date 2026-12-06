use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    IdempotencyResultOrigin, RemoteRequestEffect, WorkspaceRemoteCapabilityInvokeRequest,
    WorkspaceRemoteCapabilityInvokeResult, WorkspaceRemoteResourceRequest,
};
use yichen_identity::IdentityLocalProfile;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::local_server_capability::LocalOwnerAccess;
use crate::postgres::DesktopPostgresState;

const CONTENT: &str = "system.personal_projection";
const SOURCE: &str = "personal_projection.source";
const CAPABILITY: &str = "personal_projection.capability";
const RESOURCE: &str = "personal_projection.resource";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityArguments {
    expected_server_workspace_id: String,
    content_id: String,
    action: String,
    arguments: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceArguments {
    expected_server_workspace_id: String,
    content_id: String,
    operation: String,
    arguments: Value,
}

pub(crate) fn is_projection_action(content: &str, action: &str) -> bool {
    content == CONTENT && matches!(action, SOURCE | CAPABILITY | RESOURCE)
}

fn capability_effect(content: &str, action: &str) -> Result<RemoteRequestEffect, &'static str> {
    match (content, action) {
        (
            "server.conversation",
            "conversation.directory"
            | "conversation.thread_members"
            | "conversation.threads_list"
            | "conversation.session_list"
            | "conversation.messages_list"
            | "conversation.live_poll"
            | "conversation.framework_profile"
            | "conversation.guest_ai_directory",
        )
        | ("server.pixel_room", "pixel_room.world_read" | "pixel_room.world_presence_list") => {
            Ok(RemoteRequestEffect::ReadOnly)
        }
        ("server.conversation", "conversation.message_send" | "conversation.read_update" | "conversation.session_create" | "conversation.session_rename" | "conversation.session_close") => {
            Ok(RemoteRequestEffect::Mutation)
        }
        _ => Err("personal.projection_operation_forbidden"),
    }
}

fn capability_request(
    outer: &WorkspaceRemoteCapabilityInvokeRequest,
    source_server_workspace: Option<&str>,
) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
    let arguments: CapabilityArguments = serde_json::from_value(outer.arguments.clone())
        .map_err(|_| "personal.projection_arguments_invalid")?;
    if source_server_workspace
        .is_some_and(|source| source != arguments.expected_server_workspace_id)
    {
        return Err("personal.projection_source_mismatch");
    }
    if outer.effect != capability_effect(&arguments.content_id, &arguments.action)? {
        return Err("personal.projection_effect_invalid");
    }
    let request = WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: arguments.expected_server_workspace_id,
        content_id: arguments.content_id,
        action: arguments.action,
        effect: outer.effect,
        idempotency_key: outer.idempotency_key.clone(),
        arguments: arguments.arguments,
    };
    request
        .validate()
        .map_err(|_| "personal.projection_arguments_invalid")?;
    if request.action == "conversation.message_send" {
        crate::remote_capability_adapter::validate_personal_projection_send_arguments(&request)?;
    }
    Ok(request)
}

fn resource_request(
    outer: &WorkspaceRemoteCapabilityInvokeRequest,
    source_server_workspace: Option<&str>,
) -> Result<WorkspaceRemoteResourceRequest, &'static str> {
    let arguments: ResourceArguments = serde_json::from_value(outer.arguments.clone())
        .map_err(|_| "personal.projection_arguments_invalid")?;
    if source_server_workspace
        .is_some_and(|source| source != arguments.expected_server_workspace_id)
    {
        return Err("personal.projection_source_mismatch");
    }
    if outer.effect != RemoteRequestEffect::ReadOnly
        || outer.idempotency_key.is_some()
        || arguments.content_id != "server.pixel_room"
        || !matches!(
            arguments.operation.as_str(),
            "pixel_room.asset.describe"
                | "pixel_room.asset.read_range"
                | "pixel_room.appearance.describe"
                | "pixel_room.appearance.manifest.read"
                | "pixel_room.appearance.asset.read"
        )
    {
        return Err("personal.projection_operation_forbidden");
    }
    let request = WorkspaceRemoteResourceRequest {
        workspace_id: arguments.expected_server_workspace_id,
        content_id: arguments.content_id,
        operation: arguments.operation,
        effect: RemoteRequestEffect::ReadOnly,
        idempotency_key: None,
        arguments: arguments.arguments,
    };
    request
        .validate()
        .map_err(|_| "personal.projection_arguments_invalid")?;
    Ok(request)
}

pub(crate) fn required_projection_capability(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<&'static str, &'static str> {
    request
        .validate()
        .map_err(|_| "personal.projection_arguments_invalid")?;
    if !is_projection_action(&request.content_id, &request.action) {
        return Err("personal.projection_operation_forbidden");
    }
    match request.action.as_str() {
        SOURCE
            if request.effect == RemoteRequestEffect::ReadOnly
                && request.idempotency_key.is_none()
                && request
                    .arguments
                    .as_object()
                    .is_some_and(|args| args.is_empty()) =>
        {
            Ok("workspace.read")
        }
        CAPABILITY => {
            let inner = capability_request(request, None)?;
            Ok(if inner.effect == RemoteRequestEffect::Mutation {
                "workspace.write"
            } else {
                "workspace.read"
            })
        }
        RESOURCE => {
            resource_request(request, None)?;
            Ok("workspace.read")
        }
        _ => Err("personal.projection_arguments_invalid"),
    }
}

fn validate_source_binding(
    owner: &str,
    profile_owner: &str,
    personal_workspace: &str,
    requested_workspace: &str,
) -> Result<(), &'static str> {
    if owner != profile_owner || personal_workspace != requested_workspace {
        Err("personal.projection_source_mismatch")
    } else {
        Ok(())
    }
}

// This entry is reachable only after the personal-device session's signed source/peer fence.
// The allowlist reuses the source's existing owner actor, never receiver data or a new member.
pub(crate) fn invoke(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    profile: &IdentityLocalProfile,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<
    (
        WorkspaceRemoteCapabilityInvokeResult,
        Option<IdempotencyResultOrigin>,
    ),
    &'static str,
> {
    required_projection_capability(request)?;
    validate_source_binding(
        &scope.native.owner_person_id,
        profile.person_id().as_str(),
        profile.personal_workspace_id(),
        &request.workspace_id,
    )?;
    if scope.profile.personal_workspace_id() != profile.personal_workspace_id() {
        return Err("personal.projection_source_mismatch");
    }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let components = app.state::<DesktopComponentState>();
    let postgres = app.state::<DesktopPostgresState>();
    let (data, origin) = match request.action.as_str() {
        SOURCE => {
            let mut page = crate::local_server_capability::page_for_authenticated_owner(
                &identity,
                &components,
                &postgres,
                LocalOwnerAccess::ExistingProjection,
            )?;
            if let Some(page) = page.as_mut() {
                page.fixed_modules.retain(|module| {
                    matches!(
                        module.module_id.as_str(),
                        "server.conversation" | "server.pixel_room"
                    )
                });
                page.components.clear();
                page.channels.clear();
                page.missing_components.clear();
                page.validate()
                    .map_err(|_| "personal.projection_response_invalid")?;
            }
            (
                json!({"source_owner_id": scope.native.owner_person_id,
                "personal_workspace_id": profile.personal_workspace_id(),
                "server_workspace_id": page.as_ref().map(|page| &page.workspace_id), "page": page}),
                None,
            )
        }
        CAPABILITY => {
            let license = postgres.primary_server_public_license()?;
            let inner = capability_request(request, Some(&license.claims.workspace_id))?;
            let (result, origin) = crate::local_server_capability::invoke_for_authenticated_owner(
                app.clone(),
                &identity,
                &components,
                &postgres,
                &inner,
                LocalOwnerAccess::ExistingProjection,
            )?;
            (json!({"result": result}), origin)
        }
        RESOURCE => {
            let license = postgres.primary_server_public_license()?;
            let inner = resource_request(request, Some(&license.claims.workspace_id))?;
            let result = crate::local_server_capability::invoke_resource_for_authenticated_owner(
                app.clone(),
                &identity,
                &components,
                &postgres,
                &inner,
                LocalOwnerAccess::ExistingProjection,
            )?;
            (json!({"result": result}), None)
        }
        _ => return Err("personal.projection_operation_forbidden"),
    };
    identity.check_interconnect_scope(scope)?;
    let result = WorkspaceRemoteCapabilityInvokeResult {
        content_id: CONTENT.to_owned(),
        action: request.action.clone(),
        data,
    };
    result
        .validate()
        .map_err(|_| "personal.projection_response_invalid")?;
    Ok((result, origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capability(
        action: &str,
        effect: RemoteRequestEffect,
        arguments: Value,
    ) -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: CONTENT.to_owned(),
            action: CAPABILITY.to_owned(),
            effect,
            idempotency_key: (effect == RemoteRequestEffect::Mutation).then(|| "3".repeat(32)),
            arguments: json!({"expected_server_workspace_id":"2".repeat(32), "content_id":"server.conversation", "action":action, "arguments":arguments}),
        }
    }

    #[test]
    fn personal_projection_requires_source_owner_and_source_workspace() {
        let owner = "a".repeat(64);
        let source = "1".repeat(32);
        assert!(validate_source_binding(&owner, &owner, &source, &source).is_ok());
        assert!(validate_source_binding(&"b".repeat(64), &owner, &source, &source).is_err());
        assert!(validate_source_binding(&owner, &owner, &source, &"2".repeat(32)).is_err());
        let request = capability(
            "conversation.directory",
            RemoteRequestEffect::ReadOnly,
            json!({}),
        );
        assert_eq!(
            required_projection_capability(&request),
            Ok("workspace.read")
        );
        assert!(capability_request(&request, Some(&"4".repeat(32))).is_err());
    }

    #[test]
    fn personal_projection_allows_normal_send_but_not_actor_claims_or_management() {
        let send = capability(
            "conversation.message_send",
            RemoteRequestEffect::Mutation,
            json!({"mutation_id":"3".repeat(32),"target":{"kind":"public_room"},"body_text":"hello"}),
        );
        assert_eq!(required_projection_capability(&send), Ok("workspace.write"));
        let mut group = send.clone();
        group.arguments["arguments"]["target"] =
            json!({"kind":"group", "thread_id":"6".repeat(32)});
        assert_eq!(
            required_projection_capability(&group),
            Ok("workspace.write")
        );
        for field in [
            "author_member_id",
            "actor_id",
            "role_id",
            "session_id",
            "person_id",
        ] {
            let mut spoofed = send.clone();
            spoofed.arguments["arguments"][field] = json!("4".repeat(32));
            assert!(required_projection_capability(&spoofed).is_err(), "{field}");
        }
        for action in [
            "conversation.group_create",
            "conversation.group_dissolve",
            "conversation.group_manage_list",
            "conversation.group_manage_dissolve",
            "conversation.guest_ai_register",
            "conversation.guest_ai_pull",
            "conversation.guest_ai_ack",
            "conversation.guest_ai_publish",
            "conversation.guest_ai_status",
            "conversation.presence_update",
            "conversation.framework_cancel",
            "conversation.framework_respond",
        ] {
            assert!(
                required_projection_capability(&capability(
                    action,
                    RemoteRequestEffect::Mutation,
                    json!({})
                ))
                .is_err(),
                "{action}"
            );
        }
        let mut wrong_effect = send;
        wrong_effect.effect = RemoteRequestEffect::ReadOnly;
        assert!(required_projection_capability(&wrong_effect).is_err());
        let mut claim = capability(
            "conversation.directory",
            RemoteRequestEffect::ReadOnly,
            json!({}),
        );
        claim.arguments["owner_id"] = json!("a".repeat(64));
        assert!(required_projection_capability(&claim).is_err());
    }

    #[test]
    fn personal_projection_resource_never_publishes_or_uses_receiver_workspace() {
        let mut request = capability(
            "conversation.directory",
            RemoteRequestEffect::ReadOnly,
            json!({}),
        );
        request.action = RESOURCE.to_owned();
        request.arguments = json!({"expected_server_workspace_id":"2".repeat(32),"content_id":"server.pixel_room",
            "operation":"pixel_room.asset.read_range","arguments":{"asset_id":"5".repeat(64),"offset":0,"max_bytes":16384}});
        assert_eq!(
            required_projection_capability(&request),
            Ok("workspace.read")
        );
        assert!(resource_request(&request, Some(&"4".repeat(32))).is_err());
        request.arguments["operation"] = json!("pixel_room.appearance.publish.commit");
        assert!(required_projection_capability(&request).is_err());
    }
}
