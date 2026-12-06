import pytest
from pydantic import ValidationError

from core.beichen_hub import AgentConfig


def test_agent_round_limits_accept_unlimited_but_reject_zero() -> None:
    config = AgentConfig(
        max_model_invocations=-1,
        max_tool_calls=-1,
    )
    assert config.max_model_invocations == -1
    assert config.max_tool_calls == -1

    with pytest.raises(ValidationError):
        AgentConfig(max_model_invocations=0)

    with pytest.raises(ValidationError):
        AgentConfig(max_tool_calls=0)
