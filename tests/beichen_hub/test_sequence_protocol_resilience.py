from __future__ import annotations

import hashlib
import time
import urllib.error
from pathlib import Path

from core.beichen_hub.contracts import (
    AbilityProtocol,
    ProtocolDisclosure,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
)
from core.beichen_hub.sequence_protocol import (
    AbilityProtocolRegistry,
    ProtocolRuntime,
    StandardProtocolFileProvider,
    StaticAbilityProtocolProvider,
    TrustedScriptHandler,
    TrustedScriptManifest,
)
from core.beichen_hub.sequence_protocol.runtime import (
    verify_packaged_script_modules,
)
from core.beichen_hub.sequence_protocol.sd_image_generation import backend_detect


def _runtime(
    protocol: AbilityProtocol,
    *,
    trusted_scripts: TrustedScriptManifest | None = None,
) -> ProtocolRuntime:
    registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),)
    )
    registry.start()
    runtime = ProtocolRuntime(
        registry=registry,
        trusted_script_manifest=trusted_scripts,
    )
    runtime.start()
    return runtime


def test_packaged_sd_script_resolves_by_module_away_from_project_cwd(
    tmp_path,
    monkeypatch,
) -> None:
    protocol_root = (
        Path(__file__).resolve().parents[2]
        / "core"
        / "beichen_hub"
        / "sequence_protocol"
    )
    protocol = next(
        item
        for item in StandardProtocolFileProvider(protocol_root).load()
        if item.protocol_id == "sd_image_generation.generate"
    )
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(
        backend_detect,
        "run",
        lambda **_: {
            "success": False,
            "backend": "none",
            "healthy": False,
            "url": "",
            "error": "No configured SD backend is reachable.",
            "error_code": "sd_backend_unavailable",
            "details": {},
        },
    )

    result = _runtime(protocol).run(protocol.protocol_id)

    assert result.status == "completed"
    assert result.protocol_id == protocol.protocol_id
    assert result.reason_code == "protocol_completed"
    assert result.steps[-1].node_id == "final_output"
    detect_step = next(step for step in result.steps if step.node_id == "detect_backend")
    assert "sd_backend_unavailable" in detect_step.message
    assert "script_not_found" not in result.model_dump_json()


def test_every_standard_script_node_is_importable_away_from_project_cwd(
    tmp_path,
    monkeypatch,
) -> None:
    protocol_root = (
        Path(__file__).resolve().parents[2]
        / "core"
        / "beichen_hub"
        / "sequence_protocol"
    )
    protocols = StandardProtocolFileProvider(protocol_root).load()
    monkeypatch.chdir(tmp_path)

    summary = verify_packaged_script_modules(protocols)

    assert summary["protocols"] >= 1
    assert summary["script_nodes"] >= 1
    assert summary["script_modules"] >= 1


def test_unpublished_script_module_is_blocked_without_import() -> None:
    module_name = "beichen_test_unpublished_sequence_script"
    protocol = AbilityProtocol(
        protocol_id="test.unpublished_script",
        protocol_name="Unpublished script",
        description="Publication gate test",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="script",
        nodes=[
            ProtocolNode(
                node_id="script",
                node_type=ProtocolNodeType.SCRIPT,
                title="Script",
                interface_ref=ProtocolInterfaceRef(
                    kind=ProtocolInterfaceKind.SCRIPT,
                    ref_id=module_name,
                ),
            )
        ],
    )

    result = _runtime(
        protocol,
        trusted_scripts=TrustedScriptManifest(),
    ).run(protocol.protocol_id)

    assert result.status == "blocked"
    assert result.reason_code == "script_handler_not_published"


def test_trusted_script_node_timeout_returns_structured_failure(
    tmp_path,
    monkeypatch,
) -> None:
    module_name = "beichen_test_slow_sequence_script"
    source = tmp_path / f"{module_name}.py"
    source.write_text(
        "import time\n"
        "def run(**_):\n"
        "    time.sleep(1.0)\n"
        "    return {'success': True}\n",
        encoding="utf-8",
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    protocol = AbilityProtocol(
        protocol_id="test.slow_script",
        protocol_name="Slow script",
        description="Timeout test",
        disclosure=ProtocolDisclosure.CORE,
        entry_node="slow",
        nodes=[
            ProtocolNode(
                node_id="slow",
                node_type=ProtocolNodeType.SCRIPT,
                title="Slow",
                interface_ref=ProtocolInterfaceRef(
                    kind=ProtocolInterfaceKind.SCRIPT,
                    ref_id=module_name,
                ),
                metadata={"timeout_seconds": 0.1},
            )
        ],
    )
    manifest = TrustedScriptManifest(
        (
            TrustedScriptHandler(
                protocol_id=protocol.protocol_id,
                node_id="slow",
                module_name=module_name,
                source_path=source.resolve(),
                source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            ),
        )
    )
    started = time.monotonic()

    result = _runtime(protocol, trusted_scripts=manifest).run(protocol.protocol_id)

    assert time.monotonic() - started < 0.5
    assert result.status == "uncertain"
    assert result.reason_code == "script_effect_unknown_after_timeout"
    assert result.steps[-1].outcome == "uncertain"
    assert result.blocked_node_id == "slow"


def test_webui_404_reports_api_configuration_instead_of_missing_script(
    monkeypatch,
) -> None:
    def unavailable_api(*_, **__):
        raise urllib.error.HTTPError(
            "http://127.0.0.1:7860/sdapi/v1/sd-models",
            404,
            "Not Found",
            {},
            None,
        )

    monkeypatch.setattr(backend_detect.urllib.request, "urlopen", unavailable_api)

    result = backend_detect.detect_backend(timeout_seconds=0.1)

    assert result["success"] is False
    assert result["error_code"] == "sd_backend_unavailable"
    assert "--api" in result["error"]
    assert "script" not in result["error"].lower()
