from collections import deque
from contextlib import contextmanager
import hashlib
import json
import logging
import os
import re
from types import SimpleNamespace
from uuid import uuid4

import httpx

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime import runtime as interactive
from core.yichen_llm_workbench.v2.browser_service_transport import CONVERSATION_BROWSER_HOST_ROUTE
from core.yichen_llm_workbench.v2 import out_of_band_diagnostics as capture
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_runtime_host import ProviderRuntimeHost
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.yichen_llm_workbench.channel_fixture import publish_fixture_channels
from tests.yichen_llm_workbench.v2 import test_interactive_codex_ledger as ledger
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _OcrTasks, _call
from tools.dev.diagnostics import windows_process_observer as observer

from .current_kernel_fixture import current_kernel_fixture


_IDENTITY = {"owner_person_id": "capture-person", "subject_id": "capture-owner",
             "workspace_id": "capture-workspace", "identity_epoch": "capture-fixture"}
_CANARY = "private-compaction-canary"


def _uid():
    return uuid4().hex


def _native(sidecar, identity=_IDENTITY):
    def call(operation, args):
        reply = _call(sidecar, NATIVE_INVOKE, {**identity, "operation": operation, "payload": args})
        assert reply.failure is None, (operation, reply.failure)
        return reply.completed
    return call


def _optional_host(*, parent_request_id, payload, **_):
    if parent_request_id == CONVERSATION_BROWSER_HOST_ROUTE:
        if payload["kind"] == "sequence_visibility" and payload.get("kind_group") == "engineering":
            return {"state": "current", "availability_revision": 1}
        if payload["kind"] == "sequence_engineering_observation":
            return {"state": "observed"}
    return {"state": "unavailable"}


@contextmanager
def _reopen(roots, patch, transport):
    def provider(host, channel, runtime):
        return ProviderClient(channel, runtime, transport=httpx.MockTransport(transport), asset_manager=host._asset_manager)

    patch.setattr(ProviderRuntimeHost, "_create_provider", provider)
    sidecar = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=SidecarHostGateway(),
        _host_factory=prepare_workbench_v2_production_host, _ocr_task_manager_factory=_OcrTasks, _isolated_test_provider=True)
    patch.setattr(sidecar._host_gateway, "request", _optional_host)
    publish_fixture_channels(sidecar, before_start=True)
    try:
        sidecar.start()
        yield sidecar
    finally:
        sidecar.stop()


def _set_capture(patch, session, deadline):
    patch.setenv("YICHEN_TEST_CAPTURE_SESSION", session)
    patch.setenv("YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS", str(deadline))
    patch.setenv(capture.CAPTURE_TRANSPORT_ENV, "atomic-json")


def test_scoped_native_compaction_rejects_twice_and_projects_only_private_diagnostics(tmp_path, monkeypatch):
    monkeypatch.setattr(interactive._LOG, "level", logging.WARNING)
    responses, wires = deque(), []
    quoted_reference = '"\\' * 5
    long_history = "\n".join(f"Lot {n} {quoted_reference} awaits review; \u672a\u6279\u51c6." for n in range(150))
    body_bytes = len(long_history.encode("utf-8"))
    # Both plain handoffs are smaller on the JSON wire than the escaped history,
    # but are larger than its decoded body even after stripping the outer space.
    first, oversized = " \n" + "a" * (body_bytes + 120) + " \n", "b" * (body_bytes + 170)
    unfinished = (_CANARY + "-output", "length")

    def transport(request):
        assert request.url.path == "/v1/chat/completions" and responses
        wires.append(json.loads(request.content))
        content, finish_reason = responses.popleft()
        return httpx.Response(200, json={"choices": [{"message": {"content": content}, "finish_reason": finish_reason}]})

    def send(call, scope, content):
        responses.append((content, "stop"))
        receipt = call("llm.interactive.turn.start", {**scope, "request_id": _uid(), "text": _CANARY + "-input"})
        ledger._until_terminal(call, scope, receipt["turn_id"], "completed")
        assert not responses

    def compact(call, scope, second):
        start = len(wires)
        responses.extend(((first, "stop"), second))
        receipt = call("llm.interactive.context.compact", {**scope, "request_id": _uid()})
        events = ledger._until_terminal(call, scope, receipt["turn_id"], "failed")
        assert not responses and len(wires) - start == 2
        rows = [row["payload"] for row in events if row["kind"] == "compaction.state" and
                row["payload"]["turn_id"] == receipt["turn_id"]]
        assert sum(row["kind"] == "model.usage" and row["payload"].get("turn_id") == receipt["turn_id"]
                   for row in events) == 2
        public = [{key: row[key] for key in ("before_tokens", "state", "code") if key in row}
                  for row in rows if row.get("state") in {"started", "failed"} and "before_tokens" in row]
        assert [row["state"] for row in public] == ["started", "failed"]
        assert public[-1]["code"] == "llm.interactive.compaction_response_invalid"
        return receipt, public, wires[start:]

    with monkeypatch.context() as patch:
        patch.delenv(capture.MANUAL_COMPACTION_SCOPE_ENV, raising=False)
        _set_capture(patch, _uid(), capture._unix_ms() + 180_000)
        with current_kernel_fixture(tmp_path, patch, transport, sidecar_facade=True) as seed:
            patch.setattr(seed.sidecar._host_gateway, "request", _optional_host)
            native = _native(seed.sidecar)
            project = native("conversation.framework.project.create", {"mutation_id": _uid(), "title": "Capture fixture"})
            project_id = project["project"]["project_id"]
            sessions = [native("conversation.framework.session.create", {"project_id": project_id,
                "mutation_id": _uid(), "title": title, "permission_mode": "user_approval"})["session"]
                for title in ("Capture target", "Unselected peer")]
            selected, unrelated = [{"project_id": r["project_id"], "conversation_id": r["session"]["conversation_id"]}
                                   for r in sessions]
            configure = ledger.apply_fixture_channel

            def with_window(sidecar, payload):
                payload["mutation"]["channel"]["options"]["context_window_tokens"] = 196608
                return configure(sidecar, payload)

            def management(operation, payload):
                reply = _call(seed.sidecar, operation, payload)
                assert reply.failure is None, reply.failure
                return reply.completed

            with patch.context() as config:
                config.setattr(ledger, "apply_fixture_channel", with_window)
                ledger._configure(seed.sidecar, management, 1)
            for scope in (selected, unrelated):
                send(native, scope, long_history)
            data_root, roots = seed.kernel.configuration.data_root, seed.sidecar._roots
            diagnostics_root = data_root / "logs/llm-workbench-diagnostics"
            compact(native, selected, unfinished)
            assert not list(diagnostics_root.glob("workbench-out-of-band-progress.*"))

    def scope_hash(root, owner_epoch):
        return capture.manual_compaction_scope_sha256(root, **selected, owner_epoch=owner_epoch)

    epoch = sessions[0]["owner_epoch"]
    with monkeypatch.context() as patch:
        session = _uid()
        _set_capture(patch, session, capture._unix_ms() + 180_000)
        patch.setenv(capture.MANUAL_COMPACTION_SCOPE_ENV, scope_hash(data_root, epoch))
        with _reopen(roots, patch, transport) as sidecar:
            # The native test admin retains normal send rights in the fixture,
            # but is not the recorded owner of this exact session.
            compact(_native(sidecar, {**_IDENTITY, "subject_id": "another-device-principal"}), selected, unfinished)
            assert not list(diagnostics_root.glob(f"*.{session}.json"))

    outcomes = []
    for second in ((oversized, "stop"), unfinished):
        session, deadline = _uid(), capture._unix_ms() + 180_000
        selector = scope_hash(data_root, epoch)
        with monkeypatch.context() as patch:
            _set_capture(patch, session, deadline)
            patch.setenv(capture.MANUAL_COMPACTION_SCOPE_ENV, selector)
            started_at = capture._unix_ms()
            with _reopen(roots, patch, transport) as sidecar:
                native = _native(sidecar)
                if not outcomes:
                    send(native, selected, "An ordinary model reply.")
                    compact(native, unrelated, unfinished)
                    assert not list(diagnostics_root.glob(f"*.{session}.json"))
                    framework = sidecar._interactive_framework
                    with framework.invocation({**_IDENTITY, "operation": "llm.interactive.model_options", "payload": selected}):
                        owner = framework.issue_binding(**selected)
                        delegated = framework.issue_binding(**selected, _control_current=lambda: True)
                    assert owner.authorize("context.compact", None, None) is True
                    assert delegated.authorize("context.compact", None, None) is True
                    assert owner._capture_compaction_owner() is True and delegated._capture_compaction_owner is None
                    def pending(binding):
                        return SimpleNamespace(binding=binding, receipt={"action": "context.compact", "disposition": "accepted"})

                    # Use the real issued binding with the wrong selector root/epoch, not a fake owner flag.
                    for wrong in (scope_hash(tmp_path, epoch), scope_hash(data_root, epoch + 1), selector):
                        with patch.context() as test_scope:
                            _set_capture(test_scope, _uid(), deadline)
                            test_scope.setenv(capture.MANUAL_COMPACTION_SCOPE_ENV, wrong)
                            scoped = capture.ManualCompactionCapture.configured(data_root)
                            try:
                                assert scoped.claim(pending(delegated)) is None
                                claimed = scoped.claim(pending(owner))
                                assert (claimed is not None) is (wrong == selector)
                            finally:
                                scoped._journal.close()
                receipt, public, supplied = compact(native, selected, second)
                # The in-process sidecar fixture has no separate OS creation time.
                identity = observer.ProcessIdentity(os.getpid(), None, started_at, None, None, None, 0.0, 0.0)
                reader = observer.SafeReceiptReader(diagnostics_root, session, deadline)
                (path, _), _ = reader.candidates([identity])
                document, gap = reader.read_changed(path, identity)
                assert gap is None and document is not None
                assert document["producer_dropped_event_count"] == document["producer_write_failure_count"] == 0
                assert document["receipt_schema"] == observer.PROGRESS_SCHEMA
                alias = hashlib.sha256(f'{receipt["request_id"]}:{receipt["turn_id"]}:{receipt["turn_epoch"]}'.encode()).hexdigest()[:16]
                tail = document["transition_tail"]
                assert all(row["stage"] == "interactive.compaction" and row["execution_alias"] == alias for row in tail)
                rows = [row["compaction_admission"] for row in tail]
                raw = path.read_bytes()
                assert len(raw) <= capture.MAX_PROGRESS_RECEIPT_BYTES
                assert all(value.encode() not in raw for value in (_CANARY, selector, *selected.values(),
                    _IDENTITY["subject_id"], receipt["request_id"], receipt["turn_id"], receipt["turn_epoch"]))

                prepared = [row for row in rows if row["phase"] in {"preflight", "rewrite_planned"}]
                rejected = [row for row in rows if row["phase"] == "candidate_rejected"]
                assert [(row["plan_ordinal"], row["attempt"]) for row in prepared] == [(1, 1), (1, 2)]
                assert [(row["plan_ordinal"], row["attempt"]) for row in rejected] == [(1, 1), (1, 2)]
                assert supplied[0]["messages"][:2] == supplied[1]["messages"][:2]
                for plan, failure, wire, answer in zip(prepared, rejected, supplied, ((first, "stop"), second), strict=True):
                    hint = re.search(r"Aim for at most (\d+) UTF-8 bytes", wire["messages"][-1]["content"])
                    assert hint is not None
                    assert int(hint[1]) == plan["summary_size_hint_bytes"] == failure["summary_size_hint_bytes"]
                    assert failure["retain_percent"] == 15 and 0 < failure["fixed_floor_tokens"] <= failure["projected_floor_tokens"]
                    records = json.loads(wire["messages"][1]["content"].split("\n", 1)[1])
                    bodies = [record["message"]["content"] for record in records if record["kind"] == "assistant"]
                    assert bodies == [long_history, "An ordinary model reply."]
                    source_bytes = sum(len(text.strip().encode("utf-8")) for text in bodies)
                    target_bytes = source_bytes * 15 // 100
                    assert plan["source_body_bytes"] == failure["source_body_bytes"] == source_bytes
                    assert plan["target_body_bytes"] == failure["target_body_bytes"] == target_bytes
                    assert plan["body_target_met"] is None
                    candidate_bytes = len(answer[0].strip().encode("utf-8")) if answer[1] == "stop" else None
                    assert failure["candidate_summary_bytes"] == candidate_bytes
                    assert failure["body_target_met"] is (None if candidate_bytes is None else candidate_bytes <= target_bytes)
                assert 0 < prepared[1]["summary_size_hint_bytes"] <= prepared[0]["summary_size_hint_bytes"]
                assert rejected[0]["reason"] == "body_not_smaller_than_replaced_history"
                assert rejected[0]["candidate_well_formed"] is True
                assert rejected[0]["ceiling_exceeded"] is False and rejected[0]["no_net_gain"] is False
                if not outcomes:
                    assert rejected[1]["reason"] == "body_not_smaller_than_replaced_history"
                    assert rejected[1]["candidate_summary_bytes"] > rejected[1]["source_body_bytes"]
                    assert rejected[1]["ceiling_exceeded"] is False and rejected[1]["no_net_gain"] is False
                    compact(native, selected, unfinished)
                    assert reader.read_changed(path, identity) == (None, None)
                else:
                    assert rejected[1]["reason"] == "nonfinal_or_tool_response"
                    assert rejected[1]["candidate_well_formed"] is False
                    assert all(rejected[1][field] is None for field in ("candidate_after_tokens", "ceiling_exceeded", "no_net_gain"))
                outcomes.append(public)
    assert outcomes[0] == outcomes[1]


def test_expired_capture_and_unlisted_diagnostic_content_are_not_recorded(tmp_path, monkeypatch):
    _set_capture(monkeypatch, _uid(), capture._unix_ms() - 1)
    monkeypatch.setenv(capture.MANUAL_COMPACTION_SCOPE_ENV, "a" * 64)
    assert capture.ManualCompactionCapture.configured(tmp_path) is None
    assert not (tmp_path / "logs").exists()

    deadline = capture._unix_ms() + 60_000
    _set_capture(monkeypatch, _uid(), deadline)
    selector = capture.manual_compaction_scope_sha256(tmp_path, "project", "window", 3)
    monkeypatch.setenv(capture.MANUAL_COMPACTION_SCOPE_ENV, selector)
    armed = capture.ManualCompactionCapture.configured(tmp_path)
    assert armed is not None
    turn = SimpleNamespace(receipt={"action": "context.compact", "disposition": "accepted"}, binding=SimpleNamespace(child=None,
        read_continuation=lambda: None, _capture_compaction_owner=lambda: True, project_id="project",
        conversation_id="window", owner_epoch=3))
    monkeypatch.setattr(armed._journal, "_wall_clock_ms", lambda: deadline)
    try:
        assert armed.claim(turn) is None
        assert not (tmp_path / "logs").exists()
    finally:
        armed._journal.close()

    phase = "candidate_rejected"
    untrusted = {"phase": phase, "plan_ordinal": 1, "attempt": 2, "reason": _CANARY,
                 "candidate_summary_bytes": _CANARY, "text": _CANARY}
    produced = capture._bounded_progress({"compaction_admission": untrusted})["compaction_admission"]
    read = observer._project_progress({"transitions": [{"stage": "interactive.compaction", "execution_alias": "0" * 16,
        "outcome": phase, "cycle_ordinal": 1, "progress": {"compaction_admission": untrusted}}]})
    collected = read["transition_tail"][0]["compaction_admission"]
    assert produced == collected
    assert collected["reason"] is None and collected["candidate_summary_bytes"] is None and "text" not in collected
