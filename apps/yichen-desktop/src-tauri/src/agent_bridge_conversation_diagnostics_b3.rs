use super::ConversationDiagnosticsProjection;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashSet};

fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(value)
}

pub(super) fn present_journals<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<Vec<ConversationJournalMutationProjection>>, D::Error> {
    // Omission is legacy schema 2; explicit null is not an empty observation.
    Vec::deserialize(value).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConversationJournalMutationProjection {
    attempt_ordinal: u16,
    #[serde(deserialize_with = "nullable")]
    request: Option<JournalRequest>,
    #[serde(deserialize_with = "nullable")]
    result: Option<JournalResult>,
    request_records: u16,
    result_records: u16,
    #[serde(deserialize_with = "nullable")]
    result_status: Option<JournalStatus>,
    complete_evidence: bool,
    explicit_empty_source_refs_succeeded: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum JournalDataset {
    WeeklyJournals,
    MonthlyJournals,
    YearlyJournals,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum JournalAction {
    Create,
    Update,
    Delete,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum JournalDisposition {
    Created,
    Updated,
    Unchanged,
    Deleted,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SourceRefsShape {
    Array,
    Missing,
    Invalid,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum JournalStatus {
    Succeeded,
    Failed,
    Cancelled,
    ConfirmationRequired,
}
impl JournalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::ConfirmationRequired => "confirmation_required",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalRequest {
    schema_version: u8,
    dataset: JournalDataset,
    action: JournalAction,
    source_refs_present: bool,
    source_refs_shape: SourceRefsShape,
    #[serde(deserialize_with = "nullable")]
    source_ref_count: Option<u16>,
}
impl JournalRequest {
    fn valid(&self) -> bool {
        self.schema_version == 1
            && matches!(
                (
                    self.source_refs_present,
                    self.source_refs_shape,
                    self.source_ref_count
                ),
                (true, SourceRefsShape::Array, Some(0..=128))
                    | (true, SourceRefsShape::Invalid, None)
                    | (false, SourceRefsShape::Missing, None)
            )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalResult {
    schema_version: u8,
    dataset: JournalDataset,
    action: JournalAction,
    disposition: JournalDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mutation_id: Option<String>,
}
impl JournalResult {
    fn valid(&self) -> bool {
        self.schema_version == 1
            && self.mutation_id.as_deref().is_none_or(|value| {
                value.strip_prefix("gateway-").is_some_and(|suffix| suffix.len() == 32
                    && suffix.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
            })
            && matches!(
                (self.action, self.disposition),
                (JournalAction::Create, JournalDisposition::Created)
                    | (JournalAction::Update, JournalDisposition::Updated | JournalDisposition::Unchanged)
                    | (JournalAction::Delete, JournalDisposition::Deleted)
            )
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum BudgetDimension {
    ModelInvocations,
    ModelInputTokens,
    ModelOutputTokens,
    CostMicrounits,
    ToolCalls,
    ToolActiveMilliseconds,
    ActiveMilliseconds,
    Retries,
    ProactiveContacts,
}
impl BudgetDimension {
    const ALL: [Self; 9] = [
        Self::ModelInvocations,
        Self::ModelInputTokens,
        Self::ModelOutputTokens,
        Self::CostMicrounits,
        Self::ToolCalls,
        Self::ToolActiveMilliseconds,
        Self::ActiveMilliseconds,
        Self::Retries,
        Self::ProactiveContacts,
    ];
}
type BudgetVector = BTreeMap<BudgetDimension, u64>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BudgetMetering {
    Metered,
    PartiallyMetered,
    NotMetered,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BudgetOwnerBinding {
    ExactStandaloneRun,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum BudgetAccount {
    Unavailable {},
    NotObservedStandalone { all_budget_absent_claimed: bool },
    Observed(Box<ObservedBudgetAccount>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservedBudgetAccount {
    owner_binding: BudgetOwnerBinding,
    revision: u64,
    metering_state: BudgetMetering,
    hard_limits: BudgetVector,
    granted: BudgetVector,
    reserved: BudgetVector,
    consumed: BudgetVector,
    overrun: BudgetVector,
}
impl BudgetAccount {
    fn valid(&self) -> bool {
        match self {
            Self::Unavailable {} => true,
            Self::NotObservedStandalone {
                all_budget_absent_claimed,
            } => !all_budget_absent_claimed,
            Self::Observed(account) => {
                account.revision > 0
                    && BudgetDimension::ALL.into_iter().all(|dimension| {
                        let granted = account.granted.get(&dimension).copied().unwrap_or(0);
                        let Some(used) = account
                            .reserved
                            .get(&dimension)
                            .copied()
                            .unwrap_or(0)
                            .checked_add(account.consumed.get(&dimension).copied().unwrap_or(0))
                        else {
                            return false;
                        };
                        account.overrun.get(&dimension).copied().unwrap_or(0)
                            == used.saturating_sub(granted)
                            && account
                                .hard_limits
                                .get(&dimension)
                                .is_none_or(|hard| granted <= *hard)
                    })
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BudgetSnapshotRelation {
    SameOwnerNonAtomicReads,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum PersonalityStatus {
    Ready,
    Missing,
    Corrupt,
    Unreadable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProviderRetry {
    max_retries: u64,
    max_reconnects: u64,
    timeout_seconds: f64,
    #[serde(deserialize_with = "nullable")]
    total_timeout_seconds: Option<f64>,
    timeout_is_hard_ceiling: bool,
    timeout_is_fixed_budget: bool,
}
impl ProviderRetry {
    fn valid(&self) -> bool {
        self.timeout_seconds.is_finite()
            && self.timeout_seconds > 0.0
            && self.timeout_seconds <= 1800.0
            && self
                .total_timeout_seconds
                .is_none_or(|seconds| seconds.is_finite() && seconds > 0.0 && seconds <= 86_400.0)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum LiveBudgetPolicy {
    Unavailable {},
    Observed(Box<ObservedBudgetPolicy>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservedBudgetPolicy {
    settings_revision: u64,
    hard_limits: BudgetVector,
    agent_max_active_seconds: f64,
    agent_max_context_tokens: u64,
    reserved_output_tokens: u64,
    provider_retry: ProviderRetry,
    personality_status: PersonalityStatus,
    personality_matches_sole_enabled_model: bool,
    #[serde(deserialize_with = "nullable")]
    sole_enabled_model_max_tokens: Option<i64>,
    agent_active_boundary_is_not_inflight_provider_preemption: bool,
}
impl LiveBudgetPolicy {
    fn valid(&self) -> bool {
        match self {
            Self::Unavailable {} => true,
            Self::Observed(policy) => {
                policy.agent_max_active_seconds.is_finite()
                    && policy.agent_max_active_seconds > 0.0
                    && policy.agent_max_context_tokens >= 2048
                    && policy.reserved_output_tokens >= 256
                    && policy.reserved_output_tokens < policy.agent_max_context_tokens
                    && policy.provider_retry.valid()
                    && policy.agent_active_boundary_is_not_inflight_provider_preemption
                    && (policy.personality_matches_sole_enabled_model
                        || policy.sole_enabled_model_max_tokens.is_none())
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConversationBudgetProjection {
    account: BudgetAccount,
    live_policy: LiveBudgetPolicy,
    snapshot_relation: BudgetSnapshotRelation,
    estimated_tokens_are_not_billing_caps: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operations: Option<BudgetOperations>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum BudgetOperations {
    Unavailable {},
    Observed(Box<ObservedBudgetOperations>),
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReservationStatus { Reserved, Settled, Released, Uncertain }

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RenewalOutcome { Approved, PartiallyApproved, Rejected, RequiresUser, Fused }

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RenewalReason {
    BudgetOverrun, UncertainEffect, NoObservableProgress, UserApprovalRequired,
    DimensionRequiresPolicy, HardLimitExhausted, ObservableProgress, AutoSegmentOrHardLimit,
    SettledUsageBudgetReview, UnchangedUsageReviewLimit,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReservationObservation {
    reservation_ref_sha256: String,
    operation_fingerprint: String,
    status: ReservationStatus,
    requested: BudgetVector,
    actual: BudgetVector,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RenewalObservation {
    renewal_ref_sha256: String,
    outcome: RenewalOutcome,
    requested: BudgetVector,
    approved: BudgetVector,
    reason_codes: Vec<RenewalReason>,
    reason_codes_known: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservedBudgetOperations {
    record_limit: u8,
    has_more_reservations: bool,
    has_more_renewals: bool,
    progress_signature_is_semantic: bool,
    reservations: Vec<ReservationObservation>,
    renewals: Vec<RenewalObservation>,
}

impl BudgetOperations {
    fn valid(&self) -> bool {
        let Self::Observed(value) = self else { return true; };
        value.record_limit == 32 && !value.progress_signature_is_semantic
            && value.reservations.len() <= 32 && value.renewals.len() <= 32
            && (!value.has_more_reservations || value.reservations.len() == 32)
            && (!value.has_more_renewals || value.renewals.len() == 32)
            && value.reservations.iter().all(|row| {
                super::valid_lower_hex_64(&row.reservation_ref_sha256)
                    && super::valid_lower_hex_64(&row.operation_fingerprint)
                    && !row.requested.is_empty()
                    && row.requested.values().all(|value| *value > 0)
                    && (row.status == ReservationStatus::Settled || row.actual.is_empty())
            })
            && value.renewals.iter().all(|row| {
                super::valid_lower_hex_64(&row.renewal_ref_sha256)
                    && !row.requested.is_empty()
                    && row.requested.values().all(|value| *value > 0)
                    && row.approved.values().all(|value| *value > 0)
                    && row.reason_codes.len() <= 32
                    && (!row.reason_codes_known || !row.reason_codes.is_empty())
                    && (matches!(row.outcome, RenewalOutcome::Approved | RenewalOutcome::PartiallyApproved)
                        != row.approved.is_empty())
            })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RecordedHashSource { OriginalRecordedHashOnly }

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum SemanticProgress { Unknown }

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ModelObservationCategory { LlmRequest, LlmEvent, ModelOutput }

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ModelObservation {
    category: ModelObservationCategory,
    #[serde(deserialize_with = "nullable")]
    invocation_ref_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    snapshot_ref_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    parameters_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    result_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    attempt: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    sequence: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    message_count: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    tool_count: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    input_tokens: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    output_tokens: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    total_tokens: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ToolProgress {
    attempt_ordinal: u16,
    #[serde(deserialize_with = "nullable")]
    execution_ref_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    invocation_ref_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    arguments_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    result_sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    result_bytes: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConversationProgressProjection {
    schema_version: u8,
    hash_source: RecordedHashSource,
    semantic_progress: SemanticProgress,
    history_truncated: bool,
    model_records_truncated: bool,
    model_observations: Vec<ModelObservation>,
    tools: Vec<ToolProgress>,
}

impl ConversationProgressProjection {
    fn valid(&self, projection: &ConversationDiagnosticsProjection) -> bool {
        let hash = |value: &Option<String>| value.as_deref().is_none_or(super::valid_lower_hex_64);
        let number = |value: Option<u64>| value.is_none_or(|value| value <= 9_007_199_254_740_991);
        let mut ordinals = HashSet::new();
        self.schema_version == 1 && projection.lookup_status == "found"
            && self.history_truncated == (projection.trace.truncated == Some(true)
                || projection.trace.tool_records_truncated == Some(true))
            && self.model_observations.len() <= 32
            && self.model_observations.len() <= usize::from(projection.trace.records_read)
            && (!self.model_records_truncated || self.model_observations.len() == 32)
            && self.model_observations.iter().all(|row| {
                [&row.invocation_ref_sha256, &row.snapshot_ref_sha256, &row.parameters_sha256,
                    &row.result_sha256].into_iter().all(hash)
                    && [row.attempt, row.sequence, row.message_count, row.tool_count,
                        row.input_tokens, row.output_tokens, row.total_tokens].into_iter().all(number)
            })
            && self.tools.len() <= projection.tools.len()
            && self.tools.iter().all(|row| {
                row.attempt_ordinal > 0 && row.attempt_ordinal <= 32
                    && ordinals.insert(row.attempt_ordinal)
                    && projection.tools.iter().any(|tool| tool.attempt_ordinal == row.attempt_ordinal)
                    && [&row.execution_ref_sha256, &row.invocation_ref_sha256,
                        &row.arguments_sha256, &row.result_sha256].into_iter().all(hash)
                    && number(row.result_bytes)
            })
    }
}

pub(super) fn valid(projection: &ConversationDiagnosticsProjection) -> bool {
    let journals = projection.journal_mutations.as_deref().unwrap_or_default();
    if projection.lookup_status == "not_found"
        && (!journals.is_empty() || projection.budget.is_some() || projection.progress.is_some())
    {
        return false;
    }
    if projection.progress.as_ref().is_some_and(|progress| !progress.valid(projection)) {
        return false;
    }
    if let Some(budget) = &projection.budget {
        if !budget.estimated_tokens_are_not_billing_caps
            || !budget.account.valid()
            || !budget.live_policy.valid()
            || budget.operations.as_ref().is_some_and(|operations| !operations.valid())
            || (matches!(budget.operations, Some(BudgetOperations::Observed(_)))
                && !matches!(budget.account, BudgetAccount::Observed(_)))
        {
            return false;
        }
    }
    if journals.len() > 32 || journals.len() > projection.tools.len() {
        return false;
    }
    let mut ordinals = HashSet::new();
    let mut retained_records = 0u16;
    for row in journals {
        let mut tools = projection
            .tools
            .iter()
            .filter(|tool| tool.attempt_ordinal == row.attempt_ordinal);
        let Some(tool) = tools.next() else {
            return false;
        };
        let Some(count) = row.request_records.checked_add(row.result_records) else {
            return false;
        };
        let Some(total) = retained_records.checked_add(count) else {
            return false;
        };
        retained_records = total;
        if row.attempt_ordinal == 0
            || row.attempt_ordinal > 32
            || !ordinals.insert(row.attempt_ordinal)
            || tools.next().is_some()
            || count == 0
            || retained_records > projection.trace.tool_records_returned
            || row
                .request
                .as_ref()
                .is_some_and(|request| !request.valid() || row.request_records != 1)
            || row
                .result
                .as_ref()
                .is_some_and(|result| !result.valid() || row.result_records != 1)
            || row.result_status.is_some_and(|status| {
                row.result_records != 1 || tool.result_status.as_deref() != Some(status.as_str())
            })
        {
            return false;
        }
        if row.complete_evidence {
            let (Some(request), Some(result)) = (&row.request, &row.result) else {
                return false;
            };
            // These are necessary conditions, not a reconstruction of Python's
            // redacted run/execution/capability identity proof or execution success.
            if row.request_records != 1
                || row.result_records != 1
                || request.dataset != result.dataset
                || request.action != result.action
                || projection.trace.truncated != Some(false)
                || projection.trace.tool_records_truncated != Some(false)
                || tool.replayed
                || tool.tool_name.as_deref() != Some("xingshi_mutate_business")
                || tool.request_record_count != 1
                || tool.result_record_count != 1
            {
                return false;
            }
        }
        let explicit_empty = row.complete_evidence
            && row.result_status == Some(JournalStatus::Succeeded)
            && row.result.as_ref().is_some_and(|result| result.disposition != JournalDisposition::Unchanged)
            && row.request.as_ref().is_some_and(|request| {
                request.source_refs_present
                    && request.source_refs_shape == SourceRefsShape::Array
                    && request.source_ref_count == Some(0)
            });
        if row.explicit_empty_source_refs_succeeded != explicit_empty {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::redacted_conversation_diagnostics;
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    fn producer_fixtures() -> &'static Value {
        static FIXTURES: OnceLock<Value> = OnceLock::new();
        FIXTURES.get_or_init(|| {
            let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
            let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
            let output = Command::new(python)
                .arg("-B")
                .arg(project_root.join("tests/fixtures/conversation_diagnostics_b3_bridge.py"))
                .current_dir(&project_root)
                .env("PYTHONPATH", &project_root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .expect("start the in-memory Python diagnostic producer fixture");
            assert!(
                output.status.success(),
                "Python fixture failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice(&output.stdout).expect("one bounded producer JSON document")
        })
    }

    fn fixture(name: &str) -> Value {
        producer_fixtures()
            .get(name)
            .expect("known actual producer case")
            .clone()
    }

    fn reject(value: &Value, label: &str) {
        assert_eq!(
            redacted_conversation_diagnostics(value, "message").unwrap_err(),
            "agent.conversation_diagnostics_response_invalid",
            "{label}"
        );
    }

    fn set(value: &mut Value, path: &str, replacement: Value) {
        *value
            .pointer_mut(path)
            .expect("existing fixture JSON pointer") = replacement;
    }

    fn object_paths(value: &Value, path: &str, paths: &mut Vec<String>) {
        match value {
            Value::Object(fields) => {
                paths.push(path.to_owned());
                for (key, child) in fields {
                    let escaped = key.replace('~', "~0").replace('/', "~1");
                    object_paths(child, &format!("{path}/{escaped}"), paths);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    object_paths(child, &format!("{path}/{index}"), paths);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn conversation_diagnostics_b3_actual_python_producer_preserves_new_evidence() {
        let cases = producer_fixtures()
            .as_object()
            .expect("named producer cases");
        assert_eq!(cases.len(), 31);
        for (name, input) in cases {
            let output = redacted_conversation_diagnostics(input, "message")
                .unwrap_or_else(|error| panic!("actual Python case {name}: {error}"));
            assert_eq!(
                output.get("journal_mutations"),
                input.get("journal_mutations"),
                "{name}"
            );
            assert_eq!(output.get("budget"), input.get("budget"), "{name}");
            assert_eq!(output.get("progress"), input.get("progress"), "{name}");
            assert!(!output.to_string().contains("PRIVATE-"), "{name}");
        }
        assert_eq!(cases["foreign_owner"], cases["not_found"]);
        assert!(cases["not_found"].get("budget").is_none());
        let usage_review = &cases["usage_review_budget_renewals"];
        let renewals = &usage_review["budget"]["operations"]["renewals"];
        assert_eq!(renewals[0]["reason_codes"], json!(["settled_usage_budget_review"]));
        assert_eq!(renewals[1]["reason_codes"], json!(["unchanged_usage_review_limit"]));
        let mut unknown_reason = usage_review.clone();
        set(
            &mut unknown_reason,
            "/budget/operations/renewals/0/reason_codes/0",
            json!("unlisted_reason"),
        );
        assert_eq!(
            redacted_conversation_diagnostics(&unknown_reason, "message").unwrap_err(),
            "projection_schema"
        );
        let full = &cases["found_full"];
        assert_eq!(full["tools"][0]["tool_id"], Value::Null);
        assert_eq!(
            full["journal_mutations"][0]["explicit_empty_source_refs_succeeded"],
            true
        );
        assert_eq!(full["budget"]["account"]["overrun"]["model_invocations"], 1);
        assert_eq!(
            full["budget"]["account"]["hard_limits"]["model_invocations"],
            4
        );
        assert_eq!(
            full["budget"]["live_policy"]["hard_limits"]["model_invocations"],
            6
        );
        assert!(
            full["budget"]["account"]["hard_limits"]
                .get("model_input_tokens")
                .is_none()
        );
        assert_eq!(
            full["budget"]["account"]["granted"]["model_input_tokens"],
            1000
        );
        assert_eq!(
            cases["failed_result"]["journal_mutations"][0]["complete_evidence"],
            true
        );
        assert_eq!(
            cases["failed_result"]["journal_mutations"][0]["explicit_empty_source_refs_succeeded"],
            false
        );
        assert_eq!(
            cases["unknown_journal_status"]["journal_mutations"][0]["result_status"],
            Value::Null
        );
        assert_eq!(
            cases["unknown_journal_status"]["journal_mutations"][0]["complete_evidence"],
            true
        );
        assert_eq!(
            cases["zero_policy_revision_nullable_retry"]["budget"]["live_policy"]["settings_revision"],
            0
        );
        assert_eq!(
            cases["zero_policy_revision_nullable_retry"]["budget"]["live_policy"]["provider_retry"]
                ["total_timeout_seconds"],
            Value::Null
        );
        assert_eq!(
            cases["negative_max_tokens"]["budget"]["live_policy"]["sole_enabled_model_max_tokens"],
            -5
        );
        assert_eq!(
            cases["sparse_empty_account"]["budget"]["account"]["granted"],
            json!({})
        );
        assert_eq!(
            cases["all_budget_dimensions"]["budget"]["account"]["granted"]
                .as_object()
                .unwrap()
                .len(),
            9
        );
    }

    #[test]
    fn journal_no_effect_projection_does_not_prove_an_empty_source_write() {
        let mut input = fixture("found_full");
        let row = &mut input["journal_mutations"][0];
        row["request"]["action"] = json!("update");
        row["result"]["action"] = json!("update");
        row["result"]["disposition"] = json!("unchanged");
        row["explicit_empty_source_refs_succeeded"] = json!(false);
        let output = redacted_conversation_diagnostics(&input, "message").unwrap();
        assert_eq!(output["journal_mutations"][0]["result"]["disposition"], "unchanged");
        input["journal_mutations"][0]["explicit_empty_source_refs_succeeded"] = json!(true);
        reject(&input, "unchanged cannot prove a business write");
    }

    #[test]
    fn conversation_progress_keeps_unknowns_and_rejects_private_or_semantic_claims() {
        let input = fixture("recorded_progress");
        let output = redacted_conversation_diagnostics(&input, "message").unwrap();
        assert_eq!(output["progress"]["semantic_progress"], "unknown");
        assert_eq!(output["progress"]["tools"][0]["arguments_sha256"], input["progress"]["tools"][0]["arguments_sha256"]);
        assert_eq!(output["progress"]["tools"][0]["result_sha256"], input["progress"]["tools"][0]["result_sha256"]);
        assert_ne!(output["progress"]["tools"][0]["arguments_sha256"], "a".repeat(64));
        assert_ne!(output["progress"]["tools"][0]["result_sha256"], "b".repeat(64));
        assert_eq!(output["progress"]["model_observations"][0]["input_tokens"], 31);
        assert_eq!(output["journal_mutations"][0]["result"]["mutation_id"], format!("gateway-{}", "c".repeat(32)));
        assert!(output["progress"]["model_observations"][0]["parameters_sha256"].is_null());
        for (path, replacement) in [
            ("/progress/semantic_progress", json!("progressed")),
            ("/progress/tools/0/arguments_sha256", json!("private body")),
            ("/progress/tools/0/attempt_ordinal", json!(32)),
            ("/progress/model_observations/0/input_tokens", json!(-1)),
            ("/progress/model_observations/0/category", json!("private")),
            ("/budget/operations/progress_signature_is_semantic", json!(true)),
        ] {
            let mut changed = input.clone();
            set(&mut changed, path, replacement);
            reject(&changed, path);
        }
        let mut expanded = input.clone();
        expanded["progress"]["model_observations"][0]["provider_usage"] = json!({"private": "payload"});
        reject(&expanded, "private model expansion");
    }

    #[test]
    fn conversation_diagnostics_b3_legacy_omission_does_not_invent_observations() {
        for name in ["found_full", "not_found"] {
            let mut legacy = fixture(name);
            legacy.as_object_mut().unwrap().remove("journal_mutations");
            legacy.as_object_mut().unwrap().remove("budget");
            let output = redacted_conversation_diagnostics(&legacy, "message").unwrap();
            assert!(output.get("journal_mutations").is_none());
            assert!(output.get("budget").is_none());
            legacy["budget"] = Value::Null;
            assert!(
                redacted_conversation_diagnostics(&legacy, "message")
                    .unwrap()
                    .get("budget")
                    .is_none()
            );
            legacy["journal_mutations"] = Value::Null;
            reject(
                &legacy,
                "null is not legacy journal omission or observed empty array",
            );
        }
    }

    #[test]
    fn conversation_diagnostics_b3_rejects_private_expansion_at_every_object_boundary() {
        for name in [
            "found_full",
            "not_found",
            "account_unavailable",
            "account_not_observed",
            "policy_unavailable",
        ] {
            let input = fixture(name);
            let mut paths = Vec::new();
            object_paths(&input, "", &mut paths);
            for path in paths {
                let mut expanded = input.clone();
                expanded
                    .pointer_mut(&path)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(
                        "private_payload".to_owned(),
                        json!({"secret": "PRIVATE-UNKNOWN"}),
                    );
                reject(&expanded, &format!("{name} unknown field at {path}"));
            }
        }
    }

    #[test]
    fn conversation_diagnostics_b3_rejects_journal_type_shape_scope_and_success_contradictions() {
        let full = fixture("found_full");
        for (path, invalid) in [
            ("/journal_mutations/0/attempt_ordinal", json!(0)),
            ("/journal_mutations/0/attempt_ordinal", json!(33)),
            ("/journal_mutations/0/attempt_ordinal", json!(-1)),
            ("/journal_mutations/0/attempt_ordinal", json!(true)),
            ("/journal_mutations/0/attempt_ordinal", json!(1.0)),
            ("/journal_mutations/0/request_records", json!(0)),
            ("/journal_mutations/0/request_records", json!(2)),
            ("/journal_mutations/0/result_records", json!(33)),
            ("/journal_mutations/0/complete_evidence", json!("true")),
            (
                "/journal_mutations/0/explicit_empty_source_refs_succeeded",
                json!(0),
            ),
            (
                "/journal_mutations/0/explicit_empty_source_refs_succeeded",
                json!(false),
            ),
            ("/journal_mutations/0/request/schema_version", json!(2)),
            ("/journal_mutations/0/request/schema_version", json!(true)),
            (
                "/journal_mutations/0/request/dataset",
                json!("PRIVATE-TABLE"),
            ),
            ("/journal_mutations/0/request/action", json!("upsert")),
            (
                "/journal_mutations/0/request/source_refs_present",
                json!(false),
            ),
            ("/journal_mutations/0/request/source_refs_present", json!(1)),
            (
                "/journal_mutations/0/request/source_refs_shape",
                json!("missing"),
            ),
            (
                "/journal_mutations/0/request/source_refs_shape",
                json!("invalid"),
            ),
            ("/journal_mutations/0/request/source_ref_count", Value::Null),
            ("/journal_mutations/0/request/source_ref_count", json!(true)),
            ("/journal_mutations/0/request/source_ref_count", json!(-1)),
            ("/journal_mutations/0/request/source_ref_count", json!(129)),
            ("/journal_mutations/0/result/schema_version", json!(0)),
            (
                "/journal_mutations/0/result/dataset",
                json!("monthly_journals"),
            ),
            ("/journal_mutations/0/result/action", json!("update")),
            ("/journal_mutations/0/result/disposition", json!("updated")),
            ("/journal_mutations/0/result_status", json!("denied")),
            ("/journal_mutations/0/result_status", json!("failed")),
            ("/journal_mutations/0/result_status", Value::Null),
            ("/journal_mutations/0/request", Value::Null),
            ("/journal_mutations/0/result", Value::Null),
            ("/tools/0/tool_name", json!("other_tool")),
            ("/tools/0/replayed", json!(true)),
            ("/tools/0/request_record_count", json!(2)),
            ("/tools/0/result_record_count", json!(2)),
            ("/trace/tool_records_returned", json!(1)),
            ("/trace/truncated", json!(true)),
            ("/trace/tool_records_truncated", json!(true)),
        ] {
            let mut invalid_input = full.clone();
            set(&mut invalid_input, path, invalid);
            reject(&invalid_input, path);
        }
        for name in [
            "replayed",
            "trace_truncated",
            "tool_truncated",
            "identity_conflict",
            "missing_result",
        ] {
            let mut contradiction = fixture(name);
            let row = contradiction["journal_mutations"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap();
            row["complete_evidence"] = json!(true);
            row["explicit_empty_source_refs_succeeded"] = json!(false);
            reject(&contradiction, name);
        }
        let mut not_found = fixture("not_found");
        not_found["budget"] = full["budget"].clone();
        reject(&not_found, "not_found must not observe any budget");
        not_found.as_object_mut().unwrap().remove("budget");
        not_found["journal_mutations"] = full["journal_mutations"].clone();
        reject(&not_found, "not_found must not observe journal attempts");

        let mut ambiguous = full.clone();
        ambiguous["tools"]
            .as_array_mut()
            .unwrap()
            .push(full["tools"][0].clone());
        reject(&ambiguous, "ambiguous generic ordinal join");
        let mut duplicate = full.clone();
        let mut second_tool = full["tools"][0].clone();
        second_tool["attempt_ordinal"] = json!(2);
        duplicate["tools"].as_array_mut().unwrap().push(second_tool);
        duplicate["journal_mutations"]
            .as_array_mut()
            .unwrap()
            .push(full["journal_mutations"][0].clone());
        duplicate["trace"]["records_read"] = json!(4);
        duplicate["trace"]["tool_records_returned"] = json!(4);
        reject(&duplicate, "duplicate journal ordinal");
        let mut orphan = full.clone();
        orphan["journal_mutations"][0]["attempt_ordinal"] = json!(2);
        reject(&orphan, "orphan journal ordinal");
        let mut oversized = full.clone();
        oversized["journal_mutations"] = json!(vec![full["journal_mutations"][0].clone(); 33]);
        reject(&oversized, "bounded retained journal attempts");
    }

    #[test]
    fn conversation_diagnostics_b3_requires_nullable_keys_without_defaulting_unknown_evidence() {
        let full = fixture("found_full");
        for (object, key) in [
            ("/journal_mutations/0", "request"),
            ("/journal_mutations/0", "result"),
            ("/journal_mutations/0", "result_status"),
            ("/journal_mutations/0/request", "source_ref_count"),
            ("/budget/live_policy", "sole_enabled_model_max_tokens"),
            (
                "/budget/live_policy/provider_retry",
                "total_timeout_seconds",
            ),
        ] {
            let mut missing = full.clone();
            missing
                .pointer_mut(object)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
            reject(&missing, &format!("required nullable {object}/{key}"));
        }
    }

    #[test]
    fn conversation_diagnostics_b3_rejects_invalid_budget_status_arithmetic_numbers_and_policy() {
        let full = fixture("found_full");
        for (path, invalid) in [
            ("/budget/snapshot_relation", json!("atomic")),
            (
                "/budget/estimated_tokens_are_not_billing_caps",
                json!(false),
            ),
            ("/budget/account/status", json!("ready")),
            ("/budget/account/owner_binding", json!("responsibility")),
            ("/budget/account/revision", json!(0)),
            ("/budget/account/revision", json!(true)),
            ("/budget/account/revision", json!(-1)),
            ("/budget/account/metering_state", json!("unlimited")),
            ("/budget/account/granted/model_invocations", json!(false)),
            ("/budget/account/granted/model_invocations", json!(3.0)),
            ("/budget/account/granted/model_invocations", json!(-1)),
            ("/budget/account/hard_limits/model_invocations", json!(2)),
            ("/budget/account/overrun/model_invocations", json!(0)),
            (
                "/budget/account/reserved/model_invocations",
                json!(u64::MAX),
            ),
            ("/budget/live_policy/status", json!("ready")),
            ("/budget/live_policy/settings_revision", json!(-1)),
            ("/budget/live_policy/settings_revision", json!(false)),
            ("/budget/live_policy/agent_max_active_seconds", json!(0)),
            ("/budget/live_policy/agent_max_active_seconds", json!("180")),
            ("/budget/live_policy/agent_max_context_tokens", json!(2047)),
            ("/budget/live_policy/reserved_output_tokens", json!(255)),
            ("/budget/live_policy/reserved_output_tokens", json!(8192)),
            ("/budget/live_policy/provider_retry/max_retries", json!(-1)),
            (
                "/budget/live_policy/provider_retry/max_reconnects",
                json!(false),
            ),
            (
                "/budget/live_policy/provider_retry/timeout_seconds",
                json!(0),
            ),
            (
                "/budget/live_policy/provider_retry/timeout_seconds",
                json!(1800.1),
            ),
            (
                "/budget/live_policy/provider_retry/total_timeout_seconds",
                json!(0),
            ),
            (
                "/budget/live_policy/provider_retry/total_timeout_seconds",
                json!(86400.1),
            ),
            (
                "/budget/live_policy/provider_retry/timeout_is_hard_ceiling",
                json!(1),
            ),
            (
                "/budget/live_policy/provider_retry/timeout_is_fixed_budget",
                json!("false"),
            ),
            ("/budget/live_policy/personality_status", json!("unknown")),
            (
                "/budget/live_policy/personality_matches_sole_enabled_model",
                json!(false),
            ),
            (
                "/budget/live_policy/personality_matches_sole_enabled_model",
                json!(1),
            ),
            (
                "/budget/live_policy/sole_enabled_model_max_tokens",
                json!(2048.0),
            ),
            (
                "/budget/live_policy/sole_enabled_model_max_tokens",
                json!(true),
            ),
            (
                "/budget/live_policy/sole_enabled_model_max_tokens",
                json!("PRIVATE-MODEL"),
            ),
            (
                "/budget/live_policy/agent_active_boundary_is_not_inflight_provider_preemption",
                json!(false),
            ),
        ] {
            let mut invalid_input = full.clone();
            set(&mut invalid_input, path, invalid);
            reject(&invalid_input, path);
        }
        let mut absent_claim = fixture("account_not_observed");
        absent_claim["budget"]["account"]["all_budget_absent_claimed"] = json!(true);
        reject(
            &absent_claim,
            "absence of this account is not absence of every budget",
        );
        let mut unrepresentable = full.to_string();
        unrepresentable =
            unrepresentable.replace("\"revision\":7", "\"revision\":18446744073709551616");
        let unrepresentable: Value = serde_json::from_str(&unrepresentable).unwrap();
        reject(&unrepresentable, "unrepresentable unsigned observation");
    }
}
