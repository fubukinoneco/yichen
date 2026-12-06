"""Exact predecessor source evidence; native readback is in the maintenance tests."""

import hashlib
import importlib.util
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("dependency_owner_checker", ROOT / "tools/architecture/check_release_schema_matrix.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
MAINTENANCE = ROOT / "apps/yichen-maintenance/src"
REPORT_ITEMS = "rust:items:fn.bundled_reviewer,fn.bundled_reviewer_locks,fn.inspect_scope,fn.v2_packaging_valid,impl.DependencyCatalog,struct.ArtifactStatus,struct.DependencyReport"
RECEIPT_ITEMS = (
    "rust:items:fn.admitted_snapshot,fn.compatible,fn.indexed_base,fn.prepare_base,fn.read_cache,fn.update_family,"
    "fn.validate_snapshot,struct.CacheFailure,struct.CacheRecord,struct.CacheSuccess,struct.EnvironmentSnapshot,"
    "struct.FamilyState,struct.ManagedEnvironmentStatus,struct.PackageVersion,struct.PythonReceipt"
)


def replace_once(source, before, after=""):
    assert source.count(before) == 1, before
    return source.replace(before, after, 1)


def remove_range(source, start, end):
    offset = source.index(start)
    return source[:offset] + source[source.index(end, offset + len(start)):]


def test_r6a01_managed_dependency_receipt_and_reader_shapes_are_unchanged():
    # Projected from the exact recovered 38,234-byte R6A01 deps.rs, not the earlier
    # source export alone. The family/cache writer and failure policy may still differ.
    assert CHECKER.source_snapshot(MAINTENANCE / "managed/deps.rs", RECEIPT_ITEMS) == {
        "sha256": "bab2a67efd13a0bef497580c1c5be9bd600c7d00a30d9e030e93b5c96a4ddd3c"
    }


def test_r6a01_dependency_catalog_delta_leaves_the_report_codec_intact(tmp_path):
    path = MAINTENANCE / "dependencies.rs"
    old = path.read_text(encoding="utf-8")
    old = remove_range(old, "        let has_command_tools =", "        if !matches!(self.schema_version")
    old = replace_once(old, "\n                + usize::from(has_command_sandbox) + usize::from(has_command_tools)",
                       " + usize::from(has_command_sandbox)")
    old = replace_once(old, " || windows_command_sandbox::tools_owned_path(&source.path)")
    old = replace_once(old, "            let command_tools = artifact.id == windows_command_sandbox::TOOLS_ID;\n")
    old = remove_range(old, "            if command_tools && ", "            let startup = ")
    old = replace_once(old, " && !command_tools")
    old = replace_once(old, "                        && !(command_tools && id == windows_command_sandbox::ID)\n")
    old = remove_range(old, "                    } else if artifact.id == windows_command_sandbox::TOOLS_ID {",
                       "                    } else if catalog.schema_version == 2 && bundled_reviewer")
    raw = old.encode("utf-8")
    assert (len(raw), hashlib.sha256(raw).hexdigest()) == (
        49721, "f39430f02f23349addf0a98bc4ff6a299c6916b9f1fe3aa74f10f01f11f8461d"
    )
    recovered = tmp_path / "dependencies_r6a01.rs"
    recovered.write_bytes(raw)
    assert CHECKER.source_snapshot(recovered, REPORT_ITEMS) == {
        "sha256": "62b6fb41352fd514e41d13180cebcf1c714926f612954d3a254e027de14278b6"
    }
    for selector in ("rust:struct:ArtifactStatus", "rust:struct:DependencyReport", "rust:enum:ArtifactKind",
                     "rust:enum:DependencyProfile", "rust:enum:DependencyState"):
        assert CHECKER.source_snapshot(path, selector) == CHECKER.source_snapshot(recovered, selector), selector
