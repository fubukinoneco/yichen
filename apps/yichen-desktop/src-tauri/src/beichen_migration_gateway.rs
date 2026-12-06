use super::*;
use crate::xingshi_migration_admission::{
    MIGRATION_REQUEST_SOURCE, MigrationHostScope, MigrationRuntimeBinding, MigrationTaskRequest,
};

pub(crate) trait XingshiMigrationHostGateway: Send + Sync {
    fn resolve_request_scope(
        &self,
        event_id: &str,
        source_adapter: &str,
        source_instance_id: &str,
        actor_external_id: &str,
        session_id: &str,
    ) -> Result<MigrationHostScope, &'static str>;

    fn bind_task(&self, authority: &NativeMigrationAuthority) -> Result<(), &'static str>;

    fn dispatch(
        &self,
        authority: &NativeMigrationAuthority,
        operation: &str,
        payload: Value,
    ) -> Result<Value, &'static str>;
}

/// Only the native connector route constructs this proof. No Deserialize or
/// model-selected identity/run fields can create it.
pub(crate) struct NativeMigrationAuthority {
    authority: ConnectorIngressHostAuthority,
    run_id: String,
}

impl NativeMigrationAuthority {
    pub fn event_id(&self) -> &str {
        &self.authority.event_id
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn scope(&self) -> Result<&MigrationHostScope, &'static str> {
        self.authority
            .migration_scope
            .as_ref()
            .ok_or("xingshi.migration.run_unbound")
    }
}

impl DesktopBeichenState {
    pub(crate) fn migration_target_request(
        &self, owner_person_id: &str, trace: &TraceContext, payload: Value,
        check: Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>,
    ) -> Result<Value, &'static str> {
        check()?;
        let binding=self.migration_runtime_binding(owner_person_id)?;
        let manager={
            let inner=self.inner.lock().map_err(|_|"beichen.state_unavailable")?;
            let active=inner.active.as_ref().filter(|active| !active.repair_mode
                && active.worker_generation==binding.worker_generation && active.identity_epoch==binding.identity_epoch)
                .ok_or("xingshi.migration.scope_changed")?;
            Arc::clone(&active.manager)
        };
        let proof=payload.get("proof").cloned().ok_or("xingshi.migration.request_invalid")?;
        let (submission,parent)={
            let mut owner=lock_beichen_manager_until(&manager,Instant::now()+Duration::from_secs(5),"xingshi.migration.beichen_busy")?;
            let request=owner.submit_library_request("beichen.xingshi.migration.target",trace.clone(),payload)
                .map_err(|_|"xingshi.migration.target_pending")?;
            let parent=owner.library_request_parent(&request).map_err(|_|"xingshi.migration.target_pending")?.to_owned();
            let native_check=Arc::clone(&check);
            if owner.register_conversation_host_request_handler(parent.clone(),move |request| {
                if request.operation!="xingshi.migration.target.check" || request.payload!=proof {
                    return Err("xingshi.migration.request_invalid".to_owned());
                }
                native_check().map_err(str::to_owned)?;
                Ok(json!({"allowed":true}))
            }).is_err() {
                owner.retire_library_request(request);
                return Err("xingshi.migration.target_pending");
            }
            (request,parent)
        };
        let result=wait_library_reply(&manager,&submission,Instant::now()+Duration::from_secs(175),&check);
        let cleanup=lock_beichen_manager_until(&manager,Instant::now()+Duration::from_secs(5),"xingshi.migration.beichen_busy")
            .map(|mut owner| { owner.retire_library_request(submission); owner.unregister_background_host_request_handler(&parent); });
        cleanup?;
        let result=result?;
        check()?;
        if self.migration_runtime_binding(owner_person_id)?!=binding { return Err("xingshi.migration.scope_changed"); }
        Ok(result)
    }

    pub(crate) fn capture_xingshi_migration_library(
        &self,
        owner_person_id: &str,
        trace: &TraceContext,
        payload: Value,
        proof: Value,
        check_scope: Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>,
    ) -> Result<Value, &'static str> {
        check_scope()?;
        let binding = self.migration_runtime_binding(owner_person_id)?;
        let manager = {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let active = inner.active.as_ref().filter(|active| {
                !active.repair_mode && active.worker_generation == binding.worker_generation
                    && active.identity_epoch == binding.identity_epoch
            }).ok_or("xingshi.migration.scope_changed")?;
            Arc::clone(&active.manager)
        };
        let source_kind = payload.get("source_kind").and_then(Value::as_str)
            .filter(|kind| matches!(*kind, "notebook_sqlite" | "m01_journal_sqlite"))
            .ok_or("xingshi.migration.source_invalid")?.to_owned();
        let ticket = proof.get("ticket").and_then(Value::as_str)
            .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("xingshi.migration.source_invalid")?;
        let (submission, parent) = {
            let mut owner = lock_beichen_manager_until(&manager, Instant::now() + Duration::from_secs(5), "xingshi.migration.beichen_busy")?;
            let request = owner.submit_library_request("beichen.xingshi.migration.library_capture", trace.clone(), payload)
                .map_err(|_| "xingshi.migration.library_capture_unresolved")?;
            let parent = owner.library_request_parent(&request).map_err(|_| "xingshi.migration.library_capture_unresolved")?.to_owned();
            let native_check = Arc::clone(&check_scope);
            let expected_proof = proof.clone();
            if owner.register_conversation_host_request_handler(parent.clone(), move |request| {
                if request.operation != "xingshi.migration.library_capture.check" || request.payload != expected_proof {
                    return Err("xingshi.migration.source_invalid".to_owned());
                }
                native_check().map_err(str::to_owned)?;
                Ok(json!({"allowed": true}))
            }).is_err() {
                owner.retire_library_request(request);
                return Err("xingshi.migration.library_capture_unresolved");
            }
            (request, parent)
        };
        let deadline = Instant::now() + Duration::from_secs(175);
        let result = (|| {
            let accepted = wait_library_reply(&manager, &submission, deadline, &check_scope)?;
            if accepted.get("accepted").and_then(Value::as_bool) != Some(true)
                || accepted.get("ticket").and_then(Value::as_str) != Some(ticket) {
                return Err("xingshi.migration.source_invalid");
            }
            loop {
                check_scope()?;
                if self.migration_runtime_binding(owner_person_id)? != binding {
                    return Err("xingshi.migration.scope_changed");
                }
                let status_request = {
                    let mut owner = lock_beichen_manager_until(&manager, deadline.min(Instant::now() + Duration::from_secs(5)), "xingshi.migration.beichen_busy")?;
                    owner.submit_library_request("beichen.xingshi.migration.library_capture.status", trace.clone(), proof.clone())
                        .map_err(|_| "xingshi.migration.library_capture_unresolved")?
                };
                let status = wait_library_reply(&manager, &status_request, deadline, &check_scope);
                if status.is_err() {
                    if let Ok(mut owner) = manager.try_lock() { owner.retire_library_request(status_request); }
                }
                let status = status?;
                if status.get("ticket").and_then(Value::as_str) != Some(ticket) {
                    return Err("xingshi.migration.source_invalid");
                }
                match status.get("state").and_then(Value::as_str) {
                    Some("captured") => return status.get("result").cloned().ok_or("xingshi.migration.source_invalid"),
                    Some("failed") => return Err("xingshi.migration.library_capture_unresolved"),
                    Some("capturing") => std::thread::sleep(Duration::from_millis(50)),
                    _ => return Err("xingshi.migration.source_invalid"),
                }
            }
        })();
        // Retirement/cancel affects this physical capture only. It neither
        // stops the source worker nor proves that SQLite closed; native finish
        // still requires the original exclusive same-entity handle.
        let cleanup = lock_beichen_manager_until(&manager, Instant::now() + Duration::from_secs(5),
            "xingshi.migration.library_capture_cleanup_unresolved").and_then(|mut owner| {
            owner.retire_library_request(submission);
            owner.unregister_background_host_request_handler(&parent);
            let mut cleanup = proof.clone();
            cleanup["action"] = json!(if result.is_ok() { "release" } else { "cancel" });
            let request = owner.submit_library_request("beichen.xingshi.migration.library_capture.status", trace.clone(), cleanup)
                .map_err(|_| "xingshi.migration.library_capture_cleanup_unresolved")?;
            owner.retire_library_request(request);
            Ok(())
        });
        let result = result?;
        cleanup?;
        check_scope()?;
        if self.migration_runtime_binding(owner_person_id)? != binding {
            return Err("xingshi.migration.scope_changed");
        }
        if result.get("captured").and_then(Value::as_bool) != Some(true)
            || result.get("source_kind").and_then(Value::as_str) != Some(source_kind.as_str())
            || !result.get("receipt").is_some_and(Value::is_object)
        { return Err("xingshi.migration.source_invalid"); }
        Ok(result)
    }

    pub(crate) fn attach_xingshi_migration_gateway(
        &self,
        gateway: Arc<dyn XingshiMigrationHostGateway>,
    ) -> Result<(), &'static str> {
        *self
            .xingshi_migration_gateway
            .lock()
            .map_err(|_| "beichen.state_unavailable")? = Some(gateway);
        Ok(())
    }

    pub(crate) fn migration_runtime_binding(
        &self,
        owner_person_id: &str,
    ) -> Result<MigrationRuntimeBinding, &'static str> {
        let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
        let owner = inner
            .desired_owner
            .as_ref()
            .ok_or("beichen.identity_not_bound")?;
        let active = inner
            .active
            .as_ref()
            .filter(|active| Self::active_matches_owner(active, owner) && !active.repair_mode)
            .ok_or("xingshi.migration.beichen_normal_start_required")?;
        if owner.person_id != owner_person_id
            || inner.lifecycle != DesktopBeichenLifecycle::NormalReady
        {
            return Err("xingshi.migration.scope_changed");
        }
        Ok(MigrationRuntimeBinding {
            owner_id: owner.person_id.clone(),
            identity_epoch: active.identity_epoch,
            worker_generation: active.worker_generation,
        })
    }

    pub(crate) fn submit_xingshi_migration_request(
        &self,
        trace: &TraceContext,
        request: &MigrationTaskRequest,
        cancellation: &AtomicBool,
    ) -> Result<Value, &'static str> {
        let (worker_generation, manager) = {
            let inner = self.inner.lock().map_err(|_| "beichen.state_unavailable")?;
            let owner = inner
                .desired_owner
                .as_ref()
                .ok_or("beichen.identity_not_bound")?;
            let active = inner
                .active
                .as_ref()
                .filter(|active| Self::active_matches_owner(active, owner) && !active.repair_mode)
                .ok_or("xingshi.migration.beichen_normal_start_required")?;
            if owner.person_id != request.actor_id {
                return Err("xingshi.migration.scope_changed");
            }
            (active.worker_generation, Arc::clone(&active.manager))
        };
        let mut manager = lock_beichen_manager_until(
            &manager,
            Instant::now() + Duration::from_secs(5),
            "xingshi.migration.beichen_busy",
        )?;
        if manager.readiness() != BeichenReadiness::RuntimeReady {
            return Err("xingshi.migration.beichen_normal_start_required");
        }
        let result = manager
            .execute_request_with_timeout(
                format!("xingshi-migration-{}", request.operation_id),
                MIGRATION_REQUEST_SOURCE.to_owned(),
                trace.clone(),
                serde_json::to_value(request).map_err(|_| "xingshi.migration.request_invalid")?,
                Duration::from_secs(30),
                cancellation,
                |_| {},
            )
            .map_err(|error| {
                #[cfg(test)]
                super::migration_fixture::report_admission_failure(&error, manager.readiness());
                let _ = error;
                "xingshi.migration.task_admission_unavailable"
            })?;
        drop(manager);
        if self
            .migration_runtime_binding(&request.actor_id)?
            .worker_generation
            != worker_generation
        {
            return Err("xingshi.migration.scope_changed");
        }
        Ok(result)
    }
}

fn wait_library_reply(
    manager: &Arc<Mutex<BeichenSidecarManager>>,
    request: &yichen_managed_sidecar::ManagedSidecarLibraryRequest,
    deadline: Instant,
    check_scope: &Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>,
) -> Result<Value, &'static str> {
    loop {
        check_scope()?;
        if Instant::now() >= deadline { return Err("xingshi.migration.capture_timeout"); }
        let result = {
            let mut owner = lock_beichen_manager_until(manager,
                deadline.min(Instant::now() + Duration::from_secs(5)), "xingshi.migration.beichen_busy")?;
            owner.poll_library_request(request).map_err(|_| "xingshi.migration.library_capture_unresolved")?
        };
        if let Some(result) = result { return Ok(result); }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_connector_ingress_with_migration(
    gateway: &Mutex<DesktopToolGateway>,
    granted_permissions: &Mutex<BTreeSet<String>>,
    visible_provider_modules: &Mutex<HashMap<String, BTreeSet<String>>>,
    authorities: &Mutex<HashMap<String, ConnectorIngressHostAuthority>>,
    current_desktop_outbound_scope: &Mutex<Option<TrustedDesktopRouteScope>>,
    cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    cognition_chain_diagnostics: &CognitionChainDiagnostics,
    formal_gateway: &Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
    migration_gateway: &Mutex<Option<Arc<dyn XingshiMigrationHostGateway>>>,
    desktop_outbound_sink: &Mutex<Option<DesktopOutboundSink>>,
    person_id: &str,
    current_owner_scope: Option<&ConnectorIngressOwnerScope>,
    registry_prompt: impl Fn() -> Option<CapabilityRegistryPromptProjection>,
    workbench_delivery_store_path: &Path,
    request: &yichen_contracts::SidecarHostRequest,
    before_read: Option<&ConnectorIngressBeforeRead<'_>>,
) -> Result<Value, &'static str> {
    let payload = request.payload.as_object();
    if request.operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION
        && payload
            .and_then(|value| value.get("source_instance_id"))
            .and_then(Value::as_str)
            == Some(MIGRATION_REQUEST_SOURCE)
    {
        let payload = payload
            .filter(|value| value.len() == 5)
            .ok_or("xingshi.migration.request_invalid")?;
        let event_id = connector_ingress_text(payload, "event_id", 128)?;
        let context = TrustedCognitionContext::new(
            connector_ingress_text(payload, "source_adapter", 128)?,
            connector_ingress_text(payload, "source_instance_id", 128)?,
            connector_ingress_text(payload, "actor_external_id", 256)?,
            connector_ingress_text(payload, "session_id", 256)?,
        );
        let migration = migration_gateway
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .clone()
            .ok_or("xingshi.migration.gateway_unavailable")?;
        let scope = migration.resolve_request_scope(
            &event_id,
            &context.source_adapter,
            &context.source_instance_id,
            &context.actor_external_id,
            &context.session_id,
        )?;
        if scope.owner_id != person_id {
            return Err("xingshi.migration.scope_mismatch");
        }
        let now = Instant::now();
        let trace = ipc::fresh_trace().map_err(|_| "beichen.clock_unavailable")?;
        let token = trace.trace_id.clone();
        let mut retained = authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?;
        retained.retain(|_, value| value.expires_at > now);
        if retained.len() >= MAX_CONNECTOR_INGRESS_HOST_AUTHORITIES {
            return Err("beichen.connector_ingress_authority_limit");
        }
        retained.insert(
            token.clone(),
            ConnectorIngressHostAuthority {
                event_id,
                run_id: None,
                trusted_context: context,
                workspace_id: scope.workspace_id.clone(),
                trusted_desktop_outbound_context: None,
                internal_notice_owner_scope: None,
                migration_scope: Some(scope.clone()),
                trace_id: trace.trace_id,
                expires_at: now + CONNECTOR_INGRESS_HOST_AUTHORITY_TTL,
            },
        );
        return Ok(json!({
            "authority_token": token,
            "expires_in_seconds": CONNECTOR_INGRESS_HOST_AUTHORITY_TTL.as_secs(),
            "host_scope": scope,
        }));
    }
    if request.operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION
        || request.operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION
    {
        let payload = payload.ok_or("beichen.connector_ingress_authority_invalid")?;
        let token = connector_ingress_text(payload, "authority_token", 128)?;
        let authority = authorities
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .get(&token)
            .filter(|value| value.expires_at > Instant::now())
            .cloned();
        let migration_operation = payload
            .get("operation")
            .and_then(Value::as_str)
            .is_some_and(|value| value.starts_with("xingshi.migration."));
        if migration_operation
            && authority
                .as_ref()
                .is_none_or(|value| value.migration_scope.is_none())
        {
            return Err("xingshi.migration.run_unbound");
        }
        if let Some(authority) = authority.filter(|value| value.migration_scope.is_some()) {
            let run_id = connector_ingress_text(payload, "run_id", 128)?;
            let proof = NativeMigrationAuthority { authority, run_id };
            if proof.scope()?.owner_id != person_id {
                return Err("xingshi.migration.scope_changed");
            }
            let migration = migration_gateway
                .lock()
                .map_err(|_| "beichen.state_unavailable")?
                .clone()
                .ok_or("xingshi.migration.gateway_unavailable")?;
            if request.operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION {
                if payload.len() != 3
                    || payload.get("event_id").and_then(Value::as_str) != Some(proof.event_id())
                    || proof
                        .authority
                        .run_id
                        .as_deref()
                        .is_some_and(|current| current != proof.run_id())
                {
                    return Err("beichen.connector_ingress_authority_scope_mismatch");
                }
                migration.bind_task(&proof)?;
            } else if migration_operation {
                if payload.len() != 4 || proof.authority.run_id.as_deref() != Some(proof.run_id()) {
                    return Err("xingshi.migration.run_unbound");
                }
                let operation = connector_ingress_text(payload, "operation", 192)?;
                let inner = payload
                    .get("payload")
                    .filter(|value| value.is_object())
                    .cloned()
                    .ok_or("xingshi.migration.request_invalid")?;
                return migration.dispatch(&proof, &operation, inner);
            }
        }
    }
    // All ordinary tools keep the existing route and authorization. Migration
    // authority never supplies a pretend desktop outbound conversation.
    dispatch_connector_ingress_host_gateway(
        gateway,
        granted_permissions,
        visible_provider_modules,
        authorities,
        current_desktop_outbound_scope,
        cognition_reader,
        cognition_chain_diagnostics,
        formal_gateway,
        desktop_outbound_sink,
        person_id,
        current_owner_scope,
        registry_prompt,
        workbench_delivery_store_path,
        request,
        before_read,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::SidecarHostRequest;

    struct RegisteredGateway {
        scope: MigrationHostScope,
        run: Mutex<Option<String>>,
        current: AtomicBool,
    }

    impl XingshiMigrationHostGateway for RegisteredGateway {
        fn resolve_request_scope(
            &self,
            event: &str,
            adapter: &str,
            instance: &str,
            actor: &str,
            session: &str,
        ) -> Result<MigrationHostScope, &'static str> {
            if !self.current.load(Ordering::SeqCst) {
                return Err("xingshi.migration.scope_changed");
            }
            if event != "evt_registered"
                || adapter != "beichen_internal"
                || instance != MIGRATION_REQUEST_SOURCE
                || actor != MIGRATION_REQUEST_SOURCE
                || session != self.scope.desktop_session_id
            {
                return Err("xingshi.migration.request_unregistered");
            }
            Ok(self.scope.clone())
        }

        fn bind_task(&self, authority: &NativeMigrationAuthority) -> Result<(), &'static str> {
            if !self.current.load(Ordering::SeqCst) || authority.scope()? != &self.scope {
                return Err("xingshi.migration.scope_changed");
            }
            let mut run = self.run.lock().unwrap();
            if run
                .as_deref()
                .is_some_and(|value| value != authority.run_id())
            {
                return Err("xingshi.migration.run_conflict");
            }
            *run = Some(authority.run_id().to_owned());
            Ok(())
        }

        fn dispatch(
            &self,
            authority: &NativeMigrationAuthority,
            _operation: &str,
            _payload: Value,
        ) -> Result<Value, &'static str> {
            if !self.current.load(Ordering::SeqCst) || authority.scope()? != &self.scope {
                return Err("xingshi.migration.scope_changed");
            }
            if self.run.lock().unwrap().as_deref() != Some(authority.run_id()) {
                return Err("xingshi.migration.run_unbound");
            }
            Ok(json!({"run_id": authority.run_id(), "completed": false}))
        }
    }

    struct Router {
        gateway: Mutex<DesktopToolGateway>,
        permissions: Mutex<BTreeSet<String>>,
        modules: Mutex<HashMap<String, BTreeSet<String>>>,
        authorities: Mutex<HashMap<String, ConnectorIngressHostAuthority>>,
        desktop: Mutex<Option<TrustedDesktopRouteScope>>,
        cognition: Mutex<Option<XingshiCognitionReaderBinding>>,
        diagnostics: CognitionChainDiagnostics,
        formal: Mutex<Option<Arc<dyn XingshiFormalHostGateway>>>,
        migration: Mutex<Option<Arc<dyn XingshiMigrationHostGateway>>>,
        outbound: Mutex<Option<DesktopOutboundSink>>,
        registered: Arc<RegisteredGateway>,
    }

    impl Router {
        fn new() -> Self {
            let registered = Arc::new(RegisteredGateway {
                scope: MigrationHostScope {
                    owner_id: "person-1".to_owned(),
                    principal_id: "principal-1".to_owned(),
                    workspace_id: "workspace-1".to_owned(),
                    desktop_session_id: "xingshi-migration:registered".to_owned(),
                    desktop_worker_generation: 1,
                },
                run: Mutex::new(None),
                current: AtomicBool::new(true),
            });
            Self {
                gateway: Mutex::new(DesktopToolGateway::new(
                    BoundedToolAudit::default(),
                    SystemToolClock,
                    EmptyTaskQueryPort,
                )),
                permissions: Mutex::new(BTreeSet::new()),
                modules: Mutex::new(HashMap::new()),
                authorities: Mutex::new(HashMap::new()),
                desktop: Mutex::new(None),
                cognition: Mutex::new(None),
                diagnostics: CognitionChainDiagnostics::default(),
                formal: Mutex::new(None),
                migration: Mutex::new(Some(registered.clone())),
                outbound: Mutex::new(None),
                registered,
            }
        }

        fn request(&self, operation: &str, payload: Value) -> Result<Value, &'static str> {
            dispatch_connector_ingress_with_migration(
                &self.gateway,
                &self.permissions,
                &self.modules,
                &self.authorities,
                &self.desktop,
                &self.cognition,
                &self.diagnostics,
                &self.formal,
                &self.migration,
                &self.outbound,
                "person-1",
                None,
                || None,
                Path::new("unused-migration-test-ledger.json"),
                &SidecarHostRequest {
                    protocol_version: 2,
                    parent_request_id: "parent-1".to_owned(),
                    gateway_request_id: "gateway-1".to_owned(),
                    operation: operation.to_owned(),
                    payload,
                },
                None,
            )
        }

        fn issue(&self, session: &str) -> Result<Value, &'static str> {
            self.request(
                CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
                json!({
                    "event_id": "evt_registered", "source_adapter": "beichen_internal",
                    "source_instance_id": MIGRATION_REQUEST_SOURCE,
                    "actor_external_id": MIGRATION_REQUEST_SOURCE, "session_id": session,
                }),
            )
        }

        fn bind(&self, token: &str, run: &str) -> Result<Value, &'static str> {
            self.request(
                CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
                json!({
                    "authority_token": token, "event_id": "evt_registered", "run_id": run,
                }),
            )
        }

        fn tool(&self, token: &str, run: &str, payload: Value) -> Result<Value, &'static str> {
            self.request(
                CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
                json!({
                    "authority_token": token, "run_id": run,
                    "operation": "xingshi.migration.status", "payload": payload,
                }),
            )
        }
    }

    #[test]
    fn native_migration_router_requires_real_bind_without_a_prior_chat() {
        let router = Router::new();
        assert!(router.desktop.lock().unwrap().is_none());
        let receipt = router.issue("xingshi-migration:registered").unwrap();
        let token = receipt["authority_token"].as_str().unwrap();
        assert_eq!(
            router.tool(token, "run-1", json!({})),
            Err("xingshi.migration.run_unbound")
        );
        router.bind(token, "run-1").unwrap();
        router.bind(token, "run-1").unwrap();
        assert_eq!(
            router.bind(token, "run-2"),
            Err("beichen.connector_ingress_authority_scope_mismatch")
        );
        assert_eq!(
            router.tool(token, "run-2", json!({})),
            Err("xingshi.migration.run_unbound")
        );
        let actual = router
            .tool(
                token,
                "run-1",
                json!({
                    "run_id": "run-2", "event_id": "evt_forged", "owner_id": "remote-owner",
                }),
            )
            .unwrap();
        assert_eq!(actual["run_id"], "run-1");
        assert_eq!(actual["completed"], false);
        router.registered.current.store(false, Ordering::SeqCst);
        assert_eq!(
            router.tool(token, "run-1", json!({})),
            Err("xingshi.migration.scope_changed")
        );
    }

    #[test]
    fn copied_internal_metadata_and_unknown_authority_do_not_create_migration_rights() {
        let router = Router::new();
        assert_eq!(
            router.issue("copied-internal-session"),
            Err("xingshi.migration.request_unregistered")
        );
        assert_eq!(
            router.tool(
                "model-supplied-token",
                "run-1",
                json!({
                    "source_instance_id": MIGRATION_REQUEST_SOURCE,
                    "event_id": "evt_registered", "session_id": "xingshi-migration:registered",
                })
            ),
            Err("xingshi.migration.run_unbound")
        );
        assert!(router.authorities.lock().unwrap().is_empty());
    }
}
