import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    HubResponse,
    HubResponseKind,
    ReplyTarget,
    ResponseErrorItem,
    ResponseTextItem,
    new_event_id,
    new_run_id,
)


def test_hub_response_is_platform_neutral_and_contains_no_tool_type() -> None:
    response = HubResponse(
        run_id=new_run_id(),
        inbound_event_id=new_event_id(),
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=ReplyTarget(
            adapter="napcat",
            instance_id="bot-1",
            address={"user_id": 123},
        ),
        items=[ResponseTextItem(text="done")],
    )
    dumped = response.model_dump(mode="json")
    assert dumped["reply_target"]["address"] == {"user_id": 123}
    assert {item["kind"] for item in dumped["items"]} == {"text"}


def test_response_error_details_must_be_json_serializable() -> None:
    with pytest.raises(ValidationError, match="JSON serializable"):
        ResponseErrorItem(
            code="HUB-001",
            message="failed",
            details={"invalid": object()},
        )
