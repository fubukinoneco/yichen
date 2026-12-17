"""Current-turn public material discovery and exact native-owner import."""

from collections.abc import Callable
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from hashlib import sha256
import re
from time import monotonic_ns
from typing import Literal
from urllib.parse import urlsplit

from core.web_search.public_media import PublicMediaError, canonical_media_url, discover_public_media, download_public_media
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, valid_object_id
from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers, canonical_sha256
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF

from .agents import ACTIVE, AgentState
from .attachments import AttachmentError, GeneratedAttachmentOrigin
from .contracts import FrameworkError, ToolCapability
from .storage import STORAGE_FAILURES, digest
from .tools import _AgentBackend, _tool_bundle


PUBLIC_MEDIA_REF = "workbench.common.public-media.v1"
DISCOVER_OPERATION = "public_media_discover"
DOWNLOAD_OPERATION = "public_media_download"
_AUTHORITY = "conversation.framework.public-media.execution.v1"
_DENIED = "public_media_denied"
_DOWNLOAD_REVISION = "conversation.public-media.v1:"
_TIMEOUT_MS = 60_000
_EXTENSIONS = {"image/png": "png", "video/mp4": "mp4"}
_KNOWN_NO_IMPORT = frozenset("conversation.framework." + reason for reason in (
    _DENIED, "actor_denied", "binding_denied", "session_denied", "attachment_scope_denied",
    "agent_turn_changed", "agent_target_unavailable", "design_denied", "design_material_invalid",
    "design_material_limit", "design_material_unavailable",
))


def _arguments(value):
    if (type(value) is not dict or set(value) != {"action", "url"}
            or value["action"] not in ("discover", "import")
            or type(value["url"]) is not str or len(value["url"]) > 2048):
        raise FrameworkError(_DENIED)
    try:
        return value["action"], canonical_media_url(value["url"])
    except PublicMediaError as error:
        raise FrameworkError(_DENIED) from error


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: InteractiveBinding
    execution_id: str
    turn_id: str
    turn_epoch: str
    arguments_sha256: str
    effect_current: Callable[[], bool]


@dataclass(frozen=True, slots=True)
class _ImportGrant:
    context: object
    turn_id: str
    turn_epoch: str
    arguments_sha256: str
    revision: str


_dispatch: ContextVar[_Dispatch | None] = ContextVar("conversation_public_media_dispatch", default=None)
_import_grant: ContextVar[_ImportGrant | Literal[False] | None] = ContextVar("conversation_public_media_grant", default=None)


def capture_public_media_approval(pending, arguments):
    # Only the existing exact, consumed human decision can authorize an import.
    if (_import_grant.get() is False and pending.review.ref == PUBLIC_MEDIA_REF and pending.mode == "user_approval"
            and pending.original_policy is not None and pending.original_policy.effect_revision.startswith(_DOWNLOAD_REVISION)):
        _import_grant.set(_ImportGrant(pending.context, pending.turn_id, pending.turn_epoch,
            canonical_sha256(arguments), pending.original_policy.effect_revision))


def run_public_media_effect(effect, turn, call, *, record, authorize_dispatch, current):
    proof = _Dispatch(turn.binding, turn.execution_id, turn.turn_id, turn.turn_epoch,
                      canonical_sha256(call.arguments), current)
    marker = _dispatch.set(None)
    approval_marker = _import_grant.set(False)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or call.descriptor_ref != PUBLIC_MEDIA_REF or type(proof.binding) is not InteractiveBinding
                or proof.binding.child is not None or PUBLIC_MEDIA_REF not in proof.binding.tool_refs
                or not valid_object_id(proof.turn_id) or not valid_object_id(proof.turn_epoch)
                or current() is not True or authorize_dispatch() is not True):
            return False
        issued = True
        _dispatch.set(proof)
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _import_grant.reset(approval_marker)
        _dispatch.reset(marker)


class PublicMediaTools:
    def __init__(self, host):
        self._host = host

    def scope(self, context):
        host = self._host
        if context.beichen_cards or not host._local_host_command_context(context):
            raise FrameworkError(_DENIED)
        project, session = host._bound_scope(context, "send")
        if project.owner_id != context.actor.subject_id or session.owner_id != context.actor.subject_id:
            raise FrameworkError(_DENIED)
        design = host.is_private_design(project.project_id, session.conversation_id)
        if design and not host._design_documents.allows(context):
            raise FrameworkError(_DENIED)
        return project, session, design

    def available(self, context):
        with self._host._guard:
            try:
                self.scope(context)
            except (FrameworkError, *STORAGE_FAILURES):
                return False
            return True

    def _stamp(self, context):
        project, session, design = self.scope(context)
        revision = digest([self._host._native_identity, context.actor.permission_revision,
            project.project_id, project.permission_revision, session.conversation_id, session.permission_revision,
            session.owner_epoch, session.revision, session.permission_mode, design,
            self._host._workspace_permission_policy(context.actor.workspace_id).revision])
        return revision, design

    def policy(self, context, value):
        host = self._host
        try:
            action, url = _arguments(value)
            with host._guard:
                revision, design = self._stamp(context)
                if (action == "discover" and context.scope.permission_mode == "custom"
                        and host._workspace_permission_policy(context.actor.workspace_id).custom_rules.get(
                            WEB_OPEN_DESCRIPTOR_REF) == "deny"):
                    return ToolCapability("denied")
                if action == "import" and not design:
                    if (not hasattr(host, "attachments") or not host._feature(context.actor, "attachment.attach")
                            or not host._feature(context.actor, "attachment.read")):
                        return ToolCapability("denied")
        except (FrameworkError, *STORAGE_FAILURES):
            return ToolCapability("denied")
        if action == "discover":
            return ToolCapability("approvable", effect_revision="conversation.public-web.v1",
                preview={"operation": DISCOVER_OPERATION, "host": urlsplit(url).netloc},
                requires_human_approval=context.scope.permission_mode != "full", review_risk="high",
                review_risk_reason="network_request", custom="user_approval")
        return ToolCapability("approvable", effect_revision=_DOWNLOAD_REVISION + revision,
            preview={"operation": DOWNLOAD_OPERATION, "url": url,
                     "destination": "design_project" if design else "conversation"},
            requires_human_approval=True, review_risk="high", review_risk_reason="network_request", custom="user_approval")

    @staticmethod
    def needs_local_decision(pending):
        policy = pending.original_policy
        return (pending.review.ref == PUBLIC_MEDIA_REF and policy is not None and type(policy.preview) is dict
                and policy.preview.get("operation") == DOWNLOAD_OPERATION)

    def _site_generation(self, context, action, url):
        host = self._host
        token = host._native_context.set(context.actor)
        try:
            reply = host._native_request("browser.public_media_policy", {
                "url": url, "purpose": "discover" if action == "discover" else "download",
            }, timeout=2.0)
        except (SidecarHostGatewayError, FrameworkError) as error:
            raise FrameworkError(_DENIED) from error
        finally:
            host._native_context.reset(token)
        if (type(reply) is not dict or set(reply) != {"site_policy_generation"}
                or type(reply["site_policy_generation"]) is not int or reply["site_policy_generation"] < 0):
            raise FrameworkError(_DENIED)
        return reply["site_policy_generation"]

    def execute(self, proof, action, url, *, attempt_ref, operation_id, control_current, import_grant):
        host = self._host
        context = None

        def live():
            if control_current() is not True or proof.effect_current() is not True:
                raise FrameworkError(_DENIED)
            with host._guard:
                if (context is None or host._issued.get(proof.binding) is not context
                        or not host._tool_ref_current(context, PUBLIC_MEDIA_REF)):
                    raise FrameworkError(_DENIED)
                stamp = self._stamp(context)
                agent = host._agents.owner_record(context.agent_uid)
                policy, _ = host._tool_policy(context, PUBLIC_MEDIA_REF, {"action": action, "url": url})
                if (agent is None or agent.turn_id != proof.turn_id or agent.state not in ACTIVE
                        or agent.state is AgentState.CANCELLING or host._history.unsettled_turn_epoch(
                            context.history_id, proof.turn_id) != proof.turn_epoch
                        or host._tool_approval_mode(context.scope.permission_mode, policy, context=context) == "deny"):
                    raise FrameworkError(_DENIED)
                return stamp

        with host._guard:
            context = host._issued.get(proof.binding)
        initial = live()
        if action == "import" and (type(import_grant) is not _ImportGrant or import_grant.context is not context
                or (import_grant.turn_id, import_grant.turn_epoch) != (proof.turn_id, proof.turn_epoch)
                or import_grant.arguments_sha256 != proof.arguments_sha256 or import_grant.revision != _DOWNLOAD_REVISION + initial[0]):
            raise FrameworkError(_DENIED)
        site_generation = self._site_generation(context, action, url)

        def check():
            if live() != initial or self._site_generation(context, action, url) != site_generation or live() != initial:
                raise FrameworkError(_DENIED)

        if action == "discover":
            candidates = discover_public_media(url, check=check)
            check()
            return {"status": "candidates", "source_url": url, "candidates": candidates}, None
        media = download_public_media(url, check=check)
        check()
        if media.url != url or media.mime_type not in _EXTENSIONS:
            raise FrameworkError(_DENIED)
        if initial[1]:
            def current():
                try:
                    check()
                except (FrameworkError, *STORAGE_FAILURES):
                    return False
                return True

            saved = host._design_documents.import_public_material(proof.binding, media,
                turn_id=proof.turn_id, turn_epoch=proof.turn_epoch, current=current)
            return {"status": "imported", "destination": "design_project", **saved}, operation_id
        saved = self._publish_attachment(context, proof, media, attempt_ref, operation_id, check)
        return {"status": "imported", "destination": "conversation", **saved}, operation_id

    def _publish_attachment(self, context, proof, media, attempt_ref, operation_id, check):
        host = self._host
        with host._guard:
            spans = [span for span in host._history.open_timing(context.history_id) if span["kind"] == "tool"
                     and "lane_agent_uid" not in span and (span["turn_id"], span["turn_epoch"]) == (proof.turn_id, proof.turn_epoch)
                     and attempt_ref == "attempt-" + span["tool_attempt_id"]]
            if len(spans) != 1:
                raise FrameworkError(_DENIED)
            span, = spans
        project_id, conversation_id = context.scope.project_id, context.scope.conversation_id
        content_sha = sha256(media.content).hexdigest()
        witness = digest([media.url, media.mime_type, content_sha, operation_id, attempt_ref, context.approval_revision])
        origin = GeneratedAttachmentOrigin(project_id, conversation_id, context.scope.owner_epoch,
            proof.turn_id, proof.turn_epoch, span["tool_effect_id"], span["segment_id"], attempt_ref, operation_id, witness)

        @contextmanager
        def commit_guard():
            with host._guard:
                check()
                if host._history.timing_segment(context.history_id, span["segment_id"]) != span:
                    raise FrameworkError(_DENIED)
                host.attachment_scope(conversation_id, "attach")
                yield

        extension = _EXTENSIONS[media.mime_type]
        name = (media.name if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,95}\." + extension, media.name)
                else "public-media-" + content_sha[:16] + "." + extension)
        token = host._native_context.set(context.actor)
        try:
            stored = host.attachments.owner.publish_public_media(conversation_id, request_id=operation_id, name=name,
                content=media.content, mime_type=media.mime_type, source_url=media.url, sha256=content_sha,
                receipt_ref="public-media:" + witness, commit_guard=commit_guard, origin=origin)
        except AttachmentError as error:
            if error.code not in {"conversation.attachment_denied", "conversation.generated_attachment_invalid",
                                  "conversation.attachment_removed"}:
                raise
            raise FrameworkError(_DENIED) from error
        finally:
            host._native_context.reset(token)
        return {"ref": "artifact:" + content_sha, "name": stored["name"], "mime_type": media.mime_type,
                "size_bytes": stored["size"], "source_url": media.url}


class _Backend:
    descriptor_ref = PUBLIC_MEDIA_REF

    def __init__(self, owner):
        self._owner = owner

    def query(self, request, *, context):
        context.assert_request(request)
        return None  # Never replay a network request or an uncertain owned write.

    reconcile = query

    def execute(self, request, *, context):
        context.assert_request(request)
        control = context.execution_control()
        control.assert_current_authority(allow_observation=False)
        proof = _dispatch.get()
        grant = _import_grant.get()
        _dispatch.set(None)
        _import_grant.set(None)
        args = _thaw_json_containers(request.arguments)
        started = monotonic_ns()

        def outcome(**fields):
            return _AgentBackend._outcome(request, started, prefix="conversation-public-media", authority_ref=_AUTHORITY, **fields)

        if (proof is None or request.source_artifacts or request.descriptor_ref != PUBLIC_MEDIA_REF
                or proof.execution_id != request.execution_id or proof.arguments_sha256 != canonical_sha256(args)):
            return outcome(code="conversation.framework." + _DENIED)
        try:
            action, url = _arguments(args)
            binding = proof.binding
            operation_id = digest([PUBLIC_MEDIA_REF, binding.project_id, binding.conversation_id, binding.owner_epoch,
                proof.turn_id, proof.turn_epoch, request.execution_id, request.idempotency_key])[:32]

            def current():
                control.checkpoint_deadline()
                return not context.is_cancelled()

            result, effect = self._owner.execute(proof, action, url, attempt_ref=request.attempt_ref,
                operation_id=operation_id, control_current=current, import_grant=grant)
        except PublicMediaError as error:
            return outcome(payload={"status": "unavailable", "reason": error.code})
        except FrameworkError as error:
            if error.code not in _KNOWN_NO_IMPORT:
                raise
            return outcome(code=error.code, cancelled=context.is_cancelled())
        return outcome(payload=result, effect_ref="conversation-public-media:" + effect if effect is not None else None)


def create_public_media_bundle(owner, *, checked_at_unix_ms):
    return _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=_Backend(owner),
        name="Public images and videos", description=(
            "After web search or reading a relevant public source, use discover with its anonymous HTTPS page URL if you need "
            "candidate media links. To include one specific public image or MP4, use import with its exact direct HTTPS URL; "
            "each import needs separate approval. Never click browser links to download, pass cookies, invent URLs or refs, "
            "or retry an unknown import. Use only the confirmed ref in an independent yc1 block, for example "
            '```yc1\n{"type":"media","ref":"CONFIRMED_REF"}\n```. Optionally add side (left/right) and text together, '
            "and caption. In Design use the confirmed material ref in the actual page write; the import only adds a material."),
        schema={"type": "object", "required": ["action", "url"], "additionalProperties": False, "properties": {
            "action": {"type": "string", "enum": ["discover", "import"]},
            "url": {"type": "string", "minLength": 1, "maxLength": 2048}}}, permission=PUBLIC_MEDIA_REF,
        authority_ref=_AUTHORITY, sandbox_ref="conversation.framework.public-media-owned-copy.v1",
        network_ref="workbench.web.pinned-public-dns.v1", timeout_ms=_TIMEOUT_MS, reservation_bytes=24 * 1024,
        working_set_bytes=128 * 1024 * 1024)
