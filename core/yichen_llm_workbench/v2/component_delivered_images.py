"""Private local component copy-out of one terminal Task PNG, not a Task API."""
from __future__ import annotations

import base64
import re

from .contracts import TaskLifecycleState, TaskOriginKind
from .standard_port_contracts import StandardTaskCallerGrant

MAX_COMPONENT_DELIVERED_IMAGE_BYTES = 2 * 1024 * 1024
COMPONENT_DELIVERED_IMAGE_OPERATION = "component.llm_workbench.delivered-image.read"


class ComponentDeliveredImageError(ValueError):
    pass


def read_component_delivered_image(*, task_port, artifact_store, caller, request):
    """Resolve with the existing caller grant, then read the original store once."""
    if (type(caller) is not StandardTaskCallerGrant
            or caller.origin.origin_kind is not TaskOriginKind.COMPONENT
            or caller.remote_provenance is not None
            or task_port.authenticate_origin(caller.origin) != caller.origin):
        raise ComponentDeliveredImageError("component_image.scope_denied")
    if (not isinstance(request, dict)
            or set(request) != {"operation", "execution_ref", "artifact_ref"}
            or request["operation"] != COMPONENT_DELIVERED_IMAGE_OPERATION
            or not isinstance(request["execution_ref"], str)
            or re.fullmatch(r"task:[0-9a-f]{64}", request["execution_ref"]) is None
            or not isinstance(request["artifact_ref"], str)
            or re.fullmatch(r"artifact:[0-9a-f]{64}", request["artifact_ref"]) is None):
        raise ComponentDeliveredImageError("component_image.request_invalid")
    session = task_port.resolve(request["execution_ref"], caller)
    if session is None:
        raise ComponentDeliveredImageError("component_image.task_not_found")
    if session.spec.caller.producer_binding != caller.producer_binding:
        raise ComponentDeliveredImageError("component_image.scope_denied")
    if session.lifecycle is not TaskLifecycleState.TERMINAL:
        raise ComponentDeliveredImageError("component_image.not_delivered")
    report = task_port.report(session)
    if report is None:
        raise ComponentDeliveredImageError("component_image.not_delivered")
    matches = [item for item in report.artifacts if item.artifact_ref == request["artifact_ref"]]
    if len(matches) != 1:
        raise ComponentDeliveredImageError("component_image.not_delivered")
    public = matches[0]
    if public.media_type != "image/png":
        raise ComponentDeliveredImageError("component_image.not_png")
    if not 0 < public.size_bytes <= MAX_COMPONENT_DELIVERED_IMAGE_BYTES:
        raise ComponentDeliveredImageError("component_image.image_too_large")
    # Match the public report projection to its internal artifact, never accept
    # the internal ref shown in a tool result as a browser read capability.
    from .contracts import canonical_sha256
    internal = [item for item in session.artifacts
                if item.sha256 == public.sha256 and item.media_type == public.media_type
                and item.size_bytes == public.size_bytes
                and "artifact:" + canonical_sha256({"kind": "workbench-standard-artifact-ref.v1",
                    "execution_ref": request["execution_ref"], "internal_ref": item.artifact_ref,
                    "sha256": item.sha256}) == public.artifact_ref]
    if len(internal) != 1:
        raise ComponentDeliveredImageError("component_image.not_delivered")
    data = artifact_store.read_artifact(session.spec.execution_id, internal[0])
    return {"execution_ref": report.execution_ref, "report_ref": report.report_ref,
            "artifact_ref": public.artifact_ref, "sha256": public.sha256,
            "media_type": public.media_type, "size_bytes": public.size_bytes,
            "data_base64": base64.b64encode(data).decode("ascii")}
