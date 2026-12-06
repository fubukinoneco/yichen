import json

import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    PromptConfigError,
    PromptConfigStore,
    PromptModuleId,
    PromptingConfig,
)


def test_prompt_config_requires_every_module_exactly_once() -> None:
    config = PromptingConfig()
    assert set(config.module_order) == set(PromptModuleId) - {
        PromptModuleId.CAPABILITY_REGISTRY
    }

    with pytest.raises(ValidationError, match="exactly once"):
        PromptingConfig(
            module_order=[
                PromptModuleId.PERSONALITY,
                PromptModuleId.FRAMEWORK,
            ]
        )


def test_prompt_config_store_rejects_unknown_fields(tmp_path) -> None:
    payload = PromptingConfig().model_dump(mode="json")
    payload["unknown"] = True
    (tmp_path / "prompting.json").write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    with pytest.raises(PromptConfigError):
        PromptConfigStore(tmp_path).load()


def test_prompt_config_accepts_legacy_registry_entry_without_rendering_it() -> None:
    legacy_order = list(reversed(list(PromptModuleId)))
    config = PromptingConfig(module_order=legacy_order)
    assert config.module_order == [
        module for module in legacy_order
        if module != PromptModuleId.CAPABILITY_REGISTRY
    ]
