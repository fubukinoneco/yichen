"""Bind a clean export to its exact reviewed bytes without a parent Git checkout."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("source_exporter", ROOT / "tools/release/prepare-private-source-snapshot.py")
EXPORT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(EXPORT)
SOURCE = EXPORT.source_policy


def plan(root, names):
    area = root / ".validation"
    area.mkdir()
    rows = []
    for name in names:
        raw = (root / name).read_bytes()
        rows.append({"path": name, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    path = area / "reviewed-plan.json"
    raw = json.dumps({"kind": "d05_local_snapshot_plan", "publication_authorized": False, "rows": rows}).encode()
    path.write_bytes(raw)
    return path, hashlib.sha256(raw).hexdigest(), area / "export"


def test_reviewed_copy_and_no_history_source_binding_are_create_only(tmp_path, monkeypatch):
    (tmp_path / "package.json").write_text('{"version":"0.1.2"}', encoding="ascii")
    media = tmp_path / "runtime/media/manifest.json"
    media.parent.mkdir(parents=True)
    media.write_text('{"schema_version":1}', encoding="ascii")
    names = ["package.json", "runtime/media/manifest.json"]
    plan_path, plan_sha, output = plan(tmp_path, names)
    EXPORT.copy_reviewed_snapshot(tmp_path, output, plan_path, plan_sha)
    with pytest.raises(FileExistsError):
        EXPORT.copy_reviewed_snapshot(tmp_path, output, plan_path, plan_sha)
    tree = output / "tree"
    receipt = output / "receipt.json"
    digest = SOURCE.digest_file(receipt)
    monkeypatch.setattr(SOURCE.subprocess, "run", lambda *_a, **_kw: pytest.fail("No Git lookup for export mode."))
    generated = tree / "apps/yichen-desktop/src-tauri/gen/schemas/fixture.json"
    generated.parent.mkdir(parents=True)
    generated.write_text("generated fixture", encoding="ascii")
    snapshot = SOURCE.snapshot(tree, source_export=(receipt, digest))
    assert [row["path"] for row in snapshot["files"]] == names
    assert snapshot["source_revision"] == f"source-export:{digest}"
    with pytest.raises(ValueError, match="receipt_binding_invalid"):
        SOURCE.snapshot(tree, source_export=(receipt, "0" * 64))
    (tree / "package.json").write_text('{"version":"0.1.3"}', encoding="ascii")
    with pytest.raises(ValueError, match="source_export_content_changed:package.json"):
        SOURCE.snapshot(tree, source_export=(receipt, digest))
    (tree / "apps/unreviewed.rs").write_text("fn unreviewed() {}", encoding="ascii")
    with pytest.raises(ValueError, match="source_export_program_scope_changed"):
        SOURCE.snapshot(tree, source_export=(receipt, digest))


def test_copy_does_not_trust_filename_plan_to_include_excluded_private_state(tmp_path):
    (tmp_path / "data").mkdir()
    (tmp_path / "data/config.json").write_text("{}", encoding="ascii")
    path, sha, output = plan(tmp_path, ["data/config.json"])
    with pytest.raises(EXPORT.SnapshotError, match="export_path_not_admitted"):
        EXPORT.copy_reviewed_snapshot(tmp_path, output, path, sha)
    assert not output.exists()


def test_source_export_binds_exact_compiled_review_handbooks_not_their_directory(tmp_path, monkeypatch):
    names = ["assets/help/beichen-capability-protocol-install.md",
             "assets/help/conversation-plugin-install.md"]
    engineering = ["00_project_guidance/handbooks/component_install.md",
                   "00_project_guidance/handbooks/beichen_capability_protocol_install.md",
                   "00_project_guidance/handbooks/conversation_plugin_install.md"]
    for name in [*names, *engineering]:
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes((ROOT / name).read_bytes() if name in names else b"internal manual")
    report = EXPORT.audit(tmp_path, [*names, *engineering])
    assert {row["path"] for row in report["candidates"]} == set(names)
    assert report["excluded_categories"] == {"engineering_or_agent_material": len(engineering)}
    assert not report["source_issues"] and not report["findings"] and not report["manual_review"]

    plan_path, plan_sha, output = plan(tmp_path, [*names, *engineering])
    with pytest.raises(EXPORT.SnapshotError, match="export_path_not_admitted"):
        EXPORT.copy_reviewed_snapshot(tmp_path, output, plan_path, plan_sha)
    assert not output.exists()

    document = json.loads(plan_path.read_bytes())
    document["rows"] = [row for row in document["rows"] if row["path"] in names]
    raw = json.dumps(document).encode()
    plan_path.write_bytes(raw)
    EXPORT.copy_reviewed_snapshot(tmp_path, output, plan_path, hashlib.sha256(raw).hexdigest())
    receipt = output / "receipt.json"
    tree = output / "tree"
    monkeypatch.setattr(SOURCE.subprocess, "run", lambda *_a, **_kw: pytest.fail("No Git lookup for export mode."))
    source_export = (receipt, SOURCE.digest_file(receipt))
    assert [row["path"] for row in SOURCE.snapshot(tree, source_export=source_export)["files"]] == names
    (tree / names[0]).write_bytes(b"changed handbook")
    with pytest.raises(ValueError, match="source_export_content_changed"):
        SOURCE.snapshot(tree, source_export=source_export)


def test_nested_directory_cannot_bind_parent_checkout_revision(tmp_path, monkeypatch):
    child = tmp_path / "child"
    child.mkdir()
    def git(args, **_kw):
        assert args[-1] == "--show-toplevel"
        return SimpleNamespace(stdout=str(tmp_path).encode())
    monkeypatch.setattr(SOURCE.subprocess, "run", git)
    with pytest.raises(ValueError, match="source_checkout_must_have_its_own_git_root"):
        SOURCE.snapshot(child)


@pytest.fixture
def clean_snapshot_output(tmp_path):
    (tmp_path / "package.json").write_text('{"version":"0.1.2"}', encoding="ascii")
    plan_path, plan_sha, export = plan(tmp_path, ["package.json"])
    EXPORT.copy_reviewed_snapshot(tmp_path, export, plan_path, plan_sha)
    receipt = export / "receipt.json"
    tree = export / "tree"
    output = tree / "build/r17.source-inputs.json"
    argv = ["--root", str(tree), "--source-export-receipt", str(receipt),
            "--source-export-sha256", SOURCE.digest_file(receipt)]
    return output, argv


def test_clean_build_snapshot_output_creates_missing_build_parent(clean_snapshot_output):
    output, argv = clean_snapshot_output
    assert not output.parent.exists()
    SOURCE.main([*argv, "--output", str(output)])
    snapshot = json.loads(output.read_bytes())
    assert snapshot["source_revision"] == f"source-export:{argv[-1]}"
    assert [row["path"] for row in snapshot["files"]] == ["package.json"]


def test_clean_build_snapshot_output_cannot_overwrite_existing_file(clean_snapshot_output):
    output, argv = clean_snapshot_output
    output.parent.mkdir()
    original = b"retained previous preflight evidence"
    output.write_bytes(original)
    with pytest.raises(FileExistsError):
        SOURCE.main([*argv, "--output", str(output)])
    assert output.read_bytes() == original


def test_clean_build_snapshot_output_refuses_redirected_parent_before_mkdir(tmp_path, clean_snapshot_output):
    output, argv = clean_snapshot_output
    outside = tmp_path / "outside-checkout"
    outside.mkdir()
    if os.name == "nt":
        pwsh = shutil.which("pwsh")
        if pwsh is None:
            pytest.skip("PowerShell 7 is required to create the Windows junction fixture")
        result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:YICHEN_TEST_LINK "
            "-Target $env:YICHEN_TEST_LINK_TARGET | Out-Null"],
            env={**os.environ, "YICHEN_TEST_LINK": str(output.parent), "YICHEN_TEST_LINK_TARGET": str(outside)},
            capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
        assert result.returncode == 0, result.stderr
    else:
        output.parent.symlink_to(outside, target_is_directory=True)
    with pytest.raises(ValueError, match="release.path_redirected"):
        SOURCE.main([*argv, "--output", str(output.parent / "missing" / output.name)])
    assert not list(outside.iterdir())
