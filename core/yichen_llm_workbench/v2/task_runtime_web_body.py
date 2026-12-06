"""Private same-turn continuation for a managed quick-web document."""
from __future__ import annotations

import json
from dataclasses import dataclass

from .artifacts import redact_source_uri, sanitize_projection_text
from .budget import BudgetLimitVector, ToolAttemptReservationProfile
from .contracts import ArtifactRef, canonical_json_bytes
from .tools.descriptors import (
    ToolCancellationSemantics, ToolEffectClass, ToolIdempotencySemantics,
    ToolOriginDescriptor, ToolSecurityDescriptor, ToolSourceKind, UnifiedToolDescriptor,
)
from .tools.execution_context import TASK_ARTIFACT_SOURCE_CAPABILITY_REF
from ..web_policy import WebOpenDisposition


WEB_BODY_DESCRIPTOR_REF = "workbench.interactive.web.read-body.v1"
WEB_BODY_MEDIA_TYPE = "application/vnd.yichen.web-document+json"
WEB_BODY_UNAVAILABLE = "web_body_expired_or_unavailable"
WEB_BODY_AUTHORITY_ACTION = "web.body.current"
WEB_BODY_MAX_BYTES = 16 * 1024 * 1024
WEB_BODY_MAX_READ_WORKING_BYTES = WEB_BODY_MAX_BYTES + 64 * 1024
WEB_BODY_MODEL_MAX_BYTES = 32 * 1024
WEB_BODY_OPEN_PROJECTION = "web_open_projection"
_PAGE_CHARACTERS = 4096
_PAGE_JSON_BYTES = 8 * 1024
_SOURCE_FIELDS = (
    "source_identity_ref", "content_sha256", "body_coverage", "parser_ref", "parser_version",
)


@dataclass(frozen=True, slots=True)
class _WebBodyTool:
    descriptors: tuple[UnifiedToolDescriptor, ...]
    attempt_reservation_profiles: tuple[ToolAttemptReservationProfile, ...]


def web_body_tool(health) -> _WebBodyTool:
    artifact_schema = ArtifactRef.model_json_schema()
    fields = artifact_schema["properties"]
    fields["media_type"] = {"const": WEB_BODY_MEDIA_TYPE, "type": "string"}
    fields["artifact_ref"]["pattern"] = r"^artifact:[0-9a-f]{64}$"
    fields["size_bytes"].update(minimum=1, maximum=WEB_BODY_MAX_BYTES)
    descriptor = UnifiedToolDescriptor.create(
        descriptor_ref=WEB_BODY_DESCRIPTOR_REF, descriptor_version=1,
        display_name="Continue reading web body",
        description=(
            "Read another chunk from a quick web read saved in this turn. Copy the result's exact "
            "source_artifact and use next_offset_characters as offset_characters. Offsets count "
            "Unicode code points in the model-visible text, not bytes. No network request is made. "
            "The reference expires at the end of the turn. source_complete means the reader had "
            "untruncated input and output, not that it inspected every part of the rendered page."
        ),
        origin=ToolOriginDescriptor.create(source_kind=ToolSourceKind.COMMON,
            origin_ref="workbench.interactive.web-body", origin_authority_ref="workbench.web.management",
            execution_authority_ref="workbench.interactive.web-body.execution",
            package_id=None, package_version=None, package_digest=None, package_handler_ref=None,
            package_host_operation=None, mcp_server_ref=None, mcp_configuration_sha256=None,
            skill_ref=None, delegated_descriptor_ref=None, managed_asset_refs=()),
        input_schema={"type": "object", "additionalProperties": False,
            "required": ["source_artifact", "offset_characters"], "properties": {
                "source_artifact": artifact_schema,
                "offset_characters": {"type": "integer", "minimum": 0, "maximum": WEB_BODY_MAX_BYTES},
            }},
        output_schema={"type": "object"},
        security=ToolSecurityDescriptor.create(
            authorization_policy_ref="workbench.interactive.web-body.same-turn.v1",
            permission_authority_ref="workbench.task-capability-envelope",
            permission_refs=(), sandbox_policy_ref="workbench.interactive.web-body.artifact-only.v1",
            network_policy_ref="workbench.network.denied.v1",
            credential_authority_ref=None, secret_material_visible_to_model=False),
        effect_class=ToolEffectClass.READ_ONLY, idempotency_semantics=ToolIdempotencySemantics.IDEMPOTENT,
        concurrency_class_ref="workbench.interactive.web-body.read",
        cost_class_ref="workbench.interactive.web-body.local-read",
        rate_scope_ref="workbench.interactive.web-body.turn",
        retry_policy_ref="workbench.interactive.web-body.no-auto-retry.v1", timeout_ms=5_000,
        cancellation_semantics=ToolCancellationSemantics.COOPERATIVE,
        output_projector_ref="workbench.interactive.web-body.model.v1", output_projector_revision=1,
        required_capability_refs=(TASK_ARTIFACT_SOURCE_CAPABILITY_REF,),
        provided_capability_refs=(), progressive_disclosure_tags=(), health=health,
    )
    profile = ToolAttemptReservationProfile.create(
        profile_ref="budget-profile:workbench.interactive.web.read-body.v1",
        descriptor_ref=descriptor.descriptor_ref, descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref, rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref, timeout_ms=descriptor.timeout_ms,
        reservation=BudgetLimitVector.from_overrides(wall_time_ms=descriptor.timeout_ms,
            active_time_ms=descriptor.timeout_ms, tool_cost_units=1,
            step_working_set_bytes=WEB_BODY_MAX_READ_WORKING_BYTES,
            model_projection_bytes=WEB_BODY_MODEL_MAX_BYTES),
    )
    return _WebBodyTool((descriptor,), (profile,))


def valid_web_body_arguments(arguments) -> bool:
    if (type(arguments) is not dict or arguments.keys() != {"source_artifact", "offset_characters"}
            or type(arguments["offset_characters"]) is not int
            or not 0 <= arguments["offset_characters"] <= WEB_BODY_MAX_BYTES):
        return False
    try:
        ref = ArtifactRef.model_validate(arguments["source_artifact"])
    except (TypeError, ValueError):
        return False
    return (ref.artifact_ref == f"artifact:{ref.sha256}" and ref.media_type == WEB_BODY_MEDIA_TYPE
            and 1 <= ref.size_bytes <= WEB_BODY_MAX_BYTES)


def _source(payload):
    uri = payload.get("final_url")
    coverage = payload.get("body_coverage")
    parser_truncated = payload.get("parser_input_truncated") is True
    complete = payload.get("disposition") == WebOpenDisposition.SUCCEEDED and not parser_truncated and coverage == 1.0
    heading = payload.get("title")
    return {
        **{key: payload.get(key) for key in _SOURCE_FIELDS},
        "final_url": redact_source_uri(uri).redacted_uri if isinstance(uri, str) else None,
        "document_heading": heading[:512] if isinstance(heading, str) else None,
        "parser_input_truncated": parser_truncated, "source_complete": complete,
    }


def web_body_snapshot(payload):
    body = payload.get("normalized_text")
    source = _source(payload)
    savable = (isinstance(body, str) and bool(body) and payload.get("disposition") in {
        WebOpenDisposition.SUCCEEDED, WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED,
    })
    model_body = sanitize_projection_text(body) if isinstance(body, str) else ""
    source["body_redacted"] = isinstance(body, str) and body != model_body
    # Keep one readable form in the canonical store. Redact before writing
    # or slicing so no other reader can expose a value split across chunks.
    snapshot = canonical_json_bytes({"version": 1, "source": source, "normalized_text": model_body}) if savable else None
    return source, model_body, snapshot


def _range(body: str, offset: int, *, artifact):
    candidate = body[offset:offset + _PAGE_CHARACTERS]
    # Count JSON escapes as well as UTF-8; never cut a code point or decorate
    # the returned text, so adjacent ranges can be concatenated exactly.
    if len(canonical_json_bytes(candidate)) - 2 > _PAGE_JSON_BYTES:
        left, right = 0, len(candidate)
        while left < right:
            middle = (left + right + 1) // 2
            if len(canonical_json_bytes(candidate[:middle])) - 2 <= _PAGE_JSON_BYTES:
                left = middle
            else:
                right = middle - 1
        candidate = candidate[:left]
    end = offset + len(candidate)
    return {
        "body_excerpt": candidate, "body_offset_characters": offset,
        "body_end_characters": end, "body_available_characters": len(body),
        "body_truncated": offset != 0 or end < len(body),
        "source_artifact": None if artifact is None else artifact.model_dump(mode="json"),
        "next_offset_characters": end if artifact is not None and end < len(body) else None,
    }


def project_web_body_open(payload, source, body, *, artifact, storage_status):
    headings = payload.get("headings")
    return {
        "kind": WEB_BODY_OPEN_PROJECTION, **source,
        "headings": [item[:128] for item in headings[:8] if isinstance(item, str)]
            if isinstance(headings, list) else [],
        **{key: payload.get(key) for key in ("disposition", "failure_stage", "failure_code",
                                            "direct_read_limitation", "direct_read_baseline")},
        "body_storage": storage_status,
        **_range(body, 0, artifact=artifact),
    }


def project_web_body_chunk(encoded, *, offset, artifact):
    snapshot = json.loads(encoded)
    if (type(snapshot) is not dict or snapshot.get("version") != 1
            or type(snapshot.get("source")) is not dict or type(snapshot.get("normalized_text")) is not str):
        raise ValueError("Invalid web body snapshot")
    body = snapshot["normalized_text"]
    if not 0 <= offset < len(body):
        return None
    return {"kind": "web_body_chunk", **snapshot["source"], **_range(body, offset, artifact=artifact)}
