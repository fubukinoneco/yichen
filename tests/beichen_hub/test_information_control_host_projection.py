from __future__ import annotations

from dataclasses import dataclass, field
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.information_control import (
    BEICHEN_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
    BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
    BEICHEN_GOVERNANCE_PROJECT_OPERATION,
    XINGSHI_IDENTITY_RESOLVE_OPERATION,
    GovernanceProjectionRequest,
    GovernanceProjection,
    HostGovernanceProjectionPort,
    HostCurrentEffectAuthorizer,
    HostIdentityProjectionPort,
    HostProjectionContractError,
    IdentityProjectionRequest,
    IdentityProjection,
    LegacyInboundEventAdapter,
    ProjectionStatus,
    ProjectionEvidence,
)
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.governance import CORE_ADMIN_GROUP_ID, HardPermission
from core.beichen_hub.prompting.modules.task_context import _group_prompt_line
from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.maintenance import LLMCoreMaintenanceConfig

from .runtime_factories import message_event


NATIVE_PERSON_BASES = (
    "verified_native_server_person_v1", "verified_native_pdi_person_v1",
)


@dataclass
class _Bridge:
    responses: list[dict[str, object]]
    calls: list[tuple[str, str, dict[str, object]]] = field(default_factory=list)

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, dict(payload)))
        return self.responses.pop(0)


def _identity_request(run_id: str = "run_" + "a" * 32) -> IdentityProjectionRequest:
    normalized = LegacyInboundEventAdapter().adapt(message_event("host-projection"))
    return IdentityProjectionRequest(
        run_id=run_id,
        path=normalized.path,
        actor=normalized.actor,
    )


def test_host_projection_uses_run_authority_and_exact_minimal_payloads() -> None:
    bridge = _Bridge(
        responses=[
            {
                "status": "resolved",
                "account_key": "account-key-1",
                "record_id": "relationship-record-1",
                "person_id": "person-1",
                "permission_group_id": "PGR_TEST_GROUP_1",
                "revision": 12,
            },
            {
                "status": "resolved",
                "group_id": "PGR_TEST_GROUP_1",
                "group_name": "核心管理员",
                "soft_prompt_description": "按核心管理员边界处理。",
                "administrative_identity": True,
                "governance_revision": 8,
            },
        ]
    )
    identity_request = _identity_request()
    identity = HostIdentityProjectionPort(bridge).resolve_identity(identity_request)
    normalized = LegacyInboundEventAdapter().adapt(message_event("host-governance"))
    governance = HostGovernanceProjectionPort(bridge).project_governance(
        GovernanceProjectionRequest(
            run_id=identity_request.run_id,
            path=identity_request.path,
            actor=identity_request.actor,
            identity=identity,
            category=normalized.category,
            direction=normalized.direction,
        )
    )

    assert identity.status == ProjectionStatus.RESOLVED
    assert identity.canonical_subject_id == "person-1"
    assert identity.permission_group_id == "PGR_TEST_GROUP_1"
    assert identity.evidence[0].evidence_id == "relationship-record-1"
    assert governance.status == ProjectionStatus.RESOLVED
    assert governance.group_name == "核心管理员"
    assert governance.soft_prompt_description == "按核心管理员边界处理。"
    assert governance.administrative_identity is True
    assert governance.governance_revision == 8
    assert bridge.calls == [
        (
            identity_request.run_id,
            XINGSHI_IDENTITY_RESOLVE_OPERATION,
            {
                "ingress_domain": identity_request.path.ingress_domain.value,
                "stable_endpoint": identity_request.path.stable_endpoint,
                "channel_account_id": identity_request.actor.channel_account_id,
            },
        ),
        (
            identity_request.run_id,
            BEICHEN_GOVERNANCE_PROJECT_OPERATION,
            {
                "permission_group_id": "PGR_TEST_GROUP_1",
                "canonical_subject_id": "person-1",
            },
        ),
    ]


def _native_person_response(basis: str = NATIVE_PERSON_BASES[0]) -> dict:
    profile = {
        "record_id": "relationship-root", "person_id": "PID_existing_random_root",
        "objective_identity_attributes": {}, "channel_identity_index": {"original-native-key": "device-principal"},
        "channel_identities": {}, "objective_relationships": [], "subjective_relationships": [],
        "subjective_affinity": 0, "knowledge_and_experiences": [], "long_term_summary": "Existing profile",
        "person_relationships": [], "permission_group_id": "PGR_EXISTING_POLICY", "occurred_week": "2026-W42",
        "revision": 12,
    }
    return {"status": "resolved", "resolution_basis": basis,
        "record_id": profile["record_id"], "person_id": profile["person_id"],
        "permission_group_id": profile["permission_group_id"], "revision": profile["revision"],
        "person_profile": profile}


def _native_identity_request(basis: str = NATIVE_PERSON_BASES[0]) -> IdentityProjectionRequest:
    from core.beichen_hub.connectors.framework import FrameworkConnector, FrameworkNativeServerMessageV2, FrameworkSettings
    from core.beichen_hub.contracts import InboundEvent
    from .test_framework_native_server_creator import creator_payload_v2
    if basis == "verified_native_pdi_person_v1":
        fixture = Path(__file__).with_name("fixtures") / "framework_pdi_v3_native_event.json"
        event = InboundEvent.model_validate(json.loads(fixture.read_text(encoding="utf-8"))["event"])
    else:
        connector = FrameworkConnector()
        event = connector.bridge.to_inbound_event(connector.information(
            FrameworkNativeServerMessageV2.model_validate(creator_payload_v2()),
            display_name="Current", settings=FrameworkSettings()))
    normalized = LegacyInboundEventAdapter().adapt(event)
    return IdentityProjectionRequest(run_id="run_" + "a" * 32, path=normalized.path, actor=normalized.actor)


@pytest.mark.parametrize("basis", NATIVE_PERSON_BASES)
def test_native_person_projection_uses_real_root_profile_without_faking_exact_account_index(
    basis, record_property,
):
    response, request = _native_person_response(basis), _native_identity_request(basis)
    bridge = _Bridge([response])
    identity = HostIdentityProjectionPort(bridge).resolve_identity(request)
    assert identity.canonical_subject_id == "PID_existing_random_root"
    assert identity.canonical_subject_id != request.actor.channel_account_id
    assert identity.permission_group_id == "PGR_EXISTING_POLICY"
    assert identity.person_profile.channel_identity_index == {"original-native-key": "device-principal"}
    assert request.actor.channel_account_id not in identity.person_profile.channel_identity_index.values()
    assert len(bridge.calls) == 1
    assert bridge.calls[0][2] == {"ingress_domain": "external_channel",
        "stable_endpoint": "yichen_framework:" + "a" * 32,
        "channel_account_id": ("a" if basis == NATIVE_PERSON_BASES[0] else "8") * 64}
    record_property("native_identity_bridge_calls", len(bridge.calls))
    exact = {key: value for key, value in response.items() if key != "resolution_basis"}
    exact["account_key"] = "not-an-existing-external-binding"
    with pytest.raises(HostProjectionContractError, match="exact account binding"):
        HostIdentityProjectionPort(_Bridge([exact])).resolve_identity(request)


@pytest.mark.parametrize("field,value", [
    ("record_id", "other-record"), ("person_id", "other-person"),
    ("permission_group_id", "other-group"), ("revision", 13),
    ("person_profile", None), ("account_key", "fabricated-key"),
    ("resolution_basis", "unknown-native-proof"),
    ("resolution_basis", ["verified_native_pdi_person_v1"]),
])
@pytest.mark.parametrize("basis", NATIVE_PERSON_BASES)
def test_native_person_projection_rejects_inconsistent_or_non_exact_result(basis, field, value):
    response = _native_person_response(basis)
    response[field] = value
    bridge = _Bridge([response])
    with pytest.raises(HostProjectionContractError):
        HostIdentityProjectionPort(bridge).resolve_identity(_native_identity_request(basis))
    assert len(bridge.calls) == 1


def _native_read_only_authorization(binding, basis, permission):
    return {"allowed": False, "resolution_basis": basis,
        "person_id": binding.principal_id, "permission": permission.value,
        "permission_group_id": binding.permission_group_id, "group_revision": 4, "governance_revision": 12}


@pytest.mark.parametrize("basis", NATIVE_PERSON_BASES)
def test_native_read_only_identity_cannot_authorize_effect_or_delegate_beichen_requester(
    basis, record_property,
):
    binding = GovernanceCallerBinding(run_id="run_native", principal_id="PID_existing_random_root",
        permission_group_id="PGR_EXISTING_POLICY", governance_revision=11)
    tool_calls = 0
    for permission in HardPermission:
        bridge = _Bridge([_native_read_only_authorization(binding, basis, permission)])
        assert not HostCurrentEffectAuthorizer(bridge).authorize_tool(binding, permission)
        assert bridge.calls == [(binding.run_id, BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
            {"person_id": binding.principal_id, "permission": permission.value})]
        tool_calls += len(bridge.calls)
    bridge = _Bridge([_native_read_only_authorization(binding, basis, HardPermission.AUTOMATION_MANAGE)])
    assert not HostCurrentEffectAuthorizer(bridge).verify_requester(binding)
    assert len(bridge.calls) == 1
    record_property("native_authorize_bridge_calls_per_permission", tool_calls // len(HardPermission))
    record_property("native_requester_bridge_calls", len(bridge.calls))


@pytest.mark.parametrize("basis", NATIVE_PERSON_BASES)
@pytest.mark.parametrize("field,value", [
    ("allowed", True), ("allowed", 0), ("allowed", "false"), ("allowed", None),
    ("person_id", "person-other"), ("permission", "workspace.write"),
    ("governance_revision", 10), ("unexpected", "not-in-contract"),
    ("resolution_basis", "unknown-native-proof"),
    ("resolution_basis", ["verified_native_pdi_person_v1"]),
])
def test_native_read_only_authorization_rejects_invalid_contract_without_retry(basis, field, value):
    binding = GovernanceCallerBinding(run_id="run_native", principal_id="PID_existing_random_root",
        permission_group_id="PGR_EXISTING_POLICY", governance_revision=11)
    response = _native_read_only_authorization(binding, basis, HardPermission.AUTOMATION_MANAGE)
    response[field] = value
    bridge = _Bridge([response])
    with pytest.raises(HostProjectionContractError):
        HostCurrentEffectAuthorizer(bridge).verify_requester(binding)
    assert len(bridge.calls) == 1


@pytest.mark.parametrize(
    ("response", "expected"),
    [
        ({"status": "unresolved"}, ProjectionStatus.UNRESOLVED),
        ({"status": "unavailable"}, ProjectionStatus.UNAVAILABLE),
        (
            {
                "status": "conflict",
                "candidate_person_ids": ["person-a", "person-b"],
                "revision": 3,
            },
            ProjectionStatus.CONFLICT,
        ),
    ],
)
def test_identity_host_projection_preserves_nonresolved_status(
    response: dict[str, object],
    expected: ProjectionStatus,
) -> None:
    projection = HostIdentityProjectionPort(_Bridge([response])).resolve_identity(
        _identity_request()
    )
    assert projection.status == expected
    assert projection.canonical_subject_id is None
    assert projection.permission_group_id is None


def test_host_projection_rejects_extra_fields_and_group_mismatch() -> None:
    with pytest.raises(HostProjectionContractError, match="exact contract"):
        HostIdentityProjectionPort(
            _Bridge([{"status": "unresolved", "record_id": "must-not-appear"}])
        ).resolve_identity(_identity_request())

    bridge = _Bridge(
        [
            {
                "status": "resolved",
                "account_key": "account-key-1",
                "record_id": "relationship-record-1",
                "person_id": "person-1",
                "permission_group_id": "PGR_TEST_GROUP_1",
                "revision": 1,
            },
            {
                "status": "resolved",
                "group_id": "PGR_WRONG_GROUP",
                "group_name": "普通用户",
                "soft_prompt_description": "普通交流。",
                "administrative_identity": False,
                "governance_revision": 1,
            },
        ]
    )
    request = _identity_request()
    identity = HostIdentityProjectionPort(bridge).resolve_identity(request)
    normalized = LegacyInboundEventAdapter().adapt(message_event("host-mismatch"))
    with pytest.raises(HostProjectionContractError, match="does not match identity"):
        HostGovernanceProjectionPort(bridge).project_governance(
            GovernanceProjectionRequest(
                run_id=request.run_id,
                path=request.path,
                actor=request.actor,
                identity=identity,
                category=normalized.category,
                direction=normalized.direction,
            )
        )


def test_host_effect_authorizer_uses_frozen_run_and_current_host_authority() -> None:
    bridge = _Bridge(
        [
            {
                "allowed": True,
                "person_id": "person-1",
                "permission": "workspace.write",
                "permission_group_id": "PGR_CURRENT",
                "group_revision": 4,
                "governance_revision": 12,
            }
        ]
    )
    authorizer = HostCurrentEffectAuthorizer(bridge)

    allowed = authorizer.authorize_tool(
        GovernanceCallerBinding(
            run_id="run_effect",
            principal_id="person-1",
            permission_group_id="PGR_FROZEN",
            governance_revision=11,
        ),
        HardPermission.WORKSPACE_WRITE,
    )

    assert allowed is True
    assert bridge.calls == [
        (
            "run_effect",
            BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
            {"person_id": "person-1", "permission": "workspace.write"},
        )
    ]


@pytest.mark.parametrize("current_group", ["PGR_FROZEN", "PGR_CHANGED"])
def test_host_requester_verification_does_not_require_person_manage_permission(current_group) -> None:
    bridge = _Bridge([{
        "allowed": False,
        "person_id": "person-1",
        "permission": "automation.manage",
        "permission_group_id": current_group,
        "group_revision": 4,
        "governance_revision": 12,
    }])
    binding = GovernanceCallerBinding(
        run_id="run_delegated", principal_id="person-1",
        permission_group_id="PGR_FROZEN", governance_revision=11,
    )
    verified = HostCurrentEffectAuthorizer(bridge).verify_requester(binding)
    assert verified is (current_group == binding.permission_group_id)
    assert bridge.calls == [(
        binding.run_id, BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
        {"person_id": binding.principal_id, "permission": "automation.manage"},
    )]


@pytest.mark.parametrize(("field", "value"), [
    ("person_id", "person-other"),
    ("permission", "workspace.write"),
    ("governance_revision", 10),
])
def test_host_requester_verification_rejects_wrong_scope_or_stale_revision(field, value) -> None:
    response = {
        "allowed": False, "person_id": "person-1", "permission": "automation.manage",
        "permission_group_id": "PGR_FROZEN", "group_revision": 4,
        "governance_revision": 12,
    }
    response[field] = value
    binding = GovernanceCallerBinding(
        run_id="run_delegated", principal_id="person-1",
        permission_group_id="PGR_FROZEN", governance_revision=11,
    )
    with pytest.raises(HostProjectionContractError):
        HostCurrentEffectAuthorizer(_Bridge([response])).verify_requester(binding)


@pytest.mark.parametrize("current_group", [CORE_ADMIN_GROUP_ID, "PGR_NON_CORE"])
def test_plan_management_requires_the_current_core_group_not_a_former_group(current_group) -> None:
    response = {
        "allowed": True, "person_id": "person-1", "permission": "automation.manage",
        "permission_group_id": current_group, "group_revision": 4,
        "governance_revision": 12,
    }
    binding = GovernanceCallerBinding(
        run_id="run_core_plan", principal_id="person-1",
        permission_group_id=CORE_ADMIN_GROUP_ID, governance_revision=11,
    )
    allowed = HostCurrentEffectAuthorizer(_Bridge([response])).authorize_tool(
        binding, HardPermission.AUTOMATION_MANAGE,
    )
    assert allowed is (current_group == CORE_ADMIN_GROUP_ID)


def test_host_effect_authorizer_reauthorizes_beichen_software_principal() -> None:
    calls = []

    def request_beichen_service(permission):
        calls.append(permission)
        return {
            "allowed": True,
            "principal_id": "beichen",
            "permission": "automation.manage",
            "permission_group_id": "PGR_CURRENT",
            "group_revision": 5,
            "governance_revision": 13,
        }

    bridge = SimpleNamespace(request_beichen_service=request_beichen_service)

    allowed = HostCurrentEffectAuthorizer(bridge).authorize_beichen_tool(
        HardPermission.AUTOMATION_MANAGE
    )

    assert allowed is True
    assert calls == [HardPermission.AUTOMATION_MANAGE]
    assert (
        BEICHEN_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION
        == "beichen.governance.authorize_beichen"
    )


def test_host_effect_authorizer_rejects_regressed_or_mismatched_response() -> None:
    binding = GovernanceCallerBinding(
        run_id="run_effect",
        principal_id="person-1",
        permission_group_id="PGR_FROZEN",
        governance_revision=11,
    )
    with pytest.raises(HostProjectionContractError, match="revision regressed"):
        HostCurrentEffectAuthorizer(
            _Bridge(
                [
                    {
                        "allowed": True,
                        "person_id": "person-1",
                        "permission": "workspace.write",
                        "permission_group_id": "PGR_CURRENT",
                        "group_revision": 4,
                        "governance_revision": 10,
                    }
                ]
            )
        ).authorize_tool(binding, HardPermission.WORKSPACE_WRITE)

    with pytest.raises(HostProjectionContractError, match="scope mismatch"):
        HostCurrentEffectAuthorizer(
            _Bridge(
                [
                    {
                        "allowed": True,
                        "person_id": "person-other",
                        "permission": "workspace.write",
                        "permission_group_id": "PGR_CURRENT",
                        "group_revision": 4,
                        "governance_revision": 12,
                    }
                ]
            )
        ).authorize_tool(binding, HardPermission.WORKSPACE_WRITE)


def test_governance_host_projection_preserves_nonresolved_status() -> None:
    request = _identity_request()
    identity_bridge = _Bridge(
        [
            {
                "status": "resolved",
                "account_key": "account-key-1",
                "record_id": "relationship-record-1",
                "person_id": "person-1",
                "permission_group_id": "PGR_TEST_GROUP_1",
                "revision": 1,
            }
        ]
    )
    identity = HostIdentityProjectionPort(identity_bridge).resolve_identity(request)
    normalized = LegacyInboundEventAdapter().adapt(message_event("host-nonresolved"))
    for status in ("unresolved", "conflict", "unavailable"):
        projection = HostGovernanceProjectionPort(
            _Bridge([{"status": status}])
        ).project_governance(
            GovernanceProjectionRequest(
                run_id=request.run_id,
                path=request.path,
                actor=request.actor,
                identity=identity,
                category=normalized.category,
                direction=normalized.direction,
            )
        )
        assert projection.status == ProjectionStatus(status)
        assert projection.group_name is None


def test_application_composition_keeps_supplied_host_projection_ports(
    tmp_path,
    config_dir,
) -> None:
    bridge = _Bridge([])
    identity_port = HostIdentityProjectionPort(bridge)
    governance_port = HostGovernanceProjectionPort(bridge)
    application = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        identity_projection_port=identity_port,
        governance_projection_port=governance_port,
    )

    assert application.information_control._identity_port is identity_port
    assert application.information_control._governance_port is governance_port


def test_prompt_group_fallback_distinguishes_stranger_conflict_and_unavailable() -> None:
    def identity(status: ProjectionStatus) -> IdentityProjection:
        values: dict[str, object] = {}
        if status == ProjectionStatus.CONFLICT:
            values["candidate_subject_ids"] = ("person-a", "person-b")
        return IdentityProjection(
            status=status,
            revision=f"identity:{status.value}",
            evidence=(ProjectionEvidence(provider="test.identity", evidence_id="e1"),),
            **values,
        )

    governance = GovernanceProjection(
        status=ProjectionStatus.NOT_REQUESTED,
        revision="governance:not-requested",
        evidence=(ProjectionEvidence(provider="test.governance", evidence_id="e1"),),
    )
    stranger = _group_prompt_line(
        SimpleNamespace(identity=identity(ProjectionStatus.UNRESOLVED), governance=governance)
    )
    conflict = _group_prompt_line(
        SimpleNamespace(identity=identity(ProjectionStatus.CONFLICT), governance=governance)
    )
    unavailable = _group_prompt_line(
        SimpleNamespace(identity=identity(ProjectionStatus.UNAVAILABLE), governance=governance)
    )

    assert stranger == "当前分组：陌生人组；尚未建立稳定社会关系。"
    assert "身份冲突" in conflict and "陌生人组" not in conflict
    assert "身份服务不可用" in unavailable and "陌生人组" not in unavailable
