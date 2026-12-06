"""Sequence TOOL for OCR of a current, already-admitted image attachment."""

from __future__ import annotations

import base64
import hashlib
from pathlib import Path
from time import monotonic
from typing import Callable
from uuid import uuid4

from core.llm_core.contracts import LLMRequest, Operation
from core.llm_core.ocr.registry import (
    DEFAULT_TIMEOUT_MS, PP_OCR_MODEL_ID, OcrExecuteRequest, OcrExecutionResult, OcrModelDescriptor,
    builtin_ocr_channel_id,
)
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.runtime import CoreExecution, LLMCoreRuntime

from ..contracts import (
    AttachmentContentPart, AttachmentLocatorKind, AttachmentMediaType,
    CapabilityDefinition, CapabilityExposureMode, CapabilitySideEffect,
)
from ..errors import HubRuntimeError
from ..llm_gateway import LLMCoreGateway
from ..sequence_protocol.package_archive import read_owned_file
from .execution_evidence import ToolExecutionOriginKind
from .provider import CapabilityRegistration, ToolExecutionContext


OCR_TOOL_ID = "beichen.multimedia.recognize_text"


class AttachmentOcrCapabilityProvider:
    provider_id = "beichen.ocr_attachment"

    def __init__(self, runtime: LLMCoreRuntime, gateway: LLMCoreGateway,
                 model_id: Callable[[], str] = lambda: PP_OCR_MODEL_ID) -> None:
        self._runtime = runtime
        self._gateway = gateway
        self._model_id = model_id

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=OCR_TOOL_ID,
                llm_name="multimedia_recognize_text",
                description="识别当前会话已接收图片附件中的文字。仅限序轨工具节点；不接受路径或链接。",
                package_id="beichen.tools.multimedia",
                exposure_mode=CapabilityExposureMode.PROTOCOL_ONLY,
                side_effect=CapabilitySideEffect.READ,
                timeout_seconds=(DEFAULT_TIMEOUT_MS / 1000) + 5,
                input_schema={
                    "type": "object",
                    "properties": {"attachment_id": {"type": "string", "minLength": 1, "maxLength": 128}},
                    "required": ["attachment_id"], "additionalProperties": False,
                },
                output_schema={"type": "object"},
            ),
            handler=self,
        ),)

    def execute(self, arguments: dict, context: ToolExecutionContext) -> dict:
        if (context.current_execution_id is None
                or context.execution_caller_binding().origin_kind is not ToolExecutionOriginKind.ABILITY_PROTOCOL):
            raise HubRuntimeError("beichen.ocr.protocol_required", "OCR requires an authorized Sequence TOOL node.")
        if context.is_cancelled():
            raise HubRuntimeError("llm.workbench.ocr.cancelled", "The OCR operation was cancelled.")
        owner, model_id = self._runtime.ocr_owner, self._model_id()
        model = None if owner is None else next((
            OcrModelDescriptor.model_validate(row) for row in owner.catalog()["models"]
            if row["model_id"] == model_id
        ), None)
        if model is None or model.availability != "available":
            reason = model.reason_code if model is not None else "llm.workbench.ocr.model_unavailable"
            raise HubRuntimeError(reason, "The configured Furnace OCR model is not ready.")
        maximum = min(model.policy.max_input_bytes, self._runtime.artifacts.settings.max_inline_bytes)
        source = _current_image(context, arguments["attachment_id"], maximum)
        invocation = "beichen-ocr-" + uuid4().hex
        spec = OcrExecuteRequest(
            input_path="owner-materializes-at-dispatch", request_id=invocation, model_id=model.model_id,
            source_sha256=hashlib.sha256(source).hexdigest(), expected_engine_version=model.engine_version,
            expected_model_revision=model.model_revision, model_digest_sha256=model.model_digest_sha256,
            dependency_digest_sha256=model.dependency_digest_sha256,
            **model.policy.model_dump(mode="json"),
        )
        channel = builtin_ocr_channel_id(model.model_id)
        request = LLMRequest.model_validate({
            "route": {"channel_id": channel, "model_id": model.model_id},
            "operation": "ocr",
            "input": {"media": {"media_type": "image", "sources": [{
                "kind": "base64", "value": base64.b64encode(source).decode("ascii"),
                "mime_type": "image/octet-stream",
            }]}},
            "metadata": {"furnace_ocr": {
                "request": spec.model_dump(mode="json", exclude={"input_path"}),
                "fence": hashlib.sha256(invocation.encode("ascii")).hexdigest(),
            }},
        })
        try:
            routes = self._runtime.capture_routes(((channel, model.model_id, Operation.OCR),))
        except (ProviderError, RuntimeError):
            raise HubRuntimeError("llm.workbench.ocr.model_unavailable", "The Furnace OCR route is unavailable.") from None
        timeout = model.policy.timeout_ms / 1000
        authorized = lambda: not context.is_cancelled() and context.effect_gate() is None
        terminal = self._gateway.invoke(
            request, run_id=context.run_id, timeout=timeout, cancellation_check=context.is_cancelled,
            execution=CoreExecution(snapshot=routes, private=True, deadline=monotonic() + timeout,
                                    still_authorized=authorized, authorize_physical=authorized),
        ).terminal_event
        if terminal.error is not None:
            raise HubRuntimeError(terminal.error.code, "The Furnace OCR operation failed.")
        try:
            result = OcrExecutionResult.model_validate(terminal.data["ocr"])
            if (result.execution_kind != "local_ocr" or result.request_id != spec.request_id
                    or result.source_sha256 != spec.source_sha256 or result.model_id != spec.model_id
                    or result.engine_version != spec.expected_engine_version
                    or result.model_revision != spec.expected_model_revision
                    or result.model_digest_sha256 != spec.model_digest_sha256
                    or result.dependency_digest_sha256 != spec.dependency_digest_sha256):
                raise ValueError("OCR result belongs to a different source or model")
        except (KeyError, ValueError, TypeError):
            raise HubRuntimeError("llm.workbench.ocr.worker_result_invalid", "The OCR result was not accepted.") from None
        if len(result.model_dump_json().encode("utf-8")) > context.read_payload_budget_bytes():
            raise HubRuntimeError("beichen.ocr.read_budget_exceeded", "The complete OCR result exceeds this tool's read budget.")
        return result.model_dump(mode="json")


def _current_image(context: ToolExecutionContext, attachment_id: str, maximum: int) -> bytes:
    event = context.trigger_event or context.root_event
    if (event is None or event.source != context.source or event.actor != context.actor or event.session != context.session
            or context.trigger_event is None and event.event_id != context.event_id):
        raise HubRuntimeError("beichen.ocr.attachment_scope_denied", "OCR requires an image from the current conversation event.")
    selected = [part.attachment for part in event.payload.content
                if isinstance(part, AttachmentContentPart) and part.attachment.attachment_id == attachment_id]
    if len(selected) != 1 or selected[0].media_type != AttachmentMediaType.IMAGE:
        raise HubRuntimeError("beichen.ocr.attachment_unavailable", "The current event has no matching image attachment.")
    attachment = selected[0]
    locators = [value for value in attachment.locators
                if value.kind in {AttachmentLocatorKind.LOCAL_PATH, AttachmentLocatorKind.BASE64}]
    try:
        if len(locators) != 1 or (attachment.size_bytes is not None and attachment.size_bytes > maximum):
            raise ValueError("missing or oversized OCR attachment")
        locator = locators[0]
        if locator.kind == AttachmentLocatorKind.LOCAL_PATH:
            path = Path(locator.value)
            if not path.is_absolute():
                raise ValueError("relative OCR attachment")
            data = read_owned_file(path, max_bytes=maximum)
        else:
            if len(locator.value) > 4 * ((maximum + 2) // 3):
                raise ValueError("oversized OCR attachment")
            data = base64.b64decode(locator.value, validate=True)
        if not data or len(data) > maximum or (attachment.size_bytes is not None and len(data) != attachment.size_bytes):
            raise ValueError("changed OCR attachment")
        digest = attachment.metadata.get("content_digest")
        if isinstance(digest, str) and hashlib.sha256(data).hexdigest() != digest:
            raise ValueError("changed OCR attachment digest")
    except (OSError, ValueError):
        raise HubRuntimeError("beichen.ocr.attachment_unavailable", "The admitted image is missing, changed or too large.") from None
    return data
