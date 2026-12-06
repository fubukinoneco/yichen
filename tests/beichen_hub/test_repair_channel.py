from __future__ import annotations

import json
import shutil
import threading
from pathlib import Path
from types import SimpleNamespace
from typing import Any

from core.beichen_hub.recovery.repair_channel import RepairChannelService
from core.beichen_hub.sidecar import _supervised_reserved_operations
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import EventType, LLMRequest


class _FakeRuntime:
    def __init__(self, config_dir: Path) -> None:
        self.config_store = ConfigStore(config_dir)
        self.channels_config = self.config_store.load_channels()
        self.submitted: list[LLMRequest] = []
        self.fail_next = False

    def full_restart(self) -> None:
        self.channels_config = self.config_store.load_channels()

    def stop(self) -> None:
        return

    def submit(self, request: LLMRequest) -> str:
        self.submitted.append(request)
        return "repair-task"

    def get_event(self, *, timeout: float) -> Any:
        del timeout
        if self.fail_next:
            self.fail_next = False
            return SimpleNamespace(
                task_id="repair-task",
                event_type=EventType.TASK_FAILED,
                data={},
                error=SimpleNamespace(retryable=True),
            )
        return SimpleNamespace(
            task_id="repair-task",
            event_type=EventType.TASK_COMPLETED,
            data={"text": "请先备份并检查该记录。"},
        )


class _Responder:
    def __init__(self) -> None:
        self.events: list[tuple[str, dict[str, object]]] = []
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def event(self, event: str, payload: dict[str, object]) -> bool:
        self.events.append((event, payload))
        return True

    def complete(self, payload: dict[str, object]) -> None:
        self.result = payload

    def fail(self, code: str, *, retryable: bool = False) -> None:
        self.failure = (code, retryable)


def _repair_service(tmp_path: Path) -> RepairChannelService:
    resource_root = tmp_path / "resources"
    source = Path(__file__).resolve().parents[2] / "core" / "llm_core" / "config"
    shutil.copytree(source, resource_root / "core" / "llm_core" / "config")
    repair_root = tmp_path / "repair-shell"
    repair_root.mkdir()
    return RepairChannelService(
        repair_root=repair_root,
        resource_root=resource_root,
        incident_id="incident-repair-01",
    )


def _prepare_fake_runtime(service: RepairChannelService) -> _FakeRuntime:
    service._replace_with_clean_config()
    runtime = _FakeRuntime(service._config_dir)
    service._started = True
    service._runtime = runtime  # type: ignore[assignment]
    return runtime


def _configure_local_route(service: RepairChannelService) -> None:
    service.control(
        {
            "contract": "beichen.repair-channel-control.v1",
            "command": "save",
            "channel": {
                "template_id": "ollama",
                "base_url": "http://127.0.0.1:11434",
                "api_key": "",
                "model_id": "repair-model",
                "provider_model": "repair-model",
            },
        }
    )


def test_repair_config_clears_packaged_secrets_before_validation(
    tmp_path: Path,
) -> None:
    service = _repair_service(tmp_path)
    source_path = service._source_config_dir / "channels.json"
    source = json.loads(source_path.read_text(encoding="utf-8"))
    for channel in source["channels"]:
        channel["enabled"] = True
        channel["api_key"] = "packaged-secret"
        channel["credential_ref"] = "env:PACKAGED_SECRET"
        channel["headers"] = {"Authorization": "packaged-secret"}
    source_path.write_text(json.dumps(source), encoding="utf-8")

    service._replace_with_clean_config()

    isolated = json.loads(
        (service._config_dir / "channels.json").read_text(encoding="utf-8")
    )
    assert isolated["channels"]
    assert all(channel["enabled"] is False for channel in isolated["channels"])
    assert all(channel["api_key"] == "" for channel in isolated["channels"])
    assert all(channel["credential_ref"] == "" for channel in isolated["channels"])
    assert all(channel["headers"] == {} for channel in isolated["channels"])
    runtime = json.loads(
        (service._config_dir / "runtime.json").read_text(encoding="utf-8")
    )
    repair_root = service._repair_root.resolve()
    assert Path(runtime["recovery_snapshot_path"]).resolve() == (
        repair_root / "runtime_state" / "repair_llm_recovery.json"
    )
    assert [
        Path(path).resolve()
        for path in runtime["media"]["allowed_local_roots"]
    ] == [repair_root / "uploads", repair_root / "artifacts"]
    assert Path(runtime["media"]["artifact_dir"]).resolve() == (
        repair_root / "artifacts"
    )
    ConfigStore(service._config_dir).load_all()


def test_repair_channel_save_never_returns_the_api_key(tmp_path: Path) -> None:
    service = _repair_service(tmp_path)
    runtime = _prepare_fake_runtime(service)

    result = service.control(
        {
            "contract": "beichen.repair-channel-control.v1",
            "command": "save",
            "channel": {
                "template_id": "openai",
                "base_url": "https://api.openai.com/v1",
                "api_key": "repair-only-secret",
                "model_id": "repair-model",
                "provider_model": "gpt-repair",
            },
        }
    )

    assert result["saved"] is True
    assert result["conversation_available"] is True
    assert "repair-only-secret" not in json.dumps(result)
    selected = result["selected_route"]
    assert isinstance(selected, dict)
    assert selected["api_key_present"] is True
    assert runtime.channels_config.channels


def test_repair_channel_uses_isolated_harness_and_stable_incident_fields(tmp_path: Path, monkeypatch) -> None:
    from core.beichen_hub.recovery import repair_harness
    captured = {}

    class Harness:
        def __init__(self, **kwargs):
            captured.update(kwargs)
        def start(self):
            captured["started"] = True
        def handle(self, **kwargs):
            captured["input"] = kwargs["payload"]
            result = captured["host_bridge"].request("real-incident-run", "xingshi.backup.reference", {"action": "list"})
            assert result == {"references": []}
            return {"status": "completed", "run_id": "real-incident-run"}
        def snapshot(self):
            return {"run_id": "real-incident-run"}
        def stop(self):
            captured["stopped"] = True

    class Gateway:
        def request(self, **kwargs):
            captured["rpc"] = kwargs
            return {"references": []}

    monkeypatch.setattr(repair_harness, "RepairHarness", Harness)
    service = _repair_service(tmp_path)
    service.bind_host_gateway(Gateway())
    runtime = _prepare_fake_runtime(service)
    _configure_local_route(service)
    (service._repair_root / "incident-context.json").write_text(json.dumps({
        "incident_id": service._incident_id, "diagnostic_code": "xingshi.formal.storage_integrity",
        "component": "xingshi_graph", "logical_path": "formal_memory",
        "absolute_path": "C:\\private\\record", "message": "raw failure secret",
    }), encoding="utf-8")
    responder = _Responder()
    request = SidecarRequest("repair-request-01", "conversation.send", {}, {
        "text": "Check the reference", "session_id": "repair-session-01", "actor_id": "person-01",
        "actor_name": "Owner", "workspace_id": "workspace-01", "activity_context": {},
    }, 4096)
    service.handle(request, responder, threading.Event())
    assert responder.failure is None
    assert responder.result == {"status": "completed", "run_id": "real-incident-run"}
    assert captured["repair_root"] == service._repair_root
    assert captured["rpc"]["parent_request_id"] == request.request_id
    assert captured["input"]["workspace_id"] == "workspace-01"
    prompt = captured["system_prompt"]
    assert "xingshi.formal.storage_integrity" in prompt
    assert "C:\\private" not in prompt and "raw failure secret" not in prompt
    assert runtime.submitted == []
    service.stop()
    assert captured["stopped"] is True


def test_channel_configuration_never_dispatches_unbudgeted_automatic_model(tmp_path: Path) -> None:
    service = _repair_service(tmp_path)
    runtime = _prepare_fake_runtime(service)
    _configure_local_route(service)
    service.control({"contract": "beichen.repair-channel-control.v1", "command": "catalog"})
    assert runtime.submitted == []
    assert service._read_guidance_receipt() is None


def test_old_guidance_receipt_is_passive_history_not_replayed(tmp_path: Path) -> None:
    service = _repair_service(tmp_path)
    runtime = _prepare_fake_runtime(service)
    receipt = {"schema_version": 1, "incident_id": service._incident_id, "binding_id": "a" * 64,
               "route_revision": "b" * 64, "status": "pending", "attempts": 1, "updated_at": "2026-10-16T00:00:00Z"}
    (service._repair_root / "incident-guidance-receipt.json").write_text(json.dumps(receipt), encoding="utf-8")
    _configure_local_route(service)
    assert service._catalog()["automatic_guidance"]["status"] == "pending"
    assert runtime.submitted == []


def test_repair_conversation_bridge_requires_live_rpc_and_restricts_operations(tmp_path: Path) -> None:
    import pytest
    from core.beichen_hub.recovery.repair_channel import RepairChannelError
    service = _repair_service(tmp_path)
    service.bind_host_gateway(object())
    bridge = service._host_bridge
    with pytest.raises(RepairChannelError, match="scope_unavailable"):
        bridge.request("run", "xingshi.backup.reference", {"action": "list"})
    with bridge.conversation("repair-request"):
        with pytest.raises(RepairChannelError, match="scope_unavailable"):
            bridge.request("run", "yichen.tools.invoke", {})


def test_normal_worker_does_not_register_repair_control() -> None:
    controller = SimpleNamespace(
        handle_bootstrap_control=object(),
        handle=object(),
        handle_repair_channel_control=object(),
    )

    reserved, background = _supervised_reserved_operations(
        controller,
        worker_mode="normal",
        repair_control_operation=None,
    )

    assert set(reserved) == {"system.bootstrap_control", "system.health"}
    assert background == {"system.bootstrap_control"}
    assert "system.repair_channel_control" not in reserved

    repair_reserved, repair_background = _supervised_reserved_operations(
        controller,
        worker_mode="repair",
        repair_control_operation="system.repair_channel_control",
    )
    assert "system.repair_channel_control" in repair_reserved
    assert "system.repair_channel_control" in repair_background
