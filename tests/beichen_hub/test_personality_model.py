from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path
from threading import Event
from types import SimpleNamespace
from typing import Any
from unittest.mock import Mock

import pytest
from pydantic import ValidationError

from core.beichen_hub.model_roles import ModelRoleSettings
import core.beichen_hub.personality_model as personality_model_module
from core.beichen_hub.personality_model import (
    CapacityProbeStatus,
    ConcurrencyOutcomeKind,
    PersonalityModelBinding,
    PersonalityModelControlService,
    PersonalityModelReadFailure,
    PersonalityModelReadStatus,
    PersonalityModelState,
    PersonalityModelTransition,
    SwitchFailure,
    SwitchFailureStage,
    SwitchOutcomeKind,
    personality_model_configuration_fingerprint,
)


FIXED_TIME = datetime(2026, 8, 25, 10, 30, tzinfo=timezone.utc)


class RecordingProbe:
    def __init__(self, *results: object) -> None:
        self.results = list(results)
        self.calls: list[PersonalityModelBinding] = []

    def probe(self, binding: PersonalityModelBinding) -> int:
        self.calls.append(binding)
        if not self.results:
            raise AssertionError("unexpected capacity probe")
        result = self.results.pop(0)
        if isinstance(result, Exception):
            raise result
        return result  # type: ignore[return-value]


class RecordingBarrier:
    def __init__(self, path: Path, *, fail_on: str | None = None) -> None:
        self.path = path
        self.fail_on = fail_on
        self.events: list[tuple[str, str | None]] = []
        self.failures: list[SwitchFailure] = []

    def prepare(self, transition: PersonalityModelTransition) -> None:
        self._record("prepare")
        self._maybe_fail("prepare")

    def drain(self, transition: PersonalityModelTransition) -> None:
        self._record("drain")
        self._maybe_fail("drain")

    def commit(self, transition: PersonalityModelTransition) -> None:
        self._record("commit")
        self._maybe_fail("commit")

    def abort(
        self,
        transition: PersonalityModelTransition,
        failure: SwitchFailure,
    ) -> None:
        self.failures.append(failure)
        self._record(f"abort:{failure.stage.value}")

    def _record(self, event: str) -> None:
        visible_model: str | None = None
        if self.path.is_file():
            visible_model = json.loads(self.path.read_text(encoding="utf-8"))[
                "binding"
            ]["model_id"]
        self.events.append((event, visible_model))

    def _maybe_fail(self, event: str) -> None:
        if self.fail_on == event:
            raise RuntimeError(f"forced {event} failure")


def binding(model_id: str, *, channel_id: str = "chat-primary") -> PersonalityModelBinding:
    return PersonalityModelBinding(channel_id=channel_id, model_id=model_id)


def service_for(
    path: Path,
    *,
    probe: RecordingProbe | None = None,
    barrier: RecordingBarrier | None = None,
    routes: list[dict[str, Any]] | None = None,
) -> tuple[PersonalityModelControlService, RecordingProbe, RecordingBarrier]:
    selected_probe = probe or RecordingProbe()
    selected_barrier = barrier or RecordingBarrier(path)
    return (
        PersonalityModelControlService(
            path,
            capacity_probe=selected_probe,
            switch_barrier=selected_barrier,
            clock=lambda: FIXED_TIME,
            route_provider=(lambda: routes) if routes is not None else None,
        ),
        selected_probe,
        selected_barrier,
    )


def chat_route(model_id: str) -> dict[str, Any]:
    return {
        "channel_id": "chat-primary",
        "model_id": model_id,
        "enabled": True,
        "selectable": True,
        "operations": ["chat"],
    }


def test_first_setup_is_explicit_and_persists_exactly_one_binding(tmp_path: Path) -> None:
    path = tmp_path / "personality-model.json"
    service, probe, barrier = service_for(path)

    missing = service.snapshot()
    assert missing.status == PersonalityModelReadStatus.MISSING
    assert missing.failure_reason == PersonalityModelReadFailure.FILE_MISSING
    assert missing.state is None
    assert missing.revision is None
    assert missing.expected_revision == 0
    assert not path.exists()

    outcome = service.switch_model(binding("personality-a"), expected_revision=0)

    assert outcome.kind == SwitchOutcomeKind.ACTIVATED
    assert outcome.snapshot.state is not None
    assert outcome.snapshot.state.revision == 1
    assert outcome.snapshot.expected_revision == 1
    assert outcome.snapshot.state.generation == 1
    assert outcome.snapshot.state.user_max_concurrency == 1
    assert outcome.snapshot.state.effective_capacity == 1
    assert outcome.snapshot.state.capacity_probe.status == CapacityProbeStatus.NOT_REQUIRED
    assert probe.calls == []
    assert barrier.events == [
        ("prepare", None),
        ("drain", None),
        ("commit", "personality-a"),
    ]

    payload = json.loads(path.read_text(encoding="utf-8"))
    assert payload["schema_version"] == "1.0"
    assert payload["binding"] == {
        "channel_id": "chat-primary",
        "model_id": "personality-a",
    }
    assert "fallback" not in path.read_text(encoding="utf-8").lower()


def test_role_settings_can_save_initial_binding_with_projected_concurrency(tmp_path: Path) -> None:
    service, _, _ = service_for(tmp_path / "personality-model.json")
    routes = [
        {"channel_id": "chat-primary", "model_id": model, "enabled": True,
         "selectable": True, "operations": ["chat"]}
        for model in ("personality-a", "personality-b")
    ]
    settings = ModelRoleSettings(tmp_path / "roles.json", lambda: routes)
    settings.bind_personality_model(service)
    initial = settings.get()["personality_model"]
    assert initial["revision"] == 0
    assert initial["user_max_concurrency"] == 1
    request = {
        "roles": {"primary_chat": {"enabled": True, **binding("personality-a").model_dump()}},
        "personality_model_expected_revision": initial["revision"],
        "personality_model_max_concurrency": initial["user_max_concurrency"],
    }
    saved = settings.update_with_activation(request, lambda _: None)
    assert saved["personality_model"]["revision"] == 1
    assert saved["personality_model"]["user_max_concurrency"] == 1
    assert saved["roles"]["primary_chat"]["model_id"] == "personality-a"
    with pytest.raises(ValueError, match="changed; reload"):
        settings.update_with_activation(request, lambda _: None)
    request["roles"]["primary_chat"]["model_id"] = "personality-b"
    with pytest.raises(ValueError, match="revision_conflict"):
        settings.update_with_activation(request, lambda _: None)
    assert service.read().binding == binding("personality-a")


@pytest.mark.parametrize("repair", ["disable", "rebind"])
def test_specialist_save_does_not_silently_redirect_images(tmp_path: Path, repair: str) -> None:
    from core.beichen_hub.native_frontend import NativeFrontendSettingsStore

    path = tmp_path / "roles.json"
    routes = [chat_route("main"), {**chat_route("secondary"), "operations": ["image_understanding", "embedding"]}]
    service, _, _ = service_for(tmp_path / "personality.json", routes=routes)
    service.switch_model(binding("main"), expected_revision=0)
    settings = ModelRoleSettings(path, lambda: routes)
    settings.bind_personality_model(service)
    ui = NativeFrontendSettingsStore(path, lambda: routes, lambda _: pytest.fail("unexpected activation"), settings)
    missing = {"channel_id": "retired", "model_id": "old", "enabled": True}
    path.write_text(json.dumps({"roles": {"vision": missing}}), encoding="utf-8")
    assert ui.get()["vision_binding_problem"] == "binding_unavailable"
    valid = {"enabled": True, **binding("secondary").model_dump()}
    assert ui.update_roles({"embedding": valid})["vision_binding_problem"] == "binding_unavailable"
    assert json.loads(path.read_text(encoding="utf-8"))["roles"]["vision"] == missing
    assert settings.get(for_chat_images=True)["roles"]["vision"] == {"enabled": True}

    selected = None if repair == "disable" else valid
    assert "vision_binding_problem" not in ui.update_roles({"vision": selected})
    restarted = ModelRoleSettings(path, lambda: routes)
    assert restarted.get(for_chat_images=True)["roles"]["vision"] == selected
    assert service.read().binding == binding("main")


@pytest.mark.parametrize("failure", ["corrupt", "unreadable", "disappeared", "rollback"])
def test_unhealthy_state_never_projects_initial_write_revision(tmp_path: Path, failure: str) -> None:
    path = tmp_path / "personality-model.json"
    service, _, _ = service_for(
        path,
        routes=[chat_route(f"personality-{suffix}") for suffix in ("a", "b", "c")],
    )
    if failure in {"disappeared", "rollback"}:
        assert service.switch_model(binding("personality-a"), expected_revision=0).activated
        if failure == "rollback":
            old = path.read_bytes()
            assert service.switch_model(binding("personality-b"), expected_revision=1).activated
            path.write_bytes(old)
        else:
            path.unlink()
    elif failure == "unreadable":
        path.mkdir()
    else:
        path.write_text("{invalid", encoding="utf-8")
    assert service.read().expected_revision is None
    refused = service.switch_model(binding("personality-c"), expected_revision=0)
    assert not refused.activated


@pytest.mark.parametrize("removal", ["route", "chat_operation"])
def test_removed_route_preserves_state_and_rebinds_through_cas_and_barrier(
    tmp_path: Path,
    removal: str,
) -> None:
    path = tmp_path / "personality-model.json"
    routes = [chat_route("personality-a"), chat_route("personality-b")]
    service, probe, barrier = service_for(path, routes=routes)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    original = path.read_bytes()
    original_payload = json.loads(original)
    barrier.events.clear()
    if removal == "route":
        routes.pop(0)
    else:
        routes[0]["operations"] = ["embedding"]

    unavailable = service.read()
    assert unavailable.status == PersonalityModelReadStatus.UNAVAILABLE
    assert unavailable.failure_reason == PersonalityModelReadFailure.ROUTE_UNAVAILABLE
    assert unavailable.state is not None
    assert unavailable.state.binding == binding("personality-a")
    assert unavailable.revision == unavailable.expected_revision == 1
    assert unavailable.state.generation == 1
    assert unavailable.binding is None
    assert unavailable.effective_capacity is None
    assert unavailable.route_selectable is False
    assert path.read_bytes() == original

    concurrency = service.set_user_max_concurrency(1, expected_revision=1)
    assert concurrency.kind == ConcurrencyOutcomeKind.STATE_UNAVAILABLE
    invalid_target = service.switch_model(binding("personality-a"), expected_revision=1)
    assert invalid_target.kind == SwitchOutcomeKind.STATE_UNAVAILABLE
    stale = service.switch_model(binding("personality-b"), expected_revision=0)
    assert stale.kind == SwitchOutcomeKind.REVISION_CONFLICT
    assert stale.actual_revision == 1
    assert barrier.events == []
    assert path.read_bytes() == original

    switched = service.switch_model(binding("personality-b"), expected_revision=1)
    assert switched.kind == SwitchOutcomeKind.ACTIVATED
    assert switched.snapshot.status == PersonalityModelReadStatus.READY
    assert switched.snapshot.binding == binding("personality-b")
    assert switched.snapshot.state is not None
    assert switched.snapshot.state.revision == 2
    assert switched.snapshot.state.generation == 2
    assert switched.snapshot.route_selectable is True
    assert barrier.events == [
        ("prepare", "personality-a"),
        ("drain", "personality-a"),
        ("commit", "personality-b"),
    ]
    assert probe.calls == []
    saved = json.loads(path.read_bytes())
    assert saved["schema_version"] == "1.0"
    assert set(saved) == set(original_payload)
    assert "route_selectable" not in saved


def test_recreated_same_route_resolves_without_rewriting_the_configured_reference(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    routes = [chat_route("personality-a")]
    service, probe, barrier = service_for(path, routes=routes)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    original = path.read_bytes()
    barrier.events.clear()
    routes.clear()
    assert service.read().status == PersonalityModelReadStatus.UNAVAILABLE
    restarted, _, _ = service_for(path, routes=routes)
    assert restarted.snapshot().status == PersonalityModelReadStatus.UNAVAILABLE

    routes.append(chat_route("personality-a"))
    resolved = service.read()
    assert resolved.status == PersonalityModelReadStatus.READY
    assert resolved.binding == binding("personality-a")
    assert resolved.state is not None
    assert resolved.state.revision == resolved.state.generation == 1
    assert path.read_bytes() == original
    assert probe.calls == barrier.events == []


def test_role_management_reuses_owner_route_projection_without_legacy_fallback(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Any,
) -> None:
    routes = [chat_route("personality-a"), chat_route("personality-b")]
    service, _, _ = service_for(tmp_path / "personality-model.json", routes=routes)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    legacy = tmp_path / "roles.json"
    legacy.write_text(json.dumps({"roles": {"primary_chat": {
        "enabled": True, **binding("personality-b").model_dump(),
    }}}), encoding="utf-8")
    counts = dict(catalog=0, owner_read=0, disk_read=0, owner_route=0, primary_validation=0)

    def catalog() -> list[dict[str, Any]]:
        counts["catalog"] += 1
        return routes

    settings = ModelRoleSettings(legacy, catalog)
    settings.bind_personality_model(service)
    original_read = service.read
    original_disk_read = service._read_from_disk
    original_owner_route = service._find_binding_route
    original_validation = settings._validate_binding

    def owner_read(**kwargs: Any) -> Any:
        counts["owner_read"] += 1
        return original_read(**kwargs)

    def disk_read() -> Any:
        counts["disk_read"] += 1
        return original_disk_read()

    def owner_route(*args: Any) -> Any:
        counts["owner_route"] += 1
        return original_owner_route(*args)

    def validate(role: str, *args: Any, **kwargs: Any) -> Any:
        if role == "primary_chat":
            counts["primary_validation"] += 1
        return original_validation(role, *args, **kwargs)

    monkeypatch.setattr(service, "_route_provider", catalog)
    monkeypatch.setattr(service, "read", owner_read)
    monkeypatch.setattr(service, "_read_from_disk", disk_read)
    monkeypatch.setattr(service, "_find_binding_route", owner_route)
    monkeypatch.setattr(settings, "_validate_binding", validate)
    routes.pop(0)
    observations: dict[str, dict[str, int]] = {}

    def observed(name: str, expected: tuple[int, ...]) -> None:
        observations[name] = dict(counts)
        assert tuple(counts.values()) == expected
        counts.update(dict.fromkeys(counts, 0))

    value = settings.get()
    assert value["roles"]["primary_chat"] is None
    assert value["selected"] is None
    assert value["configured_selected"] == binding("personality-a").model_dump()
    model = value["personality_model"]
    assert model["status"] == "unavailable"
    assert model["failure_reason"] == "route_unavailable"
    assert model["binding"] == binding("personality-a").model_dump()
    assert model["revision"] == model["generation"] == 1
    observed("management_get", (1, 1, 1, 1, 0))

    assert settings.binding("primary_chat") == {
        "enabled": True, **binding("personality-a").model_dump(),
    }
    assert settings.runnable_binding("primary_chat") is None
    observed("configured_then_runnable", (2, 2, 2, 2, 0))
    assert service.read().status == PersonalityModelReadStatus.UNAVAILABLE
    observed("owner_read", (1, 1, 1, 1, 0))

    activator = Mock(side_effect=AssertionError("selectable route must not be activated"))
    saved = settings.update_with_activation({
        "roles": {"primary_chat": {"enabled": True, **binding("personality-b").model_dump()}},
        "personality_model_expected_revision": 1,
    }, activator)
    assert saved["selected"] == binding("personality-b").model_dump()
    assert saved["personality_model"]["revision"] == 2
    assert saved["personality_model"]["generation"] == 2
    activator.assert_not_called()
    observed("rebind_with_activation_entry", (3, 4, 5, 6, 3))
    record_property("route_observation_counts", json.dumps(observations, sort_keys=True))


def test_removed_configured_route_refuses_sidecar_and_agent_fallback(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from core.beichen_hub.agent.runner import AgentRunner
    from core.beichen_hub.application import BeichenApplication
    from core.beichen_hub.errors import HUB_AGENT_PROTOCOL_INVALID, HubRuntimeError
    from core.beichen_hub import sidecar_application
    from core.beichen_hub.sidecar_protocol import SidecarRequest

    routes = [chat_route("personality-a"), chat_route("personality-b")]
    service, _, _ = service_for(tmp_path / "personality-model.json", routes=routes)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    settings = ModelRoleSettings(tmp_path / "roles.json", lambda: routes)
    settings.bind_personality_model(service)
    routes.pop(0)
    application = SimpleNamespace(
        model_role_settings=settings,
        personality_model=service,
        runtime=SimpleNamespace(),
    )
    configured = Mock(wraps=settings.binding)
    runnable = Mock(wraps=settings.runnable_binding)
    monkeypatch.setattr(settings, "binding", configured)
    monkeypatch.setattr(settings, "runnable_binding", runnable)
    selector = Mock(side_effect=AssertionError("must not pick another chat route"))
    monkeypatch.setattr(sidecar_application, "_select_chat_route", selector)
    sidecar = object.__new__(sidecar_application.SidecarApplicationRuntime)
    sidecar.application = application
    sidecar.adapter = Mock()
    sidecar.yichen_bridge = None
    sidecar.conversation_history = None
    sidecar.roots = SimpleNamespace(data_root=tmp_path)
    sidecar._dispatch_self_repair = Mock()
    responder = Mock()
    request = SidecarRequest(
        request_id="removed-route-no-fallback",
        operation="conversation.send",
        trace={"trace_id": "0123456789abcdef0123456789abcdef", "span_id": "0123456789abcdef"},
        payload={
            "text": "offline route refusal",
            "session_id": "session-01",
            "actor_id": "person-01",
            "actor_name": "Test Person",
            "workspace_id": "workspace-01",
            "activity_context": {
                "projection": {"surface": {"surface_id": "desktop:personal", "title": "Personal desktop"}},
                "authorized_objects": [],
            },
        },
        max_output_bytes=4096,
    )
    assert list(sidecar._conversation_steps(request, responder, Event())) == []
    configured.assert_called_once_with("primary_chat")
    runnable.assert_called_once_with("primary_chat")
    selector.assert_not_called()
    assert sidecar.adapter.mock_calls == []
    responder.fail.assert_called_once_with("beichen.model_route_unavailable")
    responder.complete.assert_not_called()

    runner = object.__new__(AgentRunner)
    runner._primary_route_provider = lambda: BeichenApplication._primary_personality_route(application)
    runner._allow_legacy_event_model_route = True
    context = SimpleNamespace(model_snapshot=None, root_event=SimpleNamespace(execution=SimpleNamespace(
        model_route=SimpleNamespace(channel_id="chat-primary", model_id="personality-b"),
    )))
    with pytest.raises(HubRuntimeError) as error:
        runner._resolve_primary_model(context)
    assert error.value.code == HUB_AGENT_PROTOCOL_INVALID


def test_cas_conflict_reloads_disk_and_preserves_monotonic_counters(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    first, _, _ = service_for(path)
    stale, stale_probe, stale_barrier = service_for(path)
    assert first.switch_model(binding("personality-a"), expected_revision=0).activated

    conflict = stale.switch_model(binding("personality-b"), expected_revision=0)

    assert conflict.kind == SwitchOutcomeKind.REVISION_CONFLICT
    assert conflict.actual_revision == 1
    assert conflict.snapshot.binding == binding("personality-a")
    assert stale_probe.calls == []
    assert stale_barrier.events == []

    switched = stale.switch_model(binding("personality-b"), expected_revision=1)
    assert switched.kind == SwitchOutcomeKind.ACTIVATED
    assert switched.snapshot.state is not None
    assert switched.snapshot.state.revision == 2
    assert switched.snapshot.state.generation == 2


def test_capacity_probe_is_never_called_while_user_maximum_is_one(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    service, probe, _ = service_for(path)

    first = service.switch_model(binding("personality-a"), expected_revision=0)
    second = service.switch_model(binding("personality-b"), expected_revision=1)

    assert first.snapshot.effective_capacity == 1
    assert second.snapshot.effective_capacity == 1
    assert second.snapshot.state is not None
    assert second.snapshot.state.capacity_probe.probed_at is None
    assert probe.calls == []


def test_concurrency_above_one_is_rejected_without_probing(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    probe = RecordingProbe(8, 3)
    service, _, _ = service_for(path, probe=probe)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated

    with pytest.raises(ValueError):
        service.set_user_max_concurrency(2, expected_revision=1)

    switched = service.switch_model(binding("personality-b"), expected_revision=1)
    assert switched.snapshot.state is not None
    assert switched.snapshot.state.revision == 2
    assert switched.snapshot.state.generation == 2
    assert switched.snapshot.state.user_max_concurrency == 1
    assert switched.snapshot.state.effective_capacity == 1
    assert probe.calls == []


def test_legacy_parallel_state_loads_as_effective_serial_without_probe(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    legacy_binding = binding("personality-a")
    path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "revision": 7,
                "generation": 3,
                "binding": legacy_binding.model_dump(mode="json"),
                "user_max_concurrency": 4,
                "capacity_probe": {
                    "status": "succeeded",
                    "probed_capacity": 8,
                    "probed_at": FIXED_TIME.isoformat(),
                    "configuration_fingerprint": (
                        personality_model_configuration_fingerprint(legacy_binding)
                    ),
                    "failure_reason": None,
                },
                "effective_capacity": 4,
            }
        ),
        encoding="utf-8",
    )
    probe = RecordingProbe(RuntimeError("must-not-be-called"))
    service, _, _ = service_for(path, probe=probe)
    snapshot = service.snapshot()

    assert snapshot.status == PersonalityModelReadStatus.READY
    assert snapshot.state is not None
    assert snapshot.state.user_max_concurrency == 1
    assert snapshot.state.effective_capacity == 1
    assert probe.calls == []


@pytest.mark.parametrize("fail_on", ["prepare", "drain"])
def test_switch_barrier_drains_before_save_and_aborts_pre_activation_failure(
    tmp_path: Path,
    fail_on: str,
) -> None:
    path = tmp_path / "personality-model.json"
    service, _, barrier = service_for(path)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    before = path.read_bytes()
    barrier.events.clear()
    barrier.failures.clear()
    barrier.fail_on = fail_on

    outcome = service.switch_model(binding("personality-b"), expected_revision=1)

    expected_kind = {
        "prepare": SwitchOutcomeKind.PREPARE_FAILED,
        "drain": SwitchOutcomeKind.DRAIN_FAILED,
    }[fail_on]
    assert outcome.kind == expected_kind
    assert outcome.abort_succeeded is True
    assert outcome.failure is not None
    assert outcome.failure.stage == SwitchFailureStage(fail_on)
    assert outcome.failure.durable_activation is False
    expected_events = [("prepare", "personality-a")]
    if fail_on == "drain":
        expected_events.append(("drain", "personality-a"))
    expected_events.append((f"abort:{fail_on}", "personality-a"))
    assert barrier.events == expected_events
    assert path.read_bytes() == before
    assert service.reload().binding == binding("personality-a")


def test_atomic_save_failure_preserves_reloadable_previous_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    path = tmp_path / "personality-model.json"
    service, _, barrier = service_for(path)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    before = path.read_bytes()
    barrier.events.clear()

    def fail_replace(source: Any, target: Any) -> None:
        raise OSError("forced atomic replacement failure")

    monkeypatch.setattr(personality_model_module.os, "replace", fail_replace)
    failed = service.switch_model(binding("personality-b"), expected_revision=1)

    assert failed.kind == SwitchOutcomeKind.SAVE_FAILED
    assert failed.abort_succeeded is True
    assert barrier.events == [
        ("prepare", "personality-a"),
        ("drain", "personality-a"),
        ("abort:save", "personality-a"),
    ]
    assert path.read_bytes() == before
    assert list(tmp_path.glob(".personality-model.json.*.tmp")) == []
    reloaded = service.reload()
    assert reloaded.status == PersonalityModelReadStatus.READY
    assert reloaded.state is not None
    assert reloaded.state.revision == 1
    assert reloaded.state.user_max_concurrency == 1


def test_commit_failure_is_typed_after_durable_activation(tmp_path: Path) -> None:
    path = tmp_path / "personality-model.json"
    service, _, barrier = service_for(path)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    barrier.events.clear()
    barrier.failures.clear()
    barrier.fail_on = "commit"

    outcome = service.switch_model(binding("personality-b"), expected_revision=1)

    assert outcome.kind == SwitchOutcomeKind.COMMIT_FAILED
    assert outcome.durably_activated is True
    assert outcome.abort_succeeded is True
    assert outcome.failure == SwitchFailure(
        stage=SwitchFailureStage.COMMIT,
        durable_activation=True,
    )
    assert barrier.events == [
        ("prepare", "personality-a"),
        ("drain", "personality-a"),
        ("commit", "personality-b"),
        ("abort:commit", "personality-b"),
    ]
    assert service.reload().binding == binding("personality-b")


def test_observed_revision_rollback_is_rejected_as_corrupt(tmp_path: Path) -> None:
    path = tmp_path / "personality-model.json"
    service, _, _ = service_for(path)
    first = service.switch_model(binding("personality-a"), expected_revision=0)
    assert first.activated
    revision_one = path.read_bytes()
    assert service.switch_model(binding("personality-b"), expected_revision=1).activated

    path.write_bytes(revision_one)
    rolled_back = service.reload()

    assert rolled_back.status == PersonalityModelReadStatus.CORRUPT
    assert rolled_back.failure_reason == PersonalityModelReadFailure.REVISION_ROLLBACK
    refused = service.switch_model(binding("personality-c"), expected_revision=1)
    assert refused.kind == SwitchOutcomeKind.STATE_UNAVAILABLE


def test_corrupt_and_credential_bearing_contracts_are_rejected(
    tmp_path: Path,
) -> None:
    path = tmp_path / "personality-model.json"
    service, _, _ = service_for(path)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated
    valid_payload = json.loads(path.read_text(encoding="utf-8"))

    with pytest.raises(ValidationError):
        PersonalityModelBinding.model_validate(
            {
                "channel_id": "chat-primary",
                "model_id": "personality-a",
                "api_key": "secret",
            }
        )
    with pytest.raises(ValidationError):
        PersonalityModelState.model_validate(
            {**valid_payload, "fallback_binding": valid_payload["binding"]}
        )
    with pytest.raises(ValidationError):
        service.switch_model(
            {
                "channel_id": "chat-primary",
                "model_id": "personality-b",
                "credentials": "secret",
            },
            expected_revision=1,
        )

    valid_payload["credentials"] = {"api_key": "must-not-be-accepted"}
    path.write_text(json.dumps(valid_payload), encoding="utf-8")
    corrupt = service.reload()
    assert corrupt.status == PersonalityModelReadStatus.CORRUPT
    assert corrupt.failure_reason == PersonalityModelReadFailure.INVALID_SCHEMA
    assert corrupt.state is None


@pytest.mark.parametrize("value", [True, 0, 2, 33])
def test_user_maximum_concurrency_is_strictly_bounded(
    tmp_path: Path,
    value: object,
) -> None:
    path = tmp_path / "personality-model.json"
    service, _, _ = service_for(path)
    assert service.switch_model(binding("personality-a"), expected_revision=0).activated

    with pytest.raises(ValueError):
        service.set_user_max_concurrency(value, expected_revision=1)  # type: ignore[arg-type]
