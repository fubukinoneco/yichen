from __future__ import annotations

from ..errors import (
    HUB_STATE_DATABASE_FAILED,
    HUB_STATE_SCHEMA_UNSUPPORTED,
)
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .config import RuntimeStateConfig
from .schema import (
    RUNTIME_STATE_MIGRATIONS,
    RUNTIME_STATE_SCHEMA,
    RUNTIME_STATE_SCHEMA_VERSION,
    validate_runtime_state_schema,
)


def create_runtime_state_database(
    config: RuntimeStateConfig,
) -> SQLiteDatabase:
    from .config import RuntimeStateConfigStore

    return SQLiteDatabase(
        RuntimeStateConfigStore.database_path(config),
        schema_name="runtime_state",
        supported_schema_version=RUNTIME_STATE_SCHEMA_VERSION,
        schema_sql=RUNTIME_STATE_SCHEMA,
        busy_timeout_ms=config.busy_timeout_ms,
        database_failed_code=HUB_STATE_DATABASE_FAILED,
        schema_unsupported_code=HUB_STATE_SCHEMA_UNSUPPORTED,
        migrations=RUNTIME_STATE_MIGRATIONS,
        schema_validator=validate_runtime_state_schema,
    )
