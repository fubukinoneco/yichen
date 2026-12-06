from core.beichen_hub import (
    BeichenHubRuntime,
    HubRuntimeConfig,
    LLMCoreGateway,
    LLMInvocationOutcome,
    RunContext,
    RunDirective,
    RunDirectiveKind,
)
from core.beichen_hub.contracts import new_run_id
from core.llm_core import (
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    Operation,
)


def test_gateway_is_the_only_consumer_of_real_core(config_dir) -> None:
    gateway = LLMCoreGateway(
        hub_config=HubRuntimeConfig(
            llm_event_poll_seconds=0.005,
            llm_invocation_timeout_seconds=2,
        ),
        core_config_dir=config_dir,
    )
    gateway.start()
    try:
        result = gateway.invoke(
            LLMRequest(
                route=LLMRoute(
                    channel_id="local_a",
                    model_id="local_all",
                ),
                operation=Operation.CHAT,
                input=LLMInput(
                    messages=[
                        ChatMessage(
                            role="user",
                            content=[
                                ContentPart(type="text", text="hello")
                            ],
                        )
                    ]
                ),
            ),
            run_id=new_run_id(),
        )
        assert result.outcome == LLMInvocationOutcome.COMPLETED
        assert gateway.health()["pending_invocations"] == 0
        assert gateway.health()["consumer_alive"] is True
    finally:
        gateway.stop()


class CompleteProcessor:
    def process(self, context: RunContext) -> RunDirective:
        del context
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def test_gateway_lifecycle_and_health_are_managed_by_beichen_runtime(
    config_dir,
) -> None:
    hub_config = HubRuntimeConfig(llm_event_poll_seconds=0.005)
    gateway = LLMCoreGateway(
        hub_config=hub_config,
        core_config_dir=config_dir,
    )
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=hub_config,
        components=(gateway,),
    )
    runtime.start()
    try:
        component = runtime.health().component_health["llm_core_gateway"]
        assert component["status"] == "running"
        assert component["consumer_alive"] is True
    finally:
        runtime.stop()
    assert gateway.status.value == "stopped"
