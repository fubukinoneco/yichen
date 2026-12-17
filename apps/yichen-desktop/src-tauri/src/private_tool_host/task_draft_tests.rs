use super::*;
use crate::component_user_data::loan::tests::NativeFixture;
use crate::llm_workbench::NativeSessionFixture;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use task_draft::{
    NATIVE_TASK_DRAFT_OPERATION, NativeTaskDraftAccess, NativeTaskDraftCall, NativeTaskDraftGrant,
    NativeTaskDraftImage, NativeTaskDraftResult, TaskDraftVisionInputReceipt,
};

const DRAFT: &str = "external:original-draft";

fn draft_declaration() -> PrivateToolDeclaration {
    let mut declaration = declaration();
    declaration.bindings[0].host_operation = NATIVE_TASK_DRAFT_OPERATION.to_owned();
    declaration
}

fn original_binding() -> PrivateToolBinding {
    draft_declaration().bindings.remove(0)
}

fn session_loan(host: &PrivateToolHost) -> (NativeSessionFixture, PrivateToolLoan) {
    let identity = NativeFixture::new();
    let fixture = NativeSessionFixture::start(&identity.scope);
    let loan = host
        .borrow_with_session(
            caller("instance-a"),
            draft_declaration(),
            Some(fixture.session()),
            || Ok(()),
        )
        .unwrap();
    (fixture, loan)
}

fn adopt(host: &PrivateToolHost, loan: &PrivateToolLoan) -> NativeRootBinding {
    host.begin_submission(loan).unwrap();
    let mut root = root("task-draft");
    root.external_task_ref = Some(DRAFT.to_owned());
    host.bind_root(loan, root.clone()).unwrap();
    root
}

fn tool_request(
    root: &NativeRootBinding,
    operation: PrivateToolOperation,
) -> GenericTransportRequest {
    let mut request = request(&root.root_execution_id, operation);
    request.host_operation = NATIVE_TASK_DRAFT_OPERATION.to_owned();
    request.timeout_ms = 8_000;
    request
}

fn invoke(
    host: &PrivateToolHost,
    loan: &PrivateToolLoan,
    root: &NativeRootBinding,
    request: GenericTransportRequest,
) -> Result<Value, &'static str> {
    host.invoke(
        loan,
        &execution(root, &root.root_execution_id),
        request,
        |_| panic!("a native draft operation must not enter the renderer"),
    )
}

#[test]
fn draft_marker_requires_native_exact_grant_original_task_and_current_session() {
    let host = PrivateToolHost::new();
    let plain = host
        .borrow(caller("instance-a"), draft_declaration(), || Ok(()))
        .unwrap();
    let original = |binding| {
        NativeTaskDraftGrant::new(DRAFT, vec![(binding, NativeTaskDraftAccess::Write)], |_| {
            panic!("denied draft must not execute")
        })
        .unwrap()
    };
    assert_eq!(
        host.bind_task_draft(&plain, Some(original(original_binding()))),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        host.begin_submission(&plain),
        Err("llm.workbench.private_tool.task_draft_grant_required")
    );

    let (mut session, loan) = session_loan(&host);
    let mut wrong_version = original_binding();
    wrong_version.package_version += 1;
    assert_eq!(
        host.bind_task_draft(&loan, Some(original(wrong_version))),
        Err(SCOPE_MISMATCH)
    );
    assert!(
        original(original_binding())
            .with_image_delivery(vec![original_binding()])
            .is_err()
    );
    host.bind_task_draft(&loan, Some(original(original_binding())))
        .unwrap();
    assert_eq!(
        host.require_task_draft_external_ref(&loan, None),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        host.require_task_draft_external_ref(&loan, Some("other-task")),
        Err(SCOPE_MISMATCH)
    );
    host.require_task_draft_external_ref(&loan, Some(DRAFT))
        .unwrap();
    host.begin_submission(&loan).unwrap();
    let mut wrong_root = root("wrong-draft");
    wrong_root.external_task_ref = Some("other-task".to_owned());
    assert_eq!(host.bind_root(&loan, wrong_root), Err(SCOPE_MISMATCH));
    let root = adopt(&host, &loan);
    assert_eq!(
        host.bind_task_draft(&loan, Some(original(original_binding()))),
        Err(LIFECYCLE)
    );
    session.stop();
    assert_eq!(
        invoke(
            &host,
            &loan,
            &root,
            tool_request(&root, PrivateToolOperation::Execute)
        ),
        Err("llm.workbench.task_interrupted_by_restart")
    );
}

#[test]
fn native_draft_write_and_read_use_original_attempts_and_do_not_replay_an_effect() {
    let host = PrivateToolHost::new();
    let (_session, loan) = session_loan(&host);
    let work = tempfile::tempdir().unwrap();
    let draft_path = work.path().join("only-draft.json");
    let path = draft_path.clone();
    let expected_loan = loan.loan_id().to_owned();
    let executed = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&executed);
    host.bind_task_draft(
        &loan,
        Some(
            NativeTaskDraftGrant::new(
                DRAFT,
                vec![(original_binding(), NativeTaskDraftAccess::Write)],
                move |call: NativeTaskDraftCall<'_>| {
                    assert_eq!(call.loan_id, expected_loan);
                    assert_eq!(call.external_task_ref, DRAFT);
                    assert_eq!(call.execution_id, "root-task-draft");
                    assert_eq!(call.binding, &original_binding());
                    assert_eq!(call.access, NativeTaskDraftAccess::Write);
                    assert!(call.deadline > Instant::now());
                    observed.fetch_add(1, Ordering::SeqCst);
                    if call.arguments["read_only"] == true {
                        let bytes = std::fs::read(&path).map_err(|_| "fixture.read_failed")?;
                        let value: Value =
                            serde_json::from_slice(&bytes).map_err(|_| "fixture.invalid")?;
                        return Ok(NativeTaskDraftResult::new(value, 0));
                    }
                    assert_eq!(call.attempt_ref, "attempt-1");
                    let bytes =
                        serde_json::to_vec(call.arguments).map_err(|_| "fixture.invalid")?;
                    std::fs::write(&path, &bytes).map_err(|_| "fixture.write_failed")?;
                    Ok(NativeTaskDraftResult::committed(
                        json!({"saved": true}),
                        bytes.len() as u64,
                    ))
                },
            )
            .unwrap(),
        ),
    )
    .unwrap();
    let root = adopt(&host, &loan);
    let query = tool_request(&root, PrivateToolOperation::Query);
    assert_eq!(
        invoke(&host, &loan, &root, query.clone()),
        Ok(json!({"state":"absent"}))
    );
    let mut write = tool_request(&root, PrivateToolOperation::Execute);
    write.arguments = json!({"note":"first page"});
    let committed = invoke(&host, &loan, &root, write.clone()).unwrap();
    let host_result = &committed["response"];
    assert_eq!(host_result["status"], "succeeded");
    assert_eq!(host_result["effect"], true);
    assert_eq!(
        host_result["cumulative_usage"]["database_write_bytes"],
        json!({
            "state":"known", "value": serde_json::to_vec(&write.arguments).unwrap().len(),
        })
    );
    assert_eq!(
        host_result["measurement_provenance"][0]["method_ref"],
        "private-tools.native-task-draft.logical.v1"
    );
    assert_eq!(
        invoke(&host, &loan, &root, write.clone()),
        Ok(committed.clone())
    );
    assert_eq!(invoke(&host, &loan, &root, query), Ok(committed));
    write.arguments["note"] = json!("must never replay");
    assert_eq!(invoke(&host, &loan, &root, write), Err(CONFLICT));
    assert_eq!(executed.load(Ordering::SeqCst), 1);

    let mut read = tool_request(&root, PrivateToolOperation::Execute);
    read.attempt_ref = "follow-up".to_owned();
    read.arguments = json!({"read_only": true});
    let reloaded = invoke(&host, &loan, &root, read).unwrap();
    assert_eq!(reloaded["response"]["effect"], false);
    assert_eq!(reloaded["response"]["result"], json!({"note":"first page"}));
    assert_eq!(
        std::fs::read_to_string(&draft_path).unwrap(),
        r#"{"note":"first page"}"#
    );
    assert_eq!(executed.load(Ordering::SeqCst), 2);
    host.retire_root(&loan, &root).unwrap();
    assert_eq!(
        host.status(&caller("instance-a"), loan.loan_id())
            .unwrap()
            .phase,
        PrivateToolLoanPhase::Released
    );
    assert!(
        draft_path.is_file(),
        "returning a tool must not remove the owner's draft"
    );
}

#[test]
fn ambiguous_io_and_validation_are_distinct_and_renderer_cannot_settle_native_attempts() {
    let host = PrivateToolHost::new();
    let (_session, loan) = session_loan(&host);
    host.bind_task_draft(
        &loan,
        Some(
            NativeTaskDraftGrant::new(
                DRAFT,
                vec![(original_binding(), NativeTaskDraftAccess::Write)],
                |call| {
                    if call.attempt_ref == "validation" {
                        return Ok(NativeTaskDraftResult::validation_failed(
                            json!({"error":"start block missing"}),
                        ));
                    }
                    Err("fixture.lost_after_dispatch")
                },
            )
            .unwrap(),
        ),
    )
    .unwrap();
    let root = adopt(&host, &loan);
    let original = tool_request(&root, PrivateToolOperation::Execute);
    let unknown = invoke(&host, &loan, &root, original.clone()).unwrap();
    assert_eq!(unknown["response"]["status"], "outcome_unknown");
    assert_eq!(unknown["response"]["effect"], Value::Null);
    assert_eq!(
        unknown["response"]["cumulative_usage"]["database_write_bytes"]["state"],
        "unknown"
    );
    let live_call = host.lock().unwrap().loans[loan.loan_id()]
        .attempts
        .values()
        .next()
        .unwrap()
        .call
        .clone();
    assert_eq!(
        host.claim_call(
            &authority("instance-a"),
            &serde_json::to_value(&live_call).unwrap()
        ),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(
        host.submit_result(
            &authority("instance-a"),
            result(&live_call, json!({"forged": true}))
        ),
        Err(SCOPE_MISMATCH)
    );
    assert_eq!(invoke(&host, &loan, &root, original), Ok(unknown));
    let mut rejected = tool_request(&root, PrivateToolOperation::Execute);
    rejected.attempt_ref = "validation".to_owned();
    let validation = invoke(&host, &loan, &root, rejected).unwrap();
    assert_eq!(validation["response"]["disposition"], "validation_failed");
    assert_eq!(validation["response"]["effect"], false);
    assert_eq!(
        validation["response"]["cumulative_usage"]["tool_cost_units"]["value"],
        1
    );
}

#[test]
fn cancellation_seals_new_effects_without_discarding_an_in_flight_draft_receipt() {
    let host = PrivateToolHost::new();
    let (_session, loan) = session_loan(&host);
    let (entered, running) = mpsc::channel();
    let (finish, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    host.bind_task_draft(
        &loan,
        Some(
            NativeTaskDraftGrant::new(
                DRAFT,
                vec![(original_binding(), NativeTaskDraftAccess::Write)],
                move |_| {
                    entered.send(()).unwrap();
                    wait.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                    Ok(NativeTaskDraftResult::committed(
                        json!({"finished": true}),
                        0,
                    ))
                },
            )
            .unwrap(),
        ),
    )
    .unwrap();
    let root = adopt(&host, &loan);
    let worker = {
        let (host, loan, root) = (host.clone(), loan.clone(), root.clone());
        thread::spawn(move || {
            invoke(
                &host,
                &loan,
                &root,
                tool_request(&root, PrivateToolOperation::Execute),
            )
        })
    };
    running.recv_timeout(Duration::from_secs(3)).unwrap();
    host.mark_root_cancelled(&loan, &root).unwrap();
    let mut another = tool_request(&root, PrivateToolOperation::Execute);
    another.attempt_ref = "after-cancel".to_owned();
    assert_eq!(
        invoke(&host, &loan, &root, another),
        Err("llm.workbench.private_tool.root_cancelled")
    );
    assert_eq!(
        host.retire_root(&loan, &root),
        Err("llm.workbench.private_tool.resource_operations_pending")
    );
    finish.send(()).unwrap();
    let settled = worker.join().unwrap().unwrap();
    assert_eq!(settled["response"]["effect"], true);
    assert_eq!(
        settled["response"]["cumulative_usage"]["database_write_bytes"]["value"],
        0
    );
    host.retire_root(&loan, &root).unwrap();
}

#[test]
fn captured_image_is_not_provider_delivery_until_exact_attempt_receipt() {
    let host = PrivateToolHost::new();
    let (_session, loan) = session_loan(&host);
    let bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aJ98AAAAASUVORK5CYII=").unwrap();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let owner_sha = sha.clone();
    let owner_bytes = bytes.clone();
    host.bind_task_draft(
        &loan,
        Some(
            NativeTaskDraftGrant::new(
                DRAFT,
                vec![(original_binding(), NativeTaskDraftAccess::Read)],
                move |_| {
                    let image = NativeTaskDraftImage::new(
                        "attachment:source-a",
                        "image/png",
                        &owner_sha,
                        owner_bytes.clone(),
                    )?;
                    Ok(NativeTaskDraftResult::new(json!({"page": 2}), 0).with_inline_image(image))
                },
            )
            .unwrap()
            .with_image_delivery(vec![original_binding()])
            .unwrap(),
        ),
    )
    .unwrap();
    assert_eq!(
        host.task_draft_image_delivery_bindings(&loan).unwrap(),
        vec![original_binding()]
    );
    let root = adopt(&host, &loan);
    let raw_receipt = json!({"attachment_ref":"attachment:source-a", "sha256": sha, "media_type":"image/png",
        "tool_attempt_ref":"attempt-1", "execution_id":root.root_execution_id,
        "provider_attempt_ref":"model-attempt-1", "transport_call_id":"provider-call-1"});
    let record = |raw: Value| {
        host.record_task_draft_vision_inputs(
            &loan,
            &root,
            &root.root_execution_id,
            vec![serde_json::from_value::<TaskDraftVisionInputReceipt>(raw).unwrap()],
        )
    };
    assert_eq!(record(raw_receipt.clone()), Err(SCOPE_MISMATCH));
    let response = invoke(
        &host,
        &loan,
        &root,
        tool_request(&root, PrivateToolOperation::Execute),
    )
    .unwrap();
    assert_eq!(
        response["response"]["result"]["inline_attachment_refs"],
        json!(["attachment:source-a"])
    );
    assert_eq!(response["attachments"][0]["sha256"], sha);
    assert_eq!(
        STANDARD
            .decode(response["attachments"][0]["data_base64"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    assert!(host.delivered_task_draft_images(&loan).unwrap().is_empty());
    let mut forged = raw_receipt.clone();
    forged["sha256"] = json!("a".repeat(64));
    assert_eq!(record(forged), Err(SCOPE_MISMATCH));
    record(raw_receipt.clone()).unwrap();
    record(raw_receipt.clone()).unwrap();
    let mut replacement = raw_receipt.clone();
    replacement["provider_attempt_ref"] = json!("different-provider-attempt");
    assert_eq!(record(replacement), Err(SCOPE_MISMATCH));
    for operation in [
        PrivateToolOperation::Query,
        PrivateToolOperation::Reconcile,
        PrivateToolOperation::Execute,
    ] {
        let replay = invoke(&host, &loan, &root, tool_request(&root, operation)).unwrap();
        assert_eq!(replay["response"], response["response"]);
        assert_eq!(replay["attachments"], json!([]));
        assert_eq!(replay["image_delivery_state"], "receipted");
    }
    host.retire_root(&loan, &root).unwrap();
    assert_eq!(record(raw_receipt), Err(LIFECYCLE));
    assert_eq!(
        host.delivered_task_draft_images(&loan).unwrap(),
        vec![task_draft::TaskDraftDeliveredImage {
            attachment_ref: "attachment:source-a".to_owned(),
            sha256: sha,
        }]
    );
}

fn test_png(index: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[index, 17, 42])
        .unwrap();
    bytes
}

#[test]
fn pending_image_budget_reuses_pixels_only_after_exact_provider_ack() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let host = PrivateToolHost::new();
    let (_session, loan) = session_loan(&host);
    let images: Vec<_> = (0..9).map(test_png).collect();
    let cap = images.iter().map(Vec::len).max().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let owner_calls = Arc::clone(&calls);
    let owner_images = images.clone();
    host.bind_task_draft(
        &loan,
        Some(
            NativeTaskDraftGrant::new(
                DRAFT,
                vec![(original_binding(), NativeTaskDraftAccess::Read)],
                move |call| {
                    owner_calls.fetch_add(1, Ordering::SeqCst);
                    let index = call.arguments["index"].as_u64().unwrap() as usize;
                    let bytes = owner_images[index].clone();
                    let digest = format!("{:x}", Sha256::digest(&bytes));
                    let image = NativeTaskDraftImage::new(
                        call.arguments["ref"].as_str().unwrap(),
                        "image/png",
                        &digest,
                        bytes,
                    )?;
                    Ok(NativeTaskDraftResult::new(json!({"page": index}), 0)
                        .with_inline_image(image))
                },
            )
            .unwrap()
            .with_image_delivery(vec![original_binding()])
            .unwrap(),
        ),
    )
    .unwrap();
    lookup_loan_mut(&mut host.lock().unwrap(), &loan)
        .unwrap()
        .task_draft_images
        .set_pending_limit_for_test(cap);
    let root = adopt(&host, &loan);
    let pending_bytes = || {
        lookup_loan_mut(&mut host.lock().unwrap(), &loan)
            .unwrap()
            .task_draft_images
            .pending_bytes_for_test()
    };
    let request = |attempt: usize, index: usize, attachment_ref: &str| {
        let mut request = tool_request(&root, PrivateToolOperation::Execute);
        request.attempt_ref = format!("attempt-{attempt}");
        request.idempotency_key = format!("attempt-idempotency-{attempt}");
        request.arguments = json!({"index":index, "ref":attachment_ref});
        request
    };
    let execute =
        |request: &GenericTransportRequest| invoke(&host, &loan, &root, request.clone()).unwrap();
    let delivered_pixels = |response: &Value, index: usize| {
        assert_eq!(response["response"]["status"], "succeeded");
        assert!(response.get("image_delivery_state").is_none());
        assert_eq!(
            STANDARD
                .decode(response["attachments"][0]["data_base64"].as_str().unwrap())
                .unwrap(),
            images[index]
        );
    };
    let receipt = |request: &GenericTransportRequest, response: &Value| {
        let wire = &response["attachments"][0];
        json!({"attachment_ref":wire["attachment_ref"], "sha256":wire["sha256"], "media_type":wire["media_type"],
            "tool_attempt_ref":request.attempt_ref, "execution_id":root.root_execution_id,
            "provider_attempt_ref":format!("model-{}", request.attempt_ref), "transport_call_id":format!("wire-{}", request.attempt_ref)})
    };
    let record = |raw: Vec<Value>| {
        host.record_task_draft_vision_inputs(
            &loan,
            &root,
            &root.root_execution_id,
            raw.into_iter()
                .map(|value| serde_json::from_value(value).unwrap())
                .collect(),
        )
    };

    let first = request(1, 0, "attachment:page-0");
    let again = request(2, 0, "attachment:page-0");
    let alias = request(3, 0, "attachment:page-0-alias");
    let mut receipts = Vec::new();
    for original in [&first, &again, &alias] {
        let response = execute(original);
        delivered_pixels(&response, 0);
        assert_eq!(pending_bytes(), images[0].len());
        receipts.push(receipt(original, &response));
    }
    let mut malformed = receipts[1].clone();
    malformed["sha256"] = json!("a".repeat(64));
    assert_eq!(
        record(vec![receipts[0].clone(), malformed]),
        Err(SCOPE_MISMATCH)
    );
    assert!(host.delivered_task_draft_images(&loan).unwrap().is_empty());

    let blocked_request = request(4, 1, "attachment:page-1");
    let blocked = execute(&blocked_request);
    assert_eq!(blocked["response"]["status"], "outcome_unknown");
    assert_eq!(blocked["attachments"], json!([]));
    record(vec![receipts[0].clone()]).unwrap();
    let mut reused_wire = receipts[0].clone();
    reused_wire["tool_attempt_ref"] = receipts[1]["tool_attempt_ref"].clone();
    assert_eq!(record(vec![reused_wire]), Err(SCOPE_MISMATCH));
    assert_eq!(pending_bytes(), images[0].len());
    record(receipts).unwrap();
    assert_eq!(pending_bytes(), 0);

    let called = calls.load(Ordering::SeqCst);
    assert_eq!(execute(&blocked_request), blocked);
    assert_eq!(calls.load(Ordering::SeqCst), called);
    let rebound = execute(&request(5, 1, "attachment:page-0"));
    assert_eq!(rebound["response"]["status"], "outcome_unknown");
    assert_eq!(pending_bytes(), 0);

    assert!(images[1..8].iter().map(Vec::len).sum::<usize>() > cap);
    for index in 1..8 {
        let original = request(index + 5, index, &format!("attachment:page-{index}"));
        let response = execute(&original);
        delivered_pixels(&response, index);
        record(vec![receipt(&original, &response)]).unwrap();
        assert_eq!(pending_bytes(), 0);
    }
    let unconfirmed = execute(&request(13, 8, "attachment:page-8"));
    delivered_pixels(&unconfirmed, 8);
    assert_eq!(pending_bytes(), images[8].len());
    host.retire_root(&loan, &root).unwrap();
    assert_eq!(pending_bytes(), 0);
    let delivered = host.delivered_task_draft_images(&loan).unwrap();
    assert_eq!(delivered.len(), 9);
    assert!(
        !delivered
            .iter()
            .any(|item| item.attachment_ref == "attachment:page-8")
    );
}
