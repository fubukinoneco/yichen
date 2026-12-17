use super::*;
use crate::beichen::DesktopBeichenState;
use crate::framework_connector::{FrameworkDelivery, FrameworkDeliverySegment, IngressCooldown, sidecar};
use serde::Deserialize;
use serde_json::{Value, json};
use yichen_contracts::{
    ConversationGuestPublicationPartId, ServerConversationGuestAiAckResult,
    ServerConversationGuestAiDelivery as RelayIngress,
    ServerConversationGuestAiPublishResult, ServerConversationGuestAiPullResult as RelayBatch,
    ServerConversationGuestAiRegisterResult, ServerConversationGuestAiStatusResult,
};

#[path = "guest_framework_media.rs"]
mod media;

const INTERVAL: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct RelaySettings {
    #[serde(default)]
    join_connected_servers: bool,
}

#[derive(Default)]
struct Registration {
    actor_id: String,
    profile: Value,
    enabled: bool,
    status_phase: Option<&'static str>,
    status_retry_after: u64,
    ingress_rejections: IngressCooldown,
}

#[derive(Deserialize)]
struct GuestFrameworkDelivery {
    #[serde(flatten)]
    delivery: FrameworkDelivery,
    guest_publication_segment_count: Option<u16>,
}

fn guest_part_publication_id(
    response_id: &str,
    batch_size: Option<u16>,
    segment: &FrameworkDeliverySegment,
) -> Result<Option<String>, &'static str> {
    let Some(count) = batch_size else {
        return Ok(None);
    };
    let invalid = "beichen.framework_response_invalid";
    if segment.publication_id != format!("{response_id}:part:{}", segment.ordinal) {
        return Err(invalid);
    }
    let ordinal = u16::try_from(segment.ordinal).map_err(|_| invalid)?;
    ConversationGuestPublicationPartId::for_response(response_id, count, ordinal)
        .map(Some)
        .ok_or(invalid)
}

pub(super) fn start(app: AppHandle, stopped: Arc<AtomicBool>) -> Result<JoinHandle<()>, &'static str> {
    thread::Builder::new()
        .name("guest-framework-relay".to_owned())
        .spawn(move || {
            let mut registrations = BTreeMap::<String, Registration>::new();
            let mut identity_epoch = None;
            let mut personal = crate::framework_connector::pdi::RemotePersonalPump::default();
            while !stopped.load(Ordering::Acquire) {
                if let Err(code) = crate::framework_connector::pdi::remote_tick(&app, &stopped, &mut personal) {
                    crate::interconnect_debug::record("guest_framework.personal_tick", Some(code), 0, None, None);
                }
                if let Err(code) = tick(&app, &stopped, &mut registrations, &mut identity_epoch) {
                    crate::interconnect_debug::record(
                        "guest_framework.tick",
                        Some(code),
                        0,
                        None,
                        None,
                    );
                }
                let deadline = std::time::Instant::now() + INTERVAL;
                while !stopped.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    thread::park_timeout(Duration::from_millis(250));
                }
            }
        })
        .map_err(|_| "interconnect.guest_relay_unavailable")
}

fn tick(
    app: &AppHandle,
    stopped: &AtomicBool,
    registrations: &mut BTreeMap<String, Registration>,
    identity_epoch: &mut Option<String>,
) -> Result<(), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let beichen = app.state::<DesktopBeichenState>();
    let runtime = app.state::<DesktopInterconnectState>();
    let Some(scope) = identity.authenticated_interconnect_scope()? else {
        registrations.clear();
        *identity_epoch = None;
        return Ok(());
    };
    if identity_epoch.as_deref() != Some(&scope.epoch) {
        registrations.clear();
        *identity_epoch = Some(scope.epoch.clone());
    }
    if beichen.process_presence_snapshot()?.is_none() {
        return Ok(());
    }
    let known = WorkspaceConnectionStore::load(&scope.profile)?;
    let connected = runtime.client_sessions.connected_workspaces(&scope.native.owner_person_id,
        &scope.native.device_id)?;
    let mut connections: Vec<_> = known
        .into_iter()
        .filter(|entry| {
            entry.kind == WorkspaceEntryKind::Server
                && connected.contains(&entry.workspace_id)
        })
        .collect();
    if !connections.is_empty() {
        let postgres = app.state::<DesktopPostgresState>();
        let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(
            &postgres.primary_server_root(),
            ipc::unix_time_ms()?,
        )?;
        let local_server = inspection
            .public_material
            .map(|material| material.license.claims.workspace_id);
        connections.retain(|entry| {
            relay_workspace_allowed(
                &scope.profile.personal_workspace_id(),
                local_server.as_deref(),
                &entry.workspace_id,
            )
        });
    }
    registrations.retain(|workspace, _| {
        connections
            .iter()
            .any(|entry| &entry.workspace_id == workspace)
    });
    if connections.is_empty() {
        return Ok(());
    }
    let settings: RelaySettings = serde_json::from_value(sidecar(
        &beichen,
        &scope.native.owner_person_id,
        "framework.settings.read",
        json!({}),
    )?)
    .map_err(|_| "beichen.framework_settings_invalid")?;
    identity.check_interconnect_scope(&scope)?;
    let profile = sidecar(
        &beichen,
        &scope.native.owner_person_id,
        "framework.profile.read",
        json!({}),
    )?;
    // Each peer has an independent error boundary; no peer can block delivery to another.
    for batch in connections.chunks(4) {
        thread::scope(|workers| {
            let mut handles = Vec::new();
            for entry in batch {
                let mut registration = registrations.remove(&entry.workspace_id).unwrap_or_default();
                let identity = &*identity;
                let runtime = &*runtime;
                let beichen = &*beichen;
                let scope = &scope;
                let profile = &profile;
                handles.push((
                    entry.workspace_id.clone(),
                    workers.spawn(move || {
                        let result = relay_peer(
                            app,
                            identity,
                            runtime,
                            beichen,
                            scope,
                            entry,
                            profile,
                            settings.join_connected_servers,
                            &mut registration,
                            stopped,
                        );
                        (registration, result)
                    }),
                ));
            }
            let results: Vec<_> = handles
                .into_iter()
                .map(|(workspace, worker)| (workspace, worker.join()))
                .collect();
            for (workspace, result) in results {
                match result {
                    Ok((registration, result)) => {
                        // Retain an observed rejection even if ingress or delivery failed.
                        registrations.insert(workspace, registration);
                        if let Err(code) = result {
                            crate::interconnect_debug::record(
                                "guest_framework.relay", Some(code), 0, None, None,
                            );
                        }
                    }
                    Err(_) => crate::interconnect_debug::record(
                        "guest_framework.relay",
                        Some("interconnect.guest_relay_worker_failed"),
                        0,
                        None,
                        None,
                    ),
                }
            }
        });
    }
    Ok(())
}

fn relay_workspace_allowed(personal: &str, local_server: Option<&str>, peer: &str) -> bool {
    peer != personal && Some(peer) != local_server
}

fn require_active(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    stopped: &AtomicBool,
) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    if stopped.load(Ordering::Acquire)
        || !runtime.client_sessions.connected_workspaces(&scope.native.owner_person_id,
            &scope.native.device_id)?.iter().any(|connected| connected == workspace)
    {
        return Err("remote.request_context_changed");
    }
    Ok(())
}

fn invoke(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    action: &str,
    mut arguments: Value,
    mutation: bool,
    stopped: &AtomicBool,
) -> Result<Value, &'static str> {
    let outcome = (|| {
        require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
        let key = if mutation {
            Some(ipc::random_hex(16)?)
        } else {
            None
        };
        if let Some(key) = &key {
            arguments["mutation_id"] = json!(key);
        }
        let result = invoke_known_server_capability_scoped(
            identity,
            runtime,
            known,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: known.workspace_id.clone(),
                content_id: "server.conversation".to_owned(),
                action: action.to_owned(),
                arguments,
                effect: if mutation {
                    RemoteRequestEffect::Mutation
                } else {
                    RemoteRequestEffect::ReadOnly
                },
                idempotency_key: key,
            },
            scope,
        )?;
        require_active(identity, runtime, scope, &known.workspace_id, stopped).map_err(
            |error| {
                if mutation {
                    "remote.mutation_outcome_unknown"
                } else {
                    error
                }
            },
        )?;
        if let Some(projection) = result.projection_update {
            crate::interconnect_runtime::commit_authenticated_connection(
                identity, runtime, scope, Some(known),
                projection.updated_connection.clone(),
                projection.selected_locator.as_ref(),
            )?;
            *known = projection.updated_connection;
        }
        result.capability_result.map(|result| result.data)
    })();
    outcome.inspect_err(|code| {
        crate::interconnect_debug::record(
            match action {
                "conversation.guest_ai_register" => "guest_framework.register",
                "conversation.guest_ai_pull" => "guest_framework.pull",
                "conversation.guest_ai_ack" => "guest_framework.ack",
                "conversation.guest_ai_publish" => "guest_framework.publish",
                "conversation.guest_ai_status" => "guest_framework.status",
                _ => "guest_framework.invoke",
            },
            Some(code),
            0,
            None,
            None,
        );
    })
}

fn ingress_payload(workspace: &str, ingress: &RelayIngress) -> Value {
    let message = &ingress.message;
    json!({
        "workspace_id":workspace, "transport":"server", "account_id":message.author_member_id,
        "account_name":message.author_display_name,"actor_kind":ingress.author_kind,
        "channel_role_id":message.author_role_id,"channel_role_label":message.author_role_label,
        "channel_role_kind":message.author_role_kind,"conversation_id":message.thread_id,
        "conversation_kind":if ingress.group {"group"} else {"direct"},
        "message_id":message.message_id,"text":message.body_text,"timestamp_ms":message.created_at_unix_ms,
    })
}

fn activity_phase(
    snapshot: Option<&yichen_contracts::BeichenActivitySnapshot>,
) -> Option<&'static str> {
    use yichen_contracts::{BeichenActivityChannel as Channel, BeichenActivityPhase as Phase};
    let snapshot = snapshot?;
    Some(
        if let Some(channel) = snapshot
            .channels
            .iter()
            .find(|channel| channel.channel != Channel::Qq)
        {
            match channel.phase {
                Phase::Queued => "queued",
                Phase::Thinking => "thinking",
                Phase::Tool => "tool",
                Phase::Responding => "responding",
                Phase::Waiting => "waiting",
            }
        } else if snapshot
            .channels
            .iter()
            .any(|channel| channel.channel == Channel::Qq)
        {
            "qq"
        } else {
            "idle"
        },
    )
}

fn finish_peer_delivery<T>(
    ingress_result: Result<(), &'static str>,
    deliver: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let delivered = deliver()?;
    ingress_result?;
    Ok(delivered)
}

fn drain_ingress_batch(
    batch: RelayBatch,
    actor_id: &str,
    mut process: impl FnMut(RelayIngress) -> Result<bool, &'static str>,
) -> Result<(), &'static str> {
    batch.validate().map_err(|_| "remote.response_invalid")?;
    if batch.actor_id != actor_id {
        return Err("remote.response_binding_invalid");
    }
    for ingress in batch.deliveries {
        if ingress.message.author_member_id == actor_id {
            return Err("remote.response_binding_invalid");
        }
        // A Guest ACK accepts the entire issued prefix, not just this event.
        if !process(ingress)? {
            break;
        }
    }
    Ok(())
}

fn relay_peer(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    beichen: &DesktopBeichenState,
    scope: &AuthenticatedInterconnectScope,
    entry: &KnownWorkspaceConnection,
    profile: &Value,
    enabled: bool,
    registration: &mut Registration,
    stopped: &AtomicBool,
) -> Result<(), &'static str> {
    let source = scope.profile.personal_workspace_id();
    let mut known = entry.clone();
    let unchanged = registration.profile == *profile
        && registration.enabled == enabled
        && !registration.actor_id.is_empty();
    let actor_id = if unchanged {
        registration.actor_id.clone()
    } else {
        let response: ServerConversationGuestAiRegisterResult = serde_json::from_value(invoke(identity, runtime, scope, &mut known, "conversation.guest_ai_register", json!({
            "source_workspace_id":source,"display_name":profile["display_name"],
            "avatar_data_url":profile.get("avatar_data_url").unwrap_or(&Value::Null),"enabled":enabled,
        }), true, stopped)?).map_err(|_| "beichen.guest_relay_response_invalid")?;
        response.validate().map_err(|_| "remote.response_invalid")?;
        if Some(response.actor.owner_member_id.as_str())
            != known
                .member_card
                .as_ref()
                .map(|card| card.claims.member_id.as_str())
            || response.actor.source_workspace_id != source
            || response.actor.enabled != enabled
        {
            return Err("remote.response_binding_invalid");
        }
        response.actor.actor_id
    };
    let media_supported=media::supported(identity,runtime,scope,&mut known,stopped)?;
    let mut status_phase = if unchanged {
        registration.status_phase
    } else {
        None
    };
    let mut status_retry_after = if unchanged {
        registration.status_retry_after
    } else {
        0
    };
    if enabled {
        let activity = beichen.activity_snapshot(&scope.native.owner_person_id, &source)?;
        let phase = activity_phase(activity.as_ref());
        let now = ipc::unix_time_ms()?;
        if let Some(phase) = phase
            && status_phase != Some(phase)
            && now >= status_retry_after
        {
            match invoke(
                identity,
                runtime,
                scope,
                &mut known,
                "conversation.guest_ai_status",
                json!({
                    "source_workspace_id":source,"actor_id":actor_id,"phase":phase,
                }),
                true,
                stopped,
            ) {
                Ok(value) => {
                    let valid =
                        serde_json::from_value::<ServerConversationGuestAiStatusResult>(value)
                            .is_ok_and(|result| {
                                result.validate().is_ok()
                                    && result.actor_id == actor_id
                                    && result.phase.as_str() == phase
                            });
                    if valid {
                        status_phase = Some(phase);
                        status_retry_after = 0;
                    } else {
                        status_retry_after = now.saturating_add(60_000);
                    }
                }
                Err(_) => {
                    status_retry_after = now.saturating_add(60_000);
                }
            }
        }
    }
    let ingress_result = (|| -> Result<(), &'static str> {
        if !enabled {
            return Ok(());
        }
        let batch: RelayBatch = serde_json::from_value(invoke(
            identity,
            runtime,
            scope,
            &mut known,
            "conversation.guest_ai_pull",
            json!({"source_workspace_id":source}),
            false,
            stopped,
        )?)
        .map_err(|_| "beichen.guest_relay_response_invalid")?;
        drain_ingress_batch(batch, &actor_id, |ingress| {
            let mut submission = None;
            if !registration.ingress_rejections.submit(
                &actor_id,
                &ingress.message.message_id,
                std::time::Instant::now(),
                || {
                    require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
                    let mut payload = ingress_payload(&known.workspace_id, &ingress);
                    if media_supported {
                        let native_content = media::ingress(app, identity, runtime, scope,
                            &mut known, &source, &actor_id, &ingress, stopped)?;
                        payload = media::submission_payload(payload, native_content);
                    }
                    require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
                    let accepted = sidecar(
                        beichen,
                        &scope.native.owner_person_id,
                        media::submission_operation(media_supported),
                        payload.clone(),
                    )
                    .inspect_err(|code| {
                        crate::interconnect_debug::record(
                            "guest_framework.submit", Some(code), 0, None, None,
                        );
                    })?;
                    match accepted.get("accepted").and_then(Value::as_bool) {
                        Some(true) => {
                            submission = Some((payload, accepted));
                            Ok(())
                        }
                        Some(false) => Err("beichen.framework_ingress_rejected"),
                        None => Err("beichen.guest_relay_response_invalid"),
                    }
                },
            )? {
                return Ok(false);
            }
            let (payload, accepted) = submission.ok_or("beichen.guest_relay_response_invalid")?;
            crate::interconnect_runtime::conversation_media_native::bind_received_bundle_run(app,scope,payload.get("native_content"),&accepted)?;
            let ack: ServerConversationGuestAiAckResult = serde_json::from_value(invoke(identity, runtime, scope, &mut known, "conversation.guest_ai_ack", json!({
                "source_workspace_id":source,"actor_id":actor_id,"sequence":ingress.message.workspace_event_sequence,
            }), true, stopped)?).map_err(|_| "remote.response_invalid")?;
            ack.validate().map_err(|_| "remote.response_invalid")?;
            if ack.actor_id != actor_id || ack.watermark != ingress.message.workspace_event_sequence
            {
                return Err("remote.response_binding_invalid");
            }
            Ok(true)
        })
    })();
    finish_peer_delivery(ingress_result, || {
        // Accepted runs finish even after disabling admission. Closing any view is irrelevant.
        require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
        let claimed = sidecar(
            beichen,
            &scope.native.owner_person_id,
            "framework.responses.claim",
            json!({"workspace_id":known.workspace_id,"limit":32,"guest_publication_parts_v1":media_supported}),
        )?;
        let deliveries: Vec<GuestFrameworkDelivery> =
            serde_json::from_value(claimed["deliveries"].clone())
                .map_err(|_| "beichen.framework_response_invalid")?;
        for GuestFrameworkDelivery {
            delivery,
            guest_publication_segment_count,
        } in deliveries {
            let segments = if delivery.segments.is_empty() {
                vec![FrameworkDeliverySegment {
                    publication_id: delivery.response_id.clone(),
                    ordinal: 0,
                    text: delivery.text,
                    content: None,
                    media_sources: Vec::new(),
                }]
            } else {
                delivery.segments
            };
            let mut receipts = Vec::new();
            let mut status = "delivered";
            for segment in segments {
                let published = guest_part_publication_id(
                    &delivery.response_id,
                    guest_publication_segment_count,
                    &segment,
                )
                .and_then(|id| {
                    media::publish(
                        app, identity, runtime, scope, &mut known, &source, &actor_id,
                        &delivery.conversation_id, &segment, id.as_deref(), media_supported, stopped,
                    )
                });
                match published {
                    Ok(receipt) => {
                        receipts.push(
                        json!({"ordinal":segment.ordinal,"platform_message_id":receipt.message_id}),
                    );
                    }
                    Err(error) => {
                        status = if matches!(
                            error,
                            "conversation.guest_media_unsupported"
                                | "beichen.framework_response_invalid"
                                | "remote.request_context_changed"
                                | "remote.capability_forbidden"
                                | "remote.capability_disabled"
                                | "remote.capability_arguments_invalid"
                                | "remote.capability_target_not_found"
                                | "remote.idempotency_conflict"
                        ) {
                            "failed"
                        } else {
                            "publication_uncertain"
                        };
                        break;
                    }
                }
            }
            identity.check_interconnect_scope(scope)?;
            sidecar(
                beichen,
                &scope.native.owner_person_id,
                "framework.responses.settle",
                json!({
                    "response_id":delivery.response_id,"lease_token":delivery.lease_token,"status":status,
                    "error_code":match status {
                        "delivered" => Value::Null,
                        "failed" => json!("beichen.guest_publish_failed"),
                        _ => json!("beichen.guest_publish_uncertain"),
                    },
                    "segments":receipts,
                }),
            )?;
        }
        Ok(())
    })?;
    registration.actor_id = actor_id;
    registration.profile = profile.clone();
    registration.enabled = enabled;
    registration.status_phase = status_phase;
    registration.status_retry_after = status_retry_after;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_wire_parts_use_the_persisted_full_count_and_keep_local_settlement_ids() {
        let response = "resp_0123456789abcdef0123456789abcdef";
        let original_id = format!("{response}:part:2");
        let original = json!({
            "response_id": response, "lease_token": "lease", "conversation_id": "thread",
            "text": "", "segments": [{"publication_id": original_id, "ordinal": 2, "text": "last"}],
        });
        let old: GuestFrameworkDelivery = serde_json::from_value(original.clone()).unwrap();
        let segment = &old.delivery.segments[0];
        assert_eq!(guest_part_publication_id(response, old.guest_publication_segment_count, segment), Ok(None));
        let mut selected = original;
        selected["guest_publication_segment_count"] = json!(3);
        let resumed: GuestFrameworkDelivery = serde_json::from_value(selected).unwrap();
        let tail = &resumed.delivery.segments[0];
        assert_eq!(tail.publication_id, original_id);
        assert_eq!(tail.ordinal, 2);
        assert_eq!(guest_part_publication_id(response, resumed.guest_publication_segment_count, tail).unwrap().as_deref(),
            Some("ycp1:7e94dcb519924c45ef5cb31db21ebcc2:3:2"));
        assert!(guest_part_publication_id(response, Some(2), tail).is_err());
        assert!(guest_part_publication_id("another-response", Some(3), tail).is_err());
    }

    #[test]
    fn ingress_failure_does_not_starve_accepted_outgoing_delivery() {
        let mut delivered = false;
        let result = finish_peer_delivery(Err("remote.ack_failed"), || {
            delivered = true;
            Ok(())
        });
        assert!(delivered);
        assert_eq!(result, Err("remote.ack_failed"));
        assert_eq!(finish_peer_delivery(Ok(()), || Ok(7)), Ok(7));
    }

    #[test]
    fn guest_cooldown_leaves_the_issued_prefix_pending_and_keeps_outbound_live() {
        use yichen_contracts::{ServerConversationIngressAuthorKind, ServerConversationMessage, ServerRoleKind};

        let mut registration = Registration::default();
        let now = std::time::Instant::now();
        let actor = "a".repeat(32);
        let other_actor = "b".repeat(32);
        let mut tick = |actor_id: &str, age, submit_error: Option<&'static str>, ack_error: Option<&'static str>| {
            let batch = RelayBatch {
                actor_id: actor_id.to_owned(),
                watermark: 0,
                deliveries: (1..=2).map(|sequence| RelayIngress {
                    message: ServerConversationMessage {
                        message_id: format!("{sequence:032x}"),
                        thread_id: format!("{:032x}", sequence + 10),
                        author_member_id: "c".repeat(32),
                        author_display_name: "Sender".to_owned(),
                        author_role_id: "member".to_owned(),
                        author_role_label: "Member".to_owned(),
                        author_role_kind: ServerRoleKind::Member,
                        reply_to_message_id: None,
                        body_text: "hello".to_owned(),
                        thread_sequence: 1,
                        workspace_event_sequence: sequence,
                        created_at_unix_ms: 1,
                    },
                    group: true,
                    local_owner: false,
                    author_kind: ServerConversationIngressAuthorKind::User,
                }).collect(),
            };
            let mut submitted = Vec::new();
            let mut ack_attempted = Vec::new();
            let ingress = drain_ingress_batch(batch, actor_id, |event| {
                let message = event.message;
                if !registration.ingress_rejections.submit(actor_id, &message.message_id,
                    now + Duration::from_secs(age), || {
                        submitted.push(message.workspace_event_sequence);
                        submit_error.map_or(Ok(()), Err)
                    })?
                {
                    return Ok(false);
                }
                ack_attempted.push(message.workspace_event_sequence);
                ack_error.map_or(Ok(true), Err)
            });
            let mut delivered = false;
            let result = finish_peer_delivery(ingress, || { delivered = true; Ok(()) });
            assert!(delivered);
            (result, submitted, ack_attempted)
        };

        let rejected = "beichen.framework_ingress_rejected";
        assert_eq!(tick(&actor, 0, Some(rejected), None), (Err(rejected), vec![1], vec![]));
        assert_eq!(tick(&actor, 5, None, None), (Ok(()), vec![], vec![]));
        assert_eq!(tick(&other_actor, 5, None, None), (Ok(()), vec![1, 2], vec![1, 2]));

        let transient = "remote.connection_unavailable";
        let ack_failed = "remote.mutation_outcome_unknown";
        assert_eq!(tick(&actor, 30, Some(transient), None), (Err(transient), vec![1], vec![]));
        assert_eq!(tick(&actor, 31, None, Some(ack_failed)), (Err(ack_failed), vec![1], vec![1]));
        assert_eq!(tick(&actor, 32, None, None), (Ok(()), vec![1, 2], vec![1, 2]));
    }

    #[test]
    fn outgoing_context_failure_is_not_hidden_by_an_ingress_error() {
        let result = finish_peer_delivery::<()>(Err("remote.ack_failed"), || {
            Err("remote.request_context_changed")
        });
        assert_eq!(result, Err("remote.request_context_changed"));
    }

    #[test]
    fn guest_worker_never_claims_the_personal_or_local_server_outbox() {
        assert!(!relay_workspace_allowed(
            "personal",
            Some("local-server"),
            "personal"
        ));
        assert!(!relay_workspace_allowed(
            "personal",
            Some("local-server"),
            "local-server"
        ));
        assert!(relay_workspace_allowed(
            "personal",
            Some("local-server"),
            "remote-server"
        ));
        assert!(relay_workspace_allowed("personal", None, "remote-server"));
    }

    #[test]
    fn relay_status_never_contains_private_qq_text_or_forged_user_identity() {
        use yichen_contracts::{
            BeichenActivityChannel, BeichenActivityPhase, BeichenActivitySnapshot,
            BeichenChannelActivity,
        };
        let mut snapshot = BeichenActivitySnapshot {
            owner_id: "owner".into(),
            workspace_id: "personal".into(),
            stream_id: "stream".into(),
            revision: 1,
            updated_at_unix_ms: 1,
            channels: vec![BeichenChannelActivity {
                channel: BeichenActivityChannel::Qq,
                phase: BeichenActivityPhase::Thinking,
            }],
        };
        assert_eq!(activity_phase(Some(&snapshot)), Some("qq"));
        snapshot.channels.push(BeichenChannelActivity {
            channel: BeichenActivityChannel::ServerFramework,
            phase: BeichenActivityPhase::Tool,
        });
        assert_eq!(activity_phase(Some(&snapshot)), Some("tool"));
        snapshot.channels.clear();
        assert_eq!(activity_phase(Some(&snapshot)), Some("idle"));
        assert_eq!(activity_phase(None), None);
    }
}
