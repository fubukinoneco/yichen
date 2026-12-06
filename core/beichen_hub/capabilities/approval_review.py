from __future__ import annotations

import secrets
import threading
from collections import OrderedDict
from dataclasses import dataclass
from typing import Any

from ..contracts import (
    CapabilityDefinition,
    CapabilitySideEffect, ControlMode, ToolExecutionRequest, canonical_json_hash,
)
from ..errors import HubRuntimeError
from .provider import CapabilityRegistration, ToolExecutionContext


REVIEW_REQUIRED = "HUB-CAPABILITY-APPROVAL-REVIEW-REQUIRED"
REVIEW_TOOL = "review_tool_approval"


def conversation_binding(context: ToolExecutionContext) -> tuple[object, ...]:
    caller = context.execution_caller_binding()
    return (
        context.runtime_generation, caller.origin_kind.value,
        caller.source_adapter, caller.source_instance_id,
        context.actor.kind.value, context.actor.external_id,
        context.session.session_id, context.session.scope.value,
    )


@dataclass
class _Review:
    key: tuple[object, ...]
    target: str
    reviewed: bool = False
    target_tool_call_id: str | None = None
    target_execution_id: str | None = None


class ToolApprovalReviews:
    """Ephemeral self-review evidence, never an effect or invocation grant."""

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._pending: OrderedDict[str, _Review] = OrderedDict()

    @staticmethod
    def _key(request: ToolExecutionRequest, definition: CapabilityDefinition,
             context: ToolExecutionContext) -> tuple[object, ...]:
        return (*conversation_binding(context), str(context.run_id), context.control_mode.value,
                request.catalog_generation,
                definition.capability_id, canonical_json_hash(definition.model_dump(mode="json")),
                canonical_json_hash(request.arguments))

    def claim(self, request: ToolExecutionRequest, definition: CapabilityDefinition,
              context: ToolExecutionContext) -> str | None:
        key = self._key(request, definition, context)
        execution_id = str(request.execution_id)
        with self._lock:
            for reference, review in self._pending.items():
                if (review.key == key and review.reviewed
                        and review.target_tool_call_id in {None, str(request.tool_call_id)}):
                    review.target_tool_call_id = str(request.tool_call_id)
                    review.target_execution_id = execution_id
                    return reference
        return None

    def require(self, request: ToolExecutionRequest, definition: CapabilityDefinition,
                context: ToolExecutionContext) -> dict[str, Any]:
        key = self._key(request, definition, context)
        with self._lock:
            for reference, review in self._pending.items():
                if review.key == key and not review.reviewed:
                    break
            else:
                reference = "approval-review-" + secrets.token_hex(16)
                self._pending[reference] = _Review(key, definition.llm_name)
                while len(self._pending) > 512:
                    self._pending.popitem(last=False)
        return {"effect_started": False, "review_reference": reference,
                "review_tool": REVIEW_TOOL, "target_tool": definition.llm_name,
                "next_step": "Discover the review tool, record necessity, planned operations, risks/boundaries and self-review; then retry the original target as a new normal tool call.",
                "restart_revokes_review": True}

    def validate_record(self, arguments: dict[str, Any], context: ToolExecutionContext) -> str:
        reference = arguments["review_reference"]
        for name in ("necessity", "planned_operations", "risks_and_boundaries", "self_review"):
            if not isinstance(arguments.get(name), str) or not arguments[name].strip():
                raise HubRuntimeError("HUB-CAPABILITY-APPROVAL-REVIEW-INVALID", "Every review field must contain the actual proposed operation and its boundaries.")
        with self._lock:
            review = self._pending.get(reference)
            prefix = (*conversation_binding(context), str(context.run_id), context.control_mode.value,
                      context.catalog_snapshot.generation)
            if review is None or review.key[:len(prefix)] != prefix:
                raise HubRuntimeError("HUB-CAPABILITY-APPROVAL-REVIEW-UNAVAILABLE",
                    "This review reference is unavailable for the current caller/run/generation. Request the target again; no operation was approved.")
            if review.target_execution_id is not None:
                raise HubRuntimeError("HUB-CAPABILITY-APPROVAL-REVIEW-UNAVAILABLE", "This review is already bound to its target execution.")
        return reference

    def record(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        with self._lock:
            reference = self.validate_record(arguments, context)
            review = self._pending[reference]
            review.reviewed = True
            target = review.target
        return {"status": "review_recorded", "target_tool": target,
                "approved": False, "effect_started": False,
                "next_step": "Retry the original target with unchanged arguments as a new normal tool call. Its current policy and approval decision still apply."}

    def finish(self, request: ToolExecutionRequest, status: str) -> None:
        if status == "confirmation_required":
            return
        with self._lock:
            for reference in [key for key, review in self._pending.items()
                              if review.target_execution_id == str(request.execution_id)]:
                self._pending.pop(reference, None)


class ToolApprovalReviewProvider:
    provider_id = "beichen.tool_approval"

    def __init__(self, reviews: ToolApprovalReviews) -> None:
        self.reviews = reviews

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id="beichen.tool_approval.review", llm_name=REVIEW_TOOL,
                description="Record the self-review of one host-frozen approval request. This does not approve or execute the target; retry its original tool normally afterward.",
                input_schema={"type":"object", "properties":{
                    name:{"type":"string", "minLength":1, "maxLength":4096}
                    for name in ("review_reference", "necessity", "planned_operations", "risks_and_boundaries", "self_review")},
                    "required":["review_reference", "necessity", "planned_operations", "risks_and_boundaries", "self_review"], "additionalProperties":False},
                output_schema={"type":"object"}, side_effect=CapabilitySideEffect.WRITE,
                allowed_control_modes=tuple(ControlMode),
            ), handler=self,
        ),)

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        return self.reviews.record(arguments, context)
