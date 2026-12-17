from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from core.beichen_hub.agent.config import AgentConfig
from core.beichen_hub.application import Module01RuntimeSettings
from core.beichen_hub.conversation_budget_diagnostics import conversation_budget_projection
from core.beichen_hub.personality_model import (
    CapacityProbeRecord,
    CapacityProbeStatus,
    PersonalityModelBinding,
    PersonalityModelReadFailure,
    PersonalityModelReadStatus,
    PersonalityModelSnapshot,
    PersonalityModelState,
    personality_model_configuration_fingerprint,
)
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import (
    BudgetAccountSnapshot,
    BudgetDimension,
    BudgetOwnerKind,
    BudgetReservation, BudgetReservationState, BudgetRenewalRecord, BudgetRenewalRequest,
    BudgetRenewalDecision, BudgetRenewalOutcome,
)
from core.beichen_hub import sidecar_application
from core.llm_core.contracts import ChannelConfig, ChannelsConfig, ModelSpec, Operation, RetrySettings, RuntimeConfig

from .test_conversation_diagnostics import _record, _request, _Responder, _sidecar


class _BudgetReader:
    def __init__(self, account: object) -> None:
        self.account = account
        self.config = ResponsibilityConfig()
        self.reads: list[str] = []
        self.unexpected_accesses: list[str] = []
        self.operation_reads: list[tuple[str, str, int]] = []
        self.reservations = ()
        self.renewals = ()

    def list_budget_reservations(self, account_id, *, limit):
        self.operation_reads.append(("reservations", account_id, limit))
        return self.reservations, None

    def list_budget_renewals(self, account_id, *, limit):
        self.operation_reads.append(("renewals", account_id, limit))
        return self.renewals, None

    def get_standalone_run_budget(self, run_id: str):
        self.reads.append(run_id)
        if isinstance(self.account, Exception):
            raise self.account
        return self.account

    def __getattr__(self, name: str):
        self.unexpected_accesses.append(name)
        raise AssertionError(f"budget observer must not call another repository entry: {name}")


def _account(run_id: str = "run-budget-owner") -> BudgetAccountSnapshot:
    return BudgetAccountSnapshot(
        owner_kind=BudgetOwnerKind.RUN,
        owner_id=run_id,
        revision=7,
        hard_limits={BudgetDimension.MODEL_INVOCATIONS: 4, BudgetDimension.RETRIES: 0},
        granted={BudgetDimension.MODEL_INVOCATIONS: 3, BudgetDimension.MODEL_INPUT_TOKENS: 1000},
        reserved={BudgetDimension.MODEL_INVOCATIONS: 1, BudgetDimension.MODEL_INPUT_TOKENS: 200},
        consumed={BudgetDimension.MODEL_INVOCATIONS: 3, BudgetDimension.MODEL_INPUT_TOKENS: 400},
        overrun={BudgetDimension.MODEL_INVOCATIONS: 1},
        no_progress_windows=9,
    )


def _channel(*, channel_id="private-channel", model_id="private-model", enabled=True, max_tokens=2048):
    return ChannelConfig(
        channel_id=channel_id,
        provider_id="private-provider",
        adapter="volcengine",
        enabled=enabled,
        base_url="https://private-provider.invalid",
        auth_kind="bearer",
        api_key="PRIVATE-KEY-NEVER-READ",
        models=[ModelSpec(model_id=model_id, provider_model="PRIVATE-PROVIDER-MODEL",
            operations={Operation.CHAT}, default_parameters={"max_tokens": max_tokens})],
    )


def _selected() -> PersonalityModelSnapshot:
    binding = PersonalityModelBinding(channel_id="private-channel", model_id="private-model")
    return PersonalityModelSnapshot(
        status=PersonalityModelReadStatus.READY,
        state=PersonalityModelState(
            revision=1, generation=1, binding=binding,
            capacity_probe=CapacityProbeRecord(status=CapacityProbeStatus.NOT_REQUIRED,
                configuration_fingerprint=personality_model_configuration_fingerprint(binding)),
        ),
    )


def _application(reader: _BudgetReader):
    responsibility = ResponsibilityConfig(
        initial_model_invocations=6,
        default_hard_limits={BudgetDimension.MODEL_INVOCATIONS: 6, BudgetDimension.RETRIES: 0},
    )
    settings = Module01RuntimeSettings(
        revision=11,
        agent=AgentConfig(max_active_seconds=180, max_context_tokens=8192, reserved_output_tokens=512),
        responsibility=responsibility,
    )
    reader.config = responsibility.model_copy()
    return SimpleNamespace(
        runtime_state=SimpleNamespace(responsibilities=reader),
        module01_runtime_settings=Mock(return_value=settings),
        agent_runner=SimpleNamespace(config=settings.agent.model_copy()),
        llm_core_runtime=SimpleNamespace(
            runtime_config=RuntimeConfig(retry=RetrySettings(max_retries=0, max_reconnects=0,
                timeout_seconds=60, total_timeout_seconds=75,
                timeout_is_hard_ceiling=True, timeout_is_fixed_budget=True)),
            channels_config=ChannelsConfig(channels=[_channel()]),
        ),
        personality_model=SimpleNamespace(snapshot=Mock(return_value=_selected())),
    )


def test_budget_projection_keeps_exact_original_account_separate_from_live_policy() -> None:
    account = _account()
    before = account.model_dump(mode="json")
    reader = _BudgetReader(account)
    application = _application(reader)

    result = conversation_budget_projection(application, account.owner_id)

    assert reader.reads == [account.owner_id]
    assert reader.unexpected_accesses == []
    assert account.model_dump(mode="json") == before
    assert result["account"] == {
        "status": "observed", "owner_binding": "exact_standalone_run", "revision": 7,
        "metering_state": account.metering_state.value,
        **{name: {dimension.value: amount for dimension, amount in getattr(account, name).items()}
            for name in ("hard_limits", "granted", "reserved", "consumed", "overrun")},
    }
    assert result["account"]["hard_limits"]["model_invocations"] == 4
    policy = result["live_policy"]
    assert policy == {
        "status": "observed", "settings_revision": 11,
        "hard_limits": {"model_invocations": 6, "retries": 0},
        "agent_max_active_seconds": 180, "agent_max_context_tokens": 8192, "reserved_output_tokens": 512,
        "provider_retry": {"max_retries": 0, "max_reconnects": 0, "timeout_seconds": 60,
            "total_timeout_seconds": 75, "timeout_is_hard_ceiling": True, "timeout_is_fixed_budget": True},
        "personality_status": "ready", "personality_matches_sole_enabled_model": True,
        "sole_enabled_model_max_tokens": 2048,
        "agent_active_boundary_is_not_inflight_provider_preemption": True,
    }
    assert result["snapshot_relation"] == "same_owner_non_atomic_reads"
    assert result["estimated_tokens_are_not_billing_caps"] is True
    serialized = json.dumps(result)
    for private in (account.account_id, account.owner_id, "no_progress_windows", "created_at", "private-channel",
        "private-model", "PRIVATE-KEY", "PRIVATE-PROVIDER-MODEL", "private-provider.invalid"):
        assert private not in serialized


def test_budget_operation_projection_is_exact_bounded_and_does_not_claim_semantic_progress():
    account = _account("run_" + "1" * 32)
    reader = _BudgetReader(account)
    reservation = BudgetReservation(account_id=account.account_id, grant_id="grant_" + "2" * 32,
        run_id=account.owner_id, operation_fingerprint="a" * 64,
        requested={BudgetDimension.MODEL_INVOCATIONS: 1}, status=BudgetReservationState.SETTLED,
        actual={BudgetDimension.MODEL_INVOCATIONS: 1})
    request = BudgetRenewalRequest(account_id=account.account_id, run_id=account.owner_id,
        requested={BudgetDimension.MODEL_INVOCATIONS: 1}, progress_signature="b" * 64,
        progress_summary="PRIVATE-SUMMARY")
    renewal = BudgetRenewalRecord(request=request, decision=BudgetRenewalDecision(
        renewal_id=request.renewal_id, outcome=BudgetRenewalOutcome.REJECTED,
        reason_codes=("hard_limit_exhausted", "PRIVATE-UNKNOWN-REASON")))
    reader.reservations, reader.renewals = (reservation,), (renewal,)
    result = conversation_budget_projection(_application(reader), account.owner_id)["operations"]
    assert result["status"] == "observed" and result["record_limit"] == 32
    assert result["progress_signature_is_semantic"] is False
    assert result["reservations"][0]["requested"] == {"model_invocations": 1}
    assert result["reservations"][0]["actual"] == {"model_invocations": 1}
    assert result["renewals"][0]["reason_codes"] == ["hard_limit_exhausted"]
    assert result["renewals"][0]["reason_codes_known"] is False
    assert reader.operation_reads == [("reservations", account.account_id, 32), ("renewals", account.account_id, 32)]
    serialized = json.dumps(result)
    for private in ("PRIVATE-", account.account_id, account.owner_id, reservation.reservation_id, request.renewal_id):
        assert private not in serialized
    reader.reservations = (reservation.model_copy(update={"run_id": "foreign-run"}),)
    assert conversation_budget_projection(_application(reader), account.owner_id)["operations"] == {"status": "unavailable"}


@pytest.mark.parametrize("reason", ["settled_usage_budget_review", "unchanged_usage_review_limit"])
def test_budget_projection_preserves_usage_review_reason_without_claiming_progress(reason):
    account = _account("run_" + "1" * 32)
    reader = _BudgetReader(account)
    request = BudgetRenewalRequest(
        account_id=account.account_id, run_id=account.owner_id,
        requested={BudgetDimension.MODEL_INVOCATIONS: 1},
        progress_signature="b" * 64, progress_summary="PRIVATE-SUMMARY",
    )
    reader.renewals = (BudgetRenewalRecord(
        request=request,
        decision=BudgetRenewalDecision(
            renewal_id=request.renewal_id, outcome=BudgetRenewalOutcome.REJECTED,
            reason_codes=(reason,),
        ),
    ),)
    result = conversation_budget_projection(_application(reader), account.owner_id)["operations"]
    assert result["renewals"][0]["reason_codes"] == [reason]
    assert result["renewals"][0]["reason_codes_known"] is True
    assert result["progress_signature_is_semantic"] is False
    assert "PRIVATE" not in json.dumps(result)


@pytest.mark.parametrize("returned", [None, "wrong-run", "responsibility", "untyped"])
def test_budget_projection_does_not_guess_missing_foreign_or_untyped_accounts(returned) -> None:
    account = _account()
    value = {
        None: None,
        "wrong-run": account.model_copy(update={"owner_id": "another-run"}),
        "responsibility": account.model_copy(update={"owner_kind": BudgetOwnerKind.RESPONSIBILITY}),
        "untyped": account.model_dump(mode="json"),
    }[returned]
    reader = _BudgetReader(value)
    result = conversation_budget_projection(_application(reader), account.owner_id)

    assert result["account"] == ({"status": "not_observed_standalone", "all_budget_absent_claimed": False}
        if returned is None else {"status": "unavailable"})
    assert result["live_policy"]["status"] == "observed"
    assert reader.reads == [account.owner_id]
    assert reader.unexpected_accesses == []


@pytest.mark.parametrize("unavailable", ["account", "settings", "retry", "personality"])
def test_budget_projection_reports_each_unavailable_part_without_inventing_policy(unavailable) -> None:
    reader = _BudgetReader(RuntimeError("PRIVATE-ACCOUNT-FAILURE") if unavailable == "account" else _account())
    application = _application(reader)
    if unavailable == "settings":
        application.module01_runtime_settings.side_effect = RuntimeError("PRIVATE-SETTINGS-FAILURE")
    elif unavailable == "retry":
        application.llm_core_runtime.runtime_config = SimpleNamespace()
    elif unavailable == "personality":
        application.personality_model.snapshot.side_effect = RuntimeError("PRIVATE-PERSONALITY-FAILURE")

    result = conversation_budget_projection(application, "run-budget-owner")

    assert result["account"]["status"] == ("unavailable" if unavailable == "account" else "observed")
    assert result["live_policy"]["status"] == ("observed" if unavailable == "account" else "unavailable")
    assert "PRIVATE-" not in json.dumps(result)
    assert reader.unexpected_accesses == []


@pytest.mark.parametrize("component", ["agent", "responsibility"])
def test_budget_projection_never_presents_persisted_settings_as_a_different_live_policy(component) -> None:
    reader = _BudgetReader(_account())
    application = _application(reader)
    if component == "agent":
        application.agent_runner.config = application.agent_runner.config.model_copy(update={"max_active_seconds": 181})
    else:
        reader.config = reader.config.model_copy(update={"initial_model_invocations": 7})

    result = conversation_budget_projection(application, "run-budget-owner")

    assert result["account"]["status"] == "observed"
    assert result["live_policy"] == {"status": "unavailable"}
    application.personality_model.snapshot.assert_not_called()


@pytest.mark.parametrize("max_tokens", [None, True, False, "2048", 2048.0])
def test_budget_projection_max_tokens_is_only_a_strict_integer_observation(max_tokens) -> None:
    application = _application(_BudgetReader(_account()))
    application.llm_core_runtime.channels_config = ChannelsConfig(channels=[_channel(max_tokens=max_tokens)])

    policy = conversation_budget_projection(application, "run-budget-owner")["live_policy"]

    assert policy["status"] == "observed"
    assert policy["personality_matches_sole_enabled_model"] is True
    assert policy["sole_enabled_model_max_tokens"] is None


@pytest.mark.parametrize("route_case", ["none", "other-channel", "other-model", "two-channels", "two-models", "disabled-extra"])
def test_budget_projection_requires_the_actual_sole_enabled_model_without_exposing_route_strings(route_case) -> None:
    application = _application(_BudgetReader(_account()))
    channels = [_channel()]
    if route_case == "none":
        channels = []
    elif route_case == "other-channel":
        channels = [_channel(channel_id="foreign-channel")]
    elif route_case == "other-model":
        channels = [_channel(model_id="foreign-model")]
    elif route_case == "two-channels":
        channels.append(_channel(channel_id="second-channel"))
    elif route_case == "two-models":
        channels[0] = channels[0].model_copy(update={"models": [channels[0].models[0],
            _channel(model_id="second-model").models[0]]})
    else:
        channels.append(_channel(channel_id="disabled-channel", enabled=False))
    application.llm_core_runtime.channels_config = ChannelsConfig(channels=channels)

    policy = conversation_budget_projection(application, "run-budget-owner")["live_policy"]

    assert policy["status"] == "observed"
    assert policy["personality_matches_sole_enabled_model"] is (route_case == "disabled-extra")
    assert policy["sole_enabled_model_max_tokens"] == (2048 if route_case == "disabled-extra" else None)
    assert "channel_id" not in policy and "model_id" not in policy
    assert "private-channel" not in json.dumps(policy) and "private-model" not in json.dumps(policy)


def test_budget_projection_missing_personality_does_not_choose_a_configured_fallback() -> None:
    application = _application(_BudgetReader(_account()))
    application.personality_model.snapshot.return_value = PersonalityModelSnapshot(
        status=PersonalityModelReadStatus.MISSING, state=None,
        failure_reason=PersonalityModelReadFailure.FILE_MISSING,
    )

    policy = conversation_budget_projection(application, "run-budget-owner")["live_policy"]

    assert policy["status"] == "observed"
    assert policy["personality_status"] == "missing"
    assert policy["personality_matches_sole_enabled_model"] is False
    assert policy["sole_enabled_model_max_tokens"] is None


def test_budget_projection_missing_runtime_owners_remains_explicitly_unavailable() -> None:
    result = conversation_budget_projection(SimpleNamespace(), "run-budget-owner")
    assert result["account"] == {"status": "unavailable"}
    assert result["live_policy"] == {"status": "unavailable"}
    assert result["estimated_tokens_are_not_billing_caps"] is True


@pytest.mark.parametrize("mismatch", ["absent", "owner", "workspace", "adapter", "instance", "connector", "request", "host-scope"])
def test_sidecar_never_reads_budget_before_the_existing_owner_scope_guard(monkeypatch, mismatch) -> None:
    _, record = _record("budget-scope-request")
    request = _request("budget-scope-request", owner="foreign-owner" if mismatch == "owner" else "person-01",
        workspace="foreign-workspace" if mismatch == "workspace" else "workspace-01")
    if mismatch in {"adapter", "instance", "connector", "request", "host-scope"}:
        update = {
            "adapter": {"adapter": "foreign-adapter"}, "instance": {"instance_id": "foreign-instance"},
            "connector": {"module_id": "foreign-connector"}, "request": {"external_event_id": "another-request"},
            "host-scope": {"metadata": {}},
        }[mismatch]
        root = record.root_event.model_copy(update={"source": record.root_event.source.model_copy(update=update)})
        record = replace(record, root_event=root, trigger_event=root)
    sidecar, _, traces = _sidecar(None if mismatch == "absent" else record)
    observe = Mock(side_effect=AssertionError("no foreign owner budget or live policy read"))
    monkeypatch.setattr(sidecar_application, "conversation_budget_projection", observe)
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(request, responder)

    assert responder.failure is None
    assert responder.result["lookup_status"] == "not_found"
    assert responder.result["run_id"] is None
    assert "budget" not in responder.result
    assert traces.calls == []
    observe.assert_not_called()


def test_sidecar_projects_only_the_owner_validated_original_run_not_the_request_or_generation() -> None:
    _, record = _record("budget-original-request")
    sidecar, repository, traces = _sidecar(record)
    reader = _BudgetReader(_account(str(record.state.run_id)))
    application = _application(reader)
    application.native_connector = sidecar.application.native_connector
    application.runtime_state.run_repository = repository
    application.xingshi_graph = traces
    sidecar.application = application
    responder = _Responder()

    sidecar._handle_conversation_diagnostics(_request("budget-original-request", generation=99), responder)

    assert responder.failure is None
    assert responder.result["lookup_status"] == "found"
    assert responder.result["source"]["generation_match"] is False
    assert responder.result["source"]["generation_policy"] == "historical_same_owner"
    assert reader.reads == [str(record.state.run_id)]
    assert reader.unexpected_accesses == []
    assert responder.result["budget"]["account"]["owner_binding"] == "exact_standalone_run"
    assert responder.result["budget"]["live_policy"]["settings_revision"] == 11
    assert "PRIVATE-" not in json.dumps(responder.result)
