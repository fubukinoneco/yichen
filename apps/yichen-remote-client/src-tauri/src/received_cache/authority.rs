#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[path = "pixel_consumer.rs"]
pub(crate) mod pixel_consumer;

use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use yichen_contracts::{
    REMOTE_PROTOCOL_CURRENT_VERSION, RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind,
    RemoteRequestEffect, RemoteRequestEnvelope, RemoteRequestScope, RemoteWireRequest,
    RemoteWireResponse, ServerLicense, TraceContext, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
};
use yichen_interconnect::client::{
    ClientError, exchange_raw, random_hex, session_response, unix_time_ms,
};

use crate::{
    FeedbackStage, RemoteClient, SourceSelection,
    state::{ConnectionStatus, Core, Scope},
};

use super::{
    AppearanceCatalogue, CacheError, CacheFence, CacheReadAuthority, CacheSourceIdentity,
    NativeAppearanceRead, is_lower_hex,
    metadata::{AppearanceDescribe, CatalogueKey, ManifestAssembler, ManifestFragment, PART_BYTES},
};

const CONTENT_ID: &str = "server.pixel_room";
const DESCRIBE: &str = "pixel_room.appearance.describe";
const MANIFEST_READ: &str = "pixel_room.appearance.manifest.read";
const READ_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Default)]
struct NativeMetadataMetrics {
    describe_responses: AtomicU64,
    manifest_responses: AtomicU64,
    manifest_fetches_completed: AtomicU64,
    request_payload_bytes: AtomicU64,
    response_payload_bytes: AtomicU64,
    manifest_fragment_bytes: AtomicU64,
}

/// Counters from actual native resource sends/replies, excluding TLS/envelope
/// overhead. They are not image-body counts or UI cache-hit labels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeMetadataUsage {
    pub describe_responses: u64,
    pub manifest_responses: u64,
    pub manifest_fetches_completed: u64,
    pub request_payload_bytes: u64,
    pub response_payload_bytes: u64,
    pub manifest_fragment_bytes: u64,
}

/// Bound to one actual native activity and one view. The catalogue may survive
/// same-owner reconnect, but neither it nor Weak<Core> establishes readability.
pub(crate) struct NativeAppearanceAuthority {
    core: Weak<Core>,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    source: CacheSourceIdentity,
    catalogue: Arc<AppearanceCatalogue>,
    view_generation: u64,
    closed: AtomicBool,
    metrics: NativeMetadataMetrics,
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(super) struct AppearanceActivity {
    pub source: CacheSourceIdentity,
    pub member_id: String,
    pub fence: CacheFence,
}

impl RemoteClient {
    pub(crate) fn native_appearance_authority(
        &self,
        selection: &SourceSelection,
        catalogue: Arc<AppearanceCatalogue>,
        view_generation: u64,
    ) -> Result<NativeAppearanceAuthority, CacheError> {
        if view_generation == 0 {
            return Err(CacheError::InvalidRead);
        }
        let _work = self.admit().map_err(local_error)?;
        let scope = self.selected_scope(selection).map_err(local_error)?;
        current_source(self, &scope)?;
        if catalogue.owner_id() != scope.material.identity.identity().person_id().as_str() {
            return Err(CacheError::OwnerChanged);
        }
        let session = self
            .authenticated_session_until(&scope, None, Some(Instant::now() + READ_DEADLINE))
            .map_err(client_error)?;
        self.check_transfer_session(&scope, &session)
            .map_err(local_error)?;
        let license = current_source(self, &scope)?;
        Ok(NativeAppearanceAuthority {
            core: Arc::downgrade(&self.core),
            scope,
            session,
            source: CacheSourceIdentity::from_native_license(&license)?,
            catalogue,
            view_generation,
            closed: AtomicBool::new(false),
            metrics: NativeMetadataMetrics::default(),
        })
    }
}

impl NativeAppearanceAuthority {
    /// This only retires a view's publication authority. It never invokes a
    /// cancel operation on an already accepted original Host transfer.
    pub(crate) fn close_view(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub(crate) fn storage_owner(&self) -> &str {
        self.catalogue.owner_id()
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(super) fn native_body_files(
        &self,
        trusted_config: crate::native_files::NativeFileConfig,
    ) -> Result<(crate::native_files::NativeCacheFiles, AppearanceActivity), CacheError> {
        let (client, _) = self.current()?;
        let files = client
            .native_cache_files(
                &SourceSelection {
                    scope_epoch: self.scope.epoch.clone(),
                    workspace_id: self.scope.workspace_id.clone(),
                    source_revision: self.scope.source_revision.clone(),
                },
                trusted_config,
            )
            .map_err(client_error)?;
        // A reauthentication/account switch during the factory cannot bind
        // the old metadata activity to the factory's newly captured session.
        self.current()?;
        Ok((
            files,
            AppearanceActivity {
                source: self.source.clone(),
                member_id: self
                    .session
                    .member_id
                    .clone()
                    .ok_or(CacheError::InvalidRead)?,
                fence: CacheFence {
                    scope_epoch: self.scope.epoch.clone(),
                    source_revision: self.scope.source_revision.clone(),
                    session_id: self.session.session_id.clone(),
                    policy_generation: self.session.policy_generation,
                    view_generation: self.view_generation,
                },
            },
        ))
    }

    pub(crate) fn usage(&self) -> NativeMetadataUsage {
        NativeMetadataUsage {
            describe_responses: self.metrics.describe_responses.load(Ordering::Relaxed),
            manifest_responses: self.metrics.manifest_responses.load(Ordering::Relaxed),
            manifest_fetches_completed: self
                .metrics
                .manifest_fetches_completed
                .load(Ordering::Relaxed),
            request_payload_bytes: self.metrics.request_payload_bytes.load(Ordering::Relaxed),
            response_payload_bytes: self.metrics.response_payload_bytes.load(Ordering::Relaxed),
            manifest_fragment_bytes: self.metrics.manifest_fragment_bytes.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn read(
        &self,
        target_member: &str,
        asset_id: &str,
    ) -> Result<NativeAppearanceRead, CacheError> {
        if !is_lower_hex(target_member, 32) || !is_lower_hex(asset_id, 32) {
            return Err(CacheError::InvalidRead);
        }
        let (client, _) = self.current()?;
        // One original admission spans this complete bounded metadata read.
        // Fragment sends do not recursively admit or add another wait queue.
        let _work = client.admit().map_err(local_error)?;
        let deadline = Instant::now() + READ_DEADLINE;
        let describe: AppearanceDescribe = serde_json::from_value(self.send(
            MetadataRead::Describe {
                member: target_member,
            },
            deadline,
        )?)
        .map_err(|_| CacheError::Integrity)?;
        describe.validate(target_member)?;
        let version = describe
            .content_version
            .as_deref()
            .ok_or(CacheError::Denied)?;
        let key = CatalogueKey {
            source: self.source.clone(),
            requesting_member: self
                .session
                .member_id
                .clone()
                .ok_or(CacheError::InvalidRead)?,
            target_member: target_member.into(),
            current_person: describe.person_id.clone(),
            publication_version: version.into(),
        };
        let assets = match self.catalogue.get(&key)? {
            Some(assets) => assets,
            None => {
                let mut assembler = ManifestAssembler::new(&describe)?;
                while !assembler.complete() {
                    let fragment: ManifestFragment = serde_json::from_value(self.send(
                        MetadataRead::Manifest {
                            member: target_member,
                            version,
                            offset: assembler.offset(),
                        },
                        deadline,
                    )?)
                    .map_err(|_| CacheError::Integrity)?;
                    let bytes = assembler.push(fragment)?;
                    count(&self.metrics.manifest_fragment_bytes, bytes as u64);
                }
                let assets = assembler.finish()?;
                self.current()?;
                count(&self.metrics.manifest_fetches_completed, 1);
                self.catalogue.insert(key, assets)?
            }
        };
        let asset = assets.asset(asset_id)?;
        let (_, license) = self.current()?;
        NativeAppearanceRead::from_verified_asset_fields(
            &license,
            &self.session,
            CacheFence {
                scope_epoch: self.scope.epoch.clone(),
                source_revision: self.scope.source_revision.clone(),
                session_id: self.session.session_id.clone(),
                policy_generation: self.session.policy_generation,
                view_generation: self.view_generation,
            },
            target_member,
            version,
            &asset.asset_id,
            asset.byte_length,
            &asset.sha256,
            unix_time_ms().map_err(local_error)?,
        )
    }

    fn current(&self) -> Result<(RemoteClient, ServerLicense), CacheError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CacheError::ContextChanged);
        }
        let client = RemoteClient {
            core: self.core.upgrade().ok_or(CacheError::ContextChanged)?,
        };
        client
            .check_transfer_session(&self.scope, &self.session)
            .map_err(local_error)?;
        let license = current_source(&client, &self.scope)?;
        if CacheSourceIdentity::from_native_license(&license)? != self.source
            || self.session.kind != RemoteAuthenticatedSessionKind::ServerMember
        {
            return Err(CacheError::ContextChanged);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(CacheError::ContextChanged);
        }
        Ok((client, license))
    }

    fn send(&self, read: MetadataRead<'_>, deadline: Instant) -> Result<Value, CacheError> {
        let (client, license) = self.current()?;
        let started = Instant::now();
        let result = (|| -> Result<Value, ClientError> {
            crate::authentication::check_network_deadline(Some(deadline))?;
            let request = read.request(&self.scope.workspace_id, &self.session, unix_time_ms()?)?;
            let (mut connection, pin) =
                client.checkout_with_pin_until(&self.scope, &self.session, Some(deadline))?;
            if pin.fingerprint().as_str() != license.claims.tls_certificate_sha256 {
                return Err("remote.request_context_changed".into());
            }
            self.current()
                .map_err(|error| ClientError::Local(error.code()))?;
            let wire = exchange_raw(
                &mut connection,
                &RemoteWireRequest::Session {
                    request: Box::new(request.clone()),
                },
                &random_hex::<16>()?,
            )?;
            count(
                &self.metrics.request_payload_bytes,
                serde_json::to_vec(&request.payload)
                    .map_err(|_| "remote.request_invalid")?
                    .len() as u64,
            );
            if let RemoteWireResponse::Failure { error } = &wire {
                if error.trace_id != request.trace.trace_id {
                    return Err("remote.response_binding_invalid".into());
                }
            }
            let data = session_response(&request, wire)?;
            let body: WorkspaceRemoteResourceResult =
                serde_json::from_value(data).map_err(|_| "remote.resource_response_invalid")?;
            body.validate()
                .map_err(|_| "remote.resource_response_invalid")?;
            if body.content_id != CONTENT_ID || body.operation != read.operation() {
                return Err("remote.resource_response_binding_invalid".into());
            }
            let (_, current_license) = self
                .current()
                .map_err(|error| ClientError::Local(error.code()))?;
            if pin.fingerprint().as_str() != current_license.claims.tls_certificate_sha256 {
                return Err("remote.request_context_changed".into());
            }
            crate::authentication::check_network_deadline(Some(deadline))?;
            client.publish_capability_success(&self.scope, &self.session)?;
            self.current()
                .map_err(|error| ClientError::Local(error.code()))?;
            count(
                &self.metrics.response_payload_bytes,
                serde_json::to_vec(&body.data)
                    .map_err(|_| "remote.resource_response_invalid")?
                    .len() as u64,
            );
            match read {
                MetadataRead::Describe { .. } => count(&self.metrics.describe_responses, 1),
                MetadataRead::Manifest { .. } => count(&self.metrics.manifest_responses, 1),
            }
            connection.finish_success();
            Ok(body.data)
        })();
        client.core.diagnostics.record(
            FeedbackStage::PixelRoom,
            result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        );
        result.map_err(client_error)
    }
}

impl CacheReadAuthority for NativeAppearanceAuthority {
    fn current_read(
        &self,
        expected: &NativeAppearanceRead,
    ) -> Result<NativeAppearanceRead, CacheError> {
        if expected.fence().scope_epoch != self.scope.epoch
            || expected.fence().source_revision != self.scope.source_revision
            || expected.fence().session_id != self.session.session_id
            || expected.fence().policy_generation != self.session.policy_generation
            || expected.fence().view_generation != self.view_generation
            || expected.source() != &self.source
            || Some(expected.member_id()) != self.session.member_id.as_deref()
        {
            return Err(CacheError::ContextChanged);
        }
        self.read(expected.target_member_id(), expected.asset_id())
    }
}

fn current_source(client: &RemoteClient, scope: &Scope) -> Result<ServerLicense, CacheError> {
    let inner = client
        .core
        .inner
        .lock()
        .map_err(|_| CacheError::StorageUnavailable)?;
    RemoteClient::check_locked(&inner, scope).map_err(local_error)?;
    let source = inner
        .sources
        .get(&scope.workspace_id)
        .ok_or(CacheError::ContextChanged)?;
    if source.status != ConnectionStatus::Connected {
        return Err(CacheError::Offline);
    }
    if !source.record.pixel_room_available() {
        return Err(CacheError::Denied);
    }
    Ok(source.record.license.clone())
}

#[derive(Clone, Copy)]
enum MetadataRead<'a> {
    Describe {
        member: &'a str,
    },
    Manifest {
        member: &'a str,
        version: &'a str,
        offset: usize,
    },
}

impl MetadataRead<'_> {
    fn operation(self) -> &'static str {
        match self {
            Self::Describe { .. } => DESCRIBE,
            Self::Manifest { .. } => MANIFEST_READ,
        }
    }

    fn request(
        self,
        workspace_id: &str,
        session: &RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
        session.validate().map_err(|_| "remote.session_invalid")?;
        if session.kind != RemoteAuthenticatedSessionKind::ServerMember
            || session.workspace_id != workspace_id
        {
            return Err("remote.request_context_changed");
        }
        if !session
            .granted_capabilities
            .iter()
            .any(|capability| capability == "pixel_room.read")
        {
            return Err("remote.capability_forbidden");
        }
        let arguments = match self {
            Self::Describe { member } => json!({"member_id": member}),
            Self::Manifest {
                member,
                version,
                offset,
            } => json!({"member_id": member, "content_version": version,
                "byte_offset": offset, "max_bytes": PART_BYTES, "known_version": null}),
        };
        let resource = WorkspaceRemoteResourceRequest {
            workspace_id: workspace_id.into(),
            content_id: CONTENT_ID.into(),
            operation: self.operation().into(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments,
        };
        resource.validate().map_err(|_| "remote.request_invalid")?;
        let request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
                .map_err(|_| "remote.trace_unavailable")?,
            request_id: random_hex::<16>()?,
            workspace_id: workspace_id.into(),
            scope: RemoteRequestScope::Session {
                session_id: session.session_id.clone(),
            },
            operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into(),
            effect: RemoteRequestEffect::ReadOnly,
            client_time_unix_ms: now,
            payload: serde_json::to_value(resource).map_err(|_| "remote.request_invalid")?,
            idempotency: None,
        };
        request.validate().map_err(|_| "remote.request_invalid")?;
        request
            .validate_wire_size()
            .map_err(|_| "remote.request_too_large")?;
        Ok(request)
    }
}

pub(super) fn client_error(error: ClientError) -> CacheError {
    local_error(error.code())
}

pub(super) fn local_error(code: &str) -> CacheError {
    match code {
        "remote.request_context_changed"
        | "client.identity_required"
        | "client.stopped"
        | "remote.session_invalid"
        | "remote.session_required"
        | "remote.session_expired"
        | "server.account_login_required" => CacheError::ContextChanged,
        "remote.capability_forbidden"
        | "remote.content_unavailable"
        | "server.membership_required"
        | "remote.resource_not_found"
        | "pixel_room.appearance_not_published"
        | "transfer.denied"
        | "transfer.revoked"
        | "transfer.expired" => CacheError::Denied,
        "client.source_disconnected"
        | "client.source_offline"
        | "remote.connection_failed"
        | "remote.port_closed_or_unreachable"
        | "remote.connection_timed_out"
        | "remote.name_resolution_failed"
        | "remote.request_timeout"
        | "remote.request_send_failed"
        | "remote.response_receive_failed" => CacheError::Offline,
        "remote.control_busy" => CacheError::Busy,
        "transfer.limited" | "client.cache_limited" => CacheError::Limited,
        "transfer.conflict" | "client.cache_owner_changed" => CacheError::OwnerChanged,
        "remote.response_binding_invalid"
        | "remote.resource_response_binding_invalid"
        | "remote.resource_response_invalid"
        | "transfer.integrity"
        | "client.cache_integrity" => CacheError::Integrity,
        "client.state_unavailable"
        | "transfer.storage_unavailable"
        | "client.cache_storage_unavailable" => CacheError::StorageUnavailable,
        "transfer.invalid" | "transfer.invalid_request" | "client.cache_read_invalid" => {
            CacheError::InvalidRead
        }
        "client.cache_manifest_invalid" => CacheError::InvalidManifest,
        _ => CacheError::OutcomeUnknown,
    }
}

fn count(counter: &AtomicU64, value: u64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(value))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION;

    fn session() -> RemoteAuthenticatedSession {
        RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "2".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("3".repeat(32)),
            workspace_id: "1".repeat(32),
            person_id: "4".repeat(64),
            device_id: "5".repeat(32),
            member_id: Some("6".repeat(32)),
            granted_capabilities: vec!["pixel_room.read".into()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 60_000,
            expires_at_unix_ms: 60_000,
        }
    }

    #[test]
    fn finite_metadata_requests_use_original_resource_reads_never_asset_body_or_mutation() {
        let session = session();
        for read in [
            MetadataRead::Describe {
                member: &"7".repeat(32),
            },
            MetadataRead::Manifest {
                member: &"7".repeat(32),
                version: &"8".repeat(64),
                offset: PART_BYTES,
            },
        ] {
            let request = read.request(&session.workspace_id, &session, 1).unwrap();
            assert_eq!(
                request.operation,
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION
            );
            assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
            assert!(request.idempotency.is_none());
            let resource: WorkspaceRemoteResourceRequest =
                serde_json::from_value(request.payload).unwrap();
            assert_eq!(resource.content_id, CONTENT_ID);
            assert!(matches!(
                resource.operation.as_str(),
                DESCRIBE | MANIFEST_READ
            ));
            assert!(resource.idempotency_key.is_none());
            if matches!(read, MetadataRead::Manifest { .. }) {
                assert_eq!(resource.arguments["max_bytes"], PART_BYTES);
                assert!(resource.arguments["known_version"].is_null());
            }
        }
        let mut denied = session;
        denied.granted_capabilities = vec!["workspace.read".into()];
        denied.validate().unwrap();
        assert_eq!(
            MetadataRead::Describe {
                member: &"7".repeat(32)
            }
            .request(&denied.workspace_id, &denied, 1)
            .err(),
            Some("remote.capability_forbidden")
        );
    }

    #[test]
    fn native_error_mapping_never_turns_owner_conflict_or_unknown_into_replacement_body() {
        assert_eq!(local_error("remote.control_busy"), CacheError::Busy);
        assert_eq!(local_error("transfer.invalid"), CacheError::InvalidRead);
        assert_eq!(local_error("transfer.conflict"), CacheError::OwnerChanged);
        assert_eq!(
            local_error("remote.mutation_effect_uncertain"),
            CacheError::OutcomeUnknown
        );
        assert_eq!(
            local_error("client.cache_manifest_invalid"),
            CacheError::InvalidManifest
        );
        assert_eq!(local_error("transfer.revoked"), CacheError::Denied);
        assert_eq!(
            local_error("client.source_disconnected"),
            CacheError::Offline
        );
    }
}
