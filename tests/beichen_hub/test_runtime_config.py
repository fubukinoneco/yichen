import json
from pathlib import Path

import pytest

from core.beichen_hub import HubConfigError, HubConfigStore
from core.beichen_hub.runtime_config import (
    BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS,
    HubRuntimeConfig,
)


def test_runtime_config_loads_from_explicit_directory(tmp_path: Path) -> None:
    payload = {
        "schema_version": "1.0",
        "worker_threads": 2,
        "input_queue_size": 20,
        "output_queue_size": 10,
        "coordinator_interval_seconds": 0.01,
        "graceful_shutdown_timeout_seconds": 1,
        "response_publish_timeout_seconds": 0.1,
    }
    (tmp_path / "runtime.json").write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    config = HubConfigStore(tmp_path).load_runtime()
    assert config.worker_threads == 1
    assert config.input_queue_size == 20


def test_runtime_config_rejects_invalid_capacity(tmp_path: Path) -> None:
    (tmp_path / "runtime.json").write_text(
        '{"schema_version":"1.0","worker_threads":0}',
        encoding="utf-8",
    )
    with pytest.raises(HubConfigError):
        HubConfigStore(tmp_path).load_runtime()
def test_llm_invocation_timeout_is_a_hard_beichen_budget() -> None:
    assert (
        HubRuntimeConfig().llm_invocation_timeout_seconds
        == BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS
    )
    with pytest.raises(ValueError):
        HubRuntimeConfig(
            llm_invocation_timeout_seconds=(
                BEICHEN_LLM_INVOCATION_TIMEOUT_MAX_SECONDS + 1
            )
        )
