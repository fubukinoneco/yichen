from __future__ import annotations

import builtins
import hashlib
import json
import shutil
import sys
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar import (
    SIDECAR_BOOTSTRAP_PROTOCOL,
    SidecarBootstrapError,
    SidecarRoots,
    _verify_runtime_dependencies,
    health_check,
    main,
)
from core.beichen_hub.sidecar_protocol import SIDECAR_SESSION_TOKEN_ENV
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    NotebookIncrementalBackupService,
    NotebookIncrementalRestoreService,
    SQLiteNotebookV3Repository,
)

from .test_sidecar_protocol import TOKEN, decode, encode, hello, request, shutdown


PROJECT_ROOT = Path(__file__).resolve().parents[2]
PACKAGE_VERSION = json.loads((PROJECT_ROOT / "package.json").read_text(encoding="utf-8"))["version"]


def copy_resource_fixture(target: Path) -> Path:
    for relative in (
        Path("core/beichen_hub/config"),
        Path("core/beichen_hub/state_store/config"),
        Path("core/beichen_hub/xingshi_graph/config"),
        Path("core/llm_core/config"),
    ):
        shutil.copytree(PROJECT_ROOT / relative, target / relative)
    return target


def test_health_check_uses_separate_explicit_roots(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    resource_root = copy_resource_fixture(tmp_path / "resources")
    roots = SidecarRoots.resolve(str(data_root), str(resource_root))

    result = health_check(roots)

    assert result == {
        "protocol": SIDECAR_BOOTSTRAP_PROTOCOL,
        "status": "ready",
        "version": PACKAGE_VERSION,
    }
    assert data_root.is_dir()
    assert list(data_root.iterdir()) == []


def test_relative_and_overlapping_roots_are_rejected(tmp_path: Path) -> None:
    with pytest.raises(SidecarBootstrapError) as relative:
        SidecarRoots.resolve("relative", str(PROJECT_ROOT))
    assert relative.value.code == "sidecar.data_root_invalid"

    with pytest.raises(SidecarBootstrapError) as overlapping:
        SidecarRoots.resolve(str(tmp_path), str(tmp_path / "resources"))
    assert overlapping.value.code == "sidecar.root_overlap"


def test_cli_health_result_is_one_bounded_json_line(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    resource_root = copy_resource_fixture(tmp_path / "resources")
    exit_code = main(
        [
            "--health-check",
            "--data-root",
            str(tmp_path / "data"),
            "--resource-root",
            str(resource_root),
        ]
    )

    captured = capsys.readouterr()
    assert exit_code == 0
    assert captured.err == ""
    assert len(captured.out.encode("utf-8")) < 256
    assert json.loads(captured.out) == {
        "protocol": SIDECAR_BOOTSTRAP_PROTOCOL,
        "status": "ready",
        "version": PACKAGE_VERSION,
    }


@pytest.mark.parametrize("worker_mode", ["normal", "repair"])
def test_supervised_cli_builds_real_reserved_routes_before_hello(
    tmp_path: Path, worker_mode: str, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    data_root = tmp_path / "data"
    resource_root = copy_resource_fixture(tmp_path / "resources")
    operation = "host.beichen.sequence.repository_delivery"
    request_id = "native-sequence-archive-before-grant"
    supplied = encode(
        hello(), request("core-health", operation="system.health"),
        request("untrusted-archive-request", operation=operation),
        request(request_id, operation=operation), shutdown(),
    )
    output = BytesIO()
    arguments = [
        "--supervised-stdio", "--worker-mode", worker_mode,
        "--data-root", str(data_root), "--resource-root", str(resource_root),
    ]
    if worker_mode == "repair":
        arguments.extend(("--incident-id", "fixture-repair-incident"))

    with monkeypatch.context() as patch:
        patch.setenv(SIDECAR_SESSION_TOKEN_ENV, TOKEN)
        patch.setattr(sys, "stdin", SimpleNamespace(buffer=supplied))
        patch.setattr(sys, "stdout", SimpleNamespace(buffer=output))
        status = main(arguments)

    assert (status, capsys.readouterr().err) == (0, "")
    accepted, *responses = decode(output)
    assert accepted["type"] == "hello_accepted"
    by_id = {item["request_id"]: item for item in responses}
    health = by_id["core-health"]["payload"]
    assert (health["runtime_state"], health["worker_mode"], health["effects_gate_state"]) == (
        "awaiting_data", worker_mode, "closed",
    )
    repository = by_id[request_id]
    assert repository["type"] == "failure"
    assert repository["code"] == (
        "beichen.sequence.repository_unavailable" if worker_mode == "normal" else "beichen.initializing"
    )
    assert by_id["untrusted-archive-request"]["code"] == (
        "beichen.sequence.repository_request_invalid" if worker_mode == "normal" else "beichen.initializing"
    )
    assert not data_root.exists()


@pytest.mark.parametrize("prior", ["none", "canonical_intent", "legacy_intent", "canonical_receipt", "legacy_receipt"])
def test_cli_restores_notebook_offline_with_external_chain_and_postgres_receipt(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    prior: str,
) -> None:
    data_root = tmp_path / "data"
    resource_root = copy_resource_fixture(tmp_path / "resources")
    workspace_id = "workspace-offline-restore"
    workspace_digest = hashlib.sha256(workspace_id.encode("utf-8")).hexdigest()[:24]
    backup_root = data_root / "backups" / "xingshi_notebook_v3" / workspace_digest
    xingshi_data = data_root / "runtime_state" / "beichen_hub" / "xingshi_graph"
    repository = SQLiteNotebookV3Repository(xingshi_data / "notebook.sqlite3")
    repository.start()
    repository.set_active_note(
        "temporary_memo",
        content="trusted notebook value",
        expected_revision=0,
        modified_by="beichen",
    )
    backup = NotebookIncrementalBackupService(
        repository,
        backup_root,
        target_id=f"notebook_monthly_{workspace_digest}",
    ).run()
    repository.set_active_note(
        "temporary_memo",
        content="value written after the trusted backup",
        expected_revision=1,
        modified_by="beichen",
    )
    repository.stop()

    arguments = [
        "--restore-xingshi-notebook",
        "--data-root",
        str(data_root),
        "--resource-root",
        str(resource_root),
        "--xingshi-notebook-workspace-id",
        workspace_id,
        "--xingshi-notebook-restore-id",
        "restore-notebook-1",
        "--xingshi-notebook-restore-mode",
        "replace",
        "--xingshi-notebook-expected-chain-sha256",
        backup["chain_sha256"],
        "--xingshi-postgres-restore-receipt-sha256",
        "c" * 64 if prior.startswith("legacy_") else "b" * 64,
    ]
    expected_hash = arguments[-1]
    intent_path = backup_root / "restore_operation_intents" / "restore-notebook-1.json"
    saved_intent = None
    saved_receipt = None
    if prior.endswith("_intent"):
        def interrupted(*args, **kwargs):
            raise OSError("simulated interruption after intent")

        with monkeypatch.context() as fault:
            fault.setattr(NotebookIncrementalRestoreService, "restore", interrupted)
            assert main(arguments) != 0
        capsys.readouterr()
        saved_intent = intent_path.read_bytes()
    elif prior.endswith("_receipt"):
        assert main(arguments) == 0
        saved_receipt = json.loads(capsys.readouterr().out)
        saved_intent = intent_path.read_bytes()

    retry = [*arguments[:-1], "b" * 64, "--xingshi-legacy-postgres-restore-receipt-sha256", "c" * 64]
    assert main(retry) == 0
    first = json.loads(capsys.readouterr().out)
    assert first["verified"] is True
    assert first["status"] == "completed"
    assert first["expected_chain_sha256"] == backup["chain_sha256"]
    assert first["postgres_restore_receipt_sha256"] == expected_hash
    assert first["notebook_restore_receipt"]["chain_sha256"] == backup[
        "chain_sha256"
    ]

    if saved_receipt is not None:
        assert first == saved_receipt
    if saved_intent is not None:
        assert intent_path.read_bytes() == saved_intent
    assert main(retry) == 0
    duplicate = json.loads(capsys.readouterr().out)
    assert duplicate == first

    if prior.startswith("legacy_"):
        altered = json.loads(intent_path.read_bytes())
        altered["target_path_sha256"] = "e" * 64
        intent_path.write_text(json.dumps(altered), encoding="utf-8")
        assert main(retry) != 0
        capsys.readouterr()

    repository.start()
    try:
        notes = {item.field_key: item for item in repository.read_active_notes()}
        assert notes["temporary_memo"].content == "trusted notebook value"
    finally:
        repository.stop()


def test_cli_failures_do_not_disclose_local_paths(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    missing = tmp_path / "missing-resources"
    exit_code = main(
        [
            "--health-check",
            "--data-root",
            str(tmp_path / "data"),
            "--resource-root",
            str(missing),
        ]
    )

    captured = capsys.readouterr()
    assert exit_code == 2
    assert captured.out == ""
    assert str(tmp_path) not in captured.err
    assert json.loads(captured.err)["error"] == "sidecar.resource_root_unavailable"


def test_health_check_requires_packaged_non_utc_timezone_data(
    tmp_path: Path,
) -> None:
    resource_root = copy_resource_fixture(tmp_path / "resources")

    result = health_check(
        SidecarRoots.resolve(str(tmp_path / "data"), str(resource_root))
    )

    assert result["status"] == "ready"


def test_runtime_dependency_check_rejects_missing_websocket_transport(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_import = builtins.__import__

    def import_without_websockets(
        name: str,
        globals: object = None,
        locals: object = None,
        fromlist: tuple[str, ...] = (),
        level: int = 0,
    ) -> object:
        if name == "websockets":
            raise ModuleNotFoundError(name)
        return original_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", import_without_websockets)

    with pytest.raises(SidecarBootstrapError) as missing:
        _verify_runtime_dependencies()

    assert missing.value.code == "sidecar.runtime_dependency_unavailable"

