from concurrent.futures import ThreadPoolExecutor

import pytest

from core.conversation_framework import FrameworkError, design_documents as design
from core.conversation_framework.permission_settings import SET_PERMISSIONS
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial
from core.yichen_llm_workbench.v2.browser_service_transport import _CONVERSATION_BROWSER_HANDLERS
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF as OPEN, WEB_SEARCH_DESCRIPTOR_REF as SEARCH
from tests.fixtures.rel022_conversation_sources import IDENTITY, READ, opened, scope, uid
from tests.yichen_llm_workbench.test_conversation_framework import start


URL = {"url": "https://example.test/article"}
QUERY = {"query": "public library opening times"}
RESOLVE = "conversation.framework.approval.resolve"
BROWSER_OPEN = next(ref for ref, action in _CONVERSATION_BROWSER_HANDLERS.items() if action == "browser_service.open")


class _Gateway:
    def request(self, **request):
        assert request["payload"]["action"] == "permission.roster"
        return {"server_status": "not_configured", "subjects": [{"subject_id": IDENTITY["subject_id"],
            "display_name": "Fixture owner", "kind": "local_owner", "status": "active", "core_admin": True}]}


def _tools(lane):
    lane.host._tool_options = lambda: (OPEN, SEARCH, BROWSER_OPEN)


def _session(lane, project_id=None, mode="user_approval"):
    return lane.cf("session.create", mutation_id=uid(), project_id=project_id,
                   title="Public research", permission_mode=mode)["session"]


def _binding(lane, session, **origin):
    target = scope(session)
    with lane.host.invocation(lane.wire(READ, target)):
        binding = lane.host.issue_binding(**target, **origin)
    turn = start(binding)
    return binding, {key: turn[key] for key in ("turn_id", "turn_epoch")}


def _finish(binding, turn):
    binding.append_event(uid(), "turn.state", {**turn, "state": "interrupted"})
    binding.transition(turn["turn_id"], "interrupted")


def _events(lane, session, kind):
    return [event["payload"] for event in lane.call(READ, {**scope(session), "after_sequence": 0, "limit": 100})["events"]
            if event["kind"] == f"approval.{kind}"]


def _resolution(session, card, decision="approve", **extras):
    return {**scope(session), **{key: card[key] for key in ("approval_id", "action_sha256", "permission_revision")},
            "decision": decision, **extras}


def _resolve(lane, session, card, decision="approve", **extras):
    return lane.call(RESOLVE, _resolution(session, card, decision, **extras))


def test_local_workbench_bundles_search_and_open_across_turns_but_not_siblings_or_browser(tmp_path):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        project_id = lane.cf("project.create", mutation_id=uid(), title="Research")["project"]["project_id"]
        session = _session(lane, project_id)
        other_session = _session(lane, project_id)
        binding, turn = _binding(lane, session)
        search = binding.authorize("tool", SEARCH, QUERY)
        peer = binding.authorize("tool", OPEN, URL)
        assert isinstance(search, InteractiveApprovalRequired) and isinstance(peer, InteractiveApprovalRequired)
        assert search.decision is peer.decision and not search.decision.done() and not peer.consume()
        card, = _events(lane, session, "requested")
        assert card["preview"] == {"operation": "public_search", "query": QUERY["query"], "public_web_consent": "conversation"}

        with pytest.raises(FrameworkError, match="approval_denied"):
            _resolve(lane, session, card, action_sha256="0" * 64)
        assert _resolve(lane, session, card)["status"] == "approved"
        assert peer.decision.result(1) is True and peer.consume() and not peer.consume()
        assert search.consume() and not search.consume()
        assert [event["status"] for event in _events(lane, session, "resolved")] == ["approved", "consumed"]
        assert binding.authorize("tool", OPEN, {"url": "https://another.example.test/"}) is True
        for url in ("https://127.0.0.1/", "https://local-user@host.example.test/", "file:///tmp/example"):
            assert binding.authorize("tool", OPEN, {"url": url}) is False
        assert binding.authorize("tool", OPEN, {**URL, "download": True}) is False
        assert isinstance(binding.authorize("tool", BROWSER_OPEN, {"destination": URL["url"]}), InteractiveApprovalRequired)
        assert "public_web_consent" not in _events(lane, session, "requested")[-1]["preview"]

        _finish(binding, turn)
        next_turn, _ = _binding(lane, session)
        sibling, _ = _binding(lane, other_session)
        assert next_turn.authorize("tool", SEARCH, {"query": "another public search"}) is True
        assert isinstance(sibling.authorize("tool", OPEN, URL), InteractiveApprovalRequired)


@pytest.mark.parametrize("decision", ("approve", "deny"))
def test_parallel_private_design_sessions_use_one_card_and_separate_live_calls(tmp_path, decision):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        primary = lane.call(design.CREATE, {"mutation_id": uid(), "title": "Course A"})["entry"]["session"]
        secondary = lane.call(design.SESSIONS_CREATE, {**scope(primary), "owner_epoch": primary["owner_epoch"],
            "mutation_id": uid(), "title": "Second conversation"})["session"]
        different = lane.call(design.CREATE, {"mutation_id": uid(), "title": "Course B"})["entry"]["session"]
        binding_a, _ = _binding(lane, primary)
        binding_b, _ = _binding(lane, secondary)
        with ThreadPoolExecutor(max_workers=2) as pool:
            first = pool.submit(binding_a.authorize, "tool", SEARCH, QUERY)
            second = pool.submit(binding_b.authorize, "tool", OPEN, URL)
            approvals = first.result(2), second.result(2)
        assert all(isinstance(item, InteractiveApprovalRequired) and not item.consume() for item in approvals)
        assert approvals[0].decision is approvals[1].decision
        requested = [(session, card) for session in (primary, secondary) for card in _events(lane, session, "requested")]
        (origin, card), = requested
        assert card["preview"]["public_web_consent"] == "design_project"
        assert _resolve(lane, origin, card, decision)["status"] == {"approve": "approved", "deny": "denied"}[decision]
        approved = decision == "approve"
        assert [item.decision.result(1) for item in approvals] == [approved, approved]
        assert [item.consume() for item in approvals] == [approved, approved]
        assert not any(item.consume() for item in approvals)
        next_action = binding_b.authorize("tool", SEARCH, {"query": "another public design search"})
        if approved:
            assert next_action is True
        else:
            assert isinstance(next_action, InteractiveApprovalRequired)
        other, _ = _binding(lane, different)
        assert isinstance(other.authorize("tool", SEARCH, QUERY), InteractiveApprovalRequired)


def test_exact_denial_survives_other_consent_and_feedback_is_not_auto_consumed(tmp_path):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        session = _session(lane)
        binding, _ = _binding(lane, session)
        rejected = binding.authorize("tool", SEARCH, QUERY)
        _resolve(lane, session, _events(lane, session, "requested")[-1], "deny")
        assert rejected.decision.result(1) is False
        approved = binding.authorize("tool", OPEN, URL)
        _resolve(lane, session, _events(lane, session, "requested")[-1], approval_feedback="Check this public page only for its title.")
        assert approved.decision.result(1) is True and not approved.consume()
        assert binding.authorize("tool", SEARCH, QUERY) == InteractiveHardDenial("approval_denied")
        feedback = approved.approval_feedback()
        assert feedback.text.endswith("only for its title.")
        feedback.sample_received()
        again = binding.authorize("tool", OPEN, URL)
        assert isinstance(again, InteractiveApprovalRequired) and again.consume()


@pytest.mark.parametrize("other_approver", ("control_only", "beichen"))
def test_only_live_native_human_decision_establishes_consent_and_no_cold_reload(tmp_path, other_approver):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        session = _session(lane)
        binding, turn = _binding(lane, session)
        exact = binding.authorize("tool", SEARCH, QUERY)
        card, = _events(lane, session, "requested")
        packet = _resolution(session, card)
        if other_approver == "control_only":
            with lane.host.invocation(lane.wire(RESOLVE, packet), _control_only=True):
                assert lane.host.dispatch(RESOLVE, packet)["status"] == "approved"
        else:
            with lane.host.invocation(lane.wire(READ, scope(session)), _control_only=True):
                actor = lane.host._request_actor()
                project, source = lane.host._session(actor, right="approve", **scope(session))
                verdict = lane.host._resolve_beichen_approval(actor, project, source, card_id=card["approval_id"],
                    decision="approve", reason=None, core=True, fresh=lambda: True, operation_id=uid())
            assert verdict["decision_source"] == "beichen" and verdict["status"] == "approved"
        assert exact.consume()  # The pre-existing one-action proof is unchanged.
        later = binding.authorize("tool", OPEN, URL)
        assert isinstance(later, InteractiveApprovalRequired) and not later.decision.done()
        live_card = _events(lane, session, "requested")[-1]
        _resolve(lane, session, live_card)
        assert later.consume() and binding.authorize("tool", SEARCH, QUERY) is True
        for changed in ({"subject_id": "other"}, {"identity_epoch": "new-login"}):
            with pytest.raises(FrameworkError, match="native_identity_changed"):
                with lane.host.invocation({**lane.wire(RESOLVE, packet), **changed}):
                    pytest.fail("Different login cannot settle a local card")
        _finish(binding, turn)

    with opened(tmp_path, identity={**IDENTITY, "identity_epoch": "new-login"}, gateway=_Gateway()) as lane:
        _tools(lane)
        binding, _ = _binding(lane, session)
        with pytest.raises(FrameworkError, match="approval_denied"):
            _resolve(lane, session, live_card)
        assert isinstance(binding.authorize("tool", SEARCH, QUERY), InteractiveApprovalRequired)


def test_background_full_and_revoked_permissions_keep_original_behavior(tmp_path):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        session = _session(lane)
        binding, turn = _binding(lane, session)
        assert isinstance(binding.authorize("tool", SEARCH, QUERY), InteractiveApprovalRequired)
        _resolve(lane, session, _events(lane, session, "requested")[-1])
        _finish(binding, turn)

        background, turn = _binding(lane, session, _effect_current=lambda: True)
        assert isinstance(background.authorize("tool", OPEN, URL), InteractiveApprovalRequired)
        assert "public_web_consent" not in _events(lane, session, "requested")[-1]["preview"]
        _finish(background, turn)

        def set_mode(row, mode):
            return lane.cf("session.policy.update", **scope(row), mutation_id=uid(), expected_revision=row["revision"],
                           expected_owner_epoch=row["owner_epoch"], permission_mode=mode)["session"]

        full = set_mode(session, "full")
        full_binding, turn = _binding(lane, full)
        assert full_binding.authorize("tool", OPEN, URL) is True
        assert len(_events(lane, full, "requested")) == 2
        _finish(full_binding, turn)
        restored = set_mode(full, "user_approval")
        restored_binding, _ = _binding(lane, restored)
        assert isinstance(restored_binding.authorize("tool", OPEN, URL), InteractiveApprovalRequired)
        requested = _events(lane, restored, "requested")[-1]

        lane.call(SET_PERMISSIONS, {"kind": "defaults", "expected_revision": 0, "default_mode": "user_approval",
                                  "custom_rules": {OPEN: "deny"}})
        with pytest.raises(FrameworkError, match="approval_invalidated"):
            _resolve(lane, restored, requested)

        custom = _session(lane, mode="custom")
        custom_binding, _ = _binding(lane, custom)
        assert custom_binding.authorize("tool", OPEN, URL) is False
        assert _events(lane, custom, "requested") == []


def test_waiter_rechecks_exact_arguments_and_permission_at_dispatch(tmp_path):
    with opened(tmp_path, gateway=_Gateway()) as lane:
        _tools(lane)
        session = _session(lane)
        binding, _ = _binding(lane, session)
        args = dict(URL)
        initial = binding.authorize("tool", SEARCH, QUERY)
        waiter = binding.authorize("tool", OPEN, args)
        _resolve(lane, session, _events(lane, session, "requested")[-1])
        assert initial.consume() and waiter.decision.result(1) is True
        args["url"] = "https://example.test/other"
        assert not waiter.consume()
        args.update(URL)
        lane.call(SET_PERMISSIONS, {"kind": "defaults", "expected_revision": 0, "default_mode": "user_approval",
                                  "custom_rules": {OPEN: "deny"}})
        assert not waiter.consume()
        assert isinstance(binding.authorize("tool", OPEN, args), InteractiveApprovalRequired)
