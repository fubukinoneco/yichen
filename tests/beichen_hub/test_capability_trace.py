import json
from types import SimpleNamespace
from typing import Any

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityRegistration,
    CapabilityRegistry,
    ControlMode,
    DiagnosticsCapabilityProvider,
    JsonPersonaStateStore,
    RuntimeStateConfig,
    RuntimeStateService,
    StaticCapabilityProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    XingshiConfig,
    XingshiGraphService,
    work_mode_scope_key,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.xingshi_graph.codec import PayloadCodec

from .runtime_factories import message_event


class SecretEchoHandler:
    def execute(self, arguments, context) -> Any:
        del context
        return {"secret_result": arguments["secret_argument"]}


class _PromptInspectionStub:
    def __init__(self, prompt: str = "CURRENT COMPLETE PROMPT") -> None:
        self.prompt = prompt
        self.calls: list[str] = []

    def inspect_scoped(self, request, **scope) -> str:
        assert request.kind.value == "full"
        assert scope["control_mode"] == ControlMode.PROJECT
        assert scope["current_run_id"] == "run-current"
        self.calls.append(str(scope["invocation_id"]))
        return self.prompt


class _SystemEventAccessStub:
    def __init__(self) -> None:
        self.calls: list[tuple[int, int]] = []

    def latest_system_events(self, *, limit: int, offset: int):
        self.calls.append((limit, offset))
        records = [
            {
                "event_ref": f"beichen-system-event:{index:064x}",
                "event_id": f"event-{index}",
                "name": "context_failure",
                "message": f"diagnostic event {index}",
                "payload_sha256": "a" * 64,
            }
            for index in range(45)
        ]
        return records[offset : offset + limit]

    def read_system_event(self, event_ref: str):
        return {
            "event_ref": event_ref,
            "name": "context_failure",
            "message": "系统日志详情" * 5_000,
            "prompt_sha256": "a" * 64,
            "payload_sha256": "b" * 64,
            "payload_keys": ["message", "prompt_sha256", "run_id"],
            "detail": {
                "artifact_sha256": "c" * 64,
                "reason": "context failure",
            },
        }

    def query_system_events(self, *, limit=20, cursor=None, filters=None, after_event_ref=None):
        offset = int(cursor or 0)
        rows = self.latest_system_events(limit=limit, offset=offset)
        return {"records": rows, "next_cursor": str(offset + len(rows)) if offset + len(rows) < 45 else None,
                "snapshot_end_ref": "beichen-system-event:" + "0" * 64}


def test_cognition_diagnostic_reads_current_prompt_and_system_log(tmp_path) -> None:
    event_access = _SystemEventAccessStub()
    provider = DiagnosticsCapabilityProvider(
        prompt_inspection=_PromptInspectionStub(),  # type: ignore[arg-type]
        trace_repository=SimpleNamespace(),  # type: ignore[arg-type]
        system_event_access=event_access,
        health_provider=lambda: {},
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        capability_reload=lambda: 1,
        prompt_reload=lambda: None,
    )
    registration = next(
        item
        for item in provider.load()
        if item.definition.llm_name == "xingshi_diagnose_context"
    )

    result = registration.handler.execute(
        {"view": "overview"},
        SimpleNamespace(
            control_mode=ControlMode.PROJECT,
            run_id="run-current",
            invocation_id="invocation-current",
        ),
    )

    assert result["scope"] == "current_invocation"
    assert result["view"] == "overview"
    assert result["prompt_read"]["view"] == "prompt"
    assert result["prompt_read"]["offset"] == 0
    assert result["prompt_ref"] == "invocation-current"
    assert result["system_log_read"]["view"] == "system_log"
    assert result["recent_system_logs"][0]["event_ref"].endswith("0" * 64)
    assert "sha256" not in json.dumps(result, ensure_ascii=False).casefold()
    assert event_access.calls == [(4, 0)]

    schema = registration.definition.input_schema
    assert set(schema["properties"]) == {
        "view",
        "offset",
        "prompt_ref",
        "event_ref",
        "cursor", "filters", "after_event_ref",
    }
    assert "sha256" not in json.dumps(schema, ensure_ascii=False).casefold()


def test_cognition_diagnostic_pages_complete_prompt_without_tool_truncation(
    tmp_path,
) -> None:
    complete_prompt = ("完整提示词：" + "甲乙丙丁\n" * 5_000).strip()
    prompt_inspection = _PromptInspectionStub(complete_prompt)
    provider = DiagnosticsCapabilityProvider(
        prompt_inspection=prompt_inspection,  # type: ignore[arg-type]
        trace_repository=SimpleNamespace(),  # type: ignore[arg-type]
        system_event_access=_SystemEventAccessStub(),
        health_provider=lambda: {},
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        capability_reload=lambda: 1,
        prompt_reload=lambda: None,
    )
    registration = next(
        item
        for item in provider.load()
        if item.definition.llm_name == "xingshi_diagnose_context"
    )
    chunks: list[str] = []
    offset = 0
    model_invocation = 0
    while True:
        model_invocation += 1
        result = registration.handler.execute(
            {
                "view": "prompt",
                "prompt_ref": "invocation-current",
                "offset": offset,
            },
            SimpleNamespace(
                control_mode=ControlMode.PROJECT,
                run_id="run-current",
                invocation_id=f"later-invocation-{model_invocation}",
            ),
        )
        assert (
            len(
                json.dumps(
                    result,
                    ensure_ascii=False,
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
            <= 20 * 1024
        )
        assert "sha256" not in json.dumps(result, ensure_ascii=False).casefold()
        chunks.append(result["content"])
        next_offset = result["next_offset"]
        if next_offset is None:
            break
        assert next_offset > offset
        offset = next_offset

    assert "".join(chunks) == complete_prompt
    assert set(prompt_inspection.calls) == {"invocation-current"}


def test_cognition_diagnostic_pages_bounded_system_log_summaries(tmp_path) -> None:
    event_access = _SystemEventAccessStub()
    provider = DiagnosticsCapabilityProvider(
        prompt_inspection=_PromptInspectionStub(),  # type: ignore[arg-type]
        trace_repository=SimpleNamespace(),  # type: ignore[arg-type]
        system_event_access=event_access,
        health_provider=lambda: {},
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        capability_reload=lambda: 1,
        prompt_reload=lambda: None,
    )
    registration = next(
        item
        for item in provider.load()
        if item.definition.llm_name == "xingshi_diagnose_context"
    )

    result = registration.handler.execute(
        {
            "view": "system_log",
            "cursor": "2",
        },
        SimpleNamespace(
            control_mode=ControlMode.PROJECT,
            run_id="run-current",
            invocation_id="invocation-current",
        ),
    )

    assert [item["event_ref"] for item in result["records"]] == [
        f"beichen-system-event:{index:064x}" for index in range(2, 22)
    ]
    assert result["next_cursor"] == "22"
    assert "sha256" not in json.dumps(result, ensure_ascii=False).casefold()
    assert event_access.calls == [(20, 2)]


def test_cognition_diagnostic_pages_one_complete_system_event(tmp_path) -> None:
    provider = DiagnosticsCapabilityProvider(
        prompt_inspection=_PromptInspectionStub(),  # type: ignore[arg-type]
        trace_repository=SimpleNamespace(),  # type: ignore[arg-type]
        system_event_access=_SystemEventAccessStub(),
        health_provider=lambda: {},
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        capability_reload=lambda: 1,
        prompt_reload=lambda: None,
    )
    registration = next(
        item
        for item in provider.load()
        if item.definition.llm_name == "xingshi_diagnose_context"
    )
    context = SimpleNamespace(
        control_mode=ControlMode.PROJECT,
        run_id="run-current",
        invocation_id="invocation-current",
    )

    chunks: list[str] = []
    offset = 0
    while True:
        result = registration.handler.execute(
            {
                "view": "system_event",
                "event_ref": "event-ref-1",
                "offset": offset,
            },
            context,
        )
        assert (
            len(
                json.dumps(
                    result,
                    ensure_ascii=False,
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
            <= 20 * 1024
        )
        assert "sha256" not in json.dumps(result, ensure_ascii=False).casefold()
        chunks.append(result["content"])
        next_offset = result["next_offset"]
        if next_offset is None:
            break
        assert next_offset > offset
        offset = next_offset

    reconstructed = json.loads("".join(chunks))
    assert reconstructed["event_ref"] == "event-ref-1"
    assert reconstructed["name"] == "context_failure"
    assert reconstructed["summary"].startswith("系统日志详情")
    assert set(reconstructed) == {"event_ref", "name", "summary"}


def test_tool_bodies_persist_separately_from_trace_and_public_diagnostics(tmp_path) -> None:
    config = XingshiConfig(data_directory=str(tmp_path / "xingshi"))
    evidence = RuntimeEvidenceService(config=config)
    service = XingshiGraphService(config=config, evidence_service=evidence)
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime_state"))
    )
    evidence.start()
    service.start()
    runtime_state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "test",
                (
                    CapabilityRegistration(
                        definition=CapabilityDefinition(
                            capability_id="test.secret_echo",
                            llm_name="test_secret_echo",
                            description="Echo a secret for trace testing.",
                            input_schema={
                                "type": "object",
                                "properties": {"secret_argument": {"type": "string"}},
                                "required": ["secret_argument"],
                                "additionalProperties": False,
                            },
                            output_schema={
                                "type": "object",
                                "properties": {"secret_result": {"type": "string"}},
                                "required": ["secret_result"],
                                "additionalProperties": False,
                            },
                        ),
                        handler=SecretEchoHandler(),
                    ),
                ),
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=service.recorder,
        repository=runtime_state.tool_executions,
    )
    executor.start()
    event = message_event("capability:trace")
    assert event.execution is not None
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(mode, event.execution.control_mode)
    run_id = new_run_id()
    context = ToolExecutionContext(
        run_id=run_id,
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=work_mode_scope_key(event),
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
        root_event=event,
    )
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="test_secret_echo",
                    arguments={"secret_argument": "trace-only-secret"},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        traces = service.trace_repository.latest_for_run(run_id)
        serialized_trace = str([item.model_dump(mode="json") for item in traces])
        assert {item.payload["execution_id"] for item in traces} == {
            result.execution_id
        }
        assert {item.name for item in traces} == {
            "tool.execution.requested", "tool.execution.succeeded"
        }
        assert "trace-only-secret" not in serialized_trace

        runtime_state.stop()
        runtime_state.start()
        persisted = runtime_state.tool_executions.lookup_by_identity(
            run_id, result.tool_call_id
        )
        assert persisted is not None
        assert persisted.output == {"secret_result": "trace-only-secret"}
        row = runtime_state._database.read_one(
            "SELECT * FROM tool_executions WHERE execution_id = ?",
            (result.execution_id,),
        )
        assert row is not None
        request = PayloadCodec().decode(
            codec=row["request_codec"],
            payload=bytes(row["request_payload"]),
            sha256=row["request_sha256"],
        )
        assert request["arguments"] == {"secret_argument": "trace-only-secret"}
        safe_evidence = runtime_state.tool_executions.project_evidence(
            result.execution_id, ToolEvidenceTier.T0
        )
        assert "trace-only-secret" not in str(safe_evidence.content)
        assert "trace-only-secret" not in str(evidence.system_event_journal.latest())

        assert not (tmp_path / "xingshi" / "memory.sqlite3").exists()
        assert "trace-only-secret" not in str(service.health())
        assert "trace-only-secret" not in str(runtime_state.health())
    finally:
        executor.stop()
        registry.stop()
        service.stop()
        evidence.stop()
        runtime_state.stop()
