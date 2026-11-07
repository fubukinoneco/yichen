"""Reconstruct the zero-model group event without native admission or live writes."""

import json

from core.beichen_hub.connectors.framework import (
    FrameworkConnector,
    FrameworkPdiMessage,
    FrameworkSettings,
)
from core.beichen_hub.framework_pdi import inbound_for, route_for


def observe(kind, text):
    message = FrameworkPdiMessage.model_validate({
        "route_version": "pdi.desktop.v1",
        "workspace_id": "a" * 32,
        "host_device_id": "b" * 32,
        "source_workspace_id": "a" * 32,
        "source_device_id": "b" * 32,
        "account_id": "c" * 64,
        "account_name": "Synthetic owner",
        "actor_kind": "user",
        "conversation_id": "d" * 32,
        "conversation_kind": kind,
        "event_id": "e" * 32,
        "text": text,
        "timestamp_ms": 1793887405000,
    })
    settings = FrameworkSettings(group_require_trigger=True, group_regex_triggers=[], join_connected_servers=True)
    event = inbound_for(FrameworkConnector(), message, display_name="Synthetic AI", settings=settings)
    standard = event.metadata["standard_information"]
    route = route_for(message)
    target = event.reply_target
    native_required_fields_match = target is not None and all(
        target.address.get(key) == getattr(message, key)
        for key in ("workspace_id", "account_id", "conversation_id")
    ) and target.address.get("transport") == "personal" and target.metadata.get("pdi_route") == route
    return {
        "conversation_kind": kind,
        "reply_policy": standard["reply_policy"],
        "memory_policy": standard["memory_policy"],
        "execution_is_null": event.execution is None,
        "reply_target_is_null": target is None,
        "native_v1_reply_target_predicates_match": native_required_fields_match,
    }


def main():
    rows = [observe("group", "Synthetic isolated source. No reply is requested."),
            observe("group", "@Synthetic AI A synthetic triggered comparison."),
            observe("direct", "Synthetic direct comparison.")]
    assert rows[0]["reply_policy"] == "no_reply" and rows[0]["memory_policy"] == "write"
    assert rows[0]["reply_target_is_null"] and not rows[0]["native_v1_reply_target_predicates_match"]
    assert all(not row["reply_target_is_null"] and row["native_v1_reply_target_predicates_match"] for row in rows[1:])
    print(json.dumps({"kind": "pdi_no_reply_source_contract_reconstruction_20261105",
        "provenance": "current_checkout_pure_python_no_native_request",
        "live_admission_claimed": False, "model_requests": 0, "business_writes": 0,
        "predicate_source": "apps/yichen-desktop/src-tauri/src/beichen.rs:native_pdi_event_sha256",
        "observations": rows}, indent=2))


if __name__ == "__main__":
    main()
