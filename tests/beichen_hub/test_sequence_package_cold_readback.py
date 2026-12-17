"""Read an ordinary registered Skill with separate released/current owner processes."""
from contextlib import contextmanager
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


def _operate(data, operation):
    from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
    from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill
    from tests.beichen_hub.test_sequence_owned_async import _graph_runtime
    from tests.beichen_hub.test_standard_skill_integration import _import, _skill_files

    with contextmanager(_graph_runtime)(data) as graph:
        if operation in {"seed", "update"}:
            files = _skill_files(body="Original instructions." if operation == "seed" else "Updated instructions.")
            imported = _import(graph, files)
            package = imported["package_id"]
            args = {"candidate_id": imported["candidate_id"]}
            if operation == "update":
                args["expected_revision"] = 1
            saved = graph.call("beichen_tools_register_package", args).output
            assert saved["catalog_loaded"]
        else:
            package = operation
        head = graph.tools.read_current_owned_head(package, ToolBindingKind.SKILL)
        assert head is not None
        skill = read_owned_standard_skill(head.definition, head.materials)
        return {"package": package, "revision": head.revision, "id": head.candidate_id,
                "registered": head.registration_id, "version": skill.tree_hash,
                "resources": {item.path: sha256(skill.resource(item.path)).hexdigest() for item in skill.manifest}}


def test_legacy_skill_then_new_revision_and_separate_recovery(tmp_path):
    root = Path(__file__).resolve().parents[2]
    frozen = root / ".validation/w23t03/public-source-final/tree"
    if not frozen.is_dir():
        pytest.skip("W23T03 source is not present")
    export = json.loads((frozen.parent / "receipt.json").read_bytes())
    hashes = {row["path"]: row["sha256"] for row in export["files"]}
    for path in ("core/beichen_hub/capabilities/tool_package_author.py",
                 "core/beichen_hub/sequence_protocol/standard_skill.py",
                 "core/beichen_hub/sequence_protocol/standard_skill_package.py"):
        assert sha256((frozen / path).read_bytes()).hexdigest() == hashes[path]
    driver = """
import json, pathlib, runpy, sys
base, probe, data, action = sys.argv[1:]
sys.path.insert(0, base)
from core.beichen_hub.capabilities import tool_package_author
assert pathlib.Path(tool_package_author.__file__).resolve().is_relative_to(pathlib.Path(base).resolve())
fn = runpy.run_path(probe)['_operate']
print(json.dumps(fn(pathlib.Path(data), action)))
"""

    def run(source, data, action):
        result = subprocess.run([sys.executable, "-I", "-B", "-c", driver, str(source), __file__, str(data), action],
                                cwd=source, capture_output=True, text=True, timeout=90)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    active = tmp_path / "active"
    active.mkdir()
    original = run(frozen, active, "seed")
    assert original["revision"] == 1
    # Only a disposable, already-closed owner dataset; not a product backup facility.
    old_copy = tmp_path / "old-data"
    shutil.copytree(active, old_copy)
    assert run(root, active, original["package"]) == original
    updated = run(root, active, "update")
    assert updated["package"] == original["package"] and updated["revision"] == 2
    assert updated["id"] != original["id"] and updated["version"] != original["version"]
    assert run(frozen, active, original["package"]) == updated
    restored = tmp_path / "new-data"
    shutil.copytree(active, restored)
    assert run(root, restored, original["package"]) == updated
    assert run(frozen, old_copy, original["package"]) == original
