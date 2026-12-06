use super::*;
use serde_json::json;

fn limits() -> NativeReadonlyInputLimits {
    NativeReadonlyInputLimits {
        max_list_items: 100,
        max_text_page_bytes: MAX_READONLY_TEXT_PAGE_BYTES,
        max_json_result_bytes: 65536,
    }
}

#[test]
fn readonly_input_requests_have_bounded_byte_offsets_and_no_mutating_or_path_api() {
    for limit in [0, 8193, u32::MAX] {
        assert!(
            NativeReadonlyInputOperation::ReadTextPage {
                entry_ref: "package.json".to_owned(),
                offset: 0,
                limit,
            }
            .validate(limits())
            .is_err()
        );
    }
    for entry_ref in [
        "C:/secret",
        "/secret",
        "../secret",
        "a/../secret",
        "a\\secret",
        "a//secret",
    ] {
        assert!(
            NativeReadonlyInputOperation::ReadTextPage {
                entry_ref: entry_ref.to_owned(),
                offset: 0,
                limit: 1,
            }
            .validate(limits())
            .is_err()
        );
    }
    assert!(
        NativeReadonlyInputOperation::ReadTextPage {
            entry_ref: "@handbook".to_owned(),
            offset: MAX_SAFE_INTEGER + 1,
            limit: 1,
        }
        .validate(limits())
        .is_err()
    );
    for limit in [0, 101] {
        assert!(
            NativeReadonlyInputOperation::List { offset: 0, limit }
                .validate(limits())
                .is_err()
        );
    }
    assert!(
        NativeReadonlyInputOperation::ReadTextPage {
            entry_ref: "frontend/index.js".to_owned(),
            offset: 8192,
            limit: 8192,
        }
        .validate(limits())
        .is_ok()
    );
    for operation in ["write", "delete", "atomic_replace", "task_submit"] {
        assert!(
            serde_json::from_value::<NativeReadonlyInputOperation>(json!({"operation":operation}))
                .is_err()
        );
    }
    assert!(
        serde_json::from_value::<NativeReadonlyInputOperation>(json!({
            "operation":"read_text_page", "entry_ref":"x", "offset":-1, "limit":1
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<NativeReadonlyInputOperation>(json!({
            "operation":"describe"
        }))
        .is_ok()
    );
    for unknown in ["source", "path", "owner", "seal"] {
        let mut request = json!({"operation":"describe"});
        request[unknown] = json!("replacement");
        assert!(
            serde_json::from_value::<NativeReadonlyInputOperation>(request).is_err(),
            "{unknown}"
        );
    }
}

#[test]
fn readonly_resource_wire_does_not_widen_the_original_component_request() {
    use crate::private_tool_runtime::PrivateToolResourceRequest;
    let original = json!({"contract_version":1, "call":{}, "operation":"read",
        "resource_ref":"component:original", "relative_path":"file.json"});
    assert!(matches!(
        serde_json::from_value::<PrivateToolResourceRequest>(original.clone()).unwrap(),
        PrivateToolResourceRequest::Component(_)
    ));
    let readonly = json!({"contract_version":1, "call":{}, "resource_ref":"input:original",
        "readonly_input":{"operation":"read_text_page", "entry_ref":"package.json", "offset":0, "limit":8192}});
    assert!(matches!(
        serde_json::from_value::<PrivateToolResourceRequest>(readonly.clone()).unwrap(),
        PrivateToolResourceRequest::ReadonlyInput(_)
    ));
    for field in ["bytes", "path", "source", "task", "owner", "seal"] {
        let mut forged = readonly.clone();
        forged[field] = json!("forged");
        assert!(
            serde_json::from_value::<PrivateToolResourceRequest>(forged).is_err(),
            "{field}"
        );
    }
    let mut mixed = original;
    mixed["readonly_input"] = readonly["readonly_input"].clone();
    assert!(serde_json::from_value::<PrivateToolResourceRequest>(mixed).is_err());
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::auth::AuthenticatedInterconnectScope;
    use crate::component_user_data::loan::tests::NativeFixture;
    use crate::llm_workbench::NativeSessionFixture;
    use crate::module_llm_workbench::{
        MODULE_TASK_PORT_REF, ModuleWorkbenchDeclaration, ModuleWorkbenchOwnerPort,
    };
    use crate::private_tool_host::{
        NativeRootBinding, PrivateToolCallerKind, PrivateToolOperation, PrivateToolResultSubmission,
    };
    use crate::private_tool_measurements::PrivateToolDomainOutcome;
    use crate::private_tool_runtime::{
        AuthorizedPrivateToolCaller, CapturedOwner, DesktopPrivateToolState, HOST_OPERATION,
        PreparedPrivateToolPackages, PrivateToolLoanRegistration, PrivateToolMeasurementOperation,
        PrivateToolReadonlyInputResourceRequest, PrivateToolSubmission, RuntimeLoan,
        RuntimeResourceHoldings,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct TestOwner(Arc<AtomicBool>);
    impl ModuleWorkbenchOwnerPort for TestOwner {
        fn authorize(
            &self,
            _: &AuthenticatedInterconnectScope,
            _: &ModuleWorkbenchDeclaration,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<(), &'static str> {
            if self.0.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("readonly-test.owner_denied")
            }
        }
        fn capture_private_resources(
            &self,
            _: &AuthenticatedInterconnectScope,
            _: &str,
        ) -> Result<RuntimeResourceHoldings, &'static str> {
            Ok(RuntimeResourceHoldings::default())
        }
    }

    struct TestSource {
        text: String,
        allowed: Arc<AtomicBool>,
        lose_after_read: bool,
        describes: AtomicUsize,
        lists: AtomicUsize,
        reads: AtomicUsize,
    }
    impl NativeReadonlyInputSource for TestSource {
        fn describe(&self, _: &DesktopIdentityState) -> Result<Value, &'static str> {
            self.describes.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"subject":"original-package", "untrusted":true}))
        }
        fn list(
            &self,
            _: &DesktopIdentityState,
            offset: u64,
            limit: u32,
        ) -> Result<NativeReadonlyInputListPage, &'static str> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            if offset > 1 || limit == 0 {
                return Err("readonly-test.page_bounds");
            }
            Ok(NativeReadonlyInputListPage {
                items: if offset == 0 {
                    vec![json!({"entry_ref":"package.json"})]
                } else {
                    vec![]
                },
                offset,
                next_offset: 1,
                total_items: 1,
                complete: true,
            })
        }
        fn read_text_page(
            &self,
            _: &DesktopIdentityState,
            entry_ref: &str,
            offset: u64,
            limit: u32,
        ) -> Result<NativeReadonlyInputTextPage, &'static str> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if !matches!(entry_ref, "package.json" | "@handbook") {
                return Err("readonly-test.entry_denied");
            }
            let end = offset
                .saturating_add(u64::from(limit))
                .min(self.text.len() as u64);
            let text = self
                .text
                .get(offset as usize..end as usize)
                .ok_or("readonly-test.page_bounds")?
                .to_owned();
            if self.lose_after_read {
                self.allowed.store(false, Ordering::Release);
            }
            Ok(NativeReadonlyInputTextPage {
                text,
                offset,
                next_offset: end,
                total_bytes: self.text.len() as u64,
                complete: end == self.text.len() as u64,
            })
        }
    }

    fn domain(unknown: bool) -> PrivateToolDomainOutcome {
        PrivateToolDomainOutcome {
            status: if unknown {
                "outcome_unknown"
            } else {
                "succeeded"
            }
            .to_owned(),
            disposition: if unknown { "unknown" } else { "applied" }.to_owned(),
            retryable: false,
            retry_after_unix_ms: None,
            result: json!({}),
            error: None,
        }
    }

    fn prepared() -> PreparedPrivateToolPackages {
        let mut prepared = crate::private_tool_runtime::tests::prepared();
        prepared.0.bindings[0].max_result_bytes = 65536;
        prepared
    }

    fn grant(
        source: Arc<dyn NativeReadonlyInputSource>,
        binding: &PrivateToolBinding,
        bounds: NativeReadonlyInputLimits,
    ) -> NativeReadonlyInputGrant {
        NativeReadonlyInputGrant::new(
            "input:original",
            source,
            vec![(
                binding.clone(),
                vec![
                    NativeReadonlyInputOperationKind::Describe,
                    NativeReadonlyInputOperationKind::List,
                    NativeReadonlyInputOperationKind::ReadTextPage,
                ],
            )],
            bounds,
        )
        .unwrap()
    }

    struct Ready {
        fixture: NativeFixture,
        process: NativeSessionFixture,
        scope: AuthorizedModuleWorkbenchScope,
        owner: Arc<TestOwner>,
        source: Arc<TestSource>,
        caller: AuthorizedPrivateToolCaller,
        registration: PrivateToolLoanRegistration,
        state: DesktopPrivateToolState,
        submission: PrivateToolSubmission,
        loan: Arc<RuntimeLoan>,
    }
    impl Ready {
        fn new(text: &str, lose_after_read: bool, bounds: NativeReadonlyInputLimits) -> Self {
            Self::build(text, lose_after_read, bounds, false)
        }

        fn sealed(text: &str) -> Self {
            Self::build(text, false, limits(), true)
        }

        fn build(
            text: &str,
            lose_after_read: bool,
            bounds: NativeReadonlyInputLimits,
            sealed: bool,
        ) -> Self {
            let fixture = NativeFixture::new();
            let process = NativeSessionFixture::start(&fixture.scope);
            let allowed = Arc::new(AtomicBool::new(true));
            let owner = Arc::new(TestOwner(allowed.clone()));
            let scope = AuthorizedModuleWorkbenchScope::capture_readonly_input_test_scope(
                &fixture.identity,
                process.session(),
                "yichen.modstore",
                "module-scope:original",
                owner.clone(),
            );
            let source = Arc::new(TestSource {
                text: text.to_owned(),
                allowed,
                lose_after_read,
                describes: AtomicUsize::new(0),
                lists: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
            });
            let state = DesktopPrivateToolState::new();
            let caller = scope
                .native_private_caller(&fixture.identity, None)
                .unwrap();
            let prepared = prepared();
            let bindings = prepared.bindings().to_vec();
            let worker_module = if sealed {
                Some(crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets::module_readonly_test_assets(
                    "yichen.modstore", "yichen.modstore.review", &bindings)
                    .module_readonly_profile("yichen.modstore", "yichen.modstore.review", &bindings).unwrap())
            } else {
                None
            };
            let registration = state
                .register_prepared_for_request_with_resources(
                    caller.clone(),
                    "readonly-command",
                    MODULE_TASK_PORT_REF,
                    "readonly-submit",
                    json!({"input":"original"}),
                    prepared,
                    |loan_id| {
                        let inputs = CapturedReadonlyInput::capture_all(
                            &scope,
                            &fixture.identity,
                            loan_id,
                            None,
                            &bindings,
                            vec![grant(source.clone(), &bindings[0], bounds)],
                        )?;
                        Ok(RuntimeResourceHoldings {
                            readonly_inputs: inputs,
                            worker_module,
                            ..RuntimeResourceHoldings::default()
                        })
                    },
                )
                .unwrap();
            let submission = state
                .begin_submission(
                    &caller,
                    &registration.loan_id,
                    "readonly-native-request",
                    MODULE_TASK_PORT_REF,
                    "readonly-submit",
                )
                .unwrap();
            let loan = state.loan(&registration.loan_id).unwrap();
            Self {
                fixture,
                process,
                scope,
                owner,
                source,
                caller,
                registration,
                state,
                submission,
                loan,
            }
        }

        fn resource(
            &self,
            call: &Value,
            operation: NativeReadonlyInputOperation,
        ) -> Result<Value, &'static str> {
            self.state.readonly_input_resource(
                &self.fixture.identity,
                &CapturedOwner::from(&self.fixture.scope),
                "main",
                &PrivateToolReadonlyInputResourceRequest {
                    contract_version: 1,
                    call: call.clone(),
                    resource_ref: "input:original".to_owned(),
                    readonly_input: operation,
                },
            )
        }

        fn with_call(&self, unknown: bool, action: impl FnOnce(&Value)) -> (Value, Value) {
            let mut original_call = Value::Null;
            let mut original_receipt = Value::Null;
            self.submission
                .host_call(
                    &self.submission.parent_request_id(),
                    HOST_OPERATION,
                    crate::private_tool_runtime::tests::attempt(
                        &self.submission,
                        PrivateToolOperation::Execute,
                    ),
                    |call| {
                        let value = serde_json::to_value(call).unwrap();
                        original_call = value.clone();
                        let authority = NativeResultAuthority::from_authenticated_window(
                            self.caller.native_scope().clone(),
                            "main",
                        )
                        .unwrap();
                        let begin = self.state.measurement(
                                &CapturedOwner::from(&self.fixture.scope),
                                "main",
                                PrivateToolMeasurementOperation::Begin {
                                    call: value.clone()
                                }
                            );
                        if self.loan.resources.lock().unwrap().worker_module.is_some() {
                            assert_eq!(begin.unwrap()["state"], "started");
                        } else {
                            assert_eq!(begin, Err("llm.workbench.module_worker_unavailable"));
                            // A native-only reviewed fixture, not a production Module seal.
                            let input = self.loan.resources.lock().unwrap().readonly_inputs["input:original"].clone();
                            let boundary = input.measurement_boundary(&self.loan.declaration.bindings[0], "review:readonly-fixture").unwrap();
                            self.state.measurements.begin(&self.state.broker, &authority, &value, boundary).unwrap();
                        }
                        action(&value);
                        let receipt = self
                            .state
                            .measurements
                            .complete(&self.state.broker, &authority, &value, domain(unknown))
                            .unwrap();
                        let receipt = serde_json::to_value(receipt).unwrap();
                        original_receipt = receipt.clone();
                        let mut host = receipt["host"].clone();
                        for field in [
                            "disposition",
                            "retryable",
                            "retry_after_unix_ms",
                            "result",
                            "error",
                        ] {
                            host[field] = receipt["domain"][field].clone();
                        }
                        self.state
                            .result(
                                &CapturedOwner::from(&self.fixture.scope),
                                "main",
                                PrivateToolResultSubmission {
                                    loan_id: call.loan_id.clone(),
                                    request_id: call.request_id.clone(),
                                    authority_token: call.authority_token.clone(),
                                    execution_id: call.request.execution_id.clone(),
                                    generation: call.request.generation,
                                    attempt_ref: call.request.attempt_ref.clone(),
                                    controller_request_sha256: call
                                        .request
                                        .controller_request_sha256
                                        .clone(),
                                    request_sha256: call.request.request_sha256.clone(),
                                    result: host,
                                },
                            )
                            .unwrap();
                        Ok(())
                    },
                )
                .unwrap();
            (original_call, original_receipt)
        }
    }

    #[test]
    fn mod_store_original_loan_observation_is_read_only_and_bound_to_the_original_generation() {
        let mut ready = Ready::new("not projected", false, limits());
        let observe = |caller: &AuthorizedPrivateToolCaller, registration: &PrivateToolLoanRegistration,
                       task: &str, run: &str| {
            ready.state.observe_original_module_loan(caller, registration, task, run)
        };
        let public = "task:root-a";
        let run = "modstore-review:example";
        let state_before = || serde_json::to_value(ready.state.broker.status(
            &ready.caller.caller, &ready.registration.loan_id).unwrap()).unwrap();
        let before = state_before();
        assert_eq!(serde_json::to_value(observe(&ready.caller, &ready.registration, public, run).unwrap()).unwrap(),
            json!({"phase":"admission_pending","root_observed":false,"attempt_count":0}));
        let mut wrong = ready.registration.clone();
        wrong.declaration.declaration_sha256 = "d".repeat(64);
        assert!(observe(&ready.caller, &wrong, public, run).is_err());
        assert_eq!(state_before(), before);
        let root = NativeRootBinding {
            parent_request_id: "readonly-native-request".into(), root_execution_id: "root-a".into(),
            public_execution_ref: public.into(), external_task_ref: Some(run.into()),
        };
        ready.state.broker.bind_root(&ready.loan.handle, root).unwrap();
        let active = state_before();
        let sibling = AuthorizedPrivateToolCaller::module(&ready.fixture.scope, "yichen.modstore", "sibling")
            .unwrap().with_workbench_session(&ready.fixture.scope, ready.process.session()).unwrap();
        assert!(observe(&sibling, &ready.registration, public, run).is_err());
        assert!(observe(&ready.caller, &ready.registration, "task:other", run).is_err());
        assert!(observe(&ready.caller, &ready.registration, public, "other-run").is_err());
        assert_eq!(serde_json::to_value(observe(&ready.caller, &ready.registration, public, run).unwrap()).unwrap(),
            json!({"phase":"active","root_observed":true,"attempt_count":0}));
        assert_eq!(state_before(), active);
        ready.process.restart();
        assert!(observe(&ready.caller, &ready.registration, public, run).is_err());
        assert_eq!(state_before(), active);
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn readonly_capture_rejects_same_owner_second_scope_cross_module_loan_session_and_source_conflicts()
     {
        let mut ready = Ready::new("original", false, limits());
        let input = ready.loan.resources.lock().unwrap().readonly_inputs["input:original"].clone();
        let projection = serde_json::to_value(input.projection()).unwrap();
        assert_eq!(projection["kind"], "readonly_input");
        assert_eq!(projection["max_text_page_bytes"], 8192);
        assert_eq!(
            projection["operations"],
            json!(["describe", "list", "read_text_page"])
        );
        assert_eq!(projection.as_object().unwrap().len(), 7);
        for field in [
            "source", "path", "scope", "caller", "session", "loan_id", "seal",
        ] {
            assert!(projection.get(field).is_none());
        }
        let session = ready.process.session();
        let second = AuthorizedModuleWorkbenchScope::capture_readonly_input_test_scope(
            &ready.fixture.identity,
            session.clone(),
            "yichen.modstore",
            "module-scope:second",
            ready.owner.clone(),
        );
        let second_caller = second
            .native_private_caller(&ready.fixture.identity, None)
            .unwrap();
        assert!(
            input
                .require_binding(&input.loan_id, second_caller.native_scope(), Some(&session))
                .is_err()
        );
        let other_module = NativeCallerScope::new(
            ready.scope.person_id(),
            &ready.fixture.scope.native.personal_workspace_id,
            PrivateToolCallerKind::Module,
            "yichen.other",
            ready.scope.scope_ref(),
        )
        .unwrap();
        assert!(
            input
                .require_binding(&input.loan_id, &other_module, Some(&session))
                .is_err()
        );
        assert!(
            input
                .require_binding("loan:other", ready.caller.native_scope(), Some(&session))
                .is_err()
        );
        assert!(
            input
                .require_binding(&input.loan_id, ready.caller.native_scope(), None)
                .is_err()
        );
        let other_process = NativeSessionFixture::start(&ready.fixture.scope);
        assert!(
            input
                .require_binding(
                    &input.loan_id,
                    ready.caller.native_scope(),
                    Some(&other_process.session())
                )
                .is_err()
        );
        let binding = &ready.loan.declaration.bindings[0];
        let alternate = Arc::new(TestSource {
            text: "replacement".to_owned(),
            allowed: ready.owner.0.clone(),
            lose_after_read: false,
            describes: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
        });
        assert!(matches!(
            CapturedReadonlyInput::capture_all(
                &ready.scope,
                &ready.fixture.identity,
                &input.loan_id,
                None,
                std::slice::from_ref(binding),
                vec![
                    grant(ready.source.clone(), binding, limits()),
                    grant(alternate.clone(), binding, limits())
                ]
            ),
            Err(CONFLICT)
        ));
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
        assert_eq!(alternate.reads.load(Ordering::SeqCst), 0);
        let mut forged = binding.clone();
        forged.max_result_bytes += 1;
        assert!(matches!(
            CapturedReadonlyInput::capture_all(
                &ready.scope,
                &ready.fixture.identity,
                &input.loan_id,
                None,
                std::slice::from_ref(binding),
                vec![grant(ready.source.clone(), &forged, limits())]
            ),
            Err(DENIED)
        ));
        assert!(
            input
                .require_registration(
                    "input:replacement",
                    &input.loan_id,
                    ready.caller.native_scope(),
                    Some(&session),
                    std::slice::from_ref(binding)
                )
                .is_err()
        );
        ready.process.restart();
        assert!(
            input
                .require_binding(&input.loan_id, ready.caller.native_scope(), Some(&session))
                .is_err()
        );
    }

    #[test]
    fn readonly_actual_list_and_text_bytes_use_distinct_provenance_and_json_budget() {
        let ready = Ready::new(&"\n".repeat(8192), false, limits());
        let mut listed = 0;
        let (_, receipt) = ready.with_call(false, |call| {
            let mut restricted =
                ready.loan.resources.lock().unwrap().readonly_inputs["input:original"].clone();
            restricted.bindings[0].operations =
                BTreeSet::from([NativeReadonlyInputOperationKind::Describe]);
            let authority = NativeResultAuthority::from_authenticated_window(
                ready.caller.native_scope().clone(),
                "main",
            )
            .unwrap();
            assert_eq!(
                restricted.execute(
                    &ready.fixture.identity,
                    &ready.state.broker,
                    &ready.state.measurements,
                    &authority,
                    &restricted.loan_id,
                    ready.caller.native_scope(),
                    ready.loan.session.as_ref(),
                    call,
                    &ready.loan.declaration.bindings[0],
                    &NativeReadonlyInputOperation::ReadTextPage {
                        entry_ref: "package.json".to_owned(),
                        offset: 0,
                        limit: 8192,
                    }
                ),
                Err(DENIED)
            );
            assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
            for operation in [
                NativeReadonlyInputOperation::Describe {},
                NativeReadonlyInputOperation::List {
                    offset: 0,
                    limit: 1,
                },
            ] {
                let value = ready.resource(call, operation).unwrap();
                listed += serde_json::to_vec(&value).unwrap().len() as u64;
            }
            let page = ready
                .resource(
                    call,
                    NativeReadonlyInputOperation::ReadTextPage {
                        entry_ref: "package.json".to_owned(),
                        offset: 0,
                        limit: 8192,
                    },
                )
                .unwrap();
            assert_eq!(page["text"].as_str().unwrap().len(), 8192);
            assert!(
                serde_json::to_vec(&page).unwrap().len() > 8192,
                "text bytes are not the JSON result budget"
            );
        });
        assert_eq!(
            receipt["host"]["cumulative_usage"]["step_working_set_bytes"]["value"],
            listed + 8192 + 4
        );
        assert_eq!(
            receipt["host"]["cumulative_usage"]
                .as_object()
                .unwrap()
                .len(),
            16
        );
        assert_eq!(
            receipt["host"]["cumulative_usage"]["database_write_bytes"]["value"],
            0
        );
        assert_eq!(
            receipt["host"]["measurement_provenance"][0]["method_ref"],
            "private-tools.native-readonly-input.logical.v1"
        );
        assert_eq!(ready.source.describes.load(Ordering::SeqCst), 1);
        assert_eq!(ready.source.lists.load(Ordering::SeqCst), 1);
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn readonly_read_then_owner_revocation_preserves_the_actual_read_measurement() {
        let ready = Ready::new("original bytes", true, limits());
        let (_, receipt) = ready.with_call(false, |call| {
            assert_eq!(
                ready.resource(
                    call,
                    NativeReadonlyInputOperation::ReadTextPage {
                        entry_ref: "@handbook".to_owned(),
                        offset: 0,
                        limit: 8192,
                    }
                ),
                Err("readonly-test.owner_denied")
            );
        });
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            receipt["host"]["cumulative_usage"]["step_working_set_bytes"]["value"],
            "original bytes".len() + 4
        );
        assert_eq!(
            receipt["host"]["cumulative_usage"]["database_write_bytes"]["value"],
            0
        );
    }

    #[test]
    fn readonly_page_result_budget_is_checked_after_accounting_actual_reads() {
        let ready = Ready::new(
            &"x".repeat(1024),
            false,
            NativeReadonlyInputLimits {
                max_json_result_bytes: 512,
                ..limits()
            },
        );
        let (_, receipt) = ready.with_call(false, |call| {
            assert_eq!(
                ready.resource(
                    call,
                    NativeReadonlyInputOperation::ReadTextPage {
                        entry_ref: "package.json".to_owned(),
                        offset: 0,
                        limit: 8192,
                    }
                ),
                Err(RESULT_LIMIT)
            );
        });
        assert_eq!(
            receipt["host"]["cumulative_usage"]["step_working_set_bytes"]["value"],
            1028
        );
    }

    #[test]
    fn readonly_unknown_reconciliation_never_rereads_or_reexecutes_the_original_source() {
        let ready = Ready::new("original", false, limits());
        let (call, receipt) = ready.with_call(true, |call| {
            ready
                .resource(call, NativeReadonlyInputOperation::Describe {})
                .unwrap();
        });
        let authority = NativeResultAuthority::from_authenticated_window(
            ready.caller.native_scope().clone(),
            "main",
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(
                ready
                    .state
                    .measurements
                    .reconcile(&ready.state.broker, &authority, &call)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            receipt
        );
        assert!(
            ready
                .resource(&call, NativeReadonlyInputOperation::Describe {})
                .is_err()
        );
        assert!(
            ready
                .state
                .measurements
                .begin_io(&call, PrivateToolIoKind::Read, "input:original", "again", 0)
                .is_err()
        );
        assert!(
            ready
                .state
                .measurements
                .begin_io(
                    &call,
                    PrivateToolIoKind::AtomicReplace,
                    "input:original",
                    "write",
                    1
                )
                .is_err()
        );
        assert_eq!(ready.source.describes.load(Ordering::SeqCst), 1);
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn readonly_utf8_byte_offset_and_out_of_range_rejections_stay_in_original_source() {
        let ready = Ready::new("A\u{4e2d}B", false, limits());
        let (_, receipt) = ready.with_call(false, |call| {
            let page = ready
                .resource(
                    call,
                    NativeReadonlyInputOperation::ReadTextPage {
                        entry_ref: "package.json".to_owned(),
                        offset: 1,
                        limit: 3,
                    },
                )
                .unwrap();
            assert_eq!(page["text"], "\u{4e2d}");
            assert_eq!(page["next_offset"], 4);
            for offset in [2, 999] {
                assert_eq!(
                    ready.resource(
                        call,
                        NativeReadonlyInputOperation::ReadTextPage {
                            entry_ref: "package.json".to_owned(),
                            offset,
                            limit: 1,
                        }
                    ),
                    Err("readonly-test.page_bounds")
                );
            }
        });
        assert_eq!(
            receipt["host"]["cumulative_usage"]["step_working_set_bytes"]["state"],
            "unknown"
        );
        assert_eq!(
            receipt["host"]["cumulative_usage"]["database_write_bytes"]["value"],
            0
        );
    }

    #[test]
    fn readonly_verified_module_seal_and_capture_reuse_original_call_io_and_lease() {
        let ready = Ready::sealed("sealed source bytes");
        let pending_capture = ready
            .state
            .capture_module_readonly_execution(
                &ready.fixture.identity,
                "main",
                ready.loan.handle.loan_id(),
            )
            .unwrap();
        let pending_capture = serde_json::to_value(pending_capture).unwrap();
        assert!(ready.loan.execution_leases.lock().unwrap().is_empty());
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
        for field in [
            "admitted",
            "executed",
            "sent",
            "execution_lease",
            "authority_token",
        ] {
            assert!(pending_capture.get(field).is_none());
        }
        let (_, receipt) = ready.with_call(false, |call| {
            assert_eq!(ready.loan.execution_leases.lock().unwrap().len(), 1);
            let capture = ready.state.capture_module_readonly_execution(&ready.fixture.identity, "main", ready.loan.handle.loan_id()).unwrap();
            let capture = serde_json::to_value(capture).unwrap();
            assert_eq!(capture.as_object().unwrap().len(), 2);
            assert_eq!(capture["registration"]["loan_id"], ready.loan.handle.loan_id());
            assert_eq!(capture["registration"]["declaration"], serde_json::to_value(&ready.loan.declaration).unwrap());
            assert_eq!(capture["registration"]["captured_readonly_inputs"][0]["resource_ref"], "input:original");
            assert!(capture["registration"].get("captured_owner_resources").is_none());
            assert_eq!(capture["worker_module"]["owner_kind"], "module_readonly");
            assert_eq!(capture["worker_module"]["module_id"], "yichen.modstore");
            assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
            assert_eq!(ready.source.describes.load(Ordering::SeqCst), 0);
            assert_eq!(ready.loan.execution_leases.lock().unwrap().len(), 1);
            assert!(ready.state.claim(&CapturedOwner::from(&ready.fixture.scope), "main", &capture).is_err());
            let fabricated_call = json!({"loan_id":ready.loan.handle.loan_id(), "request":capture["registration"]["declaration"]});
            assert!(ready.resource(&fabricated_call, NativeReadonlyInputOperation::Describe {}).is_err());
            assert_eq!(ready.source.describes.load(Ordering::SeqCst), 0);
            let page = ready.resource(call, NativeReadonlyInputOperation::ReadTextPage {
                entry_ref:"package.json".to_owned(), offset:0, limit:8192,
            }).unwrap();
            assert_eq!(page["text"], "sealed source bytes");
        });
        assert!(ready.loan.execution_leases.lock().unwrap().is_empty());
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            receipt["host"]["measurement_provenance"][0]["method_ref"],
            "private-tools.native-readonly-input.logical.v1"
        );
        assert_eq!(
            receipt["host"]["cumulative_usage"]["step_working_set_bytes"]["value"],
            "sealed source bytes".len() + 4
        );
        assert!(
            ready
                .state
                .component_worker_module(
                    &CapturedOwner::from(&ready.fixture.scope),
                    "main",
                    ready.loan.handle.loan_id()
                )
                .is_err()
        );
    }

    #[test]
    fn readonly_capture_rejects_other_user_component_old_session_and_keeps_component_projection() {
        let mut ready = Ready::sealed("never read");
        let loan_id = ready.loan.handle.loan_id().to_owned();
        assert!(
            ready
                .state
                .capture_module_readonly_execution(&ready.fixture.identity, "component", &loan_id)
                .is_err()
        );
        let other_user = NativeFixture::new();
        assert!(
            ready
                .state
                .capture_module_readonly_execution(&other_user.identity, "main", &loan_id)
                .is_err()
        );
        let binding = PrivateToolBinding {
            package_id: "fixture.domain".to_owned(),
            package_version: 3,
            package_digest: "a".repeat(64),
            handler_ref: "fixture.update".to_owned(),
            host_operation: "llm.workbench.tool_packages.call".to_owned(),
            max_result_bytes: 65536,
        };
        let assets = crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets::module_readonly_test_assets(
            "yichen.modstore", "yichen.modstore.review", ready.loan.declaration.bindings.as_slice());
        let component_worker = assets
            .module_profile(
                "fixture.domain",
                "fixture.domain.tools",
                std::slice::from_ref(&binding),
            )
            .unwrap();
        let component_caller = AuthorizedPrivateToolCaller::component(
            &ready.fixture.scope,
            "fixture.domain",
            "component:original",
        )
        .unwrap()
        .with_workbench_session(&ready.fixture.scope, ready.process.session())
        .unwrap();
        let component_prepared = PreparedPrivateToolPackages::from_sidecar_response(json!({
            "schema_version":"1.0", "declaration_sha256":"a".repeat(64), "packages":[{"prepared":"fixture"}], "bindings":[binding]
        })).unwrap();
        let component_registration = ready
            .state
            .register_prepared_for_request_with_resources(
                component_caller,
                "component-original",
                "port:test/component",
                "component-original",
                json!({}),
                component_prepared,
                |_| {
                    Ok(RuntimeResourceHoldings {
                        worker_module: Some(component_worker.clone()),
                        ..RuntimeResourceHoldings::default()
                    })
                },
            )
            .unwrap();
        let encoded = ready
            .state
            .component_worker_module(
                &CapturedOwner::from(&ready.fixture.scope),
                "main",
                &component_registration.loan_id,
            )
            .unwrap();
        assert_eq!(encoded, serde_json::to_value(component_worker).unwrap());
        assert_eq!(encoded["component_id"], "fixture.domain");
        assert!(encoded.get("owner_kind").is_none());
        assert!(encoded.get("module_id").is_none());
        assert!(
            ready
                .state
                .capture_module_readonly_execution(
                    &ready.fixture.identity,
                    "main",
                    &component_registration.loan_id
                )
                .is_err()
        );
        let prepared = prepared();
        let bindings = prepared.bindings().to_vec();
        let rejected = ready.state.register_prepared_for_request_with_resources(
            ready.caller.clone(),
            "reject-component-seal",
            MODULE_TASK_PORT_REF,
            "reject-component-seal",
            json!({}),
            prepared,
            |loan_id| {
                let inputs = CapturedReadonlyInput::capture_all(
                    &ready.scope,
                    &ready.fixture.identity,
                    loan_id,
                    None,
                    &bindings,
                    vec![grant(ready.source.clone(), &bindings[0], limits())],
                )?;
                let component_worker = assets.module_profile(
                    "fixture.domain",
                    "fixture.domain.tools",
                    std::slice::from_ref(&binding),
                )?;
                Ok(RuntimeResourceHoldings {
                    readonly_inputs: inputs,
                    worker_module: Some(component_worker),
                    ..RuntimeResourceHoldings::default()
                })
            },
        );
        assert!(matches!(
            rejected,
            Err("llm.workbench.private_tool.worker_module_mismatch")
        ));
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
        ready.process.restart();
        assert!(
            ready
                .state
                .capture_module_readonly_execution(&ready.fixture.identity, "main", &loan_id)
                .is_err()
        );
        assert_eq!(ready.source.reads.load(Ordering::SeqCst), 0);
    }
}
