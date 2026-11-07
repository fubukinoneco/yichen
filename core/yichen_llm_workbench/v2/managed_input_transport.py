from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from dataclasses import dataclass

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from .contracts import canonical_json_bytes
from .provider_media import (
    ProviderInputMaterializationError,
    ProviderInputResolveReceipt,
    ProviderInputResolveRequest,
)


BEICHEN_INPUT_HOST_ROUTE = "llm-workbench-beichen-input"
BEICHEN_INPUT_HOST_OPERATION = "llm.workbench.beichen_input.resolve"
COMPONENT_INPUT_HOST_ROUTE = "llm-workbench-component-input"
COMPONENT_INPUT_HOST_OPERATION = "llm.workbench.component_input.resolve"


@dataclass(frozen=True, slots=True)
class ManagedInputHostBinding:
    parent_request_id: str
    operation: str
    public_execution_ref: str
    trusted_payload: Mapping[str, object]


class SidecarManagedInputResolver:
    """Resolves host-owned Task inputs through their trusted caller authority."""

    def __init__(
        self,
        gateway: SidecarHostGateway,
        *,
        execution_binding: Callable[[str], ManagedInputHostBinding],
    ) -> None:
        if not callable(getattr(gateway, "request", None)) or not callable(
            execution_binding
        ):
            raise TypeError("managed input resolver dependencies are invalid")
        self._gateway = gateway
        self._execution_binding = execution_binding
        self._public_executions: dict[str, str] = {}
        self._terminal_reports: dict[str, str] = {}
        self._lock = threading.Lock()

    def resolve(
        self,
        request: ProviderInputResolveRequest,
    ) -> ProviderInputResolveReceipt:
        if type(request) is not ProviderInputResolveRequest:
            raise ProviderInputMaterializationError(
                "managed input resolution requires an exact request"
            )
        try:
            binding = self._execution_binding(request.execution_id)
            if (
                type(binding) is not ManagedInputHostBinding
                or not binding.parent_request_id
                or not binding.operation
                or not binding.public_execution_ref
                or not isinstance(binding.trusted_payload, Mapping)
                or "public_execution_ref" in binding.trusted_payload
            ):
                raise TypeError("managed input host binding is invalid")
            with self._lock:
                previous = self._public_executions.setdefault(
                    binding.public_execution_ref, request.execution_id
                )
                if previous != request.execution_id:
                    raise ProviderInputMaterializationError(
                        "managed public execution binding changed"
                    )
            payload = self._gateway.request(
                parent_request_id=binding.parent_request_id,
                operation=binding.operation,
                payload={
                    **request.model_dump(mode="json"),
                    "public_execution_ref": binding.public_execution_ref,
                    **binding.trusted_payload,
                },
            )
        except (SidecarHostGatewayError, TypeError, ValueError) as error:
            raise ProviderInputMaterializationError(
                "managed input host resolution failed"
            ) from error
        if not isinstance(payload, Mapping) or set(payload) != {
            "public_ref",
            "kind",
            "media_type",
            "size_bytes",
            "sha256",
            "display_name",
            "source_path",
        }:
            raise ProviderInputMaterializationError(
                "managed input host returned an invalid receipt"
            )
        try:
            return ProviderInputResolveReceipt.model_validate_json(
                canonical_json_bytes(payload)
            )
        except (TypeError, ValueError) as error:
            raise ProviderInputMaterializationError(
                "managed input host returned an invalid receipt"
            ) from error

    def observe_terminal_report(
        self,
        *,
        report_ref: str,
        public_execution_ref: str,
    ) -> None:
        with self._lock:
            execution_id = self._public_executions.get(public_execution_ref)
            if execution_id is None:
                return
            previous = self._terminal_reports.setdefault(report_ref, execution_id)
            if previous != execution_id:
                raise ProviderInputMaterializationError(
                    "managed terminal report binding changed"
                )

    def execution_for_report(self, report_ref: str) -> str | None:
        with self._lock:
            return self._terminal_reports.get(report_ref)

    def released_report(self, report_ref: str) -> None:
        with self._lock:
            execution_id = self._terminal_reports.pop(report_ref, None)
            if execution_id is None:
                return
            stale_refs = tuple(
                public_ref
                for public_ref, internal_ref in self._public_executions.items()
                if internal_ref == execution_id
            )
            for public_ref in stale_refs:
                self._public_executions.pop(public_ref, None)


__all__ = [
    "BEICHEN_INPUT_HOST_OPERATION",
    "BEICHEN_INPUT_HOST_ROUTE",
    "COMPONENT_INPUT_HOST_OPERATION",
    "COMPONENT_INPUT_HOST_ROUTE",
    "ManagedInputHostBinding",
    "SidecarManagedInputResolver",
]
