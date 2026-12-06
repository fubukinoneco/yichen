"""File-backed tool package resolver for module-owned package manifests."""

from __future__ import annotations

import json
import secrets
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Protocol

from .providers import ProviderExecutionError
from .sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from .tool_package import (
    MAX_PACKAGE_MANIFEST_BYTES,
    ToolPackageManifest,
    ToolPackageRef,
)

LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION = "llm.workbench.tool_packages.call"
_IDEMPOTENT_REPLAY_HANDLER_PREFIXES = ("resource.stage1.", "resource.stage3.")


@dataclass(frozen=True, slots=True)
class _HostToolBinding:
    parent_request_id: str
    protected_context: dict[str, Any]
    exposure_scopes: tuple[str, ...]


class HostToolPackageGateway:
    """Generic host callback gateway for any module tool package.

    The Workbench never interprets ``handler_ref`` or the protected context.
    It forwards the validated model arguments to the host, which routes the
    call to the module handler bound for this run.
    """

    def __init__(self, host_gateway: SidecarHostGateway) -> None:
        self._host_gateway = host_gateway
        self._bindings: dict[str, _HostToolBinding] = {}
        self._lock = threading.RLock()

    def bind_run_if_absent(
        self,
        *,
        job_id: str,
        parent_request_id: str,
        protected_context: dict[str, Any],
        exposure_scopes: tuple[str, ...],
    ) -> bool:
        binding = _HostToolBinding(
            parent_request_id=parent_request_id,
            protected_context=dict(protected_context),
            exposure_scopes=tuple(exposure_scopes),
        )
        with self._lock:
            if job_id in self._bindings:
                return False
            self._bindings[job_id] = binding
            return True

    def release_run(self, job_id: str) -> None:
        with self._lock:
            self._bindings.pop(job_id, None)

    def clear(self) -> None:
        with self._lock:
            self._bindings.clear()

    def is_available(self, job_id: str) -> bool:
        with self._lock:
            return job_id in self._bindings

    def active_exposure_scopes(self, job_id: str) -> tuple[str, ...]:
        with self._lock:
            binding = self._bindings.get(job_id)
        return binding.exposure_scopes if binding is not None else ()

    def _binding_for_job(self, job_id: str) -> _HostToolBinding:
        with self._lock:
            binding = self._bindings.get(job_id)
        if binding is None:
            raise ProviderExecutionError(
                "llm.tool_package_host_unavailable",
                "the package tool host route is unavailable for this run",
                retryable=True,
            )
        return binding

    @staticmethod
    def _request_payload(
        *,
        binding: _HostToolBinding,
        handler_ref: str,
        arguments: Any,
        timeout_ms: int,
    ) -> dict[str, Any]:
        return {
            "handler_ref": handler_ref,
            "arguments": arguments,
            "protected_context": binding.protected_context,
            "execution_authority": {
                "authority_id": f"tool-{secrets.token_hex(16)}",
                "expires_at_unix_ms": int(time.time() * 1_000) + timeout_ms,
            },
        }

    def _request_once(
        self,
        *,
        binding: _HostToolBinding,
        request_payload: dict[str, Any],
        timeout_seconds: float,
    ) -> dict[str, Any]:
        """Send one protected host callback without retrying it."""

        try:
            response = self._host_gateway.request(
                parent_request_id=binding.parent_request_id,
                operation=LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION,
                payload=request_payload,
                timeout_seconds=timeout_seconds,
            )
        except SidecarHostGatewayError as error:
            if error.code == "sidecar.host_request_timed_out":
                code = "llm.tool_package_host_timeout"
            elif error.code in {
                "sidecar.host_gateway_closed",
                "sidecar.host_gateway_unavailable",
            }:
                code = "llm.tool_package_host_unavailable"
            else:
                code = "llm.tool_package_host_failed"
            raise ProviderExecutionError(
                code,
                f"the package tool host call failed: {error.code}",
                retryable=code != "llm.tool_package_host_failed",
                detail=error.code,
            ) from error
        if not isinstance(response, dict):
            raise ProviderExecutionError(
                "llm.tool_package_host_response_invalid",
                "the package tool host returned an invalid result",
            )
        return response

    def execute_package_tool_once(
        self,
        *,
        job_id: str,
        handler_ref: str,
        arguments: Any,
        timeout_ms: int,
    ) -> dict[str, Any]:
        """Dispatch exactly once for a durable v2 attempt authority."""

        binding = self._binding_for_job(job_id)
        deadline_at_monotonic = time.monotonic() + (timeout_ms / 1_000.0)
        remaining_seconds = deadline_at_monotonic - time.monotonic()
        if remaining_seconds <= 0:
            raise ProviderExecutionError(
                "llm.tool_package_host_timeout",
                "the package tool host call exceeded its execution authority",
                retryable=True,
            )
        return self._request_once(
            binding=binding,
            request_payload=self._request_payload(
                binding=binding,
                handler_ref=handler_ref,
                arguments=arguments,
                timeout_ms=timeout_ms,
            ),
            timeout_seconds=remaining_seconds,
        )

    def execute_package_tool(
        self,
        *,
        job_id: str,
        handler_ref: str,
        arguments: Any,
        timeout_ms: int,
    ) -> dict[str, Any]:
        binding = self._binding_for_job(job_id)
        deadline_at_monotonic = time.monotonic() + (timeout_ms / 1_000.0)
        request_payload = self._request_payload(
            binding=binding,
            handler_ref=handler_ref,
            arguments=arguments,
            timeout_ms=timeout_ms,
        )
        max_attempts = (
            2
            if handler_ref.startswith(_IDEMPOTENT_REPLAY_HANDLER_PREFIXES)
            else 1
        )
        response: Any = None
        for attempt in range(max_attempts):
            remaining_seconds = deadline_at_monotonic - time.monotonic()
            if remaining_seconds <= 0:
                raise ProviderExecutionError(
                    "llm.tool_package_host_timeout",
                    "the package tool host call exceeded its execution authority",
                    retryable=True,
                )
            try:
                response = self._request_once(
                    binding=binding,
                    request_payload=request_payload,
                    timeout_seconds=remaining_seconds,
                )
                break
            except ProviderExecutionError as error:
                replayable_transport_failure = error.detail in {
                    "sidecar.host_request_timed_out",
                    "sidecar.host_gateway_unavailable",
                }
                if replayable_transport_failure and attempt + 1 < max_attempts:
                    # Stage 1 derives the host idempotency key from this exact
                    # request. Other packages are not replayed without an
                    # equivalent contract declaration.
                    continue
                raise error
        return response


class ToolPackageResolver(Protocol):
    def resolve_tool_packages(
        self,
        refs: tuple[ToolPackageRef, ...],
    ) -> tuple[ToolPackageManifest, ...]: ...


class FileToolPackageResolver:
    """Resolves manifests from a module-owned directory.

    Only files already present under ``tool_package_root`` are considered.
    Callers never supply paths or URLs, only logical package references.
    """

    def __init__(self, tool_package_root: str | Path) -> None:
        self.tool_package_root = Path(tool_package_root).resolve()

    def resolve_tool_packages(
        self,
        refs: tuple[ToolPackageRef, ...],
    ) -> tuple[ToolPackageManifest, ...]:
        manifests: list[ToolPackageManifest] = []
        seen: set[str] = set()
        for ref in refs:
            if ref.package_id in seen:
                raise ValueError(
                    f"tool package reference is duplicated: {ref.package_id}"
                )
            seen.add(ref.package_id)
            manifest = self._load_manifest(ref)
            if manifest.package_id != ref.package_id:
                raise ValueError("tool package manifest ID does not match its reference")
            if manifest.package_version != ref.package_version:
                raise ValueError(
                    "tool package manifest version does not match its reference"
                )
            if manifest.package_digest != ref.package_digest:
                raise ValueError(
                    "tool package manifest digest does not match its reference"
                )
            manifests.append(manifest)
        return tuple(manifests)

    def _load_manifest(self, ref: ToolPackageRef) -> ToolPackageManifest:
        package_root = self.tool_package_root / ref.package_id
        legacy_path = package_root / "versions" / str(ref.package_version) / "manifest.json"
        if legacy_path.is_file():
            legacy = self._load_manifest_path(legacy_path, ref.package_id)
            if _manifest_matches_ref(legacy, ref):
                return legacy
            raise ValueError("tool package manifest does not match its frozen reference")

        current = self._load_manifest_path(package_root / "manifest.json", ref.package_id)
        if _manifest_matches_ref(current, ref):
            return current
        raise ValueError("tool package manifest does not match its frozen reference")

    @staticmethod
    def _load_manifest_path(
        manifest_path: Path,
        package_id: str,
    ) -> ToolPackageManifest:
        try:
            encoded = manifest_path.read_bytes()
        except OSError as error:
            raise ValueError(
                f"tool package is not registered in the framework component table: "
                f"{package_id}"
            ) from error
        if len(encoded) > MAX_PACKAGE_MANIFEST_BYTES:
            raise ValueError("tool package manifest exceeds the byte budget")
        try:
            payload = json.loads(encoded.decode("utf-8"))
            return ToolPackageManifest.model_validate(payload)
        except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
            raise ValueError("tool package manifest is invalid") from error


def _manifest_matches_ref(
    manifest: ToolPackageManifest,
    ref: ToolPackageRef,
) -> bool:
    return (
        manifest.package_id == ref.package_id
        and manifest.package_version == ref.package_version
        and manifest.package_digest == ref.package_digest
    )


def v2_host_protocol_gaps(host: object) -> tuple[str, ...]:
    """Expose the v2 fail-closed readiness check without changing v1 routing."""

    from .v2.tools.package_adapter import package_host_v2_protocol_gaps

    return package_host_v2_protocol_gaps(host)
