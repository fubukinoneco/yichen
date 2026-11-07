from __future__ import annotations

import pytest

import core.yichen_llm_workbench.v2.tools.web as web_tools_module
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    ToolGatewayDormantError,
)
from core.yichen_llm_workbench.v2.tools.web import (
    create_managed_web_runtime_composition,
)


def test_legacy_public_web_production_composer_is_dormant() -> None:
    with pytest.raises(
        ToolGatewayDormantError,
        match="exact canonical B05-B07 production composer",
    ):
        create_managed_web_runtime_composition(
            management_root=object(),
            execution_id="01KERNELLEGACYWEB0000000000",
            search_service=object(),  # type: ignore[arg-type]
            open_service=object(),  # type: ignore[arg-type]
        )


def test_raw_caller_cannot_issue_a_b12_production_root() -> None:
    with pytest.raises(
        ToolGatewayDormantError,
        match="exact canonical B05-B07 production composer",
    ):
        web_tools_module._create_web_runtime_production_root(
            kernel=object(),
            credential_store=object(),
            control_settings=object(),
        )
