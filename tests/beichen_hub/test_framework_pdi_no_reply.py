from __future__ import annotations

from copy import deepcopy
from datetime import timedelta

import pytest

from core.beichen_hub.connectors.framework import (
    FrameworkConnector,
    FrameworkPdiMessageV2,
    FrameworkSettings,
)
from core.beichen_hub.contracts import ExecutionContext, InboundEvent
from core.beichen_hub.framework_pdi import (
    admission_ack_for,
    digest,
    inbound_for,
    native_event_route,
    receiver_scope_key,
    route_for,
)
from .test_framework_channel import pdi_receiver_fixture
from .test_framework_pdi import pdi_message
from .test_framework_pdi_v3 import relay_message


def group_message(route_version: str, *, triggered: bool = False):
    text = "@Current triggered group" if triggered else "untriggered group text"
    if route_version == "v1":
        return pdi_message(conversation_kind="group", text=text)
    value = relay_message(personal=route_version == "v2-personal").model_dump(mode="json")
    value.update(conversation_kind="group", text=text)
    value["delivery"]["event_sha256"] = digest({
        "event_id": value["event_id"],
        "actor": {"kind": value["actor_kind"], "account_id": value["account_id"],
                  "display_name": value["account_name"]},
        "conversation": {"id": value["conversation_id"], "kind": value["conversation_kind"]},
        "text": value["text"], "timestamp_ms": value["timestamp_ms"], "origin": value["origin"],
    })
    return FrameworkPdiMessageV2.model_validate(value)


def native_event(message):
    event = inbound_for(FrameworkConnector(), message, display_name="Current",
                        settings=FrameworkSettings(join_connected_servers=True))
    return event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
        **event.source.metadata, "pdi_native_receiver": pdi_receiver_fixture(),
    }})})


@pytest.mark.parametrize("route_version", ["v1", "v2-personal", "v2-server"])
@pytest.mark.parametrize("triggered", [False, True])
def test_real_bridge_group_policy_keeps_original_route_and_native_ack_scope(route_version, triggered):
    message = group_message(route_version, triggered=triggered)
    event = native_event(message)
    standard = event.metadata["standard_information"]
    assert standard["reply_policy"] == ("should_reply" if triggered else "no_reply")
    assert standard["memory_policy"] == "write"
    assert standard["reply_decision"]["should_reply"] is triggered
    assert event.direct_user_interaction is triggered
    assert (event.reply_target is not None) is triggered
    assert (event.execution is not None) is triggered
    assert native_event_route(event, standard) == route_for(message)
    assert admission_ack_for(event).scope_key == receiver_scope_key(
        pdi_receiver_fixture(), message.route_version)


V2_STANDARD_PATHS = [
    ("target", "address", "workspace_id"), ("target", "address", "account_id"),
    ("target", "address", "conversation_id"), ("target", "address", "transport"),
    ("target", "address", "scope"), ("target", "address", "session_id"),
    ("target", "kind"), ("target", "target_id"), ("routing_policy", "session_id"),
    ("reply_policy",), ("memory_policy",), ("reply_decision", "should_reply"),
    ("reply_decision", "reason"), ("direct_user_interaction",),
]


@pytest.mark.parametrize("route_version", ["v2-personal", "v2-server"])
@pytest.mark.parametrize("path", V2_STANDARD_PATHS)
def test_v2_silent_group_rejects_changed_and_missing_standard_scope_or_policy(route_version, path):
    event = native_event(group_message(route_version))
    for remove in (False, True):
        changed = deepcopy(event.metadata)
        cursor = changed["standard_information"]
        for key in path[:-1]:
            cursor = cursor[key]
        if remove:
            del cursor[path[-1]]
        else:
            cursor[path[-1]] = "wrong"
        forged = event.model_copy(update={"metadata": changed})
        assert native_event_route(forged, changed["standard_information"]) is None


@pytest.mark.parametrize("route_version", ["v2-personal", "v2-server"])
@pytest.mark.parametrize("change", [
    "source_reply_policy", "source_memory_policy", "candidate_should_reply", "candidate_reason",
    "direct_interaction", "execution", "reply_target", "payload", "timestamp", "route_hash",
])
def test_v2_silent_group_rejects_inconsistent_event_and_standard_information(route_version, change):
    event = native_event(group_message(route_version))
    value = event.model_dump(mode="json")
    if change.startswith("source_"):
        value["source"]["metadata"][change.removeprefix("source_")] = "wrong"
    elif change.startswith("candidate_"):
        value["metadata"]["inbound_handling_candidate"][change.removeprefix("candidate_")] = "wrong"
    elif change == "direct_interaction":
        value["direct_user_interaction"] = True
    elif change == "execution":
        value["execution"] = ExecutionContext(control_mode="project", work_mode_id=1).model_dump(mode="json")
    elif change == "reply_target":
        value["reply_target"] = native_event(group_message(route_version, triggered=True)).reply_target.model_dump(mode="json")
    elif change == "payload":
        value["payload"]["content"][0]["text"] = "different body"
    elif change == "timestamp":
        value["occurred_at"] = (event.occurred_at + timedelta(seconds=1)).isoformat()
    else:
        value["metadata"]["pdi_route"]["event_sha256"] = "0" * 64
    if change == "reply_target":
        with pytest.raises(ValueError, match="record-only message events cannot carry a reply target"):
            InboundEvent.model_validate(value)
        forged = event.model_copy(update={"reply_target": native_event(
            group_message(route_version, triggered=True)).reply_target})
    else:
        forged = InboundEvent.model_validate(value)
    assert native_event_route(forged, forged.metadata["standard_information"]) is None


@pytest.mark.parametrize("route_version", ["v2-personal", "v2-server"])
def test_v2_direct_and_reply_required_events_still_require_the_original_reply_target(route_version):
    direct = native_event(relay_message(personal=route_version == "v2-personal"))
    without_target = direct.model_copy(update={"reply_target": None})
    assert native_event_route(without_target, without_target.metadata["standard_information"]) is None
    group = native_event(group_message(route_version, triggered=True))
    without_target = group.model_copy(update={"reply_target": None})
    assert native_event_route(without_target, without_target.metadata["standard_information"]) is None
    for key in ("workspace_id", "account_id", "conversation_id", "transport", "scope", "session_id"):
        address = {**group.reply_target.address, key: "wrong"}
        wrong_target = group.model_copy(update={"reply_target": group.reply_target.model_copy(update={"address": address})})
        assert native_event_route(wrong_target, wrong_target.metadata["standard_information"]) is None
