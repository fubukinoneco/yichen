use super::*;
use yichen_contracts::{
    MediaSourceConsumerOwner, MediaSourceReleaseResult, ModuleMediaSourceOpenRequest,
    ModuleMediaSourceReleaseRequest, ModuleNetworkMediaSourceOpenRequest,
    ResourceUseMediaQueueEntry, ResourceUseModuleMediaOpenRequest,
    ResourceUseModuleMediaOpenResult,
};

pub(super) const LOCAL_MEDIA_FORMATS: &[(&str, &[&str])] = &[
    ("audio/aac", &["aac"]),
    ("audio/flac", &["flac"]),
    ("audio/mp4", &["m4a"]),
    ("audio/mpeg", &["mp3"]),
    ("audio/ogg", &["oga", "ogg", "opus"]),
    ("audio/wav", &["wav"]),
    ("video/mp4", &["m4v", "mp4"]),
    ("video/ogg", &["ogv"]),
    ("video/quicktime", &["mov"]),
    ("video/webm", &["webm"]),
    ("video/x-matroska", &["mkv"]),
];
const OPEN_COMMAND: &str = "resource.manager_use_module_media_open";
const RELEASE_COMMAND: &str = "resource.manager_use_module_media_release";

pub(super) fn local_queue(
    registry: &ResourceUsePipelineRegistry,
    resource_id: u64,
    selected: &ResourceUseTarget,
    siblings: Vec<crate::resource_manager::LocalResourceUseSibling>,
) -> Result<Vec<ResourceUseMediaQueueEntry>, &'static str> {
    let mut queue: Vec<ResourceUseMediaQueueEntry> = Vec::new();
    let mut paths: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    for sibling in siblings {
        if !matches!(registry.resolve_local(&sibling.target_path), Some(LocalPipeline::Module(route)) if route.module_id == MULTIMEDIA_MODULE_ID) {
            continue;
        }
        let target = ResourceUseTarget::Local { resource_id, item_id: Some(sibling.item_id) };
        if let Some(&index) = paths.get(&sibling.target_path) {
            if &target == selected { queue[index].target = target; }
            continue;
        }
        paths.insert(sibling.target_path.clone(), queue.len());
        queue.push(ResourceUseMediaQueueEntry { target, title: sibling.target_path.file_name()
            .unwrap_or_default().to_string_lossy().into_owned() });
        if queue.len() > 1_000 { return Err("resource.use_media_folder_queue_limit"); }
    }
    if !queue.iter().any(|entry| &entry.target == selected) { return Err("resource.use_target_changed"); }
    Ok(queue)
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn target(item_id: &str) -> ResourceUseTarget {
        ResourceUseTarget::Local { resource_id: 7, item_id: Some(item_id.to_owned()) }
    }

    fn sibling(item_id: &str, path: &str) -> crate::resource_manager::LocalResourceUseSibling {
        crate::resource_manager::LocalResourceUseSibling {
            item_id: item_id.to_owned(), target_path: PathBuf::from(path),
        }
    }

    #[test]
    fn queue_keeps_selected_authorized_alias_without_duplicate_media_or_non_media() {
        let registry = ResourceUsePipelineRegistry::new().unwrap();
        let selected = target("selected");
        let queue = local_queue(&registry, 7, &selected, vec![
            sibling("alias", "folder/one.mp3"),
            sibling("note", "folder/readme.txt"),
            sibling("selected", "folder/one.mp3"),
            sibling("later-alias", "folder/one.mp3"),
            sibling("video", "folder/two.mp4"),
        ]).unwrap();
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].target, selected);
        assert_eq!(queue[1].target, target("video"));
        assert_eq!(queue[0].title, "one.mp3");
    }

    #[test]
    fn queue_rejects_disappeared_selection_and_never_truncates_past_the_limit() {
        let registry = ResourceUsePipelineRegistry::new().unwrap();
        assert_eq!(local_queue(&registry, 7, &target("gone"), vec![sibling("one", "one.mp3")]),
            Err("resource.use_target_changed"));
        let siblings = (0..1_001).map(|index| sibling(&format!("item-{index}"), &format!("track-{index}.mp3"))).collect();
        assert_eq!(local_queue(&registry, 7, &target("item-0"), siblings),
            Err("resource.use_media_folder_queue_limit"));
    }
}

#[derive(Debug, Clone)]
pub(super) enum MediaUseSource {
    Local(ResourceUseLocalModuleSource),
    Network {
        provider_id: String,
        upstream_url: String,
        request_headers: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone)]
pub(super) struct MediaUsePlan {
    pub kind: MediaSourceKind,
    pub display_name: String,
    pub mime_type: String,
    pub source: MediaUseSource,
    pub queue: Vec<ResourceUseMediaQueueEntry>,
    pub lyrics_lrc: Option<String>,
    pub lyrics_tlrc: Option<String>,
    pub danmaku_cid: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct ModuleMediaLease {
    pub instance_id: String,
    pub result: ResourceUseModuleMediaOpenResult,
}

pub(super) fn prepare(
    use_id: &str,
    request: &ResourceUsePrepareRequest,
    route: ModulePipeline,
    source: MediaUsePlan,
) -> Result<(ResourceUseSnapshot, ResourceUseExecutionPlan), ResourceUsePrepareFailure> {
    let now = unix_time_ms()?;
    Ok((
        ResourceUseSnapshot {
            contract_version: RESOURCE_USE_CONTRACT_VERSION,
            use_id: use_id.to_owned(),
            target: request.target.clone(),
            pipeline_id: route.pipeline_id,
            route: ResourceUseRoute::Module,
            capabilities: route.capabilities,
            phase: ResourceUsePhase::Prepared,
            component_id: None,
            tool_id: None,
            instance_id: None,
            created_instance: false,
            browser_instance_id: None,
            component_command_id: None,
            module_id: Some(MULTIMEDIA_MODULE_ID.to_owned()),
            module_open_ticket: None,
            module_open_result: None,
            error_code: None,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        },
        ResourceUseExecutionPlan::Media {
            source: Box::new(source),
            instance_policy: request.instance_policy,
            requested_instance_id: request.requested_instance_id.clone(),
        },
    ))
}

pub(super) fn ticket(
    use_id: &str,
    source: &MediaUsePlan,
    instance_policy: ResourceUseInstancePolicy,
    requested_instance_id: &Option<String>,
) -> Result<ResourceUseModuleOpenTicket, &'static str> {
    if let MediaUseSource::Local(local) = &source.source {
        if local_source_fence(&local.target_path)? != local.source_fence {
            return Err("resource.use_source_changed");
        }
    }
    Ok(ResourceUseModuleOpenTicket {
        use_id: use_id.to_owned(),
        ticket_id: format!("media-open-{}", random_hex(16)?),
        module_id: MULTIMEDIA_MODULE_ID.to_owned(),
        source_id: format!("media-resource-{use_id}"),
        instance_policy,
        requested_instance_id: requested_instance_id.clone(),
        source: ResourceUseModuleSource::Media {
            media_kind: source.kind,
            display_name: source.display_name.clone(),
            mime_type: source.mime_type.clone(),
            queue: source.queue.clone(),
        },
    })
}

fn validate_opening(
    operation: &ResourceUseOperation,
    request: &ResourceUseModuleMediaOpenRequest,
    now: u64,
) -> Result<(), &'static str> {
    if operation.cancelling
        || operation.snapshot.phase != ResourceUsePhase::Opening
        || now >= operation.prepare_expires_at_unix_ms
    {
        return Err("resource.use_module_not_opening");
    }
    let ticket = operation
        .snapshot
        .module_open_ticket
        .as_ref()
        .filter(|ticket| {
            ticket.ticket_id == request.ticket_id && ticket.module_id == MULTIMEDIA_MODULE_ID
        })
        .ok_or("resource.use_module_ticket_mismatch")?;
    if ticket
        .requested_instance_id
        .as_ref()
        .is_some_and(|id| id != &request.instance_id)
    {
        return Err("resource.use_module_instance_mismatch");
    }
    Ok(())
}

impl DesktopResourceUseState {
    fn begin_media_open(
        &self,
        person: &str,
        workspace: &str,
        request: &ResourceUseModuleMediaOpenRequest,
    ) -> Result<ResourceUseOperation, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(&request.use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person || operation.workspace_id != workspace {
            return Err("resource.use_owner_mismatch");
        }
        validate_opening(operation, request, unix_time_ms()?)?;
        if let Some(lease) = &operation.module_media_lease {
            if lease.instance_id != request.instance_id {
                return Err("resource.use_module_instance_mismatch");
            }
        } else {
            if operation.module_media_opening {
                return Err("resource.use_module_open_in_progress");
            }
            operation.module_media_opening = true;
        }
        Ok(operation.clone())
    }

    fn require_media_opening(
        &self,
        request: &ResourceUseModuleMediaOpenRequest,
    ) -> Result<(), &'static str> {
        let state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get(&request.use_id)
            .ok_or("resource.use_not_found")?;
        validate_opening(operation, request, unix_time_ms()?)
    }

    fn store_media_lease(
        &self,
        request: &ResourceUseModuleMediaOpenRequest,
        lease: ModuleMediaLease,
    ) -> Result<(), &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(&request.use_id)
            .ok_or("resource.use_not_found")?;
        validate_opening(operation, request, unix_time_ms()?)?;
        if operation.module_media_lease.is_some() {
            return Err("resource.use_module_result_conflict");
        }
        operation.module_media_lease = Some(lease);
        operation.module_media_opening = false;
        Ok(())
    }

    fn finish_media_attempt(&self, use_id: &str) {
        if let Ok(mut state) = self.shared.lock() {
            if let Some(operation) = state.operations.get_mut(use_id) {
                operation.module_media_opening = false;
            }
        }
    }
}

pub(super) fn release_lease(
    media: &DesktopMediaSourceState,
    person: &str,
    workspace: &str,
    lease: &ModuleMediaLease,
) -> Result<(), &'static str> {
    media
        .release_module(
            &ModuleMediaSourceReleaseRequest {
                module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                workspace_id: workspace.to_owned(),
                instance_id: lease.instance_id.clone(),
                source_id: lease.result.source.source_id.clone(),
            },
            person,
        )
        .map(|_| ())
}

#[tauri::command]
pub async fn resource_manager_use_module_media_open(
    app: AppHandle,
    request: CommandEnvelope<ResourceUseModuleMediaOpenRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseModuleMediaOpenResult>, &'static str> {
    validate_request(&request, OPEN_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let identity = app.state::<DesktopIdentityState>();
    let state = app.state::<DesktopResourceUseState>();
    let media = app.state::<DesktopMediaSourceState>();
    let manager = app.state::<DesktopResourceManagerState>();
    let Some((person, workspace)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    if request.payload.expected_person_id != person
        || request.payload.expected_workspace_id != workspace
    {
        return failed_response(request, "resource.use_owner_changed");
    }
    let owner = MediaSourceConsumerOwner::Module {
        module_id: MULTIMEDIA_MODULE_ID.to_owned(),
        workspace_id: workspace.clone(),
        instance_id: request.payload.instance_id.clone(),
    };
    if owner.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let operation = match state.begin_media_open(&person, &workspace, &request.payload) {
        Ok(operation) => operation,
        Err(code) => return failed_response(request, code),
    };
    let result = if let Some(lease) = &operation.module_media_lease {
        Ok(lease.result.clone())
    } else {
        open_source(
            &identity,
            &state,
            &media,
            &manager,
            &operation,
            &request.payload,
            &person,
            &workspace,
            owner,
        )
        .await
    };
    state.finish_media_attempt(&request.payload.use_id);
    let value = match result {
        Ok(value) => value,
        Err(code) => return failed_response(request, code),
    };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, value)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[allow(clippy::too_many_arguments)]
async fn open_source(
    identity: &DesktopIdentityState,
    state: &DesktopResourceUseState,
    media: &DesktopMediaSourceState,
    manager: &DesktopResourceManagerState,
    operation: &ResourceUseOperation,
    request: &ResourceUseModuleMediaOpenRequest,
    person: &str,
    workspace: &str,
    owner: MediaSourceConsumerOwner,
) -> Result<ResourceUseModuleMediaOpenResult, &'static str> {
    let Some(ResourceUseExecutionPlan::Media { source, .. }) = &operation.plan else {
        return Err("resource.use_module_ticket_mismatch");
    };
    let source_result = match &source.source {
        MediaUseSource::Local(local) => state.with_current_identity(
            identity,
            person,
            workspace,
            operation.identity_epoch,
            || {
                state.require_media_opening(request)?;
                let ticket = materialize_module_ticket(
                    manager,
                    person,
                    MULTIMEDIA_MODULE_ID,
                    "media-read",
                    &request.use_id,
                    ResourceUseInstancePolicy::Existing,
                    &Some(request.instance_id.clone()),
                    local,
                )?;
                let ResourceUseModuleSource::OriginalFile {
                    read_reference_id, ..
                } = &ticket.source
                else {
                    return Err("resource.use_module_ticket_mismatch");
                };
                let input = ModuleMediaSourceOpenRequest {
                    module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                    workspace_id: workspace.to_owned(),
                    instance_id: request.instance_id.clone(),
                    reference_id: read_reference_id.clone(),
                    kind: source.kind,
                    display_name: source.display_name.clone(),
                    mime_type: source.mime_type.clone(),
                };
                let opened = media
                    .prepare_module_open(&input, person, unix_time_ms()?)
                    .and_then(|prepared| {
                        media.open_module_prepared(&input, &prepared, None, person, unix_time_ms()?)
                    });
                if let Err(code) = revoke_module_ticket(manager, &ticket) {
                    if let Ok(value) = &opened {
                        let _ = media.release_module(
                            &ModuleMediaSourceReleaseRequest {
                                module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                                workspace_id: workspace.to_owned(),
                                instance_id: request.instance_id.clone(),
                                source_id: value.source_id.clone(),
                            },
                            person,
                        );
                    }
                    return Err(code);
                }
                opened
            },
        )?,
        MediaUseSource::Network {
            provider_id,
            upstream_url,
            request_headers,
        } => {
            let provider_ref = format!("media-stream-{}", random_hex(16)?);
            let input = ModuleNetworkMediaSourceOpenRequest {
                module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                workspace_id: workspace.to_owned(),
                instance_id: request.instance_id.clone(),
                provider_id: provider_id.clone(),
                provider_ref: provider_ref.clone(),
                kind: source.kind,
                display_name: source.display_name.clone(),
                mime_type: source.mime_type.clone(),
            };
            let token = NetworkStreamToken {
                person_id: person.to_owned(),
                owner,
                provider_id: provider_id.clone(),
                provider_ref: provider_ref.clone(),
                kind: source.kind,
                display_name: source.display_name.clone(),
                mime_type: source.mime_type.clone(),
                upstream_url: upstream_url.clone(),
                request_headers: request_headers.clone(),
                expires_at_unix_ms: unix_time_ms()?.saturating_add(NETWORK_TOKEN_LEASE_MS),
            };
            state.with_current_identity(
                identity,
                person,
                workspace,
                operation.identity_epoch,
                || {
                    state.require_media_opening(request)?;
                    media.register_network_stream_token(token.clone(), unix_time_ms()?)
                },
            )?;
            let opened = async {
                let token =
                    media.take_module_network_stream_token(&input, person, unix_time_ms()?)?;
                let probe = media.probe_network_source(&token).await?;
                state.with_current_identity(
                    identity,
                    person,
                    workspace,
                    operation.identity_epoch,
                    || {
                        state.require_media_opening(request)?;
                        media.open_module_network_prepared(
                            &input,
                            &token,
                            &probe,
                            person,
                            unix_time_ms()?,
                        )
                    },
                )
            }
            .await;
            let revoked = media.revoke_network_stream_token(&provider_ref, person);
            match (opened, revoked) {
                (Ok(value), Ok(_)) => value,
                (Ok(value), Err(code)) => {
                    let _ = media.release_module(
                        &ModuleMediaSourceReleaseRequest {
                            module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                            workspace_id: workspace.to_owned(),
                            instance_id: request.instance_id.clone(),
                            source_id: value.source_id,
                        },
                        person,
                    );
                    return Err(code);
                }
                (Err(code), _) => return Err(code),
            }
        }
    };
    let result = ResourceUseModuleMediaOpenResult {
        source: source_result,
        lyrics_lrc: source.lyrics_lrc.clone(),
        lyrics_tlrc: source.lyrics_tlrc.clone(),
        danmaku_cid: source.danmaku_cid,
    };
    let lease = ModuleMediaLease {
        instance_id: request.instance_id.clone(),
        result: result.clone(),
    };
    if let Err(code) = state.with_current_identity(
        identity,
        person,
        workspace,
        operation.identity_epoch,
        || state.store_media_lease(request, lease.clone()),
    ) {
        release_lease(media, person, workspace, &lease)?;
        return Err(code);
    }
    Ok(result)
}

#[tauri::command]
pub fn resource_manager_use_module_media_release(
    identity: State<'_, DesktopIdentityState>,
    media: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<ModuleMediaSourceReleaseRequest>,
) -> Result<CommandResponseEnvelope<MediaSourceReleaseResult>, &'static str> {
    validate_request(&request, RELEASE_COMMAND)?;
    if request.payload.validate().is_err() || request.payload.module_id != MULTIMEDIA_MODULE_ID {
        return failed_response(request, "resource.use_request_invalid");
    }
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let Some((person, workspace)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    if workspace != request.payload.workspace_id {
        return failed_response(request, "resource.use_owner_mismatch");
    }
    let _commit = identity.enter_interconnect_commit(&scope)?;
    let value = match media.release_module(&request.payload, &person) {
        Ok(value) => value,
        Err(code) => return failed_response(request, code),
    };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, value)
        .map_err(|_| "desktop.response_envelope_unavailable")
}
