import hashlib
import json
from threading import Event
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.workbench_conversation_control import (
    ACTION_REFS, DEFAULT_ACTIONS, SELECT_REF,
)
from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS, WORKBENCH_CONTROL_GROUP
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import scope
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_NAMES = {action: "wb_" + hashlib.sha256(ref.encode()).hexdigest()[:32]
          for ref, action in {**ACTION_REFS, SELECT_REF: "select"}.items()}
_COMMON = {*DEFAULT_ACTIONS, "select"}
_HISTORY_REF = next(ref for ref, action in ACTION_REFS.items() if action == "history")


def _sample(wire):
    return {action for action, name in _NAMES.items()
            if name in {tool["function"]["name"] for tool in wire.get("tools", ())}}


def _answer(text):
    return httpx.Response(200, json={"choices": [{"message": {"content": text}, "finish_reason": "stop"}]})


def _tool(wire, action, args):
    assert action in _sample(wire)
    call = {"id": "call-" + uuid4().hex, "type": "function", "function": {
        "name": _NAMES[action], "arguments": json.dumps(args),
    }}
    return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [call]},
                                                 "finish_reason": "tool_calls"}]})


class _Workbench:
    def __init__(self, fixture, monkeypatch):
        self.sidecar = fixture.sidecar
        self.access = {"state": "current", "revision": 21}
        self.access_checks = []
        host = self.sidecar._interactive_framework
        request = host._native_gateway.request

        def gateway(**fields):
            payload = fields["payload"]
            if fields["operation"] == SEQUENCE_CONTROL_ACCESS and payload["resource"] == "conversation":
                assert fields["parent_request_id"] == SEQUENCE_CONTROL_ACCESS
                assert payload["scope"]["subject_id"] == "control-fixture"
                assert payload["scope"]["owner_person_id"] == "local-person"
                self.access_checks.append(payload["scope"].copy())
                return dict(self.access)
            return request(**fields)

        monkeypatch.setattr(host._native_gateway, "request", gateway)
        assert {SELECT_REF, *ACTION_REFS} <= set(host._tool_options())

    def call(self, operation, **payload):
        result = _call(self.sidecar, NATIVE_INVOKE, {
            "owner_person_id": "local-person", "subject_id": "control-fixture", "workspace_id": "workbench",
            "identity_epoch": "control-test", "operation": operation, "payload": payload,
        })
        assert result.failure is None, (operation, result.failure)
        return result.completed

    def project(self, title):
        return self.call("conversation.framework.project.create", title=title, mutation_id=uuid4().hex)["project"]["project_id"]

    def session(self, project, title, *, mode="full"):
        return self.call("conversation.framework.session.create", mutation_id=uuid4().hex,
            project_id=project, title=title, permission_mode=mode)["session"]

    def start(self, row, text):
        return self.call("llm.interactive.turn.start", **scope(row), request_id=uuid4().hex, text=text)

    def events(self, row, predicate, *, after_sequence=0):
        cursor, events = after_sequence, []
        deadline = monotonic() + 40
        while monotonic() < deadline:
            page = self.call("llm.interactive.events.read", **scope(row), after_sequence=cursor, wait_ms=500)
            events.extend(page["events"])
            cursor = page["next_sequence"]
            if any(predicate(event) for event in events):
                return events
            assert not any(event["kind"] == "turn.state" and event["payload"]["state"] in {
                "failed", "unknown", "interrupted"} for event in events), events[-12:]
        pytest.fail(f"Missing event; last events: {events[-12:]}")

    def terminal(self, row, state="completed", *, after_sequence=0):
        return self.events(row, lambda event: event["kind"] == "turn.state" and event["payload"]["state"] == state,
                           after_sequence=after_sequence)

    def resolve(self, row, requires, decision="approve"):
        return self.call("conversation.framework.approval.resolve", **scope(row), decision=decision,
            **{key: requires[key] for key in ("approval_id", "permission_revision", "action_sha256")})["status"]

    def select_fixture_reviewer(self):
        def control(operation, **payload):
            result = _call(self.sidecar, operation, {"schema_version": "2.0", "operation": operation, **payload})
            assert result.failure is None, (operation, result.failure)
            return result.completed

        snapshot = control("llm.control.snapshot")
        reference = snapshot["model_settings"]["default_main_model_ref"]
        assert reference
        assert control("llm.control.apply", expected_settings_revision=snapshot["settings"]["settings_revision"],
            caller_idempotency_key=uuid4().hex, patch={"default_approval_model_ref": reference})["disposition"] == "applied"


def test_common_direct_tail_scoped_and_draft_submitted_via_original_start(tmp_path, monkeypatch):
    prompt = "Use Workbench control"
    draft = "Exactly one accepted draft submission"
    plan = []
    provider_wires = []
    target_messages = []
    release_target = Event()

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        if last.get("content") == draft:
            target_messages.append(last["content"])
            assert not _sample(wire)  # The delegated send does not convey a second control grant.
            assert release_target.wait(25), "Target provider did not receive the source completion signal."
            return _answer("Target finished independently.")
        provider_wires.append(wire)
        return plan.pop(0)(wire, last)

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Scoped project")
        foreign = wb.project("Not in first disclosure")
        source = wb.session(project, "Source")
        target = wb.session(project, "Requested target")
        wb.session(foreign, "No pre-approval disclosure")

        def targets(wire, last):
            assert _sample(wire) == _COMMON and last["content"] == prompt
            return _tool(wire, "targets", {})

        def status(wire, last):
            assert _sample(wire) == _COMMON
            value = json.loads(last["content"])["result"]
            assert {row["title"] for row in value["targets"]} == {"Source", "Requested target"}
            row = next(row for row in value["targets"] if row["title"] == "Requested target")
            assert row["link"].startswith("yichen://workbench/")
            assert {key: row[key] for key in scope(target)} == scope(target)
            return _tool(wire, "status", {**scope(target), "owner_epoch": row["owner_epoch"]})

        exact = {**scope(target), "owner_epoch": target["owner_epoch"]}

        def edit(wire, last):
            assert _sample(wire) == _COMMON
            value = json.loads(last["content"])["result"]
            assert value["draft"] == {"revision": 0, "byte_count": 0, "has_text": False, "send_pending": False}
            return _tool(wire, "draft_edit", {**exact, "expected_revision": 0, "text": draft})

        def select(wire, last):
            assert _sample(wire) == _COMMON
            assert json.loads(last["content"])["result"]["draft"]["revision"] == 1
            assert "text" not in json.loads(last["content"])["result"]["draft"]
            return _tool(wire, "select", {"actions": ["draft_send", "receipt"]})

        def draft_send(wire, last):
            assert _sample(wire) == _COMMON | {"draft_send", "receipt"}
            assert json.loads(last["content"])["result"] == {"selected": ["draft_send", "receipt"]}
            return _tool(wire, "draft_send", {**exact, "expected_revision": 1})

        accepted = []

        def receipt(wire, last):
            value = json.loads(last["content"])["result"]
            accepted.append(value["receipt"])
            assert value["receipt"]["disposition"] == "accepted" and "text" not in value["receipt"]
            return _tool(wire, "receipt", {**exact, "operation_id": value["operation_id"], "action": "draft_send"})

        def final(wire, last):
            assert json.loads(last["content"])["result"]["receipt"] == accepted[0]
            return _answer("Draft accepted, not a prediction of target completion.")

        plan.extend([targets, status, edit, select, draft_send, receipt, final])
        wb.start(source, prompt)
        try:
            result = wb.terminal(source)
            wb.access = {"state": "unavailable"}
        finally:
            release_target.set()
        other = wb.terminal(target)
        assert not plan and len(provider_wires) == 7
        assert provider_wires[0]["tools"] == provider_wires[3]["tools"]
        assert not any(event["kind"] == "approval.requested" for event in result)
        starts = [event["payload"] for event in other if event["kind"] == "turn.command"]
        assert len(starts) == 1 and starts[0]["turn_id"] == accepted[0]["turn_id"]
        assert target_messages == [draft] and all(check["project_id"] == project for check in wb.access_checks)


@pytest.mark.parametrize("withdrawn", [False, True])
def test_cross_project_read_requires_exact_approval_before_lookup_and_rechecks_switch(tmp_path, monkeypatch, withdrawn):
    seen = []
    proposed = {}

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        if last["role"] == "tool":
            seen.append(json.loads(last["content"]))
            return _answer("Observed only the authorized read.")
        return _tool(wire, "targets", proposed)

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        source = wb.session(wb.project("Scope source"), "Source", mode="user_approval")
        foreign = wb.project("Approved foreign project title")
        wb.session(foreign, "Authorized target")
        proposed.update(project_id=foreign)
        started = wb.start(source, "Find the expressly requested external target")
        records = wb.events(source, lambda event: event["kind"] == "approval.requested")
        pending = next(event["payload"] for event in records if event["kind"] == "approval.requested")
        assert pending["turn_id"] == started["turn_id"] and pending["mode"] == "user_approval"
        assert pending["preview"]["project_id"] == foreign and pending["preview"]["scope"] == "cross_project"
        assert "Approved foreign project title" not in json.dumps(pending) and not seen
        if withdrawn:
            wb.access = {"state": "unavailable"}
        assert wb.resolve(source, pending) == "approved"
        records = wb.terminal(source, "failed" if withdrawn else "completed")
        if withdrawn:
            assert not seen
            assert any(event["kind"] == "tool.state" and event["payload"]["state"] == "denied" for event in records)
            assert any(event["kind"] == "turn.state" and event["payload"].get("code") ==
                       "llm.interactive.sequence_catalog_changed" for event in records)
        else:
            assert [row["title"] for row in seen[0]["result"]["targets"]] == ["Authorized target"]


@pytest.mark.parametrize(("mode", "relationship", "decision"), [
    pytest.param("user_approval", "current", None, id="current-ordinary-no-approval"),
    pytest.param("user_approval", "sibling", "approve", id="same-project-ordinary-approved"),
    pytest.param("user_approval", "sibling", "deny", id="same-project-ordinary-denied"),
    pytest.param("auto_review", "sibling", None, id="same-project-reviewer-approved"),
    pytest.param("full", "sibling", None, id="same-project-full-no-approval"),
    pytest.param("full", "stale_epoch", None, id="full-does-not-override-target-epoch"),
])
def test_legacy_history_read_modes_and_private_result_lifetime(tmp_path, monkeypatch, mode, relationship, decision):
    seed = "History fixture user marker 1315-D"
    reply = "History fixture assistant marker 9463-B"
    question = "Read the exact conversation history"
    answer = "Finished checking the requested history."
    next_question = "Continue without issuing a new read"
    readable = relationship != "stale_epoch" and decision != "deny"
    transient = readable and relationship == "sibling"
    exact, own = {}, {}
    requests, results, reviews, resumed = [], [], [], []

    def assert_no_target_text(value):
        encoded = json.dumps(value)
        assert seed not in encoded and reply not in encoded

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        if last["role"] == "tool":
            results.append(wire)
            if transient and len(results) == 1:
                return _tool(wire, "status", own)
            return _answer(answer)
        assert last["role"] == "user"
        if last["content"] == seed:
            return _answer(reply)
        if last["content"] == question:
            requests.append(wire)
            return _tool(wire, "history", {**exact, "limit": 24})
        if last["content"] == next_question:
            resumed.append(wire)
            return _answer("Continued using the source conversation only.")
        assert mode == "auto_review" and not wire.get("tools")
        review = json.loads(last["content"])
        assert review["tool"] == _HISTORY_REF and review["owner_authorization"] == "within_owner_ceiling"
        assert_no_target_text(wire)
        reviews.append(review)
        return _answer(json.dumps({"decision": "approve", **{
            key: review[key] for key in ("approval_id", "permission_revision", "action_sha256")}}))

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Shared project, distinct conversations")
        source = wb.session(project, "Reader", mode=mode)
        target = source if relationship == "current" else wb.session(project, "Target with prior content")
        own.update(**scope(source), owner_epoch=source["owner_epoch"])
        exact.update(**scope(target), owner_epoch=target["owner_epoch"] + int(relationship == "stale_epoch"))
        wb.start(target, seed)
        seeded = wb.terminal(target)
        after = seeded[-1]["sequence"] if target is source else 0
        if mode == "auto_review":
            wb.select_fixture_reviewer()

        started = wb.start(source, question)
        if decision is not None:
            waiting = wb.events(source, lambda event: event["kind"] == "approval.requested", after_sequence=after)
            pending = next(event["payload"] for event in waiting if event["kind"] == "approval.requested")
            assert pending["turn_id"] == started["turn_id"] and pending["mode"] == "user_approval"
            assert not results
            assert_no_target_text(pending)
            assert wb.resolve(source, pending, decision) == ("approved" if decision == "approve" else "denied")

        records = wb.terminal(source, after_sequence=after)
        approvals = [event["payload"] for event in records if event["kind"] == "approval.requested"]
        if decision is not None or mode == "auto_review":
            [approval] = approvals
            assert approval["turn_id"] == started["turn_id"] and approval["mode"] == mode
            assert approval["preview"]["scope"] == "cross_conversation"
            assert {key: approval["preview"][key] for key in exact} == exact
            assert_no_target_text(approval)
            expected = ["denied"] if decision == "deny" else ["approved", "consumed"]
            assert [event["payload"]["status"] for event in records if event["kind"] == "approval.resolved"] == expected
            if mode == "auto_review":
                [review] = reviews
                assert review["approval_id"] == approval["approval_id"] and review["preview"] == approval["preview"]
        else:
            assert not approvals
        if mode != "auto_review":
            assert not reviews

        [first] = requests
        initial, *later = results
        first_tool = initial["messages"][-1]
        result = json.loads(first_tool["content"])
        if relationship != "current":
            assert_no_target_text(first)
            assert_no_target_text(records)
        if readable:
            assert result["status"] == "succeeded" and result["executed"] is True
            content = [(row["role"], row["text"]) for row in result["result"]["messages"]]
            assert [(role, text) for role, text in content if text in {seed, reply}] == [("user", seed), ("assistant", reply)]
        elif decision == "deny":
            assert result["error"] == "tool_denied" and result["reason_code"] == "approval_denied"
            assert result["executed"] is False
            assert_no_target_text(initial)
        else:
            assert result["error"]["code"] == "conversation.framework.workbench_control_target_denied"
            assert result["executed"] is False and result["outcome_known"] is True
            assert_no_target_text(initial)

        if transient:
            [same_turn] = later
            [removed] = [part for part in same_turn["messages"] if part.get("tool_call_id") == first_tool["tool_call_id"]]
            assert json.loads(removed["content"]) == {"status": "private_history_read_not_retained"}
            assert_no_target_text(same_turn)

            wb.access = {"state": "unavailable"}
            wb.start(source, next_question)
            wb.terminal(source, after_sequence=records[-1]["sequence"])
            [replayed] = resumed
            assert not _sample(replayed)
            assert any(part.get("content") == answer for part in replayed["messages"])
            assert_no_target_text(replayed)
        else:
            assert not later and not resumed


@pytest.mark.parametrize("legacy_explicit_off", [False, True])
def test_real_sequence_switches_are_independent_and_pins_do_not_revive(tmp_path, legacy_explicit_off):
    from core.beichen_hub import CapabilityRegistry, JsonPersonaStateStore, RuntimeStateConfig, RuntimeStateService
    from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
    from core.beichen_hub.capabilities.workbench_control import WorkbenchControlCapabilityProvider
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
    from core.beichen_hub.sequence_protocol.shared_mcp_broker import SharedMcpBroker
    from core.beichen_hub.sidecar_protocol import SidecarHostGateway

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    registry = CapabilityRegistry(providers=(WorkbenchControlCapabilityProvider(None),),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        disclosure_directory=CapabilityDisclosureDirectory(state.capability_directory))
    broker = None
    try:
        registry.start()
        owner = object()
        author = SimpleNamespace(binding_resolver=SimpleNamespace(mcp_owner=owner))
        access = SequenceResourcesAccess(state, author, None, registry)
        application = SimpleNamespace(tool_package_author=author, managed_mcp_owner=owner, runtime_state=state,
                                      sequence_resources_access=access)
        broker = SharedMcpBroker(application, SidecarHostGateway(), native_owner_person="local-person")
        native = dict(owner_person_id="local-person", subject_id="control-fixture", workspace_id="workbench",
            identity_epoch="control-test", project_id=uuid4().hex, conversation_id=uuid4().hex,
            owner_epoch=0, workbench_worker="local-person:1")
        target = {"kind": "tool_group", "id": WORKBENCH_CONTROL_GROUP}

        def query(**fields):
            return broker.handle("mcp_offer", {"workbench_control": {"resource": "conversation", "scope": {**native, **fields}}})

        def flags(beichen, workbench, changed_field):
            return access.set_flags(operation_id=uuid4().hex, actor_id="local-person", caller="native_admin",
                target=target, flags={"beichen": beichen, "workbench": workbench}, changed_field=changed_field,
                expected_revision=access.visibility_revision(), authorize=lambda *_: True)["revision"]

        initial_revision = 0
        if legacy_explicit_off:
            # The original default was OFF, so the old writer can retain only
            # a revision-zero receipt, with no override row to apply.
            legacy = state.create_sequence_caller_access_store(
                resolve_defaults=lambda _target: {"beichen": True, "workbench": False})
            old = legacy.set_flags(operation_id="legacy-explicit-off", actor_id="local-person", caller="native_admin",
                target=target, flags={"beichen": True, "workbench": False}, changed_field="workbench",
                expected_revision=0, authorize=lambda *_: True)
            assert old["revision"] == 0 and not old["changed"]
            assert query() == {"state": "unavailable"}
            initial_revision = flags(True, True, "workbench")
            assert initial_revision == 1
        initial = {"state": "current", "revision": initial_revision}
        assert query() == initial
        assert query(owner_person_id="unrelated") == {"state": "unavailable"}
        assert query(issued_tool="forged") == {"state": "rejected"}
        flags(False, True, "beichen")
        assert query() == initial and not access.allows("beichen", target, "default_injection")
        assert access.allows("beichen", target, "use")  # Ordinary Beichen exact discovery keeps its own authorization.
        flags(False, False, "workbench")
        assert query() == {"state": "unavailable"}
        restored = flags(False, True, "workbench")
        assert query() == {"state": "current", "revision": restored}
        flags(True, True, "beichen")
        assert query() == {"state": "current", "revision": restored}
    finally:
        if broker is not None:
            broker.close()
        registry.stop()
        state.stop()
