//! Reuses the current native worker and authenticated-contact observations.
//! This read is not a reservation and cannot eliminate a later disconnect.
use super::*;
use yichen_server::{DirectAiReadiness, DirectAiTarget};

pub(crate) fn direct_ai_availability(
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
) -> Arc<dyn Fn(&DirectAiTarget) -> DirectAiReadiness + Send + Sync> {
    Arc::new(move |target| {
        if app.state::<DesktopIdentityState>().check_interconnect_scope(&scope).is_err() {
            return DirectAiReadiness::Unknown;
        }
        match target {
            DirectAiTarget::HostFramework => local_worker_readiness(&app, &scope),
            DirectAiTarget::NativeSoftware { source_ref }
                if source_ref.person_id == scope.native.owner_person_id
                    && source_ref.software_id == "beichen" =>
            {
                if source_ref.device_id == scope.native.device_id
                    && source_ref.source_workspace_id == scope.native.personal_workspace_id
                {
                    return local_worker_readiness(&app, &scope);
                }
                let runtime = app.state::<DesktopInterconnectState>();
                let context = runtime.inner.lock().ok().and_then(|inner| {
                    inner.personal.as_ref().filter(|listener| {
                        listener.context.host_scope.epoch == scope.epoch
                            && listener.context.workspace_id == scope.native.personal_workspace_id
                    }).map(|listener| listener.context.clone())
                });
                let connection = context.and_then(|context| {
                    context.pdi_presence.connection(&source_ref.device_id,
                        &source_ref.source_workspace_id, Instant::now())
                });
                observed_connection_readiness(connection.as_ref())
            }
            DirectAiTarget::NativeSoftware { .. } => DirectAiReadiness::Unknown,
            DirectAiTarget::GuestAi { connection, .. } => observed_connection_readiness(connection.as_ref()),
        }
    })
}

fn local_worker_readiness(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> DirectAiReadiness {
    // The existing passive reader preserves a busy current worker; it neither
    // activates a process nor probes its protocol for this send.
    runtime_readiness(app.state::<crate::beichen::DesktopBeichenState>()
        .ensure_person_ready(&scope.native.owner_person_id))
}

fn runtime_readiness(result: Result<(), &'static str>) -> DirectAiReadiness {
    match result {
        Ok(()) => DirectAiReadiness::Ready,
        Err("beichen.not_ready" | "beichen.identity_not_bound") => DirectAiReadiness::KnownOffline,
        Err(_) => DirectAiReadiness::Unknown,
    }
}

fn observed_connection_readiness(connection: Option<&PdiSourceConnectionObservationV1>) -> DirectAiReadiness {
    let Some(connection) = connection.filter(|connection| connection.validate().is_ok()) else {
        return DirectAiReadiness::Unknown;
    };
    match connection.connection_state {
        PdiSourceConnectionStateV1::Connected => DirectAiReadiness::Ready,
        PdiSourceConnectionStateV1::Disconnected => DirectAiReadiness::KnownOffline,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_native_readiness_refuses_only_a_known_unready_worker() {
        assert_eq!(runtime_readiness(Ok(())), DirectAiReadiness::Ready);
        assert_eq!(runtime_readiness(Err("beichen.not_ready")), DirectAiReadiness::KnownOffline);
        assert_eq!(runtime_readiness(Err("beichen.identity_not_bound")), DirectAiReadiness::KnownOffline);
        assert_eq!(runtime_readiness(Err("beichen.state_unavailable")), DirectAiReadiness::Unknown);
    }

    #[test]
    fn missing_or_invalid_contact_is_unknown_not_an_invented_offline_state() {
        assert_eq!(observed_connection_readiness(None), DirectAiReadiness::Unknown);
        let mut connection = PdiSourceConnectionObservationV1 {
            connection_state: PdiSourceConnectionStateV1::Connected,
            last_authenticated_contact_at_unix_ms: 1_000,
            connected_until_unix_ms: 1_000 + PDI_AUTHENTICATED_CONTACT_GRACE_MS,
            source_now_unix_ms: 1_050,
        };
        assert_eq!(observed_connection_readiness(Some(&connection)), DirectAiReadiness::Ready);
        connection.connection_state = PdiSourceConnectionStateV1::Disconnected;
        connection.source_now_unix_ms = connection.connected_until_unix_ms + 1;
        assert_eq!(observed_connection_readiness(Some(&connection)), DirectAiReadiness::KnownOffline);
        connection.source_now_unix_ms = 0;
        assert_eq!(observed_connection_readiness(Some(&connection)), DirectAiReadiness::Unknown);
    }
}
