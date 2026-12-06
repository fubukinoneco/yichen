"""Same-turn web material through the real interactive owner and tool gateway."""
from __future__ import annotations

from dataclasses import replace
from hashlib import sha256
import json
import multiprocessing
from threading import Event
from time import monotonic
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.contracts import FrameworkActor
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE, NATIVE_ROUTE
from core.yichen_llm_workbench.contracts import WebSearchSettingsConfig
from core.yichen_llm_workbench.search import WebSearchService
from core.yichen_llm_workbench.v2.agent_runtime import context as interactive_context
from core.yichen_llm_workbench.v2.contracts import ArtifactRef, canonical_json_bytes
from core.yichen_llm_workbench.v2.kernel import WorkbenchV2ProductionKernel
from core.yichen_llm_workbench.v2.sequence_external_transport import SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE
from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentTaskToolRuntime
from core.yichen_llm_workbench.v2.task_runtime_web_body import (
    WEB_BODY_DESCRIPTOR_REF, WEB_BODY_MEDIA_TYPE, WEB_BODY_UNAVAILABLE,
    project_web_body_chunk, project_web_body_open, web_body_snapshot,
)
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF
from core.yichen_llm_workbench.web_open import ManagedProcessWebSupervisor, WebOpenService
from core.yichen_llm_workbench.web_policy import WebOpenLimits
from core.yichen_llm_workbench.web_readers import ManagedBuiltinWebReader

from ..v2.test_sidecar_runtime import _call
from ..web_worker_fixtures import AllowRobotsPolicy, BoundedResolver, FixturePageTransport
from .current_kernel_fixture import current_kernel_fixture


class _CountedWebPage(FixturePageTransport):
    def __init__(self, body, calls):
        super().__init__(body, content_type="text/plain; charset=utf-8")
        self.calls = calls

    def fetch(self, target, **kwargs):
        with self.calls.get_lock():
            self.calls.value += 1
        if target.request_target.startswith("/short"):
            return FixturePageTransport(b"End.", content_type="text/plain; charset=utf-8").fetch(target, **kwargs)
        return super().fetch(target, **kwargs)


def _tool_wire_name(ref):
    return "wb_" + sha256(ref.encode()).hexdigest()[:32]


def _reply(text="Checked the saved web body.", *, ref=None, arguments=None):
    message, reason = {"content": text}, "stop"
    if ref is not None:
        reason = "tool_calls"
        message = {"content": "", "tool_calls": [{
            "id": "call-" + uuid4().hex, "type": "function",
            "function": {"name": _tool_wire_name(ref), "arguments": json.dumps(arguments)},
        }]}
    return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132}})


def _read_args(receipt, *, offset=None):
    return {"source_artifact": receipt["source_artifact"],
            "offset_characters": receipt["next_offset_characters"] if offset is None else offset}


def test_current_web_body_pages_preserve_exact_unicode_ranges_after_redaction():
    # A secret split across chunk boundaries must not leak as two innocent
    # fragments. The short result must preserve its actual last character.
    text = "x" * 4091 + " password=fixture-secret " + "\U0001f321" * 4_200 + "!"
    payload = {"disposition": "response_too_large_but_indexed", "parser_input_truncated": True,
        "body_coverage": 1.0, "normalized_text": text, "final_url": "https://example.test/page?token=fixture-url"}
    source, body, encoded = web_body_snapshot(payload)
    digest = sha256(encoded).hexdigest()
    artifact = ArtifactRef(artifact_ref=f"artifact:{digest}", sha256=digest,
                           media_type=WEB_BODY_MEDIA_TYPE, size_bytes=len(encoded))
    model_body = text.replace("fixture-secret", "[redacted]")
    assert json.loads(encoded)["normalized_text"] == model_body
    page = project_web_body_open(payload, source, body, artifact=artifact, storage_status="saved")
    parts = []
    while True:
        assert page["body_offset_characters"] == sum(map(len, parts))
        assert page["final_url"] == "https://example.test"
        assert page["source_complete"] is False and page["parser_input_truncated"] is True
        assert page["body_redacted"] is True
        assert type(page["body_coverage"]) is float and page["body_coverage"] == 1.0
        assert len(canonical_json_bytes(page["body_excerpt"])) <= 8 * 1024 + 2
        parts.append(page["body_excerpt"])
        offset = page["next_offset_characters"]
        if offset is None:
            break
        page = project_web_body_chunk(encoded, offset=offset, artifact=artifact)
    combined = "".join(parts)
    assert combined == model_body
    assert project_web_body_chunk(encoded, offset=len(combined), artifact=artifact) is None
    assert project_web_body_chunk(encoded, offset=-1, artifact=artifact) is None
    short = dict(payload, normalized_text="End.", disposition="succeeded", parser_input_truncated=False)
    source, body, _ = web_body_snapshot(short)
    projection = project_web_body_open(short, source, body, artifact=None, storage_status="storage_unavailable")
    assert (projection["body_excerpt"], projection["body_truncated"], projection["source_complete"]) == ("End.", False, True)
    assert projection["body_redacted"] is False
    assert projection["next_offset_characters"] is None and projection["source_artifact"] is None


@pytest.mark.parametrize("revoked", [False, True], ids=["expiry-and-accounting", "revoked-during-read"])
def test_current_web_body_uses_real_owner_and_canonical_artifact(tmp_path, monkeypatch, revoked):
    text = "A" * 3_900 + " " + "\u6c34\U0001f321" * 1_100 + " final."
    parser_bytes = len(text.encode())
    calls = multiprocessing.get_context("spawn").Value("i", 0)
    long_url = "https://example.test/long?token=hidden-url"
    short_url = "https://example.test/short"
    saved, receipts, results, reads, commits, compactions = [], [], [], [], [], []
    phase, read_started, finish_read = ["collect"], Event(), Event()

    def build_web(_):
        return WebSearchService(WebSearchSettingsConfig(), so360_runner=lambda *_: []), WebOpenService(
            limits=WebOpenLimits(max_parser_bytes=parser_bytes),
            transport=_CountedWebPage((text + " unparsed tail.").encode(), calls),
            resolver=BoundedResolver(), readers=ManagedBuiltinWebReader(), robots_policy=AllowRobotsPolicy(),
            supervisor=ManagedProcessWebSupervisor(),
        )

    # Fixture substitutes external web transport and provider HTTP, not the
    # native permission owner, tool dispatch, file store, or budget machinery.
    monkeypatch.setattr(WorkbenchV2ProductionKernel, "_build_managed_web_services", build_web)
    if not revoked:
        limits = interactive_context.context_limits
        # Exercise real checkpointing without incidental pressure from unrelated tool schemas.
        monkeypatch.setattr(interactive_context, "context_limits",
                            lambda *args, **kwargs: replace(limits(*args, **kwargs), soft_limit_tokens=3200))
    original_execute = CurrentTaskToolRuntime.execute

    def observe_execute(runtime, **kwargs):
        result = original_execute(runtime, **kwargs)
        if kwargs["descriptor_ref"] in {WEB_OPEN_DESCRIPTOR_REF, WEB_BODY_DESCRIPTOR_REF}:
            results.append((kwargs["token"].execution_id, result))
        return result

    monkeypatch.setattr(CurrentTaskToolRuntime, "execute", observe_execute)
    original_read = CurrentTaskArtifactStore.read_artifact
    original_write = CurrentTaskArtifactStore._put_verified_artifact

    def read(store, execution, artifact):
        reads.append((execution, artifact))
        value = original_read(store, execution, artifact)
        if revoked and phase[0] == "collect":
            read_started.set()
            assert finish_read.wait(4), "test did not release the late read"
        return value

    def write(store, execution, payload, **kwargs):
        artifact, created = original_write(store, execution, payload, **kwargs)
        commits.append((execution, artifact, created))
        return artifact, created

    monkeypatch.setattr(CurrentTaskArtifactStore, "read_artifact", read)
    monkeypatch.setattr(CurrentTaskArtifactStore, "_put_verified_artifact", write)

    def respond(request):
        wire = json.loads(request.content)
        if not wire.get("tools"):
            assert "context checkpoint" in wire["messages"][0]["content"]
            compactions.append(phase[0])
            return _reply("Keep reading the current quick-web source. No external action is needed for its saved body.")
        assert {_tool_wire_name(ref) for ref in (WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF, WEB_BODY_DESCRIPTOR_REF)} <= {
            entry["function"]["name"] for entry in wire["tools"]
        }
        last = wire["messages"][-1]
        if phase[0] in {"expired", "deleted"}:
            if last["role"] != "tool":
                return _reply(ref=WEB_BODY_DESCRIPTOR_REF, arguments=_read_args(saved[0]))
            receipts.append((phase[0], json.loads(last["content"])))
            return _reply()
        if last["role"] != "tool":
            return _reply(ref=WEB_OPEN_DESCRIPTOR_REF, arguments={"url": long_url})
        receipt = json.loads(last["content"])
        receipts.append((phase[0], receipt))
        result = receipt["result"]
        if revoked:
            if result["kind"] == "web_open_projection":
                saved.append(result)
                return _reply(ref=WEB_BODY_DESCRIPTOR_REF, arguments=_read_args(result))
            pytest.fail("revoked turn must not get another physical model request")
        count = len(receipts)
        if count == 1:
            saved.append(result)
            return _reply(ref=WEB_BODY_DESCRIPTOR_REF, arguments=_read_args(result))
        if result["kind"] == "web_open_projection" and result["source_artifact"] == saved[0]["source_artifact"]:
            return _reply(ref=WEB_OPEN_DESCRIPTOR_REF, arguments={"url": short_url})
        if result.get("next_offset_characters") is not None:
            return _reply(ref=WEB_BODY_DESCRIPTOR_REF, arguments=_read_args(result))
        if result["kind"] == "web_body_chunk" and result.get("body_excerpt") is not None:
            return _reply(ref=WEB_BODY_DESCRIPTOR_REF, arguments=_read_args(result, offset=len(text)))
        if result.get("failure_code") == "web_body_offset_out_of_range":
            return _reply(ref=WEB_OPEN_DESCRIPTOR_REF, arguments={"url": long_url})
        assert result["body_excerpt"] == "End."
        return _reply()

    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway

    def host_call(_self, *, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (NATIVE_ROUTE, NATIVE_CALLBACK):
            assert payload["action"] == "browser.close_owned"
            return {"closed": 0}
        assert (parent_request_id, operation) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION)
        assert payload["kind"] == "discover"
        return {"state": "unavailable"}

    monkeypatch.setattr(SidecarHostGateway, "request", host_call)
    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        assert WEB_BODY_DESCRIPTOR_REF not in fixture.sidecar._interactive_tool_refs()
        assert WEB_BODY_DESCRIPTOR_REF not in {descriptor.descriptor_ref for descriptor in
            fixture.kernel.configuration.tool_registry.management_snapshot.descriptors}
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(framework, "_tool_options", lambda: (WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF))

        def native(operation, payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "web-body-fixture",
                "workspace_id": "workbench", "identity_epoch": "web-body-local",
                "operation": operation, "payload": payload,
            })
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        def session():
            row = native("conversation.framework.session.create", {"mutation_id": uuid4().hex,
                "project_id": None, "title": "Web body fixture", "permission_mode": "full"})["session"]
            return row, {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

        def start(scope):
            return native("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex,
                "text": "Read the webpage and check its saved body."})

        def terminal(scope, turn):
            cursor, last = 0, []
            deadline = monotonic() + 45
            while monotonic() < deadline:
                page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
                cursor = page["next_sequence"]
                last.extend(page["events"])
                for event in page["events"]:
                    if event["kind"] == "turn.state" and event["payload"]["turn_id"] == turn["turn_id"]:
                        if event["payload"]["state"] in {"completed", "failed", "interrupted", "unknown"}:
                            return event["payload"]
            pytest.fail(f"No terminal event: {last[-8:]!r}")

        row, scope = session()
        if revoked:
            member = FrameworkActor("web-body-fixture-member", "workbench")
            invocation = {"owner_person_id": "local-person", "subject_id": "web-body-fixture",
                "workspace_id": "workbench", "identity_epoch": "web-body-local",
                "operation": "llm.interactive.events.read", "payload": scope}
            with framework.invocation(invocation):
                framework.set_grant(**scope, subject_id=member.subject_id, rights=frozenset({"read"}),
                                    expected_revision=row["revision"], registered_actor=member)
        turn = start(scope)
        execution = "interactive-" + turn["turn_id"]
        admitted = fixture.kernel._interactive_effect_bindings[execution]
        if revoked:
            try:
                assert read_started.wait(25), (results, receipts)
                with framework.invocation(invocation):
                    framework.set_grant(**scope, subject_id=member.subject_id, rights=frozenset(),
                                        expected_revision=row["revision"] + 1)
            finally:
                finish_read.set()
            assert terminal(scope, turn)["state"] in {"failed", "interrupted"}
            admitted.future.result(timeout=5)
            assert len(fixture.calls) == 2
            _, late = results[-1]
            assert late.outcome.executed and late.outcome.outcome_known
            assert late.error_code == WEB_BODY_UNAVAILABLE and "body_excerpt" not in late.model_content["result"]
            assert late.outcome.cumulative_usage.artifact_bytes.value == late.outcome.cumulative_usage.page_reads.value == 0
            assert calls.value == len(reads) == len(commits) == 1
            return

        state = terminal(scope, turn)
        admitted.future.result(timeout=5)
        assert state["state"] == "completed", (state, results, receipts)
        pieces = [receipts[0][1]["result"], *(receipt["result"] for _, receipt in receipts[1:]
            if receipt["result"]["kind"] == "web_body_chunk" and "body_excerpt" in receipt["result"])]
        assert "".join(item["body_excerpt"] for item in pieces) == text
        assert all(item["source_complete"] is False and item["body_coverage"] == 1.0 for item in pieces)
        assert pieces[-1]["next_offset_characters"] is None
        assert all("hidden-url" not in json.dumps(item) for item in pieces)
        open_result = results[0][1]
        [artifact] = open_result.artifacts
        [proof] = open_result.outcome.canonical_artifact_commits
        assert proof.artifact == artifact and proof.read_back_verified
        assert open_result.outcome.cumulative_usage.artifact_bytes.value == artifact.size_bytes
        assert open_result.outcome.cumulative_usage.page_reads.value == 1
        assert "normalized_text" not in open_result.outcome.payload and "raw_body_base64" not in open_result.outcome.payload
        for _, result in (item for item in results if item[1].request.descriptor_ref == WEB_BODY_DESCRIPTOR_REF):
            assert result.outcome.cumulative_usage.artifact_bytes.value == result.outcome.cumulative_usage.page_reads.value == 0
            assert result.outcome.cumulative_usage.search_queries.value == result.outcome.cumulative_usage.site_rate_units.value == 0
            assert result.outcome.cumulative_usage.tool_cost_units.value == 1
            assert result.outcome.cumulative_usage.model_projection_bytes.value == len(canonical_json_bytes(result.model_content))
            assert result.artifacts == ()
        assert all(issued == execution for issued, _ in reads)
        assert calls.value == len(commits) == 3
        assert [created for _, _, created in commits] == [True, False, True]
        reopened = results[-2][1]
        assert reopened.artifacts == (artifact,) and reopened.outcome.cumulative_usage.artifact_bytes.value == 0
        assert reopened.outcome.cumulative_usage.page_reads.value == 1
        assert compactions, "body authorization must survive a genuine in-turn checkpoint"
        assert execution not in fixture.kernel._current_tool_runtime._web_body_refs
        prior_reads = len(reads)

        phase[0] = "expired"
        assert terminal(scope, start(scope))["state"] == "completed"
        assert receipts[-1][1]["error"] == WEB_BODY_UNAVAILABLE
        assert len(reads) == prior_reads
        native("conversation.framework.session.delete", {**scope, "mutation_id": uuid4().hex,
            "expected_revision": row["revision"], "expected_owner_epoch": row["owner_epoch"]})
        assert fixture.kernel.artifact_store._path(execution, artifact.sha256).is_file()
        phase[0] = "deleted"
        _, other_scope = session()
        assert terminal(other_scope, start(other_scope))["state"] == "completed"
        assert receipts[-1][1]["error"] == WEB_BODY_UNAVAILABLE
        assert len(reads) == prior_reads and calls.value == len(commits) == 3
