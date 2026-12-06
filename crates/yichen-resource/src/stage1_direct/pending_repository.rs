//! Narrow persistence boundary for Stage 1 model-tool writes.
//!
//! The Workbench never receives a database handle or a table name.  This
//! module instead carries fully typed replacements across one adapter-owned
//! transaction.  The adapter rechecks the protected context and revision
//! while it commits; the pure tool services validate every model-owned value
//! before they construct one of these mutations.

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage1PendingFactField, ResourceStage1PendingFactTarget, ResourceStage1PendingResource,
    ResourceStage1RunBinding, ResourceStage1Session, ResourceStage1ToolContext,
    ResourceStage1ToolName, ResourceStage1ToolReadPage, ResourceStage1ToolReceipt,
    ResourceStage1ToolResult, ResourceStage1ToolResultDisposition,
    ResourceStage1ToolValidationIssue, ResourceStage1TrustedToolCall,
};

use super::{Stage1DirectError, Stage1DirectErrorKind, authorize_trusted_tool_call};

/// Everything needed to authorize and validate one fixed tool call.  It is
/// loaded by trusted context, never by a model-supplied owner/session lookup.
#[derive(Clone, Debug)]
pub struct Stage1PendingToolSnapshot {
    pub session: ResourceStage1Session,
    pub binding: ResourceStage1RunBinding,
    /// Boundary calls use the session state revision; B/C calls use the bound
    /// pending target row revision.
    pub current_revision: u64,
    /// A compact, server-generated A-stage context.  It may contain only
    /// snapshot identifiers and safe metadata, never a host file path.
    pub boundary_context: Value,
    pub candidates: Vec<ResourceStage1PendingResource>,
    pub target: Option<ResourceStage1PendingFactTarget>,
    pub fields: Vec<ResourceStage1PendingFactField>,
    /// Durable per-binding observation state for the two paged B/C inputs.
    /// Context reads do not affect this state. It is intentionally separate
    /// from the mutable target rows so an interrupted host route cannot claim
    /// that the model saw a frozen page it never received.
    pub read_coverage: Stage1ReadCoverage,
}

/// Monotonic paged-read coverage for one protected B or C binding. Offsets
/// refer to the stable, field-id/classification-id sorted pages served by the
/// fixed tools. Historical bindings with no stored row read as the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stage1ReadCoverage {
    pub classification_next_offset: u64,
    pub classification_complete: bool,
    pub field_next_offset: u64,
    pub field_complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1ReadCoverageStream {
    Classification,
    Fields,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1ReadCoverageAdvance {
    Advanced(Stage1ReadCoverage),
    Replayed(Stage1ReadCoverage),
    RevisionConflict { current_revision: u64 },
    OutOfOrder { expected_offset: u64 },
}

pub(crate) fn advance_stage1_read_coverage(
    coverage: &mut Stage1ReadCoverage,
    stream: Stage1ReadCoverageStream,
    cursor: Option<&str>,
    page_size: u16,
    total_entries: u64,
) -> Stage1ReadCoverageAdvance {
    let start = match cursor {
        Some(value) => match value.parse::<u64>() {
            Ok(value) => value,
            Err(_) => {
                return Stage1ReadCoverageAdvance::OutOfOrder {
                    expected_offset: stage1_read_coverage_expected_offset(*coverage, stream),
                };
            }
        },
        None => 0,
    };
    if page_size == 0 || page_size > 128 {
        return Stage1ReadCoverageAdvance::OutOfOrder {
            expected_offset: stage1_read_coverage_expected_offset(*coverage, stream),
        };
    }
    let expected_offset = stage1_read_coverage_expected_offset(*coverage, stream);
    if expected_offset > total_entries || start > total_entries {
        return Stage1ReadCoverageAdvance::OutOfOrder { expected_offset };
    }
    let end = start
        .saturating_add(u64::from(page_size))
        .min(total_entries);
    if start > expected_offset || (start < expected_offset && end > expected_offset) {
        return Stage1ReadCoverageAdvance::OutOfOrder { expected_offset };
    }
    if start < expected_offset
        || (start == expected_offset
            && expected_offset == total_entries
            && stage1_read_coverage_complete(*coverage, stream))
    {
        return Stage1ReadCoverageAdvance::Replayed(*coverage);
    }

    stage1_set_read_coverage_stream(coverage, stream, end, end == total_entries);
    Stage1ReadCoverageAdvance::Advanced(*coverage)
}

#[must_use]
pub(crate) const fn stage1_read_coverage_expected_offset(
    coverage: Stage1ReadCoverage,
    stream: Stage1ReadCoverageStream,
) -> u64 {
    match stream {
        Stage1ReadCoverageStream::Classification => coverage.classification_next_offset,
        Stage1ReadCoverageStream::Fields => coverage.field_next_offset,
    }
}

#[must_use]
pub(crate) const fn stage1_read_coverage_complete(
    coverage: Stage1ReadCoverage,
    stream: Stage1ReadCoverageStream,
) -> bool {
    match stream {
        Stage1ReadCoverageStream::Classification => coverage.classification_complete,
        Stage1ReadCoverageStream::Fields => coverage.field_complete,
    }
}

fn stage1_set_read_coverage_stream(
    coverage: &mut Stage1ReadCoverage,
    stream: Stage1ReadCoverageStream,
    next_offset: u64,
    complete: bool,
) {
    match stream {
        Stage1ReadCoverageStream::Classification => {
            coverage.classification_next_offset =
                coverage.classification_next_offset.max(next_offset);
            coverage.classification_complete |= complete;
        }
        Stage1ReadCoverageStream::Fields => {
            coverage.field_next_offset = coverage.field_next_offset.max(next_offset);
            coverage.field_complete |= complete;
        }
    }
}

/// A durable idempotency record is tied to the protected run binding as well
/// as the model request digest.  Reusing a key for different input is never a
/// replay.
#[derive(Clone, Debug)]
pub struct Stage1StoredToolReceipt {
    pub request_sha256: String,
    pub receipt: ResourceStage1ToolReceipt,
}

/// Typed replacement data committed in one transaction.  There is no
/// publication, catalog, review-decision, filesystem, or SQL variant here.
#[derive(Clone, Debug)]
pub enum Stage1PendingMutationBody {
    Boundary {
        session: ResourceStage1Session,
        candidates: Vec<ResourceStage1PendingResource>,
    },
    Fact {
        target: ResourceStage1PendingFactTarget,
        fields: Vec<ResourceStage1PendingFactField>,
    },
    Verification {
        target: ResourceStage1PendingFactTarget,
        fields: Vec<ResourceStage1PendingFactField>,
    },
}

/// Adapter input for one compare-and-swap write.  The receipt is generated by
/// the pure service before the commit, so an adapter can persist the mutation
/// and its idempotency record atomically.
#[derive(Clone)]
pub struct Stage1PendingMutation {
    pub context: ResourceStage1ToolContext,
    pub expected_revision: u64,
    pub request_sha256: String,
    pub receipt: ResourceStage1ToolReceipt,
    pub body: Stage1PendingMutationBody,
}

/// Commit outcomes deliberately distinguish a stale write from a successful
/// retry.  The latter must preserve the first receipt exactly.
#[derive(Clone, Debug)]
pub enum Stage1PendingCommit {
    Applied,
    Replayed(ResourceStage1ToolReceipt),
    RevisionConflict { current_revision: u64 },
}

/// Minimal adapter contract for the six fixed Stage 1 tools.
///
/// `commit_tool_mutation` must run in a single transaction and, immediately
/// before writing, re-load the session/binding/target as applicable, repeat
/// the source-fence and protected-context guard, compare `expected_revision`,
/// and persist the matching idempotency receipt.  It must never turn a tool
/// mutation into official publication.
pub trait Stage1PendingRepository {
    type Error;

    fn load_tool_snapshot(
        &self,
        context: &ResourceStage1ToolContext,
    ) -> Result<Option<Stage1PendingToolSnapshot>, Self::Error>;

    fn load_tool_receipt(
        &self,
        context: &ResourceStage1ToolContext,
    ) -> Result<Option<Stage1StoredToolReceipt>, Self::Error>;

    fn read_boundary(
        &self,
        snapshot: &Stage1PendingToolSnapshot,
        action: &yichen_contracts::ResourceStage1BoundaryReadAction,
    ) -> Result<ResourceStage1ToolReadPage, Self::Error>;

    /// Atomically records that one host-produced B/C page was observable by
    /// the model. `total_entries` is derived from the frozen tool snapshot;
    /// concrete stores must independently bind it to their durable target.
    /// Repeating an already-covered page is safe, but a page that skips or
    /// expands beyond the next expected offset is rejected.
    fn advance_read_coverage(
        &self,
        context: &ResourceStage1ToolContext,
        expected_revision: u64,
        stream: Stage1ReadCoverageStream,
        cursor: Option<&str>,
        page_size: u16,
        total_entries: u64,
    ) -> Result<Stage1ReadCoverageAdvance, Self::Error>;

    fn commit_tool_mutation(
        &self,
        mutation: Stage1PendingMutation,
    ) -> Result<Stage1PendingCommit, Self::Error>;
}

/// One protected call that has passed contract and persisted-session checks.
/// Tool implementations still validate their own stage-specific state before
/// using it to make a mutation.
#[derive(Clone)]
pub(crate) struct PreparedToolCall {
    pub tool: ResourceStage1ToolName,
    pub context: ResourceStage1ToolContext,
    pub snapshot: Stage1PendingToolSnapshot,
    pub request_sha256: String,
}

/// Main entry point for the fixed direct-write tool family.  It deliberately
/// accepts the host-only wrapper rather than a model request plus caller-owned
/// identifiers.
pub struct Stage1DirectToolService<'a, R> {
    repository: &'a R,
}

impl<'a, R> Stage1DirectToolService<'a, R>
where
    R: Stage1PendingRepository,
{
    #[must_use]
    pub const fn new(repository: &'a R) -> Self {
        Self { repository }
    }

    pub fn execute(
        &self,
        call: &ResourceStage1TrustedToolCall,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1ToolResult, R::Error> {
        match &call.request.action {
            yichen_contracts::ResourceStage1ToolAction::BoundaryRead(_)
            | yichen_contracts::ResourceStage1ToolAction::BoundaryWrite(_) => {
                super::boundary_tools::execute(self.repository, call, now_unix_ms)
            }
            yichen_contracts::ResourceStage1ToolAction::FactRead(_)
            | yichen_contracts::ResourceStage1ToolAction::FactWrite(_) => {
                super::fact_tools::execute(self.repository, call, now_unix_ms)
            }
            yichen_contracts::ResourceStage1ToolAction::VerificationRead(_)
            | yichen_contracts::ResourceStage1ToolAction::VerificationWrite(_) => {
                super::verification_tools::execute(self.repository, call, now_unix_ms)
            }
        }
    }
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum PrepareToolCallOutcome {
    Ready(PreparedToolCall),
    Result(ResourceStage1ToolResult),
}

pub(crate) fn prepare_tool_call<R>(
    repository: &R,
    call: &ResourceStage1TrustedToolCall,
    now_unix_ms: u64,
) -> Result<PrepareToolCallOutcome, R::Error>
where
    R: Stage1PendingRepository,
{
    let tool = call.request.tool_name();
    if call.request.validate().is_err() {
        return Ok(PrepareToolCallOutcome::Result(validation_failure(
            tool,
            0,
            "invalid_request",
            "工具参数不符合固定数据结构。",
        )));
    }
    if call.context.validate().is_err() || call.context.stage != call.request.action.binding_stage()
    {
        return Ok(PrepareToolCallOutcome::Result(forbidden(
            tool,
            0,
            Stage1DirectErrorKind::UnauthorizedToolContext,
        )));
    }
    let Some(snapshot) = repository.load_tool_snapshot(&call.context)? else {
        return Ok(PrepareToolCallOutcome::Result(not_found(tool, 0)));
    };
    if let Err(rejection) =
        authorize_trusted_tool_call(call, &snapshot.session, &snapshot.binding, now_unix_ms)
    {
        return Ok(PrepareToolCallOutcome::Result(rejection_result(
            tool,
            snapshot.current_revision,
            rejection,
        )));
    }
    let request_sha256 = hash_value(&call.request);
    if let Some(stored) = repository.load_tool_receipt(&call.context)? {
        if stored.request_sha256 == request_sha256 {
            return Ok(PrepareToolCallOutcome::Result(ResourceStage1ToolResult {
                tool,
                disposition: ResourceStage1ToolResultDisposition::Replayed,
                current_revision: stored.receipt.current_revision,
                receipt: Some(stored.receipt),
                issues: Vec::new(),
                read_page: None,
            }));
        }
        return Ok(PrepareToolCallOutcome::Result(revision_conflict(
            tool,
            snapshot.current_revision,
            "idempotency_key_reused",
        )));
    }
    Ok(PrepareToolCallOutcome::Ready(PreparedToolCall {
        tool,
        context: call.context.clone(),
        snapshot,
        request_sha256,
    }))
}

#[allow(clippy::result_large_err)]
pub(crate) fn next_revision(
    tool: ResourceStage1ToolName,
    current_revision: u64,
) -> Result<u64, ResourceStage1ToolResult> {
    current_revision.checked_add(1).ok_or_else(|| {
        validation_failure(
            tool,
            current_revision,
            "revision_overflow",
            "当前版本号无法继续递增。",
        )
    })
}

pub(crate) fn receipt(
    request_sha256: &str,
    current_revision: u64,
    written_row_count: u64,
    agent_finalized: bool,
) -> ResourceStage1ToolReceipt {
    let receipt_sha256 = hash_value(&(
        "resource_stage1_tool_receipt",
        request_sha256,
        current_revision,
        written_row_count,
        agent_finalized,
    ));
    ResourceStage1ToolReceipt {
        receipt_sha256,
        current_revision,
        written_row_count,
        agent_finalized,
    }
}

/// Uses the durable receipt carried by the mutation, not a recomputed version.
/// Keeping this separate prevents adapters from silently changing a row count
/// or finalization marker after the service has signed the receipt.
pub(crate) fn commit_with_receipt<R>(
    repository: &R,
    prepared: &PreparedToolCall,
    mutation: Stage1PendingMutation,
) -> Result<ResourceStage1ToolResult, R::Error>
where
    R: Stage1PendingRepository,
{
    let expected_receipt = mutation.receipt.clone();
    match repository.commit_tool_mutation(mutation)? {
        Stage1PendingCommit::Applied => Ok(ResourceStage1ToolResult {
            tool: prepared.tool,
            disposition: ResourceStage1ToolResultDisposition::Applied,
            current_revision: expected_receipt.current_revision,
            receipt: Some(expected_receipt),
            issues: Vec::new(),
            read_page: None,
        }),
        Stage1PendingCommit::Replayed(receipt) => Ok(ResourceStage1ToolResult {
            tool: prepared.tool,
            disposition: ResourceStage1ToolResultDisposition::Replayed,
            current_revision: receipt.current_revision,
            receipt: Some(receipt),
            issues: Vec::new(),
            read_page: None,
        }),
        Stage1PendingCommit::RevisionConflict { current_revision } => Ok(revision_conflict(
            prepared.tool,
            current_revision,
            "stale_revision",
        )),
    }
}

pub(crate) fn read_result(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    read_page: ResourceStage1ToolReadPage,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::Applied,
        current_revision,
        receipt: None,
        issues: Vec::new(),
        read_page: Some(read_page),
    }
}

pub(crate) fn validation_failure(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    code: &str,
    message: &str,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
        current_revision,
        receipt: None,
        issues: vec![issue(code, message)],
        read_page: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn validation_failure_with_repair(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    code: &str,
    message: &str,
    path: &str,
    blocking_component: &str,
    expected_value: Value,
    repair_hint_code: &str,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
        current_revision,
        receipt: None,
        issues: vec![ResourceStage1ToolValidationIssue {
            code: code.to_owned(),
            message: message.to_owned(),
            path: Some(path.to_owned()),
            blocking_component: Some(blocking_component.to_owned()),
            expected_value: Some(expected_value),
            repair_hint_code: Some(repair_hint_code.to_owned()),
        }],
        read_page: None,
    }
}

pub(crate) fn validation_failure_with_field_value_paths(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    message: &str,
    value_member: &str,
    field_id: &str,
    paths: Vec<String>,
    repair_hint_code: &str,
) -> ResourceStage1ToolResult {
    let issues = paths
        .into_iter()
        .map(|path| {
            let path = path.strip_prefix("value").map_or_else(
                || format!("{value_member}.{path}"),
                |suffix| format!("{value_member}{suffix}"),
            );
            ResourceStage1ToolValidationIssue {
                code: "invalid_field_value".to_owned(),
                message: message.to_owned(),
                path: Some(path),
                blocking_component: Some(field_id.to_owned()),
                // A shape contract cannot supply the missing business value.
                expected_value: None,
                repair_hint_code: Some(repair_hint_code.to_owned()),
            }
        })
        .collect();
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
        current_revision,
        receipt: None,
        issues,
        read_page: None,
    }
}

pub(crate) fn revision_conflict(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    code: &str,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::RevisionConflict,
        current_revision,
        receipt: None,
        issues: vec![issue(code, "数据已更新，请先读取最新状态。")],
        read_page: None,
    }
}

pub(crate) fn not_found(
    tool: ResourceStage1ToolName,
    current_revision: u64,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::NotFound,
        current_revision,
        receipt: None,
        issues: vec![issue("target_not_found", "当前任务目标不存在或已被替换。")],
        read_page: None,
    }
}

pub(crate) fn rejection_result(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    rejection: Stage1DirectError,
) -> ResourceStage1ToolResult {
    match rejection.kind() {
        Stage1DirectErrorKind::RevisionConflict => {
            revision_conflict(tool, current_revision, "stale_revision")
        }
        Stage1DirectErrorKind::TargetNotReady | Stage1DirectErrorKind::TargetMismatch => {
            not_found(tool, current_revision)
        }
        Stage1DirectErrorKind::OwnerMismatch
        | Stage1DirectErrorKind::SessionMismatch
        | Stage1DirectErrorKind::GenerationMismatch
        | Stage1DirectErrorKind::SourceFenceMismatch
        | Stage1DirectErrorKind::StageMismatch
        | Stage1DirectErrorKind::Terminal
        | Stage1DirectErrorKind::Cancelled
        | Stage1DirectErrorKind::UnauthorizedToolContext => {
            forbidden(tool, current_revision, rejection.kind())
        }
        _ => validation_failure(
            tool,
            current_revision,
            error_code(rejection.kind()),
            "当前阶段不接受该写入。",
        ),
    }
}

pub(crate) fn forbidden(
    tool: ResourceStage1ToolName,
    current_revision: u64,
    kind: Stage1DirectErrorKind,
) -> ResourceStage1ToolResult {
    ResourceStage1ToolResult {
        tool,
        disposition: ResourceStage1ToolResultDisposition::Forbidden,
        current_revision,
        receipt: None,
        issues: vec![issue(
            error_code(kind),
            "当前任务上下文已失效或无权执行该操作。",
        )],
        read_page: None,
    }
}

pub(crate) fn hash_value<T>(value: &T) -> String
where
    T: Serialize,
{
    let encoded = serde_json::to_vec(value).expect("Stage 1 typed value serializes");
    format!("{:x}", Sha256::digest(encoded))
}

fn issue(code: &str, message: &str) -> ResourceStage1ToolValidationIssue {
    ResourceStage1ToolValidationIssue {
        code: code.to_owned(),
        message: message.to_owned(),
        path: None,
        blocking_component: None,
        expected_value: None,
        repair_hint_code: None,
    }
}

fn error_code(kind: Stage1DirectErrorKind) -> &'static str {
    match kind {
        Stage1DirectErrorKind::InvalidSession => "invalid_session",
        Stage1DirectErrorKind::InvalidBinding => "invalid_binding",
        Stage1DirectErrorKind::InvalidPolicy => "invalid_policy",
        Stage1DirectErrorKind::InvalidWorkflow => "invalid_workflow",
        Stage1DirectErrorKind::InvalidTransition => "invalid_transition",
        Stage1DirectErrorKind::MissingAgentFinalize => "missing_agent_finalize",
        Stage1DirectErrorKind::MissingWorkbenchSuccess => "missing_workbench_success",
        Stage1DirectErrorKind::TargetNotReady => "target_not_ready",
        Stage1DirectErrorKind::TargetMismatch => "target_mismatch",
        Stage1DirectErrorKind::StageMismatch => "stage_mismatch",
        Stage1DirectErrorKind::SessionMismatch => "session_mismatch",
        Stage1DirectErrorKind::OwnerMismatch => "owner_mismatch",
        Stage1DirectErrorKind::GenerationMismatch => "generation_mismatch",
        Stage1DirectErrorKind::SourceFenceMismatch => "source_fence_mismatch",
        Stage1DirectErrorKind::RevisionConflict => "revision_conflict",
        Stage1DirectErrorKind::Paused => "paused",
        Stage1DirectErrorKind::Cancelled => "cancelled",
        Stage1DirectErrorKind::Terminal => "terminal",
        Stage1DirectErrorKind::UnauthorizedToolContext => "unauthorized_tool_context",
        Stage1DirectErrorKind::DuplicateActiveBinding => "duplicate_active_binding",
    }
}

#[cfg(test)]
mod read_coverage_tests {
    use super::*;

    #[test]
    fn coverage_advances_in_order_replays_old_pages_and_rejects_skips() {
        let mut coverage = Stage1ReadCoverage::default();

        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Classification,
                None,
                2,
                3,
            ),
            Stage1ReadCoverageAdvance::Advanced(_),
        ));
        assert_eq!(coverage.classification_next_offset, 2);
        assert!(!coverage.classification_complete);

        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Classification,
                Some("0"),
                2,
                3,
            ),
            Stage1ReadCoverageAdvance::Replayed(replayed)
                if replayed.classification_next_offset == 2
        ));
        assert_eq!(
            coverage.classification_next_offset, 2,
            "replay cannot backtrack"
        );

        assert_eq!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Classification,
                Some("3"),
                1,
                3,
            ),
            Stage1ReadCoverageAdvance::OutOfOrder { expected_offset: 2 },
        );

        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Classification,
                Some("2"),
                2,
                3,
            ),
            Stage1ReadCoverageAdvance::Advanced(done) if done.classification_complete
        ));
        assert_eq!(coverage.classification_next_offset, 3);
        assert!(coverage.classification_complete);
    }

    #[test]
    fn coverage_streams_are_independent_and_empty_page_becomes_complete() {
        let mut coverage = Stage1ReadCoverage::default();
        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Classification,
                None,
                8,
                1,
            ),
            Stage1ReadCoverageAdvance::Advanced(done) if done.classification_complete
        ));
        assert_eq!(coverage.field_next_offset, 0);
        assert!(!coverage.field_complete);

        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Fields,
                None,
                8,
                0,
            ),
            Stage1ReadCoverageAdvance::Advanced(done) if done.field_complete
        ));
        assert_eq!(coverage.field_next_offset, 0);
        assert!(coverage.field_complete);

        assert!(matches!(
            advance_stage1_read_coverage(
                &mut coverage,
                Stage1ReadCoverageStream::Fields,
                None,
                8,
                0,
            ),
            Stage1ReadCoverageAdvance::Replayed(_)
        ));
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::convert::Infallible;

    use yichen_contracts::{
        ResourceStage1BoundaryReadAction, ResourceStage1RunBindingStage, ResourceStage1ToolContext,
    };

    use super::super::finalize_binding_from_tool_receipt;
    use super::*;

    #[derive(Clone, Debug)]
    struct State {
        session: ResourceStage1Session,
        bindings: BTreeMap<String, ResourceStage1RunBinding>,
        boundary_context: Value,
        candidates: BTreeMap<String, ResourceStage1PendingResource>,
        targets: BTreeMap<String, ResourceStage1PendingFactTarget>,
        fields: BTreeMap<(String, String), ResourceStage1PendingFactField>,
        read_coverage: BTreeMap<String, Stage1ReadCoverage>,
        receipts: BTreeMap<String, Stage1StoredToolReceipt>,
    }

    /// Test-only in-memory adapter.  It applies the same stale revision and
    /// idempotency rules the PostgreSQL adapter is required to enforce.
    #[derive(Debug)]
    pub(crate) struct InMemoryStage1PendingRepository {
        state: RefCell<State>,
    }

    impl InMemoryStage1PendingRepository {
        pub(crate) fn new(
            session: ResourceStage1Session,
            bindings: Vec<ResourceStage1RunBinding>,
            target: Option<ResourceStage1PendingFactTarget>,
            fields: Vec<ResourceStage1PendingFactField>,
        ) -> Self {
            let bindings = bindings
                .into_iter()
                .map(|binding| (binding.binding_id.clone(), binding))
                .collect::<BTreeMap<_, _>>();
            let read_coverage = bindings
                .keys()
                .map(|binding_id| (binding_id.clone(), Stage1ReadCoverage::default()))
                .collect();
            Self {
                state: RefCell::new(State {
                    session,
                    bindings,
                    boundary_context: serde_json::json!({"snapshot": "safe"}),
                    candidates: BTreeMap::new(),
                    targets: target
                        .into_iter()
                        .map(|target| (target.target_id.clone(), target))
                        .collect(),
                    fields: fields
                        .into_iter()
                        .map(|field| ((field.target_id.clone(), field.field_id.clone()), field))
                        .collect(),
                    read_coverage,
                    receipts: BTreeMap::new(),
                }),
            }
        }

        pub(crate) fn candidates(&self) -> Vec<ResourceStage1PendingResource> {
            self.state.borrow().candidates.values().cloned().collect()
        }

        pub(crate) fn target(&self, target_id: &str) -> Option<ResourceStage1PendingFactTarget> {
            self.state.borrow().targets.get(target_id).cloned()
        }

        pub(crate) fn binding(&self, binding_id: &str) -> Option<ResourceStage1RunBinding> {
            self.state.borrow().bindings.get(binding_id).cloned()
        }

        pub(crate) fn replace_target(&self, target: ResourceStage1PendingFactTarget) {
            self.state
                .borrow_mut()
                .targets
                .insert(target.target_id.clone(), target);
        }

        pub(crate) fn field(
            &self,
            target_id: &str,
            field_id: &str,
        ) -> Option<ResourceStage1PendingFactField> {
            self.state
                .borrow()
                .fields
                .get(&(target_id.to_owned(), field_id.to_owned()))
                .cloned()
        }
    }

    impl Stage1PendingRepository for InMemoryStage1PendingRepository {
        type Error = Infallible;

        fn load_tool_snapshot(
            &self,
            context: &ResourceStage1ToolContext,
        ) -> Result<Option<Stage1PendingToolSnapshot>, Self::Error> {
            let state = self.state.borrow();
            let Some(binding) = state.bindings.get(&context.binding_id) else {
                return Ok(None);
            };
            let target = state.targets.get(&context.target_id).cloned();
            let current_revision = match binding.stage {
                ResourceStage1RunBindingStage::Boundary => state.session.state_revision,
                ResourceStage1RunBindingStage::Research
                | ResourceStage1RunBindingStage::Verification => {
                    target.as_ref().map_or(0, |target| target.row_revision)
                }
            };
            Ok(Some(Stage1PendingToolSnapshot {
                session: state.session.clone(),
                binding: binding.clone(),
                current_revision,
                boundary_context: state.boundary_context.clone(),
                candidates: state.candidates.values().cloned().collect(),
                target,
                fields: state
                    .fields
                    .values()
                    .filter(|field| field.target_id == context.target_id)
                    .cloned()
                    .collect(),
                read_coverage: state
                    .read_coverage
                    .get(&context.binding_id)
                    .copied()
                    .unwrap_or_default(),
            }))
        }

        fn load_tool_receipt(
            &self,
            context: &ResourceStage1ToolContext,
        ) -> Result<Option<Stage1StoredToolReceipt>, Self::Error> {
            Ok(self
                .state
                .borrow()
                .receipts
                .get(&receipt_key(context))
                .cloned())
        }

        fn read_boundary(
            &self,
            snapshot: &Stage1PendingToolSnapshot,
            action: &ResourceStage1BoundaryReadAction,
        ) -> Result<ResourceStage1ToolReadPage, Self::Error> {
            let entries = match action {
                ResourceStage1BoundaryReadAction::Context => {
                    vec![snapshot.boundary_context.clone()]
                }
                ResourceStage1BoundaryReadAction::InspectDirectory { node_ref, .. } => {
                    vec![serde_json::json!({"node_ref": node_ref, "entries": []})]
                }
                ResourceStage1BoundaryReadAction::InspectGroupPage { group_id, .. } => {
                    vec![serde_json::json!({"group_id": group_id, "members": []})]
                }
            };
            Ok(ResourceStage1ToolReadPage {
                entries,
                next_cursor: None,
                complete: true,
            })
        }

        fn advance_read_coverage(
            &self,
            context: &ResourceStage1ToolContext,
            expected_revision: u64,
            stream: Stage1ReadCoverageStream,
            cursor: Option<&str>,
            page_size: u16,
            total_entries: u64,
        ) -> Result<Stage1ReadCoverageAdvance, Self::Error> {
            let mut state = self.state.borrow_mut();
            let Some(binding) = state.bindings.get(&context.binding_id) else {
                return Ok(Stage1ReadCoverageAdvance::RevisionConflict {
                    current_revision: 0,
                });
            };
            let current_revision = match binding.stage {
                ResourceStage1RunBindingStage::Boundary => state.session.state_revision,
                ResourceStage1RunBindingStage::Research
                | ResourceStage1RunBindingStage::Verification => state
                    .targets
                    .get(&context.target_id)
                    .map_or(0, |target| target.row_revision),
            };
            if current_revision != expected_revision {
                return Ok(Stage1ReadCoverageAdvance::RevisionConflict { current_revision });
            }
            let coverage = state
                .read_coverage
                .entry(context.binding_id.clone())
                .or_default();
            Ok(advance_stage1_read_coverage(
                coverage,
                stream,
                cursor,
                page_size,
                total_entries,
            ))
        }

        fn commit_tool_mutation(
            &self,
            mutation: Stage1PendingMutation,
        ) -> Result<Stage1PendingCommit, Self::Error> {
            let mut state = self.state.borrow_mut();
            let receipt_key = receipt_key(&mutation.context);
            if let Some(stored) = state.receipts.get(&receipt_key) {
                return Ok(if stored.request_sha256 == mutation.request_sha256 {
                    Stage1PendingCommit::Replayed(stored.receipt.clone())
                } else {
                    Stage1PendingCommit::RevisionConflict {
                        current_revision: stored.receipt.current_revision,
                    }
                });
            }
            let Some(binding) = state.bindings.get(&mutation.context.binding_id).cloned() else {
                return Ok(Stage1PendingCommit::RevisionConflict {
                    current_revision: 0,
                });
            };
            let current_revision = match binding.stage {
                ResourceStage1RunBindingStage::Boundary => state.session.state_revision,
                ResourceStage1RunBindingStage::Research
                | ResourceStage1RunBindingStage::Verification => state
                    .targets
                    .get(&mutation.context.target_id)
                    .map_or(0, |target| target.row_revision),
            };
            if current_revision != mutation.expected_revision {
                return Ok(Stage1PendingCommit::RevisionConflict { current_revision });
            }
            match mutation.body {
                Stage1PendingMutationBody::Boundary {
                    session,
                    candidates,
                } => {
                    state.session = session;
                    for candidate in candidates {
                        state
                            .candidates
                            .insert(candidate.candidate_id.clone(), candidate);
                    }
                }
                Stage1PendingMutationBody::Fact { target, fields } => {
                    state.targets.insert(target.target_id.clone(), target);
                    for field in fields {
                        state
                            .fields
                            .insert((field.target_id.clone(), field.field_id.clone()), field);
                    }
                }
                Stage1PendingMutationBody::Verification { target, fields } => {
                    state.targets.insert(target.target_id.clone(), target);
                    for field in fields {
                        state
                            .fields
                            .insert((field.target_id.clone(), field.field_id.clone()), field);
                    }
                }
            }
            if let Some(finalized_binding) = finalize_binding_from_tool_receipt(
                &binding,
                &mutation.receipt,
                binding.updated_at_unix_ms.saturating_add(1),
            )
            .expect("valid final tool receipt")
            {
                state
                    .bindings
                    .insert(finalized_binding.binding_id.clone(), finalized_binding);
            }
            state.receipts.insert(
                receipt_key,
                Stage1StoredToolReceipt {
                    request_sha256: mutation.request_sha256,
                    receipt: mutation.receipt,
                },
            );
            Ok(Stage1PendingCommit::Applied)
        }
    }

    fn receipt_key(context: &ResourceStage1ToolContext) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            context.session_id,
            context.generation,
            context.binding_id,
            context.target_id,
            context.idempotency_key
        )
    }
}

#[cfg(test)]
pub(crate) mod test_fixtures {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use yichen_contracts::{
        ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
        ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldProducer,
        ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
        ResourceIndexPipelineUnknownPolicy, ResourceStage1ClassificationState,
        ResourceStage1FactCompleteness, ResourceStage1FactState, ResourceStage1PendingFactField,
        ResourceStage1PendingFactTarget, ResourceStage1PendingResourceTargetKind,
        ResourceStage1ResearchStatus, ResourceStage1ReviewAtomicity, ResourceStage1ReviewKind,
        ResourceStage1ReviewState, ResourceStage1RunBinding, ResourceStage1RunBindingStage,
        ResourceStage1RunBindingState, ResourceStage1Session, ResourceStage1SessionStage,
        ResourceStage1SessionStatus, ResourceStage1ToolAction, ResourceStage1ToolContext,
        ResourceStage1ToolRequest, ResourceStage1TrustedToolCall, ResourceStage1VerificationState,
        ResourceStage1VerificationStatus, default_resource_index_classification_definitions,
        default_resource_stage1_direct_prompt_catalog,
        resource_stage1_direct_prompt_catalog_sha256,
    };

    pub(crate) fn digest(letter: char) -> String {
        std::iter::repeat_n(letter, 64).collect()
    }

    pub(crate) fn session(stage: ResourceStage1SessionStage) -> ResourceStage1Session {
        let direct_prompt_catalog = default_resource_stage1_direct_prompt_catalog();
        let prompt_catalog_sha256 =
            resource_stage1_direct_prompt_catalog_sha256(&direct_prompt_catalog)
                .expect("default direct prompt catalog hashes");
        let field_catalog = vec![field_contract()];
        let field_catalog_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&field_catalog).expect("field catalog serializes"))
        );
        let itemization_policy = json!({
            "schema_id": "resource.stage1_direct.itemization_policy.v2",
            "strategy": "boundary_agent_owned",
            "boundary_relative_path": ".",
            "field_applicability": {
                "schema_id": "resource.stage1_direct.field_applicability.v1",
                "root_plan": {
                    "pipeline_id": "resource.index_pipeline.root",
                    "pipeline_version": 1,
                    "plan_hash": digest('9'),
                    "classification_id": "resource.package",
                    "classification_display_name": "资源包",
                    "classification_description": "当前资源包的根级事实合同。",
                    "field_ids": ["title"]
                },
                "item_plans": [],
                "legacy_unscoped": {
                    "provenance": "scheme.custom_fields",
                    "field_ids": ["title"]
                }
            }
        });
        let itemization_policy_sha256 = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&itemization_policy).expect("itemization policy serializes")
            )
        );
        ResourceStage1Session {
            session_id: "session_1".to_owned(),
            owner_id: "owner_1".to_owned(),
            batch_id: "batch_1".to_owned(),
            resource_id: 1,
            generation: 1,
            engine_id: "resource.stage1_direct.v1".to_owned(),
            stage,
            status: ResourceStage1SessionStatus::Running,
            paused_from_status: None,
            state_revision: 1,
            root_binding_sha256: digest('a'),
            source_fence_sha256: digest('b'),
            itemization_policy,
            itemization_policy_sha256,
            field_catalog,
            field_catalog_sha256,
            classification_catalog_generation: 1,
            scheme_revision: 1,
            classification_definitions: default_resource_index_classification_definitions(),
            classification_catalog_sha256: digest('e'),
            direct_prompt_catalog,
            prompt_catalog_sha256,
            review_atomicity:
                ResourceStage1ReviewAtomicity::PerItemWithGroupSummaryAfterAllComplete,
            confirmed_draft_revision: Some(1),
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    pub(crate) fn binding(
        stage: ResourceStage1RunBindingStage,
        target_id: &str,
    ) -> ResourceStage1RunBinding {
        ResourceStage1RunBinding {
            binding_id: match stage {
                ResourceStage1RunBindingStage::Boundary => "binding_boundary".to_owned(),
                ResourceStage1RunBindingStage::Research => "binding_research".to_owned(),
                ResourceStage1RunBindingStage::Verification => "binding_verification".to_owned(),
            },
            session_id: "session_1".to_owned(),
            target_id: target_id.to_owned(),
            stage,
            semantic_revision: 1,
            public_run_id: match stage {
                ResourceStage1RunBindingStage::Boundary => "run_boundary".to_owned(),
                ResourceStage1RunBindingStage::Research => "run_research".to_owned(),
                ResourceStage1RunBindingStage::Verification => "run_verification".to_owned(),
            },
            internal_job_id: "job_1".to_owned(),
            input_sha256: digest('1'),
            prompt_sha256: digest('2'),
            private_token_sha256: format!("{:x}", Sha256::digest(b"opaque_token")),
            expires_at_unix_ms: 1_000,
            state: ResourceStage1RunBindingState::Running,
            agent_finalize_sha256: None,
            workbench_terminal_state: None,
            workbench_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    pub(crate) fn target(
        research_status: ResourceStage1ResearchStatus,
        verification_status: ResourceStage1VerificationStatus,
    ) -> ResourceStage1PendingFactTarget {
        ResourceStage1PendingFactTarget {
            session_id: "session_1".to_owned(),
            generation: 1,
            target_id: "target_1".to_owned(),
            source_draft_revision: 1,
            target_kind: ResourceStage1PendingResourceTargetKind::Package,
            identity_state: yichen_contracts::ResourceStage1IdentityState::Confirmed,
            identity_candidate: Some(json!({"canonical_name": "Example"})),
            identity_research_revision_sha256: None,
            classification_state: ResourceStage1ClassificationState::Known,
            classification_id: Some("resource.package".to_owned()),
            classification_research_revision_sha256: None,
            research_revision_sha256: matches!(
                research_status,
                ResourceStage1ResearchStatus::AgentFinalized
                    | ResourceStage1ResearchStatus::Confirmed
            )
            .then(|| digest('3')),
            research_status,
            identity_verification: None,
            identity_verification_candidate: None,
            identity_verification_sources: Vec::new(),
            identity_verification_note: None,
            classification_verification: None,
            classification_verification_id: None,
            classification_verification_sources: Vec::new(),
            classification_verification_note: None,
            verification_verdict: None,
            verification_revision_sha256: None,
            verification_status,
            review_kind: ResourceStage1ReviewKind::Normal,
            review_state: ResourceStage1ReviewState::NotReady,
            operator_decision_ref: None,
            reviewed_record_sha256: None,
            writer_research_run_id: None,
            writer_verification_run_id: None,
            row_revision: 1,
        }
    }

    pub(crate) fn field() -> ResourceStage1PendingFactField {
        ResourceStage1PendingFactField {
            session_id: "session_1".to_owned(),
            generation: 1,
            target_id: "target_1".to_owned(),
            field_id: "title".to_owned(),
            field_contract_sha256: format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&field_contract()).expect("field contract serializes")
                )
            ),
            research_state: ResourceStage1FactState::Unresolved,
            candidate_value: None,
            candidate_sources: Vec::new(),
            completeness: ResourceStage1FactCompleteness::Unknown,
            research_note: None,
            research_revision_sha256: None,
            verification_state: ResourceStage1VerificationState::Pending,
            verified_value: None,
            verification_sources: Vec::new(),
            verification_issues: Vec::new(),
            verification_note: None,
            verification_revision_sha256: None,
            row_revision: 1,
        }
    }

    pub(crate) fn trusted_call(
        binding: &ResourceStage1RunBinding,
        action: ResourceStage1ToolAction,
        base_revision: u64,
        idempotency_key: &str,
    ) -> ResourceStage1TrustedToolCall {
        ResourceStage1TrustedToolCall {
            context: ResourceStage1ToolContext {
                owner_id: "owner_1".to_owned(),
                session_id: "session_1".to_owned(),
                generation: 1,
                binding_id: binding.binding_id.clone(),
                public_run_id: binding.public_run_id.clone(),
                target_id: binding.target_id.clone(),
                stage: binding.stage,
                private_token: "opaque_token".to_owned(),
                source_fence_sha256: digest('b'),
                idempotency_key: idempotency_key.to_owned(),
                expires_at_unix_ms: 1_000,
            },
            request: ResourceStage1ToolRequest {
                base_revision,
                action,
            },
        }
    }

    fn field_contract() -> ResourceIndexPipelineFieldContract {
        ResourceIndexPipelineFieldContract {
            field_id: "title".to_owned(),
            display_name: "Title".to_owned(),
            explanation: "Official title".to_owned(),
            filling_requirement: "Use a verified name".to_owned(),
            value_type: ResourceIndexPipelineFieldValueType::Text,
            cardinality: ResourceIndexPipelineFieldCardinality::Single,
            minimum_values: 0,
            maximum_values: 1,
            json_object_contract: None,
            scope: ResourceIndexPipelineFieldScope::ResourcePackage,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Required,
            index_projection: Default::default(),
            quality_rules: Vec::new(),
            activation_profiles: Vec::new(),
        }
    }
}
