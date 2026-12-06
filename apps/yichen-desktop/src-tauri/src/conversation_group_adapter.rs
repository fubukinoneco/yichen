use super::*;
use yichen_contracts::{
    ServerConversationGroupCreateRequest, ServerConversationGroupDissolveRequest,
    ServerConversationGroupsListRequest, ServerConversationGroupsPage,
    ServerConversationThreadMembersPage, ServerConversationThreadMembersRequest,
};
use yichen_server::ServerConversationGroupAuthority;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConversationExecutionOrigin {
    Remote,
    LocalHost,
}

pub(super) fn is_group_action(action: &str) -> bool {
    matches!(
        action,
        CONVERSATION_GROUP_CREATE_ACTION
            | CONVERSATION_GROUP_DISSOLVE_ACTION
            | CONVERSATION_THREAD_MEMBERS_ACTION
            | CONVERSATION_GROUP_MANAGE_LIST_ACTION
            | CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION
    )
}

pub(super) fn authorize_origin(
    action: &str,
    origin: ConversationExecutionOrigin,
) -> Result<(), &'static str> {
    if matches!(
        action,
        CONVERSATION_GROUP_MANAGE_LIST_ACTION | CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION
    ) && origin != ConversationExecutionOrigin::LocalHost
    {
        Err("remote.capability_forbidden")
    } else {
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArguments {
    mutation_id: String,
    display_name: String,
    member_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DissolveArguments {
    mutation_id: String,
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MembersArguments {
    thread_id: String,
    #[serde(default)]
    after_member_id: Option<String>,
    #[serde(default = "default_conversation_directory_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageArguments {
    #[serde(default)]
    after_thread_id: Option<String>,
    #[serde(default = "default_conversation_thread_limit")]
    limit: u32,
}

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn execute_group_action(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: &RemoteCapabilitySession<'_>,
        now_unix_ms: u64,
        origin: ConversationExecutionOrigin,
    ) -> Result<(serde_json::Value, Option<IdempotencyResultOrigin>), &'static str> {
        authorize_origin(&request.action, origin)?;
        match request.action.as_str() {
            CONVERSATION_GROUP_CREATE_ACTION => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: CreateArguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .create_group_idempotent(
                        &ServerConversationGroupCreateRequest {
                            session: conversation_session(session),
                            mutation_id: arguments.mutation_id,
                            display_name: arguments.display_name,
                            member_ids: arguments.member_ids,
                            created_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                Ok((json!({"result": result}), Some(origin)))
            }
            CONVERSATION_GROUP_DISSOLVE_ACTION | CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: DissolveArguments =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let authority = if request.action == CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION {
                    ServerConversationGroupAuthority::LocalHost
                } else {
                    ServerConversationGroupAuthority::Creator
                };
                let (result, origin) = self
                    .conversation
                    .dissolve_group_idempotent(
                        &ServerConversationGroupDissolveRequest {
                            session: conversation_session(session),
                            mutation_id: arguments.mutation_id,
                            thread_id: arguments.thread_id,
                            dissolved_at_unix_ms: now_unix_ms,
                        },
                        authority,
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                Ok((json!({"result": result}), Some(origin)))
            }
            CONVERSATION_THREAD_MEMBERS_ACTION => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments: MembersArguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let mut page = self
                    .conversation
                    .thread_members(&ServerConversationThreadMembersRequest {
                        session: conversation_session(session),
                        thread_id: arguments.thread_id,
                        after_member_id: arguments.after_member_id,
                        limit: arguments.limit,
                        now_unix_ms,
                    })
                    .map_err(map_conversation_error)?;
                for member in &mut page.members {
                    session.content_profile.project_presence(&mut member.presence);
                }
                Ok((bounded_member_page(request, page)?, None))
            }
            CONVERSATION_GROUP_MANAGE_LIST_ACTION => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments: ManageArguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let page = self
                    .conversation
                    .manage_groups(
                        &ServerConversationGroupsListRequest {
                            session: conversation_session(session),
                            after_thread_id: arguments.after_thread_id,
                            limit: arguments.limit,
                            now_unix_ms,
                        },
                        ServerConversationGroupAuthority::LocalHost,
                    )
                    .map_err(map_conversation_error)?;
                Ok((bounded_group_page(request, page)?, None))
            }
            _ => Err("remote.capability_operation_unsupported"),
        }
    }
}

fn data_fits(request: &WorkspaceRemoteCapabilityInvokeRequest, data: &serde_json::Value) -> bool {
    WorkspaceRemoteCapabilityInvokeResult {
        content_id: request.content_id.clone(),
        action: request.action.clone(),
        data: data.clone(),
    }
    .validate()
    .is_ok()
}

fn bounded_member_page(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    mut page: ServerConversationThreadMembersPage,
) -> Result<serde_json::Value, &'static str> {
    let mut has_more = page.next_after_member_id.is_some();
    loop {
        page.next_after_member_id = has_more
            .then(|| page.members.last().map(|m| m.member_id.clone()))
            .flatten();
        let data = json!({"member_page": page});
        if page.validate().is_ok() && data_fits(request, &data) {
            return Ok(data);
        }
        if page.members.len() <= 1 {
            return Err("remote.capability_response_invalid");
        }
        page.members.pop();
        has_more = true;
    }
}

fn bounded_group_page(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    mut page: ServerConversationGroupsPage,
) -> Result<serde_json::Value, &'static str> {
    let mut has_more = page.next_after_thread_id.is_some();
    loop {
        page.next_after_thread_id = has_more
            .then(|| page.groups.last().map(|g| g.thread_id.clone()))
            .flatten();
        let data = json!({"group_page": page});
        if page.validate().is_ok() && data_fits(request, &data) {
            return Ok(data);
        }
        if page.groups.len() <= 1 {
            return Err("remote.capability_response_invalid");
        }
        page.groups.pop();
        has_more = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_management_is_local_only_and_never_exported_as_a_remote_role_permission() {
        for action in [
            CONVERSATION_GROUP_MANAGE_LIST_ACTION,
            CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION,
        ] {
            assert_eq!(
                authorize_origin(action, ConversationExecutionOrigin::Remote),
                Err("remote.capability_forbidden")
            );
            assert_eq!(
                authorize_origin(action, ConversationExecutionOrigin::LocalHost),
                Ok(())
            );
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: "1".repeat(32),
                content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
                action: action.into(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: json!({}),
            };
            assert_eq!(
                remote_required_capability(&request),
                Err("remote.capability_operation_unsupported")
            );
        }
        assert!(serde_json::from_value::<ManageArguments>(json!({"origin":"local_host"})).is_err());
        assert!(
            serde_json::from_value::<DissolveArguments>(
                json!({"mutation_id":"1".repeat(32),"thread_id":"2".repeat(32),"owner":true})
            )
            .is_err()
        );
    }

    #[test]
    fn bounded_group_and_participant_pages_preserve_scope_cursors_and_result_budget() {
        use yichen_contracts::{
            ServerConversationGroupSummary, ServerConversationMember, ServerConversationPresence,
            ServerConversationPresenceState, ServerConversationThreadKind,
            WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES,
        };
        let mut request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
            action: CONVERSATION_THREAD_MEMBERS_ACTION.into(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({}),
        };
        let page = ServerConversationThreadMembersPage {
            thread_id: "2".repeat(32),
            kind: ServerConversationThreadKind::Group,
            creator_member_id: Some(format!("{:032x}", 1)),
            next_after_member_id: None,
            members: (1..=100)
                .map(|index| ServerConversationMember {
                    member_id: format!("{index:032x}"),
                    display_name: "\u{1f680}".repeat(128),
                    role_id: "member".into(),
                    role_label: "\u{1f680}".repeat(128),
                    is_self: index == 1,
                    presence: Some(ServerConversationPresence {
                        state: ServerConversationPresenceState::Available,
                        status_text: "\u{1f680}".repeat(80),
                        pixel_room: None,
                        updated_at_unix_ms: 1,
                        expires_at_unix_ms: 10_001,
                    }),
                })
                .collect(),
        };
        page.validate().expect("maximum valid participants");
        let data = bounded_member_page(&request, page).expect("bounded participant page");
        let returned: ServerConversationThreadMembersPage =
            serde_json::from_value(data["member_page"].clone()).expect("participant scope");
        returned.validate().expect("valid participant cursor");
        assert_eq!(returned.thread_id, "2".repeat(32));
        assert!(!returned.members.is_empty());
        assert_eq!(
            returned.next_after_member_id.is_some(),
            returned.members.len() < 100
        );
        let envelope = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data,
        };
        envelope.validate().expect("participant envelope budget");
        assert!(
            serde_json::to_vec(&envelope.data)
                .expect("encoded page")
                .len()
                <= WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES
        );

        request.action = CONVERSATION_GROUP_MANAGE_LIST_ACTION.into();
        let page = ServerConversationGroupsPage {
            groups: (1..=64)
                .map(|index| ServerConversationGroupSummary {
                    thread_id: format!("{index:032x}"),
                    display_name: "\u{1f680}".repeat(128),
                    creator_member_id: "3".repeat(32),
                    member_count: 100,
                    created_at_unix_ms: 1,
                })
                .collect(),
            next_after_thread_id: None,
        };
        page.validate().expect("maximum valid metadata page");
        let data = bounded_group_page(&request, page).expect("bounded metadata page");
        let returned: ServerConversationGroupsPage =
            serde_json::from_value(data["group_page"].clone()).expect("metadata scope");
        returned.validate().expect("valid group cursor");
        assert_eq!(returned.groups.len(), 64);
        assert!(returned.next_after_thread_id.is_none());
        assert!(data_fits(&request, &data));
    }
}
