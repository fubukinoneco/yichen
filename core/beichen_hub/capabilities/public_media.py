"""Anonymous material lookup and explicitly approved, scoped attachment import."""

from __future__ import annotations

import os
from hashlib import sha256

from core.llm_core.artifacts import OwnedTemporaryOutput
from core.web_search.public_media import PublicMediaError, discover_public_media, download_public_media

from ..connectors.napcat import NAPCAT_CONNECTOR_ID
from ..connectors.napcat_reply import ReplyScope
from ..contracts import (
    ActorKind, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference,
    CapabilityDefinition, CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect,
    EventType, InteractionDecision, InteractionKind, InteractionResponsePayload,
    canonical_json_hash, new_attachment_id, utc_now,
)
from ..conversation_expression import shared_expression_reply_supported
from ..errors import HUB_AGENT_CONFIRMATION_EXPIRED, HubRuntimeError
from ..governance.contracts import HardPermission
from ..public_media import (
    PUBLIC_MEDIA_ATTACHMENT, PUBLIC_MEDIA_DISCOVER, PUBLIC_MEDIA_DISCOVER_TOOL, PUBLIC_MEDIA_DOWNLOAD,
    PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION, PUBLIC_MEDIA_DOWNLOAD_TOOL, PUBLIC_MEDIA_FORMATS,
    public_media_download_prompt, public_media_target,
)
from ..public_web import PUBLIC_WEB_EXACT_CONFIRMATION, PUBLIC_WEB_MAX_URL_BYTES, public_web_approval_prompt
from ..sidecar_protocol import SidecarHostGatewayError
from .execution_evidence import ToolExecutionOriginKind
from .host_command_approval import has_native_host_confirmation
from .provider import CapabilityRegistration
from .public_web import PublicWebProvider


def media_connector(context) -> str | None:
    root, trigger = context.root_event, context.trigger_event
    caller = context.execution_caller_binding()
    if (root is None or trigger is None or root.event_type != EventType.MESSAGE
            or not root.direct_user_interaction or not trigger.direct_user_interaction
            or root.actor.kind != ActorKind.USER or root.reply_target is None or trigger.reply_target is None
            or root.event_id != context.event_id or root.source != context.source
            or root.actor != context.actor or root.session != context.session
            or caller.origin_kind != ToolExecutionOriginKind.MODEL or caller.origin_operation_id is not None
            or caller.protocol_invocation_id is not None or caller.parent_operation_id is not None
            or context.budget_owner_run_id is not None or context.monitoring_parent_invocation_id is not None
            or context.is_cancelled()):
        return None
    if (root.source.adapter == NAPCAT_CONNECTOR_ID and root.source.module_id == NAPCAT_CONNECTOR_ID
            and trigger.source.adapter == NAPCAT_CONNECTOR_ID and trigger.source.module_id == NAPCAT_CONNECTOR_ID
            and root.source.instance_id == trigger.source.instance_id):
        scope = ReplyScope.for_interaction(root, trigger)
        if scope is not None and all(
            event.reply_target.metadata.get("onebot_account_id") == scope.self_id
            for event in (root, trigger)
        ):
            return "qq"
    if shared_expression_reply_supported(root, trigger, run_id=context.run_id):
        return "framework"
    return None


class PublicMediaProvider(PublicWebProvider):
    provider_id = "beichen.web_media"

    def __init__(self, bridge, artifacts, *, authorize_qq_write=None):
        super().__init__(bridge)
        self._artifacts = artifacts
        self._authorize_qq_write = authorize_qq_write

    def load(self):
        args = {"type": "object", "properties": {"url": {"type": "string", "minLength": 1,
            "maxLength": PUBLIC_WEB_MAX_URL_BYTES}}, "required": ["url"], "additionalProperties": False}
        for capability, tool, description, effect, output in (
            (PUBLIC_MEDIA_DISCOVER, PUBLIC_MEDIA_DISCOVER_TOOL,
             "在一个精确公开网页中匿名查找图片和视频候选。只返回标题、链接和类型，未下载、未核实图片内容或版权。",
             CapabilitySideEffect.READ, "candidates"),
            (PUBLIC_MEDIA_DOWNLOAD, PUBLIC_MEDIA_DOWNLOAD_TOOL,
             "经独立本人确认，从一个精确公开 HTTPS 地址下载图片或 MP4，作为当前对话的受管附件；只选实际候选或用户明确地址。"
             "仅成功回执可视为已取件，不等于已发送、已识别内容或取得转载授权。禁止改发路径、登录、自动转发或未知时重试。",
             CapabilitySideEffect.EXTERNAL, "prepared"),
        ):
            yield CapabilityRegistration(CapabilityDefinition(
                capability_id=capability, llm_name=tool, description=description, side_effect=effect,
                input_schema=args, output_schema={"type": "object", "required": [output]}, timeout_seconds=35,
            ), self, guard=self, manual_confirmation_only=True)

    @staticmethod
    def _target(arguments):
        return public_media_target(arguments.get("url")) if arguments.keys() == {"url"} else None

    def _channel(self, context):
        if self._bridge is None:
            return None
        if self.local_scope(context) is not None:
            return "native"
        channel = media_connector(context)
        return channel if channel is not None and self._bridge.can_check_public_media_policy(context, channel) else None

    def _qq_write_allowed(self, context):
        binding = context.governance_caller_binding
        try:
            return (binding is not None and binding.run_id == context.run_id and self._authorize_qq_write is not None
                    and self._authorize_qq_write(binding, HardPermission.WORKSPACE_WRITE) is True)
        except Exception:
            return False

    def evaluate(self, request, definition, context):
        channel, url = self._channel(context), self._target(request.arguments)
        if channel is None or url is None:
            return self._deny("当前会话不能验证公开素材来源，或网址不是允许的精确公开 HTTPS 地址。")
        if request.capability_id == PUBLIC_MEDIA_DISCOVER:
            if channel == "native":
                return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
                    code=PUBLIC_WEB_EXACT_CONFIRMATION, message="需要当前对话的公开网页读取批准。",
                    confirmation_subject=public_web_approval_prompt(url, conversation=False))
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        if channel == "framework":
            return self._deny("当前互联会话不支持下载审批和受管素材取件。可以查询公开候选。")
        if channel == "qq" and not self._qq_write_allowed(context):
            return self._deny("仅有本机受管写入权限的当前 QQ 发起人可以批准取件；未下载。")
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code=PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION, message="需要本人单独批准本次公开素材取件。",
            confirmation_subject=public_media_download_prompt(url))

    @staticmethod
    def _deny(message):
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY,
                                        code="beichen.public_media_denied", message=message)

    def _generation(self, context, channel, url, purpose):
        try:
            generation = self._bridge.public_media_policy_generation(context, channel, url, purpose)
        except SidecarHostGatewayError:
            generation = None
        if type(generation) is not int or generation < 0:
            raise HubRuntimeError("beichen.public_media_policy_denied", "不能确认当前渠道或原站点允许这项操作。")
        return generation

    def site_policy_generation(self, arguments, context):
        url = self._target(arguments)
        if url is None or self._channel(context) != "native":
            raise HubRuntimeError("beichen.public_media_policy_denied", "当前本机会话或素材来源已失效。")
        return self._generation(context, "native", url, "discover")

    @staticmethod
    def _confirmed(context, request, channel):
        grant = context.confirmation_grant
        if (grant is None or grant.expires_at is None or grant.expires_at <= utc_now()
                or grant.run_id != request.run_id or grant.tool_call_id != request.tool_call_id
                or grant.capability_id != request.capability_id or grant.arguments_hash != request.arguments_hash
                or context.automatic_confirmation_approved):
            return False
        response = context.trigger_event.payload
        if channel == "native":
            return (has_native_host_confirmation(context) and isinstance(response, InteractionResponsePayload)
                    and (request.capability_id != PUBLIC_MEDIA_DOWNLOAD or response.decision_feedback is None))
        return (channel == "qq" and isinstance(response, InteractionResponsePayload)
                and response.interaction_kind == InteractionKind.CONFIRMATION
                and response.decision == InteractionDecision.ACCEPTED and response.decision_feedback is None
                and response.run_id == grant.run_id and response.interaction_id == grant.interaction_id)

    def execute(self, arguments, context):
        request, url, channel = context.current_execution_request, self._target(arguments), self._channel(context)
        if (url is None or channel is None or request is None or request.execution_id != context.current_execution_id
                or request.capability_id not in {PUBLIC_MEDIA_DISCOVER, PUBLIC_MEDIA_DOWNLOAD}
                or request.arguments_hash != canonical_json_hash(arguments)):
            raise HubRuntimeError("beichen.public_media_denied", "未取得当前会话和素材的受权凭据。")
        purpose = "download" if request.capability_id == PUBLIC_MEDIA_DOWNLOAD else "discover"
        if purpose == "download" and channel == "framework":
            raise HubRuntimeError("beichen.public_media_denied", "互联会话不支持公开素材取件。")
        scoped = purpose == "discover" and channel == "native" and context.assert_public_web_authorized is not None
        must_confirm = purpose == "download" or (channel == "native" and not scoped)

        def require_current():
            if (self._channel(context) != channel or (must_confirm and not self._confirmed(context, request, channel))
                    or (purpose == "download" and channel == "qq" and not self._qq_write_allowed(context))):
                raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED, "当前会话或这次素材取件的批准已结束。")

        require_current()
        expected = (context.assert_public_web_authorized(request) if scoped
                    else self._generation(context, channel, url, purpose))

        def check():
            require_current()
            if self._generation(context, channel, url, purpose) != expected:
                raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED, "站点规则已改变，未继续导入公开素材。")

        try:
            if purpose == "discover":
                candidates = discover_public_media(url, check=check)
                return {"candidates": [item for item in candidates if self._target({"url": item.get("url")}) == item.get("url")],
                        "downloaded": False}
            material = download_public_media(url, check=check)
            return self._attach(material, url, check)
        except PublicMediaError as error:
            raise HubRuntimeError("beichen.public_media_" + error.code, "未取得可确认的公开素材，不要自动重试。") from None

    def _attach(self, material, expected_url, check):
        if material.url != expected_url or material.mime_type not in PUBLIC_MEDIA_FORMATS:
            raise HubRuntimeError("beichen.public_media_invalid", "素材回执和已批准地址不一致。")
        kind, suffix, limit = PUBLIC_MEDIA_FORMATS[material.mime_type]
        media_type = AttachmentMediaType(kind)
        if type(material.content) is not bytes or not 0 < len(material.content) <= limit:
            raise HubRuntimeError("beichen.public_media_invalid", "素材字节数超出允许范围。")
        manager = self._artifacts()
        root = manager.artifact_dir
        if root.resolve(strict=True) != root or not root.is_dir():
            raise HubRuntimeError("beichen.public_media_attachment_unavailable", "当前会话的受管附件目录不可用。")
        attachment_id = new_attachment_id()
        target = root / (attachment_id + suffix)
        snapshot = None
        try:
            check()
            with target.open("xb") as stream:
                info = os.fstat(stream.fileno())
                snapshot = OwnedTemporaryOutput(target, info.st_dev, info.st_ino)
                stream.write(material.content)
            check()
            if manager.validate_local_path(str(target)) != target or target.stat().st_size != len(material.content):
                raise OSError("owned media changed")
            attachment = AttachmentReference(attachment_id=attachment_id, media_type=media_type,
                filename=material.name, mime_type=material.mime_type, size_bytes=len(material.content),
                locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(target), temporary=True)],
                metadata={PUBLIC_MEDIA_ATTACHMENT: sha256(material.content).hexdigest()})
        except BaseException:
            if snapshot is not None:
                snapshot.release()
            raise
        return {"prepared": True, "media_type": media_type.value, "size_bytes": len(material.content),
                "_response_attachments": [attachment.model_dump(mode="json")]}
