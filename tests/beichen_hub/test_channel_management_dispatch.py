from __future__ import annotations

import json
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate
from core.beichen_hub.channel_management import BeichenChannelManagement
from core.beichen_hub.channel_mutations import (
    CHANNEL_AUTHORITY_PARENT,
    CHANNEL_PAUSE_OPERATION,
    CHANNEL_READY_OPERATION,
    BeichenChannelMutations,
)
from core.beichen_hub.model_roles import ModelRoleSettings
from core.beichen_hub.search_channels import BeichenSearchChannels
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, _prepare_llm_config
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.llm_core.channel_registry import canonical_sha256
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig, ChannelsConfig
from core.llm_core.runtime import LLMCoreRuntime


CHANNEL_ID = "private-dto-chat"
MODEL_ID = "private-dto-model"
SECRET = "owner-fixture-private-key"
SEARCH_SECRET = "owner-fixture-search-key"


class _Responder:
    def __init__(self):
        self.outcome = None

    def complete(self, payload):
        self.outcome = ("complete", payload)

    def fail(self, code, *, retryable=False):
        self.outcome = ("fail", code)


class _Gateway:
    def __init__(self, runtime):
        self.runtime = runtime
        self.events = []
        self.reject_pause = False
        self.drop_ready = False

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == CHANNEL_AUTHORITY_PARENT and timeout_seconds == 3.0
        self.events.append((operation, payload, self.runtime.channels_config.catalog_revision))
        if operation == CHANNEL_PAUSE_OPERATION:
            return {"mutation_id": payload["mutation_id"], "paused": not self.reject_pause}
        assert operation == CHANNEL_READY_OPERATION
        if self.drop_ready:
            raise TimeoutError("simulated missing ready ACK")
        return {"mutation_id": payload["mutation_id"], "accepted": True}


def _dispatch(sidecar, operation, payload=None, *, cancelled=None, error=None):
    responder = _Responder()
    sidecar.handle(SidecarRequest(
        request_id="private-dto-request", operation=operation, trace={},
        payload={} if payload is None else payload, max_output_bytes=256 * 1024,
    ), responder, threading.Event() if cancelled is None else cancelled)
    if error is not None:
        assert responder.outcome == ("fail", error)
        return None
    assert responder.outcome is not None and responder.outcome[0] == "complete", responder.outcome
    return responder.outcome[1]


def _model_change(revision, *, key="disable-once", mutation=None):
    return {"expected_revision": revision, "caller_idempotency_key": key, "mutation": (
        {"mutation_kind": "set_enabled", "channel_id": CHANNEL_ID, "enabled": False}
        if mutation is None else mutation
    )}


def _search_change(revision):
    return {"expected_revision": revision, "mutation_kind": "replace_policy", "backend": "deepseek_api",
            "default_limit": 3, "request_timeout_seconds": 12.0}


def _channel(channel_id=CHANNEL_ID):
    return ChannelConfig.model_validate({
        "channel_id": channel_id, "provider_id": "openai", "adapter": "openai",
        "base_url": "https://example.invalid/v1", "auth_kind": "bearer", "api_key": SECRET,
        "models": [{"model_id": MODEL_ID, "provider_model": MODEL_ID, "operations": ["chat"]}],
    })


@pytest.fixture
def owner(tmp_path):
    packaged = tmp_path / "resources" / "core" / "llm_core" / "config"
    packaged.mkdir(parents=True)
    packaged_config = ConfigStore(packaged)
    packaged_config.initialize_channels()
    for name in ("runtime.json", "debug.json"):
        (packaged / name).write_text("{}", encoding="utf-8")
    roots = SidecarRoots(tmp_path / "data", tmp_path / "resources", tmp_path / "permit")
    config_dir = _prepare_llm_config(roots)
    store = ConfigStore(config_dir, channel_permit_root=roots.channel_permit_root)
    store.add_channel(_channel())
    runtime = LLMCoreRuntime(config_dir, channels_default_available=True, channel_permit_root=roots.channel_permit_root)
    app = object.__new__(BeichenApplication)
    app.project_root = roots.data_root
    app.llm_core_runtime = runtime
    app.search_channels = BeichenSearchChannels(roots.data_root / "runtime_state" / "beichen_hub" / "search_channels.json",
                                               channel_permit_root=roots.channel_permit_root)
    role_path = roots.data_root / "runtime_state" / "beichen_hub" / "native_frontend.json"
    app.model_role_settings = ModelRoleSettings(role_path, app.available_model_routes)
    app.personality_model = SimpleNamespace(read=lambda **_: None)
    frontend = app.create_native_frontend(port=0, embedded=True)
    gateway = _Gateway(runtime)
    mutations = BeichenChannelMutations(gateway, runtime.config_store, app.search_channels)
    runtime.config_store.bind_channel_mutations(mutations)
    app.search_channels.bind_channel_mutations(mutations)
    gate = BootstrapEffectsGate(1)
    sidecar = SidecarApplicationRuntime(roots)
    sidecar.application = app
    sidecar._channel_mutations = mutations
    sidecar._channel_management = BeichenChannelManagement(app, frontend, mutations, gate)
    try:
        yield SimpleNamespace(sidecar=sidecar, app=app, runtime=runtime, frontend=frontend, gateway=gateway,
                              store=runtime.config_store, gate=gate, roots=roots, role_path=role_path)
    finally:
        runtime.manager.close()


def test_desktop_dispatch_reads_both_original_owners_and_only_probes_explicitly(owner, monkeypatch):
    sidecar = owner.sidecar
    _dispatch(sidecar, "beichen.channels.snapshot", error="beichen.channels.configuration_unavailable")
    owner.gate.grant("1" * 64)
    catalogue = _dispatch(sidecar, "beichen.channels.snapshot")
    assert catalogue["catalog_sha256"] == canonical_sha256(catalogue["channels"])
    assert any(row["channel"]["channel_id"] == CHANNEL_ID and row["routable"] for row in catalogue["channels"])
    assert any(row["channel"]["system_managed"] for row in catalogue["channels"])
    assert SECRET not in json.dumps(catalogue)
    assert _dispatch(sidecar, "beichen.search.channels.snapshot")["revision"] == 0
    _dispatch(sidecar, "beichen.channels.snapshot", {"include_credentials": True},
              error="beichen.channels.request_invalid")
    _dispatch(sidecar, "beichen.search.channels.snapshot", {"revision": 0},
              error="beichen.channels.request_invalid")

    prepared = []
    calls = []

    def prepare(app, channel_id, model_id):
        prepared.append((app, channel_id, model_id))
        return "chat", lambda: calls.append("one local fixture probe")

    monkeypatch.setattr("core.llm_core.model_connection_test.prepare_model_connection_test", prepare)
    assert _dispatch(sidecar, "beichen.channels.test", {"channel_id": CHANNEL_ID})["code"] == "request_invalid"
    assert not calls and not prepared
    probe = {"channel_id": CHANNEL_ID, "model_id": MODEL_ID}
    assert owner.frontend._model_connection_tester._in_flight.acquire(blocking=False)
    try:
        assert _dispatch(sidecar, "beichen.channels.test", probe)["code"] == "test_in_flight"
    finally:
        owner.frontend._model_connection_tester._in_flight.release()
    assert _dispatch(sidecar, "beichen.channels.test", probe)["code"] == "connection_ok"
    assert prepared == [(owner.app, CHANNEL_ID, MODEL_ID)] and len(calls) == 1
    assert not owner.gateway.events


def test_canonical_boot_keeps_local_model_exclusively_for_workbench_approval(owner):
    from core.llm_core.contracts import LLMRequest
    from core.llm_core.model_connection_test import prepare_registered_connection_test
    from core.llm_core.remote_call.base import ProviderError
    from core.shared.model_connection_test import ConnectionTestUnavailable

    model_id = "qwen3_5_0_8b_q8_0"
    row = next(item for item in owner.store.load_registered_channels().channels if item.channel_id == "yichen_local")
    assert row.models[0].model_id == model_id and row.adapter == "llama_cpp"
    # Seal an available registration without downloading any model in this
    # fixture. The real CPU test exercises Workbench's permitted review use.
    candidate = row.model_copy(update={"enabled": True, "activation_explicit": True, "options": {}})
    owner.store.update_channel(row.channel_id, candidate)
    owner.runtime.reload_repair()
    assert all(route["channel_id"] != row.channel_id for route in owner.app.available_model_routes())
    assert any(route["channel_id"] == CHANNEL_ID and route["selectable"] for route in owner.app.available_model_routes())
    assert row.channel_id not in owner.runtime.manager.channel_limits()
    assert owner.runtime.queue_manager.channel_limits[row.channel_id] == 1
    assert owner.runtime.manager.health()[row.channel_id]["status"] == "approval_review_only"
    with pytest.raises(ProviderError):
        owner.runtime.manager.validate(LLMRequest(route={"channel_id": row.channel_id, "model_id": model_id},
            operation="chat", input={"messages": [{"role": "user", "content": [{"type": "text", "text": "not a review"}]}]}))
    with pytest.raises(ConnectionTestUnavailable):
        prepare_registered_connection_test(owner.store, owner.runtime.runtime_config, row.channel_id, model_id,
                                           credential_ready=lambda _channel: True)


def test_model_apply_activates_before_publish_and_replays_across_owner_boot(owner):
    sidecar = owner.sidecar
    owner.gate.grant("1" * 64)
    revision = _dispatch(sidecar, "beichen.channels.snapshot")["catalog_revision"]
    payload = _model_change(revision)
    cancelled = threading.Event()
    cancelled.set()
    _dispatch(sidecar, "beichen.channels.apply", payload, cancelled=cancelled, error="beichen.channels.result_unknown")
    assert not owner.gateway.events
    result = _dispatch(sidecar, "beichen.channels.apply", payload)
    receipt = result["catalog"]["receipt"]
    assert result["catalog"]["disposition"] == "applied"
    assert receipt["catalog_revision"] == result["runtime"]["catalog_revision"] == revision + 1
    assert SECRET not in json.dumps(result)
    pause, ready = owner.gateway.events
    assert (pause[0], ready[0]) == (CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION)
    assert pause[1]["mutation_id"] == ready[1]["mutation_id"]
    assert (pause[2], ready[2]) == (revision, revision + 1)
    assert CHANNEL_ID not in ready[1]["channel_grants"]
    assert next(row for row in owner.runtime.channels_config.channels if row.channel_id == CHANNEL_ID).enabled is False
    _dispatch(sidecar, "beichen.channels.apply", _model_change(revision, key="different"),
              error="beichen.channels.revision_conflict")
    assert _dispatch(sidecar, "beichen.channels.apply", payload)["catalog"]["receipt"] == receipt
    assert owner.gateway.events == [pause, ready]

    # Exercise the original supervised config preparation without starting a
    # sidecar or calling a provider. Cold replay must retain exact CAS facts.
    before = owner.store.load_registered_channels()
    assert _prepare_llm_config(owner.roots) == owner.store.config_dir
    after = owner.store.load_registered_channels()
    assert after == before and after.channel_generations[CHANNEL_ID] == before.channel_generations[CHANNEL_ID]
    assert _dispatch(sidecar, "beichen.channels.apply", payload)["catalog"]["disposition"] == "replayed"
    assert owner.gateway.events == [pause, ready]


def test_search_apply_preserves_owner_cas_and_does_not_replay_unknown(owner):
    sidecar = owner.sidecar
    owner.gate.grant("1" * 64)
    payload = _search_change(0)
    owner.gateway.reject_pause = True
    _dispatch(sidecar, "beichen.search.channels.apply", payload, error="hub.search.configuration_write_failed")
    assert _dispatch(sidecar, "beichen.search.channels.snapshot")["revision"] == 0
    owner.gateway.reject_pause = False
    assert _dispatch(sidecar, "beichen.search.channels.apply", payload)["revision"] == 1
    _dispatch(sidecar, "beichen.search.channels.apply", payload, error="hub.search.revision_conflict")
    owner.gateway.drop_ready = True
    credential = {"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": SEARCH_SECRET}
    _dispatch(sidecar, "beichen.search.channels.apply", credential, error="beichen.channels.result_unknown")
    _dispatch(sidecar, "beichen.channels.fence", error="beichen.channels.configuration_unavailable")
    readback = _dispatch(sidecar, "beichen.search.channels.snapshot")
    assert readback["revision"] == 2 and readback["credential_present"] is True
    _dispatch(sidecar, "beichen.search.channels.apply", credential, error="hub.search.revision_conflict")
    assert readback == _dispatch(sidecar, "beichen.search.channels.snapshot")
    assert SEARCH_SECRET not in json.dumps([readback, owner.gateway.events])


def test_model_lost_publication_does_not_report_applied_or_rewrite_on_retry(owner):
    sidecar = owner.sidecar
    owner.gate.grant("1" * 64)
    revision = owner.store.load_registered_channels().catalog_revision
    change = _model_change(revision)
    owner.gateway.drop_ready = True
    _dispatch(sidecar, "beichen.channels.apply", change, error="beichen.channels.result_unknown")
    committed = owner.store.load_registered_channels()
    assert committed.catalog_revision == revision + 1 and len(committed.management_receipts) == 1
    _dispatch(sidecar, "beichen.channels.apply", change, error="beichen.channels.result_unknown")
    assert owner.store.load_registered_channels() == committed
    assert [event[0] for event in owner.gateway.events] == [CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION]


def test_model_removal_cleans_original_owner_role_reference(owner):
    sidecar = owner.sidecar
    owner.gate.grant("1" * 64)
    owner.role_path.parent.mkdir(parents=True, exist_ok=True)
    owner.role_path.write_text(json.dumps({"roles": {
        "vision": {"enabled": True, "channel_id": CHANNEL_ID, "model_id": MODEL_ID},
        "embedding": {"enabled": True, "channel_id": "untouched", "model_id": "embedding"},
    }}), encoding="utf-8")
    revision = owner.store.load_registered_channels().catalog_revision
    result = _dispatch(sidecar, "beichen.channels.apply", _model_change(revision, mutation={
        "mutation_kind": "remove_channel", "channel_id": CHANNEL_ID,
    }))
    assert result["catalog"]["disposition"] == "applied"
    assert {row.channel_id for row in owner.runtime.channels_config.channels} == {"yichen_local"}
    assert not owner.app.available_model_routes()
    roles = json.loads(owner.role_path.read_text(encoding="utf-8"))["roles"]
    assert roles["vision"] is None and roles["embedding"]["channel_id"] == "untouched"


def test_owner_boot_keeps_deleted_builtin_absent_and_accepts_new_builtin(owner):
    owner.gate.grant("1" * 64)
    packaged = owner.roots.resource_root / "core" / "llm_core" / "config" / "channels.json"
    packaged.write_text(ChannelsConfig(channels=[_channel()]).model_dump_json(), encoding="utf-8")
    removal = _model_change(owner.store.load_registered_channels().catalog_revision, mutation={
        "mutation_kind": "remove_channel", "channel_id": CHANNEL_ID,
    })
    result = _dispatch(owner.sidecar, "beichen.channels.apply", removal)
    assert result["catalog"]["disposition"] == "applied"
    assert CHANNEL_ID not in _dispatch(owner.sidecar, "beichen.channels.fence")["channel_grants"]
    removed = owner.store.load_registered_channels()
    _prepare_llm_config(owner.roots)
    assert owner.store.load_registered_channels() == removed
    assert _dispatch(owner.sidecar, "beichen.channels.apply", removal)["catalog"]["receipt"] == result["catalog"]["receipt"]

    new_builtin = _channel("newly-packaged")
    packaged.write_text(ChannelsConfig(channels=[_channel(), new_builtin]).model_dump_json(), encoding="utf-8")
    _prepare_llm_config(owner.roots)
    upgraded = owner.store.load_registered_channels()
    before_ids = {row.channel_id for row in removed.channels}
    assert {row.channel_id for row in upgraded.channels} == before_ids | {new_builtin.channel_id}
    assert upgraded.catalog_revision == removed.catalog_revision + 1
    assert upgraded.channel_generations[CHANNEL_ID] == removed.channel_generations[CHANNEL_ID]
    assert upgraded.management_receipts == removed.management_receipts


@pytest.mark.parametrize("can_restore", [True, False])
def test_model_activation_failure_restores_previous_receipts_or_keeps_fence(owner, monkeypatch, can_restore):
    sidecar = owner.sidecar
    owner.gate.grant("1" * 64)
    prior_revision = owner.store.load_registered_channels().catalog_revision
    first_save = _model_change(prior_revision, key="old-receipt", mutation={
        "mutation_kind": "put_channel", "channel": next(row["channel"] for row in
            _dispatch(sidecar, "beichen.channels.snapshot")["channels"] if row["channel"]["channel_id"] == CHANNEL_ID),
    })
    first = _dispatch(sidecar, "beichen.channels.apply", first_save)
    assert first["catalog"]["disposition"] == "applied"  # Normalize the legacy enabled flag.
    prior = owner.store.load_registered_channels()
    owner.gateway.events.clear()
    real_reload = owner.runtime.refresh_channel_catalog
    loaded_revisions = []

    def reject_staged():
        loaded_revisions.append(owner.store.load_registered_channels().catalog_revision)
        if len(loaded_revisions) == 1 or not can_restore:
            raise ValueError("fixture activation failure")
        return real_reload()

    monkeypatch.setattr(owner.runtime, "refresh_channel_catalog", reject_staged)
    change = _model_change(prior.catalog_revision)
    _dispatch(sidecar, "beichen.channels.apply", change,
              error="beichen.channels.configuration_unavailable" if can_restore else "beichen.channels.result_unknown")
    restored = owner.store.load_registered_channels()
    assert loaded_revisions == [prior.catalog_revision + 1, prior.catalog_revision + 2]
    assert restored.channels == prior.channels and restored.management_receipts == prior.management_receipts
    assert restored.catalog_revision == prior.catalog_revision + 2
    assert [event[0] for event in owner.gateway.events] == (
        [CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION] if can_restore else [CHANNEL_PAUSE_OPERATION])
    _dispatch(sidecar, "beichen.channels.apply", change, error="beichen.channels.revision_conflict")
    if not can_restore:
        _dispatch(sidecar, "beichen.channels.fence", error="beichen.channels.configuration_unavailable")
        _dispatch(sidecar, "beichen.search.channels.apply", _search_change(0), error="hub.search.configuration_write_failed")
    else:
        assert _dispatch(sidecar, "beichen.channels.fence")["catalog_revision"] == restored.catalog_revision
        assert _dispatch(sidecar, "beichen.channels.apply", first_save)["catalog"]["disposition"] == "replayed"


def test_no_channel_dto_for_unsupervised_owner_or_unknown_operation(owner):
    sidecar = SidecarApplicationRuntime(SidecarRoots(owner.roots.data_root, owner.roots.resource_root))
    sidecar.application = owner.app
    _dispatch(sidecar, "beichen.channels.apply", _model_change(2), error="beichen.channels.management_unavailable")
    _dispatch(sidecar, "beichen.channels.proposal", error="sidecar.operation_unsupported")
    assert not owner.gateway.events
