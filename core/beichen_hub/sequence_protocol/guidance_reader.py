"""Pure, bounded reading of release-owned standard guidance node materials."""
from __future__ import annotations

import json
import re
from typing import Any

from .guidance import GUIDANCE_FORMAT_VERSION, STANDARD_GUIDE_IDS, StandardGuidanceProvider
from .guidance_locators import resolve_guidance_locator
from .protocol_pin import protocol_content_hash


# Keep in sync with agent/messages.py; importing the agent would couple cold reads
# to an unrelated model-facing lifecycle. The focused test proves exact parity.
GUIDANCE_OUTPUT_MAX_BYTES = 24 * 1024
_PURPOSE = re.compile(r"^[a-z][a-z0-9_]{0,127}$")


class GuidanceReadError(ValueError):
    def __init__(self, code: str, message: str, *, details: dict[str, Any] | None = None) -> None:
        super().__init__(message)
        self.code = code
        self.details = details or {}


def guidance_output_size_bytes(output: Any) -> int:
    """Measure the exact result.output object used by the model message gate."""
    return len(json.dumps(
        output,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8"))


def require_guidance_output_budget(output: Any) -> None:
    """Adapters must call this again only if they add a result.output wrapper."""
    actual = guidance_output_size_bytes(output)
    if actual > GUIDANCE_OUTPUT_MAX_BYTES:
        raise GuidanceReadError(
            "guidance_output_too_large",
            "完整指南阅读块超过 24 KiB；请选择更具体的目的。未返回部分正文，也未签发完整协议披露回执。",
            details={"output_bytes": actual, "limit_bytes": GUIDANCE_OUTPUT_MAX_BYTES},
        )


class StandardGuidanceReader:
    """Reads only the three bundled definitions; no registry or workspace lookup."""

    def __init__(self) -> None:
        protocols = StandardGuidanceProvider().load()
        self._protocols = {protocol.protocol_id: protocol for protocol in protocols}
        if tuple(self._protocols) != STANDARD_GUIDE_IDS:
            raise GuidanceReadError("guidance_source_invalid", "标准指南必须恰好有三个正式根。")
        self._pins = {
            protocol.protocol_id: protocol_content_hash(protocol)
            for protocol in protocols
        }

    def roots(self) -> tuple[dict[str, str], ...]:
        return tuple(
            {
                "guide_id": protocol.protocol_id,
                "guide_name": protocol.protocol_name,
                "version": protocol.version,
                "description": protocol.description,
            }
            for protocol in self._protocols.values()
        )

    def read(self, guide_id: str, purpose: str | None = None) -> dict[str, Any]:
        if (
            not isinstance(guide_id, str)
            or not 1 <= len(guide_id) <= 512
            or guide_id != guide_id.strip()
            or any(ord(char) < 32 for char in guide_id)
        ):
            raise GuidanceReadError("guidance_locator_invalid", "请提供精确的标准指南根 ID 或已支持的原引用。")
        locator = resolve_guidance_locator(guide_id)
        if locator is None:
            raise GuidanceReadError(
                "guidance_locator_unknown",
                "此引用没有已确认的标准指南定位；不会读取路径、搜索任意协议或替换来源。",
                details={"standard_roots": list(STANDARD_GUIDE_IDS)},
            )
        if purpose is not None and (not isinstance(purpose, str) or not _PURPOSE.fullmatch(purpose)):
            raise GuidanceReadError("guidance_purpose_invalid", "purpose 必须是短目录给出的语义选择器。")
        protocol = self._protocols[locator.guide_id]
        navigation = protocol.metadata.get("standard_guidance", {})
        if navigation.get("format_version") != GUIDANCE_FORMAT_VERSION:
            raise GuidanceReadError("guidance_source_invalid", "标准指南读取格式不可用。")
        plans = {item["purpose"]: item for item in navigation["purposes"]}
        requested = purpose if purpose is not None else locator.default_purpose
        plan = plans.get(requested)
        if plan is None:
            plan = plans["index"]
            resolution = "unknown_purpose_index"
        else:
            resolution = "index" if requested == "index" else "known_purpose"
        nodes = {node.node_id: node for node in protocol.nodes}
        included = list(plan["node_ids"])
        if not included or len(included) != len(set(included)) or not set(included) <= nodes.keys():
            raise GuidanceReadError("guidance_source_invalid", "标准指南目的块缺少必要材料。")
        instructions = [nodes[node_id].instruction for node_id in included]
        if any(not isinstance(text, str) or not text.strip() for text in instructions):
            raise GuidanceReadError("guidance_source_invalid", "标准指南正文不可用；未返回部分块。")
        output = {
            "guide_id": protocol.protocol_id,
            "guide_name": protocol.protocol_name,
            "version": protocol.version,
            # Informational source identity, never a disclosure receipt.
            "definition_hash": self._pins[protocol.protocol_id],
            "requested_locator": locator.requested_locator,
            "locator_kind": locator.locator_kind,
            "requested_purpose": purpose,
            "purpose": plan["purpose"],
            "resolution": resolution,
            "included_nodes": included,
            "content": f"# {protocol.protocol_name}\n\n" + "\n\n".join(instructions),
            "complete": True,
            "read_only": True,
        }
        require_guidance_output_budget(output)
        return output


def standard_guidance_read_input_schema() -> dict[str, Any]:
    return {
        "type": "object",
        "properties": {
            "guide_id": {
                "type": "string", "minLength": 1, "maxLength": 512,
                "description": "三个标准根之一或已确认的 exact 兼容引用；不接收任意路径/协议。正式根：" + "、".join(STANDARD_GUIDE_IDS),
            },
            "purpose": {
                "type": "string", "pattern": "^[a-z][a-z0-9_]{0,127}$",
                "description": "短目录给出的语义目的；可直达，未知目的返回完整短目录。省略时为该引用的入口。",
            },
        },
        "required": ["guide_id"],
        "additionalProperties": False,
    }


def standard_guidance_read_output_schema() -> dict[str, Any]:
    string = {"type": "string"}
    properties: dict[str, Any] = {
        "guide_id": {"type": "string", "enum": list(STANDARD_GUIDE_IDS)},
        "guide_name": string,
        "version": string,
        "definition_hash": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
        "requested_locator": string,
        "locator_kind": {"type": "string", "enum": ["root", "guide_ref", "handbook_ref", "recovery_ref", "manual_ref"]},
        "requested_purpose": {"type": ["string", "null"]},
        "purpose": string,
        "resolution": {"type": "string", "enum": ["index", "known_purpose", "unknown_purpose_index"]},
        "included_nodes": {"type": "array", "items": string, "minItems": 1, "uniqueItems": True},
        "content": {"type": "string", "minLength": 1},
        "complete": {"const": True},
        "read_only": {"const": True},
    }
    return {
        "type": "object",
        "properties": properties,
        "required": list(properties),
        "additionalProperties": False,
    }
