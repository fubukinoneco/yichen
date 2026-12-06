import sqlite3

from ..caller_access_schema import SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
from ..responsibility.schema import (
    RESPONSIBILITY_MIGRATION_FROM_V5,
    RESPONSIBILITY_MIGRATION_FROM_V6,
    RESPONSIBILITY_MIGRATION_FROM_V7,
    RESPONSIBILITY_SCHEMA_SQL,
)


RUNTIME_STATE_SCHEMA_VERSION = 31


ONEBOT_PRIVATE_REPLY_RECEIPT_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS onebot_private_reply_receipts (
    connector_instance_id TEXT NOT NULL,
    self_id TEXT NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id BETWEEN -2147483648 AND 2147483647 AND message_id != 0),
    peer_id TEXT NOT NULL,
    body_sha256 TEXT CHECK(body_sha256 IS NULL OR length(body_sha256) = 64),
    observed_at_unix REAL NOT NULL,
    PRIMARY KEY(connector_instance_id, self_id, message_id)
);
CREATE INDEX IF NOT EXISTS idx_onebot_private_reply_receipts_age
ON onebot_private_reply_receipts(connector_instance_id, observed_at_unix DESC);
"""


FORMAL_TASK_SCHEDULING_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS formal_task_scheduling_requests (
    parent_run_id TEXT NOT NULL,
    formal_run_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    PRIMARY KEY(parent_run_id, formal_run_id, job_id),
    FOREIGN KEY(parent_run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS formal_task_scheduling_admissions (
    run_id TEXT PRIMARY KEY,
    formal_run_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id) ON DELETE CASCADE
);
"""


AGENT_TASK_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS agent_tasks (
    task_id TEXT PRIMARY KEY,
    task_name TEXT NOT NULL,
    task_summary TEXT NOT NULL,
    owner_run_id TEXT NOT NULL,
    logical_work_thread_id TEXT,
    logical_work_thread_generation INTEGER,
    feedback_correlation TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK(
        status IN ('waiting', 'succeeded', 'failed', 'timed_out', 'cancelled')
    ),
    created_at TEXT NOT NULL,
    deadline_at TEXT NOT NULL,
    deadline_updated_at TEXT NOT NULL,
    finished_at TEXT,
    result_summary TEXT,
    failure_summary TEXT,
    feedback_event_id TEXT UNIQUE,
    feedback_accepted_at TEXT,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    business_target_ref TEXT,
    terminal_disposition TEXT CHECK(
        terminal_disposition IS NULL
        OR terminal_disposition IN ('completed', 'failed', 'blocked', 'cancelled')
    ),
    task_kind TEXT NOT NULL DEFAULT 'local_wait' CHECK(
        task_kind IN ('local_wait', 'workbench_task')
    ),
    related_to_hint TEXT NOT NULL DEFAULT '',
    feedback_prompt TEXT NOT NULL DEFAULT '',
    FOREIGN KEY(owner_run_id) REFERENCES runs(run_id),
    FOREIGN KEY(logical_work_thread_id, logical_work_thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    CHECK(
        (logical_work_thread_id IS NULL AND logical_work_thread_generation IS NULL)
        OR
        (logical_work_thread_id IS NOT NULL AND logical_work_thread_generation IS NOT NULL)
    ),
    CHECK(
        (feedback_event_id IS NULL AND feedback_accepted_at IS NULL)
        OR feedback_event_id IS NOT NULL
    ),
    CHECK(
        (
            status = 'waiting'
            AND finished_at IS NULL
            AND result_summary IS NULL
            AND failure_summary IS NULL
            AND feedback_event_id IS NULL
            AND feedback_accepted_at IS NULL
        )
        OR
        (
            status != 'waiting'
            AND finished_at IS NOT NULL
        )
    ),
    CHECK(
        (
            status IN ('waiting', 'cancelled')
            AND result_summary IS NULL
        )
        OR
        (
            status = 'succeeded'
            AND result_summary IS NOT NULL
            AND failure_summary IS NULL
        )
        OR
        (
            status IN ('failed', 'timed_out')
            AND result_summary IS NULL
            AND failure_summary IS NOT NULL
        )
    )
);
CREATE INDEX IF NOT EXISTS idx_agent_tasks_waiting
ON agent_tasks(status, deadline_at, created_at, task_id);
CREATE INDEX IF NOT EXISTS idx_agent_tasks_pending_feedback
ON agent_tasks(feedback_event_id, feedback_accepted_at, finished_at, task_id);
"""


AGENT_TASK_POST_ACK_RELEASE_INDEX_SQL = """
CREATE INDEX IF NOT EXISTS idx_agent_tasks_post_ack_release
ON agent_tasks(
    logical_work_thread_id, logical_work_thread_generation, task_id
)
WHERE task_kind = 'workbench_task'
  AND feedback_accepted_at IS NOT NULL
  AND logical_work_thread_id IS NOT NULL;
"""


INFORMATION_CONTROL_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS information_records (
    information_id TEXT PRIMARY KEY,
    direction TEXT NOT NULL CHECK(
        direction IN ('inbound', 'outbound', 'internal')
    ),
    event_id TEXT UNIQUE,
    response_id TEXT UNIQUE,
    run_id TEXT,
    path_key TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    status TEXT NOT NULL CHECK(
        status IN (
            'admitted', 'claimed', 'standardized', 'journal_pending',
            'journaled', 'conflict', 'failed'
        )
    ),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    channel_payload_codec TEXT NOT NULL,
    channel_payload BLOB NOT NULL,
    channel_payload_sha256 TEXT NOT NULL,
    channel_payload_bytes INTEGER NOT NULL CHECK(channel_payload_bytes >= 0),
    boundary_at TEXT,
    experience_order INTEGER UNIQUE,
    final_payload_codec TEXT,
    final_payload BLOB,
    final_payload_sha256 TEXT,
    final_payload_bytes INTEGER,
    final_hash TEXT,
    journal_receipt_codec TEXT,
    journal_receipt BLOB,
    journal_receipt_sha256 TEXT,
    journal_receipt_bytes INTEGER,
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(direction, idempotency_key),
    FOREIGN KEY(event_id) REFERENCES inbound_events(event_id),
    FOREIGN KEY(response_id) REFERENCES response_outbox(response_id),
    FOREIGN KEY(run_id) REFERENCES runs(run_id),
    FOREIGN KEY(experience_order)
        REFERENCES experience_boundaries(experience_order),
    CHECK(
        (direction = 'inbound' AND event_id IS NOT NULL AND response_id IS NULL)
        OR
        (direction = 'outbound' AND event_id IS NULL AND response_id IS NOT NULL)
        OR
        (direction = 'internal' AND event_id IS NULL AND response_id IS NULL)
    ),
    CHECK(
        (boundary_at IS NULL AND experience_order IS NULL)
        OR
        (boundary_at IS NOT NULL AND experience_order IS NOT NULL)
    ),
    CHECK(
        (
            final_payload_codec IS NULL AND final_payload IS NULL
            AND final_payload_sha256 IS NULL AND final_payload_bytes IS NULL
            AND final_hash IS NULL
        )
        OR
        (
            final_payload_codec IS NOT NULL AND final_payload IS NOT NULL
            AND final_payload_sha256 IS NOT NULL
            AND final_payload_bytes IS NOT NULL AND final_payload_bytes >= 0
            AND final_hash IS NOT NULL
        )
    ),
    CHECK(
        (
            journal_receipt_codec IS NULL AND journal_receipt IS NULL
            AND journal_receipt_sha256 IS NULL
            AND journal_receipt_bytes IS NULL
        )
        OR
        (
            journal_receipt_codec IS NOT NULL AND journal_receipt IS NOT NULL
            AND journal_receipt_sha256 IS NOT NULL
            AND journal_receipt_bytes IS NOT NULL
            AND journal_receipt_bytes >= 0
        )
    ),
    CHECK(
        status != 'admitted'
        OR (
            boundary_at IS NULL AND final_payload IS NULL
            AND journal_receipt IS NULL
        )
    ),
    CHECK(
        status != 'claimed'
        OR (
            boundary_at IS NOT NULL AND final_payload IS NULL
            AND journal_receipt IS NULL
        )
    ),
    CHECK(
        status NOT IN ('standardized', 'journal_pending')
        OR (final_payload IS NOT NULL AND journal_receipt IS NULL)
    ),
    CHECK(
        status != 'journaled'
        OR (final_payload IS NOT NULL AND journal_receipt IS NOT NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_information_records_run
ON information_records(run_id, created_at, information_id);
CREATE INDEX IF NOT EXISTS idx_information_records_path
ON information_records(path_key, created_at, information_id);
CREATE INDEX IF NOT EXISTS idx_information_records_pending_journal
ON information_records(status, experience_order, information_id);

CREATE TABLE IF NOT EXISTS experience_boundaries (
    experience_order INTEGER PRIMARY KEY AUTOINCREMENT,
    boundary_kind TEXT NOT NULL CHECK(
        boundary_kind IN ('received', 'sent', 'observed')
    ),
    boundary_at TEXT NOT NULL,
    information_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY(information_id)
        REFERENCES information_records(information_id)
);
CREATE INDEX IF NOT EXISTS idx_experience_boundaries_time
ON experience_boundaries(boundary_at, experience_order);
"""


# This is frozen at schema version 11 so migration 10 -> 11 -> 12 does not
# install the version-12 fields before the version-11 migration can add them.
WORK_THREAD_SCHEMA_V11_SQL = """
CREATE TABLE IF NOT EXISTS logical_work_threads (
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    state TEXT NOT NULL CHECK(
        state IN (
            'THREAD_CREATING', 'READY', 'ACTIVE', 'PARKED', 'CLOSING', 'RELEASED'
        )
    ),
    creation_pending INTEGER NOT NULL CHECK(creation_pending IN (0, 1)),
    release_requested INTEGER NOT NULL CHECK(release_requested IN (0, 1)),
    created_by_run_id TEXT NOT NULL,
    ledger_ready_receipt_id TEXT,
    ledger_ready_revision INTEGER,
    ledger_destroy_receipt_id TEXT,
    ledger_destroy_revision INTEGER,
    closing_fence TEXT,
    release_reason TEXT,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(thread_id, thread_generation),
    FOREIGN KEY(created_by_run_id) REFERENCES runs(run_id),
    CHECK(
        (ledger_ready_receipt_id IS NULL AND ledger_ready_revision IS NULL)
        OR (ledger_ready_receipt_id IS NOT NULL AND ledger_ready_revision IS NOT NULL)
    ),
    CHECK(
        (ledger_destroy_receipt_id IS NULL AND ledger_destroy_revision IS NULL)
        OR (ledger_destroy_receipt_id IS NOT NULL AND ledger_destroy_revision IS NOT NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_threads_state
ON logical_work_threads(state, updated_at, thread_id);

CREATE TABLE IF NOT EXISTS logical_work_thread_runs (
    run_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    binding_kind TEXT NOT NULL CHECK(
        binding_kind IN ('new_run', 'same_path_handoff')
    ),
    bound_at TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation)
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_runs_thread
ON logical_work_thread_runs(thread_id, thread_generation, bound_at, run_id);

CREATE TABLE IF NOT EXISTS logical_work_thread_outbox (
    outbox_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    operation TEXT NOT NULL CHECK(operation IN ('create', 'destroy')),
    source_run_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK(status IN ('pending', 'acknowledged')),
    delivery_attempt_count INTEGER NOT NULL CHECK(delivery_attempt_count >= 0),
    last_delivery_error TEXT,
    receipt_id TEXT,
    fencing_token TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(thread_id, thread_generation, operation),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
    CHECK(
        (status = 'pending' AND receipt_id IS NULL)
        OR (status = 'acknowledged' AND receipt_id IS NOT NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_outbox_pending
ON logical_work_thread_outbox(status, created_at, outbox_id);
"""


WORK_THREAD_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS logical_work_threads (
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    state TEXT NOT NULL CHECK(
        state IN (
            'THREAD_CREATING', 'READY', 'ACTIVE', 'PARKED', 'CLOSING', 'RELEASED'
        )
    ),
    creation_pending INTEGER NOT NULL CHECK(creation_pending IN (0, 1)),
    release_requested INTEGER NOT NULL CHECK(release_requested IN (0, 1)),
    created_by_run_id TEXT NOT NULL,
    ledger_ready_receipt_id TEXT,
    ledger_ready_revision INTEGER,
    ledger_destroy_receipt_id TEXT,
    ledger_destroy_revision INTEGER,
    closing_fence TEXT,
    release_reason TEXT,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(thread_id, thread_generation),
    FOREIGN KEY(created_by_run_id) REFERENCES runs(run_id),
    CHECK(
        (ledger_ready_receipt_id IS NULL AND ledger_ready_revision IS NULL)
        OR (ledger_ready_receipt_id IS NOT NULL AND ledger_ready_revision IS NOT NULL)
    ),
    CHECK(
        (ledger_destroy_receipt_id IS NULL AND ledger_destroy_revision IS NULL)
        OR (ledger_destroy_receipt_id IS NOT NULL AND ledger_destroy_revision IS NOT NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_threads_state
ON logical_work_threads(state, updated_at, thread_id);

CREATE TABLE IF NOT EXISTS logical_work_thread_runs (
    run_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    binding_kind TEXT NOT NULL CHECK(
        binding_kind IN ('new_run', 'same_path_handoff')
    ),
    bound_at TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation)
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_runs_thread
ON logical_work_thread_runs(thread_id, thread_generation, bound_at, run_id);

CREATE TABLE IF NOT EXISTS logical_work_thread_terminal_proofs (
    proof_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    source_run_id TEXT NOT NULL,
    terminal_kind TEXT NOT NULL CHECK(
        terminal_kind IN (
            'goal_completed', 'authorized_cancellation', 'handoff_completed'
        )
    ),
    host_receipt_id TEXT NOT NULL,
    handoff_target_thread_id TEXT,
    handoff_target_generation INTEGER,
    handoff_acceptance_receipt_id TEXT,
    release_requested_at TEXT,
    issued_at TEXT NOT NULL,
    UNIQUE(thread_id, thread_generation, host_receipt_id),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
    FOREIGN KEY(handoff_target_thread_id, handoff_target_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    CHECK(
        (
            terminal_kind = 'handoff_completed'
            AND handoff_target_thread_id IS NOT NULL
            AND handoff_target_generation IS NOT NULL
            AND handoff_acceptance_receipt_id IS NOT NULL
        )
        OR
        (
            terminal_kind IN ('goal_completed', 'authorized_cancellation')
            AND handoff_target_thread_id IS NULL
            AND handoff_target_generation IS NULL
            AND handoff_acceptance_receipt_id IS NULL
        )
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_proofs_thread
ON logical_work_thread_terminal_proofs(
    thread_id, thread_generation, issued_at, proof_id
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_proofs_release
ON logical_work_thread_terminal_proofs(thread_id, thread_generation)
WHERE release_requested_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS logical_work_thread_terminal_authorizations (
    authorization_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    source_run_id TEXT NOT NULL,
    source_run_status TEXT NOT NULL,
    source_run_revision INTEGER NOT NULL CHECK(source_run_revision >= 0),
    terminal_kind TEXT NOT NULL CHECK(
        terminal_kind IN (
            'goal_completed', 'authorized_cancellation', 'handoff_completed'
        )
    ),
    host_receipt_id TEXT NOT NULL UNIQUE,
    cancellation_reason TEXT,
    handoff_target_thread_id TEXT,
    handoff_target_generation INTEGER,
    handoff_target_run_id TEXT,
    handoff_target_ledger_ready_receipt_id TEXT,
    handoff_acceptance_receipt_id TEXT,
    proof_id TEXT UNIQUE,
    issued_at TEXT NOT NULL,
    consumed_at TEXT,
    UNIQUE(thread_id, thread_generation, source_run_id, terminal_kind),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
    FOREIGN KEY(handoff_target_thread_id, handoff_target_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(handoff_target_run_id) REFERENCES runs(run_id),
    CHECK(
        (
            terminal_kind = 'handoff_completed'
            AND cancellation_reason IS NULL
            AND handoff_target_thread_id IS NOT NULL
            AND handoff_target_generation IS NOT NULL
            AND handoff_target_run_id IS NOT NULL
            AND handoff_target_ledger_ready_receipt_id IS NOT NULL
            AND handoff_acceptance_receipt_id IS NOT NULL
        )
        OR
        (
            terminal_kind = 'authorized_cancellation'
            AND cancellation_reason IS NOT NULL
            AND handoff_target_thread_id IS NULL
            AND handoff_target_generation IS NULL
            AND handoff_target_run_id IS NULL
            AND handoff_target_ledger_ready_receipt_id IS NULL
            AND handoff_acceptance_receipt_id IS NULL
        )
        OR
        (
            terminal_kind = 'goal_completed'
            AND cancellation_reason IS NULL
            AND handoff_target_thread_id IS NULL
            AND handoff_target_generation IS NULL
            AND handoff_target_run_id IS NULL
            AND handoff_target_ledger_ready_receipt_id IS NULL
            AND handoff_acceptance_receipt_id IS NULL
        )
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_authorizations_thread
ON logical_work_thread_terminal_authorizations(
    thread_id, thread_generation, issued_at, authorization_id
);

CREATE TABLE IF NOT EXISTS logical_work_thread_child_work (
    child_work_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    owner_run_id TEXT NOT NULL,
    work_kind TEXT NOT NULL CHECK(work_kind IN ('workbench_callback', 'managed_run')),
    child_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('registered', 'active', 'terminal')),
    managed_run_id TEXT,
    registered_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    terminal_at TEXT,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    UNIQUE(thread_id, thread_generation, work_kind, child_key),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(owner_run_id) REFERENCES runs(run_id),
    FOREIGN KEY(managed_run_id) REFERENCES runs(run_id),
    CHECK(
        (work_kind = 'managed_run' AND managed_run_id IS NOT NULL AND child_key = managed_run_id)
        OR (work_kind = 'workbench_callback' AND managed_run_id IS NULL)
    ),
    CHECK(
        (state = 'terminal' AND terminal_at IS NOT NULL)
        OR (state IN ('registered', 'active') AND terminal_at IS NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_child_work_thread
ON logical_work_thread_child_work(
    thread_id, thread_generation, state, registered_at, child_work_id
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_child_work_managed_run
ON logical_work_thread_child_work(managed_run_id, state, child_work_id);

CREATE TABLE IF NOT EXISTS logical_work_thread_outbox (
    outbox_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
    operation TEXT NOT NULL CHECK(operation IN ('create', 'destroy')),
    source_run_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK(status IN ('pending', 'acknowledged')),
    delivery_attempt_count INTEGER NOT NULL CHECK(delivery_attempt_count >= 0),
    last_delivery_error TEXT,
    receipt_id TEXT,
    fencing_token TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expected_ledger_revision INTEGER,
    terminal_kind TEXT,
    terminal_proof_id TEXT,
    terminal_proof_receipt_id TEXT,
    terminal_proof_source_run_id TEXT,
    UNIQUE(thread_id, thread_generation, operation),
    FOREIGN KEY(thread_id, thread_generation)
        REFERENCES logical_work_threads(thread_id, thread_generation),
    FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
    FOREIGN KEY(terminal_proof_id)
        REFERENCES logical_work_thread_terminal_proofs(proof_id),
    FOREIGN KEY(terminal_proof_source_run_id) REFERENCES runs(run_id),
    CHECK(
        (status = 'pending' AND receipt_id IS NULL)
        OR (status = 'acknowledged' AND receipt_id IS NOT NULL)
    ),
    CHECK(
        (
            operation = 'create'
            AND expected_ledger_revision IS NULL
            AND fencing_token IS NULL
            AND terminal_kind IS NULL
            AND terminal_proof_id IS NULL
            AND terminal_proof_receipt_id IS NULL
            AND terminal_proof_source_run_id IS NULL
        )
        OR
        (
            operation = 'destroy'
            AND expected_ledger_revision IS NOT NULL
            AND fencing_token IS NOT NULL
            AND terminal_kind IN (
                'goal_completed', 'authorized_cancellation', 'handoff_completed'
            )
            AND terminal_proof_id IS NOT NULL
            AND terminal_proof_receipt_id IS NOT NULL
            AND terminal_proof_source_run_id IS NOT NULL
            AND source_run_id = terminal_proof_source_run_id
        )
    )
);
CREATE INDEX IF NOT EXISTS idx_logical_work_thread_outbox_pending
ON logical_work_thread_outbox(status, created_at, outbox_id);
"""


CAPABILITY_DIRECTORY_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS capability_directory_state (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    payload_json TEXT NOT NULL,
    payload_hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS capability_directory_operations (
    operation_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    result_json TEXT NOT NULL,
    committed_at TEXT NOT NULL
);
"""


RUNTIME_STATE_SCHEMA = (
    """
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    scheduling_key TEXT NOT NULL,
    queue_sequence INTEGER NOT NULL,
    next_response_sequence INTEGER NOT NULL,
    lease_id TEXT,
    lease_generation INTEGER,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    admission_ack_state TEXT NOT NULL DEFAULT 'legacy'
        CHECK(admission_ack_state IN ('legacy', 'not_required', 'pending', 'confirmed')),
    admission_ack_scope TEXT
);
CREATE INDEX IF NOT EXISTS idx_runs_recovery
ON runs(status, scheduling_key, queue_sequence);
CREATE INDEX IF NOT EXISTS idx_runs_admission_ack
ON runs(admission_ack_state, admission_ack_scope, run_id);

CREATE TABLE IF NOT EXISTS inbound_events (
    event_id TEXT PRIMARY KEY,
    deduplication_key TEXT NOT NULL UNIQUE,
    run_id TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);
CREATE INDEX IF NOT EXISTS idx_events_run ON inbound_events(run_id);

CREATE TABLE IF NOT EXISTS run_recovery_quarantine (
    run_id TEXT PRIMARY KEY,
    original_status TEXT NOT NULL,
    reason_code TEXT NOT NULL,
    error_type TEXT NOT NULL,
    payload_sha256 TEXT NOT NULL,
    quarantined_at TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);

CREATE TABLE IF NOT EXISTS agent_sessions (
    run_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    last_generation INTEGER NOT NULL,
    lease_id TEXT,
    lease_generation INTEGER,
    cleanup_eligible INTEGER NOT NULL DEFAULT 0,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tool_executions (
    run_id TEXT NOT NULL,
    tool_call_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    reservation_generation INTEGER NOT NULL,
    status TEXT NOT NULL,
    request_codec TEXT NOT NULL,
    request_payload BLOB NOT NULL,
    request_sha256 TEXT NOT NULL,
    request_bytes INTEGER NOT NULL,
    result_codec TEXT,
    result_payload BLOB,
    result_sha256 TEXT,
    result_bytes INTEGER,
    origin_kind TEXT,
    caller_binding_codec TEXT,
    caller_binding_payload BLOB,
    caller_binding_sha256 TEXT,
    caller_binding_bytes INTEGER,
    thread_bound INTEGER,
    logical_thread_id TEXT,
    logical_thread_generation INTEGER,
    invocation_grant_codec TEXT,
    invocation_grant_payload BLOB,
    invocation_grant_sha256 TEXT,
    invocation_grant_bytes INTEGER,
    effect_stage TEXT NOT NULL DEFAULT 'legacy',
    effect_receipt_codec TEXT,
    effect_receipt_payload BLOB,
    effect_receipt_sha256 TEXT,
    effect_receipt_bytes INTEGER,
    late_result_codec TEXT,
    late_result_payload BLOB,
    late_result_sha256 TEXT,
    late_result_bytes INTEGER,
    delivery_receipt_codec TEXT,
    delivery_receipt_payload BLOB,
    delivery_receipt_sha256 TEXT,
    delivery_receipt_bytes INTEGER,
    evidence_codec TEXT,
    evidence_payload BLOB,
    evidence_sha256 TEXT,
    evidence_bytes INTEGER,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(run_id, tool_call_id)
);
CREATE INDEX IF NOT EXISTS idx_tool_execution_status
ON tool_executions(status, updated_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tool_execution_execution_id
ON tool_executions(execution_id);

CREATE TABLE IF NOT EXISTS capability_definition_receipts (
    receipt_id TEXT PRIMARY KEY,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    llm_name TEXT,
    definition_hash TEXT NOT NULL,
    catalog_generation INTEGER NOT NULL,
    catalog_hash TEXT NOT NULL,
    work_mode_id INTEGER NOT NULL,
    control_mode TEXT NOT NULL,
    origin_run_id TEXT NOT NULL,
    origin_invocation_id TEXT NOT NULL,
    logical_work_thread_id TEXT,
    logical_work_thread_generation INTEGER,
    issued_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    pinned_refs INTEGER NOT NULL DEFAULT 0,
    invocation_target_json TEXT,
    invocation_target_sha256 TEXT
);
CREATE INDEX IF NOT EXISTS idx_capability_d2_scope
ON capability_definition_receipts(
    origin_run_id, logical_work_thread_id, work_mode_id,
    catalog_generation, status, expires_at
);

CREATE TABLE IF NOT EXISTS capability_invocation_grants (
    grant_id TEXT PRIMARY KEY,
    definition_receipt_id TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    llm_name TEXT NOT NULL,
    definition_hash TEXT NOT NULL,
    catalog_generation INTEGER NOT NULL,
    catalog_hash TEXT NOT NULL,
    work_mode_id INTEGER NOT NULL,
    control_mode TEXT NOT NULL,
    run_id TEXT NOT NULL,
    invocation_id TEXT NOT NULL,
    logical_work_thread_id TEXT,
    logical_work_thread_generation INTEGER,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    model_generation INTEGER NOT NULL,
    configuration_revision INTEGER NOT NULL,
    issued_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    max_uses INTEGER NOT NULL,
    used_count INTEGER NOT NULL,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    pinned_refs INTEGER NOT NULL DEFAULT 0,
    consume_execution_id TEXT,
    consume_provider_call_id TEXT,
    consumed_at TEXT,
    invocation_projection_json TEXT,
    invocation_projection_sha256 TEXT,
    UNIQUE(invocation_id, capability_id),
    FOREIGN KEY(definition_receipt_id)
        REFERENCES capability_definition_receipts(receipt_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_capability_d3_provider_call
ON capability_invocation_grants(consume_provider_call_id)
WHERE consume_provider_call_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capability_d3_scope
ON capability_invocation_grants(
    run_id, logical_work_thread_id, catalog_generation, status, expires_at
);

CREATE TABLE IF NOT EXISTS scheduled_tasks (
    schedule_id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    kind TEXT NOT NULL,
    next_fire_at TEXT NOT NULL,
    revision INTEGER NOT NULL,
    last_run_id TEXT,
    pending_coalesced INTEGER NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_due
ON scheduled_tasks(status, next_fire_at, schedule_id);

CREATE TABLE IF NOT EXISTS schedule_occurrences (
    occurrence_key TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL,
    scheduled_for TEXT NOT NULL,
    status TEXT NOT NULL,
    run_id TEXT,
    notification_pending INTEGER NOT NULL DEFAULT 0,
    notification_next_attempt_at TEXT,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(schedule_id) REFERENCES scheduled_tasks(schedule_id)
);
CREATE INDEX IF NOT EXISTS idx_occurrence_schedule
ON schedule_occurrences(schedule_id, scheduled_for);
CREATE INDEX IF NOT EXISTS idx_occurrence_run
ON schedule_occurrences(run_id);
CREATE INDEX IF NOT EXISTS idx_occurrence_notification
ON schedule_occurrences(
    notification_pending, status, notification_next_attempt_at, updated_at
);

CREATE TABLE IF NOT EXISTS response_outbox (
    response_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    adapter TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    emission_key TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    status TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    consumer_id TEXT,
    lease_id TEXT,
    lease_expires_at TEXT,
    next_attempt_at TEXT NOT NULL,
    last_error_code TEXT,
    publication_started_at TEXT,
    prepared_delivery TEXT,
    sent_at TEXT,
    output_modality TEXT CHECK(
        output_modality IS NULL
        OR output_modality IN ('text', 'voice', 'text_and_voice')
    ),
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(run_id, emission_key),
    UNIQUE(run_id, sequence),
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);
CREATE INDEX IF NOT EXISTS idx_response_outbox_claim
ON response_outbox(
    adapter, instance_id, status, next_attempt_at, created_at
);
CREATE INDEX IF NOT EXISTS idx_response_outbox_run
ON response_outbox(run_id, sequence);

CREATE TABLE IF NOT EXISTS outbound_intents (
    intent_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    origin_run_id TEXT,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    route_id TEXT NOT NULL,
    connector_id TEXT NOT NULL,
    connector_instance TEXT NOT NULL,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    lease_id TEXT,
    lease_consumer_id TEXT,
    lease_expires_at TEXT,
    terminal_revision INTEGER,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(owner_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_outbound_intents_claim
ON outbound_intents(connector_id, connector_instance, status, created_at);
CREATE INDEX IF NOT EXISTS idx_outbound_intents_origin_run
ON outbound_intents(origin_run_id, status, created_at, intent_id);

CREATE TABLE IF NOT EXISTS connector_ingress_spool (
    spool_id TEXT PRIMARY KEY,
    stable_event_id TEXT NOT NULL UNIQUE,
    connector_instance_id TEXT NOT NULL,
    config_revision TEXT NOT NULL,
    raw_payload_json TEXT NOT NULL,
    raw_payload_sha256 TEXT NOT NULL,
    status TEXT NOT NULL CHECK(
        status IN ('pending', 'leased', 'retryable', 'completed')
    ),
    consumer_id TEXT,
    lease_id TEXT,
    lease_expires_at TEXT,
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK(attempt_count >= 0),
    next_attempt_at TEXT NOT NULL,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT,
    onebot_quote_origin TEXT
);
CREATE INDEX IF NOT EXISTS idx_connector_ingress_claim
ON connector_ingress_spool(
    connector_instance_id, status, next_attempt_at, created_at, spool_id
);
"""
    + RESPONSIBILITY_SCHEMA_SQL
    + INFORMATION_CONTROL_SCHEMA_SQL
    + WORK_THREAD_SCHEMA_SQL
    + AGENT_TASK_SCHEMA_SQL
    + AGENT_TASK_POST_ACK_RELEASE_INDEX_SQL
    + FORMAL_TASK_SCHEDULING_SCHEMA_SQL
    + ONEBOT_PRIVATE_REPLY_RECEIPT_SCHEMA_SQL
    + CAPABILITY_DIRECTORY_SCHEMA_SQL
    + SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
)


RUNTIME_STATE_MIGRATIONS = {
    1: """
    CREATE TABLE IF NOT EXISTS response_outbox (
        response_id TEXT PRIMARY KEY,
        run_id TEXT NOT NULL,
        sequence INTEGER NOT NULL,
        adapter TEXT NOT NULL,
        instance_id TEXT NOT NULL,
        emission_key TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        status TEXT NOT NULL,
        attempt_count INTEGER NOT NULL DEFAULT 0,
        consumer_id TEXT,
        lease_id TEXT,
        lease_expires_at TEXT,
        next_attempt_at TEXT NOT NULL,
        last_error_code TEXT,
        payload_codec TEXT NOT NULL,
        payload BLOB NOT NULL,
        payload_sha256 TEXT NOT NULL,
        payload_bytes INTEGER NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(run_id, emission_key),
        UNIQUE(run_id, sequence),
        FOREIGN KEY(run_id) REFERENCES runs(run_id)
    );
    CREATE INDEX IF NOT EXISTS idx_response_outbox_claim
    ON response_outbox(
        adapter, instance_id, status, next_attempt_at, created_at
    );
    CREATE INDEX IF NOT EXISTS idx_response_outbox_run
    ON response_outbox(run_id, sequence);
    """,
    2: """
    CREATE TABLE IF NOT EXISTS run_recovery_quarantine (
        run_id TEXT PRIMARY KEY,
        original_status TEXT NOT NULL,
        reason_code TEXT NOT NULL,
        error_type TEXT NOT NULL,
        payload_sha256 TEXT NOT NULL,
        quarantined_at TEXT NOT NULL,
        FOREIGN KEY(run_id) REFERENCES runs(run_id)
    );
    """,
    3: """
    CREATE TABLE IF NOT EXISTS outbound_intents (
        intent_id TEXT PRIMARY KEY,
        owner_id TEXT NOT NULL,
        idempotency_key TEXT NOT NULL,
        request_hash TEXT NOT NULL,
        route_id TEXT NOT NULL,
        connector_id TEXT NOT NULL,
        connector_instance TEXT NOT NULL,
        status TEXT NOT NULL,
        revision INTEGER NOT NULL,
        terminal_revision INTEGER,
        payload_codec TEXT NOT NULL,
        payload BLOB NOT NULL,
        payload_sha256 TEXT NOT NULL,
        payload_bytes INTEGER NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(owner_id, idempotency_key)
    );
    CREATE INDEX IF NOT EXISTS idx_outbound_intents_claim
    ON outbound_intents(connector_id, connector_instance, status, created_at);
    """,
    4: """
    CREATE TABLE outbound_intents_v5 (
        intent_id TEXT PRIMARY KEY,
        owner_id TEXT NOT NULL,
        idempotency_key TEXT NOT NULL,
        request_hash TEXT NOT NULL,
        route_id TEXT NOT NULL,
        connector_id TEXT NOT NULL,
        connector_instance TEXT NOT NULL,
        status TEXT NOT NULL,
        revision INTEGER NOT NULL,
        lease_id TEXT,
        lease_consumer_id TEXT,
        lease_expires_at TEXT,
        terminal_revision INTEGER,
        payload_codec TEXT NOT NULL,
        payload BLOB NOT NULL,
        payload_sha256 TEXT NOT NULL,
        payload_bytes INTEGER NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE(owner_id, idempotency_key)
    );
    INSERT INTO outbound_intents_v5(
        intent_id,
        owner_id,
        idempotency_key,
        request_hash,
        route_id,
        connector_id,
        connector_instance,
        status,
        revision,
        terminal_revision,
        payload_codec,
        payload,
        payload_sha256,
        payload_bytes,
        created_at,
        updated_at
    )
    SELECT
        intent_id,
        owner_id,
        idempotency_key,
        request_hash,
        route_id,
        connector_id,
        connector_instance,
        status,
        revision,
        terminal_revision,
        payload_codec,
        payload,
        payload_sha256,
        payload_bytes,
        created_at,
        updated_at
    FROM outbound_intents;
    DROP TABLE outbound_intents;
    ALTER TABLE outbound_intents_v5 RENAME TO outbound_intents;
    CREATE INDEX idx_outbound_intents_claim
    ON outbound_intents(connector_id, connector_instance, status, created_at);
    """,
    5: RESPONSIBILITY_MIGRATION_FROM_V5,
    6: RESPONSIBILITY_MIGRATION_FROM_V6,
    7: RESPONSIBILITY_MIGRATION_FROM_V7,
    8: INFORMATION_CONTROL_SCHEMA_SQL,
    9: """
    ALTER TABLE response_outbox ADD COLUMN sent_at TEXT;
    """,
    10: """
    -- A genuinely old runtime-state database may not yet have received the
    -- base schema tail. Later work-thread migrations use runs as an FK parent,
    -- so establish its current compatible shape before those migrations.
    CREATE TABLE IF NOT EXISTS runs (
        run_id TEXT PRIMARY KEY,
        status TEXT NOT NULL,
        revision INTEGER NOT NULL,
        scheduling_key TEXT NOT NULL,
        queue_sequence INTEGER NOT NULL,
        next_response_sequence INTEGER NOT NULL,
        lease_id TEXT,
        lease_generation INTEGER,
        payload_codec TEXT NOT NULL,
        payload BLOB NOT NULL,
        payload_sha256 TEXT NOT NULL,
        payload_bytes INTEGER NOT NULL,
        updated_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_runs_recovery
    ON runs(status, scheduling_key, queue_sequence);
    """
    + WORK_THREAD_SCHEMA_V11_SQL,
    11: """
    ALTER TABLE logical_work_thread_outbox
        ADD COLUMN expected_ledger_revision INTEGER;
    ALTER TABLE logical_work_thread_outbox ADD COLUMN terminal_kind TEXT;
    ALTER TABLE logical_work_thread_outbox ADD COLUMN goal_completed INTEGER;
    ALTER TABLE logical_work_thread_outbox
        ADD COLUMN goal_completed_by_run_id TEXT;
    """,
    12: """
    CREATE TABLE IF NOT EXISTS logical_work_thread_terminal_proofs (
        proof_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
        source_run_id TEXT NOT NULL,
        terminal_kind TEXT NOT NULL CHECK(
            terminal_kind IN (
                'goal_completed', 'authorized_cancellation', 'handoff_completed'
            )
        ),
        host_receipt_id TEXT NOT NULL,
        handoff_target_thread_id TEXT,
        handoff_target_generation INTEGER,
        handoff_acceptance_receipt_id TEXT,
        release_requested_at TEXT,
        issued_at TEXT NOT NULL,
        UNIQUE(thread_id, thread_generation, host_receipt_id),
        FOREIGN KEY(thread_id, thread_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
        FOREIGN KEY(handoff_target_thread_id, handoff_target_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        CHECK(
            (
                terminal_kind = 'handoff_completed'
                AND handoff_target_thread_id IS NOT NULL
                AND handoff_target_generation IS NOT NULL
                AND handoff_acceptance_receipt_id IS NOT NULL
            )
            OR
            (
                terminal_kind IN ('goal_completed', 'authorized_cancellation')
                AND handoff_target_thread_id IS NULL
                AND handoff_target_generation IS NULL
                AND handoff_acceptance_receipt_id IS NULL
            )
        )
    );
    INSERT OR IGNORE INTO logical_work_thread_terminal_proofs(
        proof_id, thread_id, thread_generation, source_run_id, terminal_kind,
        host_receipt_id, handoff_target_thread_id, handoff_target_generation,
        handoff_acceptance_receipt_id, release_requested_at, issued_at
    )
    SELECT
        'lwtp_legacy_' || outbox_id,
        thread_id,
        thread_generation,
        COALESCE(goal_completed_by_run_id, source_run_id),
        COALESCE(terminal_kind, 'goal_completed'),
        'legacy-migrated:' || outbox_id,
        NULL,
        NULL,
        NULL,
        created_at,
        created_at
    FROM logical_work_thread_outbox
    WHERE operation = 'destroy';
    CREATE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_proofs_thread
    ON logical_work_thread_terminal_proofs(
        thread_id, thread_generation, issued_at, proof_id
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_proofs_release
    ON logical_work_thread_terminal_proofs(thread_id, thread_generation)
    WHERE release_requested_at IS NOT NULL;

    CREATE TABLE logical_work_thread_outbox_v13 (
        outbox_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
        operation TEXT NOT NULL CHECK(operation IN ('create', 'destroy')),
        source_run_id TEXT NOT NULL,
        idempotency_key TEXT NOT NULL UNIQUE,
        status TEXT NOT NULL CHECK(status IN ('pending', 'acknowledged')),
        delivery_attempt_count INTEGER NOT NULL CHECK(delivery_attempt_count >= 0),
        last_delivery_error TEXT,
        receipt_id TEXT,
        fencing_token TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        expected_ledger_revision INTEGER,
        terminal_kind TEXT,
        terminal_proof_id TEXT,
        terminal_proof_receipt_id TEXT,
        terminal_proof_source_run_id TEXT,
        UNIQUE(thread_id, thread_generation, operation),
        FOREIGN KEY(thread_id, thread_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
        FOREIGN KEY(terminal_proof_id)
            REFERENCES logical_work_thread_terminal_proofs(proof_id),
        FOREIGN KEY(terminal_proof_source_run_id) REFERENCES runs(run_id),
        CHECK(
            (status = 'pending' AND receipt_id IS NULL)
            OR (status = 'acknowledged' AND receipt_id IS NOT NULL)
        ),
        CHECK(
            (
                operation = 'create'
                AND expected_ledger_revision IS NULL
                AND fencing_token IS NULL
                AND terminal_kind IS NULL
                AND terminal_proof_id IS NULL
                AND terminal_proof_receipt_id IS NULL
                AND terminal_proof_source_run_id IS NULL
            )
            OR
            (
                operation = 'destroy'
                AND expected_ledger_revision IS NOT NULL
                AND fencing_token IS NOT NULL
                AND terminal_kind IN (
                    'goal_completed', 'authorized_cancellation', 'handoff_completed'
                )
                AND terminal_proof_id IS NOT NULL
                AND terminal_proof_receipt_id IS NOT NULL
                AND terminal_proof_source_run_id IS NOT NULL
                AND source_run_id = terminal_proof_source_run_id
            )
        )
    );
    INSERT INTO logical_work_thread_outbox_v13(
        outbox_id, thread_id, thread_generation, operation, source_run_id,
        idempotency_key, status, delivery_attempt_count, last_delivery_error,
        receipt_id, fencing_token, created_at, updated_at,
        expected_ledger_revision, terminal_kind, terminal_proof_id,
        terminal_proof_receipt_id, terminal_proof_source_run_id
    )
    SELECT
        outbox_id,
        thread_id,
        thread_generation,
        operation,
        source_run_id,
        idempotency_key,
        status,
        delivery_attempt_count,
        last_delivery_error,
        receipt_id,
        fencing_token,
        created_at,
        updated_at,
        expected_ledger_revision,
        terminal_kind,
        CASE WHEN operation = 'destroy' THEN 'lwtp_legacy_' || outbox_id END,
        CASE WHEN operation = 'destroy' THEN 'legacy-migrated:' || outbox_id END,
        CASE
            WHEN operation = 'destroy'
                THEN COALESCE(goal_completed_by_run_id, source_run_id)
        END
    FROM logical_work_thread_outbox;
    DROP TABLE logical_work_thread_outbox;
    ALTER TABLE logical_work_thread_outbox_v13 RENAME TO logical_work_thread_outbox;
    CREATE INDEX idx_logical_work_thread_outbox_pending
    ON logical_work_thread_outbox(status, created_at, outbox_id);
    """,
    13: """
    ALTER TABLE outbound_intents ADD COLUMN origin_run_id TEXT;
    CREATE INDEX idx_outbound_intents_origin_run
    ON outbound_intents(origin_run_id, status, created_at, intent_id);
    """,
    14: """
    CREATE TABLE IF NOT EXISTS logical_work_thread_terminal_authorizations (
        authorization_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
        source_run_id TEXT NOT NULL,
        source_run_status TEXT NOT NULL,
        source_run_revision INTEGER NOT NULL CHECK(source_run_revision >= 0),
        terminal_kind TEXT NOT NULL CHECK(
            terminal_kind IN (
                'goal_completed', 'authorized_cancellation', 'handoff_completed'
            )
        ),
        host_receipt_id TEXT NOT NULL UNIQUE,
        cancellation_reason TEXT,
        handoff_target_thread_id TEXT,
        handoff_target_generation INTEGER,
        handoff_target_run_id TEXT,
        handoff_target_ledger_ready_receipt_id TEXT,
        handoff_acceptance_receipt_id TEXT,
        proof_id TEXT UNIQUE,
        issued_at TEXT NOT NULL,
        consumed_at TEXT,
        UNIQUE(thread_id, thread_generation, source_run_id, terminal_kind),
        FOREIGN KEY(thread_id, thread_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        FOREIGN KEY(source_run_id) REFERENCES runs(run_id),
        FOREIGN KEY(handoff_target_thread_id, handoff_target_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        FOREIGN KEY(handoff_target_run_id) REFERENCES runs(run_id),
        CHECK(
            (
                terminal_kind = 'handoff_completed'
                AND cancellation_reason IS NULL
                AND handoff_target_thread_id IS NOT NULL
                AND handoff_target_generation IS NOT NULL
                AND handoff_target_run_id IS NOT NULL
                AND handoff_target_ledger_ready_receipt_id IS NOT NULL
                AND handoff_acceptance_receipt_id IS NOT NULL
            )
            OR
            (
                terminal_kind = 'authorized_cancellation'
                AND cancellation_reason IS NOT NULL
                AND handoff_target_thread_id IS NULL
                AND handoff_target_generation IS NULL
                AND handoff_target_run_id IS NULL
                AND handoff_target_ledger_ready_receipt_id IS NULL
                AND handoff_acceptance_receipt_id IS NULL
            )
            OR
            (
                terminal_kind = 'goal_completed'
                AND cancellation_reason IS NULL
                AND handoff_target_thread_id IS NULL
                AND handoff_target_generation IS NULL
                AND handoff_target_run_id IS NULL
                AND handoff_target_ledger_ready_receipt_id IS NULL
                AND handoff_acceptance_receipt_id IS NULL
            )
        )
    );
    CREATE INDEX IF NOT EXISTS idx_logical_work_thread_terminal_authorizations_thread
    ON logical_work_thread_terminal_authorizations(
        thread_id, thread_generation, issued_at, authorization_id
    );

    CREATE TABLE IF NOT EXISTS logical_work_thread_child_work (
        child_work_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        thread_generation INTEGER NOT NULL CHECK(thread_generation >= 1),
        owner_run_id TEXT NOT NULL,
        work_kind TEXT NOT NULL CHECK(work_kind IN ('workbench_callback', 'managed_run')),
        child_key TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('registered', 'active', 'terminal')),
        managed_run_id TEXT,
        registered_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        terminal_at TEXT,
        revision INTEGER NOT NULL CHECK(revision >= 1),
        UNIQUE(thread_id, thread_generation, work_kind, child_key),
        FOREIGN KEY(thread_id, thread_generation)
            REFERENCES logical_work_threads(thread_id, thread_generation),
        FOREIGN KEY(owner_run_id) REFERENCES runs(run_id),
        FOREIGN KEY(managed_run_id) REFERENCES runs(run_id),
        CHECK(
            (work_kind = 'managed_run' AND managed_run_id IS NOT NULL AND child_key = managed_run_id)
            OR (work_kind = 'workbench_callback' AND managed_run_id IS NULL)
        ),
        CHECK(
            (state = 'terminal' AND terminal_at IS NOT NULL)
            OR (state IN ('registered', 'active') AND terminal_at IS NULL)
        )
    );
    CREATE INDEX IF NOT EXISTS idx_logical_work_thread_child_work_thread
    ON logical_work_thread_child_work(
        thread_id, thread_generation, state, registered_at, child_work_id
    );
    CREATE INDEX IF NOT EXISTS idx_logical_work_thread_child_work_managed_run
    ON logical_work_thread_child_work(managed_run_id, state, child_work_id);
    """,
    15: """
    CREATE TABLE tool_executions_v16 (
        run_id TEXT NOT NULL,
        tool_call_id TEXT NOT NULL,
        fingerprint TEXT NOT NULL,
        execution_id TEXT NOT NULL,
        reservation_generation INTEGER NOT NULL,
        status TEXT NOT NULL,
        request_codec TEXT NOT NULL,
        request_payload BLOB NOT NULL,
        request_sha256 TEXT NOT NULL,
        request_bytes INTEGER NOT NULL,
        result_codec TEXT,
        result_payload BLOB,
        result_sha256 TEXT,
        result_bytes INTEGER,
        origin_kind TEXT,
        caller_binding_codec TEXT,
        caller_binding_payload BLOB,
        caller_binding_sha256 TEXT,
        caller_binding_bytes INTEGER,
        thread_bound INTEGER,
        logical_thread_id TEXT,
        logical_thread_generation INTEGER,
        invocation_grant_codec TEXT,
        invocation_grant_payload BLOB,
        invocation_grant_sha256 TEXT,
        invocation_grant_bytes INTEGER,
        effect_stage TEXT NOT NULL DEFAULT 'legacy',
        effect_receipt_codec TEXT,
        effect_receipt_payload BLOB,
        effect_receipt_sha256 TEXT,
        effect_receipt_bytes INTEGER,
        late_result_codec TEXT,
        late_result_payload BLOB,
        late_result_sha256 TEXT,
        late_result_bytes INTEGER,
        delivery_receipt_codec TEXT,
        delivery_receipt_payload BLOB,
        delivery_receipt_sha256 TEXT,
        delivery_receipt_bytes INTEGER,
        evidence_codec TEXT,
        evidence_payload BLOB,
        evidence_sha256 TEXT,
        evidence_bytes INTEGER,
        updated_at TEXT NOT NULL,
        PRIMARY KEY(run_id, tool_call_id)
    );
    INSERT INTO tool_executions_v16(
        run_id, tool_call_id, fingerprint, execution_id,
        reservation_generation, status, request_codec, request_payload,
        request_sha256, request_bytes, result_codec, result_payload,
        result_sha256, result_bytes, updated_at
    )
    SELECT
        run_id, tool_call_id, fingerprint, execution_id,
        reservation_generation, status, request_codec, request_payload,
        request_sha256, request_bytes, result_codec, result_payload,
        result_sha256, result_bytes, updated_at
    FROM tool_executions;
    DROP TABLE tool_executions;
    ALTER TABLE tool_executions_v16 RENAME TO tool_executions;
    CREATE INDEX idx_tool_execution_status
    ON tool_executions(status, updated_at);
    CREATE UNIQUE INDEX idx_tool_execution_execution_id
    ON tool_executions(execution_id);
    CREATE TABLE IF NOT EXISTS capability_definition_receipts (
        receipt_id TEXT PRIMARY KEY,
        target_kind TEXT NOT NULL,
        target_id TEXT NOT NULL,
        llm_name TEXT,
        definition_hash TEXT NOT NULL,
        catalog_generation INTEGER NOT NULL,
        catalog_hash TEXT NOT NULL,
        work_mode_id INTEGER NOT NULL,
        control_mode TEXT NOT NULL,
        origin_run_id TEXT NOT NULL,
        origin_invocation_id TEXT NOT NULL,
        logical_work_thread_id TEXT,
        logical_work_thread_generation INTEGER,
        issued_at TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        status TEXT NOT NULL,
        revision INTEGER NOT NULL,
        pinned_refs INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_capability_d2_scope
    ON capability_definition_receipts(
        origin_run_id, logical_work_thread_id, work_mode_id,
        catalog_generation, status, expires_at
    );
    CREATE TABLE IF NOT EXISTS capability_invocation_grants (
        grant_id TEXT PRIMARY KEY,
        definition_receipt_id TEXT NOT NULL,
        capability_id TEXT NOT NULL,
        llm_name TEXT NOT NULL,
        definition_hash TEXT NOT NULL,
        catalog_generation INTEGER NOT NULL,
        catalog_hash TEXT NOT NULL,
        work_mode_id INTEGER NOT NULL,
        control_mode TEXT NOT NULL,
        run_id TEXT NOT NULL,
        invocation_id TEXT NOT NULL,
        logical_work_thread_id TEXT,
        logical_work_thread_generation INTEGER,
        provider_id TEXT NOT NULL,
        model_id TEXT NOT NULL,
        model_generation INTEGER NOT NULL,
        configuration_revision INTEGER NOT NULL,
        issued_at TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        max_uses INTEGER NOT NULL,
        used_count INTEGER NOT NULL,
        status TEXT NOT NULL,
        revision INTEGER NOT NULL,
        pinned_refs INTEGER NOT NULL DEFAULT 0,
        consume_execution_id TEXT,
        consume_provider_call_id TEXT,
        consumed_at TEXT,
        UNIQUE(invocation_id, capability_id),
        FOREIGN KEY(definition_receipt_id)
            REFERENCES capability_definition_receipts(receipt_id)
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_capability_d3_provider_call
    ON capability_invocation_grants(consume_provider_call_id)
    WHERE consume_provider_call_id IS NOT NULL;
    CREATE INDEX IF NOT EXISTS idx_capability_d3_scope
    ON capability_invocation_grants(
        run_id, logical_work_thread_id, catalog_generation, status, expires_at
    );
    """,
    16: """
    CREATE TABLE IF NOT EXISTS connector_ingress_spool (
        spool_id TEXT PRIMARY KEY,
        stable_event_id TEXT NOT NULL UNIQUE,
        connector_instance_id TEXT NOT NULL,
        config_revision TEXT NOT NULL,
        raw_payload_json TEXT NOT NULL,
        raw_payload_sha256 TEXT NOT NULL,
        status TEXT NOT NULL CHECK(
            status IN ('pending', 'leased', 'retryable', 'completed')
        ),
        consumer_id TEXT,
        lease_id TEXT,
        lease_expires_at TEXT,
        attempt_count INTEGER NOT NULL DEFAULT 0 CHECK(attempt_count >= 0),
        next_attempt_at TEXT NOT NULL,
        last_error TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        completed_at TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_connector_ingress_claim
    ON connector_ingress_spool(
        connector_instance_id, status, next_attempt_at, created_at, spool_id
    );
    """,
    17: """
    ALTER TABLE schedule_occurrences
        ADD COLUMN notification_pending INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE schedule_occurrences
        ADD COLUMN notification_next_attempt_at TEXT;
    CREATE INDEX IF NOT EXISTS idx_occurrence_notification
    ON schedule_occurrences(
        notification_pending, status, notification_next_attempt_at, updated_at
    );
    """,
    18: AGENT_TASK_SCHEMA_SQL,
    19: """
    ALTER TABLE response_outbox ADD COLUMN publication_started_at TEXT;
    """,
    20: """
    ALTER TABLE response_outbox ADD COLUMN output_modality TEXT CHECK(
        output_modality IS NULL
        OR output_modality IN ('text', 'voice', 'text_and_voice')
    );
    """,
    21: """
    ALTER TABLE agent_tasks ADD COLUMN business_target_ref TEXT;
    ALTER TABLE agent_tasks ADD COLUMN terminal_disposition TEXT CHECK(
        terminal_disposition IS NULL
        OR terminal_disposition IN ('completed', 'failed', 'blocked', 'cancelled')
    );
    ALTER TABLE agent_tasks ADD COLUMN task_kind TEXT NOT NULL DEFAULT 'local_wait'
        CHECK(task_kind IN ('local_wait', 'workbench_task'));
    """,
    22: """
    ALTER TABLE capability_definition_receipts
        ADD COLUMN invocation_target_json TEXT;
    ALTER TABLE capability_definition_receipts
        ADD COLUMN invocation_target_sha256 TEXT;
    ALTER TABLE capability_invocation_grants
        ADD COLUMN invocation_projection_json TEXT;
    ALTER TABLE capability_invocation_grants
        ADD COLUMN invocation_projection_sha256 TEXT;
    """,
    23: AGENT_TASK_POST_ACK_RELEASE_INDEX_SQL,
    24: """
    ALTER TABLE agent_tasks ADD COLUMN related_to_hint TEXT NOT NULL DEFAULT '';
    ALTER TABLE agent_tasks ADD COLUMN feedback_prompt TEXT NOT NULL DEFAULT '';
    """,
    25: """
    ALTER TABLE response_outbox ADD COLUMN prepared_delivery TEXT;
    """,
    26: FORMAL_TASK_SCHEDULING_SCHEMA_SQL,
    27: CAPABILITY_DIRECTORY_SCHEMA_SQL,
    28: """
    ALTER TABLE runs ADD COLUMN admission_ack_state TEXT NOT NULL DEFAULT 'legacy'
        CHECK(admission_ack_state IN ('legacy', 'not_required', 'pending', 'confirmed'));
    ALTER TABLE runs ADD COLUMN admission_ack_scope TEXT;
    CREATE INDEX idx_runs_admission_ack
    ON runs(admission_ack_state, admission_ack_scope, run_id);
    """,
    29: """
    ALTER TABLE connector_ingress_spool ADD COLUMN onebot_quote_origin TEXT;
    """ + ONEBOT_PRIVATE_REPLY_RECEIPT_SCHEMA_SQL,
    30: SEQUENCE_CALLER_ACCESS_SCHEMA_SQL,
}


_RESPONSIBILITY_SCHEMA_TABLES = (
    "responsibilities",
    "responsibility_revisions",
    "responsibility_goals",
    "responsibility_checkpoints",
    "responsibility_progress_baselines",
    "responsibility_progress_baseline_manifests",
    "responsibility_progress_baseline_facts",
    "responsibility_progress_facts",
    "responsibility_commands",
    "responsibility_conflicts",
    "responsibility_waits",
    "responsibility_wait_closures",
    "responsibility_run_links",
    "responsibility_run_closures",
    "responsibility_budget_accounts",
    "responsibility_budget_grants",
    "responsibility_budget_reservations",
    "responsibility_budget_ledger",
    "responsibility_budget_renewals",
    "responsibility_budget_adoptions",
    "responsibility_migration_candidates",
)

_INFORMATION_CONTROL_SCHEMA_TABLES = (
    "information_records",
    "experience_boundaries",
)

_WORK_THREAD_SCHEMA_TABLES = (
    "logical_work_threads",
    "logical_work_thread_runs",
    "logical_work_thread_terminal_proofs",
    "logical_work_thread_terminal_authorizations",
    "logical_work_thread_child_work",
    "logical_work_thread_outbox",
)

_TOOL_EXECUTION_SCHEMA_TABLES = ("tool_executions",)

_CAPABILITY_DISCLOSURE_SCHEMA_TABLES = (
    "capability_definition_receipts",
    "capability_invocation_grants",
    "capability_directory_state",
    "capability_directory_operations",
)

_SEQUENCE_CALLER_ACCESS_SCHEMA_TABLES = (
    "sequence_caller_access_state",
    "sequence_caller_access_operations",
)

_CONNECTOR_INGRESS_SCHEMA_TABLES = ("connector_ingress_spool", "onebot_private_reply_receipts")

_AGENT_TASK_SCHEMA_TABLES = ("agent_tasks",)

_FORMAL_TASK_SCHEDULING_SCHEMA_TABLES = (
    "formal_task_scheduling_requests",
    "formal_task_scheduling_admissions",
)


def validate_runtime_state_schema(connection: sqlite3.Connection) -> None:
    """Reject current runtime-owned tables that are only name-compatible."""

    reference = sqlite3.connect(":memory:")
    reference.row_factory = sqlite3.Row
    try:
        reference.executescript(RUNTIME_STATE_SCHEMA)
        for table in (
            "runs",
            *_RESPONSIBILITY_SCHEMA_TABLES,
            *_INFORMATION_CONTROL_SCHEMA_TABLES,
            *_WORK_THREAD_SCHEMA_TABLES,
            *_TOOL_EXECUTION_SCHEMA_TABLES,
            *_CAPABILITY_DISCLOSURE_SCHEMA_TABLES,
            *_SEQUENCE_CALLER_ACCESS_SCHEMA_TABLES,
            *_CONNECTOR_INGRESS_SCHEMA_TABLES,
            *_AGENT_TASK_SCHEMA_TABLES,
            *_FORMAL_TASK_SCHEDULING_SCHEMA_TABLES,
        ):
            if _table_shape(connection, table) != _table_shape(reference, table):
                raise ValueError(f"runtime_state table {table} has an invalid shape")
            if _index_shape(connection, table) != _index_shape(reference, table):
                raise ValueError(f"runtime_state indexes for {table} are invalid")
    finally:
        reference.close()


def _table_shape(
    connection: sqlite3.Connection,
    table: str,
) -> tuple[tuple[object, ...], ...]:
    rows = connection.execute(f'PRAGMA table_xinfo("{table}")').fetchall()
    return tuple(
        (
            int(row[0]),
            str(row[1]),
            str(row[2]).upper(),
            int(row[3]),
            row[4],
            int(row[5]),
            int(row[6]),
        )
        for row in rows
    )


def _index_shape(
    connection: sqlite3.Connection,
    table: str,
) -> tuple[tuple[object, ...], ...]:
    indexes: list[tuple[object, ...]] = []
    for row in connection.execute(f'PRAGMA index_list("{table}")').fetchall():
        index_name = str(row[1])
        columns = tuple(
            (int(column[0]), int(column[1]), column[2])
            for column in connection.execute(
                f'PRAGMA index_info("{index_name}")'
            ).fetchall()
        )
        indexes.append(
            (
                index_name,
                int(row[2]),
                str(row[3]),
                int(row[4]),
                columns,
            )
        )
    return tuple(sorted(indexes, key=lambda item: str(item[0])))
