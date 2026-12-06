use super::*;
use crate::xingshi_migration_workspace::check_candidate_workspace;

impl MigrationRuntime {
    fn target_call(&self, app: &AppHandle, context: &OperationContext, operation: &RegisteredMigrationOperation,
        action: &str, arguments: Value,
        check: Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>) -> Result<Value,&'static str> {
        Self::target_owner_call(app,&context.scope,&operation.request.operation_id,operation.run_id.as_deref(),
            &operation.request.captured_scope_sha256,action,arguments,check)
    }

    fn target_owner_call(app: &AppHandle, scope: &AuthenticatedInterconnectScope, operation_id: &str,
        run_id: Option<&str>, captured_scope_sha256: &str, action: &str, arguments: Value,
        check: Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>) -> Result<Value,&'static str> {
        let proof=json!({"operation_id":operation_id,"run_id":run_id,
            "captured_scope_sha256":captured_scope_sha256,
            "request_sha256":migration_target_request_sha256(action,&arguments)?});
        app.state::<DesktopBeichenState>().migration_target_request(&scope.native.owner_person_id,&ipc::fresh_trace()?,
            json!({"proof":proof,"action":action,"arguments":arguments}),check)
    }

    fn native_scope_check(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Arc<dyn Fn()->Result<(),&'static str>+Send+Sync> {
        let app=app.clone(); let scope=scope.clone();
        Arc::new(move || app.state::<DesktopIdentityState>().check_interconnect_scope(&scope))
    }

    pub(super) fn project_cold_import_continuation(app:&AppHandle,scope:&AuthenticatedInterconnectScope,
        operation:&MigrationLedgerOperation,mut status:Value)->Result<Value,&'static str> {
        if operation.request["kind"]!="import" || status["completed"]==true || status["phase"]=="quarantined" {return Ok(status);}
        if status["candidate"].is_object() {
            let candidate:MigrationMemoryCandidate=serde_json::from_value(status["candidate"].clone()).map_err(|_|"xingshi.migration.candidate_required")?;
            if candidate.operation_id!=operation.operation_id || candidate.owner_person_id!=scope.native.owner_person_id
                || candidate.captured_scope_sha256!=operation.captured_scope_sha256 {return Err("xingshi.migration.candidate_changed");}
            check_candidate_workspace(&candidate,scope)?;
            let observed=Self::target_owner_call(app,scope,&operation.operation_id,operation.run_id.as_deref(),
                &operation.captured_scope_sha256,"receipt",json!({"candidate_sha256":candidate.sha256()?}),Self::native_scope_check(app,scope));
            match observed {
                Ok(actual) if actual["receipt"]["completion_receipt"].is_object()=> {
                    status["phase"]=json!("pending_continuation");status["original_completion_committed"]=json!(true);
                    return Ok(status);
                }
                Ok(actual) if original_receipt_proves_no_completion(&actual)=> {}
                _=> {
                    status["phase"]=json!("uncertain");status["continuation_code"]=json!("xingshi.migration.target_pending");
                    return Ok(status);
                }
            }
        }
        status["cold_remainder_hold"]=json!(true);
        status["continuation_code"]=json!("xingshi.migration.cold_remainder_requires_confirmation");
        Ok(status)
    }

    fn prepare_target_material(&self, app:&AppHandle,context:&OperationContext,operation:&RegisteredMigrationOperation,
        material:&PreparedMaterial<OperationPrivateFile>,package_id:&str,kind:&str,prepared_at:u64,
        check:Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>)->Result<Value,&'static str> {
        self.target_call(app,context,operation,"begin",json!({"package_id":package_id,"workspace_id":operation.request.workspace_id,
            "prepared_at_unix_ms":prepared_at,"maximum_bytes":material.descriptor.bytes,
            "material_sha256":material.descriptor.sha256,"material_kind":kind}),Arc::clone(&check))?;
        let mut reader=material.reader.clone(); reader.rewind().map_err(|_|"xingshi.migration.io_failed")?;
        let mut buffer=zeroize::Zeroizing::new([0u8;65_536]); let mut offset=0;
        while offset<material.descriptor.bytes {
            check()?;
            let count=(material.descriptor.bytes-offset).min(65_536) as usize;
            reader.read_exact(&mut buffer[..count]).map_err(|_|"xingshi.migration.io_failed")?;
            self.target_call(app,context,operation,"chunk",json!({"offset":offset,"content_hex":hex::encode(&buffer[..count])}),Arc::clone(&check))?;
            offset+=count as u64;
        }
        self.target_call(app,context,operation,if kind=="persona_static" {"finish_persona"} else {"finish"},json!({}),check)
    }

    fn prepare_required_persona(&self,app:&AppHandle,context:&OperationContext,operation:&RegisteredMigrationOperation,
        draft:&MigrationDraft,check:Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>)->Result<(),&'static str> {
        let persisted=context.ledger.operation(&operation.request.operation_id,&context.scope.native.personal_workspace_id,
            &context.scope.native.owner_person_id,&context.scope.native.native_principal_id,&context.scope.native.device_id)?
            .ok_or("xingshi.migration.request_unregistered")?;
        let required=&persisted.state["import_requirements"];
        if required["persona_required"]!=true || persisted.state["import_persona"].is_object() {return Ok(());}
        let material=draft.materials.iter().find(|material|required["persona_material_id"]==material.descriptor.material_id
            && required["persona_material_sha256"]==material.descriptor.sha256).ok_or("xingshi.migration.persona_material_changed")?;
        let package_id=draft.imported.as_ref().ok_or("xingshi.migration.operation_unknown")?.package_id.as_str();
        let prepared=self.prepare_target_material(app,context,operation,material,package_id,"persona_static",ipc::unix_time_ms()?,Arc::clone(&check))?;
        let frozen:crate::beichen::GovernanceContentFreezeResult=serde_json::from_value(prepared["frozen"].clone())
            .map_err(|_|"xingshi.migration.persona_candidate_invalid")?;
        let actor=crate::governance_credentials::authenticated_core_admin_person_id(&app.state::<DesktopIdentityState>(),&app.state::<DesktopPostgresState>())
            .map_err(|_|"xingshi.migration.local_core_required")?;
        let governance=app.state::<DesktopPostgresState>().governance().map_err(|_|"xingshi.migration.persona_owner_unavailable")?;
        check()?;
        let mut binding=json!({"material_id":material.descriptor.material_id,"material_sha256":material.descriptor.sha256,
            "frozen":prepared["frozen"],"target_static_sha256":prepared["target_static_sha256"],"proposal_creation_attempted":true});
        // Persist intent first. An unknown proposal creation is not replayed;
        // normal governance must identify the original proposal before binding.
        context.ledger.record_import_owner_state(&operation.request.operation_id,&operation.request.captured_scope_sha256,"import_persona",&binding)?;
        check()?;
        let proposal=governance.create_governance_proposal(&yichen_xingshi_runtime::CreateGovernanceProposalRequest {
            kind:yichen_xingshi_runtime::GovernanceProposalKind::PersonaUpdate,
            reason:format!("Required Persona for migration {}",operation.request.operation_id),
            candidate_ref:frozen.candidate_ref,candidate_sha256:frozen.candidate_sha256,
            candidate_byte_length:frozen.candidate_byte_length,base_revision:frozen.base_revision,
            target_person_id:None,target_identity_person_id:None,desired_beichen_core_enabled:None,
            removal_destination_group_id:None,requested_by_person_id:Some(actor),
        }).map_err(|_|"xingshi.migration.persona_proposal_pending")?;
        binding["proposal_id"]=json!(proposal.proposal_id);
        context.ledger.record_import_owner_state(&operation.request.operation_id,&operation.request.captured_scope_sha256,"import_persona",&binding)
    }

    fn read_target_page(app:&AppHandle,scope:&AuthenticatedInterconnectScope,operation:&str,run:Option<&str>,scope_sha:&str,
        cursor:u64,check:Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>)->Result<Value,&'static str> {
        let page=Self::target_owner_call(app,scope,operation,run,scope_sha,"read_page",json!({"cursor":cursor}),Arc::clone(&check))?;
        let mut hydrated=crate::xingshi_formal::hydrate_migration_memory_source_page(
            json!({"schema_version":1,"source":"m01_experience_journal","page":page}),cursor,|request| {
                Self::target_owner_call(app,scope,operation,run,scope_sha,"read_fragment",request.clone(),Arc::clone(&check))
            })?;
        Ok(hydrated["page"].take())
    }

    pub(super) fn project_import_required_owners(app:&AppHandle,scope:&AuthenticatedInterconnectScope,
        ledger:&PostgresXingshiMigrationStore,operation:&MigrationLedgerOperation,mut status:Value)->Result<Value,&'static str> {
        if operation.request["kind"]!="import" {return Ok(status);}
        let memory_completed=status["completed"]==true;
        status["memory_completed"]=json!(memory_completed);
        status["memory_receipt"]=status["receipt"].clone();
        status["cross_store_atomic"]=json!(false);
        let required=&operation.state["import_requirements"];
        if let Some(candidate)=status.get("candidate").filter(|value|value.is_object())
            .or(operation.state["imported"].get("candidate").filter(|value|value.is_object())) {
            if required.is_object() && (candidate["package_id"]!=required["package_id"]
                || candidate["inventory_sha256"]!=required["inventory_sha256"]) {
                return Err("xingshi.migration.required_owner_changed");
            }
        }
        let mut persona=json!({"required":required["persona_required"],"completed":false,"state":"required_inventory_unknown"});
        let mut persona_completed=false;
        if required["schema_version"]==1 && required["persona_required"]==false {
            persona=json!({"required":false,"completed":true,"state":"not_in_package"});
            persona_completed=true;
        } else if required["schema_version"]==1 && required["persona_required"]==true {
            persona=json!({"required":true,"completed":false,"state":"awaiting_preparation",
                "source_material_id":required["persona_material_id"],"source_material_sha256":required["persona_material_sha256"]});
            if operation.state["import_persona_pending"].is_object() {
                persona["failure_code"]=operation.state["import_persona_pending"]["error_code"].clone();
                persona["state"]=json!("blocked");
            }
            if let Some(binding)=operation.state.get("import_persona").filter(|value|value.is_object()) {
                if binding["material_id"]!=required["persona_material_id"] || binding["material_sha256"]!=required["persona_material_sha256"] {
                    return Err("xingshi.migration.required_owner_changed");
                }
                persona["base_revision"]=binding["frozen"]["base_revision"].clone();
                persona["target_static_sha256"]=binding["target_static_sha256"].clone();
                if let Some(proposal_id)=binding["proposal_id"].as_str() {
                    persona["proposal_id"]=json!(proposal_id);
                    persona["state"]=json!("awaiting_governance");
                    let observed=(|| -> Result<(),&'static str> {
                    if let Some(original_receipt)=binding["readback"]["owner_receipt_sha256"].as_str()
                        && verified_persona_readback(binding,original_receipt) {
                        // A confirmed historical fact does not depend on the
                        // current Persona or another live governance read.
                        persona["state"]=json!("confirmed");persona["readback"]=binding["readback"].clone();
                        persona_completed=true;
                        return Ok(());
                    }
                    let governance=app.state::<DesktopPostgresState>().governance()?;
                    let proposal=governance.governance_proposal(proposal_id).map_err(memory_error)?;
                    if proposal.kind!=yichen_xingshi_runtime::GovernanceProposalKind::PersonaUpdate
                        || binding["frozen"]["candidate_ref"]!=proposal.candidate_ref
                        || binding["frozen"]["candidate_sha256"]!=proposal.candidate_sha256
                        || binding["frozen"]["candidate_byte_length"].as_u64()!=Some(proposal.candidate_byte_length)
                        || binding["frozen"]["base_revision"]!=proposal.base_revision {
                        return Err("xingshi.migration.persona_proposal_changed");
                    }
                    persona["governance_state"]=serde_json::to_value(proposal.state).map_err(|_|"xingshi.migration.state_invalid")?;
                    if let Some(receipt)=governance.content_apply_receipt(proposal_id).map_err(memory_error)? {
                        if receipt.candidate_sha256!=proposal.candidate_sha256 || receipt.governance_revision!=proposal.governance_revision {
                            return Err("xingshi.migration.persona_receipt_changed");
                        }
                        persona["apply_receipt"]=serde_json::to_value(&receipt).map_err(|_|"xingshi.migration.state_invalid")?;
                        if !receipt.applied {
                            persona["state"]=json!("apply_failed"); persona["failure_code"]=json!(receipt.failure_code);
                        } else {
                            let command=yichen_xingshi_runtime::GovernanceApplyCommand {proposal_id:proposal.proposal_id,
                                kind:proposal.kind,candidate_ref:proposal.candidate_ref,candidate_sha256:proposal.candidate_sha256,
                                candidate_byte_length:proposal.candidate_byte_length,base_revision:proposal.base_revision,
                                governance_revision:proposal.governance_revision};
                            let readback=Self::target_owner_call(app,scope,&operation.operation_id,operation.run_id.as_deref(),
                                &operation.captured_scope_sha256,"persona_readback",json!({"command":command,
                                    "owner_receipt_sha256":receipt.owner_receipt_sha256,"target_static_sha256":binding["target_static_sha256"]}),
                                Self::native_scope_check(app,scope));
                            match readback {
                                Ok(mut readback) if readback["matched"]==true && readback["owner_revision"]==binding["target_static_sha256"]
                                    && readback["owner_receipt_sha256"]==receipt.owner_receipt_sha256 && readback["proposal_id"]==proposal_id=> {
                                    readback["confirmed_at_unix_ms"]=json!(ipc::unix_time_ms()?);
                                    let mut confirmed=binding.clone(); confirmed["readback"]=readback.clone();
                                    ledger.record_import_owner_state(&operation.operation_id,&operation.captured_scope_sha256,"import_persona",&confirmed)?;
                                    persona["state"]=json!("confirmed"); persona["readback"]=readback; persona_completed=true;
                                }
                                Ok(_)=>{persona["state"]=json!("readback_conflict");persona["failure_code"]=json!("xingshi.migration.persona_readback_conflict");}
                                Err(error)=>{persona["state"]=json!("pending_readback");persona["failure_code"]=json!(error);}
                            }
                        }
                    }
                    Ok(())
                    })();
                    if let Err(error)=observed {
                        persona_completed=false;
                        persona["state"]=json!("pending_original_owner");persona["failure_code"]=json!(error);
                    }
                } else {
                    persona["state"]=json!("original_proposal_binding_pending");
                    persona["failure_code"]=json!("xingshi.migration.persona_proposal_pending");
                }
            }
        }
        Ok(project_required_completion(status,persona,memory_completed,persona_completed))
    }

    pub(super) fn prepare_memory(&self, app: &AppHandle, context: &OperationContext, operation: &RegisteredMigrationOperation,
        draft: &mut MigrationDraft, material_id: &str) -> Result<Value,&'static str> {
        let imported=draft.imported.as_ref().ok_or("xingshi.migration.operation_unknown")?;
        if imported.candidate.is_some() { return Err("xingshi.migration.inventory_changed"); }
        let material=draft.materials.iter().find(|material|material.descriptor.material_id==material_id)
            .ok_or("xingshi.migration.material_unavailable")?;
        let app_check=app.clone(); let operation_id=operation.request.operation_id.clone();
        let run_id=operation.run_id.clone().ok_or("xingshi.migration.run_unbound")?;
        let check:Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>=Arc::new(move || app_check.state::<crate::xingshi_migration::DesktopXingshiMigrationState>().runtime
            .check(&app_check,&operation_id,&run_id,false).map(|_|()));
        if let Err(error)=self.prepare_required_persona(app,context,operation,draft,Arc::clone(&check)) {
            let persisted=context.ledger.operation(&operation.request.operation_id,&context.scope.native.personal_workspace_id,
                &context.scope.native.owner_person_id,&context.scope.native.native_principal_id,&context.scope.native.device_id)?
                .ok_or("xingshi.migration.request_unregistered")?;
            if persisted.state["import_requirements"]["persona_required"]==true {
                context.ledger.record_import_owner_state(&operation.request.operation_id,&operation.request.captured_scope_sha256,
                    "import_persona_pending",&json!({"material_id":persisted.state["import_requirements"]["persona_material_id"],
                        "material_sha256":persisted.state["import_requirements"]["persona_material_sha256"],"error_code":error}))?;
            } else {return Err(error);}
        }
        let persisted=context.ledger.operation(&operation.request.operation_id,&context.scope.native.personal_workspace_id,
            &context.scope.native.owner_person_id,&context.scope.native.native_principal_id,&context.scope.native.device_id)?
            .ok_or("xingshi.migration.request_unregistered")?;
        let prepared_at=persisted.state["import_memory_preparation"]["prepared_at_unix_ms"].as_u64().unwrap_or(ipc::unix_time_ms()?);
        context.ledger.record_import_owner_state(&operation.request.operation_id,&operation.request.captured_scope_sha256,
            "import_memory_preparation",&json!({"material_id":material.descriptor.material_id,"material_sha256":material.descriptor.sha256,
                "prepared_at_unix_ms":prepared_at}))?;
        self.target_call(app,context,operation,"discard_preparation",json!({}),Arc::clone(&check))?;
        let prepared=self.prepare_target_material(app,context,operation,material,&imported.package_id,"m01_journal_sqlite",prepared_at,check)?;
        let version=context.memory.migration_memory_target_version(context.scope.profile.workspace_database_key()).map_err(memory_error)?;
        let candidate=MigrationMemoryCandidate { operation_id:operation.request.operation_id.clone(),package_id:imported.package_id.clone(),
            inventory_sha256:imported.inventory_sha256.clone(),workspace_id:operation.request.workspace_id.clone(),
            database_workspace_id: Some(context.scope.profile.workspace_database_key().to_owned()),
            owner_person_id:context.scope.native.owner_person_id.clone(),
            actor_person_id:crate::governance_credentials::authenticated_core_admin_person_id(&app.state::<DesktopIdentityState>(),&app.state::<DesktopPostgresState>())
                .map_err(|_|"xingshi.migration.local_core_required")?,
            captured_scope_sha256:operation.request.captured_scope_sha256.clone(),candidate_revision:operation.revision+1,
            target_history_scope:"active_generation_until_cutover".to_owned(),expected_target_generation:version.generation,
            expected_target_history_sha256:version.sha256,imported_history_sha256:prepared.get("imported_history_sha256").and_then(Value::as_str)
                .ok_or("xingshi.migration.target_adapter_required")?.to_owned() };
        candidate.sha256()?;
        let completion:FormalMemoryM01PageEntry=serde_json::from_value(prepared.get("completion").cloned().ok_or("xingshi.migration.target_adapter_required")?)
            .map_err(|_|"xingshi.migration.target_adapter_required")?;
        let imported=draft.imported.as_mut().ok_or("xingshi.migration.state_invalid")?;
        imported.source_count=prepared.get("source_count").and_then(Value::as_u64).ok_or("xingshi.migration.target_adapter_required")?;
        imported.pages=serde_json::from_value(prepared["pages"].clone()).map_err(|_|"xingshi.migration.target_adapter_required")?;
        imported.candidate=Some(candidate.clone()); imported.completion=Some(completion);
        let revision=self.mutate_revision(app,context,operation,draft)?;
        self.registry.lock().map_err(|_|"xingshi.migration.state_unavailable")?.operations.get_mut(&operation.request.operation_id)
            .ok_or("xingshi.migration.state_invalid")?.phase=MigrationOperationPhase::AwaitingConfirmation;
        Ok(json!({"candidate":candidate,"candidate_sha256":candidate.sha256()?,"revision":revision,"completed":false,
            "phase":"awaiting_confirmation","target_scope":"active_generation_until_cutover","source_unchanged":true}))
    }

    pub fn confirm_import(&self, app: &AppHandle, operation_id: &str, expected_candidate_sha256: &str, password: String) -> Result<Value,String> {
        let context=match self.context(operation_id) {
            Ok(context)=>context,
            Err("xingshi.migration.request_unregistered")=>return self.resume_import_receipt(app,operation_id,expected_candidate_sha256).map_err(str::to_owned),
            Err(error)=>return Err(error.to_owned()),
        };
        let operation=self.operation(operation_id).map_err(str::to_owned)?;
        let mut guard=self.take_draft(&context).map_err(str::to_owned)?;
        let draft=guard.draft.as_mut().ok_or("xingshi.migration.state_invalid")?;
        let imported=draft.imported.as_ref().ok_or("xingshi.migration.operation_unknown")?;
        let candidate=imported.candidate.clone().ok_or("xingshi.migration.candidate_required")?;
        if candidate.sha256().map_err(str::to_owned)?!=expected_candidate_sha256 { return Err("xingshi.migration.candidate_changed".to_owned()); }
        check_candidate_workspace(&candidate, &context.scope).map_err(str::to_owned)?;
        let completion=imported.completion.clone().ok_or("xingshi.migration.candidate_required")?;
        let source_count=imported.source_count; let pages=imported.pages.clone();
        let scope_check=Self::native_scope_check(app,&context.scope);
        scope_check().map_err(str::to_owned)?;
        let actual=self.target_call(app,&context,&operation,"receipt",json!({"candidate_sha256":candidate.sha256().map_err(str::to_owned)?}),Arc::clone(&scope_check)).map_err(str::to_owned)?;
        if actual["receipt"]["completion_receipt"].is_object() {
            return self.finish_import(app,&context,&operation,&candidate,actual["receipt"]["completion_receipt"].clone(),scope_check).map_err(str::to_owned);
        }
        let staged_count=if actual["receipt"].is_null() {0} else {
            if actual["receipt"]["candidate_sha256"]!=candidate.sha256().map_err(str::to_owned)?
                || actual["receipt"]["source_count"].as_u64()!=Some(source_count) {
                return Err("xingshi.migration.target_changed".to_owned());
            }
            let count=actual["receipt"]["staged_count"].as_u64().filter(|count|*count<=source_count)
                .ok_or("xingshi.migration.target_changed")?;
            if count!=0 && !pages.iter().any(|(_,end)|*end==count) {
                return Err("xingshi.migration.target_changed".to_owned());
            }
            count
        };
        operation.check_scope(&current_scope(app,&context.scope).map_err(str::to_owned)?,ipc::unix_time_ms().map_err(str::to_owned)?).map_err(str::to_owned)?;
        if context.memory.migration_memory_target_version(&candidate.formal_workspace_id()).map_err(|e|memory_error(e).to_owned())?.sha256!=candidate.expected_target_history_sha256 {
            return Err("xingshi.migration.target_changed".to_owned());
        }
        let authority=crate::governance_credentials::issue_migration_memory_replace_reauth(&app.state::<DesktopIdentityState>(),&app.state::<DesktopPostgresState>(),
            &candidate,&candidate.captured_scope_sha256,password,ipc::unix_time_ms().map_err(str::to_owned)?)?;
        let app_check=app.clone(); let candidate_check=candidate.clone(); let receipt_check=authority.clone(); let scope=context.scope.clone();
        let check:Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>=Arc::new(move || {
            app_check.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
            crate::governance_credentials::validate_migration_memory_replace_reauth(&app_check.state::<DesktopIdentityState>(),&app_check.state::<DesktopPostgresState>(),
                &candidate_check,&receipt_check,&candidate_check.captured_scope_sha256,ipc::unix_time_ms()?)
                .map_err(|_|"xingshi.migration.memory_authorization_invalid")?;
            let state=app_check.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
            let runtime=&state.runtime;
            let context=runtime.context(&candidate_check.operation_id)?;
            let version=context.memory.migration_memory_target_version(&candidate_check.formal_workspace_id()).map_err(memory_error)?;
            if version.sha256!=candidate_check.expected_target_history_sha256 { return Err("xingshi.migration.target_changed"); }
            runtime.operation(&candidate_check.operation_id)?.check_scope(&current_scope(&app_check,&scope)?,ipc::unix_time_ms()?)
        });
        let effect=(|| -> Result<Value,&'static str> {
            check()?;
            context.memory.prepare_migration_memory(&candidate,&authority,&candidate.captured_scope_sha256,authority.credential_revision,source_count,&completion,ipc::unix_time_ms()?).map_err(memory_error)?;
            for offset in (0..source_count).step_by(64) {
                let value=self.target_call(app,&context,&operation,"bindings",json!({"offset":offset}),Arc::clone(&check))?;
                let sources:Vec<MigrationMemorySourceBinding>=serde_json::from_value(value["bindings"].clone()).map_err(|_|"xingshi.migration.target_adapter_required")?;
                context.memory.stage_migration_memory_sources(&candidate,&authority,&candidate.captured_scope_sha256,authority.credential_revision,ipc::unix_time_ms()?,&sources).map_err(memory_error)?;
            }
            for (index,(start,end)) in pages.iter().enumerate() {
                let last=index+1==pages.len();
                if !last && *end<=staged_count {continue;}
                if !last && *start<staged_count {return Err("xingshi.migration.target_changed");}
                if last { context.memory.begin_migration_memory_handover(&candidate,&authority,&candidate.captured_scope_sha256,authority.credential_revision,ipc::unix_time_ms()?).map_err(memory_error)?; }
                let actual=self.target_call(app,&context,&operation,"append",json!({"offset":start,"end":end,"complete":last,"candidate_sha256":candidate.sha256()?}),Arc::clone(&check))?;
                if last { return self.finish_import(app,&context,&operation,&candidate,actual["completion_receipt"].clone(),Arc::clone(&scope_check)); }
            }
            Err("xingshi.migration.target_pending")
        })();
        match effect {
            Ok(result)=>Ok(result),
            Err(error)=>{
                // A timeout is an unknown effect. Only original M01 lookup can prove absence or resume the same receipt.
                let actual=self.target_call(app,&context,&operation,"receipt",json!({"candidate_sha256":candidate.sha256().map_err(str::to_owned)?}),Arc::clone(&scope_check));
                if let Ok(actual)=actual {
                    if actual["receipt"]["completion_receipt"].is_object() {
                        return self.finish_import(app,&context,&operation,&candidate,actual["receipt"]["completion_receipt"].clone(),scope_check).map_err(str::to_owned);
                    }
                    if original_receipt_proves_no_completion(&actual)
                        && let Some(status)=context.memory.migration_memory_status(&candidate.formal_workspace_id(),&candidate.operation_id).map_err(|e|memory_error(e).to_owned())?
                        && status["status"]=="handover_pending" {
                        context.memory.restore_migration_memory_entrypoint_before_commit(&candidate).map_err(|e|memory_error(e).to_owned())?;
                    }
                }
                Err(error.to_owned())
            }
        }
    }

    fn finish_import(&self, app: &AppHandle, context: &OperationContext, operation: &RegisteredMigrationOperation,
        candidate: &MigrationMemoryCandidate, actual_receipt: Value,
        scope_check: Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>) -> Result<Value,&'static str> {
        let mut read_page=|cursor| Self::read_target_page(app,&context.scope,&operation.request.operation_id,
            operation.run_id.as_deref(),&operation.request.captured_scope_sha256,cursor,Arc::clone(&scope_check));
        let result=Self::finish_import_with_owner(&context.memory,candidate,actual_receipt,Arc::clone(&scope_check),&mut read_page)?;
        let persisted=context.ledger.operation(&candidate.operation_id,&context.scope.native.personal_workspace_id,
            &context.scope.native.owner_person_id,&context.scope.native.native_principal_id,&context.scope.native.device_id)?
            .ok_or("xingshi.migration.request_unregistered")?;
        let result=Self::project_import_required_owners(app,&context.scope,&context.ledger,&persisted,result)?;
        if let Some(operation)=self.registry.lock().map_err(|_|"xingshi.migration.state_unavailable")?.operations.get_mut(&candidate.operation_id) {
            operation.phase=if result["completed"]==true {MigrationOperationPhase::Completed} else {MigrationOperationPhase::AwaitingConfirmation};
        }
        Ok(result)
    }

    fn resume_import_receipt(&self, app: &AppHandle, operation_id: &str, expected_candidate_sha256: &str)->Result<Value,&'static str> {
        let scope=app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?.ok_or("xingshi.migration.local_login_required")?;
        let (client,memory_client)=app.state::<DesktopPostgresState>().connect_xingshi_migration_clients_for_scope(&scope)?;
        let ledger=PostgresXingshiMigrationStore::new(client);
        let operation=ledger.operation(operation_id,&scope.native.personal_workspace_id,&scope.native.owner_person_id,
            &scope.native.native_principal_id,&scope.native.device_id)?.ok_or("xingshi.migration.request_unregistered")?;
        if operation.request["kind"]!="import" { return Err("xingshi.migration.operation_unknown"); }
        let memory=PostgresXingshiFormalStore::new(memory_client);
        let owner=memory.migration_memory_status(scope.profile.workspace_database_key(),operation_id).map_err(memory_error)?
            .or(memory.migration_memory_status(&scope.native.personal_workspace_id,operation_id).map_err(memory_error)?)
            .ok_or("xingshi.migration.original_task_unavailable")?;
        let candidate:MigrationMemoryCandidate=serde_json::from_value(owner["candidate_json"].clone()).map_err(|_|"xingshi.migration.candidate_required")?;
        if candidate.operation_id!=operation_id || candidate.workspace_id!=scope.native.personal_workspace_id
            || candidate.owner_person_id!=scope.native.owner_person_id || candidate.captured_scope_sha256!=operation.captured_scope_sha256
            || candidate.sha256()?!=expected_candidate_sha256 { return Err("xingshi.migration.candidate_changed"); }
        check_candidate_workspace(&candidate, &scope)?;
        let check=Self::native_scope_check(app,&scope);
        check()?;
        // Saved correlation permits only original-owner readback, never recreation of run or append authority.
        let actual=Self::target_owner_call(app,&scope,operation_id,operation.run_id.as_deref(),&operation.captured_scope_sha256,
            "receipt",json!({"candidate_sha256":expected_candidate_sha256}),Arc::clone(&check))?;
        if !actual["receipt"]["completion_receipt"].is_object() {
            if original_receipt_proves_no_completion(&actual) && owner["status"]=="handover_pending" {
                memory.restore_migration_memory_entrypoint_before_commit(&candidate).map_err(memory_error)?;
            }
            return Err("xingshi.migration.cold_remainder_requires_confirmation");
        }
        let mut read_page=|cursor| Self::read_target_page(app,&scope,operation_id,operation.run_id.as_deref(),&operation.captured_scope_sha256,
            cursor,Arc::clone(&check));
        let result=Self::finish_import_with_owner(&memory,&candidate,actual["receipt"]["completion_receipt"].clone(),Arc::clone(&check),&mut read_page)?;
        Self::project_import_required_owners(app,&scope,&ledger,&operation,result)
    }

    fn finish_import_with_owner(memory: &PostgresXingshiFormalStore, candidate: &MigrationMemoryCandidate, actual_receipt: Value,
        scope_check: Arc<dyn Fn()->Result<(),&'static str>+Send+Sync>,
        read_page: &mut dyn FnMut(u64)->Result<Value,&'static str>) -> Result<Value,&'static str> {
        scope_check()?;
        if let Some(status)=memory.migration_memory_status(&candidate.formal_workspace_id(),&candidate.operation_id).map_err(memory_error)?
            && status["status"]=="active" {
            let receipt=memory.activate_migration_memory(candidate,ipc::unix_time_ms()?).map_err(memory_error)?;
            if memory.migration_memory_target_version(candidate.formal_workspace_id()).map_err(memory_error)?.generation!=receipt.generation {
                return Err("xingshi.migration.target_changed");
            }
            return Ok(json!({"operation_id":candidate.operation_id,"phase":"completed","completed":true,"receipt":receipt,"source_unchanged":true}));
        }
        let sequence=actual_receipt.get("sequence").and_then(Value::as_u64).ok_or("xingshi.migration.target_pending")?;
        let page=read_page(sequence.checked_sub(1).ok_or("xingshi.migration.target_pending")?)?;
        let item=page["items"].as_array().and_then(|items|items.first()).ok_or("xingshi.migration.target_pending")?;
        let completion=m01_entry(item)?;
        if completion.origin_m01_seq!=sequence || item["entry_id"]!=actual_receipt["entry_id"] || item["content_hash"]!=actual_receipt["content_hash"] {
            return Err("xingshi.migration.target_changed");
        }
        memory.record_migration_memory_journal_commit(candidate,&completion).map_err(memory_error)?;
        let ingest=(|| {
            let mut cursor=memory.formal_memory_m01_watermark(&candidate.formal_workspace_id()).map_err(memory_error)?;
            let deadline=std::time::Instant::now()+Duration::from_secs(170);
            while cursor<sequence {
                if std::time::Instant::now()>=deadline { return Err("xingshi.migration.target_pending"); }
                scope_check()?;
                let page=read_page(cursor)?;
                let entries=page["items"].as_array().ok_or("xingshi.migration.target_pending")?.iter().map(m01_entry).collect::<Result<Vec<_>,_>>()?;
                if entries.is_empty() { return Err("xingshi.migration.target_pending"); }
                let next=entries.last().ok_or("xingshi.migration.target_pending")?.origin_m01_seq;
                let high_watermark=page["high_watermark"].as_u64().ok_or("xingshi.migration.target_pending")?;
                let ingested_at_unix_ms=ipc::unix_time_ms()?;
                let lease_id=format!("migration-ingest-{}",&random_id()?[..32]);
                if memory.acquire_organizer_write_lease(OrganizerWriteLeaseRequest { workspace_id:candidate.formal_workspace_id().to_owned(),lease_id:lease_id.clone(),
                    holder_id:candidate.operation_id.clone(),scope:OrganizerWriteScope::FormalMemory,lease_duration_ms:30_000,now_unix_ms:ipc::unix_time_ms()? }).map_err(memory_error)?.is_none() {
                    return Err("xingshi.migration.target_pending");
                }
                let result=memory.ingest_formal_memory_page(FormalMemoryM01PageRequest { workspace_id:candidate.formal_workspace_id().to_owned(),write_lease_id:lease_id.clone(),
                    source_cursor:cursor,next_source_cursor:next,source_high_watermark:high_watermark,
                    entries,ingested_at_unix_ms }).map_err(memory_error);
                memory.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest { workspace_id:candidate.formal_workspace_id().to_owned(),lease_id,
                    holder_id:candidate.operation_id.clone(),released_at_unix_ms:ipc::unix_time_ms()? }).map_err(memory_error)?;
                result?;
                cursor=next;
            }
            scope_check()?;
            memory.activate_migration_memory(candidate,ipc::unix_time_ms()?).map_err(memory_error)
        })();
        let receipt=ingest?;
        Ok(json!({"operation_id":candidate.operation_id,"phase":"completed","completed":true,"receipt":receipt,"source_unchanged":true,"cross_store_atomic":false}))
    }

}

fn verified_persona_readback(binding:&Value,owner_receipt_sha256:&str)->bool {
    let readback=&binding["readback"];
    let digest=|value:&str|value.len()==64 && value.bytes().all(|byte|byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    digest(owner_receipt_sha256) && binding["target_static_sha256"].as_str().is_some_and(digest)
        && binding["proposal_id"].as_str().is_some_and(|value|!value.is_empty())
        && readback["matched"]==true && readback["proposal_id"]==binding["proposal_id"]
        && readback["owner_revision"]==binding["target_static_sha256"]
        && readback["target_static_sha256"]==binding["target_static_sha256"]
        && readback["owner_receipt_sha256"]==owner_receipt_sha256
        && readback["confirmed_at_unix_ms"].as_u64().is_some_and(|value|value>0)
}

fn project_required_completion(mut status:Value,mut persona:Value,memory_completed:bool,persona_completed:bool)->Value {
    persona["completed"]=json!(persona_completed);
    status["required_owners"]=json!({"memory":{"required":true,"completed":memory_completed},"persona":persona});
    status["completed"]=json!(memory_completed&&persona_completed);
    if memory_completed && !persona_completed {
        status["phase"]=json!("partial");status["pending_owner"]=json!("persona_static");
        status["pending_proposal_id"]=status["required_owners"]["persona"]["proposal_id"].clone();
    }
    status
}

#[cfg(test)]
mod required_owner_tests {
    use super::*;

    #[test]
    fn whole_import_never_completes_from_one_required_leaf() {
        for memory in [false,true] {for persona in [false,true] {
            let status=project_required_completion(json!({"phase":"pending_continuation","receipt":{"memory":"original"}}),
                json!({"required":true,"proposal_id":"original-persona-proposal"}),memory,persona);
            assert_eq!(status["completed"],json!(memory&&persona));
            assert_eq!(status["receipt"],json!({"memory":"original"}));
            if memory&&!persona {assert_eq!(status["phase"],"partial");assert_eq!(status["pending_proposal_id"],"original-persona-proposal");}
        }}
    }

    #[test]
    fn whole_static_confirmation_is_original_and_durable_not_current_edit_equality() {
        let original="f".repeat(64);
        let binding=json!({"proposal_id":"original","target_static_sha256":"a".repeat(64),
            "readback":{"proposal_id":"original","matched":true,"owner_revision":"a".repeat(64),
                "target_static_sha256":"a".repeat(64),"owner_receipt_sha256":original,"confirmed_at_unix_ms":1}});
        assert!(verified_persona_readback(&binding,&original));
        assert!(!verified_persona_readback(&binding,&"0".repeat(64)));
        for field in ["proposal_id","matched","owner_revision","target_static_sha256","confirmed_at_unix_ms"] {
            let mut changed=binding.clone();changed["readback"][field]=Value::Null;
            assert!(!verified_persona_readback(&changed,&original));
        }
        // No current owner revision is consulted after this original,
        // durably confirmed history fact has been established.
        assert!(verified_persona_readback(&binding,&original));
    }
}

