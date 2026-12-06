from uuid import uuid4

import pytest

from core.conversation_framework.contracts import FrameworkError
from tests.yichen_llm_workbench.v2.test_interactive_agent_context import _ProjectionFixture


def test_headless_draft_modify_recover_and_ack_only_the_original_send(tmp_path):
    fixture = _ProjectionFixture(tmp_path / "framework")
    uid = lambda: uuid4().hex
    try:
        scope = fixture.session()
        other = fixture.session()
        def session(key=scope):
            return fixture.owner._catalog.state.sessions[key["conversation_id"]]
        def store():
            return fixture.owner.control_drafts
        text = "第一段，以后保留。\n第二段，删除重复部分。"
        initial = store().apply(session(), "draft_edit", uid(), expected_revision=0, text=text)
        assert initial["revision"] == 1 and "text" not in initial
        assert not store().apply(session(other), "draft_read", uid())["has_text"]
        with pytest.raises(FrameworkError, match="draft_revision_conflict"):
            store().apply(session(), "draft_clear", uid(), expected_revision=0)
        with pytest.raises(FrameworkError, match="draft_patch_conflict"):
            store().apply(session(), "draft_patch", uid(), expected_revision=1, find="段", replace="")
        patch = uid()
        for _ in range(2):
            assert store().apply(session(), "draft_patch", patch, expected_revision=1,
                                 find="重复", replace="")["revision"] == 2
        assert store().apply(session(), "draft_read", uid(), include_text=True, offset=1, limit=2)["text"] == "一段"
        first = uid()
        assert store().prepare_send(session(), first, 2)["text"] == text.replace("重复", "")
        store().finish_send(session(), first, not_executed=True)
        assert not store().apply(session(), "draft_read", uid())["send_pending"]
        second = uid()
        assert store().prepare_send(session(), second, 2)["request_id"] == second
        fixture.owner.close()
        fixture.open()
        assert store().observe_send(session(), second) == {"request_id": second}
        with pytest.raises(FrameworkError, match="draft_send_unconfirmed"):
            store().prepare_send(session(), uid(), 2)
        with pytest.raises(FrameworkError, match="draft_send_unconfirmed"):
            store().apply(session(), "draft_clear", uid(), expected_revision=2)
        receipt = {"request_id": second, "action": "start", "disposition": "accepted", "turn_id": uid(), "turn_epoch": uid()}
        with pytest.raises(FrameworkError, match="draft_send_unconfirmed"):
            store().finish_send(session(), second, receipt={**receipt, "request_id": first})
        assert not store().finish_send(session(), second, receipt=receipt)["has_text"]
        assert store().prepare_send(session(), second, 2) == {"receipt": receipt}
        assert store().observe_send(session(), first) is None
        assert store().apply(session(), "draft_read", uid())["revision"] == 3
        store().retire(session())
        assert store().apply(session(), "draft_read", uid())["revision"] == 0
    finally:
        fixture.owner.close()
