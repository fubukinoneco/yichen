import json

import pytest

from tests.conversation_framework.test_workbench_conversation_control import _Workbench, _answer, _tool
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import scope


@pytest.mark.parametrize("allow", [True, False], ids=["approved-with-edit", "denied-with-reason"])
def test_user_decision_reaches_model_before_any_cross_conversation_delivery(tmp_path, monkeypatch, allow):
    original, amended = "Long original text for B.", "First. Second. Third."
    note = "Send only three points." if allow else "B should not receive this."
    delivered, observed, target_args = [], [], {}

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        if last.get("role") == "user" and last.get("content") in (original, amended):
            delivered.append(last["content"])
            return _answer("Received.")
        if last["role"] != "tool":
            return _tool(wire, "send", {**target_args, "text": original})
        value = json.loads(last["content"])
        observed.append(value)
        if len(observed) == 1:
            assert note in last["content"] and not delivered
            if allow:
                assert value.get("executed") is False
                return _tool(wire, "send", {**target_args, "text": amended})
        return _answer("Handled.")

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Annotated approval")
        source = wb.session(project, "A", mode="user_approval")
        target = wb.session(project, "B")
        target_args.update(**scope(target), owner_epoch=target["owner_epoch"])
        wb.start(source, "Send B the summary.")
        requested = wb.events(source, lambda e: e["kind"] == "approval.requested")
        pending = next(e["payload"] for e in requested if e["kind"] == "approval.requested")
        assert not delivered and not observed
        result = wb.call("conversation.framework.approval.resolve", **scope(source),
                         **{k: pending[k] for k in ("approval_id", "permission_revision", "action_sha256")},
                         decision="approve" if allow else "deny",
                         **({"approval_feedback": note} if allow else {"denial_feedback": note}))
        assert result["status"] == ("approved" if allow else "denied")
        events = wb.terminal(source)
        assert sum(e["kind"] == "approval.requested" for e in events) == 1
        if allow:
            assert len(observed) == 2 and observed[1].get("result", {}).get("receipt", {}).get("disposition") == "accepted", observed
            wb.terminal(target)
        assert delivered == ([amended] if allow else [])
        assert len(observed) == (2 if allow else 1)
