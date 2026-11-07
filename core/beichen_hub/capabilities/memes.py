"""Progressively disclosed meme tools; reads never publish attachments."""
from __future__ import annotations

import base64
from pathlib import Path
from typing import Any

from ..contracts import AttachmentContentPart, AttachmentLocatorKind, AttachmentMediaType, CapabilityDefinition, CapabilityFailurePolicy, CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect
from ..errors import HubRuntimeError
from ..memes.service import MAX_ITEM_TAGS, MemeLibraryError, MemeLibraryService
from ..sequence_protocol.package_archive import read_owned_file
from .provider import CapabilityRegistration, ToolExecutionContext


PACKAGE_ID = "beichen.behavior.communication.memes"
_STRING = {"type": "string", "minLength": 1, "maxLength": 128}
_IDS = {"type": "array", "items": _STRING, "uniqueItems": True}
_TAG_IDS = {**_IDS, "maxItems": MAX_ITEM_TAGS}
_OPERATIONS = ["category.create", "category.update", "category.delete", "tag.create", "tag.update", "tag.delete", "tag.merge", "item.update", "item.trash", "item.restore", "item.delete", "command.update"]


def _schema(properties: dict[str, Any], required: list[str] | None = None) -> dict[str, Any]:
    return {"type": "object", "properties": properties, "required": required or [], "additionalProperties": False}


def _current_image(context: ToolExecutionContext, identity: str) -> bytes:
    event = getattr(context, "trigger_event", None)
    if event is None:
        raise MemeLibraryError("attachment_unavailable", "当前触发消息没有可导入附件")
    matches = [part.attachment for part in event.payload.content if isinstance(part, AttachmentContentPart) and part.attachment.attachment_id == identity]
    if len(matches) != 1 or matches[0].media_type not in {AttachmentMediaType.IMAGE, AttachmentMediaType.FILE}:
        raise MemeLibraryError("attachment_unavailable", "只能导入当前消息的受管图片附件")
    attachment = matches[0]
    limit = 10 * 1024 * 1024
    if attachment.size_bytes is not None and attachment.size_bytes > limit:
        raise MemeLibraryError("image_too_large", "图片超过10 MiB")
    locators = [value for value in attachment.locators if value.kind in {AttachmentLocatorKind.LOCAL_PATH, AttachmentLocatorKind.BASE64}]
    if len(locators) != 1:
        raise MemeLibraryError("attachment_unavailable", "图片尚未通过现有附件能力落地")
    locator = locators[0]
    data = read_owned_file(Path(locator.value), max_bytes=limit) if locator.kind == AttachmentLocatorKind.LOCAL_PATH else base64.b64decode(locator.value, validate=True)
    if len(data) > limit or attachment.size_bytes is not None and len(data) != attachment.size_bytes:
        raise MemeLibraryError("attachment_changed", "附件大小已变化")
    return data


class _DeleteConfirmation:
    def evaluate(self, request: Any, definition: Any, context: ToolExecutionContext) -> CapabilityPolicyDecision:
        if request.arguments.get("operation") == "item.delete":
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION, confirmation_subject="永久删除所选回收站表情包", code="meme_delete_confirmation", message="永久删除图库原件，不影响已发送的会话历史。")
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)


class _Handler:
    def __init__(self, library: MemeLibraryService, operation: str) -> None:
        self.library, self.operation = library, operation

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        try:
            if self.operation == "catalog":
                return self.library.catalog()
            if self.operation == "query":
                result = self.library.query(**arguments)
                result["items"] = [{key: item[key] for key in ("id", "name", "category_id", "category", "tag_ids", "tags", "enabled", "deleted", "small_ready", "small_error")} for item in result["items"]]
                return result
            if self.operation == "inspect":
                result = self.library.query(meme_id=arguments["meme_id"], include_deleted=True, limit=1)
                return {"status": "preview_unavailable", "message": "当前工具只返回图片元数据，不自动向会话发送预览；可在人格设置的表情包库查看。", **result}
            if self.operation == "manage":
                payload = dict(arguments)
                operation = payload.pop("operation")
                return self.library.mutate(operation, payload)
            if self.operation == "import":
                return self.library.import_bytes(_current_image(context, arguments["attachment_id"]), arguments["name"], arguments["category_id"], arguments.get("tag_ids", []), arguments["expected_revision"])
            if self.operation == "send":
                event = getattr(context, "trigger_event", None)
                if event is None or context.reply_target is None or event.reply_target != context.reply_target:
                    raise MemeLibraryError("channel_disabled", "当前触发没有有效会话回复目标")
                execution_id = context.current_execution_id
                if execution_id is None:
                    raise MemeLibraryError("execution_unavailable", "发送必须经过正式工具执行器")
                return self.library.send_attachment(arguments["meme_id"], event=event, variant=arguments.get("variant", "small"), idempotency_key=arguments["idempotency_key"], execution_id=str(execution_id), producer_context=context)
        except MemeLibraryError as exc:
            raise HubRuntimeError("beichen.memes." + exc.code, str(exc)) from exc
        except (ValueError, OSError) as exc:
            raise HubRuntimeError("beichen.memes.invalid_request", str(exc)) from exc
        raise AssertionError("unknown meme tool")


class MemeCapabilityProvider:
    provider_id = "beichen.memes"

    def __init__(self, library: MemeLibraryService) -> None:
        self.library = library

    def load(self) -> tuple[CapabilityRegistration, ...]:
        definitions = [
            ("catalog", "读取分类、受控标签和当前表情指令规范。", _schema({}), CapabilitySideEffect.READ),
            ("query", "查询表情包，只返回候选元数据，不预选、不发送。标签同时满足。", _schema({"meme_id": _STRING, "query": {"type": "string", "maxLength": 256}, "category_id": _STRING, "tag_ids": _IDS, "include_deleted": {"type": "boolean", "default": False}, "limit": {"type": "integer", "minimum": 1, "maximum": 30, "default": 12}, "offset": {"type": "integer", "minimum": 0, "default": 0}}), CapabilitySideEffect.READ),
            ("inspect", "查看一张表情包元数据。当前视觉预览不可用，不会把查询结果发给用户。", _schema({"meme_id": _STRING}, ["meme_id"]), CapabilitySideEffect.READ),
            ("manage", "整理北辰本机图库。标签必须先建立；每图最多64个标签。禁用或回收不参与新选图。永久删除只处理回收站，仍受现有确认和权限。", _schema({"operation": {"type": "string", "enum": _OPERATIONS}, "expected_revision": {"type": "integer", "minimum": 0}, "id": _STRING, "ids": _IDS, "name": {"type": "string", "minLength": 1, "maxLength": 80}, "category_id": _STRING, "tag_ids": _TAG_IDS, "enabled": {"type": "boolean"}, "target_id": _STRING, "confirm": {"type": "boolean"}, "profile": _schema({key: {"type": "string", "minLength": 1, "maxLength": 24} for key in ("prefix", "category", "tags", "id", "separator")}, ["prefix", "category", "tags", "id", "separator"])}, ["operation", "expected_revision"]), CapabilitySideEffect.WRITE),
            ("import", "将当前触发消息的受管图片附件导入永久图库。只接受attachment_id，不接受路径或网址；每图最多64个已建标签。", _schema({"attachment_id": _STRING, "name": {"type": "string", "minLength": 1, "maxLength": 80}, "category_id": _STRING, "tag_ids": _TAG_IDS, "expected_revision": {"type": "integer", "minimum": 0}}, ["attachment_id", "name", "category_id", "expected_revision"]), CapabilitySideEffect.WRITE),
            ("send", "向当前有效对话发送指定表情包。每次正文输出最多1个表情包；动态指令和发送工具合计遵守此限制。默认小版本，仅明确需要原图时选original；不是主动路由发送。返回prepared不代表已送达。", _schema({"meme_id": _STRING, "variant": {"type": "string", "enum": ["small", "original"], "default": "small"}, "idempotency_key": _STRING}, ["meme_id", "idempotency_key"]), CapabilitySideEffect.EXTERNAL),
        ]
        return tuple(CapabilityRegistration(definition=CapabilityDefinition(capability_id=f"beichen.memes.{name}", llm_name=f"beichen_memes_{name}", description=description, package_id=PACKAGE_ID, input_schema=schema, strict=True, side_effect=effect, failure_policy=CapabilityFailurePolicy.CONTINUE, canonical_action_ref="workspace.write" if effect == CapabilitySideEffect.WRITE else None), handler=_Handler(self.library, name), guard=_DeleteConfirmation() if name == "manage" else None) for name, description, schema, effect in definitions)
