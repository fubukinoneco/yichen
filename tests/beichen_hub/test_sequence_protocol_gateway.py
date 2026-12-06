from __future__ import annotations

import hashlib
import time

from core.beichen_hub.contracts import (
    AbilityProtocol,
    ProtocolBinding,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
)
from core.beichen_hub.sequence_protocol import (
    AbilityProtocolRegistry,
    ProtocolRuntime,
    SQLiteProtocolInvocationJournal,
    StaticAbilityProtocolProvider,
    TrustedScriptHandler,
    TrustedScriptManifest,
)


def _script_protocol(module_name: str, *, timeout_seconds: float = 1.0):
    return AbilityProtocol(
        protocol_id=f"test.{module_name}",
        protocol_name="Script owner gateway",
        description="Sequence SCRIPT gateway contract test.",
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
                metadata={"timeout_seconds": timeout_seconds},
            ),
            ProtocolNode(
                node_id="route",
                node_type=ProtocolNodeType.CONDITION,
                title="Route",
            ),
            ProtocolNode(
                node_id="text",
                node_type=ProtocolNodeType.OUTPUT,
                title="Text",
            ),
            ProtocolNode(
                node_id="browser",
                node_type=ProtocolNodeType.OUTPUT,
                title="Browser",
            ),
        ],
        bindings=[
            ProtocolBinding(from_node="script", to_node="route"),
            ProtocolBinding(
                from_node="route",
                to_node="text",
                label="text_ok",
            ),
            ProtocolBinding(
                from_node="route",
                to_node="browser",
                label="browser",
                is_default=True,
            ),
        ],
    )


def _runtime(protocol, manifest, *, journal=None, require_parent=False):
    registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),)
    )
    registry.start()
    runtime = ProtocolRuntime(
        registry=registry,
        trusted_script_manifest=manifest,
        invocation_journal=journal,
        require_script_parent_operation=require_parent,
    )
    runtime.start()
    return runtime


def _manifest(protocol, module_name, source):
    return TrustedScriptManifest(
        (
            TrustedScriptHandler(
                protocol_id=protocol.protocol_id,
                node_id="script",
                module_name=module_name,
                source_path=source.resolve(),
                source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
                interface_ref_id=module_name,
            ),
        )
    )


def test_business_failure_result_remains_condition_input(tmp_path, monkeypatch) -> None:
    module_name = "sequence_business_branch"
    source = tmp_path / f"{module_name}.py"
    source.write_text(
        "def run(**_):\n"
        "    return {'success': False, 'route': 'browser', 'error': 'fallback'}\n",
        encoding="utf-8",
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    protocol = _script_protocol(module_name)

    result = _runtime(protocol, _manifest(protocol, module_name, source)).run(
        protocol.protocol_id
    )

    assert result.status == "completed"
    assert result.completed_node_id == "browser"
    script_step = next(step for step in result.steps if step.node_id == "script")
    assert script_step.child_receipt is not None
    assert script_step.child_receipt["status"] == "succeeded"


def test_production_script_gateway_requires_parent_operation(tmp_path, monkeypatch) -> None:
    module_name = "sequence_parent_required"
    source = tmp_path / f"{module_name}.py"
    source.write_text("def run(**_):\n    return {'success': True}\n", encoding="utf-8")
    monkeypatch.syspath_prepend(str(tmp_path))
    protocol = _script_protocol(module_name)

    result = _runtime(
        protocol,
        _manifest(protocol, module_name, source),
        require_parent=True,
    ).run(protocol.protocol_id)

    assert result.status == "blocked"
    assert result.reason_code == "script_parent_operation_binding_missing"


def test_script_timeout_records_late_reconciliation(tmp_path, monkeypatch) -> None:
    module_name = "sequence_late_result"
    source = tmp_path / f"{module_name}.py"
    source.write_text(
        "import time\n"
        "def run(**_):\n"
        "    time.sleep(0.15)\n"
        "    return {'success': True, 'value': 1}\n",
        encoding="utf-8",
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    protocol = _script_protocol(module_name, timeout_seconds=0.05)
    journal = SQLiteProtocolInvocationJournal(tmp_path / "journal.sqlite3")

    result = _runtime(
        protocol,
        _manifest(protocol, module_name, source),
        journal=journal,
    ).run(protocol.protocol_id)
    assert result.status == "uncertain"

    time.sleep(0.2)
    record = journal.read(str(result.invocation_id))
    assert record is not None
    assert "child_late_completed" in record["node_receipts_json"]
