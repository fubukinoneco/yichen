use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const INVALID: &str = "agent.conversation_trace_response_invalid";
const MAX_NUMBER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    pub(super) request_id: String,
    pub(super) flow: String,
    pub(super) category: String,
    pub(super) cursor: Option<String>,
}

impl Query {
    pub(super) fn valid(&self) -> bool {
        identifier(&self.request_id, 128)
            && self.request_id.as_bytes()[0].is_ascii_alphanumeric()
            && matches!(self.flow.as_str(), "message" | "interaction")
            && matches!(self.category.as_str(), "tools" | "model" | "prompts")
            && self.cursor.as_deref().is_none_or(valid_cursor)
    }
}

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Projection {
    schema_version: u8,
    lookup_status: String,
    flow: String,
    category: String,
    #[serde(deserialize_with = "required_nullable")]
    run_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    page: Option<Page>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Page {
    schema_version: u8,
    lookup_status: String,
    category: String,
    scope_sha256: String,
    watermark: u64,
    after_row_number: u64,
    record_limit: u8,
    decode_byte_limit: u64,
    decoded_bytes: u64,
    records: Vec<Record>,
    #[serde(deserialize_with = "required_nullable")]
    next_cursor: Option<String>,
    private_payloads: String,
    semantic_progress: String,
    coverage: Coverage,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Coverage {
    scope: String,
    exhausted: bool,
    complete: bool,
    records_seen_before: u64,
    records_seen: u64,
    retained_records_at_start: u64,
    removed_records: u64,
    gap_reasons: Vec<String>,
    missing_original_hashes: u64,
    omitted_payload_records: u64,
    #[serde(deserialize_with = "required_nullable")]
    hashes_complete: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    row_number: u64,
    category: String,
    record_ref_sha256: String,
    #[serde(deserialize_with = "required_nullable")]
    record_payload_sha256: Option<String>,
    payload_status: String,
    #[serde(deserialize_with = "required_nullable")]
    execution_ref_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    invocation_ref_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    tool_call_ref_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    snapshot_ref_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    capability_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    tool_name: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    tool_id: Option<String>,
    replayed: bool,
    #[serde(deserialize_with = "required_nullable")]
    result_status: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    error_code: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    arguments_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    result_sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    hash_version: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    hash_scope: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    result_bytes: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    journal_request: Option<JournalRequest>,
    #[serde(deserialize_with = "required_nullable")]
    journal_result: Option<JournalResult>,
    #[serde(deserialize_with = "required_nullable")]
    attempt: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    sequence: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    message_count: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    tool_count: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    input_tokens: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    output_tokens: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    total_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalRequest {
    schema_version: u8,
    dataset: String,
    action: String,
    source_refs_present: bool,
    source_refs_shape: String,
    #[serde(deserialize_with = "required_nullable")]
    source_ref_count: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalResult {
    schema_version: u8,
    dataset: String,
    action: String,
    disposition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mutation_id: Option<String>,
}

fn identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
}

fn sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_cursor(value: &str) -> bool {
    let Some((body, signature)) = value.split_once('.') else {
        return false;
    };
    !body.is_empty()
        && value.len() <= 2048
        && sha(signature)
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn journal_identity(dataset: &str, action: &str) -> bool {
    matches!(
        dataset,
        "weekly_journals" | "monthly_journals" | "yearly_journals"
    ) && matches!(action, "create" | "update" | "delete")
}

impl Record {
    fn valid(&self, category: &str) -> bool {
        let tool = matches!(self.category.as_str(), "tool_call" | "tool_result");
        let category_matches = match category {
            "tools" => tool,
            "model" => matches!(
                self.category.as_str(),
                "llm_request" | "llm_event" | "model_output"
            ),
            "prompts" => self.category == "prompt_snapshot",
            _ => false,
        };
        let references = [
            &self.record_payload_sha256,
            &self.execution_ref_sha256,
            &self.invocation_ref_sha256,
            &self.tool_call_ref_sha256,
            &self.snapshot_ref_sha256,
            &self.arguments_sha256,
            &self.result_sha256,
        ];
        let counters = [
            self.result_bytes,
            self.attempt,
            self.sequence,
            self.message_count,
            self.tool_count,
            self.input_tokens,
            self.output_tokens,
            self.total_tokens,
        ];
        if !category_matches
            || !sha(&self.record_ref_sha256)
            || references
                .iter()
                .any(|value| value.as_deref().is_some_and(|value| !sha(value)))
            || counters.iter().flatten().any(|value| *value > MAX_NUMBER)
            || !matches!(self.payload_status.as_str(), "available" | "omitted_size")
            || [
                &self.capability_id,
                &self.tool_name,
                &self.tool_id,
                &self.error_code,
            ]
            .iter()
            .any(|value| {
                value
                    .as_deref()
                    .is_some_and(|value| !identifier(value, 160))
            })
        {
            return false;
        }
        if let Some(version) = &self.hash_version {
            let (scope, digest) = if self.category == "tool_call" {
                ("tool_request.arguments", &self.arguments_sha256)
            } else {
                ("tool_result.output", &self.result_sha256)
            };
            if !tool
                || version != "canonical-json-sha256-v1"
                || self.hash_scope.as_deref() != Some(scope)
                || digest.is_none()
            {
                return false;
            }
        } else if self.hash_scope.is_some() {
            return false;
        }
        if !tool
            && (self.execution_ref_sha256.is_some()
                || self.tool_call_ref_sha256.is_some()
                || self.capability_id.is_some()
                || self.tool_name.is_some()
                || self.tool_id.is_some()
                || self.replayed
                || self.result_status.is_some()
                || self.error_code.is_some()
                || self.arguments_sha256.is_some()
                || self.result_sha256.is_some()
                || self.hash_version.is_some()
                || self.result_bytes.is_some()
                || self.journal_request.is_some()
                || self.journal_result.is_some())
        {
            return false;
        }
        if tool && counters[1..].iter().any(Option::is_some) {
            return false;
        }
        if self.category == "tool_call"
            && (self.result_status.is_some()
                || self.result_sha256.is_some()
                || self.result_bytes.is_some()
                || self.error_code.is_some()
                || self.journal_result.is_some())
        {
            return false;
        }
        if self.category == "tool_result"
            && (self.replayed || self.arguments_sha256.is_some() || self.journal_request.is_some())
        {
            return false;
        }
        if self.result_status.as_deref().is_some_and(|status| {
            !matches!(
                status,
                "succeeded"
                    | "failed"
                    | "cancelled"
                    | "denied"
                    | "timed_out"
                    | "confirmation_required"
                    | "skipped"
                    | "uncertain"
            )
        }) {
            return false;
        }
        if let Some(request) = &self.journal_request {
            if self.capability_id.as_deref() != Some("beichen.xingshi.mutate_business")
                || self.tool_name.as_deref() != Some("xingshi_mutate_business")
                || request.schema_version != 1
                || !journal_identity(&request.dataset, &request.action)
                || !match (
                    request.source_refs_present,
                    request.source_refs_shape.as_str(),
                    request.source_ref_count,
                ) {
                    (true, "array", Some(count)) => count <= 128,
                    (true, "invalid", None) | (false, "missing", None) => true,
                    _ => false,
                }
            {
                return false;
            }
        }
        if let Some(result) = &self.journal_result {
            if self.capability_id.as_deref() != Some("beichen.xingshi.mutate_business")
                || self.tool_name.as_deref() != Some("xingshi_mutate_business")
                || result.schema_version != 1
                || !journal_identity(&result.dataset, &result.action)
                || !matches!(
                    (result.action.as_str(), result.disposition.as_str()),
                    ("create", "created") | ("update", "updated") | ("delete", "deleted")
                )
                || result.mutation_id.as_deref().is_some_and(|id| {
                    !id.strip_prefix("gateway-").is_some_and(|tail| {
                        tail.len() == 32
                            && tail
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    })
                })
            {
                return false;
            }
        }
        true
    }
}

pub(super) fn redacted(value: &Value, query: &Query) -> Result<Value, String> {
    let projection: Projection =
        serde_json::from_value(value.clone()).map_err(|_| INVALID.to_owned())?;
    if !query.valid()
        || projection.schema_version != 1
        || projection.flow != query.flow
        || projection.category != query.category
    {
        return Err(INVALID.to_owned());
    }
    match (
        projection.lookup_status.as_str(),
        &projection.run_id,
        &projection.page,
    ) {
        ("not_found", None, None) => (),
        ("found", Some(run_id), Some(page)) if identifier(run_id, 160) => {
            let coverage = &page.coverage;
            let gaps = &coverage.gap_reasons;
            let is_tools = page.category == "tools";
            if page.schema_version != 1
                || page.lookup_status != "found"
                || page.category != query.category
                || !sha(&page.scope_sha256)
                || page.watermark > MAX_NUMBER
                || page.after_row_number > page.watermark
                || page.record_limit != 32
                || page.records.len() > 32
                || page.decode_byte_limit != 262_144
                || page.decoded_bytes > page.decode_byte_limit
                || page.private_payloads != "not_exported"
                || page.semantic_progress != "unknown"
                || page
                    .next_cursor
                    .as_deref()
                    .is_some_and(|value| !valid_cursor(value))
                || coverage.scope != "category_record_metadata"
                || coverage.exhausted != page.next_cursor.is_none()
                || coverage.complete != (coverage.exhausted && gaps.is_empty())
                || coverage
                    .records_seen_before
                    .checked_add(page.records.len() as u64)
                    != Some(coverage.records_seen)
                || [
                    coverage.records_seen_before,
                    coverage.records_seen,
                    coverage.retained_records_at_start,
                    coverage.removed_records,
                    coverage.missing_original_hashes,
                    coverage.omitted_payload_records,
                ]
                .iter()
                .any(|value| *value > MAX_NUMBER)
                || coverage.missing_original_hashes > coverage.records_seen
                || coverage.omitted_payload_records > coverage.records_seen
                || coverage.hashes_complete
                    != if is_tools {
                        Some(
                            coverage.complete
                                && coverage.missing_original_hashes == 0
                                && coverage.omitted_payload_records == 0,
                        )
                    } else {
                        None
                    }
                || gaps.len() > 3
                || gaps.iter().enumerate().any(|(index, gap)| {
                    !matches!(
                        gap.as_str(),
                        "untracked_history" | "retained_records_removed" | "count_changed"
                    ) || gaps[..index].contains(gap)
                })
                || (coverage.removed_records > 0)
                    != gaps.iter().any(|value| value == "retained_records_removed")
                || (coverage.complete
                    && coverage.records_seen != coverage.retained_records_at_start)
                || (query.cursor.is_none()
                    && (page.after_row_number != 0 || coverage.records_seen_before != 0))
                || (query.cursor.is_some()
                    && (page.after_row_number == 0 || coverage.records_seen_before == 0))
            {
                return Err(INVALID.to_owned());
            }
            let mut previous = page.after_row_number;
            for record in &page.records {
                if record.row_number <= previous
                    || record.row_number > page.watermark
                    || !record.valid(&page.category)
                {
                    return Err(INVALID.to_owned());
                }
                previous = record.row_number;
            }
        }
        _ => return Err(INVALID.to_owned()),
    }
    serde_json::to_value(projection).map_err(|_| INVALID.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{path::PathBuf, process::Command, sync::OnceLock};

    fn fixtures() -> &'static Value {
        static FIXTURES: OnceLock<Value> = OnceLock::new();
        FIXTURES.get_or_init(|| {
            let root = std::env::var_os("YICHEN_PROJECT_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."));
            let output = Command::new(
                std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into()),
            )
            .arg("-B")
            .arg(root.join("tests/fixtures/conversation_trace_bridge.py"))
            .current_dir(&root)
            .env("PYTHONPATH", &root)
            .output()
            .expect("start real recorder/producer fixture");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice(&output.stdout).expect("one fixture JSON")
        })
    }

    fn query(value: &Value) -> Query {
        serde_json::from_value(value["query"].clone()).unwrap()
    }

    #[test]
    fn actual_recorder_repository_producer_pages_are_strictly_typed() {
        for case in fixtures().as_array().unwrap() {
            let output =
                redacted(&case["response"], &query(case)).expect("real Python producer DTO");
            assert_eq!(output, case["response"]);
            assert!(!output.to_string().contains("PRIVATE-"));
        }
    }

    #[test]
    fn private_expansion_nullable_omission_and_false_completeness_are_rejected() {
        let case = &fixtures()[0];
        let query = query(case);
        for pointer in ["", "/page", "/page/coverage", "/page/records/0"] {
            let mut response = case["response"].clone();
            response.pointer_mut(pointer).unwrap()["private_body"] = json!("PRIVATE-BODY");
            assert!(redacted(&response, &query).is_err(), "{pointer}");
        }
        for (pointer, value) in [
            ("/page/coverage/complete", json!(true)),
            ("/page/coverage/hashes_complete", json!(true)),
            ("/page/coverage/records_seen", json!(999)),
            ("/page/records/0/row_number", json!(0)),
            ("/page/records/0/hash_scope", json!("all_private_state")),
            ("/page/records/0/hash_version", json!("future")),
            (
                "/page/records/0/arguments_sha256",
                json!("PRIVATE-ARGUMENTS"),
            ),
        ] {
            let mut response = case["response"].clone();
            *response.pointer_mut(pointer).unwrap() = value;
            assert!(redacted(&response, &query).is_err(), "{pointer}");
        }
        let mut omitted = case["response"].clone();
        omitted["page"]["records"][0]
            .as_object_mut()
            .unwrap()
            .remove("result_sha256");
        assert!(redacted(&omitted, &query).is_err());
    }

    #[test]
    fn query_rejects_forged_identity_and_keeps_scope_server_bound() {
        assert!(
            serde_json::from_value::<Query>(json!({"request_id":"request-1", "flow":"message",
            "category":"tools", "owner_id":"someone-else"}))
            .is_err()
        );
        let mut query = query(&fixtures()[0]);
        query.category = "all".to_owned();
        assert!(!query.valid());
    }
}
