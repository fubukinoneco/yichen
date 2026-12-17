from __future__ import annotations

import sqlite3
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path

from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA, RUNTIME_STATE_SCHEMA_VERSION


# Reverse each additive migration before stamping the old version. A new
# migration needs an explicit reversal rather than silently seeding its schema.
_UNDO_MIGRATION = {
    22: """
        ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_json;
        ALTER TABLE capability_definition_receipts DROP COLUMN invocation_target_sha256;
        ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_json;
        ALTER TABLE capability_invocation_grants DROP COLUMN invocation_projection_sha256;
    """,
    23: "DROP INDEX idx_agent_tasks_post_ack_release;",
    24: """
        ALTER TABLE agent_tasks DROP COLUMN related_to_hint;
        ALTER TABLE agent_tasks DROP COLUMN feedback_prompt;
    """,
    25: "ALTER TABLE response_outbox DROP COLUMN prepared_delivery;",
    26: """
        DROP TABLE formal_task_scheduling_admissions;
        DROP TABLE formal_task_scheduling_requests;
    """,
    27: """
        DROP TABLE capability_directory_operations;
        DROP TABLE capability_directory_state;
    """,
    28: """
        DROP INDEX idx_runs_admission_ack;
        ALTER TABLE runs DROP COLUMN admission_ack_state;
        ALTER TABLE runs DROP COLUMN admission_ack_scope;
    """,
    29: """
        DROP TABLE onebot_private_reply_receipts;
        ALTER TABLE connector_ingress_spool DROP COLUMN onebot_quote_origin;
    """,
    30: """
        DROP TABLE sequence_caller_access_operations;
        DROP TABLE sequence_caller_access_state;
    """,
}


def reverse_runtime_migrations_sql(version: int) -> str:
    if not min(_UNDO_MIGRATION) <= version < RUNTIME_STATE_SCHEMA_VERSION:
        raise ValueError(f"No legacy runtime fixture for schema version {version}")
    return "\n".join(
        _UNDO_MIGRATION[source] for source in range(RUNTIME_STATE_SCHEMA_VERSION - 1, version - 1, -1)
    )


@contextmanager
def legacy_runtime_database(path: Path, *, version: int) -> Iterator[sqlite3.Connection]:
    reversals = reverse_runtime_migrations_sql(version)
    with closing(sqlite3.connect(path)) as connection, connection:
        connection.row_factory = sqlite3.Row
        connection.executescript("\n".join(("BEGIN;", RUNTIME_STATE_SCHEMA, reversals)))
        connection.execute(
            "INSERT INTO schema_meta(key, value) VALUES('schema_version', ?)",
            (str(version),),
        )
        yield connection
