from core.beichen_hub import AgentConfig


def test_default_agent_window_has_two_thousand_tokens_of_input_slack() -> None:
    config = AgentConfig()

    assert config.max_context_tokens == 256_000
    assert config.reserved_output_tokens == 2_000
    assert (
        config.max_context_tokens - config.reserved_output_tokens == 254_000
    )
