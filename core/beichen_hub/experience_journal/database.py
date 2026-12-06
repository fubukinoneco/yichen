from __future__ import annotations

import sqlite3
from dataclasses import dataclass
from pathlib import Path

from ..errors import HubRuntimeError
from ..xingshi_graph.sqlite_database import SQLiteDatabase, sqlite_file_uri
from .config import ExperienceJournalConfig, ExperienceJournalConfigStore
from .errors import (
    HUB_EXPERIENCE_DATABASE_FAILED,
    HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
    HUB_EXPERIENCE_INTEGRITY_FAILED,
    HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
)
from .schema import (
    EXPERIENCE_JOURNAL_DATABASE_IDENTITY,
    EXPERIENCE_JOURNAL_MIGRATIONS,
    EXPERIENCE_JOURNAL_SCHEMA,
    EXPERIENCE_JOURNAL_SCHEMA_VERSION,
)


_EXPECTED_TABLES = {
    "experience_conflict_audits",
    "experience_correlations",
    "experience_entries",
    "experience_payload_parts",
    "journal_meta",
    "schema_meta",
    "sqlite_sequence",
}


@dataclass(frozen=True, slots=True)
class ExperienceDatabasePreflight:
    database_was_new: bool


def create_experience_journal_database(
    config: ExperienceJournalConfig,
) -> SQLiteDatabase:
    return SQLiteDatabase(
        ExperienceJournalConfigStore.database_path(config),
        schema_name="experience_journal",
        supported_schema_version=EXPERIENCE_JOURNAL_SCHEMA_VERSION,
        schema_sql=EXPERIENCE_JOURNAL_SCHEMA,
        busy_timeout_ms=config.busy_timeout_ms,
        database_failed_code=HUB_EXPERIENCE_DATABASE_FAILED,
        schema_unsupported_code=HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
        migrations=EXPERIENCE_JOURNAL_MIGRATIONS,
    )


def preflight_experience_journal_database(
    path: str | Path,
    *,
    busy_timeout_ms: int,
) -> ExperienceDatabasePreflight:
    database_path = Path(path).resolve()
    if not database_path.exists() or database_path.stat().st_size == 0:
        return ExperienceDatabasePreflight(database_was_new=True)

    connection: sqlite3.Connection | None = None
    try:
        connection = sqlite3.connect(
            f"{sqlite_file_uri(database_path)}?mode=ro",
            uri=True,
            timeout=busy_timeout_ms / 1000,
            isolation_level=None,
        )
        connection.row_factory = sqlite3.Row
        connection.execute(f"PRAGMA busy_timeout = {busy_timeout_ms}")
        quick = connection.execute("PRAGMA quick_check").fetchall()
        if len(quick) != 1 or str(quick[0][0]).strip().casefold() != "ok":
            raise HubRuntimeError(
                HUB_EXPERIENCE_INTEGRITY_FAILED,
                "The experience journal preflight quick check failed.",
            )
        tables = {
            str(row["name"])
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            ).fetchall()
        }
        if "schema_meta" not in tables:
            raise HubRuntimeError(
                HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                "The configured database is not an experience journal.",
            )
        version_row = connection.execute(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        ).fetchone()
        if version_row is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                "The configured database has no experience schema version.",
            )
        version = int(version_row["value"])
        if version > EXPERIENCE_JOURNAL_SCHEMA_VERSION:
            raise HubRuntimeError(
                HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
                "The experience journal schema is newer than this runtime.",
            )
        identity_row = (
            connection.execute(
                """
                SELECT value FROM journal_meta
                WHERE key = 'database_identity'
                """
            ).fetchone()
            if "journal_meta" in tables
            else None
        )
        if identity_row is not None:
            if str(identity_row["value"]) != EXPERIENCE_JOURNAL_DATABASE_IDENTITY:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                    "The configured database identity does not match M01.",
                )
            return ExperienceDatabasePreflight(database_was_new=False)

        unexpected = tables - _EXPECTED_TABLES
        if unexpected or not _empty_unidentified_journal(connection, tables):
            raise HubRuntimeError(
                HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                "The configured database is not an experience journal.",
                details={"unexpected_tables": sorted(unexpected)},
            )
        return ExperienceDatabasePreflight(database_was_new=True)
    except HubRuntimeError:
        raise
    except (OSError, ValueError, sqlite3.DatabaseError) as exc:
        raise HubRuntimeError(
            HUB_EXPERIENCE_INTEGRITY_FAILED,
            "The experience journal could not pass read-only preflight.",
        ) from exc
    finally:
        if connection is not None:
            connection.close()


def _empty_unidentified_journal(
    connection: sqlite3.Connection,
    tables: set[str],
) -> bool:
    required = {
        "experience_conflict_audits",
        "experience_correlations",
        "experience_entries",
        "journal_meta",
        "schema_meta",
    }
    if not required.issubset(tables):
        return False
    for table in (
        "experience_entries",
        "experience_correlations",
        "experience_conflict_audits",
        "journal_meta",
    ):
        row = connection.execute(f"SELECT 1 FROM {table} LIMIT 1").fetchone()
        if row is not None:
            return False
    return True
