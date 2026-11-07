"""Protocol author lifecycle records reuse the original heads and registration journal."""
from __future__ import annotations

import sqlite3
from typing import Any

from ..contracts import canonical_json_hash


def operation_fingerprint(action: str, protocol_id: str, expected_revision: int | None,
                          candidate_id: str | None = None) -> str:
    return canonical_json_hash({"action": action, "protocol_id": protocol_id,
                                "candidate_id": candidate_id, "expected_revision": expected_revision})


def ensure_lifecycle_columns(connection: sqlite3.Connection) -> None:
    heads = {row[1] for row in connection.execute("PRAGMA table_info(heads)")}
    records = {row[1] for row in connection.execute("PRAGMA table_info(registrations)")}
    if "withdrawn" not in heads:
        connection.execute("ALTER TABLE heads ADD COLUMN withdrawn INTEGER NOT NULL DEFAULT 0")
    if "action" not in records:
        connection.execute("ALTER TABLE registrations ADD COLUMN action TEXT NOT NULL DEFAULT 'register'")
    if "fingerprint" not in records:
        connection.execute("ALTER TABLE registrations ADD COLUMN fingerprint TEXT")
    # Old accepted registrations contain the exact successful CAS revision.
    for operation, protocol, candidate, revision in connection.execute(
            "SELECT operation_id, protocol_id, candidate_id, revision FROM registrations WHERE fingerprint IS NULL"):
        connection.execute("UPDATE registrations SET fingerprint=? WHERE operation_id=?",
            (operation_fingerprint("register", protocol, revision - 1 if revision > 1 else None, candidate), operation))


def previous_operation(connection: sqlite3.Connection, operation: str, *, action: str,
                       fingerprint: str) -> tuple[Any, ...] | None:
    row = connection.execute(
        "SELECT registration_id, revision, protocol_id, candidate_id, version, registered_at, action, fingerprint "
        "FROM registrations WHERE operation_id=?", (operation,)).fetchone()
    if row is not None and (row[6] != action or row[7] != fingerprint):
        raise ValueError("The operation identity is already bound to another lifecycle action or CAS input")
    return row
