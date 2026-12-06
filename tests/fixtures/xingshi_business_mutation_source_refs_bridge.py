"""Exercise the real ordinary schema and handler, without a host or model call."""

from __future__ import annotations

import json
from pathlib import Path
import sys
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from jsonschema import Draft202012Validator

from core.beichen_hub.capabilities.yichen_gateway import (
    XINGSHI_BUSINESS_MUTATE_OPERATION,
    YichenGatewayCapabilityProvider,
)
from core.beichen_hub.errors import HubRuntimeError


class CaptureBridge:
    def __init__(self) -> None:
        self.calls: list[dict] = []

    def request(self, run_id: str, operation: str, payload: dict) -> dict:
        assert run_id == "ordinary-reference-bridge"
        assert operation == XINGSHI_BUSINESS_MUTATE_OPERATION
        self.calls.append(payload)
        action = payload["action"]
        return {
            "dataset": payload["dataset"],
            "action": action,
            "disposition": {"create": "created", "update": "updated", "delete": "deleted"}[action],
            "record_id": payload.get("record_id", "bridge-created-record"),
            "person_id": None,
            "modified_at": None if action == "delete" else "2026-08-27T01:02:03.004+08:00",
            "mutation_id": "bridge-mutation",
        }


def observe(requests: list[dict]) -> list[dict]:
    bridge = CaptureBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    validator = Draft202012Validator(registration.definition.input_schema)
    observations = []
    for arguments in requests:
        bridge.calls.clear()
        schema_accepted = not list(validator.iter_errors(arguments))
        try:
            registration.handler.execute(arguments, SimpleNamespace(run_id="ordinary-reference-bridge"))
            handler_accepted = True
        except HubRuntimeError:
            handler_accepted = False
        observations.append({
            "schema_accepted": schema_accepted,
            "handler_accepted": handler_accepted,
            "forwarded": bridge.calls[0] if bridge.calls else None,
        })
    return observations


if __name__ == "__main__":
    json.dump(observe(json.load(sys.stdin)), sys.stdout, ensure_ascii=True)
