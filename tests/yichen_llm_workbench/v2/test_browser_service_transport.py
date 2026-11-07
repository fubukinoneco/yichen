from __future__ import annotations

import pytest
from pathlib import Path

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.browser_service_transport import (
    BROWSER_SERVICE_HOST_OPERATION,
    BROWSER_SERVICE_HOST_ROUTE,
    SidecarBrowserServiceTransport,
)
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionControl
from core.yichen_llm_workbench.v2.tools.generic_package_host import (
    GenericPackageHostError,
    GenericPackageTransportRequest,
)
from core.yichen_llm_workbench.v2.managed_package_declarations import (
    _BINARY_ARTIFACT_LIMITS,
    beichen_target_managed_package_declaration,
    browser_service_managed_package_declaration,
    resource_structure_managed_package_declaration,
)


class _NeverCancelled:
    reason_code = None

    def is_set(self):
        return False

    def checkpoint_deadline(self):
        return None


def _profile_by_handler(declaration):
    by_ref = {profile.profile_ref: profile for profile in declaration.profiles}
    return {
        binding.handler_ref: by_ref[binding.profile_ref]
        for binding in declaration.mutation.entry.profile_bindings
    }


def test_managed_file_profiles_reserve_the_standard_result_lifecycle():
    resource_root = Path(__file__).resolve().parents[3]
    declarations = (
        beichen_target_managed_package_declaration(resource_root),
        resource_structure_managed_package_declaration(resource_root),
    )

    for declaration in declarations:
        profiles = _profile_by_handler(declaration)
        for tool in declaration.manifest.tools:
            reservation = profiles[tool.handler_ref].reservation
            assert reservation.artifact_bytes == 2 * tool.max_result_bytes
            assert reservation.model_projection_bytes == 2 * 32 * 1024
            assert reservation.ui_projection_bytes == 2 * 12 * 1024
            assert reservation.database_write_bytes == (
                2 * tool.max_result_bytes + 2 * 12 * 1024
            )
            assert reservation.step_working_set_bytes == 2 * tool.max_result_bytes


def test_browser_profiles_keep_backend_costs_and_standard_result_storage():
    declaration = browser_service_managed_package_declaration(
        Path(__file__).resolve().parents[3]
    )
    profiles = _profile_by_handler(declaration)

    for tool in declaration.manifest.tools:
        binary_bytes = _BINARY_ARTIFACT_LIMITS.get(tool.handler_ref, 0)
        reservation = profiles[tool.handler_ref].reservation
        assert reservation.artifact_bytes == (
            2 * tool.max_result_bytes + binary_bytes
        )
        assert reservation.model_projection_bytes == 2 * 32 * 1024
        assert reservation.ui_projection_bytes == 2 * 12 * 1024
        assert reservation.database_write_bytes == (
            2 * tool.max_result_bytes + binary_bytes + 2 * 12 * 1024
        )
        assert reservation.step_working_set_bytes == (
            2 * tool.max_result_bytes + binary_bytes
        )


class _Gateway:
    def __init__(
        self,
        *,
        response: dict[str, object] | None = None,
        fail_release_once: bool = False,
    ):
        self.calls = []
        self.response = response if response is not None else _browser_response()
        self.fail_release_once = fail_release_once

    def request(self, **kwargs):
        self.calls.append(kwargs)
        if (
            kwargs["payload"].get("kind") == "release_execution"
            and self.fail_release_once
        ):
            self.fail_release_once = False
            raise SidecarHostGatewayError("browser_service.surface_cleanup_required")
        return {
            "state": "completed",
            "response": self.response,
            "attachments": [],
        }


def _browser_response(
    *,
    disposition: str = "succeeded",
    outcome_known: bool | None = None,
    receipt_ref: str = "browser-receipt-transport-test",
) -> dict[str, object]:
    return {
        "outcome": {
            "status": "succeeded",
            "data": {
                "context": {
                    "disposition": disposition,
                    "outcome_known": (
                        disposition != "outcome_unknown"
                        if outcome_known is None
                        else outcome_known
                    ),
                    "receipt_ref": receipt_ref,
                }
            },
        }
    }


def _request(handler_ref: str = "browser_service.acquire"):
    return GenericPackageTransportRequest.create(
        operation="execute",
        package_id="browser.service",
        package_version=2,
        package_digest="04d3f1dfb4e48c86688438229d90d3fcc3751589bee16c5e605d31b9e504c80b",
        handler_ref=handler_ref,
        host_operation=BROWSER_SERVICE_HOST_OPERATION,
        attempt_ref="attempt-browser-1",
        idempotency_key="browser-idempotency-1",
        effect_receipt_ref="effect-browser-1",
        arguments={"intent": "structured_reading"},
        execution_id="execution-browser-1",
        generation=1,
        step_id="step-browser-1",
        controller_request_sha256="a" * 64,
        timeout_ms=120_000,
    )


def _control(request):
    return ToolExecutionControl(
        execution_id=request.execution_id,
        generation=request.generation,
        step_id=request.step_id,
        attempt_ref=request.attempt_ref,
        request_sha256=request.controller_request_sha256,
        deadline_monotonic_ns=10_000_000_000,
        cancellation=_NeverCancelled(),
        _monotonic_ns=lambda: 1,
    )


def test_sidecar_browser_transport_uses_the_single_authenticated_host_route():
    gateway = _Gateway()
    request = _request()

    response = SidecarBrowserServiceTransport(gateway).invoke(
        request,
        control=_control(request),
    )

    assert response is not None
    assert response.result.status == "succeeded"
    assert response.result.disposition == "applied"
    assert response.result.attempt_ref == request.attempt_ref
    assert response.result.receipt_ref == "browser-receipt-transport-test"
    assert response.result.effect is True
    assert response.result.measurement_provenance[0].authority_ref == "host:browser.service.standard-tool.v2"
    assert response.attachments == ()
    assert gateway.calls[0]["parent_request_id"] == BROWSER_SERVICE_HOST_ROUTE
    assert gateway.calls[0]["operation"] == BROWSER_SERVICE_HOST_OPERATION
    assert gateway.calls[0]["payload"] == {
        "kind": "attempt",
        "request": request.model_dump(mode="json"),
    }


@pytest.mark.parametrize("trusted_beichen", [True, False])
def test_controlled_browser_classification_only_uses_trusted_task_binding(trusted_beichen):
    gateway = _Gateway()
    values = _request().model_dump(mode="python", exclude={"request_sha256"})
    values["arguments"] = {"beichen_controlled": not trusted_beichen, "intent": "structured_reading"}
    request = GenericPackageTransportRequest.create(**values)
    seen = []
    transport = SidecarBrowserServiceTransport(
        gateway,
        beichen_execution_binding=lambda execution_id: seen.append(execution_id) or trusted_beichen,
    )
    transport.invoke(request, control=_control(request))
    assert seen == [request.execution_id]
    assert gateway.calls[0]["payload"]["beichen_controlled"] is trusted_beichen
    assert gateway.calls[0]["payload"]["request"]["arguments"]["beichen_controlled"] is not trusted_beichen


def test_invalid_trusted_browser_binding_fails_before_host_dispatch():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(gateway, beichen_execution_binding=lambda _: "true")
    with pytest.raises(GenericPackageHostError, match="trusted task binding"):
        transport.invoke(request, control=_control(request))
    assert gateway.calls == []


def test_beichen_target_receipt_uses_its_declared_authority_not_browser_authority():
    from core.yichen_llm_workbench.v2.managed_package_declarations import beichen_target_managed_package_declaration

    declaration = beichen_target_managed_package_declaration(Path(__file__).resolve().parents[3])
    values = _request("beichen_target.read").model_dump(mode="python", exclude={"request_sha256"})
    values.update(package_id=declaration.manifest.package_id,
                  package_version=declaration.manifest.package_version,
                  package_digest=declaration.manifest.package_digest,
                  arguments={"target_ref": "target:test", "offset": 0, "max_bytes": 4096})
    request = GenericPackageTransportRequest.create(**values)
    response = SidecarBrowserServiceTransport(_Gateway()).invoke(request, control=_control(request))
    assert response.result.measurement_provenance[0].authority_ref == declaration.binding.host_authority_ref
    assert response.result.effect is False


def test_sidecar_transport_attaches_trusted_task_binding_to_host_attempt():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        execution_binding=lambda execution_id: (
            f"public-{execution_id}",
            "beichen-task:local-1",
        ),
    )

    transport.invoke(request, control=_control(request))

    assert gateway.calls[0]["payload"]["public_execution_ref"] == (
        "public-execution-browser-1"
    )
    assert gateway.calls[0]["payload"]["external_task_ref"] == (
        "beichen-task:local-1"
    )


def test_sidecar_browser_transport_releases_the_terminal_execution_owner():
    gateway = _Gateway()
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        public_execution_ref=lambda execution_id: f"public-{execution_id}",
    )

    transport.invoke(request, control=_control(request))

    assert transport.release_public_execution("public-execution-browser-1") is True
    assert gateway.calls[-1]["payload"] == {
        "kind": "release_execution",
        "execution_id": "execution-browser-1",
    }
    assert transport.release_public_execution("public-execution-browser-1") is False


def test_failed_terminal_cleanup_keeps_the_owner_mapping_for_retry():
    gateway = _Gateway(fail_release_once=True)
    request = _request()
    transport = SidecarBrowserServiceTransport(
        gateway,
        public_execution_ref=lambda execution_id: f"public-{execution_id}",
    )
    transport.invoke(request, control=_control(request))

    with pytest.raises(GenericPackageHostError, match="surface_cleanup_required"):
        transport.release_public_execution("public-execution-browser-1")

    assert transport.release_public_execution("public-execution-browser-1") is True


@pytest.mark.parametrize(
    (
        "domain_disposition",
        "handler_ref",
        "expected_status",
        "expected_effect",
        "expected_error_code",
    ),
    (
        ("succeeded", "browser_service.acquire", "succeeded", True, None),
        ("succeeded", "browser_service.observe", "succeeded", False, None),
        ("succeeded", "browser_service.extract", "succeeded", True, None),
        (
            "user_authorization_required",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.user_authorization_required",
        ),
        (
            "site_policy_denied",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.site_policy_denied",
        ),
        (
            "recipe_not_configured",
            "browser_service.extract",
            "failed",
            False,
            "browser_service.recipe_not_configured",
        ),
        (
            "financial_policy_denied",
            "browser_service.open",
            "failed",
            False,
            "browser_service.financial_policy_denied",
        ),
        (
            "timed_out",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.timed_out",
        ),
        (
            "failed",
            "browser_service.acquire",
            "failed",
            False,
            "browser_service.failed",
        ),
        ("cancelled", "browser_service.acquire", "cancelled", False, None),
    ),
)
def test_browser_typed_domain_disposition_controls_terminal_outcome(
    domain_disposition,
    handler_ref,
    expected_status,
    expected_effect,
    expected_error_code,
):
    request = _request(handler_ref)
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition=domain_disposition))
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == expected_status
    assert result.disposition == (
        "applied" if domain_disposition == "succeeded" else domain_disposition
    )
    assert result.executed is True
    assert result.effect is expected_effect
    assert result.outcome_known is True
    assert result.receipt_ref == "browser-receipt-transport-test"
    if expected_error_code is None:
        assert result.error is None
    else:
        assert result.error is not None
        assert result.error.code == expected_error_code
        assert result.error.cause_ref == "browser-receipt-transport-test"


@pytest.mark.parametrize("disposition", ("user_authorization_required", "site_policy_denied"))
def test_browser_site_refusal_reports_the_real_layer_without_url_secrets(disposition):
    values = _request("browser_service.open").model_dump(
        mode="python", exclude={"request_sha256"}
    )
    values["arguments"] = {
        "lease": {"lease_ref": "lease-test", "generation": 1},
        "destination": "https://Example.com:443/private?token=secret#authorization",
    }
    request = GenericPackageTransportRequest.create(**values)
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition=disposition))
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "site_policy"
    assert error.details["requested_origin"] == "https://example.com"
    assert error.details["suggested_actions"] == ["browser.service.site_policy_settings"]
    assert "popup is pending" in error.message or "do not repeat" in error.message
    assert "secret" not in str(error.model_dump())


def test_browser_missing_recipe_is_not_misreported_as_site_permission():
    request = _request("browser_service.extract")
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="recipe_not_configured"))
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.code == "browser_service.recipe_not_configured"
    assert error.details["authorization_layer"] == "managed_recipe_configuration"
    assert error.details["suggested_actions"] == ["browser.service.browser_observe"]
    assert error.retryable is False
    assert "Do not invent" in error.message


def test_browser_financial_refusal_is_a_hard_policy_not_a_site_approval():
    request = _request("browser_service.open")
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="financial_policy_denied"))
    ).invoke(request, control=_control(request))
    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "financial_hard_policy"
    assert error.details["suggested_actions"] == ["browser.service.choose_nonfinancial_destination"]
    assert error.retryable is False
    assert "cannot override" in error.message


def test_browser_mode_refusal_keeps_host_evidence_and_does_not_request_site_authorization():
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(response={
            "outcome": {
                "status": "failed",
                "error": {
                    "code": "browser_service.tool_user_authorization_required",
                    "message_key": "error.browser_service.tool_user_authorization_required",
                    "retryability": "manual",
                    "safe_params": {"scope": "personal"},
                },
            },
        })
    ).invoke(request, control=_control(request))

    error = response.result.error
    assert error is not None
    assert error.details["authorization_layer"] == "personal_browser_availability"
    assert error.details["host_safe_params"] == {"scope": "personal"}
    assert error.details["suggested_actions"] == ["browser.service.personal_browser_settings"]


def test_browser_typed_outcome_unknown_preserves_receipt_ownership():
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(response=_browser_response(disposition="outcome_unknown"))
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == "outcome_unknown"
    assert result.disposition == "outcome_unknown"
    assert result.executed is None
    assert result.effect is None
    assert result.effect_ref is None
    assert result.outcome_known is False
    assert result.receipt_ref == "browser-receipt-transport-test"
    assert result.responsibility_receipt_ref == result.receipt_ref
    assert result.measurement_responsibility_receipt_ref == result.receipt_ref
    assert result.cumulative_usage.unknown_dimensions()
    assert result.retryable is True
    assert result.retry_after_unix_ms == result.completed_at_unix_ms + 1_000
    assert result.error is not None
    assert result.error.code == "browser_service.outcome_unknown"
    assert result.error.cause_ref == result.receipt_ref


def test_browser_outer_failure_preserves_its_terminal_error_code():
    request = _request()
    response = SidecarBrowserServiceTransport(
        _Gateway(
            response={
                "outcome": {
                    "status": "failed",
                    "error": {
                        "code": "browser_service.operation_in_progress",
                        "message_key": "error.browser_service.operation_in_progress",
                        "retryability": "automatic",
                    },
                }
            }
        )
    ).invoke(request, control=_control(request))

    assert response is not None
    result = response.result
    assert result.status == "failed"
    assert result.disposition == "browser_operation_failed"
    assert result.executed is True
    assert result.effect is False
    assert result.outcome_known is True
    assert result.retryable is True
    assert result.retry_after_unix_ms == result.completed_at_unix_ms + 1_000
    assert result.error is not None
    assert result.error.code == "browser_service.operation_in_progress"
    assert result.error.message == "error.browser_service.operation_in_progress"


@pytest.mark.parametrize(
    "response",
    (
        _browser_response(disposition="succeeded", outcome_known=False),
        {
            "outcome": {
                "status": "succeeded",
                "data": {
                    "context": {
                        "disposition": "site_policy_denied",
                        "outcome_known": True,
                    }
                },
            }
        },
    ),
)
def test_browser_typed_domain_context_rejects_malformed_outcomes(response):
    request = _request()

    with pytest.raises(GenericPackageHostError, match="result context is invalid"):
        SidecarBrowserServiceTransport(_Gateway(response=response)).invoke(
            request,
            control=_control(request),
        )
