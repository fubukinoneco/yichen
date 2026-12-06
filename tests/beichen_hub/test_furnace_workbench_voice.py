"""Native voice against the shared Furnace with an offline provider adapter."""

import base64
import hashlib
import sqlite3
import threading
import time
import wave
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from io import BytesIO
from pathlib import Path
from shutil import copytree
from uuid import uuid4

import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.remote_call.base import ProviderResult
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError, SidecarRequest
from core.yichen_llm_workbench.v2.interactive_voice import (
    VOICE_DISCARD, VOICE_SPEAK, VOICE_STAGE_CHUNK, VOICE_STATUS, VOICE_TRANSCRIBE,
)
from core.yichen_llm_workbench.v2.interactive_voice_settings import GET_VOICE_SETTINGS, SET_VOICE_SETTINGS
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.shared_channel_state import CHANNEL_CACHE_REFRESH
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime

from .test_furnace_private import _StubAdapter, _row, _setup
from .test_furnace_workbench_consumer import _Relay


def _wav():
    stream = BytesIO()
    with wave.open(stream, "wb") as audio:
        audio.setparams((1, 2, 16_000, 0, "NONE", "not compressed"))
        audio.writeframes(b"\x12\x34" * 160)
    return stream.getvalue()


def _wait(predicate):
    until = time.monotonic() + 8
    while not (result := predicate()):
        assert time.monotonic() < until, "the original voice request did not settle"
        time.sleep(0.02)
    return result


@contextmanager
def _park_voice_workers(runtime):
    unblock = threading.Event()
    signals = [threading.Event(), threading.Event()]

    def parked(signal):
        signal.set()
        assert unblock.wait(8)

    workers = [runtime._voice._executor.submit(parked, signal) for signal in signals]
    try:
        assert all(signal.wait(3) for signal in signals)
        yield
    finally:
        unblock.set()
        for worker in workers:
            worker.result(timeout=3)


@pytest.fixture
def voice(tmp_path, monkeypatch, request):
    recording = _wav()
    channels = [
        _row("chat", operations={Operation.CHAT}),
        _row("stt-original", operations={Operation.SPEECH_TO_TEXT}).model_copy(update={"channel_role": "stt"}),
        _row("stt-next", endpoint="https://second.example/v1", api_key="next-key",
             operations={Operation.SPEECH_TO_TEXT}).model_copy(update={"channel_role": "stt"}),
        _row("tts", operations={Operation.TEXT_TO_SPEECH}).model_copy(update={"channel_role": "tts"}),
    ]
    owner, core, core_gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, channels)
    request.addfinalizer(core_gateway.stop)
    request.addfinalizer(owner.close)
    original = _StubAdapter.execute

    def execute(self, request, *args):
        if request.operation != Operation.SPEECH_TO_TEXT:
            return original(self, request, *args)
        content, mime, _ = self.artifacts.read_bytes(request.input.media)
        assert (content, mime) == (recording, "audio/wav")
        self.calls.put((self.channel.channel_id, request.operation, self.channel.base_url, self.channel.api_key))
        return ProviderResult(data={"text": " verified transcript ", "language": "zh-CN"})

    monkeypatch.setattr(_StubAdapter, "execute", execute)
    relay = _Relay(owner, checkpoint)
    host_gateway = SidecarHostGateway()

    def host_request(*, operation, payload, **kwargs):
        if operation == "conversation.framework.native":
            assert payload["action"] == "voice.shared-defaults.read" and payload["payload"] == {}
            return {}
        return relay.request(operation=operation, payload=payload, **kwargs)

    monkeypatch.setattr(host_gateway, "request", host_request)
    source, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(source / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="v" * 64, host_gateway=host_gateway)
    request.addfinalizer(runtime.stop)
    request.addfinalizer(release.set)
    search = BeichenSearchChannels(roots.search_channel_config)
    checkpoints = []

    def check(*, payload, **_):
        scope = payload["binding"]["scope"]
        assert scope["kind"] == "interactive" and scope["id"].startswith("voice-")
        wrong_scope = {**scope, "id": "not-that-voice-request"}
        assert runtime.check_furnace_effect({**payload, "binding": {**payload["binding"], "scope": wrong_scope}}) == {
            "allowed": False}
        assert runtime.check_furnace_effect({**payload, "attempt_id": "not-that-attempt"}) == {"allowed": False}
        proof = runtime.check_furnace_effect(payload)
        checkpoints.append((scope, proof))
        return proof

    monkeypatch.setattr(checkpoint, "request", check)

    def dispatch(operation, /, **payload):
        results = []

        class Response:
            def complete(self, value):
                results.append(value)

            def fail(self, code, **_):
                results.append(code)

        runtime.handle(SidecarRequest(uuid4().hex, operation, {}, payload, 1024 * 1024), Response(), threading.Event())
        assert len(results) == 1
        return results[0]

    def native(operation, **payload):
        return dispatch(NATIVE_INVOKE, owner_person_id="person-id", subject_id="native-voice-subject",
                        workspace_id="native-workspace", identity_epoch="epoch-1", operation=operation, payload=payload)

    def publish():
        fence = runtime._channel_cache.fence
        fence.publish({"state_revision": fence.current().state_revision + 1, "status": "ready",
                       **channel_safety_projection(core.config_store.load_registered_channels()),
                       **search.safety_projection(search.read_configuration())})

    def roles(stt_channel):
        status = dispatch("llm.control.snapshot", schema_version="2.0", operation="llm.control.snapshot")
        result = dispatch("llm.control.apply", schema_version="2.0", operation="llm.control.apply",
            expected_settings_revision=status["settings"]["settings_revision"], caller_idempotency_key=uuid4().hex,
            patch={"default_main_model_ref": provider_model_option_ref("chat", "m"), "role_default_model_refs": {
                "speech_to_text": provider_model_option_ref(stt_channel, "m"),
                "text_to_speech": provider_model_option_ref("tts", "m"),
            }})
        assert isinstance(result, dict) and result["disposition"] == "applied", result

    publish()
    runtime.start()
    roles("stt-original")
    before_voice = native(GET_VOICE_SETTINGS)
    assert isinstance(before_voice, dict), before_voice
    assert before_voice["enabled"] == {"speech_to_text": False, "text_to_speech": False}
    enabled = native(SET_VOICE_SETTINGS, expected_revision=before_voice["revision"],
                     enabled={"speech_to_text": True, "text_to_speech": True}, model_overrides={})
    assert isinstance(enabled, dict), enabled
    assert enabled["enabled"] == {"speech_to_text": True, "text_to_speech": True}
    row = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                 title="Standalone voice")["session"]
    scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

    def voice_request():
        return {**scope, "request_id": uuid4().hex}

    def stage():
        values = voice_request()
        staged = native(VOICE_STAGE_CHUNK, **values, offset=0, total_bytes=len(recording), duration_ms=10,
                        sha256=hashlib.sha256(recording).hexdigest(), chunk_base64=base64.b64encode(recording).decode())
        assert isinstance(staged, dict) and staged["complete"] is True, staged
        return values

    def settled(values):
        def read():
            status = native(VOICE_STATUS, **values)["request"]
            return status if status["state"] not in {"staging", "pending"} else None

        return _wait(read)

    def refresh():
        publish()
        result = dispatch(CHANNEL_CACHE_REFRESH, schema_version="2.0", operation=CHANNEL_CACHE_REFRESH)
        assert isinstance(result, dict), result

    return runtime, core, relay, checkpoints, calls, roots, native, roles, refresh, voice_request, stage, settled


def test_standalone_voice_freezes_at_admission_and_keeps_live_delete_and_cancel(voice, monkeypatch):
    runtime, core, relay, checkpoints, calls, _, native, roles, refresh, request, stage, settled = voice
    command = stage()
    with _park_voice_workers(runtime):
        assert native(VOICE_TRANSCRIBE, **command)["state"] == "pending"
        [bound] = [wire for action, wire in relay.requests if action == "bind"]
        original_scope = bound["binding"]["scope"]
        assert original_scope["parent_id"] == command["conversation_id"]
        assert bound["catalog_generation"] == 1
        input_root = runtime._host._assembly.provider_runtime_host._asset_manager.input_root
        [cached] = list(input_root.glob("*/*"))
        assert cached.read_bytes() == _wav()
        assert not any(action == "submit" for action, _ in relay.requests)
        store = core.config_store
        row = next(value for value in store.load_registered_channels().channels if value.channel_id == "stt-original")
        store.update_channel("stt-original", row.model_copy(update={
            "base_url": "https://edited.example/v1", "api_key": "edited-key",
        }), expected_revision=1)
        refresh()
        assert cached.read_bytes() == _wav()
        roles("stt-next")
    assert settled(command) == {"request_id": command["request_id"], "operation": "speech_to_text",
                                "state": "completed", "text": "verified transcript"}
    assert (original_scope, {"allowed": True}) in checkpoints
    assert calls.get(timeout=1) == ("stt-original", Operation.SPEECH_TO_TEXT, "https://old.example/v1", "old-key")

    next_command = stage()
    assert native(VOICE_TRANSCRIBE, **next_command)["state"] == "pending"
    assert settled(next_command)["state"] == "completed"
    assert calls.get(timeout=1) == ("stt-next", Operation.SPEECH_TO_TEXT, "https://second.example/v1", "next-key")

    roles("stt-original")
    after_edit = stage()
    assert native(VOICE_TRANSCRIBE, **after_edit)["state"] == "pending"
    assert settled(after_edit)["state"] == "completed"
    assert calls.get(timeout=1) == ("stt-original", Operation.SPEECH_TO_TEXT, "https://edited.example/v1", "edited-key")
    roles("stt-next")

    # Playback uses the very same owner, without requiring an active chat turn.
    spoken = request()
    assert native(VOICE_SPEAK, **spoken, text="read this")["state"] == "pending"
    assert settled(spoken)["mime_type"] == "audio/wav"
    assert calls.get(timeout=1)[:2] == ("tts", Operation.TEXT_TO_SPEECH)

    framework = runtime._interactive_framework
    original_grant = framework.voice_model_allowed
    deny = threading.Event()
    monkeypatch.setattr(framework, "voice_model_allowed", lambda binding, ref: not deny.is_set() and original_grant(binding, ref))
    original_request = runtime._host_gateway.request

    def revoke_at_owner(*, operation, **kwargs):
        if operation == "host.furnace.submit":
            deny.set()
        return original_request(operation=operation, **kwargs)

    with monkeypatch.context() as revoke:
        revoke.setattr(runtime._host_gateway, "request", revoke_at_owner)
        revoked = stage()
        assert native(VOICE_TRANSCRIBE, **revoked)["state"] == "pending"
        revoked_result = settled(revoked)
    assert checkpoints[-1][1] == {"allowed": False}
    assert (revoked_result["state"], revoked_result["code"]) == ("failed", "llm.interactive.voice.authority_changed")
    deny.clear()

    deleted, cancelled = stage(), stage()
    with _park_voice_workers(runtime):
        assert native(VOICE_TRANSCRIBE, **deleted)["state"] == "pending"
        assert native(VOICE_TRANSCRIBE, **cancelled)["state"] == "pending"
        assert native(VOICE_DISCARD, **cancelled)["state"] == "discarded"
        store.delete_channel("stt-next", expected_revision=2)
        core.refresh_channel_catalog()
    deleted_result = settled(deleted)
    assert (deleted_result["state"], deleted_result["code"]) == ("failed", "llm.interactive.voice.channel_revoked")
    assert settled(cancelled)["state"] == "discarded"
    assert calls.empty()
    assert len([wire for action, wire in relay.requests if action == "submit"]) == 6
    assert not cached.exists()


def test_voice_failed_bind_is_not_admitted_and_unknown_only_reads_original(voice, monkeypatch):
    runtime, _, relay, _, calls, roots, native, _, _, _, stage, settled = voice
    original_request = relay.request
    reject = True
    corrupt_next = False
    corrupted = set()
    bind_entered, finish_bind = threading.Event(), threading.Event()
    hold_bind = False

    def relay_request(*, operation, payload, **kwargs):
        nonlocal reject
        if operation == "host.furnace.bind" and reject:
            reject = False
            raise SidecarHostGatewayError("furnace.catalog_changed")
        result = original_request(operation=operation, payload=payload, **kwargs)
        if operation == "host.furnace.bind" and hold_bind:
            bind_entered.set()
            assert finish_bind.wait(5)
        if operation == "host.furnace.bind" and corrupt_next:
            corrupted.add(result["snapshot_id"])
        if operation == "host.furnace.read" and payload["snapshot_id"] in corrupted and result.get("terminal_receipt"):
            result["terminal_receipt"] = {**result["terminal_receipt"], "sha256": "0" * 64}
        return result

    monkeypatch.setattr(runtime._host_gateway, "request", relay_request)
    command = stage()
    assert native(VOICE_TRANSCRIBE, **command) == "llm.interactive.voice.model_unavailable"
    assert native(VOICE_STATUS, **command)["request"]["state"] == "staging"
    with sqlite3.connect(roots.data_root / "interactive_voice_receipts.sqlite3") as connection:
        assert connection.execute("SELECT COUNT(*) FROM voice_request").fetchone()[0] == 0
    assert not any(action == "submit" for action, _ in relay.requests) and calls.empty()

    stopped = stage()
    with ThreadPoolExecutor(max_workers=2) as executor:
        hold_bind = True
        pending = executor.submit(native, VOICE_TRANSCRIBE, **stopped)
        try:
            assert bind_entered.wait(3)
            same_request = executor.submit(native, VOICE_TRANSCRIBE, **stopped)
            assert native(VOICE_STATUS, **stopped)["request"]["state"] == "staging"
            assert native(VOICE_DISCARD, **stopped)["state"] == "discarded"
        finally:
            finish_bind.set()
        assert pending.result(timeout=5)["state"] == "discarded"
        assert same_request.result(timeout=5)["state"] == "discarded"
        hold_bind = False
    assert [action for action, _ in relay.requests if action in {"bind", "release"}] == ["bind", "release"]
    assert not any(action == "submit" for action, _ in relay.requests)

    corrupt_next = True
    unknown_requests = [command, stage()]
    for values in unknown_requests:
        assert native(VOICE_TRANSCRIBE, **values)["state"] == "pending"
        result = settled(values)
        assert (result["state"], result["code"]) == ("unknown", "llm.interactive.voice.outcome_unknown")
        assert "text" not in result and native(VOICE_TRANSCRIBE, **values) == result
    corrupt_next = False
    snapshots = set(corrupted)
    later = stage()
    assert native(VOICE_TRANSCRIBE, **later)["state"] == "pending"
    assert settled(later)["state"] == "completed"
    assert calls.qsize() == 3
    assert len([wire for action, wire in relay.requests if action == "submit"]) == 3
    assert not (snapshots & {wire["snapshot_id"] for action, wire in relay.requests if action in {"ack", "release"}})

    corrupted.clear()
    _wait(lambda: snapshots <= {wire["snapshot_id"] for action, wire in relay.requests if action == "release"})
    for values in unknown_requests:
        assert native(VOICE_TRANSCRIBE, **values)["state"] == "unknown"
    assert len([wire for action, wire in relay.requests if action == "submit"]) == 3


def test_voice_abandons_permanently_unconfirmed_delivery_not_the_outcome(voice, monkeypatch):
    from core.yichen_llm_workbench.v2 import interactive_voice

    runtime, _, relay, _, calls, _, native, _, _, _, stage, settled = voice
    monkeypatch.setattr(interactive_voice, "_WAIT_SECONDS", 3.0)
    original_request = runtime._host_gateway.request
    retained = []

    def corrupt_original(*, operation, payload, **kwargs):
        result = original_request(operation=operation, payload=payload, **kwargs)
        if operation == "host.furnace.bind" and not retained:
            retained.append((result["snapshot_id"], payload["scope"]["id"]))
        if (operation == "host.furnace.read" and retained and payload["snapshot_id"] == retained[0][0]
                and result.get("terminal_receipt")):
            result["terminal_receipt"] = {**result["terminal_receipt"], "sha256": "0" * 64}
        return result

    monkeypatch.setattr(runtime._host_gateway, "request", corrupt_original)
    original = stage()
    provider_host = runtime._host._assembly.provider_runtime_host
    with _park_voice_workers(runtime):
        assert native(VOICE_TRANSCRIBE, **original)["state"] == "pending"
        [source] = provider_host._asset_manager.input_root.glob("*/*")
        assert source.read_bytes() == _wav()
    [snapshot, execution_id] = retained[0]
    unknown = settled(original)
    assert unknown["state"] == "unknown" and "text" not in unknown

    later = stage()
    assert native(VOICE_TRANSCRIBE, **later)["state"] == "pending"
    assert settled(later)["state"] == "completed"

    def delivery_closed():
        with relay.owner._condition:
            owner_released = snapshot not in relay.owner._snapshots
        with provider_host._runtime._lock:
            broker_released = execution_id + "\0voice" not in provider_host._runtime._jobs
        return owner_released and broker_released and not source.exists()

    _wait(delivery_closed)
    original_owner = provider_host._owner._current_tasks.get(execution_id)
    assert original_owner.snapshot().unknown_attempt_count == 1
    assert native(VOICE_TRANSCRIBE, **original) == unknown
    original_actions = [action for action, wire in relay.requests if wire.get("snapshot_id") == snapshot]
    assert original_actions.count("submit") == 1
    assert "release" in original_actions and "ack" not in original_actions
    assert calls.qsize() == 2
