from __future__ import annotations

import hashlib
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    ControlMode,
    EngineeringCapabilityProvider,
    EngineeringConfig,
    JsonPersonaStateStore,
    RuntimeStateConfig,
    RuntimeStateService,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    XingshiConfig,
    XingshiGraphService,
    work_mode_scope_key,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.capabilities.engineering.filesystem import (
    EngineeringFileService,
)
from core.beichen_hub.capabilities.engineering.scope import (
    EngineeringScopeResolver,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.errors import (
    HUB_ENGINEERING_FILE_EXISTS,
    HUB_ENGINEERING_HASH_MISMATCH,
    HUB_ENGINEERING_REPLACEMENT_MISMATCH,
    HUB_ENGINEERING_WRITE_CONFIRMATION_REQUIRED,
    HubRuntimeError,
)

from .runtime_factories import message_event
from .test_capability_executor import RecordingRecorder
from .tool_approval_fixture import PreReviewedApprovals


def _service(tmp_path):
    project = tmp_path / "project"
    project.mkdir()
    config = EngineeringConfig()
    resolver = EngineeringScopeResolver(
        config,
        project_root=project,
        workspace_root=(project / "runtime_state" / "beichen_hub" / "workspace"),
    )
    return project, EngineeringFileService(resolver, config)


def test_native_borrowed_text_fallback_does_not_grant_write_or_replace_existing_read(tmp_path, monkeypatch):
    project, service = _service(tmp_path)
    (project / "already-granted.txt").write_bytes(b"existing\n")
    selected = str(tmp_path / "outside" / "selected.txt")
    sibling = str(tmp_path / "outside" / "sibling.txt")
    reads = []

    def unavailable(*args, **kwargs):
        raise HubRuntimeError("HUB-ENGINEERING-ROOT-ACCESS-REQUIRED", "No ordinary directory grant")

    def native_read(context, path, start, maximum, limit):
        reads.append((context, path, start, maximum, limit))
        return {"path": path, "content": "selected\n"} if path == selected else None

    access = service.resolver.directory_access
    monkeypatch.setattr(access, "resolve", unavailable)
    access.bind_native_attachment_reader(native_read)
    context = SimpleNamespace(is_cancelled=lambda: False)
    with service.resolver.operation(context):
        assert service.read_text(path="already-granted.txt", start_line=1, max_lines=1,
                                 control_mode=ControlMode.PROJECT)["content"] == "existing\n"
        assert not reads
        assert service.read_text(path=selected, start_line=1, max_lines=1,
                                 control_mode=ControlMode.PROJECT)["content"] == "selected\n"
        assert len(reads) == 1
        with pytest.raises(HubRuntimeError, match="No ordinary directory grant"):
            service.write_text(path=selected, content="unauthorized", expected_sha256=None,
                               create_parents=False, control_mode=ControlMode.PROJECT)
        assert len(reads) == 1
        with pytest.raises(HubRuntimeError, match="No ordinary directory grant"):
            service.read_text(path=sibling, start_line=1, max_lines=1, control_mode=ControlMode.PROJECT)
        assert [read[1] for read in reads] == [selected, sibling]


def test_atomic_write_requires_hash_for_existing_file(tmp_path) -> None:
    project, service = _service(tmp_path)
    created = service.write_text(
        path="notes.txt",
        content="first\n",
        expected_sha256=None,
        create_parents=False,
        control_mode=ControlMode.PROJECT,
    )
    assert created["created"] is True
    assert (project / "notes.txt").read_text(encoding="utf-8") == "first\n"

    with pytest.raises(HubRuntimeError) as captured:
        service.write_text(
            path="notes.txt",
            content="second\n",
            expected_sha256=None,
            create_parents=False,
            control_mode=ControlMode.PROJECT,
        )
    assert captured.value.code == HUB_ENGINEERING_FILE_EXISTS

    overwritten = service.write_text(
        path="notes.txt",
        content="second\n",
        expected_sha256=str(created["sha256"]),
        create_parents=False,
        control_mode=ControlMode.PROJECT,
    )
    assert overwritten["created"] is False
    assert (project / "notes.txt").read_text(encoding="utf-8") == "second\n"


def test_read_and_replace_use_exact_sha_and_counts(tmp_path) -> None:
    project, service = _service(tmp_path)
    path = project / "sample.txt"
    path.write_text("alpha alpha\nbeta\n", encoding="utf-8")
    read = service.read_text(
        path="sample.txt",
        start_line=1,
        max_lines=10,
        control_mode=ControlMode.PROJECT,
    )
    assert read["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
    original = path.read_text(encoding="utf-8")

    with pytest.raises(HubRuntimeError) as captured:
        service.replace_text(
            path="sample.txt",
            expected_sha256=str(read["sha256"]),
            replacements=[{"old": "alpha", "new": "x", "expected_count": 1}],
            control_mode=ControlMode.PROJECT,
        )
    assert captured.value.code == HUB_ENGINEERING_REPLACEMENT_MISMATCH
    assert path.read_text(encoding="utf-8") == original

    replaced = service.replace_text(
        path="sample.txt",
        expected_sha256=str(read["sha256"]),
        replacements=[{"old": "alpha", "new": "x", "expected_count": 2}],
        control_mode=ControlMode.PROJECT,
    )
    assert path.read_text(encoding="utf-8") == "x x\nbeta\n"
    assert replaced["replacements"][0]["count"] == 2

    with pytest.raises(HubRuntimeError) as captured:
        service.write_text(
            path="sample.txt",
            content="stale",
            expected_sha256=str(read["sha256"]),
            create_parents=False,
            control_mode=ControlMode.PROJECT,
        )
    assert captured.value.code == HUB_ENGINEERING_HASH_MISMATCH


def test_engineering_model_tools_keep_file_hashes_inside_host(tmp_path) -> None:
    project = tmp_path / "project"
    project.mkdir()
    path = project / "notes.txt"
    path.write_bytes(b"alpha alpha\n")
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(),
        project_root=str(project),
        workspace_root=str(project / "runtime_state" / "beichen_hub" / "workspace"),
    )
    registrations = {
        item.definition.llm_name: item for item in provider.load()
    }
    context = SimpleNamespace(control_mode=ControlMode.PROJECT)

    for name in (
        "engineering_fs_read_text",
        "engineering_fs_write_text",
        "engineering_fs_replace_text",
    ):
        definition = registrations[name].definition
        assert "sha256" not in definition.description.casefold()
        assert "sha256" not in str(definition.input_schema).casefold()

    read = registrations["engineering_fs_read_text"].handler.execute(
        {"path": "notes.txt"}, context
    )
    assert read["content"] == "alpha alpha\n"
    assert "sha256" not in read

    written = registrations["engineering_fs_write_text"].handler.execute(
        {"path": "notes.txt", "content": "beta beta\n"}, context
    )
    assert written["created"] is False
    assert "sha256" not in written

    replaced = registrations["engineering_fs_replace_text"].handler.execute(
        {
            "path": "notes.txt",
            "replacements": [
                {"old": "beta", "new": "gamma", "expected_count": 2}
            ],
        },
        context,
    )
    assert replaced["replacements"][0]["count"] == 2
    assert "sha256" not in replaced
    assert path.read_text(encoding="utf-8") == "gamma gamma\n"


def test_model_read_page_does_not_hash_the_file_but_direct_read_still_does(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    data = b"first\r\n" + b"more text\r\n" * 250000
    (project / "page.txt").write_bytes(data)
    provider = EngineeringCapabilityProvider(config=EngineeringConfig(), project_root=str(project))
    registration = next(
        item for item in provider.load() if item.definition.llm_name == "engineering_fs_read_text"
    )
    hashed_sizes = []
    original = provider.files._sha256

    def record_hash(path):
        hashed_sizes.append(path.stat().st_size)
        return original(path)

    monkeypatch.setattr(provider.files, "_sha256", record_hash)
    arguments = {"path": "page.txt", "start_line": 1, "max_lines": 1}
    page = registration.handler.execute(arguments, SimpleNamespace(control_mode=ControlMode.PROJECT))
    assert page["content"] == "first\r\n"
    assert page["next_start_line"] == 2
    assert "sha256" not in page
    assert hashed_sizes == []

    direct = provider.files.read_text(**arguments, control_mode=ControlMode.PROJECT)
    assert direct == {**page, "sha256": hashlib.sha256(data).hexdigest()}
    assert hashed_sizes == [len(data)]


def test_sensitive_project_write_requires_confirmation(tmp_path) -> None:
    project = tmp_path / "project"
    project.mkdir()
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(),
        project_root=str(project),
        workspace_root=str(project / "runtime_state" / "beichen_hub" / "workspace"),
    )
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(provider,),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    event = message_event("engineering:sensitive")
    assert event.execution is not None
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(mode, ControlMode.PROJECT)
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=ControlMode.PROJECT,
        work_mode=mode,
        work_mode_scope_key=work_mode_scope_key(event),
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        cancellation_check=lambda: False,
        root_event=event,
    )
    executor = CapabilityExecutor(
        registry=registry,
        recorder=RecordingRecorder(),
        approval_reviews=PreReviewedApprovals(),
    )
    executor.start()
    try:
        result = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="engineering_fs_write_text",
                    arguments={
                        "path": "core/llm_core/config/channels.json",
                        "content": "{}",
                        "create_parents": True,
                    },
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED
        assert result.error_code == (HUB_ENGINEERING_WRITE_CONFIRMATION_REQUIRED)
        assert not (project / "core" / "llm_core" / "config" / "channels.json").exists()
    finally:
        executor.stop()
        registry.stop()


def test_sensitive_read_body_persists_without_trace_or_diagnostic_copy(tmp_path) -> None:
    project = tmp_path / "project"
    channels = project / "core" / "llm_core" / "config" / "channels.json"
    channels.parent.mkdir(parents=True)
    channels.write_text(
        '{"api_key":"trace-only-api-key"}',
        encoding="utf-8",
    )
    config = XingshiConfig(data_directory=str(tmp_path / "xingshi"))
    evidence = RuntimeEvidenceService(config=config)
    service = XingshiGraphService(config=config, evidence_service=evidence)
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime_state"))
    )
    evidence.start()
    service.start()
    runtime_state.start()
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(),
        project_root=str(project),
        workspace_root=str(project / "runtime_state" / "beichen_hub" / "workspace"),
    )
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(provider,),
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
    event = message_event("engineering:sensitive-read")
    assert event.execution is not None
    mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(mode, ControlMode.PROJECT)
    run_id = new_run_id()
    context = ToolExecutionContext(
        run_id=run_id,
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=ControlMode.PROJECT,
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
                    tool_name="engineering_fs_read_text",
                    arguments={"path": "core/llm_core/config/channels.json"},
                )
            ],
            catalog=catalog,
            context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        traces = service.trace_repository.latest_for_run(run_id)
        serialized = str([item.model_dump(mode="json") for item in traces])
        assert {item.payload["execution_id"] for item in traces} == {
            result.execution_id
        }
        assert {item.name for item in traces} == {
            "tool.execution.requested", "tool.execution.succeeded"
        }
        assert "trace-only-api-key" not in serialized
        runtime_state.stop()
        runtime_state.start()
        persisted = runtime_state.tool_executions.lookup_by_identity(
            run_id, result.tool_call_id
        )
        assert persisted is not None
        assert persisted.output == result.output
        assert "trace-only-api-key" in str(persisted.output)
        diagnostic = runtime_state.tool_executions.project_evidence(
            result.execution_id, ToolEvidenceTier.T3
        )
        assert "trace-only-api-key" not in str(diagnostic.content)
        assert "trace-only-api-key" not in str(evidence.system_event_journal.latest())
        assert not (tmp_path / "xingshi" / "memory.sqlite3").exists()
        assert "trace-only-api-key" not in str(service.health())
        assert "trace-only-api-key" not in str(runtime_state.health())
    finally:
        executor.stop()
        registry.stop()
        service.stop()
        evidence.stop()
        runtime_state.stop()
