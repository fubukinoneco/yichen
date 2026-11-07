from __future__ import annotations

from pathlib import Path

from core.yichen_llm_workbench.contracts import AssetKind
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.managed_input_transport import (
    BEICHEN_INPUT_HOST_OPERATION,
    BEICHEN_INPUT_HOST_ROUTE,
    COMPONENT_INPUT_HOST_OPERATION,
    COMPONENT_INPUT_HOST_ROUTE,
    ManagedInputHostBinding,
    SidecarManagedInputResolver,
)
from core.yichen_llm_workbench.v2.provider_media import ProviderInputResolveRequest


class _Gateway:
    request = SidecarHostGateway.request

    def __init__(self, source: Path) -> None:
        self.source = source
        self.last: dict[str, object] | None = None

    def request(self, **values):  # noqa: F811 - exercise the protocol override
        self.last = values
        payload = values["payload"]
        return {
            "public_ref": payload["public_ref"],
            "kind": payload["expected_kind"],
            "media_type": payload["expected_media_type"],
            "size_bytes": payload["expected_size_bytes"],
            "sha256": payload["expected_sha256"],
            "display_name": "input.png",
            "source_path": str(self.source),
        }


def _request() -> ProviderInputResolveRequest:
    return ProviderInputResolveRequest(
        execution_id="execution-1",
        public_ref="asset:managed-test-01",
        expected_kind=AssetKind.IMAGE,
        expected_media_type="image/png",
        expected_size_bytes=5,
        expected_sha256="a" * 64,
        expected_display_name=None,
    )


def test_beichen_resolution_adds_only_its_trusted_binding(tmp_path: Path) -> None:
    source = tmp_path / "input.png"
    source.write_bytes(b"image")
    gateway = _Gateway(source)
    resolver = SidecarManagedInputResolver(
        gateway,  # type: ignore[arg-type]
        execution_binding=lambda execution_id: ManagedInputHostBinding(
            parent_request_id=BEICHEN_INPUT_HOST_ROUTE,
            operation=BEICHEN_INPUT_HOST_OPERATION,
            public_execution_ref=f"task:{execution_id}",
            trusted_payload={
                "external_task_ref": (
                    "beichen-task:call_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                )
            },
        ),
    )
    request = _request()

    receipt = resolver.resolve(request)

    assert receipt.source_path == str(source)
    assert gateway.last is not None
    assert gateway.last["parent_request_id"] == BEICHEN_INPUT_HOST_ROUTE
    assert gateway.last["operation"] == BEICHEN_INPUT_HOST_OPERATION
    assert gateway.last["payload"] == {
        **request.model_dump(mode="json"),
        "public_execution_ref": "task:execution-1",
        "external_task_ref": "beichen-task:call_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    }
    resolver.observe_terminal_report(
        report_ref="report:test",
        public_execution_ref="task:execution-1",
    )
    assert resolver.execution_for_report("report:test") == "execution-1"
    resolver.released_report("report:test")
    assert resolver.execution_for_report("report:test") is None


def test_component_resolution_uses_its_separate_trusted_route(tmp_path: Path) -> None:
    source = tmp_path / "input.png"
    source.write_bytes(b"image")
    gateway = _Gateway(source)
    resolver = SidecarManagedInputResolver(
        gateway,  # type: ignore[arg-type]
        execution_binding=lambda execution_id: ManagedInputHostBinding(
            parent_request_id=COMPONENT_INPUT_HOST_ROUTE,
            operation=COMPONENT_INPUT_HOST_OPERATION,
            public_execution_ref=f"task:{execution_id}",
            trusted_payload={},
        ),
    )
    request = _request()

    resolver.resolve(request)

    assert gateway.last is not None
    assert gateway.last["parent_request_id"] == COMPONENT_INPUT_HOST_ROUTE
    assert gateway.last["operation"] == COMPONENT_INPUT_HOST_OPERATION
    assert gateway.last["payload"] == {
        **request.model_dump(mode="json"),
        "public_execution_ref": "task:execution-1",
    }
