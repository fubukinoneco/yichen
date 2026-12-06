from base64 import b64decode
from contextlib import nullcontext
from pathlib import Path
from threading import Event
from types import SimpleNamespace

import pytest

from core.beichen_hub.data_chart_toolkit.source_registry import (
    ChartSourceRegistry, DEFAULT_SOURCE_RETENTION_MS, ExternalChartSourceLifecycle,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.framework_channel import FrameworkChannelService
from core.beichen_hub.sequence_protocol import external_owner
from core.beichen_hub.sequence_protocol.external_contract import CHART_DESIGN_ID, SequenceAck, SequenceChunk
from core.conversation_framework.attachments import ConversationAttachments

from .test_data_chart_documents import reading
from .test_data_chart_source_retention import ChartRunner, context, png_bytes, retention_service
from .test_external_sequence_owner import _lookup, _owner, _scope, _submit, _wait


_WEEK = DEFAULT_SOURCE_RETENTION_MS
_MAINTAIN = "framework.data_chart.maintain"
_NAVIGATE = {"action": "navigate", "session": "session", "trigger": "teaching",
             "trigger_evidence": "Requested chart", "need": "Compare values", "expected_gain": "Readable figure"}
_SELECT = {"action": "select", "session": "session", "selection": [{"id": "figure", "branch": "reading.general.v2"}]}
_SUBMIT = {"action": "submit", "session": "session", "registrations": [{"id": "figure", "data": reading()["data"]}]}


@pytest.fixture
def setup(tmp_path, monkeypatch):
    owners, now = [], [1_000, 1000.0]
    monkeypatch.setattr(external_owner, "monotonic", lambda: now[1])

    def boot(runner=None):
        owner, runner, journal = _owner(tmp_path, runner)
        owner.chart._clock_ms = lambda: now[0]
        owners.append(owner)
        return owner, runner, journal

    yield boot, now
    for owner in reversed(owners):
        owner.close()
        owner.runtime.stop()
        owner.runtime.registry.stop()


def _start(owner, action, scope=None):
    request = _submit(owner, scope or _scope(), CHART_DESIGN_ID, {"request": action})
    assert owner.submit(request)["state"] == "accepted"
    return request


def _maintain(owner):
    return FrameworkChannelService.handle(retention_service(owner.chart), _MAINTAIN, {"cursor": None})


def _ack(request, *refs):
    return SequenceAck.model_validate(_lookup(request).model_dump() | {"artifacts": sorted(refs)})


def test_seven_days_from_last_confirmed_use_survives_cold_start_without_touching_saved_png(setup, tmp_path):
    boot, now = setup
    owner, renderer, _ = boot()
    renderer.action = "navigate"
    assert _wait(owner, _start(owner, _NAVIGATE))["state"] == "completed"
    work = renderer.calls[-1]["cwd"]
    now[0] += _WEEK - 1
    renderer.action = "select"
    assert _wait(owner, _start(owner, _SELECT, _scope(worker="same-conversation-new-worker")))["state"] == "completed"
    assert renderer.calls[-1]["cwd"] == work
    now[0] += 2  # The navigation's original deadline alone cannot expire this scope.
    assert _maintain(owner)["removed"] == 0
    renderer.action, renderer.images = "submit", ["figure"]
    original = _start(owner, _SUBMIT)
    [image] = _wait(owner, original)["attachments"]
    chunk = SequenceChunk.model_validate(_lookup(original).model_dump() | {
        "artifact_ref": image["artifact_ref"], "offset": 0, "length": image["size_bytes"],
    })
    data = b64decode(owner.chunk(chunk)["data_base64"])
    attachments = ConversationAttachments(tmp_path / "long-term-attachments", authorize=lambda *_: True,
                                          resolve_selection=lambda *_: None, existing_access=lambda *_: False)
    conversation = original.scope.conversation_id
    project_file = tmp_path / "outside-project.png"
    project_file.write_bytes(data)
    try:
        saved = attachments.publish_generated(conversation, request_id="7" * 32, name=image["name"], content=data,
                                              sha256=image["sha256"], receipt_ref="canonical-test-commit",
                                              commit_guard=nullcontext)
        now[0] += 50
        ack = _ack(original, image["artifact_ref"])
        assert owner.acknowledge(ack) == {"state": "acknowledged"}
        finished_at = now[0]
        now[0] += 51
        assert owner.acknowledge(ack) == {"state": "acknowledged"}  # Does not renew retention.
        assert ExternalChartSourceLifecycle(work).state["last_used_at_unix_ms"] == finished_at
        assert (work / "outputs/session/figure.png").is_file()
        owner.close()

        cold, cold_renderer, journal = boot()
        now[0] = finished_at + _WEEK - 1
        assert _maintain(cold)["removed"] == 0
        now[0] += 1
        assert _maintain(cold)["removed"] == 4
        assert not (work / "sessions/session.json").exists()
        assert not (work / "disclosure.jsonl").exists()
        assert not (work / "outputs/session/figure.png").exists()
        assert not (work / "outputs/session/figure.receipt.json").exists()
        assert attachments.list(conversation) == (saved,)
        assert (attachments.root / "copies" / conversation / saved["id"]).read_bytes() == project_file.read_bytes() == png_bytes()
        assert journal.read("inv_" + original.call_id)["status"] == "completed"

        stale_stage = _start(cold, _SELECT)
        assert _wait(cold, stale_stage)["code"] == "data_chart.source_retired"
        cold_renderer.action = "navigate"
        assert _wait(cold, _start(cold, _NAVIGATE))["state"] == "completed"
        assert cold.acknowledge(ack) == {"state": "absent"}
        assert (work / "sessions/session.json").exists()
        # Even with a fresh live grant, the same old invocation cannot render again.
        fresh = _submit(cold, original.scope, CHART_DESIGN_ID, {"request": _SUBMIT})
        replay = original.model_copy(update={"grant_id": fresh.grant_id})
        assert cold.submit(replay)["state"] == "accepted"
        assert _wait(cold, replay)["state"] == "outcome_unknown"
        assert len(cold_renderer.calls) == 1
    finally:
        attachments.close()


@pytest.mark.parametrize("case", ["unclaimed", "unacked", "outcome_unknown", "stale_execute_lock"])
def test_cold_maintenance_never_infers_release_from_receipt_expiry_or_crash(setup, case):
    boot, now = setup
    owner, renderer, _ = boot()
    renderer.action = "submit"
    renderer.images = ["figure"] if case in {"unacked", "outcome_unknown"} else []
    if case == "outcome_unknown":
        renderer.failure = HubRuntimeError("hub.engineering_process_timeout", "Unconfirmed renderer outcome.")
    request = _start(owner, _SUBMIT)
    with owner._changed:
        receipt = owner._receipts[request.call_id]
        assert owner._changed.wait_for(lambda: receipt.terminal_at is not None, timeout=4)
        assert receipt.result["state"] == ("outcome_unknown" if case == "outcome_unknown" else "completed")
    work = renderer.calls[-1]["cwd"]
    if case == "stale_execute_lock":
        assert _wait(owner, request)["state"] == "completed"
        (work / ".execute.lock").write_bytes(b"unconfirmed lock")
    if case == "unacked":
        [image] = _wait(owner, request)["attachments"]
        assert owner.acknowledge(_ack(request, "0" * 32)) == {"state": "absent"}
        assert image["artifact_ref"] != "0" * 32
    now[1] += external_owner._RECEIPT_SECONDS
    assert owner.lookup(_lookup(request)) == {"state": "absent"}
    owner.close()
    cold, _, _ = boot()
    now[0] += 3 * _WEEK
    assert _maintain(cold)["protected"] == 1
    assert (work / "sessions/session.json").exists()
    if renderer.images:
        assert (work / "outputs/session/figure.png").read_bytes() == png_bytes()


def test_exact_ack_can_settle_previous_stage_while_new_stage_is_rendering(setup):
    boot, now = setup
    entered, release = Event(), Event()

    class StalledRunner(ChartRunner):
        def run(self, command, **options):
            if self.calls:
                entered.set()
                assert release.wait(5)
            return super().run(command, **options)

    owner, renderer, _ = boot(StalledRunner())
    renderer.action, renderer.images = "submit", ["figure"]
    original = _start(owner, _SUBMIT)
    [image] = _wait(owner, original)["attachments"]
    work = renderer.calls[-1]["cwd"]
    renderer.action, renderer.images = "navigate", []
    subsequent = _start(owner, _NAVIGATE)
    try:
        assert entered.wait(4) and (work / ".execute.lock").exists()
        now[0] += _WEEK
        assert _maintain(owner)["protected"] == 1
        assert owner.acknowledge(_ack(original, image["artifact_ref"])) == {"state": "acknowledged"}
        assert ExternalChartSourceLifecycle(work).state["pending"] == ["external-sequence:" + subsequent.call_id]
        assert (work / "outputs/session/figure.png").exists()
        assert _maintain(owner)["protected"] == 1
    finally:
        release.set()
    assert _wait(owner, subsequent)["state"] == "completed"
    assert _maintain(owner)["removed"] == 0


def test_ack_persistence_failure_leaves_chunk_and_hold_for_exact_retry(setup, monkeypatch):
    boot, now = setup
    owner, renderer, _ = boot()
    renderer.action, renderer.images = "submit", ["figure"]
    request = _start(owner, _SUBMIT)
    [image] = _wait(owner, request)["attachments"]
    work = renderer.calls[-1]["cwd"]
    ack = _ack(request, image["artifact_ref"])
    chunk = SequenceChunk.model_validate(_lookup(request).model_dump() | {
        "artifact_ref": image["artifact_ref"], "offset": 0, "length": image["size_bytes"],
    })

    def lost_write(*args, **kwargs):
        raise OSError("Synthetic durable lifecycle write failure")

    with monkeypatch.context() as patch:
        patch.setattr(ExternalChartSourceLifecycle, "_save", lost_write)
        assert owner.acknowledge(ack) == {"state": "unavailable"}
        assert b64decode(owner.chunk(chunk)["data_base64"]) == png_bytes()
        now[0] += 2 * _WEEK
        assert _maintain(owner)["protected"] == 1
        assert (work / "outputs/session/figure.png").exists()
    assert owner.acknowledge(ack) == {"state": "acknowledged"}
    assert owner.chunk(chunk) == {"state": "absent"}


@pytest.mark.parametrize("case", ["legacy", "malformed", "linked"])
def test_missing_or_untrusted_external_lifecycle_leaves_exact_sources_protected(setup, monkeypatch, case):
    boot, now = setup
    owner, renderer, _ = boot()
    renderer.action = "navigate"
    assert _wait(owner, _start(owner, _NAVIGATE))["state"] == "completed"
    work = renderer.calls[-1]["cwd"]
    marker = work / ".external-source-lifecycle.v1.json"
    if case == "legacy":
        marker.unlink()
        owner.close()
        owner, renderer, _ = boot()
        renderer.action = "select"
        assert _wait(owner, _start(owner, _SELECT))["state"] == "completed"
        assert not marker.exists()  # Re-entering an old scope does not adopt its unknown sources.
    elif case == "malformed":
        marker.write_bytes(b'{"version":2}')
    else:
        # The managed Windows sandbox rejects real hardlink creation. Exercise
        # the owner check with the same lstat evidence a hardlink would report.
        lstat = Path.lstat

        def linked(path, *args, **kwargs):
            info = lstat(path, *args, **kwargs)
            if path == marker:
                return SimpleNamespace(st_mode=info.st_mode, st_nlink=2,
                                       st_file_attributes=getattr(info, "st_file_attributes", 0))
            return info

        monkeypatch.setattr(Path, "lstat", linked)
    now[0] += 2 * _WEEK
    assert _maintain(owner)["protected"] == 1
    assert (work / "sessions/session.json").exists()
    assert (work / "disclosure.jsonl").exists()


def test_retired_cleanup_retries_before_fresh_navigate_without_renewing_or_deleting_unowned_files(setup, monkeypatch):
    boot, now = setup
    owner, renderer, _ = boot()
    renderer.action = "navigate"
    _wait(owner, _start(owner, _NAVIGATE))
    work = renderer.calls[-1]["cwd"]
    session = work / "sessions/session.json"
    unowned = work / "keep.png"
    unowned.write_bytes(png_bytes())
    unlink = Path.unlink

    def occupied(path, *args, **kwargs):
        if path == session:
            raise PermissionError("Synthetic busy renderer source")
        return unlink(path, *args, **kwargs)

    now[0] += _WEEK
    with monkeypatch.context() as patch:
        patch.setattr(Path, "unlink", occupied)
        assert _maintain(owner)["removed"] == 1
    assert ChartSourceRegistry(work, now_ms=now[0]).state["retired"] is True
    now[0] += 1
    assert _wait(owner, _start(owner, _NAVIGATE))["code"] == "data_chart.source_retired"
    assert len(renderer.calls) == 1 and session.exists()
    assert _maintain(owner)["removed"] == 1
    assert not session.exists() and unowned.read_bytes() == png_bytes()
    assert _wait(owner, _start(owner, _NAVIGATE))["state"] == "completed"


def test_external_cleanup_does_not_bypass_ordinary_run_release_evidence(setup):
    boot, now = setup
    owner, renderer, _ = boot()
    owner.chart.bind_native_materializer(None)
    renderer.action = "navigate"
    owner.chart.execute("design_stage", {"request": _NAVIGATE}, context(run="ordinary-other-run"))
    normal = renderer.calls[-1]["cwd"]
    assert _wait(owner, _start(owner, _NAVIGATE))["state"] == "completed"
    external = renderer.calls[-1]["cwd"]
    now[0] += _WEEK
    result = _maintain(owner)
    assert result["protected"] == 1 and result["removed"] == 2
    assert (normal / "sessions/session.json").exists() and not (external / "sessions/session.json").exists()
    assert ChartSourceRegistry(normal, now_ms=now[0]).state["released_at_unix_ms"] is None
