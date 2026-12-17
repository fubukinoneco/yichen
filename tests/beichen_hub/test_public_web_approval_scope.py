"""Local Beichen approval boundary; the native host is a no-network double."""

from dataclasses import replace
from datetime import timedelta
from hashlib import sha256

import pytest

from core.beichen_hub.capabilities.approval_review import REVIEW_REQUIRED, ToolApprovalReviewProvider, ToolApprovalReviews
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.public_media import PublicMediaProvider
from core.beichen_hub.capabilities.public_web import PublicWebProvider
from core.beichen_hub.connectors.native import NativeInteractionConnector, bind_native_expression_reply
from core.beichen_hub.connectors.napcat import NapCatQQConnector
from core.beichen_hub.contracts import (
    CapabilityPolicyDecision, CapabilityPolicyOutcome, ConfirmationGrant, EventType, HubRunStatus, InteractionDecision,
    InteractionKind, InteractionResponsePayload, LogicalWorkThreadRef, SubmissionResult, ToolCallItem, ToolExecutionStatus,
    canonical_json_hash, new_event_id, new_invocation_id, new_run_id, new_wait_id, utc_now,
)
from core.beichen_hub.errors import HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP, HUB_AGENT_CONFIRMATION_REJECTED
from core.beichen_hub.governance.contracts import HardPermission
from core.beichen_hub.public_media import (
    PUBLIC_MEDIA_ATTACHMENT, PUBLIC_MEDIA_DISCOVER, PUBLIC_MEDIA_DISCOVER_TOOL, PUBLIC_MEDIA_DOWNLOAD,
    PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION, PUBLIC_MEDIA_DOWNLOAD_TOOL,
)
from core.beichen_hub.public_web import (
    PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_CONVERSATION_CONFIRMATION, PUBLIC_WEB_EXACT_CONFIRMATION, PUBLIC_WEB_TOOL,
    public_web_source_ref,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings
from core.web_search.public_media import PublicMedia

from .test_capability_executor import setup_executor
from .test_tool_approval_directory_access import review_arguments


FIRST = "https://example.com/First"
SECOND = "https://example.org/Second"
BODY = "An exact public text receipt, fixture only."


class _Host:
    def __init__(self):
        self.generation = 0
        self.denied_sites = set()
        self.reads = []
        self.allow_qq_write = False

    def can_read_public_web(self, context):
        return True

    def can_check_public_media_policy(self, context, channel):
        return channel == "qq"

    def public_web_policy_generation(self, context, url):
        if url in self.denied_sites:
            raise SidecarHostGatewayError("browser_service.public_read_site_denied")
        return self.generation

    def public_media_policy_generation(self, context, channel, url, purpose):
        assert channel in {"native", "qq"} and purpose in {"discover", "download"}
        return self.public_web_policy_generation(context, url)

    def read_public_web(self, context, url, *, expected_site_policy_generation):
        assert url not in self.denied_sites
        assert expected_site_policy_generation in {None, self.generation}
        self.reads.append((str(context.run_id), url, expected_site_policy_generation))
        return {"url": url, "source_identity_ref": public_web_source_ref(url), "body_excerpt": BODY,
                "content_sha256": sha256(BODY.encode()).hexdigest()}


class _OuterPolicy:
    outcome = CapabilityPolicyOutcome.ALLOW

    def evaluate(self, request, definition, context):
        if request.capability_id != PUBLIC_WEB_CAPABILITY or self.outcome == CapabilityPolicyOutcome.ALLOW:
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        return CapabilityPolicyDecision(outcome=self.outcome, code="fixture.policy", message="fixture policy",
            confirmation_subject="fixture policy" if self.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION else None)


@pytest.fixture
def local_web(tmp_path):
    host, policy, reviews = _Host(), _OuterPolicy(), ToolApprovalReviews()
    artifacts = ArtifactManager(MediaSettings(), base_dir=tmp_path)
    def authorize_qq(binding, permission):
        assert permission == HardPermission.WORKSPACE_WRITE
        return host.allow_qq_write and binding.principal_id == "real-qq-principal"

    registry, executor, audit, catalog, base = setup_executor(tmp_path,
        (*PublicWebProvider(host).load(), *PublicMediaProvider(host, lambda: artifacts, authorize_qq_write=authorize_qq).load(),
         *ToolApprovalReviewProvider(reviews).load()), policy=policy,
        automatic_tool_approval=lambda _: True, approval_reviews=reviews)

    def event(run_id, *, session, owner, login, interaction_id=None):
        connector, captured = NativeInteractionConnector(), []
        scope = {"owner_id": owner, "principal_id": ("a" if owner == "owner" else "b") * 64,
                 "workspace_id": "test-workspace", "desktop_session_id": session,
                 "desktop_worker_generation": login, "host_command_operator": True}

        def capture(inbound):
            captured.append(bind_native_expression_reply(inbound))
            return SubmissionResult(event_id=inbound.event_id, run_id=run_id, accepted=True,
                                    current_status=HubRunStatus.QUEUED)

        kwargs = dict(channel_id="fixture", model_id="fixture", session_id=session, workspace_id="test-workspace",
                      actor_id=owner, external_event_id=f"conversation-{new_invocation_id()}",
                      trusted_host_scope=scope, event_submitter=capture)
        if interaction_id is None:
            connector.submit_text(None, text="Use these public sources", **kwargs)
        else:
            connector.submit_interaction(None, text="", run_id=run_id, interaction_id=interaction_id,
                interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED, **kwargs)
        return captured[0]

    def conversation(session="book-club", owner="owner", login=1, runtime=1, qq=False):
        run_id = new_run_id()
        if qq:
            connector = NapCatQQConnector()
            info = connector.information_from_onebot_event({"post_type": "message", "message_type": "private",
                "sub_type": "friend", "self_id": 55555, "user_id": 22222, "message_id": 93,
                "message": [{"type": "text", "data": {"text": "Find the illustration"}}]})
            root = connector.bridge.to_inbound_event(info)
            assert root.reply_target is not None and root.direct_user_interaction
            target = root.reply_target.model_copy(update={"metadata": {**root.reply_target.metadata, "onebot_account_id": "55555"}})
            root = root.model_copy(update={"reply_target": target})
        else:
            root = event(run_id, session=session, owner=owner, login=login)
        return replace(base, run_id=run_id, invocation_id=new_invocation_id(), event_id=root.event_id,
                       source=root.source, actor=root.actor, session=root.session, reply_target=root.reply_target,
                       root_event=root, trigger_event=root, runtime_generation=runtime,
                       governance_caller_binding=GovernanceCallerBinding(run_id, "real-qq-principal", "test", 1) if qq else None,
                       logical_work_thread=LogicalWorkThreadRef(), allow_legacy_model_without_invocation_grant=True)

    def execute(call, context):
        return executor.execute_ordered([call], catalog=catalog, context=context).results[0]

    def reviewed(context, url=FIRST, tool=PUBLIC_WEB_TOOL):
        first_call = ToolCallItem(tool_name=tool, arguments={"url": url})
        first = execute(first_call, context)
        assert first.error_code == REVIEW_REQUIRED, first
        review = ToolCallItem(tool_name="review_tool_approval", arguments=review_arguments(first.output["review_reference"]))
        assert execute(review, context).status == ToolExecutionStatus.SUCCEEDED
        call = ToolCallItem(tool_name=tool, arguments=first_call.arguments)
        return call, execute(call, context)

    def approve(context, call, *, scoped=True):
        grant = ConfirmationGrant(run_id=context.run_id, interaction_id=new_wait_id(), tool_call_id=call.tool_call_id,
            capability_id={PUBLIC_WEB_TOOL: PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER_TOOL: PUBLIC_MEDIA_DISCOVER,
                PUBLIC_MEDIA_DOWNLOAD_TOOL: PUBLIC_MEDIA_DOWNLOAD}[call.tool_name],
            arguments_hash=canonical_json_hash(call.arguments),
            catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
            work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
            session_id=context.session.session_id, run_revision=1, expires_at=utc_now() + timedelta(minutes=2))
        if context.source.adapter == "napcat.qq.main":
            answer = context.root_event.model_copy(update={"event_id": new_event_id(), "event_type": EventType.INTERACTION_RESPONSE,
                "payload": InteractionResponsePayload(run_id=context.run_id, interaction_id=grant.interaction_id,
                    interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED)})
        else:
            scope = context.source.metadata["beichen_trusted_host_scope"]
            answer = event(context.run_id, session=grant.session_id, owner=scope["owner_id"],
                           login=scope["desktop_worker_generation"], interaction_id=grant.interaction_id)
        consumed = set()

        def consume(request):
            if consumed or request.tool_call_id != call.tool_call_id or request.arguments_hash != grant.arguments_hash:
                return False
            consumed.add(request.execution_id)
            return True

        authorized = replace(context, trigger_event=answer, confirmation_grant=grant,
                             consume_confirmation_grant=consume, public_web_conversation_confirmed=scoped)
        prepared = executor.reopen_confirmation_batch([call], confirmation_index=0, catalog=catalog, context=authorized)
        return executor.execute_ordered([call], catalog=catalog, context=authorized, prepared_requests=prepared,
                                        prepared_from_index=0).results[0]

    try:
        yield host, policy, executor, audit, conversation, reviewed, approve, execute
    finally:
        executor.stop()
        registry.stop()


def test_same_login_and_conversation_can_read_again_with_fresh_review_and_linked_audit(local_web):
    host, _, executor, audit, new_run, reviewed, approve, execute = local_web
    root, next_run = new_run(), new_run()
    call, pending = reviewed(root)
    assert pending.error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION and host.reads == []
    first = approve(root, call)
    assert first.status == ToolExecutionStatus.SUCCEEDED, first
    second = reviewed(next_run, SECOND)[1]
    assert second.status == ToolExecutionStatus.SUCCEEDED, second
    assert second.output["source_identity_ref"] == public_web_source_ref(SECOND)
    assert host.reads == [(str(root.run_id), FIRST, 0), (str(next_run.run_id), SECOND, 0)]
    original, reused = audit.approval_decisions
    assert (original["approval_mode"], original["approval_basis"]) == ("human", "native_public_web_grant")
    assert (reused["approval_mode"], reused["approval_basis"]) == ("leased", "native_public_web_scope")
    assert reused["source_approval_execution_id"] == str(first.execution_id)
    assert reused["decision_id"] == f"{second.execution_id}:approval"
    assert original["review_reference"] != reused["review_reference"]

    for changed in [new_run(session="other-book-club"), new_run(owner="other-owner"),
                    new_run(login=2), new_run(runtime=2)]:
        assert reviewed(changed, SECOND)[1].error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
    for not_local in (replace(new_run(), budget_owner_run_id=new_run_id()),
                      replace(new_run(), trigger_event=None)):
        forged = ToolCallItem(tool_name=PUBLIC_WEB_TOOL, arguments={"url": SECOND})
        assert execute(forged, not_local).status == ToolExecutionStatus.DENIED
    executor.revoke_public_web_approval("owner", "test-workspace", "book-club")
    assert reviewed(new_run(), SECOND)[1].error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
    assert len(host.reads) == len(audit.approval_decisions) == 2


def test_site_revoke_restore_and_outer_policy_do_not_reuse_prior_scope(local_web):
    host, policy, _, _, new_run, reviewed, approve, execute = local_web
    root = new_run()
    call, _ = reviewed(root)
    assert approve(root, call).status == ToolExecutionStatus.SUCCEEDED

    host.denied_sites.add(SECOND)
    host.generation += 1
    blocked = reviewed(new_run(), SECOND)[1]
    assert blocked.status == ToolExecutionStatus.DENIED and blocked.error_code == "beichen.public_web_policy_denied"
    host.denied_sites.clear()
    host.generation += 1
    later = new_run()
    call, pending = reviewed(later, SECOND)
    assert pending.error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
    host.generation += 1  # Settings changed again with the approval card open.
    assert approve(later, call).error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION

    policy.outcome = CapabilityPolicyOutcome.DENY
    target = ToolCallItem(tool_name=PUBLIC_WEB_TOOL, arguments={"url": SECOND})
    denied = execute(target, new_run())
    assert denied.status == ToolExecutionStatus.DENIED and denied.error_code == "fixture.policy"
    policy.outcome = CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    assert reviewed(new_run(), SECOND)[1].error_code == PUBLIC_WEB_EXACT_CONFIRMATION
    assert len(host.reads) == 1


def test_legacy_exact_consent_never_starts_a_conversation_scope(local_web):
    host, _, _, _, new_run, reviewed, approve, _ = local_web
    host.generation = None
    root = new_run()
    call, exact = reviewed(root)
    assert exact.error_code == PUBLIC_WEB_EXACT_CONFIRMATION
    host.generation = 0  # The earlier card did not describe reusable consent.
    assert approve(root, call, scoped=False).status == ToolExecutionStatus.SUCCEEDED
    assert host.reads == [(str(root.run_id), FIRST, None)]
    assert reviewed(new_run(), SECOND)[1].error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION


@pytest.mark.parametrize("code", [HUB_AGENT_CONFIRMATION_REJECTED, HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP,
                                  "HUB-CAPABILITY-APPROVAL-AUDIT-UNAVAILABLE"])
def test_nonexecuted_confirmation_does_not_issue_scope(local_web, code):
    host, _, executor, audit, new_run, reviewed, approve, _ = local_web
    root = new_run()
    call, pending = reviewed(root)
    assert pending.error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
    if code == "HUB-CAPABILITY-APPROVAL-AUDIT-UNAVAILABLE":
        audit.fail_approval = True
        assert approve(root, call).error_code == code
    else:
        executor.resolve_confirmation_without_execution([pending], confirmation_index=0, code=code,
                                                        message="fixture refused dispatch", root_event=root.root_event)
    assert reviewed(new_run(), SECOND)[1].error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
    assert host.reads == audit.approval_decisions == []


def test_media_discovery_reuses_web_scope_but_download_requires_its_own_exact_approval(local_web, monkeypatch, tmp_path):
    _, _, _, audit, new_run, reviewed, approve, _ = local_web
    source, file_url = FIRST, "https://example.com/art.png"
    calls = []
    data = b"fixture bytes; shared transport validates the real format"

    def discover(url, *, check):
        check()
        calls.append(("discover", url))
        return [{"url": file_url, "kind": "image", "title": "A candidate, not a read"}]

    def download(url, *, check):
        check()
        calls.append(("download", url))
        return PublicMedia(url, "image/png", "art.png", data)

    monkeypatch.setattr("core.beichen_hub.capabilities.public_media.discover_public_media", discover)
    monkeypatch.setattr("core.beichen_hub.capabilities.public_media.download_public_media", download)
    origin, following = new_run(), new_run()
    read, _ = reviewed(origin)
    assert approve(origin, read).status == ToolExecutionStatus.SUCCEEDED
    discovery = reviewed(following, source, PUBLIC_MEDIA_DISCOVER_TOOL)[1]
    assert discovery.status == ToolExecutionStatus.SUCCEEDED, discovery
    assert discovery.output["downloaded"] is False and "body_excerpt" not in discovery.output
    assert discovery.output["candidates"][0]["url"] == file_url and not discovery.response_attachments
    call, pending = reviewed(new_download := new_run(), file_url, PUBLIC_MEDIA_DOWNLOAD_TOOL)
    assert pending.error_code == PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION and file_url in pending.confirmation_subject
    assert calls == [("discover", source)] and not list((tmp_path / "artifacts").iterdir())
    result = approve(new_download, call, scoped=False)
    assert result.status == ToolExecutionStatus.SUCCEEDED, result
    attachment, = result.response_attachments
    assert attachment.filename == "art.png" and attachment.locators[0].temporary
    assert attachment.metadata[PUBLIC_MEDIA_ATTACHMENT] == sha256(data).hexdigest()
    target, = (tmp_path / "artifacts").iterdir()
    assert target.name == f"{attachment.attachment_id}.png" and target.read_bytes() == data
    assert result.output["prepared"] is True and str(target) not in str(result.output)
    assert calls == [("discover", source), ("download", file_url)]
    assert [item["approval_mode"] for item in audit.approval_decisions] == ["human", "leased", "human"]
    assert reviewed(new_run(), file_url, PUBLIC_MEDIA_DOWNLOAD_TOOL)[1].error_code == PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION


def test_site_revision_change_cannot_leave_prepared_material(local_web, monkeypatch, tmp_path):
    host, _, _, _, new_run, reviewed, approve, _ = local_web
    url = "https://example.com/art.mp4"

    def cancelled_download(url, *, check):
        check()
        host.generation += 1
        return PublicMedia(url, "video/mp4", "art.mp4", b"fixture only")

    monkeypatch.setattr("core.beichen_hub.capabilities.public_media.download_public_media", cancelled_download)
    run = new_run()
    call, pending = reviewed(run, url, PUBLIC_MEDIA_DOWNLOAD_TOOL)
    assert pending.error_code == PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION
    result = approve(run, call, scoped=False)
    assert result.status != ToolExecutionStatus.SUCCEEDED and not result.response_attachments
    assert not list((tmp_path / "artifacts").iterdir())


def test_qq_discovery_and_same_requester_exact_permission_without_native_borrow(local_web, monkeypatch):
    host, _, _, _, new_run, reviewed, approve, execute = local_web
    calls = []
    url = "https://example.com/image.png"

    def discover(url, *, check):
        check()
        calls.append("discover")
        return []

    def download(url, *, check):
        check()
        calls.append("download")
        return PublicMedia(url, "image/png", "qq.png", b"fixture only")

    monkeypatch.setattr("core.beichen_hub.capabilities.public_media.discover_public_media", discover)
    monkeypatch.setattr("core.beichen_hub.capabilities.public_media.download_public_media", download)
    run = new_run(qq=True)
    discovery = execute(ToolCallItem(tool_name=PUBLIC_MEDIA_DISCOVER_TOOL, arguments={"url": FIRST}), run)
    assert discovery.status == ToolExecutionStatus.SUCCEEDED, discovery
    new_download = lambda: ToolCallItem(tool_name=PUBLIC_MEDIA_DOWNLOAD_TOOL, arguments={"url": url})
    denied = execute(new_download(), run)
    assert denied.status == ToolExecutionStatus.DENIED and calls == ["discover"]
    host.allow_qq_write = True
    bad_claim = replace(run, governance_caller_binding=replace(run.governance_caller_binding, principal_id="other"))
    assert execute(new_download(), bad_claim).status == ToolExecutionStatus.DENIED
    call, pending = reviewed(run, url, PUBLIC_MEDIA_DOWNLOAD_TOOL)
    assert pending.error_code == PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION and calls == ["discover"]
    result = approve(run, call, scoped=False)
    assert result.status == ToolExecutionStatus.SUCCEEDED, result
    assert calls == ["discover", "download"] and len(result.response_attachments) == 1
