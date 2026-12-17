import json
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.local_history import local_history_ref
from core.conversation_framework.session_links import COPY_SESSION_LINK
from core.conversation_framework.tools import SIBLING_CREATE_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from tests.conversation_framework.test_workbench_conversation_control import _Workbench, _answer, _tool
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import scope


def _tool_by_ref(wire, ref, arguments):
    name = tool_function_name(ref)
    assert name in {tool["function"]["name"] for tool in wire["tools"]}
    call = {"id": "call-" + uuid4().hex, "type": "function", "function": {
        "name": name, "arguments": json.dumps(arguments),
    }}
    return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [call]},
                                                 "finish_reason": "tool_calls"}]})


def _review_answer(review):
    return _answer(json.dumps({"decision": "approve", "reason": "The synthetic test allows this exact request.",
        **{key: review[key] for key in ("approval_id", "permission_revision", "action_sha256")}}))


@pytest.mark.parametrize("classic", [True, False], ids=["sequence-control", "common-sibling"])
def test_review_matches_only_a_committed_target_in_this_direct_turn(tmp_path, monkeypatch, classic):
    instruction = "Create a conversation named Review branch in this project, then inspect its history."
    next_turn = "Read the conversation created by the previous turn."
    target_secret = "Other conversation content is not approval context."
    sibling_title = "Review branch"
    steps, reviews = [], []
    existing, created = {}, {}

    def inspect_review(wire, target):
        if classic:
            return _tool(wire, "history", {**target, "limit": 5})
        return _tool_by_ref(wire, local_history_ref(), {"action": "history", "target": target, "limit": 5})

    def read_created(wire, content):
        result = json.loads(content)["result"]
        receipt = result["target"] if classic else result
        created.update({key: receipt[key] for key in ("project_id", "conversation_id")},
                       owner_epoch=receipt.get("owner_epoch", 0))
        return inspect_review(wire, created)

    def read_unrelated(wire, content):
        assert json.loads(content)["status"] == "succeeded"
        return inspect_review(wire, existing)

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        content = last["content"]
        if last["role"] == "tool":
            return steps.pop(0)(wire, content)
        if content == target_secret:
            return _answer("Private reply fixture.")
        if content == instruction:
            args = {"title": sibling_title}
            return (_tool(wire, "create", args) if classic else
                    _tool_by_ref(wire, SIBLING_CREATE_DESCRIPTOR_REF, args))
        if content == next_turn:
            return inspect_review(wire, created)
        assert not wire.get("tools")
        assert target_secret not in json.dumps(wire)
        review = json.loads(content)
        reviews.append(review)
        return _review_answer(review)

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Same project")
        target = wb.session(project, sibling_title)
        existing.update(**scope(target), owner_epoch=target["owner_epoch"])
        wb.start(target, target_secret)
        wb.terminal(target)
        source = wb.session(project, "Direct user source", mode="auto_review")
        wb.select_fixture_reviewer()

        steps.extend((read_created, read_unrelated, lambda _wire, _text: _answer("Inspection done.")))
        wb.start(source, instruction)
        first = wb.terminal(source)
        steps.append(lambda _wire, _text: _answer("Inspection done in a new turn."))
        wb.start(source, next_turn)
        second = wb.terminal(source, after_sequence=first[-1]["sequence"])

        by_target = [item["preview"] for item in reviews if item["preview"].get("conversation_id") is not None]
        assert [item["conversation_id"] for item in by_target] == [created["conversation_id"], existing["conversation_id"],
                                                                    created["conversation_id"]]
        assert by_target[0]["observed_prior_effect"] == {
            "kind": "conversation_created_in_this_turn", "relationship": "same_project", **created}
        assert all("observed_prior_effect" not in item for item in by_target[1:])
        assert all("observed_prior_effect" not in item["payload"]["preview"] for item in (*first, *second)
                   if item["kind"] == "approval.requested")
        assert not steps


def test_review_short_link_matches_only_an_exact_current_target_in_direct_user_text(tmp_path, monkeypatch):
    active, reviews = {}, []

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        if last["role"] == "tool":
            if active["locate"]:
                active["locate"] = False
                result = json.loads(last["content"])["result"]
                row = next(row for row in result["targets"] if row.get("short_link") == active["link"])
                assert {key: row[key] for key in active["exact"]} == active["exact"]
                return _tool(wire, "history", active["exact"])
            return _answer("History checked.")
        if last["content"] == active["user"]:
            if active["locate"]:
                return _tool(wire, "targets", {})
            response = _tool(wire, "history", active["exact"])
            if active["explanation"]:
                response = response.json()
                response["choices"][0]["message"]["content"] = active["explanation"]
                return httpx.Response(200, json=response)
            return response
        assert not wire.get("tools")
        review = json.loads(last["content"])
        reviews.append(review)
        return _review_answer(review)

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Source project")
        source = wb.session(project, "Direct source", mode="auto_review")
        target = wb.session(project, "Current same-project target")
        other = wb.session(wb.project("Other project"), "Cross-project target")
        exact = {**scope(target), "owner_epoch": target["owner_epoch"]}
        foreign = {**scope(other), "owner_epoch": other["owner_epoch"]}
        link = wb.call(COPY_SESSION_LINK, **exact)["link"]
        foreign_link = wb.call(COPY_SESSION_LINK, **foreign)["link"]
        wrong = link[:-1] + ("q" if link.endswith("p") else "p")
        wb.select_fixture_reviewer()

        after = 0
        scenarios = [
            (f"Read the history at <{link}>.", exact, True, None, True),
            (f"Read the history at <{wrong}>.", exact, False, None, False),
            (f"Read the history at <{link}?suffix=1>.", exact, False, None, False),
            ("Read the history of the selected conversation.", exact, False, f"The AI claims a link {link}.", False),
            (f"Read the history at <{foreign_link}>.", foreign, False, None, False),
        ]
        for user, target, locate, explanation, verified in scenarios:
            active.update(user=user, exact=target, locate=locate, explanation=explanation, link=link)
            review_start = len(reviews)
            wb.start(source, user)
            records = wb.terminal(source, after_sequence=after)
            after = records[-1]["sequence"]
            current = reviews[review_start:]
            [review] = [item for item in current if item["preview"].get("conversation_id") == target["conversation_id"]]
            assert review["user_intent"] == {"source": "direct_workbench_user", "complete": True, "messages": [user]}
            if verified:
                assert review["preview"]["verified_target_reference"] == {
                    "kind": "direct_user_workbench_link", "link": link, **exact}
            else:
                assert "verified_target_reference" not in review["preview"]
            assert all("verified_target_reference" not in event["payload"]["preview"] for event in records
                       if event["kind"] == "approval.requested")


def test_preview_labels_excerpt_and_keeps_unsent_draft_private(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda _request: None, sidecar_facade=True) as fixture:
        wb = _Workbench(fixture, monkeypatch)
        project = wb.project("Preview project")
        source = wb.session(project, "Source")
        target = wb.session(project, "Target")
        host = fixture.sidecar._interactive_framework
        actor = host._bound_actor("control-fixture", "workbench")
        with host._guard:
            source_scope = host._scope(actor, *host._session(actor, **scope(source), right="send"))
        exact = {**scope(target), "owner_epoch": target["owner_epoch"], "expected_revision": 0}

        def preview(action, **args):
            policy = host._workbench_conversations.policy(actor, source_scope, action, {**exact, **args})
            assert policy.disposition == "approvable"
            return policy.preview

        long_text = "a" * 256 + "not included"
        edit = preview("draft_edit", text=long_text)
        assert edit["text_excerpt"] == "a" * 256 and edit["text_characters"] == len(long_text)
        assert edit["text_truncated"] is True
        patch = preview("draft_patch", find="first phrase", replace="b" * 129)
        assert patch["find_excerpt"] == "first phrase" and patch["find_truncated"] is False
        assert patch["replace_excerpt"] == "b" * 128 and patch["replace_truncated"] is True
        send = preview("draft_send")
        assert send["draft_text_visibility"] == "not_shown" and "text_excerpt" not in send
