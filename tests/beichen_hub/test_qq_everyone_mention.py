import pytest

from core.beichen_hub.connectors import ConnectorRuntimeBridge, NapCatQQConnector
from core.beichen_hub.contracts import MentionContentPart, MentionTargetKind


def test_everyone_mention_is_accepted_without_account_identity():
    information = NapCatQQConnector().information_from_onebot_event({
        "post_type": "message", "message_type": "group", "message_id": 42,
        "group_id": 10001, "user_id": 20002, "self_id": 30003,
        "sender": {"user_id": 20002}, "message": [
            {"type": "at", "data": {"qq": "all"}},
            {"type": "text", "data": {"text": " notice "}},
        ],
    })
    event = ConnectorRuntimeBridge().to_inbound_event(information)
    mentions = [part for part in event.payload.content if isinstance(part, MentionContentPart)]
    assert len(mentions) == 1
    assert mentions[0].target_kind == MentionTargetKind.EVERYONE
    assert mentions[0].external_id is None
    assert "notice" in [part.text for part in event.payload.content if part.kind == "text"]
    assert event.actor.external_id == "20002"


def test_explicit_user_mention_keeps_account_identity():
    information = NapCatQQConnector().information_from_onebot_event({
        "post_type": "message", "message_type": "group", "message_id": 43,
        "group_id": 10001, "user_id": 20002, "self_id": 30003,
        "sender": {"user_id": 20002},
        "message": [{"type": "at", "data": {"qq": "30003"}}],
    })
    event = ConnectorRuntimeBridge().to_inbound_event(information)
    mention = event.payload.content[0]
    assert mention.target_kind == MentionTargetKind.USER
    assert mention.external_id == "30003"
    assert event.direct_user_interaction


def test_canonical_everyone_contract_still_rejects_an_account_identity():
    with pytest.raises(ValueError, match="everyone mention cannot include external_id"):
        MentionContentPart(target_kind=MentionTargetKind.EVERYONE, external_id="30003")


def test_raw_text_still_remains_text_not_implicitly_parsed_cq():
    text = "[CQ:at,qq=all] notice"
    information = NapCatQQConnector().information_from_onebot_event({
        "post_type": "message", "message_type": "group", "message_id": 44,
        "group_id": 10001, "user_id": 20002, "self_id": 30003,
        "sender": {"user_id": 20002}, "message": text,
    })
    event = ConnectorRuntimeBridge().to_inbound_event(information)
    assert len(event.payload.content) == 1
    assert event.payload.content[0].kind == "text"
    assert event.payload.content[0].text == text
