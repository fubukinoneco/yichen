"""Finite, cold adapters for the release-owned standard guide reader."""
from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping, Sequence
from http import HTTPStatus
from typing import Any, TextIO

from .guidance import STANDARD_GUIDE_IDS, StandardGuidanceProvider
from .guidance_reader import (
    GuidanceReadError,
    StandardGuidanceReader,
    require_guidance_output_budget,
)


GUIDANCE_CATALOG_CONTRACT = "yichen.standard-guidance.catalog.v1"


def standard_guidance_catalog() -> dict[str, Any]:
    """Navigation is derived from the same definitions, never from copied text."""
    roots = []
    for protocol in StandardGuidanceProvider().load():
        navigation = protocol.metadata["standard_guidance"]
        roots.append({
            "guide_id": protocol.protocol_id,
            "guide_name": protocol.protocol_name,
            "version": protocol.version,
            "description": protocol.description,
            "purposes": [
                {
                    "purpose": item["purpose"],
                    "title": item["title"],
                    "node_ids": list(item["node_ids"]),
                }
                for item in navigation["purposes"]
            ],
        })
    if tuple(root["guide_id"] for root in roots) != STANDARD_GUIDE_IDS:
        raise GuidanceReadError("guidance_source_invalid", "标准指南入口不可用。")
    output = {
        "contract": GUIDANCE_CATALOG_CONTRACT,
        "navigation_kind": "guide_navigation",
        "roots": roots,
        "read_only": True,
    }
    require_guidance_output_budget(output)
    return output


def dispatch_standard_guidance_request(payload: Mapping[str, Any]) -> dict[str, Any]:
    if not isinstance(payload, Mapping):
        raise GuidanceReadError("guidance_request_invalid", "只接受目录或指南阅读请求。")
    operation = payload.get("operation")
    if operation == "catalog" and set(payload) == {"operation"}:
        return standard_guidance_catalog()
    if (
        operation == "read"
        and {"operation", "guide_id"} <= payload.keys()
        and set(payload) <= {"operation", "guide_id", "purpose"}
    ):
        # Return the real reader output directly; no adapter wrapper hides its size.
        return StandardGuidanceReader().read(payload["guide_id"], payload.get("purpose"))
    raise GuidanceReadError("guidance_request_invalid", "只接受目录或指定目的阅读；不支持路径、执行或任意 action。")


def standard_guidance_protocol_projection(protocol: Any) -> dict[str, Any]:
    """Keep ordinary protocol definitions intact; standard roots are UI locators."""
    if protocol.protocol_id not in STANDARD_GUIDE_IDS:
        return protocol.model_dump(mode="json")
    return {
        "protocol_id": protocol.protocol_id,
        "protocol_name": protocol.protocol_name,
        "version": protocol.version,
        "description": protocol.description,
        "nodes": [],
        "bindings": [],
        "standard_guidance": True,
    }


def standard_guidance_http_response(query: Mapping[str, Sequence[str]]) -> tuple[HTTPStatus, dict[str, Any]]:
    try:
        if any(not isinstance(values, (tuple, list)) or len(values) != 1 for values in query.values()):
            raise GuidanceReadError("guidance_request_invalid", "每个指南参数只能指定一次。")
        payload = {key: values[0] for key, values in query.items()}
        return HTTPStatus.OK, dispatch_standard_guidance_request(payload)
    except GuidanceReadError as error:
        return HTTPStatus.BAD_REQUEST, _error_output(error)


def _error_output(error: GuidanceReadError) -> dict[str, Any]:
    output = {"error": error.code, "message": str(error), "details": error.details}
    require_guidance_output_budget(output)
    return output


def main(argv: list[str] | None = None, *, stdout: TextIO | None = None, stderr: TextIO | None = None) -> int:
    """One-shot entry, dispatched before the sidecar constructs roots or services."""
    parser = argparse.ArgumentParser(prog="beichen-sidecar --standard-guidance")
    parser.add_argument("operation", choices=("catalog", "read"))
    parser.add_argument("--guide-id")
    parser.add_argument("--purpose")
    arguments = parser.parse_args(argv)
    output_stream = stdout or sys.stdout
    error_stream = stderr or sys.stderr
    for stream in (output_stream, error_stream):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", newline="\n")
    payload: dict[str, Any] = {"operation": arguments.operation}
    if arguments.guide_id is not None:
        payload["guide_id"] = arguments.guide_id
    if arguments.purpose is not None:
        payload["purpose"] = arguments.purpose
    try:
        output = dispatch_standard_guidance_request(payload)
    except GuidanceReadError as error:
        _write_json(output_stream, _error_output(error))
        return 2
    _write_json(output_stream, output)
    return 0


def _write_json(stream: TextIO, output: dict[str, Any]) -> None:
    require_guidance_output_budget(output)
    stream.write(json.dumps(output, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    raise SystemExit(main())
