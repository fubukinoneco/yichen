use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserServiceElementRef, BrowserServiceFindResult, BrowserServicePageRef, SafeValue,
    YichenToolAuditRecord, YichenToolCallResult, YichenToolCallStatus, YichenToolCatalogBinding,
    YichenToolGatewayDescribeRequest, YichenToolGatewayInvokeRequest, YichenToolGatewayPreparation,
    YichenToolGatewayPrepareRequest, YichenToolGatewaySearchRequest, YichenToolIdentityKind,
    YichenToolPreparationStatus, YichenToolWorkspaceScope,
};
use yichen_runtime::DataDirectory;
use yichen_tool_executor::{SystemToolClock, ToolAuditWriteError, YichenToolAuditPort};
use yichen_tool_gateway::{EmptyTaskQueryPort, ToolGatewayErrorKind, YichenToolGateway};
use yichen_tool_registry::{YichenToolCallerPrincipal, YichenToolVisibilityContext};
use yichen_transfer::ConversationAttachmentStore;

use super::loopback::LoopbackFixture;
use crate::auth::DesktopIdentityState;
use crate::browser::authenticated_browser_context;
use crate::browser_service::BrowserServiceHost;
use crate::browser_service::network::BrowserNavigationGrant;
use crate::browser_service::settings::canonical_http_origin;
use crate::browser_service::yichen_tools::{
    BROWSER_PROVIDER_MODULE, yichen_tool_handlers, yichen_tool_package,
};
use crate::ipc;
use crate::mode::DesktopModeState;

const PACKAGE: &str = "browser.service";
const TRACE: &str = "0123456789abcdef0123456789abcdef";
const FIXTURE_ERROR: &str = "browser_service.real_e2e_standard_tools_failed";

struct LoopbackPermit {
    workspace: String,
    command: String,
    destination: String,
    grant: BrowserNavigationGrant,
}

static ACTIVE_PERMIT: Mutex<Option<LoopbackPermit>> = Mutex::new(None);

struct PermitGuard(String);

impl Drop for PermitGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE_PERMIT.lock()
            && active
                .as_ref()
                .is_some_and(|permit| permit.command == self.0)
        {
            *active = None;
        }
    }
}

/// Available only inside this feature's isolated process and exact native call.
pub(in crate::browser_service) fn take_loopback_grant(
    workspace: &str,
    command: &str,
    destination: &str,
) -> Option<BrowserNavigationGrant> {
    if !super::requested() {
        return None;
    }
    let mut active = ACTIVE_PERMIT.lock().ok()?;
    take_matching_grant(&mut active, (workspace, command, destination))
}

fn take_matching_grant(
    active: &mut Option<LoopbackPermit>,
    call: (&str, &str, &str),
) -> Option<BrowserNavigationGrant> {
    active
        .take_if(|permit| {
            (
                permit.workspace.as_str(),
                permit.command.as_str(),
                permit.destination.as_str(),
            ) == call
        })
        .map(|permit| permit.grant)
}

struct Endpoint {
    url: String,
    grant: BrowserNavigationGrant,
}

impl Endpoint {
    fn new(fixture: &LoopbackFixture, path: &'static str) -> Result<Self, &'static str> {
        let url = fixture.url(path)?;
        let grant = fixture.grant(&url)?;
        Ok(Self { url, grant })
    }

    fn permit(&self, workspace: &str, command: &str) -> Result<PermitGuard, &'static str> {
        let mut active = ACTIVE_PERMIT.lock().map_err(|_| FIXTURE_ERROR)?;
        if active.is_some() {
            return Err(FIXTURE_ERROR);
        }
        *active = Some(LoopbackPermit {
            workspace: workspace.to_owned(),
            command: command.to_owned(),
            destination: self.url.clone(),
            grant: self.grant.clone(),
        });
        Ok(PermitGuard(command.to_owned()))
    }
}

#[derive(Default)]
struct FixtureAudit(usize);

impl YichenToolAuditPort for FixtureAudit {
    fn append(&mut self, _: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> {
        self.0 += 1;
        Ok(())
    }
}

type Gateway = YichenToolGateway<FixtureAudit, SystemToolClock, EmptyTaskQueryPort>;

struct Driver {
    gateway: Gateway,
    visibility: YichenToolVisibilityContext,
    catalog: YichenToolCatalogBinding,
    catalog_count: usize,
}

fn fail(step: &str, detail: impl std::fmt::Debug) -> &'static str {
    eprintln!("YICHEN-BROWSER-SERVICE-STANDARD-TOOLS:{step}:{detail:?}");
    FIXTURE_ERROR
}

fn stage(tool: &str, phase: &str) {
    eprintln!("YICHEN-BROWSER-SERVICE-STANDARD-TOOLS-STAGE:{tool}:{phase}");
}

fn check(ok: bool, step: &str) -> Result<(), &'static str> {
    if ok {
        Ok(())
    } else {
        Err(fail(step, "assertion_failed"))
    }
}

impl Driver {
    fn new(app: &AppHandle, person: &str) -> Result<Self, &'static str> {
        let workspace = format!("browser-real-e2e-{}", ipc::random_hex(16)?);
        let visibility = YichenToolVisibilityContext {
            actor_id: person.to_owned(),
            workspace_id: workspace.clone(),
            caller_principal: YichenToolCallerPrincipal::module("module.beichen.local", workspace)
                .map_err(|error| fail("scope", error))?,
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: Some(BTreeSet::from([BROWSER_PROVIDER_MODULE.to_owned()])),
            granted_permissions: BTreeSet::new(),
        };
        let package = yichen_tool_package()?;
        let expected = package
            .tools
            .iter()
            .map(|tool| tool.tool_id.clone())
            .collect::<BTreeSet<_>>();
        let mut gateway =
            Gateway::new(FixtureAudit::default(), SystemToolClock, EmptyTaskQueryPort);
        gateway
            .replace_packages(vec![package])
            .map_err(|error| fail("registry", error))?;
        for (tool_id, handler) in yichen_tool_handlers(Arc::new(Mutex::new(Some(app.clone()))))? {
            gateway
                .register_handler(tool_id, handler)
                .map_err(|error| fail("handler", error))?;
        }
        let request = YichenToolGatewaySearchRequest {
            query: None,
            package_id: Some(PACKAGE.to_owned()),
            limit: 32,
            cursor: None,
        };
        let mut ungranted = visibility.clone();
        ungranted.visible_provider_modules = Some(BTreeSet::new());
        let hidden = gateway
            .search(&ungranted, &request)
            .map_err(|error| fail("ungranted_search", error))?;
        check(hidden.tools.is_empty(), "ungranted_search")?;
        let visible = gateway
            .search(&visibility, &request)
            .map_err(|error| fail("search", error))?;
        let actual = visible
            .tools
            .iter()
            .map(|tool| tool.tool_id.clone())
            .collect::<BTreeSet<_>>();
        check(
            visible.tools.len() == expected.len() && actual == expected,
            "standard_catalog",
        )?;
        Ok(Self {
            gateway,
            visibility,
            catalog: visible.catalog,
            catalog_count: actual.len(),
        })
    }

    fn preparation_request(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<YichenToolGatewayPrepareRequest, &'static str> {
        let tool_id = format!("{PACKAGE}.{name}");
        let disclosed = self
            .gateway
            .describe(
                &self.visibility,
                &YichenToolGatewayDescribeRequest {
                    catalog: self.catalog.clone(),
                    tool_id: tool_id.clone(),
                },
            )
            .map_err(|error| fail(name, error))?;
        check(disclosed.definition.tool_id == tool_id, name)?;
        Ok(YichenToolGatewayPrepareRequest {
            invocation_id: format!("call_{}", ipc::random_hex(16)?),
            tool_id,
            catalog: self.catalog.clone(),
            disclosure: disclosed.receipt,
            arguments,
            idempotency: None,
        })
    }

    fn prepare(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<(String, YichenToolGatewayPreparation), &'static str> {
        let request = self.preparation_request(name, arguments)?;
        let plan = self
            .gateway
            .prepare(&self.visibility, &request, TRACE)
            .map_err(|error| fail(name, error))?;
        Ok((request.invocation_id, plan))
    }

    fn schema_rejected(&mut self, name: &str, arguments: Value) -> Result<(), &'static str> {
        let request = self.preparation_request(name, arguments)?;
        let attempt = self.gateway.prepare(&self.visibility, &request, TRACE);
        check(
            matches!(attempt, Err(error) if error.kind() == ToolGatewayErrorKind::SchemaRejected),
            name,
        )
    }

    fn confirmation_rejected(&mut self, name: &str, arguments: Value) -> Result<(), &'static str> {
        let (_, plan) = self.prepare(name, arguments)?;
        check(
            plan.status == YichenToolPreparationStatus::ConfirmationRequired,
            name,
        )?;
        let attempt = self.gateway.invoke(
            &self.visibility,
            &YichenToolGatewayInvokeRequest {
                preparation_id: plan.preparation_id,
                user_confirmed: false,
            },
            TRACE,
        );
        check(
            matches!(attempt, Err(error) if error.kind() == ToolGatewayErrorKind::ConfirmationRequired),
            name,
        )
    }

    fn invoke(
        &mut self,
        name: &str,
        arguments: Value,
        confirmed: bool,
        endpoint: Option<&Endpoint>,
    ) -> Result<YichenToolCallResult, &'static str> {
        stage(name, "invoke");
        let (call_id, plan) = self.prepare(name, arguments)?;
        let expected = if confirmed {
            YichenToolPreparationStatus::ConfirmationRequired
        } else {
            YichenToolPreparationStatus::Ready
        };
        check(plan.status == expected, name)?;
        let _permit = endpoint
            .map(|endpoint| endpoint.permit(&self.visibility.workspace_id, &call_id))
            .transpose()?;
        let result = self
            .gateway
            .invoke(
                &self.visibility,
                &YichenToolGatewayInvokeRequest {
                    preparation_id: plan.preparation_id,
                    user_confirmed: confirmed,
                },
                TRACE,
            )
            .map_err(|error| fail(name, error))?;
        result.validate().map_err(|error| fail(name, error))?;
        check(
            result.call_id == call_id && result.tool_id == format!("{PACKAGE}.{name}"),
            name,
        )?;
        Ok(result)
    }

    fn call(&mut self, name: &str, args: Value) -> Result<Value, &'static str> {
        succeeded(self.invoke(name, args, false, None)?)
    }

    fn with_endpoint(
        &mut self,
        name: &str,
        args: Value,
        endpoint: &Endpoint,
    ) -> Result<Value, &'static str> {
        succeeded(self.invoke(name, args, false, Some(endpoint))?)
    }
}

fn succeeded(result: YichenToolCallResult) -> Result<Value, &'static str> {
    if result.status != YichenToolCallStatus::Succeeded {
        return Err(fail(
            &result.tool_id,
            result.error.as_ref().map(|error| error.code.as_str()),
        ));
    }
    let output = result
        .output
        .ok_or_else(|| fail(&result.tool_id, "missing_output"))?;
    let context = &output["outcome"]["data"]["context"];
    check(
        output["command_id"] == result.call_id
            && output["outcome"]["status"] == "succeeded"
            && context["disposition"] == "succeeded"
            && context["outcome_known"] == true
            && context["receipt_ref"]
                .as_str()
                .is_some_and(|receipt| receipt.starts_with("browser-receipt-")),
        &result.tool_id,
    )?;
    stage(&result.tool_id, "receipt_ok");
    Ok(output)
}

fn known_refusal(result: YichenToolCallResult, code: &str) -> Result<(), &'static str> {
    let step = result.tool_id.as_str();
    check(
        result.status == YichenToolCallStatus::Failed && result.output.is_none(),
        step,
    )?;
    let error = result.error.ok_or_else(|| fail(step, "missing_error"))?;
    if error.code != code {
        return Err(fail(step, error.code));
    }
    check(
        error.safe_params.get("outcome_known") == Some(&SafeValue::Boolean(true))
            && matches!(error.safe_params.get("receipt_ref"),
                Some(SafeValue::String(receipt)) if receipt.starts_with("browser-receipt-")),
        step,
    )?;
    stage(step, "expected_refusal");
    Ok(())
}

fn data(output: &Value) -> &Value {
    &output["outcome"]["data"]
}

pub(super) async fn run(
    app: &AppHandle,
    fixture: &LoopbackFixture,
    data_root: &Path,
) -> Result<Value, &'static str> {
    let owner = authenticated_browser_context(&app.state::<DesktopIdentityState>())?
        .ok_or("browser_service.real_e2e_standard_tools_isolated_identity_required")?;
    check(
        owner
            .identity_directory
            .canonicalize()
            .is_ok_and(|path| path.starts_with(data_root)),
        "isolated_identity",
    )?;
    let start = Endpoint::new(fixture, "/check")?;
    let next = Endpoint::new(fixture, "/standard-next")?;
    let uploads = data_root
        .join(DataDirectory::BeichenSidecar.relative_path())
        .join(&owner.person_id)
        .join("uploads");
    let app = app.clone();
    // The real handlers synchronously enter the native async host. Leave the
    // async task before invoking them so the WebView main thread remains free.
    tauri::async_runtime::spawn_blocking(move || {
        let mut driver = Driver::new(&app, &owner.person_id)?;
        driver.schema_rejected(
            "browser_acquire",
            json!({
                "intent": "visual_verification", "profile_path": "not-authorized",
            }),
        )?;
        let acquired = driver.call("browser_acquire", json!({"intent": "visual_verification"}))?;
        let lease = &data(&acquired)["lease"]["lease"];
        check(lease.is_object(), "acquire_lease")?;
        let work = exercise_lease(&mut driver, &app, &uploads, lease, &start, &next);
        // Run the same standard release on errors, never infer release from close.
        let released = driver.call(
            "browser_release",
            json!({"lease": lease, "reason": "caller_finished"}),
        );
        let (mut evidence, remaining_page) = work?;
        let released = released?;
        let cleanup = &data(&released)["cleanup"];
        check(
            cleanup["lease"] == *lease
                && cleanup["disposition"] == "released"
                && cleanup["closed_pages"] == json!([remaining_page]),
            "release_cleanup",
        )?;
        known_refusal(
            driver.invoke("browser_status", json!({"lease": lease}), false, None)?,
            "browser_service.lease_expired",
        )?;
        evidence["release_closed_owned_page"] = json!(true);
        evidence["released_lease_rejected"] = json!(true);
        Ok(evidence)
    })
    .await
    .map_err(|_| fail("blocking_driver", "join_failed"))?
}

fn exercise_lease(
    driver: &mut Driver,
    app: &AppHandle,
    uploads: &Path,
    lease: &Value,
    start: &Endpoint,
    next: &Endpoint,
) -> Result<(Value, Value), &'static str> {
    let open_args = json!({"lease": lease, "destination": start.url});
    known_refusal(
        driver.invoke("browser_open", open_args.clone(), false, None)?,
        "browser_service.network_policy_denied",
    )?;
    let opened = driver.with_endpoint("browser_open", open_args, start)?;
    let page_snapshot = &data(&opened)["page"];
    let page = &page_snapshot["page"];
    check(
        page_snapshot["ready"] == true && page_snapshot["current_url"] == start.url,
        "open_ready",
    )?;
    let observed = driver.call(
        "browser_observe",
        json!({
            "lease": lease, "page": page, "observation": "combined",
        }),
    )?;
    check(
        observed["artifact_contents"][0]["content"]
            .as_str()
            .is_some_and(|content| content.contains("Activate") && !content.contains("Activated")),
        "observe_content",
    )?;
    let matches = find_exact(driver, lease, page, "Activate", "button")?;
    check(matches.len() == 1, "find_plain_button_exact")?;
    let action =
        json!({"lease": lease, "page": page, "action": {"kind": "click", "element": matches[0]}});
    driver.confirmation_rejected("browser_act", action.clone())?;
    succeeded(driver.invoke("browser_act", action, true, None)?)?;
    let waited = driver.call("browser_wait", json!({
        "lease": lease, "page": page, "condition": {"kind": "text_present", "text": "Activated"},
        "timeout_ms": 3_000,
    }))?;
    check(
        data(&waited)["condition_met"] == true,
        "click_changed_document",
    )?;
    driver.schema_rejected(
        "browser_capture",
        json!({
            "lease": lease, "page": page, "area": {"kind": "full_page"},
        }),
    )?;
    let capture = driver.call(
        "browser_capture",
        json!({
            "lease": lease, "page": page, "area": {"kind": "viewport"},
        }),
    )?;
    let capture_evidence = verify_capture(app, uploads, &driver.visibility, page, &capture)?;
    let artifact = &data(&capture)["artifact"];
    let operation = &artifact["provenance"]["operation"];
    let capture_receipt = &data(&capture)["context"]["receipt_ref"];
    let status = driver.call("browser_status", json!({"lease": lease}))?;
    check(
        data(&status)["lease"]["pages"] == json!([page])
            && data(&status)["operations"]
                .as_array()
                .is_some_and(|operations| {
                    operations.iter().any(|entry| {
                        &entry["operation"] == operation && &entry["receipt_ref"] == capture_receipt
                    })
                }),
        "status_receipt",
    )?;
    for method in ["browser_reconcile", "browser_cancel"] {
        let closure = driver.call(method, json!({"lease": lease, "operation": operation}))?;
        let recorded = &data(&closure)["operation"];
        check(
            recorded["state"] == "settled"
                && recorded["disposition"] == "succeeded"
                && &recorded["receipt_ref"] == capture_receipt,
            method,
        )?;
    }
    let source = driver.call(
        "browser_dom_source_fragment",
        json!({
            "lease": lease, "page": page, "offset_bytes": 0, "max_bytes": 65_536,
        }),
    )?;
    check(
        data(&source)["fragment"].as_str().is_some_and(|fragment| {
            fragment.contains("Activated") && !fragment.contains("onclick")
        }),
        "sanitized_dom",
    )?;
    known_refusal(driver.invoke("browser_extract", json!({
        "lease": lease, "page": page, "recipe_ref": "isolated-recipe-not-configured", "parameters": {},
    }), true, None)?, "browser_service.recipe_not_configured")?;
    let extraction = exercise_managed_extract(app, driver, lease, page, &start.url)?;
    let refreshed = driver.call("browser_refresh", json!({"lease": lease, "page": page}))?;
    let refreshed_page = &data(&refreshed)["page"];
    check(
        refreshed_page["current_url"] == start.url
            && refreshed_page["document_generation"] != page_snapshot["document_generation"],
        "refresh_generation",
    )?;
    let navigated = driver.with_endpoint(
        "browser_navigate",
        json!({
            "lease": lease, "page": refreshed_page["page"], "destination": next.url,
        }),
        next,
    )?;
    let navigated_page = &data(&navigated)["page"];
    check(
        navigated_page["current_url"] == next.url
            && navigated_page["document_generation"] != refreshed_page["document_generation"],
        "navigate_generation",
    )?;
    let closed_page = &navigated_page["page"];
    for (text, role, count, step) in [
        ("Named fixture action", "button", 1, "find_explicit_label_exact"),
        ("Seeded input value", "textbox", 1, "find_input_value_exact"),
        ("Named fixture", "button", 0, "find_substring_not_exact"),
    ] {
        let matches = find_exact(driver, lease, closed_page, text, role)?;
        check(matches.len() == count, step)?;
    }
    let closed = driver.call(
        "browser_close",
        json!({"lease": lease, "page": closed_page}),
    )?;
    check(
        data(&closed)["page"]["load_state"] == "closed",
        "close_page",
    )?;
    known_refusal(
        driver.invoke(
            "browser_capture",
            json!({
                "lease": lease, "page": closed_page, "area": {"kind": "viewport"},
            }),
            false,
            None,
        )?,
        "browser_service.stale_generation",
    )?;
    let remaining = driver.with_endpoint(
        "browser_open",
        json!({
            "lease": lease, "destination": start.url,
        }),
        start,
    )?;
    Ok((
        json!({
            "status": "passed",
            "scope": "isolated_native_standard_gateway_no_model",
            "catalog_methods": driver.catalog_count,
            "successful_methods": [
                "acquire", "open", "observe", "find", "act", "wait", "capture", "status",
                "reconcile", "dom_source_fragment", "extract", "refresh", "navigate", "close", "release",
            ],
            "cancel": "settled_operation_receipt_only",
            "extract": extraction,
            "ungranted_discovery_hidden": true,
            "private_network_open_refused_without_fixture_grant": true,
            "arbitrary_profile_argument_refused": true,
            "full_page_capture_refused": true,
            "unconfirmed_click_refused": true,
            "closed_page_generation_refused": true,
            "find_exact": ["plain_button", "explicit_label", "input_value", "substring_refused"],
            "capture": capture_evidence,
        }),
        data(&remaining)["page"]["page"].clone(),
    ))
}

fn find_exact(
    driver: &mut Driver,
    lease: &Value,
    page: &Value,
    text: &str,
    role: &str,
) -> Result<Vec<BrowserServiceElementRef>, &'static str> {
    let expected_page: BrowserServicePageRef = serde_json::from_value(page.clone())
        .map_err(|_| fail("find", "invalid_requested_page"))?;
    let found = driver.call(
        "browser_find",
        json!({
            "lease": lease, "page": page,
            "query": {"text": text, "semantic_role": role, "exact": true},
            "maximum_matches": 2,
        }),
    )?;
    let payload = data(&found);
    let result: BrowserServiceFindResult = serde_json::from_value(payload.clone()).map_err(|_| {
        let known_keys = ["context", "page", "matches"]
            .into_iter()
            .filter(|key| payload.get(*key).is_some())
            .collect::<Vec<_>>();
        fail("find_invalid_result", known_keys)
    })?;
    check(
        result.page.as_ref().is_some_and(|snapshot| {
            snapshot.ready
                && snapshot.page == expected_page
                && result.matches.iter().all(|element| {
                    element.page == expected_page
                        && element.document_generation == snapshot.document_generation
                })
        }),
        "find_current_page",
    )?;
    Ok(result.matches)
}

fn exercise_managed_extract(
    app: &AppHandle,
    driver: &mut Driver,
    lease: &Value,
    page: &Value,
    page_url: &str,
) -> Result<Value, &'static str> {
    const RECIPE_ID: &str = "isolated-viewport-observe";
    const RECIPE_REF: &str = "isolated-viewport-observe@1";
    const EMPTY: &[u8] = br#"{"schema_version":1,"recipes":[]}"#;
    let identity = app.state::<DesktopIdentityState>();
    let mode = app.state::<DesktopModeState>();
    let host = app.state::<BrowserServiceHost>();
    let before = host.managed_recipe_snapshot(&identity, &mode)?;
    let empty_digest = hex::encode(Sha256::digest(EMPTY));
    check(
        before.recipe_count == 0 && before.content_digest == empty_digest,
        "fixture_recipe_registry_empty",
    )?;
    // This exact-origin fixture has one observation and no navigation or
    // interaction steps. It uses the host's existing viewport/zoom setup.
    let recipe = serde_json::to_vec(&json!({
        "schema_version": 1,
        "recipes": [{
            "recipe_id": RECIPE_ID,
            "version": 1,
            "origins": [canonical_http_origin(page_url)?],
            "steps": [{"kind": "observe", "max_text_bytes": 1_024}],
            "limits": {
                "viewport": {"width_px": 1_280, "height_px": 720}, "zoom_percent": 100,
                "max_pages": 1, "max_records": 2, "max_actions": 1, "max_duration_ms": 6_000,
            },
            "termination": {"kind": "single_pass"},
        }],
    }))
    .map_err(|_| fail("extract", "fixture_recipe_encoding_failed"))?;
    let installed =
        host.replace_managed_recipes(&identity, &mode, &before.content_digest, &recipe)?;
    let observed = (|| {
        check(installed.recipe_count == 1, "fixture_recipe_installed")?;
        let arguments =
            json!({"lease": lease, "page": page, "recipe_ref": RECIPE_REF, "parameters": {}});
        driver.confirmation_rejected("browser_extract", arguments.clone())?;
        let extracted = succeeded(driver.invoke("browser_extract", arguments, true, None)?)?;
        let result = data(&extracted);
        let checkpoint = &result["checkpoint"];
        check(
            checkpoint["recipe_ref"] == RECIPE_REF
                && checkpoint["page"] == *page
                && checkpoint["document_generation"] == result["page"]["document_generation"]
                && checkpoint["termination"] == "completed"
                && checkpoint["completed_steps"] == 1
                && checkpoint["pages_processed"] == 1
                && checkpoint["records_emitted"] == 1,
            "extract_checkpoint",
        )?;
        let receipt = &result["artifact"];
        let item = &extracted["artifact_contents"][0];
        let content = item["content"]
            .as_str()
            .ok_or_else(|| fail("extract", "missing_artifact_content"))?;
        let digest = hex::encode(Sha256::digest(content.as_bytes()));
        check(
            item["artifact_ref"] == receipt["artifact_ref"]
                && item["media_type"] == "application/json"
                && receipt["kind"] == "extraction"
                && receipt["content_digest"] == digest
                && receipt["byte_length"].as_u64() == Some(content.len() as u64)
                && receipt["provenance"]["page"] == *page
                && receipt["provenance"]["final_url"] == page_url,
            "extract_artifact_receipt",
        )?;
        let decoded: Value =
            serde_json::from_str(content).map_err(|_| fail("extract", "invalid_artifact_json"))?;
        check(
            decoded["recipe_ref"] == RECIPE_REF
                && decoded["termination"] == "completed"
                && decoded["records"].as_array().is_some_and(|records| {
                    records.len() == 1
                        && records[0]["kind"] == "observation"
                        && records[0]["url"] == page_url
                        && records[0]["visible_text"]
                            .as_str()
                            .is_some_and(|text| text.contains("Activated"))
                }),
            "extract_observed_live_text",
        )?;
        Ok(json!({
            "read_only_recipe": "completed", "records_emitted": 1, "content_digest": digest,
            "unconfigured_recipe_refused": true, "unconfirmed_recipe_refused": true,
        }))
    })();
    let restored =
        host.replace_managed_recipes(&identity, &mode, &installed.content_digest, EMPTY)?;
    check(restored == before, "fixture_recipe_registry_restored")?;
    observed
}

fn verify_capture(
    app: &AppHandle,
    uploads: &Path,
    visibility: &YichenToolVisibilityContext,
    page: &Value,
    capture: &Value,
) -> Result<Value, &'static str> {
    let attachments = capture["_response_attachments"]
        .as_array()
        .ok_or_else(|| fail("capture", "missing_attachment"))?;
    check(attachments.len() == 1, "capture_attachment_count")?;
    let attachment = &attachments[0];
    let attachment_id = attachment["attachment_id"]
        .as_str()
        .ok_or_else(|| fail("capture", "missing_attachment_id"))?;
    let evidence = (|| {
        let artifact = &data(capture)["artifact"];
        let image_size = &data(capture)["image_size"];
        let provenance = &artifact["provenance"];
        let metadata = &attachment["metadata"];
        check(
            metadata["yichen_browser_service"] == true
                && metadata["owner_person_id"] == visibility.actor_id
                && metadata["workspace_id"] == visibility.workspace_id
                && metadata["artifact_ref"] == artifact["artifact_ref"]
                && metadata["content_digest"] == artifact["content_digest"]
                && metadata["provenance"] == *provenance
                && provenance["page"] == *page
                && provenance["document_generation"]
                    == data(capture)["page"]["document_generation"]
                && attachment["mime_type"] == "image/png"
                && attachment["size_bytes"] == artifact["byte_length"],
            "capture_provenance",
        )?;
        let locator = &attachment["locators"][0];
        check(
            locator["kind"] == "local_path" && locator["temporary"] == true,
            "capture_locator",
        )?;
        let path = locator["value"]
            .as_str()
            .ok_or_else(|| fail("capture", "missing_locator"))?;
        let path = fs::canonicalize(path).map_err(|_| fail("capture", "locator_unavailable"))?;
        let uploads = uploads
            .canonicalize()
            .map_err(|_| fail("capture", "uploads_unavailable"))?;
        let length = fs::metadata(&path)
            .map_err(|_| fail("capture", "metadata_unavailable"))?
            .len();
        check(
            path.parent() == Some(uploads.as_path())
                && (1..=8 * 1024 * 1024).contains(&length)
                && artifact["byte_length"] == length,
            "capture_owned_bounded_file",
        )?;
        let png = fs::read(path).map_err(|_| fail("capture", "png_unavailable"))?;
        let digest = hex::encode(Sha256::digest(&png));
        check(artifact["content_digest"] == digest, "capture_digest")?;
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .map_err(|_| fail("capture", "invalid_png"))?
            .into_rgba8();
        let first = decoded.pixels().next();
        check(
            image_size["width_px"] == decoded.width()
                && image_size["height_px"] == decoded.height()
                && first.is_some_and(|first| decoded.pixels().any(|pixel| pixel != first)),
            "capture_real_pixels",
        )?;
        Ok(json!({
            "content_digest": digest, "byte_length": length,
            "width_px": decoded.width(), "height_px": decoded.height(), "nonblank": true,
            "owner_workspace_bound": true,
        }))
    })();
    let cleanup = app
        .state::<ConversationAttachmentStore>()
        .discard(&visibility.actor_id, attachment_id, ipc::unix_time_ms()?)
        .map_err(|_| fail("capture", "attachment_discard_failed"));
    evidence.and_then(|evidence| cleanup.map(|()| evidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_grant_requires_exact_call_and_is_consumed_once() {
        let exact = ("workspace-a", "call-a", "http://127.0.0.1:32101/check");
        let mut active = Some(LoopbackPermit {
            workspace: exact.0.to_owned(),
            command: exact.1.to_owned(),
            destination: exact.2.to_owned(),
            grant: BrowserNavigationGrant::for_registered_loopback(exact.2, 32101).unwrap(),
        });
        for mismatch in [
            ("workspace-b", exact.1, exact.2),
            (exact.0, "call-b", exact.2),
            (exact.0, exact.1, "http://127.0.0.1:32101/elsewhere"),
            (exact.0, exact.1, "http://127.0.0.1:32102/check"),
        ] {
            assert!(take_matching_grant(&mut active, mismatch).is_none());
        }
        let grant = take_matching_grant(&mut active, exact).unwrap();
        assert!(grant.permits(&exact.2.parse().unwrap()));
        assert!(take_matching_grant(&mut active, exact).is_none());
    }
}
