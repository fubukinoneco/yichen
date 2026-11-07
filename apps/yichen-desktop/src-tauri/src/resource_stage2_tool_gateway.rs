use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{
    LlmWorkbenchToolExecutionAuthority, RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME,
    RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME, RESOURCE_STAGE2_READ_TOOL_NAME,
    RESOURCE_STAGE2_SUBMIT_TOOL_NAME, RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME,
    RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME, RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME,
    RESOURCE_STAGE2_WRITE_TOOL_NAME, ResourceStage2ArtifactWrite,
    ResourceStage2AuthoringTargetKind, ResourceStage2BaiduBaikeCandidate,
    ResourceStage2BaiduBaikeReadRequest, ResourceStage2BaiduBaikeReadResult,
    ResourceStage2BaiduBaikeSearchRequest, ResourceStage2BaiduBaikeSearchResult,
    ResourceStage2CandidateStatus, ResourceStage2FieldWrite, ResourceStage2NodeSubmitRequest,
    ResourceStage2ReadRequest, ResourceStage2ToolBindingMode, ResourceStage2ToolTrustedContext,
    ResourceStage2WebPageReadRequest, ResourceStage2WebPageReadResult,
    ResourceStage2WikipediaCandidate, ResourceStage2WikipediaReadRequest,
    ResourceStage2WikipediaReadResult, ResourceStage2WikipediaSearchRequest,
    ResourceStage2WikipediaSearchResult, ResourceStage2WriteAction, ResourceStage2WriteRequest,
    SidecarHostRequest,
};
use yichen_resource::PostgresResourceIdentityStore;
use yichen_resource::stage2::{
    PostgresStage2ExecutionStore, Stage2DomainError, Stage2DomainErrorKind, Stage2ExecutionStore,
    Stage2ToolBinding, Stage2ToolService, Stage2ToolStore,
};
use yichen_resource::stage2_storage::Stage2ExecutionAuthority;

pub(crate) const LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION: &str =
    "llm.workbench.tool_packages.call";

const INVALID_OPERATION: &str = "resource.stage2_host.invalid_operation";
const INVALID_REQUEST: &str = "resource.stage2_host.invalid_request";
const TOOL_MISMATCH: &str = "resource.stage2_host.tool_mismatch";
const NOT_FOUND: &str = "resource.stage2_host.not_found";
const CONFLICT: &str = "resource.stage2_host.conflict";
const FORBIDDEN: &str = "resource.stage2_host.forbidden";
const INVALID_STATE: &str = "resource.stage2_host.invalid_state";
const STORAGE_UNAVAILABLE: &str = "resource.stage2_host.storage_unavailable";
const GATEWAY_UNAVAILABLE: &str = "resource.stage2_host.gateway_unavailable";
const SERIALIZATION_FAILED: &str = "resource.stage2_host.serialization_failed";
const CLOCK_UNAVAILABLE: &str = "resource.stage2_host.clock_unavailable";
const RESEARCH_TOOL_FORBIDDEN: &str = "resource.stage2_research.node_forbidden";
const RESEARCH_CLIENT_UNAVAILABLE: &str = "resource.stage2_research.client_unavailable";
const RESEARCH_NETWORK_FAILED: &str = "resource.stage2_research.network_failed";
const RESEARCH_RESPONSE_INVALID: &str = "resource.stage2_research.response_invalid";
const RESEARCH_RESPONSE_TOO_LARGE: &str = "resource.stage2_research.response_too_large";
const RESEARCH_UPSTREAM_REJECTED: &str = "resource.stage2_research.upstream_rejected";
const RESEARCH_RATE_LIMITED: &str = "resource.stage2_research.rate_limited";
const BAIDU_API_KEY_UNAVAILABLE: &str = "resource.stage2_research.baidu_baike_api_key_unavailable";
const BAIDU_AUTH_REJECTED: &str = "resource.stage2_research.baidu_baike_auth_rejected";
const WEB_PAGE_URL_REJECTED: &str = "resource.stage2_research.web_page_url_rejected";
const WEB_PAGE_PRIVATE_HOST_REJECTED: &str =
    "resource.stage2_research.web_page_private_host_rejected";
const WEB_PAGE_REDIRECT_LIMIT: &str = "resource.stage2_research.web_page_redirect_limit";
const WEB_PAGE_CONTENT_TYPE_REJECTED: &str =
    "resource.stage2_research.web_page_content_type_rejected";
const RESEARCH_NOT_FOUND: &str = "resource.stage2_research.not_found";
const STAGE2_MISSING_SENTINEL: &str = "暂无";

const BAIDU_BAIKE_SEARCH_ENDPOINT: &str =
    "https://appbuilder.baidu.com/v2/baike/lemma/get_list_by_title";
const BAIDU_BAIKE_READ_ENDPOINT: &str = "https://appbuilder.baidu.com/v2/baike/lemma/get_content";
const RESEARCH_USER_AGENT: &str = "YiChen-Resource-Indexer/0.1";
const RESEARCH_JSON_MAX_BYTES: usize = 2 * 1024 * 1024;
const WEB_PAGE_MAX_BYTES: usize = 768 * 1024;
const WEB_PAGE_MAX_REDIRECTS: usize = 5;

fn stage2_tool_debug(event: &str, detail: impl std::fmt::Debug) {
    if std::env::var_os("YICHEN_RESOURCE_INDEX_DEBUG").is_some() {
        eprintln!("[resource-stage2-tool] {event}: {detail:?}");
    }
}

#[derive(Clone)]
pub(crate) struct ResourceStage2HostToolDispatcher {
    store: Arc<PostgresResourceIdentityStore>,
    context: Option<ResourceStage2ToolTrustedContext>,
    execution_authority: Option<Stage2ExecutionAuthority>,
}

impl ResourceStage2HostToolDispatcher {
    pub(crate) fn new(
        store: Arc<PostgresResourceIdentityStore>,
        context: ResourceStage2ToolTrustedContext,
        execution_authority: Stage2ExecutionAuthority,
    ) -> Result<Self, &'static str> {
        context.validate().map_err(|_| INVALID_REQUEST)?;
        let context_session_id = context
            .session_id
            .as_deref()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| value.to_string() == context.session_id.as_deref().unwrap_or_default())
            .ok_or(INVALID_REQUEST)?;
        if execution_authority.owner_id != context.owner_id
            || execution_authority.session_id != context_session_id
        {
            return Err(FORBIDDEN);
        }
        Ok(Self {
            store,
            context: Some(context),
            execution_authority: Some(execution_authority),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn recoverable(store: Arc<PostgresResourceIdentityStore>) -> Self {
        Self {
            store,
            context: None,
            execution_authority: None,
        }
    }

    pub(crate) fn dispatch(
        &self,
        host_request: &SidecarHostRequest,
    ) -> Result<Value, &'static str> {
        self.dispatch_with_clock(host_request, &mut || {
            crate::ipc::unix_time_ms().map_err(|_| CLOCK_UNAVAILABLE)
        })
    }

    #[allow(dead_code)]
    pub(crate) fn dispatch_at(
        &self,
        host_request: &SidecarHostRequest,
        now_unix_ms: u64,
    ) -> Result<Value, &'static str> {
        self.dispatch_with_clock(host_request, &mut || Ok(now_unix_ms))
    }

    fn dispatch_with_clock(
        &self,
        host_request: &SidecarHostRequest,
        clock: &mut impl FnMut() -> Result<u64, &'static str>,
    ) -> Result<Value, &'static str> {
        let now_unix_ms = clock()?;
        let (tool_name, request, context) =
            trusted_call_from_host_request(self.context.as_ref(), host_request, now_unix_ms)
                .inspect_err(|error| stage2_tool_debug("trusted_request_rejected", error))?;
        self.execute_trusted_tool_call(tool_name, request, context, now_unix_ms, clock)
    }

    fn execute_trusted_tool_call(
        &self,
        tool_name: &str,
        request: Value,
        context: ResourceStage2ToolTrustedContext,
        now_unix_ms: u64,
        clock: &mut impl FnMut() -> Result<u64, &'static str>,
    ) -> Result<Value, &'static str> {
        reject_legacy_information_tool(tool_name, &context)?;
        let binding = self
            .binding_for(context.clone(), now_unix_ms)
            .map_err(|error| map_domain_error(&error))?;
        if is_research_tool(tool_name) {
            authorize_research_tool(tool_name, &context)?;
            return dispatch_research_tool(tool_name, request, &context);
        }
        let mut service = match self.execution_authority.clone() {
            Some(authority) => Stage2ToolService::new_claimed((*self.store).clone(), authority),
            None => Stage2ToolService::new((*self.store).clone()),
        };
        let result = if tool_name == RESOURCE_STAGE2_READ_TOOL_NAME {
            let request: ResourceStage2ReadRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            service
                .read(&binding, &request, now_unix_ms)
                .map(serde_json::to_value)
                .map_err(|error| map_domain_error(&error))?
                .map_err(|_| SERIALIZATION_FAILED)?
        } else if tool_name == RESOURCE_STAGE2_SUBMIT_TOOL_NAME {
            if self.execution_authority.is_none()
                || context.mode != ResourceStage2ToolBindingMode::Information
            {
                return Err(FORBIDDEN);
            }
            let mut request = request;
            let missing_sentinel_field_ids = match lower_stage2_missing_sentinel(&mut request) {
                Ok(field_ids) => field_ids,
                Err(issue) => {
                    return Ok(stage2_submit_rejection(
                        "resource.stage2.submit_encoding_invalid",
                        &issue.path,
                        &issue.message,
                    ));
                }
            };
            let request: ResourceStage2NodeSubmitRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            if let Err(error) = request.validate() {
                return Ok(stage2_submit_rejection(
                    "resource.stage2.submit_contract_invalid",
                    "fields",
                    &error.to_string(),
                ));
            }
            let write_now_unix_ms = clock()?;
            if write_now_unix_ms >= context.expires_at_unix_ms {
                return Err(FORBIDDEN);
            }
            Self::submit_node_result(
                &mut service,
                &binding,
                request,
                &missing_sentinel_field_ids,
                write_now_unix_ms,
            )?
        } else {
            if self.execution_authority.is_none()
                && context.mode != ResourceStage2ToolBindingMode::PipelineAuthoring
            {
                return Err(FORBIDDEN);
            }
            let request: ResourceStage2WriteRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            let write_now_unix_ms = clock()?;
            if write_now_unix_ms >= context.expires_at_unix_ms {
                return Err(FORBIDDEN);
            }
            service
                .write(&binding, &request, write_now_unix_ms)
                .map(serde_json::to_value)
                .map_err(|error| map_domain_error(&error))?
                .map_err(|_| SERIALIZATION_FAILED)?
        };
        Ok(result)
    }

    fn submit_node_result<S: Stage2ToolStore>(
        service: &mut Stage2ToolService<S>,
        binding: &Stage2ToolBinding,
        request: ResourceStage2NodeSubmitRequest,
        missing_sentinel_field_ids: &BTreeSet<String>,
        now_unix_ms: u64,
    ) -> Result<Value, &'static str> {
        let mut preview_fields = Vec::with_capacity(request.fields.len());
        for field in &request.fields {
            preview_fields.push(ResourceStage2FieldWrite {
                field_id: field.field_id.clone(),
                status: stage2_candidate_status(
                    &field.field_id,
                    &field.values,
                    missing_sentinel_field_ids,
                ),
                values: field.values.clone(),
                source_refs: if field.sources.is_empty() {
                    Vec::new()
                } else {
                    vec!["1".to_owned()]
                },
            });
        }
        if let Err(error) = service.validate_node_fields(binding, &preview_fields, now_unix_ms) {
            if error.kind() == Stage2DomainErrorKind::Validation {
                return Ok(stage2_submit_rejection(
                    "resource.stage2.field_contract_rejected",
                    "fields",
                    error.message(),
                ));
            }
            return Err(map_domain_error(&error));
        }

        let mut revision = service
            .current_revision(binding, now_unix_ms)
            .map_err(|error| map_domain_error(&error))?;
        let mut submitted_fields = Vec::with_capacity(request.fields.len());
        for field in request.fields {
            let mut source_refs = Vec::with_capacity(field.sources.len());
            for source in field.sources {
                let receipt = service
                    .write(
                        binding,
                        &ResourceStage2WriteRequest {
                            base_revision: revision,
                            action: ResourceStage2WriteAction::AppendArtifact {
                                artifact: ResourceStage2ArtifactWrite {
                                    media_type: "application/vnd.yichen.source+json".to_owned(),
                                    content: json!({
                                        "url": source.url,
                                        "title": source.title,
                                    }),
                                },
                            },
                        },
                        now_unix_ms,
                    )
                    .map_err(|error| map_domain_error(&error))?;
                revision = receipt.revision;
                source_refs.push(receipt.artifact_ref.ok_or(STORAGE_UNAVAILABLE)?);
            }
            source_refs.sort_by_key(|value| value.parse::<u64>().unwrap_or(u64::MAX));
            let write = ResourceStage2FieldWrite {
                field_id: field.field_id.clone(),
                status: stage2_candidate_status(
                    &field.field_id,
                    &field.values,
                    missing_sentinel_field_ids,
                ),
                values: field.values,
                source_refs,
            };
            let receipt = service
                .write(
                    binding,
                    &ResourceStage2WriteRequest {
                        base_revision: revision,
                        action: ResourceStage2WriteAction::UpsertFields {
                            fields: vec![write],
                        },
                    },
                    now_unix_ms,
                )
                .map_err(|error| map_domain_error(&error))?;
            revision = receipt.revision;
            submitted_fields.push(field.field_id);
        }
        service
            .write(
                binding,
                &ResourceStage2WriteRequest {
                    base_revision: revision,
                    action: ResourceStage2WriteAction::FinalizeStep,
                },
                now_unix_ms,
            )
            .map_err(|error| map_domain_error(&error))?;
        Ok(json!({
            "accepted": true,
            "submitted_field_ids": submitted_fields,
        }))
    }

    fn binding_for(
        &self,
        context: ResourceStage2ToolTrustedContext,
        now_unix_ms: u64,
    ) -> Result<Stage2ToolBinding, Stage2DomainError> {
        if context.mode == ResourceStage2ToolBindingMode::PipelineAuthoring {
            return Stage2ToolBinding::for_authoring(
                context.clone(),
                &context.owner_id,
                &context.run_id,
                context.generation.unwrap_or(0),
                context
                    .authoring_target
                    .unwrap_or(ResourceStage2AuthoringTargetKind::PipelineCatalog),
                context.authoring_target_id.as_deref().unwrap_or_default(),
                now_unix_ms,
            );
        }
        let session_id = context.session_id.as_deref().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Forbidden,
                "session tool binding requires a session ID",
            )
        })?;
        let mut store =
            PostgresStage2ExecutionStore::new((*self.store).clone(), context.owner_id.as_str())
                .map_err(|error| {
                    Stage2DomainError::new(Stage2DomainErrorKind::Storage, error.message())
                })?;
        let session = store.load_session(session_id)?;
        let pipeline = store.load_frozen_pipeline(&session)?;
        Stage2ToolBinding::for_session(context, &session, &pipeline, now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stage2SubmitEncodingIssue {
    path: String,
    message: String,
}

fn lower_stage2_missing_sentinel(
    request: &mut Value,
) -> Result<BTreeSet<String>, Stage2SubmitEncodingIssue> {
    let mut missing_field_ids = BTreeSet::new();
    let Some(fields) = request.get_mut("fields").and_then(Value::as_array_mut) else {
        return Ok(missing_field_ids);
    };
    for (index, field) in fields.iter_mut().enumerate() {
        let path = format!("fields[{index}].values");
        let Some(field) = field.as_object_mut() else {
            continue;
        };
        let field_id = field
            .get("field_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(values) = field.get("values").and_then(Value::as_array) else {
            continue;
        };
        let sentinel_count = values
            .iter()
            .filter(|value| value.as_str() == Some(STAGE2_MISSING_SENTINEL))
            .count();
        if sentinel_count > 0 {
            if values.len() != 1 {
                return Err(Stage2SubmitEncodingIssue {
                    path,
                    message: "“暂无”必须是 values 中唯一的值，不能与业务值混合。".to_owned(),
                });
            }
            if field
                .get("sources")
                .and_then(Value::as_array)
                .is_some_and(|sources| !sources.is_empty())
            {
                return Err(Stage2SubmitEncodingIssue {
                    path: format!("fields[{index}].sources"),
                    message: "values=[\"暂无\"] 时必须省略 sources。".to_owned(),
                });
            }
            if let Some(field_id) = field_id {
                missing_field_ids.insert(field_id);
            }
            field
                .get_mut("values")
                .and_then(Value::as_array_mut)
                .expect("values was already verified as an array")
                .clear();
            continue;
        }
        if values.iter().any(|value| {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|value| value.trim().is_empty() || value == "null")
        }) {
            return Err(Stage2SubmitEncodingIssue {
                path,
                message: "缺失值只允许使用精确字符串“暂无”；不要写 null、字符串“null”或空字符串。"
                    .to_owned(),
            });
        }
    }
    Ok(missing_field_ids)
}

fn stage2_candidate_status(
    field_id: &str,
    values: &[Value],
    missing_sentinel_field_ids: &BTreeSet<String>,
) -> ResourceStage2CandidateStatus {
    if missing_sentinel_field_ids.contains(field_id) {
        ResourceStage2CandidateStatus::Unknown
    } else if values.is_empty() {
        ResourceStage2CandidateStatus::NotApplicable
    } else {
        ResourceStage2CandidateStatus::Present
    }
}

fn stage2_submit_rejection(code: &str, path: &str, message: &str) -> Value {
    json!({
        "accepted": false,
        "disposition": "validation_failed",
        "issues": [{
            "code": code,
            "path": path,
            "message": message,
        }],
    })
}

fn reject_legacy_information_tool(
    tool_name: &str,
    context: &ResourceStage2ToolTrustedContext,
) -> Result<(), &'static str> {
    if context.mode == ResourceStage2ToolBindingMode::Information
        && matches!(
            tool_name,
            RESOURCE_STAGE2_READ_TOOL_NAME | RESOURCE_STAGE2_WRITE_TOOL_NAME
        )
    {
        Err(FORBIDDEN)
    } else {
        Ok(())
    }
}

fn is_research_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME
            | RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME
            | RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME
            | RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME
            | RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME
    )
}

fn authorize_research_tool(
    tool_name: &str,
    context: &ResourceStage2ToolTrustedContext,
) -> Result<(), &'static str> {
    if context.mode != ResourceStage2ToolBindingMode::Information {
        return Err(RESEARCH_TOOL_FORBIDDEN);
    }
    let node_id = context.node_id.as_deref().ok_or(RESEARCH_TOOL_FORBIDDEN)?;
    let allowed = match tool_name {
        RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME
        | RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME
        | RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME
        | RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME => node_id == "encyclopedia",
        RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME => matches!(
            node_id,
            "encyclopedia" | "comment-review" | "field-text_academic_assessment"
        ),
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(RESEARCH_TOOL_FORBIDDEN)
    }
}

fn dispatch_research_tool(
    tool_name: &str,
    request: Value,
    context: &ResourceStage2ToolTrustedContext,
) -> Result<Value, &'static str> {
    match tool_name {
        RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME => {
            let request: ResourceStage2BaiduBaikeSearchRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            request.validate().map_err(|_| INVALID_REQUEST)?;
            let Some(api_key) = crate::baidu_baike_credentials::load_baidu_baike_api_key_for_owner(
                &context.owner_id,
            ) else {
                return baidu_baike_unavailable_result();
            };
            let Ok(api_key) = std::str::from_utf8(api_key.expose()) else {
                return baidu_baike_unavailable_result();
            };
            let result = tauri::async_runtime::block_on(search_baidu_baike(request, api_key))?;
            research_result_value(&result)
        }
        RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME => {
            let request: ResourceStage2BaiduBaikeReadRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            request.validate().map_err(|_| INVALID_REQUEST)?;
            let Some(api_key) = crate::baidu_baike_credentials::load_baidu_baike_api_key_for_owner(
                &context.owner_id,
            ) else {
                return baidu_baike_unavailable_result();
            };
            let Ok(api_key) = std::str::from_utf8(api_key.expose()) else {
                return baidu_baike_unavailable_result();
            };
            let result = tauri::async_runtime::block_on(read_baidu_baike(request, api_key))?;
            research_result_value(&result)
        }
        RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME => {
            let request: ResourceStage2WikipediaSearchRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            request.validate().map_err(|_| INVALID_REQUEST)?;
            let result = tauri::async_runtime::block_on(search_wikipedia(request))?;
            research_result_value(&result)
        }
        RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME => {
            let request: ResourceStage2WikipediaReadRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            request.validate().map_err(|_| INVALID_REQUEST)?;
            let result = tauri::async_runtime::block_on(read_wikipedia_page(request))?;
            research_result_value(&result)
        }
        RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME => {
            let request: ResourceStage2WebPageReadRequest =
                serde_json::from_value(request).map_err(|_| INVALID_REQUEST)?;
            request.validate().map_err(|_| INVALID_REQUEST)?;
            let result = tauri::async_runtime::block_on(read_web_page_full(request))?;
            research_result_value(&result)
        }
        _ => Err(TOOL_MISMATCH),
    }
}

fn research_result_value(result: &impl Serialize) -> Result<Value, &'static str> {
    let encoded = serde_json::to_vec(result).map_err(|_| SERIALIZATION_FAILED)?;
    if encoded.len() > 960 * 1024 {
        return Err(RESEARCH_RESPONSE_TOO_LARGE);
    }
    serde_json::from_slice(&encoded).map_err(|_| SERIALIZATION_FAILED)
}

fn baidu_baike_unavailable_result() -> Result<Value, &'static str> {
    research_result_value(&json!({
        "available": false,
        "reason_code": BAIDU_API_KEY_UNAVAILABLE,
    }))
}

fn official_research_client() -> Result<Client, &'static str> {
    Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(40))
        .user_agent(RESEARCH_USER_AGENT)
        .build()
        .map_err(|_| RESEARCH_CLIENT_UNAVAILABLE)
}

async fn search_baidu_baike(
    request: ResourceStage2BaiduBaikeSearchRequest,
    api_key: &str,
) -> Result<ResourceStage2BaiduBaikeSearchResult, &'static str> {
    let mut url =
        Url::parse(BAIDU_BAIKE_SEARCH_ENDPOINT).map_err(|_| RESEARCH_CLIENT_UNAVAILABLE)?;
    url.query_pairs_mut()
        .append_pair("lemma_title", &request.title)
        .append_pair("top_k", &request.limit.to_string());
    let response = official_research_client()?
        .get(url)
        .bearer_auth(api_key)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| RESEARCH_NETWORK_FAILED)?;
    let payload = research_json_response(response, true).await?;
    validate_baidu_payload(&payload)?;
    let entries = payload
        .get("result")
        .and_then(Value::as_array)
        .or_else(|| payload.as_array())
        .ok_or(RESEARCH_RESPONSE_INVALID)?;
    let candidates = entries
        .iter()
        .filter_map(parse_baidu_candidate)
        .take(usize::from(request.limit))
        .collect();
    Ok(ResourceStage2BaiduBaikeSearchResult { candidates })
}

async fn read_baidu_baike(
    request: ResourceStage2BaiduBaikeReadRequest,
    api_key: &str,
) -> Result<ResourceStage2BaiduBaikeReadResult, &'static str> {
    let mut url = Url::parse(BAIDU_BAIKE_READ_ENDPOINT).map_err(|_| RESEARCH_CLIENT_UNAVAILABLE)?;
    url.query_pairs_mut()
        .append_pair("search_type", "lemmaId")
        .append_pair("search_key", &request.lemma_id.to_string());
    let response = official_research_client()?
        .get(url)
        .bearer_auth(api_key)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| RESEARCH_NETWORK_FAILED)?;
    let payload = research_json_response(response, true).await?;
    validate_baidu_payload(&payload)?;
    let result = payload
        .get("result")
        .and_then(Value::as_object)
        .or_else(|| payload.as_object())
        .ok_or(RESEARCH_RESPONSE_INVALID)?;
    let lemma_id = object_u64(result, "lemma_id").ok_or(RESEARCH_RESPONSE_INVALID)?;
    if lemma_id != request.lemma_id {
        return Err(RESEARCH_RESPONSE_INVALID);
    }
    let title = object_string(result, "lemma_title").ok_or(RESEARCH_RESPONSE_INVALID)?;
    let url = object_string(result, "url").ok_or(RESEARCH_RESPONSE_INVALID)?;
    if !is_http_url(&url) {
        return Err(RESEARCH_RESPONSE_INVALID);
    }
    Ok(ResourceStage2BaiduBaikeReadResult {
        lemma_id,
        title,
        description: object_optional_string(result, "lemma_desc"),
        url,
        summary: object_optional_string(result, "summary"),
        abstract_text: object_optional_string(result, "abstract_plain"),
        content_text: object_optional_string(result, "content_plain"),
        classifications: result
            .get("classify")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn parse_baidu_candidate(value: &Value) -> Option<ResourceStage2BaiduBaikeCandidate> {
    let object = value.as_object()?;
    let lemma_id = object_u64(object, "lemma_id")?;
    let title = object_string(object, "lemma_title")?;
    let url = object_string(object, "url")?;
    if lemma_id == 0 || !is_http_url(&url) {
        return None;
    }
    Some(ResourceStage2BaiduBaikeCandidate {
        lemma_id,
        title,
        description: object_optional_string(object, "lemma_desc"),
        is_default: object
            .get("is_default")
            .and_then(Value::as_i64)
            .is_some_and(|value| value == 1),
        url,
    })
}

fn validate_baidu_payload(payload: &Value) -> Result<(), &'static str> {
    let failed = match payload.get("code") {
        Some(Value::String(value)) => value != "0",
        Some(Value::Number(value)) => value.as_i64() != Some(0),
        Some(Value::Null) | None => false,
        Some(_) => true,
    };
    if failed {
        Err(RESEARCH_UPSTREAM_REJECTED)
    } else {
        Ok(())
    }
}

async fn search_wikipedia(
    request: ResourceStage2WikipediaSearchRequest,
) -> Result<ResourceStage2WikipediaSearchResult, &'static str> {
    let mut url = wikipedia_api_url(&request.language)?;
    url.query_pairs_mut()
        .append_pair("action", "query")
        .append_pair("list", "search")
        .append_pair("srsearch", &request.query)
        .append_pair("srlimit", &request.limit.to_string())
        .append_pair("format", "json")
        .append_pair("formatversion", "2")
        .append_pair("utf8", "1");
    let response = official_research_client()?
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| RESEARCH_NETWORK_FAILED)?;
    let payload = research_json_response(response, false).await?;
    validate_mediawiki_payload(&payload)?;
    let entries = payload
        .pointer("/query/search")
        .and_then(Value::as_array)
        .ok_or(RESEARCH_RESPONSE_INVALID)?;
    let candidates = entries
        .iter()
        .filter_map(|value| parse_wikipedia_candidate(&request.language, value))
        .take(usize::from(request.limit))
        .collect();
    Ok(ResourceStage2WikipediaSearchResult {
        language: request.language,
        candidates,
    })
}

async fn read_wikipedia_page(
    request: ResourceStage2WikipediaReadRequest,
) -> Result<ResourceStage2WikipediaReadResult, &'static str> {
    let mut url = wikipedia_api_url(&request.language)?;
    url.query_pairs_mut()
        .append_pair("action", "query")
        .append_pair("prop", "extracts|info")
        .append_pair("inprop", "url")
        .append_pair("explaintext", "1")
        .append_pair("exsectionformat", "plain")
        .append_pair("redirects", "1")
        .append_pair("pageids", &request.page_id.to_string())
        .append_pair("format", "json")
        .append_pair("formatversion", "2")
        .append_pair("utf8", "1");
    let response = official_research_client()?
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| RESEARCH_NETWORK_FAILED)?;
    let payload = research_json_response(response, false).await?;
    validate_mediawiki_payload(&payload)?;
    let page = payload
        .pointer("/query/pages/0")
        .and_then(Value::as_object)
        .ok_or(RESEARCH_NOT_FOUND)?;
    if page.get("missing").is_some() {
        return Err(RESEARCH_NOT_FOUND);
    }
    let page_id = object_u64(page, "pageid").ok_or(RESEARCH_RESPONSE_INVALID)?;
    let title = object_string(page, "title").ok_or(RESEARCH_RESPONSE_INVALID)?;
    let url = object_string(page, "fullurl")
        .filter(|url| is_http_url(url))
        .unwrap_or_else(|| wikipedia_page_url(&request.language, page_id));
    let extract =
        object_string_preserving_whitespace(page, "extract").ok_or(RESEARCH_RESPONSE_INVALID)?;
    Ok(ResourceStage2WikipediaReadResult {
        language: request.language,
        page_id,
        title,
        url,
        extract,
    })
}

fn wikipedia_api_url(language: &str) -> Result<Url, &'static str> {
    Url::parse(&format!("https://{language}.wikipedia.org/w/api.php"))
        .map_err(|_| RESEARCH_CLIENT_UNAVAILABLE)
}

fn wikipedia_page_url(language: &str, page_id: u64) -> String {
    format!("https://{language}.wikipedia.org/?curid={page_id}")
}

fn parse_wikipedia_candidate(
    language: &str,
    value: &Value,
) -> Option<ResourceStage2WikipediaCandidate> {
    let object = value.as_object()?;
    let page_id = object_u64(object, "pageid")?;
    if page_id == 0 {
        return None;
    }
    Some(ResourceStage2WikipediaCandidate {
        page_id,
        title: object_string(object, "title")?,
        snippet_html: object_optional_string(object, "snippet").unwrap_or_default(),
        url: wikipedia_page_url(language, page_id),
    })
}

fn validate_mediawiki_payload(payload: &Value) -> Result<(), &'static str> {
    if payload.get("error").is_some() {
        Err(RESEARCH_UPSTREAM_REJECTED)
    } else {
        Ok(())
    }
}

async fn research_json_response(
    response: reqwest::Response,
    baidu_authenticated: bool,
) -> Result<Value, &'static str> {
    let status = response.status();
    if baidu_authenticated && matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(BAIDU_AUTH_REJECTED);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(RESEARCH_RATE_LIMITED);
    }
    if !status.is_success() {
        return Err(RESEARCH_UPSTREAM_REJECTED);
    }
    let bytes = response_bytes_limited(response, RESEARCH_JSON_MAX_BYTES).await?;
    serde_json::from_slice(&bytes).map_err(|_| RESEARCH_RESPONSE_INVALID)
}

async fn response_bytes_limited(
    mut response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > maximum_bytes as u64)
    {
        return Err(RESEARCH_RESPONSE_TOO_LARGE);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RESEARCH_NETWORK_FAILED)?
    {
        if bytes.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(RESEARCH_RESPONSE_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_web_page_full(
    request: ResourceStage2WebPageReadRequest,
) -> Result<ResourceStage2WebPageReadResult, &'static str> {
    let source = normalize_web_page_url(&request.url)?;
    let mut current = source.clone();
    for redirect_count in 0..=WEB_PAGE_MAX_REDIRECTS {
        let client = pinned_web_page_client(&current).await?;
        let response = client
            .get(current.clone())
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.1",
            )
            .send()
            .await
            .map_err(|_| RESEARCH_NETWORK_FAILED)?;
        if response.status().is_redirection() {
            if redirect_count == WEB_PAGE_MAX_REDIRECTS {
                return Err(WEB_PAGE_REDIRECT_LIMIT);
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(RESEARCH_RESPONSE_INVALID)?;
            let next = current.join(location).map_err(|_| WEB_PAGE_URL_REJECTED)?;
            current = normalize_web_page_url(next.as_str())?;
            continue;
        }
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(RESEARCH_RATE_LIMITED);
        }
        if !response.status().is_success() {
            return Err(RESEARCH_UPSTREAM_REJECTED);
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| "text/plain".to_owned());
        if !supported_web_page_content_type(&content_type) {
            return Err(WEB_PAGE_CONTENT_TYPE_REJECTED);
        }
        let bytes = response_bytes_limited(response, WEB_PAGE_MAX_BYTES).await?;
        let (body, lossy_utf8) = match String::from_utf8(bytes) {
            Ok(body) => (body, false),
            Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
        };
        return Ok(ResourceStage2WebPageReadResult {
            source_url: source.to_string(),
            final_url: current.to_string(),
            content_type,
            body,
            lossy_utf8,
        });
    }
    Err(WEB_PAGE_REDIRECT_LIMIT)
}

fn normalize_web_page_url(value: &str) -> Result<Url, &'static str> {
    let mut url = Url::parse(value).map_err(|_| WEB_PAGE_URL_REJECTED)?;
    let expected_port = match url.scheme() {
        "http" => 80,
        "https" => 443,
        _ => return Err(WEB_PAGE_URL_REJECTED),
    };
    if url.port_or_known_default() != Some(expected_port)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(WEB_PAGE_URL_REJECTED);
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or(WEB_PAGE_URL_REJECTED)?;
    if host == "localhost" || host.ends_with(".localhost") {
        return Err(WEB_PAGE_PRIVATE_HOST_REJECTED);
    }
    if host
        .parse::<IpAddr>()
        .ok()
        .is_some_and(|address| !is_public_ip(address))
    {
        return Err(WEB_PAGE_PRIVATE_HOST_REJECTED);
    }
    url.set_fragment(None);
    Ok(url)
}

async fn pinned_web_page_client(url: &Url) -> Result<Client, &'static str> {
    let host = url.host_str().ok_or(WEB_PAGE_URL_REJECTED)?.to_owned();
    let port = url.port_or_known_default().ok_or(WEB_PAGE_URL_REJECTED)?;
    let lookup_host = host.clone();
    let addresses = tauri::async_runtime::spawn_blocking(move || {
        (lookup_host.as_str(), port)
            .to_socket_addrs()
            .map(|addresses| addresses.collect::<Vec<_>>())
    })
    .await
    .map_err(|_| RESEARCH_NETWORK_FAILED)?
    .map_err(|_| RESEARCH_NETWORK_FAILED)?;
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err(WEB_PAGE_PRIVATE_HOST_REJECTED);
    }
    let resolved = addresses
        .into_iter()
        .map(|address| SocketAddr::new(address.ip(), port))
        .collect::<Vec<_>>();
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(40))
        .user_agent(RESEARCH_USER_AGENT)
        .resolve_to_addrs(&host, &resolved)
        .build()
        .map_err(|_| RESEARCH_CLIENT_UNAVAILABLE)
}

fn supported_web_page_content_type(value: &str) -> bool {
    let media_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    media_type.starts_with("text/") || media_type == "application/xhtml+xml"
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_broadcast()
                && !ip.is_documentation()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && octets[0] != 0
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                && octets[0] < 240
        }
        IpAddr::V6(ip) => {
            if let Some(ipv4) = ip.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(ipv4));
            }
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && matches!(segments[1], 0x0000 | 0x0002 | 0x0db8))
                && segments[0] != 0x2002
        }
    }
}

fn is_http_url(value: &str) -> bool {
    Url::parse(value).ok().is_some_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn object_u64(object: &serde_json::Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str()?.parse::<u64>().ok())
    })
}

fn object_string(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    object_optional_string(object, key)
}

fn object_optional_string(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn object_string_preserving_whitespace(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmWorkbenchToolPackageCallPayload {
    handler_ref: String,
    arguments: Value,
    execution_authority: LlmWorkbenchToolExecutionAuthority,
    #[serde(default)]
    protected_context: Option<ResourceStage2ToolTrustedContext>,
}

fn trusted_call_from_host_request(
    expected_context: Option<&ResourceStage2ToolTrustedContext>,
    host_request: &SidecarHostRequest,
    now_unix_ms: u64,
) -> Result<(&'static str, Value, ResourceStage2ToolTrustedContext), &'static str> {
    if host_request.operation != LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION {
        return Err(INVALID_OPERATION);
    }
    let payload: LlmWorkbenchToolPackageCallPayload =
        serde_json::from_value(host_request.payload.clone()).map_err(|_| INVALID_REQUEST)?;
    payload
        .execution_authority
        .validate(now_unix_ms)
        .map_err(|_| INVALID_REQUEST)?;
    let context = match (expected_context, payload.protected_context.as_ref()) {
        (Some(expected), Some(protected)) if expected != protected => return Err(INVALID_REQUEST),
        (Some(expected), _) => expected,
        (None, Some(protected)) => protected,
        (None, None) => return Err(INVALID_REQUEST),
    };
    context.validate().map_err(|_| INVALID_REQUEST)?;
    let tool_name = tool_name_from_handler_ref(&payload.handler_ref)?;
    let mut trusted_context = context.clone();
    trusted_context.expires_at_unix_ms = trusted_context
        .expires_at_unix_ms
        .min(payload.execution_authority.expires_at_unix_ms);
    Ok((tool_name, payload.arguments, trusted_context))
}

fn tool_name_from_handler_ref(handler_ref: &str) -> Result<&'static str, &'static str> {
    match handler_ref {
        "resource.stage2.submit_stage2_node_result" => Ok(RESOURCE_STAGE2_SUBMIT_TOOL_NAME),
        "resource.stage2.search_baidu_baike" => Ok(RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME),
        "resource.stage2.read_baidu_baike" => Ok(RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME),
        "resource.stage2.search_wikipedia" => Ok(RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME),
        "resource.stage2.read_wikipedia_page" => Ok(RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME),
        "resource.stage2.read_web_page_full" => Ok(RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME),
        "resource.stage2.resource_stage2_read" => Ok(RESOURCE_STAGE2_READ_TOOL_NAME),
        "resource.stage2.resource_stage2_write" => Ok(RESOURCE_STAGE2_WRITE_TOOL_NAME),
        _ => Err(TOOL_MISMATCH),
    }
}

fn map_domain_error(error: &Stage2DomainError) -> &'static str {
    match error.kind() {
        Stage2DomainErrorKind::Validation => INVALID_REQUEST,
        Stage2DomainErrorKind::NotFound => NOT_FOUND,
        Stage2DomainErrorKind::Conflict => CONFLICT,
        Stage2DomainErrorKind::Forbidden | Stage2DomainErrorKind::Expired => FORBIDDEN,
        Stage2DomainErrorKind::InvalidState => INVALID_STATE,
        Stage2DomainErrorKind::Storage => STORAGE_UNAVAILABLE,
        Stage2DomainErrorKind::StorageIntegrity => "resource.stage2.storage_integrity_failure",
        Stage2DomainErrorKind::Gateway => GATEWAY_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SubmitStore {
        current_revision: u64,
        expected_execution_epoch: u64,
        contract: yichen_contracts::ResourceIndexPipelineFieldContract,
        pending: Vec<yichen_contracts::ResourceStage2PendingField>,
        base_revisions: Vec<u64>,
    }

    impl Stage2ToolStore for SubmitStore {
        fn assert_binding_current(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<(), Stage2DomainError> {
            Ok(())
        }

        fn current_revision(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<u64, Stage2DomainError> {
            Ok(self.current_revision)
        }

        fn read_action(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
            _base_revision: u64,
            _action: &yichen_contracts::ResourceStage2ReadAction,
        ) -> Result<yichen_contracts::ResourceStage2ToolPage, Stage2DomainError> {
            Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Forbidden,
                "submit regression store does not support reads",
            ))
        }

        fn pending_fields(
            &self,
            _trusted: &ResourceStage2ToolTrustedContext,
        ) -> Result<Vec<yichen_contracts::ResourceStage2PendingField>, Stage2DomainError> {
            Ok(self.pending.clone())
        }

        fn write_action(
            &mut self,
            trusted: &ResourceStage2ToolTrustedContext,
            expected_revision: u64,
            action: &ResourceStage2WriteAction,
            execution_authority: Option<&Stage2ExecutionAuthority>,
        ) -> Result<yichen_contracts::ResourceStage2ToolWriteReceipt, Stage2DomainError> {
            if execution_authority.map(|authority| authority.execution_epoch)
                != Some(self.expected_execution_epoch)
            {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "Stage 2 execution authority was superseded",
                ));
            }
            if expected_revision != self.current_revision {
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "Stage 2 tool revision changed",
                ));
            }
            self.base_revisions.push(expected_revision);
            if let ResourceStage2WriteAction::UpsertFields { fields } = action {
                self.pending = fields
                    .iter()
                    .map(|field| yichen_contracts::ResourceStage2PendingField {
                        session_id: trusted.session_id.clone().expect("session ID"),
                        field_id: field.field_id.clone(),
                        field_contract: self.contract.clone(),
                        candidate_status: field.status,
                        candidate_values: field.values.clone(),
                        candidate_source_refs: field.source_refs.clone(),
                        candidate_writer_run_id: Some(trusted.run_id.clone()),
                        verification_status:
                            yichen_contracts::ResourceStage2VerificationStatus::Pending,
                        verification_note: String::new(),
                        verification_writer_run_id: None,
                        human_draft_values: None,
                        human_draft_reason: None,
                        human_draft_revision: 0,
                        revision: 1,
                    })
                    .collect();
            }
            self.current_revision += 1;
            Ok(yichen_contracts::ResourceStage2ToolWriteReceipt {
                revision: self.current_revision,
                finalized: matches!(action, ResourceStage2WriteAction::FinalizeStep),
                artifact_ref: None,
            })
        }
    }

    fn submit_fixture() -> (
        Stage2ToolBinding,
        ResourceStage2NodeSubmitRequest,
        yichen_contracts::ResourceIndexPipelineFieldContract,
        u64,
    ) {
        use yichen_resource::stage2::{
            RESOURCE_STAGE1_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
            Stage2RunOutcome, mark_stage2_node_started, prepare_stage2_session,
            reconcile_stage2_run, resolve_stage2_pipeline, seed_stage2_catalogs,
            start_stage2_session,
        };

        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve pipeline");
        let classification = yichen_contracts::ResourceStage2Stage1ClassificationFact {
            classification_id: resolved.classification.classification_id.clone(),
            display_name: resolved.classification.display_name.clone(),
            explanation: resolved.classification.explanation.clone(),
        };
        let fact_context = yichen_contracts::ResourceStage2Stage1FactContext::new(
            json!({"title": "CPU-Z"}),
            classification.clone(),
            classification,
            yichen_contracts::ResourceStage2Stage1BoundaryFact {
                target_kind: yichen_contracts::ResourceStage1PendingResourceTargetKind::Item,
                mechanical_label: "cpuz.txt".to_owned(),
                relation: yichen_contracts::ResourceStage1PendingResourceRelation::Standalone,
                containing_group: None,
            },
            Vec::new(),
        )
        .expect("fact context");
        let mut session = prepare_stage2_session(
            "6",
            "owner-1",
            3,
            "resource-item-cpuz",
            yichen_contracts::ResourceStage2Stage1SourceRef {
                record_id: "record-cpuz".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            fact_context,
            &resolved,
        )
        .expect("prepare session");
        start_stage2_session(&mut session, &resolved.pipeline).expect("start session");
        mark_stage2_node_started(&mut session, &resolved.pipeline, "input", "run-input")
            .expect("start input");
        reconcile_stage2_run(
            &mut session,
            "input",
            "run-input",
            Stage2RunOutcome::Succeeded {
                tool_finalized: true,
            },
        )
        .expect("finish input");
        mark_stage2_node_started(
            &mut session,
            &resolved.pipeline,
            "resource-definition",
            "stage2-s6-g1-n2-a1",
        )
        .expect("start resource definition");
        let aggregate_revision = session.revision;
        let binding = Stage2ToolBinding::for_session(
            ResourceStage2ToolTrustedContext {
                owner_id: "owner-1".to_owned(),
                run_id: "stage2-s6-g1-n2-a1".to_owned(),
                mode: ResourceStage2ToolBindingMode::Information,
                session_id: Some("6".to_owned()),
                node_id: Some("resource-definition".to_owned()),
                authoring_target: None,
                authoring_target_id: None,
                generation: Some(session.generation),
                expires_at_unix_ms: 10_000,
            },
            &session,
            &resolved.pipeline,
            1,
        )
        .expect("tool binding");
        let field_id = resolved
            .pipeline
            .nodes
            .iter()
            .find(|node| node.node_id == "resource-definition")
            .and_then(|node| node.output_field_ids.first())
            .expect("resource definition field")
            .clone();
        let contract = resolved
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .find(|contract| contract.field_id == field_id)
            .expect("field contract")
            .clone();
        (
            binding,
            ResourceStage2NodeSubmitRequest {
                fields: vec![yichen_contracts::ResourceStage2NodeResultField {
                    field_id,
                    values: Vec::new(),
                    sources: Vec::new(),
                }],
            },
            contract,
            aggregate_revision,
        )
    }

    fn execution_authority(epoch: u64) -> Stage2ExecutionAuthority {
        Stage2ExecutionAuthority {
            owner_id: "owner-1".to_owned(),
            session_id: 6,
            worker_id: "worker-1".to_owned(),
            execution_token: "token-1".to_owned(),
            execution_epoch: epoch,
            lease_expires_at_unix_ms: 10_000,
            resume_attempt_count: 0,
        }
    }

    fn trusted_context(node_id: &str) -> ResourceStage2ToolTrustedContext {
        ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            mode: ResourceStage2ToolBindingMode::Information,
            session_id: Some("session-1".to_owned()),
            node_id: Some(node_id.to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(1),
            expires_at_unix_ms: 2,
        }
    }

    #[test]
    fn stage2_missing_sentinel_lowers_only_as_one_exact_value() {
        let mut request = json!({
            "fields": [{
                "field_id": "resource_definition",
                "values": ["暂无"]
            }]
        });
        let missing = lower_stage2_missing_sentinel(&mut request).expect("exact sentinel");
        assert_eq!(missing, BTreeSet::from(["resource_definition".to_owned()]));
        assert_eq!(request["fields"][0]["values"], json!([]));
        assert_eq!(
            stage2_candidate_status("resource_definition", &[], &missing),
            ResourceStage2CandidateStatus::Unknown
        );

        for values in [
            json!(["暂无", "业务值"]),
            json!([null]),
            json!(["null"]),
            json!([""]),
        ] {
            let mut invalid = json!({
                "fields": [{"field_id": "resource_definition", "values": values}]
            });
            let issue = lower_stage2_missing_sentinel(&mut invalid)
                .expect_err("ambiguous missing encoding must be rejected");
            assert_eq!(issue.path, "fields[0].values");
        }
    }

    #[test]
    fn stage2_missing_sentinel_cannot_retain_sources() {
        let mut request = json!({
            "fields": [{
                "field_id": "encyclopedia",
                "values": ["暂无"],
                "sources": [{"url": "https://example.test/source"}]
            }]
        });
        let issue = lower_stage2_missing_sentinel(&mut request)
            .expect_err("a missing result cannot cite a source");
        assert_eq!(issue.path, "fields[0].sources");
    }

    #[test]
    fn stage2_business_rejection_uses_workbench_correction_contract_without_guessing_a_field() {
        assert_eq!(
            stage2_submit_rejection(
                "resource.stage2.field_contract_rejected",
                "fields",
                "one submitted field violates its contract",
            ),
            json!({
                "accepted": false,
                "disposition": "validation_failed",
                "issues": [{
                    "code": "resource.stage2.field_contract_rejected",
                    "path": "fields",
                    "message": "one submitted field violates its contract",
                }],
            })
        );
    }

    #[test]
    fn field_contract_rejection_is_correctable_and_does_not_write_or_guess_a_field() {
        let (binding, mut request, contract, _) = submit_fixture();
        request.fields.push(request.fields[0].clone());
        let mut service = Stage2ToolService::new_claimed(
            SubmitStore {
                current_revision: 1,
                expected_execution_epoch: 7,
                contract,
                pending: Vec::new(),
                base_revisions: Vec::new(),
            },
            execution_authority(7),
        );

        let result = ResourceStage2HostToolDispatcher::submit_node_result(
            &mut service,
            &binding,
            request,
            &BTreeSet::new(),
            2,
        )
        .expect("field contract rejection is an ordinary tool result");

        assert_eq!(result["accepted"], json!(false));
        assert_eq!(result["disposition"], json!("validation_failed"));
        assert_eq!(result["issues"][0]["path"], json!("fields"));
        assert!(service.store().base_revisions.is_empty());
        assert!(service.store().pending.is_empty());
        assert_eq!(service.store().current_revision, 1);
    }

    #[test]
    fn claimed_submit_uses_tool_revision_when_session_revision_has_advanced() {
        let (binding, request, contract, aggregate_revision) = submit_fixture();
        assert!(aggregate_revision > 1);
        let mut service = Stage2ToolService::new_claimed(
            SubmitStore {
                current_revision: 1,
                expected_execution_epoch: 7,
                contract,
                pending: Vec::new(),
                base_revisions: Vec::new(),
            },
            execution_authority(7),
        );

        let result = ResourceStage2HostToolDispatcher::submit_node_result(
            &mut service,
            &binding,
            request,
            &BTreeSet::new(),
            2,
        )
        .expect("first claimed submit");

        assert_eq!(
            result,
            json!({"accepted": true, "submitted_field_ids": ["resource_definition"]})
        );
        assert_eq!(service.store().base_revisions, vec![1, 2]);
    }

    #[test]
    fn claimed_submit_rejects_a_superseded_execution_epoch_without_writing() {
        let (binding, request, contract, _) = submit_fixture();
        let mut service = Stage2ToolService::new_claimed(
            SubmitStore {
                current_revision: 1,
                expected_execution_epoch: 8,
                contract,
                pending: Vec::new(),
                base_revisions: Vec::new(),
            },
            execution_authority(7),
        );

        assert_eq!(
            ResourceStage2HostToolDispatcher::submit_node_result(
                &mut service,
                &binding,
                request,
                &BTreeSet::new(),
                2,
            ),
            Err(CONFLICT)
        );
        assert!(service.store().base_revisions.is_empty());
        assert!(service.store().pending.is_empty());
        assert_eq!(service.store().current_revision, 1);
    }

    #[test]
    fn research_handlers_map_to_business_tool_names() {
        assert_eq!(
            tool_name_from_handler_ref("resource.stage2.search_baidu_baike"),
            Ok(RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME)
        );
        assert_eq!(
            tool_name_from_handler_ref("resource.stage2.read_wikipedia_page"),
            Ok(RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME)
        );
        assert_eq!(
            tool_name_from_handler_ref("resource.stage2.read_web_page_full"),
            Ok(RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME)
        );
    }

    #[test]
    fn unavailable_baidu_baike_credential_is_an_ordinary_tool_result() {
        assert_eq!(
            baidu_baike_unavailable_result().expect("unavailable result"),
            json!({
                "available": false,
                "reason_code": BAIDU_API_KEY_UNAVAILABLE,
            })
        );
    }

    #[test]
    fn research_tools_are_rechecked_against_the_trusted_node() {
        assert!(
            authorize_research_tool(
                RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME,
                &trusted_context("encyclopedia")
            )
            .is_ok()
        );
        assert!(
            authorize_research_tool(
                RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME,
                &trusted_context("comment-review")
            )
            .is_err()
        );
        assert!(
            authorize_research_tool(
                RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME,
                &trusted_context("comment-review")
            )
            .is_ok()
        );
        assert!(
            authorize_research_tool(
                RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME,
                &trusted_context("encyclopedia")
            )
            .is_ok()
        );
        assert!(
            authorize_research_tool(
                RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME,
                &trusted_context("tags")
            )
            .is_err()
        );
    }

    #[test]
    fn legacy_read_and_write_are_rejected_for_information_nodes() {
        let information = trusted_context("tags");
        assert_eq!(
            reject_legacy_information_tool(RESOURCE_STAGE2_READ_TOOL_NAME, &information),
            Err(FORBIDDEN)
        );
        assert_eq!(
            reject_legacy_information_tool(RESOURCE_STAGE2_WRITE_TOOL_NAME, &information),
            Err(FORBIDDEN)
        );
        assert!(
            reject_legacy_information_tool(RESOURCE_STAGE2_SUBMIT_TOOL_NAME, &information).is_ok()
        );

        let mut authoring = information;
        authoring.mode = ResourceStage2ToolBindingMode::PipelineAuthoring;
        assert!(reject_legacy_information_tool(RESOURCE_STAGE2_READ_TOOL_NAME, &authoring).is_ok());
        assert!(
            reject_legacy_information_tool(RESOURCE_STAGE2_WRITE_TOOL_NAME, &authoring).is_ok()
        );
    }

    #[test]
    fn baidu_candidates_are_normalized_with_their_source_url() {
        let candidate = parse_baidu_candidate(&json!({
            "lemma_id": 114923,
            "lemma_title": "刘德华",
            "lemma_desc": "华语影视男演员",
            "is_default": 1,
            "url": "https://baike.baidu.com/item/example/114923"
        }))
        .expect("candidate");
        assert_eq!(candidate.lemma_id, 114923);
        assert_eq!(candidate.title, "刘德华");
        assert!(candidate.is_default);
        assert!(candidate.url.starts_with("https://baike.baidu.com/"));
    }

    #[test]
    fn wikipedia_candidates_keep_page_ids_and_stable_urls() {
        let candidate = parse_wikipedia_candidate(
            "zh",
            &json!({
                "pageid": 123,
                "title": "示例",
                "snippet": "搜索片段"
            }),
        )
        .expect("candidate");
        assert_eq!(candidate.page_id, 123);
        assert_eq!(candidate.url, "https://zh.wikipedia.org/?curid=123");
    }

    #[test]
    fn full_page_url_policy_rejects_credentials_private_hosts_and_special_ports() {
        for url in [
            "https://user:secret@example.com/article",
            "http://localhost/article",
            "https://127.0.0.1/article",
            "https://10.1.2.3/article",
            "https://example.com:8443/article",
        ] {
            assert!(normalize_web_page_url(url).is_err(), "{url}");
        }
        assert_eq!(
            normalize_web_page_url("HTTPS://Example.COM/a/../article#section")
                .expect("public URL")
                .as_str(),
            "https://example.com/article"
        );
        assert_eq!(
            normalize_web_page_url("http://example.com/article")
                .expect("public HTTP URL")
                .as_str(),
            "http://example.com/article"
        );
    }

    #[test]
    fn private_and_special_addresses_are_not_research_targets() {
        for address in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.1.1",
            "192.0.2.1",
            "224.0.0.1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
        ] {
            assert!(
                !is_public_ip(address.parse().expect("IP address")),
                "{address}"
            );
        }
        assert!(is_public_ip("1.1.1.1".parse().expect("public IP")));
    }

    #[test]
    fn full_page_reader_accepts_only_textual_response_types() {
        assert!(supported_web_page_content_type("text/html; charset=utf-8"));
        assert!(supported_web_page_content_type("application/xhtml+xml"));
        assert!(!supported_web_page_content_type("application/octet-stream"));
        assert!(!supported_web_page_content_type("image/png"));
    }
}
