from __future__ import annotations

from hashlib import sha256

import pytest

from core.beichen_hub.identity_channels import (
    MACHINE_IDENTITY_ATTRIBUTE_KEYS,
    ChannelIdentityDetails, validate_channel_identity_groups, validate_objective_attributes,
)
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiRelationshipProposal, _freeze_relationship_subjects,
)


def _account(account_id: str, endpoint: str = "yichen_framework:workspace") -> dict[str, str]:
    domain = "external_channel"
    digest = sha256(f"{domain}\0{endpoint}\0{account_id}".encode()).hexdigest()
    return {"account_id": account_id, "account_key": f"account_{digest[:32]}", "ingress_domain": domain, "stable_endpoint": endpoint}


def test_channel_profiles_group_multiple_ids_and_reference_names_without_matching_names() -> None:
    accounts = [_account("first-device"), _account("second-device")]
    group = ChannelIdentityDetails.model_validate({
        "account_ids": accounts, "nicknames": ["same nickname", "other nickname"],
        "attributes": {"avatar": ["asset://one", "asset://two"]},
    })
    index = {account["account_key"]: account["account_id"] for account in accounts}
    validate_channel_identity_groups({"yichen": group}, index)
    assert list(group.model_dump())[0] == "account_ids"
    assert not any(value in group.nicknames for value in index.values())
    with pytest.raises(ValueError, match="exact account index"):
        validate_channel_identity_groups({"yichen": group}, {"nickname": "same nickname"})


def test_static_qq_profile_uses_a_platform_scope_without_an_online_endpoint() -> None:
    account = _account("20002", "qq")
    group = ChannelIdentityDetails.model_validate({"account_ids": [account], "nicknames": ["Reference only"]})
    validate_channel_identity_groups({"qq": group}, {account["account_key"]: "20002"})
    validate_channel_identity_groups({"external_channel:qq": group}, {account["account_key"]: "20002"})
    for endpoint in ("qq:30003", "yichen_framework:30003", "matrix:30003"):
        assert _account("20002", endpoint)["account_key"] != account["account_key"]


def test_objective_identity_is_optional_and_machine_fields_cannot_replace_it() -> None:
    assert validate_objective_attributes({}) == {}
    assert validate_objective_attributes({"real_name": "confirmed", "gender": "confirmed"})
    for key in MACHINE_IDENTITY_ATTRIBUTE_KEYS:
        with pytest.raises(ValueError, match="not objective identity"):
            validate_objective_attributes({key: "channel value"})
    proposal = XingshiRelationshipProposal.model_validate({
        "candidate_id": "candidate", "objective_identity_attributes": {},
        "channel_identity_index": {"legacy_key": "trusted-id"},
        "objective_relationships": [], "subjective_relationships": [], "subjective_affinity": 0,
        "knowledge_and_experiences": [], "long_term_summary": "This person has a verified channel account.",
        "occurred_week": "2026-W40", "source_refs": ["source_1"],
    })
    assert proposal.objective_identity_attributes == {}


def test_custom_personal_aliases_and_platform_profiles_remain_separate() -> None:
    objective = {
        "nickname": "General personal alias",
        "\u5916\u53f7": "Confirmed personal alias",
        "\u5b57\u53f7": "Confirmed style name",
        "display_name": "A sourced personal label",
    }
    assert validate_objective_attributes(objective) == objective
    account = _account("verified-member")
    group = ChannelIdentityDetails.model_validate({
        "account_ids": [account],
        "nicknames": ["Platform-only nickname"],
        "attributes": {"\u7fa4\u540d\u7247": ["Platform reference"], "role": ["owner"]},
    })
    index = {account["account_key"]: account["account_id"]}
    validate_channel_identity_groups({"yichen": group}, index)
    assert objective["nickname"] != group.nicknames[0]
    assert "Platform-only nickname" not in index.values()
    with pytest.raises(ValueError, match="exact account index"):
        validate_channel_identity_groups({"yichen": group}, {"nickname": "Platform-only nickname"})


def test_server_owner_reference_does_not_replace_native_account_scope() -> None:
    native = _account("same-id", "yichen_framework:personal-workspace")
    server = _account("same-id", "yichen_framework:server-workspace")
    assert native["account_key"] != server["account_key"]
    group = ChannelIdentityDetails.model_validate({
        "account_ids": [server],
        "nicknames": ["Same display name"],
        "attributes": {"role": ["owner"], "person_id": ["PID_NATIVE_OWNER"]},
    })
    validate_channel_identity_groups({"yichen": group}, {server["account_key"]: "same-id"})
    with pytest.raises(ValueError, match="exact account index"):
        validate_channel_identity_groups({"yichen": group}, {native["account_key"]: "same-id"})


def test_frozen_channel_profiles_keep_host_authority_keys_hidden_and_do_not_generate_names() -> None:
    account = _account("verified-id")
    groups = {"yichen": {"account_ids": [account], "nicknames": ["reference only"], "attributes": {}}}
    subject = {
        "sort_key": "candidate", "candidate_id": "candidate", "person_id": None, "revision": None,
        "channel_identity_index": {account["account_key"]: account["account_id"]}, "current_channel_identity_index": {},
        "names": [], "current_values": {"objective_identity_attributes": {}, "channel_identities": groups},
    }
    visible, bindings = _freeze_relationship_subjects({"subjects": [subject]})
    assert visible[0]["names"] == []
    visible_account = visible[0]["current_values"]["channel_identities"]["yichen"]["account_ids"][0]
    assert "account_key" not in visible_account
    assert visible_account["account_id"] == "verified-id"
    assert bindings["P000001"]["channel_identities"] == groups
    corrupted = {**account, "account_key": "account_wrong"}
    with pytest.raises(ValueError, match="exact scope"):
        ChannelIdentityDetails.model_validate({"account_ids": [corrupted]})
