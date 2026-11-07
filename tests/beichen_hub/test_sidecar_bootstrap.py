from __future__ import annotations

import builtins
import hashlib
import json
import shutil
from pathlib import Path

import pytest

from core.beichen_hub.sidecar import (
    SIDECAR_BOOTSTRAP_PROTOCOL,
    SidecarBootstrapError,
    SidecarRoots,
    _verify_runtime_dependencies,
    health_check,
    main,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    NotebookIncrementalBackupService,
    SQLiteNotebookV3Repository,
)



PROJECT_ROOT = Path(__file__).resolve().parents[2]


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
        "version": "0.2.0",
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
        "version": "0.2.0",
    }


def test_cli_restores_notebook_offline_with_external_chain_and_postgres_receipt(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    data_root = tmp_path / "data"
    resource_root = copy_resource_fixture(tmp_path / "resources")
    workspace_id = "workspace-offline-restore"
    workspace_digest = hashlib.sha256(workspace_id.encode("utf-8")).hexdigest()[:24]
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
        data_root / "backups" / "xingshi_notebook_v3" / workspace_digest,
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
        "b" * 64,
    ]
    assert main(arguments) == 0
    first = json.loads(capsys.readouterr().out)
    assert first["verified"] is True
    assert first["status"] == "completed"
    assert first["expected_chain_sha256"] == backup["chain_sha256"]
    assert first["postgres_restore_receipt_sha256"] == "b" * 64
    assert first["notebook_restore_receipt"]["chain_sha256"] == backup[
        "chain_sha256"
    ]

    assert main(arguments) == 0
    duplicate = json.loads(capsys.readouterr().out)
    assert duplicate == first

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

