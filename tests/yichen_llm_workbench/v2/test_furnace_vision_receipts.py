from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.furnace_client import FurnaceSnapshot, _FurnaceInvocation


@pytest.mark.parametrize("same_route", [False, True])
def test_physical_vision_receipts_require_a_staged_image_and_the_bound_role(same_route):
    primary = ("p", "chat", "main")
    vision = primary if same_route else ("p", "vision", "specialist")
    snap = FurnaceSnapshot("snapshot", 1, "interactive", "turn", vision_meter_route=vision)
    run = _FurnaceInvocation(None, snap, SimpleNamespace(channel_id="chat", model_id="main"),
                             SimpleNamespace(provider_id="p"), None, 1, 1, None, None)
    ids = ["model-wire:" + n * 32 for n in ("a", "b")]
    def fact(i, route):
        return {"request_id": ids[i], "provider": route[0], "channel_ref": route[1], "model_ref": route[2]}
    facts = [fact(0, vision), fact(1, primary)]
    receipt = {"model_requests": {"requests": facts, "complete": True}, "vision_request_ids": ids[:1]}
    assert run._observed_collection(receipt) is None
    run._sent_managed_chat_image = True
    observed = run._observed_collection(receipt)
    assert observed is not None and [row.request_id for row in observed.requests] == ids
    for spoof in ([ids[0], ids[0]], ["model-wire:" + "c" * 32], ids[0], [None]):
        assert run._observed_collection({**receipt, "vision_request_ids": spoof}) is None
    facts[0] = fact(0, ("other", "vision", "specialist"))
    assert run._observed_collection(receipt) is None


@pytest.mark.parametrize("use_specialist", [False, True])
def test_tool_image_proof_matches_the_owned_upload_and_successful_physical_route(use_specialist):
    primary = ("p", "chat", "main")
    specialist = ("p", "vision", "reader") if use_specialist else None
    snapshot = FurnaceSnapshot("snapshot", 1, "task", "turn", vision_meter_route=specialist,
                               tool_image_research=True)
    run = _FurnaceInvocation(None, snapshot, SimpleNamespace(channel_id="chat", model_id="main"),
                             SimpleNamespace(provider_id="p"), None, 1, 1, None, None)
    direct, forwarded = ("model-wire:" + char * 32 for char in ("a", "b"))
    chosen = forwarded if use_specialist else direct
    proof = {"asset_id": "owned-asset", "sha256": "a" * 64, "media_type": "image/png", "request_id": chosen}

    def fact(identity, route):
        return {"request_id": identity, "provider": route[0], "channel_ref": route[1], "model_ref": route[2],
                "outcome": "succeeded", "http_status": 200}

    events = ([fact(forwarded, specialist)] if use_specialist else []) + [fact(direct, primary)]
    ancillary = [forwarded] if use_specialist else []
    status = {"model_requests": {"requests": events, "complete": True},
              "vision_request_ids": ancillary, "tool_image_observation": proof}
    run._sent_managed_chat_image = True
    observed = run._observed_collection(status)
    assert run._validated_tool_image_request_id(status, observed, set(ancillary)) is None
    run._expected_tool_image = "owned-asset", "a" * 64, "image/png"
    assert run._validated_tool_image_request_id(status, observed, set(ancillary)) == chosen
    for change in ({"asset_id": "other-asset"}, {"sha256": "b" * 64}, {"media_type": "image/jpeg"},
                   {"request_id": direct if use_specialist else forwarded}):
        assert run._validated_tool_image_request_id(
            {**status, "tool_image_observation": {**proof, **change}}, observed, set(ancillary)) is None
    assert run._validated_tool_image_request_id(status, observed.model_copy(update={"complete": False}), set(ancillary)) is None
    events[0] = {**events[0], "outcome": "failed", "http_status": 400}
    assert run._validated_tool_image_request_id(status, run._observed_collection(status), set(ancillary)) is None
