from core.beichen_hub import (
    CompositeContextProvider,
    InMemoryPromptSnapshotRepository,
    JsonPersonaStateStore,
    PromptCommandParser,
    PromptInspectionKind,
    PromptInspectionService,
    PromptManager,
    PromptModuleId,
    PromptingConfig,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id

from .runtime_factories import message_event


def create_snapshot(tmp_path):
    repository = InMemoryPromptSnapshotRepository()
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(),
        snapshot_repository=repository,
    )
    event = message_event("prompt-inspection:1", text="inspect me")
    assembly = manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    return repository, assembly


def test_prompt_command_parser_is_exact() -> None:
    parser = PromptCommandParser()
    assert parser.parse("查询当前提示词").kind == PromptInspectionKind.FULL
    assert parser.parse("/prompt order").kind == PromptInspectionKind.ORDER
    module = parser.parse("/prompt module framework")
    assert module is not None
    assert module.module_id == PromptModuleId.FRAMEWORK
    assert parser.parse("请帮我查询当前提示词") is None
    assert parser.parse("/prompt module unknown") is None


def test_inspection_reports_module_order_sources_and_full_content(
    tmp_path,
) -> None:
    repository, assembly = create_snapshot(tmp_path)
    service = PromptInspectionService(repository)
    assert service.requires_privileged_caller is True

    order_request = PromptCommandParser().parse("/prompt order")
    assert order_request is not None
    order = service.inspect(order_request)
    assert "0: personality" in order
    assert "sources=runtime:persona_state.personality" in order

    module_request = PromptCommandParser().parse(
        "/prompt module framework"
    )
    assert module_request is not None
    module = service.inspect(
        module_request,
        snapshot_id=assembly.snapshot.snapshot_id,
    )
    assert "enabled=true" in module
    assert "BEGIN BEICHEN MODULE: framework" in module
    assert "content_hash" not in module

    full_request = PromptCommandParser().parse("/prompt current")
    assert full_request is not None
    full = service.inspect(
        full_request,
        invocation_id=assembly.snapshot.invocation_id,
    )
    assert assembly.snapshot.snapshot_id in full
    assert "inspect me" in full
    assert "FINAL MESSAGES" in full
    assert "content_hash" not in full
