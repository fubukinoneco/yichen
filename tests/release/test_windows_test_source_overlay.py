from hashlib import sha256
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
FREEZE = runpy.run_path(str(ROOT / "tools/dev/freeze_windows_test_overlay.py"))["freeze"]
KEEP = "core/fixture/keep.py"
EDIT = "core/fixture/edit.py"
ADD = "core/fixture/add.py"
DROP = "core/fixture/drop.py"
REVIEW = "architecture/reviewed_local_upgrade_0_2_2.json"


def write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    return sha256(content).hexdigest()


def write_json(path, value):
    return write(path, json.dumps(value, indent=2).encode("ascii"))


def entry(root, name, value):
    return {"path": name, "size_bytes": len(value), "sha256": write(root / name, value)}


@pytest.fixture
def sample(tmp_path):
    parent = tmp_path / ".validation/parent/e"
    old = {name: entry(parent / "tree", name, b"original\n") for name in (KEEP, EDIT, DROP)}
    parent_sha = write_json(parent / "receipt.json", {"kind": "d05_local_snapshot_receipt", "plan_sha256": "a" * 64,
                            "files": list(old.values()), "publication_authorized": False, "git_created": False, "uploaded": False})
    write(tmp_path / KEEP, b"dirty but not selected\n")
    next_edit = entry(tmp_path, EDIT, b"reviewed update\n")
    next_add = entry(tmp_path, ADD, b"reviewed addition\n")
    plan = {"kind": "windows_test_source_overlay_v1", "parent_receipt_sha256": parent_sha, "publication_authorized": False,
            "changes": [{"path": EDIT, "before_sha256": old[EDIT]["sha256"], "after": next_edit},
                        {"path": ADD, "before_sha256": None, "after": next_add},
                        {"path": DROP, "before_sha256": old[DROP]["sha256"], "after": None}]}
    return tmp_path, parent, tmp_path / ".validation/reviewed.json", tmp_path / ".validation/next/e", plan


def test_reviewed_overlay_adds_replaces_and_removes_only_explicit_members(sample):
    root, parent, plan_file, output, plan = sample
    digest = write_json(plan_file, plan)
    assert FREEZE(root, parent, plan_file, digest, output, check_only=True) == {
        "status": "plan_checked_not_exported", "files": 3, "changes": 3}
    assert not output.parent.exists()

    result = FREEZE(root, parent, plan_file, digest, output)
    assert result["status"] == "local_export_frozen" and result["publication_authorized"] is False
    assert (output / "overlay.json").read_bytes() == plan_file.read_bytes()
    receipt = json.loads((output / "receipt.json").read_bytes())
    source_inputs = json.loads((output / "source-inputs.json").read_bytes())
    assert receipt["plan_sha256"] == digest
    assert source_inputs["source_revision"] == "source-export:" + result["source_export_sha256"]
    assert {row["path"] for row in receipt["files"]} == {KEEP, EDIT, ADD}
    assert (output / "tree" / KEEP).read_bytes() == b"original\n"
    assert (output / "tree" / EDIT).read_bytes() == b"reviewed update\n"
    assert (output / "tree" / ADD).read_bytes() == b"reviewed addition\n"
    assert (parent / "tree" / DROP).read_bytes() == b"original\n"
    assert not (output / "tree" / DROP).exists()
    with pytest.raises(ValueError, match="overlay.stage_already_exists"):
        FREEZE(root, parent, plan_file, digest, output)


@pytest.mark.parametrize("failure,code", [
    ("plan_digest", "overlay.source_content_changed"), ("parent_digest", "overlay.source_content_changed"),
    ("parent_row", "overlay.previous_row_mismatch"), ("changed_bytes", "overlay.source_content_changed"),
    ("alias", "overlay.change_path_alias"), ("private_path", "overlay.path_not_admitted"),
])
def test_preflight_refuses_unbound_and_out_of_scope_overlays(sample, failure, code):
    root, parent, plan_file, output, plan = sample
    if failure == "parent_digest":
        plan["parent_receipt_sha256"] = "b" * 64
    if failure == "parent_row":
        plan["changes"][0]["before_sha256"] = "b" * 64
    if failure == "changed_bytes":
        write(root / EDIT, b"reviewed tamper\n")
    if failure == "alias":
        alias = KEEP.upper()
        plan["changes"].append({"path": alias, "before_sha256": None, "after": {"path": alias}})
    if failure == "private_path":
        after = {**plan["changes"][1]["after"], "path": "Data/fixture.py"}
        plan["changes"][1].update(path=after["path"], after=after)
    digest = write_json(plan_file, plan)
    if failure == "plan_digest":
        digest = "b" * 64
    with pytest.raises(ValueError, match=code):
        FREEZE(root, parent, plan_file, digest, output, check_only=True)
    assert not output.parent.exists()


def test_inherited_drift_preserves_failure_without_a_complete_receipt(sample):
    root, parent, plan_file, output, plan = sample
    digest = write_json(plan_file, plan)
    write(parent / "tree" / KEEP, b"diffrent\n")
    with pytest.raises(ValueError, match="overlay.source_content_changed"):
        FREEZE(root, parent, plan_file, digest, output)
    assert (output / "claim.json").is_file()
    assert not (output / "receipt.json").exists()
    assert not (output / "source-inputs.json").exists()


def test_overlay_does_not_admit_chart_vendor_bytes_outside_the_lock(sample):
    root, parent, plan_file, output, plan = sample
    name = "core/beichen_hub/data_chart_toolkit/assets/vendor/charts/vega.min.js"
    after = {**entry(root, name, b"unreviewed vendor input\n"), "asset_family": "chart-vendor"}
    plan["changes"].append({"path": name, "before_sha256": None, "after": after})
    with pytest.raises(ValueError, match="overlay.chart_vendor_digest_not_admitted"):
        FREEZE(root, parent, plan_file, write_json(plan_file, plan), output, check_only=True)
    assert not output.parent.exists()


@pytest.mark.skipif(sys.platform != "win32" or not shutil.which("pwsh"), reason="Windows test build wrapper")
@pytest.mark.parametrize("mode,expected", [
    ("valid", "No build or installer action was taken"),
    ("retained", "not a rebuild slot"),
    ("receipt_drift", "receipt digest mismatch"),
    ("plan_drift", "Review plan and frozen source export do not match"),
    ("approval", "cannot mint upgrade approval"),
])
def test_build_preflight_consumes_only_the_new_bound_unapproved_export(sample, mode, expected):
    root, parent, plan_file, output, plan = sample
    review = {"target_support_sha256": "f" * 64 if mode == "approval" else None, "evidence": []}
    receipt_path = parent / "receipt.json"
    receipt = json.loads(receipt_path.read_bytes())
    receipt["files"].append(entry(parent / "tree", REVIEW, json.dumps(review).encode("ascii")))
    plan["parent_receipt_sha256"] = write_json(receipt_path, receipt)
    result = FREEZE(root, parent, plan_file, write_json(plan_file, plan), output)
    if mode == "receipt_drift":
        p = output / "receipt.json"
        p.write_bytes(p.read_bytes() + b"\n")
    if mode == "plan_drift":
        p = output / "overlay.json"
        p.write_bytes(p.read_bytes() + b"\n")
    script = "tools/dev/build_windows_022_test.ps1"
    shared = "tools/dev/windows_022_internal_recipe.ps1"
    write(root / shared, (ROOT / shared).read_bytes())
    write(root / script, (ROOT / script).read_bytes())
    run = subprocess.run([
        shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File", str(root / script), "-Phase", "Validate",
        "-Stage", "w22t01" if mode == "retained" else "next", "-SourceExportSha256", result["source_export_sha256"],
    ], cwd=root, capture_output=True, encoding="utf-8", errors="replace", timeout=30)
    assert (run.returncode == 0) == (mode == "valid"), run.stderr
    assert expected in run.stdout + run.stderr
    assert not (output / "tree/build").exists()
