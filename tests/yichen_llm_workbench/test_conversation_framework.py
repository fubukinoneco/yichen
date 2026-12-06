from __future__ import annotations

from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import replace
from threading import Event
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, DirectoryGrant, FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework.attachments import AttachmentError, ConversationAttachments, SelectedFile
from core.conversation_framework.contracts import ApprovalReviewDecision
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial


PREFIX = "conversation.framework."
WORKSPACE = "test-source-workspace"
MODEL = "model-chat"
REVIEW_MODEL = "service-review-model"
TOOL = "test.tool.read"


class Host:
    def __init__(self, root, **options):
        self.root = root
        self.actor = FrameworkActor("owner", WORKSPACE, core_admin=True)
        self.roster = {(self.actor.subject_id, self.actor.workspace_id): self.actor}
        self.models = (MODEL, "another-model")
        self.options = options
        self.reopen()

    def reopen(self):
        self.owner = ConversationFramework(self.root, resolve_actor=lambda: self.actor,
            resolve_bound_actor=lambda subject, workspace: self.roster.get((subject, workspace)),
            model_options=lambda: self.models, **self.options)

    def call(self, operation, /, **payload):
        return self.owner.dispatch(PREFIX + operation, payload)

    def create(self, mode="user_approval", project_id=None, title="Conversation"):
        return self.call("session.create", mutation_id=uid(), project_id=project_id,
                         title=title, permission_mode=mode)["session"]

    def login(self, actor):
        self.actor = actor
        self.roster[actor.subject_id, actor.workspace_id] = actor


def uid():
    return uuid4().hex


def scope(row):
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


def start(binding):
    command = {"request_id": uid(), "request_sha256": "a" * 64, "turn_id": uid(), "turn_epoch": uid(),
               "action": "start", "disposition": "accepted", "model_option_ref": MODEL, "text": "test"}
    binding.append_event(uid(), "turn.command", command)
    binding.transition(command["turn_id"], "queued")
    binding.transition(command["turn_id"], "running")
    binding.append_event(uid(), "turn.state", {**{key: command[key] for key in ("turn_id", "turn_epoch")}, "state": "running"})
    return command


def test_child_binding_reopens_only_records_and_browser_requires_explicit_ceiling(tmp_path):
    from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
    from core.yichen_llm_workbench.v2.browser_service_transport import _CONVERSATION_BROWSER_HANDLERS

    browser = next(iter(_CONVERSATION_BROWSER_HANDLERS))
    host = Host(tmp_path / "framework", tool_options=lambda: (AGENT_DESCRIPTOR_REF, browser))
    admitted = []
    try:
        row = host.create(mode="full")
        binding = host.owner.issue_binding(**scope(row))
        root = start(binding)

        def launch(child, request):
            admitted.append(child)
            receipt = {"request_id": request.request_id, "request_sha256": "a" * 64,
                       "turn_id": uid(), "turn_epoch": uid(), "action": "start", "disposition": "accepted",
                       "model_option_ref": MODEL, "text": request.text}
            child.append_event(uid(), "turn.command", receipt)
            child.transition(receipt["turn_id"], "queued")
            child.append_event(uid(), "turn.state", {"turn_id": receipt["turn_id"],
                "turn_epoch": receipt["turn_epoch"], "state": "queued"})
            return receipt

        def spawn(**options):
            return host.owner.execute_agent_effect(binding, root["turn_id"], uid(),
                {"action": "spawn", "text": "bounded assignment", **options}, launch=launch)

        first = spawn().payload["agent"]["agent_uid"]
        second = spawn(tool_refs=[browser]).payload["agent"]["agent_uid"]
        assert admitted[0].tool_refs == (AGENT_DESCRIPTOR_REF,)
        assert admitted[1].tool_refs == (browser,)
        assert admitted[0].conversation_id == first and admitted[1].conversation_id == second
        with pytest.raises(FrameworkError, match="agent_denied"):
            spawn(tool_refs=["unpublished-descriptor"])
        assert len(admitted) == 2

        host.owner.close()
        host.reopen()
        assert not host.owner.validate_binding(admitted[0])
        view = host.call("agent.view", **scope(row))
        assert {item["agent_uid"]: item["state"] for item in view["children"]} == {
            first: "unknown", second: "unknown",
        }
        assert len(admitted) == 2  # No restart dispatch or mailbox replay.
        with pytest.raises(FrameworkError, match="session_denied"):
            host.owner.issue_binding(row["project_id"], first)
    finally:
        host.owner.close()


def pending_event(host, row):
    return next(event["payload"] for event in host.owner.read_events(**scope(row))["events"]
                if event["kind"] == "approval.requested")


def resolve(host, row, pending, decision="approve", **overrides):
    args = {**scope(row), **{key: pending[key] for key in ("approval_id", "action_sha256", "permission_revision")},
            "decision": decision, **overrides}
    return host.call("approval.resolve", **args)


@pytest.fixture
def approval_clock(monkeypatch):
    from core.conversation_framework import owner

    class Clock:
        seconds = 100.0
        timers = []

        def now(self):
            return 1_800_000_000_000 + int(self.seconds * 1000)

    clock = Clock()

    class ScheduledTimer:
        def __init__(self, delay, callback, args):
            self.delay = delay
            self.callback = callback
            self.args = args
            self.started = self.cancelled = False
            clock.timers.append(self)

        def start(self):
            self.started = True

        def cancel(self):
            self.cancelled = True

        def fire(self):
            self.callback(*self.args)

    monkeypatch.setattr(owner, "_now", clock.now)
    monkeypatch.setattr(owner, "monotonic", lambda: clock.seconds)
    monkeypatch.setattr(owner, "Timer", ScheduledTimer)
    return clock


def test_directory_receipts_persist_and_delete_only_internal_records(tmp_path):
    external = tmp_path / "external"
    external.mkdir()
    original = external / "keep.txt"
    original.write_text("business file", encoding="utf-8")
    proof, grant = uid(), uid()
    cleaned = []
    host = Host(tmp_path / "framework", delete_owned_attachments=cleaned.append,
                resolve_directory_selection=lambda actor, ref, project_id: DirectoryGrant(grant) if ref == proof else None)
    try:
        request = {"mutation_id": uid(), "title": "Project", "directory_selection_ref": proof}
        project = host.call("project.create", **request)["project"]
        assert project["has_directory"]
        assert host.call("project.create", **request)["project"] == project
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            host.call("project.create", **{**request, "title": "Changed"})
        with pytest.raises(FrameworkError, match="request_invalid"):
            host.call("project.create", mutation_id=uid(), title="Spoof", directory=str(external))
        project = host.call("project.rename", mutation_id=uid(), project_id=project["project_id"],
                            expected_revision=project["revision"], title="Renamed project")["project"]
        explicit = host.create(project_id=project["project_id"])
        logical = host.create()
        other = host.create()
        assert logical["project_id"] != other["project_id"] != explicit["project_id"]
        assert [item["project_id"] for item in host.call("project.list")["projects"]] == [project["project_id"]]
        explicit = host.call("session.rename", mutation_id=uid(), **scope(explicit),
                             expected_revision=explicit["revision"], title="New title")["session"]
        binding = host.owner.issue_binding(**scope(explicit))
        binding.append_event(uid(), "message", {"role": "user", "text": "permanent"})
        host.owner.close()
        host.reopen()
        assert host.owner.read_events(**scope(explicit))["events"][0]["payload"]["text"] == "permanent"
        assert host.call("session.list", project_id=project["project_id"])["sessions"][0]["title"] == "New title"
        with pytest.raises(FrameworkError, match="request_invalid"):
            host.call("project.delete", mutation_id=uid(), project_id=project["project_id"],
                      expected_revision=project["revision"], confirm_internal_only=1)
        delete_request = {"mutation_id": uid(), "project_id": project["project_id"],
                          "expected_revision": project["revision"], "confirm_internal_only": True}
        deleted = host.call("project.delete", **delete_request)
        assert host.call("project.delete", **delete_request) == deleted
        assert cleaned == [scope(explicit)["conversation_id"]]
        assert original.read_text(encoding="utf-8") == "business file"
        assert not (host.root / "history" / scope(explicit)["conversation_id"]).exists()
        assert len(host.call("session.list")["sessions"]) == 2
    finally:
        host.owner.close()


def test_directory_receipt_only_projects_an_exact_current_result(tmp_path):
    created = []

    def create_directory(_actor, project_id):
        created.append(project_id)
        return DirectoryGrant(uid(), str(tmp_path / "private-path"))

    host = Host(tmp_path, create_internal_directory=create_directory)
    try:
        request = {"mutation_id": uid(), "title": " Original title "}
        lookup = {"operation": "project.create", "request": request}
        assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}
        assert created == [] and not (host.root / "directory.json").exists()
        project = host.call("project.create", **request)["project"]
        project_id = project["project_id"]
        assert project["directory_display_path"] is not None
        receipt = {"status": "committed", "project_id": project_id, "conversation_id": None}
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            host.call("mutation.receipt", operation="project.create", request={**request, "title": "Different"})
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            host.call("mutation.receipt", operation="project.rename", request={**request, "project_id": project_id,
                      "expected_revision": 1})
        with pytest.raises(FrameworkError, match="request_invalid"):
            host.call("mutation.receipt", operation="project.delete", request={"mutation_id": uid(),
                      "project_id": project_id, "expected_revision": 1, "confirm_internal_only": 1})
        before = (host.root / "directory.json").read_bytes()
        assert host.call("mutation.receipt", operation="project.create",
                         request={**request, "title": "Original title", "parent_project_id": None}) == receipt
        assert (host.root / "directory.json").read_bytes() == before and created == [project_id]
        host.owner.close()
        host.reopen()
        assert host.call("mutation.receipt", **lookup) == receipt
        actor = host.actor
        for foreign in (replace(actor, subject_id="other-user"), replace(actor, workspace_id="other-workspace")):
            host.login(foreign)
            assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}
        host.login(replace(actor, core_admin=False))
        with pytest.raises(FrameworkError, match="project_denied"):
            host.call("mutation.receipt", **lookup)
    finally:
        host.owner.close()


def test_directory_receipt_never_publishes_a_preparing_session(tmp_path, monkeypatch):
    host = Host(tmp_path)
    try:
        request = {"mutation_id": uid(), "project_id": None, "title": "Preparing session"}
        lookup = {"operation": "session.create", "request": request}

        def fail_create(_conversation_id):
            raise OSError("interrupted before history setup")

        with monkeypatch.context() as failure:
            failure.setattr(host.owner._history, "ensure_empty", fail_create)
            with pytest.raises(FrameworkError, match="session_create_unknown"):
                host.call("session.create", **request)
        state = (host.root / "directory.json").read_bytes()
        assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}
        assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}
        assert host.call("session.list")["sessions"] == []
        assert (host.root / "directory.json").read_bytes() == state
        host.owner.close()
        host.reopen()
        assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}

        # The explicitly invoked original command retains its existing recovery contract.
        session = host.call("session.create", **request)["session"]
        ids = scope(session)
        assert host.call("mutation.receipt", **lookup) == {"status": "committed", **ids}
        rename = {"mutation_id": uid(), **ids, "expected_revision": session["revision"], "title": "Renamed session"}
        session = host.call("session.rename", **rename)["session"]
        assert host.call("mutation.receipt", operation="session.rename", request=rename) == {"status": "committed", **ids}
        policy = {"mutation_id": uid(), **ids, "expected_revision": session["revision"], "expected_owner_epoch": 0,
                  "permission_mode": "full"}
        session = host.call("session.policy.update", **policy)["session"]
        assert host.call("mutation.receipt", operation="session.policy.update", request=policy) == {"status": "committed", **ids}
        delete = {"mutation_id": uid(), **ids, "expected_revision": session["revision"], "expected_owner_epoch": 0}
        host.call("session.delete", **delete)
        assert host.call("mutation.receipt", **lookup) == {"status": "unknown"}
        assert host.call("mutation.receipt", operation="session.delete", request=delete) == {"status": "committed", **ids}
    finally:
        host.owner.close()


def test_plugin_selection_receipt_is_bound_to_actor_and_live_session_read_access(tmp_path):
    host = Host(tmp_path / "framework", plugin_data_root=tmp_path / "plugins")
    try:
        admin = host.actor
        row = host.create()
        other_row = host.create()
        features = frozenset({"plugin.use", "session.read", "session.send"})
        member = FrameworkActor("member", WORKSPACE, features=features)
        outsider = FrameworkActor("outsider", WORKSPACE, features=features)
        for recipient, session, revision in ((member, row, 1), (outsider, row, 2), (member, other_row, 1)):
            host.owner.set_grant(**scope(session), subject_id=recipient.subject_id,
                rights=frozenset({"read", "send"}), expected_revision=revision, registered_actor=recipient)
        host.login(member)
        request = {"mutation_id": uid(), **scope(row), "expected_revision": 0, "plugin_ids": []}
        lookup = {"operation": "selection.update", "request": request}
        assert host.call("plugin.mutation.receipt", **lookup) == {"status": "unknown"}
        host.call("plugin.selection.update", **request)
        assert host.call("plugin.mutation.receipt", **lookup) == {"status": "committed"}
        with pytest.raises(FrameworkError, match="plugin_mutation_conflict"):
            host.call("plugin.mutation.receipt", operation="selection.update", request={**request, **scope(other_row)})
        host.login(outsider)
        assert host.call("plugin.mutation.receipt", **lookup) == {"status": "unknown"}
        host.login(admin)
        host.owner.set_grant(**scope(row), subject_id=member.subject_id, rights=frozenset(), expected_revision=3)
        host.login(member)
        with pytest.raises(FrameworkError, match="session_denied"):
            host.call("plugin.mutation.receipt", **lookup)
    finally:
        host.owner.close()


def test_scope_grants_are_independent_of_project_and_rechecked_at_effect(tmp_path):
    host = Host(tmp_path)
    try:
        admin = host.actor
        project = host.call("project.create", mutation_id=uid(), title="Shared directory")["project"]
        row = host.create(project_id=project["project_id"])
        member = FrameworkActor("member", WORKSPACE, features=frozenset({"project.read", "session.read", "session.send"}),
                                model_refs=frozenset({MODEL, "not-published"}), permission_revision=1)
        host.roster[member.subject_id, member.workspace_id] = member
        host.owner.set_grant(project_id=project["project_id"], subject_id=member.subject_id,
                             rights=frozenset({"read"}), expected_revision=project["revision"])
        host.login(member)
        assert len(host.call("project.list")["projects"]) == 1
        assert host.call("session.list")["sessions"] == []
        with pytest.raises(FrameworkError, match="session_denied"):
            host.owner.issue_binding(**scope(row))
        with pytest.raises(FrameworkError, match="request_invalid"):
            host.call("session.list", subject_id=admin.subject_id)
        host.login(admin)
        host.owner.set_grant(**scope(row), subject_id=member.subject_id, rights=frozenset({"read", "send"}),
                             expected_revision=row["revision"])
        host.login(member)
        binding = host.owner.issue_binding(**scope(row))
        assert binding.model_refs == (MODEL,)
        assert host.owner.validate_binding(binding)
        assert not host.owner.validate_binding(replace(binding))
        assert binding.authorize("model", MODEL, None) is True
        assert binding.authorize("model", "another-model", None) is False
        host.models = ("another-model",)
        assert binding.authorize("model", MODEL, None) is False
        host.models = (MODEL,)
        host.login(admin)
        host.owner.set_grant(**scope(row), subject_id=member.subject_id, rights=frozenset({"read"}),
                             expected_revision=row["revision"] + 1)
        assert not host.owner.validate_binding(binding)
        assert binding.authorize("start", MODEL, None) is False
        host.login(member)
        assert not host.owner.issue_binding(**scope(row)).model_refs
        assert host.call("session.list")["sessions"][0]["capabilities"]["send"] is False
        host.login(replace(member, workspace_id="other-source"))
        assert not host.call("session.list")["sessions"]
    finally:
        host.owner.close()


def test_durable_receipt_context_and_restart_without_execution(tmp_path):
    host = Host(tmp_path)
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        message_id = uid()
        binding.append_event(uid(), "message", {"role": "assistant", "text": "split-", "message_id": message_id,
                                                  "part_index": 0, "complete": False})
        assert binding.read_context(4096) == ()
        event_id = uid()
        payload = {"role": "assistant", "text": "body", "message_id": message_id, "part_index": 1, "complete": True}
        sequence = binding.append_event(event_id, "message", payload)
        assert binding.append_event(event_id, "message", payload) == sequence
        assert binding.read_context(4096) == (("assistant", "split-body"),)
        assert binding.read_context(4) == ()
        assert binding.lookup_receipt(command["request_id"]) == command
        view = host.call("agent.view", **scope(row))
        assert view["self"]["state"] == "running" and view["self"]["turn_id"] == command["turn_id"]
        with pytest.raises(FrameworkError, match="session_busy"):
            host.call("session.delete", mutation_id=uid(), **scope(row), expected_revision=row["revision"], expected_owner_epoch=0)
        host.owner.close()
        host.reopen()
        assert not host.owner.validate_binding(binding)
        restored = host.owner.issue_binding(**scope(row))
        assert restored.lookup_receipt(command["request_id"]) == command
        assert host.call("agent.view", **scope(row))["self"]["state"] == "unknown"
        final = host.owner.read_events(**scope(row))["events"][-1]
        assert final["payload"]["state"] == "unknown"
        assert final["payload"]["turn_id"] == command["turn_id"]
        assert len(host.owner.read_events(**scope(row), after_sequence=final["sequence"])["events"]) == 0
    finally:
        host.owner.close()


def test_human_and_dedicated_approval_paths_are_disjoint_and_consumed_once(tmp_path):
    review_calls = []
    review_future = Future()

    def review(model, request):
        review_calls.append((model, request))
        return review_future

    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda actor, scope, ref, args: ToolCapability("approvable", preview={"target": args["target"]},
                    review_risk="medium", review_risk_reason="fixture_effect"),
                approval_model_ref=lambda actor, scope: REVIEW_MODEL, review_action=review)
    try:
        human = host.create()
        binding = host.owner.issue_binding(**scope(human))
        start(binding)
        arguments = {"target": "one.txt"}
        approval = binding.authorize("tool", TOOL, arguments)
        assert isinstance(approval, InteractiveApprovalRequired)
        assert binding.authorize("tool", TOOL, dict(arguments)).decision is approval.decision
        assert not review_calls and not approval.consume()
        event = pending_event(host, human)
        assert event["preview"] == {"target": "one.txt"}
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, human, event, action_sha256="0" * 64)
        assert resolve(host, human, event)["status"] == "approved"
        assert approval.decision.result(1) is True
        arguments["target"] = "changed.txt"
        assert approval.consume() is False
        arguments["target"] = "one.txt"
        assert approval.consume() is False

        automatic = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(automatic))
        start(binding)
        approval = binding.authorize("tool", TOOL, {"target": "review.txt"})
        assert REVIEW_MODEL not in binding.model_refs
        assert len(review_calls) == 1 and review_calls[0][0] == REVIEW_MODEL
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, automatic, pending_event(host, automatic))
        review_future.set_result(True)
        assert approval.decision.result(1) is True
        assert approval.consume() and not approval.consume()
    finally:
        host.owner.close()


def test_modes_fail_closed_at_live_effect_boundary(tmp_path):
    policy = ToolCapability("approvable", preview={"target": "authorized"})
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_args: policy)
    try:
        full = host.create(mode="full")
        binding = host.owner.issue_binding(**scope(full))
        assert binding.authorize("tool", TOOL, {}) is True
        policy = ToolCapability("denied")
        assert binding.authorize("tool", TOOL, {}) is False

        policy = ToolCapability("approvable", preview={"target": "authorized"})
        custom = host.create(mode="custom")
        binding = host.owner.issue_binding(**scope(custom))
        assert binding.authorize("tool", TOOL, {}) is False
        policy = replace(policy, custom="allow")
        assert binding.authorize("tool", TOOL, {}) is True

        auto = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(auto))
        start(binding)
        approval = binding.authorize("tool", TOOL, {})
        event = pending_event(host, auto)
        assert event["mode"] == "user_approval" and "reason_code" not in event
        assert event["preview"]["review_risk"] == {"level": "unknown", "reason": "effect_scope_not_classified"}
        assert not approval.decision.done()
        assert resolve(host, auto, event)["status"] == "approved"
        assert approval.decision.result(1) is True and approval.consume()
    finally:
        host.owner.close()


@pytest.mark.parametrize("mode,failure", [("user_approval", None), ("auto_review", "model_unavailable")])
def test_human_approval_has_thirty_minutes_without_renewing_on_repeat(tmp_path, approval_clock, mode, failure):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "safe"},
                    review_risk="medium", review_risk_reason="fixture_effect"))
    try:
        row = host.create(mode=mode)
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        approval = binding.authorize("tool", TOOL, {})
        event = pending_event(host, row)
        assert event["mode"] == "user_approval" and event.get("review_failure_reason") == failure
        assert event["expires_at_unix_ms"] == approval_clock.now() + 30 * 60 * 1000
        [timer] = approval_clock.timers
        assert timer.started and timer.delay == 30 * 60
        approval_clock.seconds += 30 * 60 - 1
        assert binding.authorize("tool", TOOL, {}).decision is approval.decision
        assert approval_clock.timers == [timer] and not approval.decision.done()
        approval_clock.seconds += 1
        timer.fire()
        assert approval.decision.result(1) is False and not approval.consume()
        assert approval.denial_reason() == "approval_expired"
    finally:
        host.owner.close()


@pytest.mark.parametrize("elapsed,remaining", [(10, 120), (30 * 60 - 10, 10)])
def test_human_decision_does_not_extend_execution_past_the_shorter_bound(tmp_path, approval_clock, elapsed, remaining):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "safe"}))
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        approval = binding.authorize("tool", TOOL, {})
        requested = pending_event(host, row)
        [wait_timer] = approval_clock.timers
        pending = host.owner._approvals[requested["approval_id"]]
        approval_clock.seconds += elapsed
        receipt = resolve(host, row, requested)
        assert receipt["status"] == "approved" and approval.decision.result(1) is True
        for key in ("approval_id", "action_sha256", "permission_revision"):
            assert receipt[key] == requested[key]
        assert pending_event(host, row) == requested
        assert pending.deadline == approval_clock.seconds + remaining
        assert pending.expires_at_unix_ms == approval_clock.now() + remaining * 1000
        execution_timer = approval_clock.timers[-1]
        assert execution_timer.started
        if remaining == 120:
            assert execution_timer is not wait_timer and wait_timer.cancelled and execution_timer.delay == remaining
        else:
            assert execution_timer is wait_timer and not wait_timer.cancelled
        approval_clock.seconds += remaining
        execution_timer.fire()
        assert not approval.consume() and approval.denial_reason() == "approval_expired"
        assert execution_timer.cancelled
    finally:
        host.owner.close()


@pytest.mark.parametrize("decision,reason", [
    (ApprovalReviewDecision("escalate_user"), "review_escalated"),
    (False, "review_escalated"),
    (RuntimeError("private provider failure"), "review_unavailable"),
    ({"decision": "hard_deny", "reason_code": "protected_path"}, "review_unavailable"),
])
def test_auto_review_falls_back_without_resolving_or_changing_the_exact_approval(tmp_path, approval_clock, decision, reason):
    review_future = Future()
    reviews = []
    model_ref = REVIEW_MODEL

    def review(model, request):
        reviews.append((model, request))
        return review_future

    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "safe"},
                    review_risk="medium", review_risk_reason="fixture_effect"),
                approval_model_ref=lambda *_: model_ref, review_action=review)
    try:
        row = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        arguments = {"target": "safe"}
        approval = binding.authorize("tool", TOOL, arguments)
        first = pending_event(host, row)
        assert first["mode"] == "auto_review"
        assert first["expires_at_unix_ms"] == approval_clock.now() + 120_000
        [review_timer] = approval_clock.timers
        assert review_timer.started and review_timer.delay == 120
        assert host.owner.validate_pending_model_review(*reviews[0])
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, row, first)
        approval_clock.seconds += 30
        if isinstance(decision, Exception):
            review_future.set_exception(decision)
        else:
            review_future.set_result(decision)
        last = host.owner.read_events(**scope(row))["events"][-1]
        assert last["kind"] == "approval.requested"
        ended, human = last["payload"]["timing"]
        assert ended["segment_id"] == first["timing"][0]["segment_id"] and ended["outcome"] == "escalated"
        assert human["segment_id"] != ended["segment_id"] and human["state"] == "open"
        assert last["payload"] == {**first, "mode": "user_approval", "reason_code": reason,
                                   "expires_at_unix_ms": approval_clock.now() + 30 * 60 * 1000,
                                   "timing": last["payload"]["timing"]}
        assert review_timer.cancelled
        human_timer = approval_clock.timers[-1]
        assert human_timer is not review_timer and human_timer.started and human_timer.delay == 30 * 60
        # A callback that had already started when the old timer was cancelled cannot close the human phase.
        approval_clock.seconds += 90
        review_timer.fire()
        assert not approval.decision.done()
        assert not host.owner.validate_pending_model_review(*reviews[0])
        assert binding.authorize("tool", TOOL, dict(arguments)).decision is approval.decision
        assert len(reviews) == 1
        model_ref = None
        assert binding.authorize("tool", TOOL, dict(arguments)).decision is approval.decision
        assert resolve(host, row, last["payload"])["status"] == "approved"
        assert approval.decision.result(1) is True and approval.consume() and not approval.consume()
    finally:
        host.owner.close()


@pytest.mark.parametrize("cutoff,status,reason", [
    ("deadline", "expired", "approval_expired"), ("stop", "invalidated", "approval_stopped"),
])
@pytest.mark.parametrize("result", [True, False])
def test_late_automatic_review_cannot_approve_or_open_human_phase(tmp_path, approval_clock, cutoff, status, reason, result):
    review_future = Future()
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "safe"},
                    review_risk="medium", review_risk_reason="fixture_effect"),
                approval_model_ref=lambda *_: REVIEW_MODEL, review_action=lambda *_: review_future)
    try:
        row = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        approval = binding.authorize("tool", TOOL, {})
        [timer] = approval_clock.timers
        if cutoff == "deadline":
            # The reviewer callback may acquire the guard before the timer callback even after the deadline.
            approval_clock.seconds += 120
        else:
            binding.transition(command["turn_id"], "cancelling")
        review_future.set_result(result)
        assert approval.decision.result(1) is False and not approval.consume()
        assert timer.cancelled and approval_clock.timers == [timer]
        events = host.owner.read_events(**scope(row))["events"]
        assert [e["payload"]["mode"] for e in events if e["kind"] == "approval.requested"] == ["auto_review"]
        assert [(e["payload"]["status"], e["payload"]["reason_code"]) for e in events
                if e["kind"] == "approval.resolved"] == [(status, reason)]
    finally:
        host.owner.close()


def test_deterministic_owner_denial_reports_fixed_reason_without_model_or_permission(tmp_path):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("denied", hard_deny_reason="protected_path"),
                approval_model_ref=lambda *_: pytest.fail("hard denial attempted to select a model"))
    try:
        row = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        arguments = {"target": "private path should not be exposed"}
        assert binding.authorize("tool", TOOL, arguments) == InteractiveHardDenial("protected_path")
        assert binding.authorize("tool", TOOL, arguments) == InteractiveHardDenial("protected_path")
        events = host.owner.read_events(**scope(row))["events"]
        [denial] = [event["payload"] for event in events if event["kind"] == "approval.resolved"]
        assert denial["status"] == "denied" and denial["reason_code"] == "protected_path"
        assert "private path" not in repr(denial)
        assert not any(event["kind"] == "approval.requested" for event in events)
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, row, denial)
    finally:
        host.owner.close()


def test_event_wait_reuses_cursor_and_wakes_on_commit(tmp_path):
    host = Host(tmp_path)
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        entered = Event()

        def wait():
            entered.set()
            return host.owner.read_events(**scope(row), after_sequence=0, wait_ms=1000)

        with ThreadPoolExecutor(max_workers=1) as pool:
            result = pool.submit(wait)
            assert entered.wait(1)
            binding.append_event(uid(), "message", {"role": "user", "text": "committed"})
            page = result.result(timeout=2)
        assert page["next_sequence"] == 1 and page["events"][0]["payload"]["text"] == "committed"
    finally:
        host.owner.close()


@pytest.mark.parametrize("mode", ["full", "auto_review", "user_approval", "custom"])
@pytest.mark.parametrize("disposition", ["covered", "approvable"])
def test_highest_risk_requires_exact_human_approval_in_every_mode(tmp_path, mode, disposition):
    review_calls = []
    policy = ToolCapability(disposition, preview={"change": "disable channel"}, custom="allow",
                            effect_revision="owner-change-1", requires_human_approval=True)
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_: policy,
                approval_model_ref=lambda *_: REVIEW_MODEL, review_action=lambda *args: review_calls.append(args))
    try:
        row = host.create(mode=mode)
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        approval = binding.authorize("tool", TOOL, {"channel": "one"})
        assert isinstance(approval, InteractiveApprovalRequired)
        assert not approval.decision.done() and not approval.consume()
        assert not review_calls
        event = pending_event(host, row)
        assert event["mode"] == "user_approval"
        assert resolve(host, row, event)["status"] == "approved"
        assert approval.consume() and not approval.consume()
    finally:
        host.owner.close()


@pytest.mark.parametrize("mode,disposition,custom", [
    ("full", "denied", "allow"), ("auto_review", "denied", "allow"),
    ("user_approval", "denied", "allow"), ("custom", "covered", "deny"),
])
def test_human_requirement_never_promotes_a_denied_effect(tmp_path, mode, disposition, custom):
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_:
                ToolCapability(disposition, preview={"change": "denied"}, custom=custom, requires_human_approval=True))
    try:
        row = host.create(mode=mode)
        binding = host.owner.issue_binding(**scope(row))
        assert binding.authorize("tool", TOOL, {}) is False
        assert not host.owner.read_events(**scope(row))["events"]
    finally:
        host.owner.close()


@pytest.mark.parametrize("change", ["risk_flag", "effect_revision", "arguments"])
def test_human_approval_invalidates_on_changed_effect_or_policy(tmp_path, change):
    policy = ToolCapability("approvable", preview={"target": "one"}, effect_revision="v1",
                            requires_human_approval=True)
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_: policy)
    try:
        row = host.create(mode="full")
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        args = {"target": "one"}
        approval = binding.authorize("tool", TOOL, args)
        resolve(host, row, pending_event(host, row))
        if change == "risk_flag":
            policy = replace(policy, requires_human_approval=False)
        elif change == "effect_revision":
            policy = replace(policy, effect_revision="v2")
        else:
            args["target"] = "two"
        assert not approval.consume()
    finally:
        host.owner.close()


def test_auto_approval_cannot_be_reused_when_effect_becomes_highest_risk(tmp_path):
    reviewer = Future()
    policy = ToolCapability("approvable", preview={"target": "one"}, review_risk="medium", review_risk_reason="fixture_effect")
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_: policy,
                approval_model_ref=lambda *_: REVIEW_MODEL, review_action=lambda *_: reviewer)
    try:
        row = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        approval = binding.authorize("tool", TOOL, {})
        reviewer.set_result(True)
        policy = replace(policy, requires_human_approval=True)
        assert not approval.consume()
        human = binding.authorize("tool", TOOL, {})
        assert isinstance(human, InteractiveApprovalRequired) and not human.decision.done()
    finally:
        host.owner.close()


def test_unknown_physical_attempt_survives_restart_without_blocking_new_commands(tmp_path):
    host = Host(tmp_path)
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        binding.append_event(uid(), "effect.state", {"turn_id": command["turn_id"], "turn_epoch": command["turn_epoch"],
            "effect_id": "physical-effect", "state": "dispatching"})
        host.owner.close()
        host.reopen()
        binding = host.owner.issue_binding(**scope(row))
        assert binding.lookup_receipt(command["request_id"]) == command
        events = host.owner.read_events(**scope(row))["events"]
        effects = [event["payload"] for event in events if event["kind"] == "effect.state"]
        assert [entry["state"] for entry in effects] == ["dispatching", "resolved"]
        assert effects[-1]["physical_outcome"] == "unknown"
        assert binding.authorize("start", MODEL, None) is True
        assert host.call("session.delete", mutation_id=uid(), **scope(row),
                         expected_revision=row["revision"], expected_owner_epoch=0)["session"]["state"] == "closed"
    finally:
        host.owner.close()


def test_accepted_delete_recovery_does_not_reopen_scope(tmp_path):
    calls = []

    def cleanup(conversation_id):
        calls.append(conversation_id)
        if len(calls) == 1:
            raise OSError("owned attachment cleanup interrupted")

    host = Host(tmp_path, delete_owned_attachments=cleanup)
    try:
        row = host.create()
        ids = scope(row)
        request = {"mutation_id": uid(), **ids, "expected_revision": row["revision"], "expected_owner_epoch": 0}
        with pytest.raises(FrameworkError, match="deletion_result_unknown"):
            host.call("session.delete", **request)
        assert host.call("session.list")["sessions"] == []
        with pytest.raises(FrameworkError, match="session_denied"):
            host.owner.issue_binding(**ids)
        host.owner.close()
        host.reopen()
        host.owner.recover_cleanup()
        assert host.call("session.delete", **request)["session"]["state"] == "closed"
        assert calls == [ids["conversation_id"], ids["conversation_id"]]
        assert not (host.root / "history" / ids["conversation_id"]).exists()
    finally:
        host.owner.close()


def test_framework_attachment_cleanup_revokes_access_and_preserves_native_original(tmp_path):
    original = tmp_path / "native-original.txt"
    original.write_bytes(b"attachment content")
    proof = uid()
    host = Host(tmp_path / "framework", delete_owned_attachments=lambda conversation_id: attachments.delete_owned(conversation_id))
    attachments = ConversationAttachments(tmp_path / "attachments", authorize=host.owner.authorize_attachment,
        resolve_selection=lambda conversation_id, selection_id: SelectedFile.inspect(original) if selection_id == proof else None,
        existing_access=lambda *_args: False)
    try:
        row = host.create()
        ids = scope(row)
        conversation_id = ids["conversation_id"]
        attachment = attachments.add(conversation_id, request_id=uid(), selection_id=proof)
        assert attachments.list(conversation_id) == (attachment,)
        host.call("session.delete", mutation_id=uid(), **ids, expected_revision=row["revision"], expected_owner_epoch=0)
        assert original.read_bytes() == b"attachment content"
        assert not (attachments.root / "copies" / conversation_id).exists()
        with pytest.raises(AttachmentError):
            attachments.list(conversation_id)
    finally:
        attachments.close()
        host.owner.close()
