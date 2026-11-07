from core.beichen_hub import AgentConfig


def test_default_agent_window_reserves_two_thousand_tokens_for_output() -> None:
    config = AgentConfig()

    assert config.max_context_tokens == 128_000
    assert config.reserved_output_tokens == 2_000
    assert (
        config.max_context_tokens - config.reserved_output_tokens == 126_000
    )
