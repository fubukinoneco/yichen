from __future__ import annotations

import hashlib
import json
from pathlib import Path
import subprocess
import sys

import pytest


SCRIPT = Path(__file__).resolve().parents[2] / "tools/release/check-version-inventory.py"
MANIFEST = "yichen-release-manifest.json"


def fixture(root, version, files):
    root.mkdir()
    doc = {"schema_version": 2, "platform": "windows-x86_64", "version": version,
           "build_id": hashlib.sha256(version.encode()).hexdigest(), "program_files": [
               {"path": name, "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
               for name, data in files.items()
           ]}
    (root / MANIFEST).write_text(json.dumps(doc), encoding="utf-8")
    return root


def run(current, *args):
    return subprocess.run([sys.executable, "-B", str(SCRIPT), str(current), *map(str, args)],
                          text=True, encoding="utf-8", capture_output=True, check=False)


def test_upgrade_compares_complete_inventories_without_opening_program_files(tmp_path):
    old = fixture(tmp_path / "old", "0.1.9", {"stable": b"s", "exe": b"a", "retire": b"r"})
    new = fixture(tmp_path / "new", "0.2.0", {"stable": b"s", "exe": b"b", "add": b"aa"})
    result = run(old, "--target", new, "--list")
    assert result.returncode == 0, result.stderr
    assert "1 unchanged; 2 new/changed; 1 retired" in result.stdout
    assert "3 raw bytes before packing" in result.stdout
    assert "changed: exe" in result.stdout and "retired: retire" in result.stdout
    assert "Local file bytes were not checked." in result.stdout


def test_same_build_repair_hashes_members_but_never_changes_program_or_user_data(tmp_path):
    old = fixture(tmp_path / "old", "0.1.9", {"ok": b"keep", "bad": b"good", "missing": b"?"})
    (old / "ok").write_bytes(b"keep")
    (old / "bad").write_bytes(b"fail")
    data = old / "Data"
    data.mkdir()
    (data / "user").write_bytes(b"untouched")
    result = run(old, "--verify-files", "--list")
    assert result.returncode == 1
    assert "verified=1; missing=1; damaged=1; unavailable=0" in result.stdout
    assert (old / "bad").read_bytes() == b"fail"
    assert (data / "user").read_bytes() == b"untouched" and "Data" not in result.stdout


def test_upgrade_verifies_only_reused_program_members(tmp_path):
    old = fixture(tmp_path / "old", "0.1.9", {"same": b"same", "old-exe": b"before"})
    new = fixture(tmp_path / "new", "0.2.0", {"same": b"same", "old-exe": b"after"})
    (old / "same").write_bytes(b"same")
    result = run(old, "--target", new, "--verify-files")
    assert result.returncode == 0, result.stderr
    assert "verified=1; missing=0; damaged=0; unavailable=0" in result.stdout


def test_structured_evidence_pins_source_and_separates_planned_bytes_from_actual_download(tmp_path):
    old = fixture(tmp_path / "old", "0.1.9", {"models/weights": b"same", "damaged": b"fixed", "exe": b"before"})
    new = fixture(tmp_path / "new", "0.2.0", {"models/weights": b"same", "damaged": b"fixed", "exe": b"after"})
    (old / "models").mkdir()
    (old / "models/weights").write_bytes(b"same")
    (old / "damaged").write_bytes(b"wrong")
    digest = hashlib.sha256((old / MANIFEST).read_bytes()).hexdigest()
    args = ["--target", new, "--verify-files", "--summary-json", "--current-manifest-sha256"]
    rejected = run(old, *args, "a" * 64)
    assert rejected.returncode == 2 and "required exact SHA-256" in rejected.stderr and not rejected.stdout
    observed = run(old, *args, digest)
    assert observed.returncode == 1, observed.stderr
    summary = json.loads(observed.stdout)
    assert summary["source"]["manifest_sha256"] == digest and summary["actual_download_measured"] is False
    assert summary["comparison"]["unchanged_under_models_paths_bytes"] == 4
    assert summary["comparison"]["expected_range_payload_bytes_if_source_intact"] == 5
    assert summary["verification"]["file_counts"] == {"verified": 1, "missing": 0, "damaged": 1, "unavailable": 0}
    assert summary["verification"]["expected_range_payload_bytes"] == 10
    assert str(old) not in observed.stdout


@pytest.mark.parametrize("disallowed", ["Data/account", "resource-data/doc", "../escape", "folder/CON.txt",
                                         "folder/member.", "C:/program", "folder\\member", "BIN"])
def test_unsafe_or_aliased_members_are_rejected_even_in_metadata_mode(tmp_path, disallowed):
    root = fixture(tmp_path / "old", "0.1.9", {"bin": b"one", disallowed: b"other"})
    assert run(root).returncode == 2


def test_same_or_older_target_cannot_be_presented_as_upgrade(tmp_path):
    old = fixture(tmp_path / "old", "0.1.9", {"ok": b"keep"})
    for suffix, version in [("down", "0.1.8"), ("same", "0.1.9")]:
        bad = fixture(tmp_path / suffix, version, {"ok": b"keep"})
        result = run(old, "--target", bad)
        assert result.returncode == 2 and "higher target version" in result.stderr
