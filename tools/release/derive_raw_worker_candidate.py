"""Derive an internal candidate for the single explicitly unpacked SoVITS worker.

This is not an incremental compiler or an arbitrary overlay entry. Preflight is
read-only; --execute creates a new candidate, verifies reused bytes during copy,
and invokes the existing catalog generator and maintenance seal exactly once.
Neither runtime acceptance nor publication is inherited from the base release.
"""
from __future__ import annotations

import argparse
import ast
from copy import deepcopy
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import sys

import release_source_inputs as source
from release_provenance import PACKAGING_PATHS


ROOT = source.ROOT
MANIFEST = "yichen-release-manifest.json"
INPUTS = "release-source-inputs.json"
SIDECAR = "runtime/beichen-sidecar-manifest.json"
CATALOG = "dependency-catalog.json"
PROVENANCE = "release-derivation-provenance.json"
WORKER_SOURCE = "core/llm_core/local_deploy/sovits_worker.py"
WORKER_MODULE = "core.llm_core.local_deploy.sovits_worker"
WORKER_RELATIVE = "_internal/" + WORKER_SOURCE
WORKER_PAYLOAD = "runtime/beichen-sidecar/" + WORKER_RELATIVE
SPEC = "tools/sidecar/beichen-sidecar.spec"
TOOL = "tools/release/derive_raw_worker_candidate.py"
HELPER = "runtime/maintenance/yichen-updater.exe"
REPLACED = frozenset({WORKER_PAYLOAD, SIDECAR, INPUTS, CATALOG})
MAX_JSON = 32 * 1024 * 1024
COPY_BUFFER = 4 * 1024 * 1024
RELEASE_ENV = ("YICHEN_RELEASE_BUILT_AT_UTC", "YICHEN_RELEASE_SOURCE_REVISION",
               "YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS")
HEADER_FIELDS = ("product", "version", "platform", "executable", "data_directory", "distribution",
                 "release_channel", "release_role", "package_profile", "model_assets",
                 "temporary_auth_bypass_capable", "runtime_directories")


def need(condition, code):
    if not condition:
        raise ValueError("release.raw_worker_" + code)


def _sha(raw):
    return hashlib.sha256(raw).hexdigest()


def _json_bytes(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode("utf-8")


def _canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")


def _parse(raw):
    def unique(pairs):
        value = {}
        for key, item in pairs:
            need(key not in value, "duplicate_json_key")
            value[key] = item
        return value
    value = json.loads(raw.decode("utf-8-sig"), object_pairs_hook=unique)
    need(isinstance(value, dict), "json_object_required")
    return value


def _relative(name):
    need(isinstance(name, str) and bool(name) and "\\" not in name and ":" not in name
         and "\x00" not in name and not PurePosixPath(name).is_absolute(), "path_invalid")
    parts = name.split("/")
    for part in parts:
        stem = part.split(".")[0].casefold()
        need(part not in {"", ".", ".."} and not part.endswith((".", " "))
             and not re.search(r'[<>"|?*]', part) and stem not in {"con", "prn", "aux", "nul"}
             and not re.fullmatch(r"(?:com|lpt)[0-9]", stem)
             and part.casefold() != "resource-data", "path_invalid")
    need(parts[0].casefold() not in {"data", "runtime_state", "logs", "reports", ".validation", "backups",
         "releases", "active-release.json", "active-release.next.json"}, "path_invalid")
    return name


def _identity(info):
    return info.st_size, info.st_mtime_ns, info.st_ino, info.st_dev


def _ordinary(info, *, directory=False):
    need(not stat.S_ISLNK(info.st_mode) and not getattr(info, "st_file_attributes", 0) & 0x400,
         "redirected_path")
    need(stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
         "ordinary_directory_required" if directory else "ordinary_file_required")


def _read(path, *, expected=None):
    source.plain(path)
    before = path.lstat()
    _ordinary(before)
    need(before.st_size <= MAX_JSON, "control_file_too_large")
    with path.open("rb") as stream:
        need(_identity(os.fstat(stream.fileno())) == _identity(before), "input_changed")
        raw = stream.read(MAX_JSON + 1)
    after = path.lstat()
    _ordinary(after)
    need(len(raw) <= MAX_JSON and _identity(after) == _identity(before), "input_changed")
    if expected is not None:
        need(_lock(expected["path"], raw) == expected, "base_file_changed:" + expected["path"])
    return raw, before


def _lock(name, raw):
    return {"path": name, "size_bytes": len(raw), "sha256": _sha(raw)}


def _locks(rows):
    need(isinstance(rows, list) and 0 < len(rows) <= 250_000, "inventory_invalid")
    result, folded = {}, set()
    for row in rows:
        need(isinstance(row, dict) and set(row) == {"path", "size_bytes", "sha256"}, "inventory_invalid")
        name = _relative(row["path"])
        need(name.casefold() not in folded and name.casefold() not in {MANIFEST, "sha256sums.txt"}, "inventory_invalid")
        need(type(row["size_bytes"]) is int and row["size_bytes"] >= 0
             and isinstance(row["sha256"], str) and re.fullmatch(r"[0-9a-f]{64}", row["sha256"]), "inventory_invalid")
        folded.add(name.casefold())
        result[name] = row
    return result


def _snapshot(value):
    need(set(value) == {"schema_version", "scope", "source_revision", "files", "inputs_sha256"}
         and type(value["schema_version"]) is int and value["schema_version"] == 1
         and value["scope"] == "first_party_build_sources_and_locks"
         and isinstance(value["source_revision"], str) and re.fullmatch(r"[0-9a-f]{40}", value["source_revision"]),
         "source_snapshot_invalid")
    unsigned = {key: item for key, item in value.items() if key != "inputs_sha256"}
    need(value["inputs_sha256"] == _sha(_canonical(unsigned)), "source_snapshot_digest_invalid")
    files, folded = {}, set()
    need(isinstance(value["files"], list) and 0 < len(value["files"]) <= 100_000, "source_snapshot_invalid")
    for row in value["files"]:
        need(isinstance(row, dict), "source_snapshot_invalid")
        name = _relative(row.get("path"))
        need(source.selected(name) and name.casefold() not in folded, "source_snapshot_invalid")
        if set(row) == {"path", "deleted"}:
            need(row["deleted"] is True, "source_snapshot_invalid")
        else:
            _locks([row])
        folded.add(name.casefold())
        files[name] = row
    need(list(files) == sorted(files), "source_snapshot_invalid")
    return files


def _owned(path, root):
    path = Path(path)
    path = path if path.is_absolute() else root / path
    need(".." not in path.parts, "root_invalid")
    path = source.plain(path.absolute()).resolve()
    need(any(path != root / name and path.is_relative_to(root / name) for name in ("build", "dist")),
         "root_not_owned")
    return path


def _prove_raw_spec(raw):
    tree = ast.parse(raw.decode("utf-8-sig"))
    assignments = {node.targets[0].id: node.value for node in tree.body if isinstance(node, ast.Assign)
                   and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name)}
    analysis = assignments.get("analysis")
    need(isinstance(analysis, ast.Call) and isinstance(analysis.func, ast.Name)
         and analysis.func.id == "Analysis", "raw_data_spec_not_proven")
    keywords = {item.arg: item.value for item in analysis.keywords}
    def contains(key, expression):
        value = keywords.get(key)
        expected = ast.dump(ast.parse(expression, mode="eval").body)
        return isinstance(value, ast.List) and any(ast.dump(item) == expected for item in value.elts)
    need(contains("datas", f'(str(project_root / "{WORKER_SOURCE}"), "core/llm_core/local_deploy")'),
         "raw_data_spec_not_proven")
    hidden = keywords.get("hiddenimports")
    expected = ast.dump(ast.parse('collect_submodules("core.llm_core", filter=lambda name: name != "'
                                 + WORKER_MODULE + '")', mode="eval").body)
    need(isinstance(hidden, ast.List) and any(isinstance(item, ast.Starred) and ast.dump(item.value) == expected
         for item in hidden.elts) and contains("excludes", repr(WORKER_MODULE)), "raw_data_spec_not_proven")
    need(ast.dump(assignments.get("python_archive", ast.Constant(None)))
         == ast.dump(ast.parse("PYZ(analysis.pure)", mode="eval").body), "raw_data_spec_not_proven")
    bundle = assignments.get("bundle")
    need(isinstance(bundle, ast.Call) and isinstance(bundle.func, ast.Name) and bundle.func.id == "COLLECT"
         and any(ast.dump(item) == ast.dump(ast.parse("analysis.datas", mode="eval").body)
                 for item in bundle.args), "raw_data_spec_not_proven")


def _base_manifest(base, build_id, manifest_sha256):
    need(all(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value)
             for value in (build_id, manifest_sha256)), "base_pin_invalid")
    raw, info = _read(base / MANIFEST)
    need(_sha(raw) == manifest_sha256, "base_manifest_pin_mismatch")
    manifest = _parse(raw)
    need(manifest.get("build_id") == build_id and manifest.get("schema_version") == 2
         and manifest.get("product") == "\u6613\u8fb0" and manifest.get("platform") == "windows-x86_64"
         and manifest.get("package_profile") == "internal" and manifest.get("release_channel") == "internal"
         and manifest.get("release_role") == "update" and manifest.get("distribution") == "portable-release"
         and manifest.get("temporary_auth_bypass_capable") is False
         and set(HEADER_FIELDS) <= manifest.keys() and isinstance(manifest.get("maintenance"), dict)
         and isinstance(manifest.get("activation"), dict), "base_release_invalid")
    inventory = _locks(manifest.get("program_files"))
    need(REPLACED | {HELPER, "yichen.exe", "runtime/beichen-sidecar/beichen-sidecar.exe",
         "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe"} <= inventory.keys()
         and PROVENANCE not in inventory, "base_inventory_incomplete")
    need([name for name in inventory if PurePosixPath(name).name.casefold().startswith("sovits_worker.")]
         == [WORKER_PAYLOAD], "worker_payload_not_unique")
    return manifest, inventory, info


def _compatibility(activation, base_build_id, approved):
    need(isinstance(activation, dict) and activation.get("schema_version") == 1
         and activation.get("startup_protocol") == 1 and activation.get("maintenance_policy") == "program_only_no_migration"
         and activation.get("selection") == "whole_release", "base_compatibility_invalid")
    original = activation.get("validated_from_build_ids")
    need(isinstance(original, list) and bool(original) and len(original) < 128
         and all(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) for value in original)
         and len(set(original)) == len(original) and base_build_id not in original, "base_compatibility_invalid")
    need(approved == original or approved == original + [base_build_id], "compatibility_expansion_forbidden")


def _source_delta(old, current, manifest, inventory):
    old_files, current_files = _snapshot(old), _snapshot(current)
    need(manifest.get("source_revision") == old["source_revision"] == current["source_revision"], "source_revision_changed")
    changed = sorted(name for name in old_files.keys() | current_files.keys()
                     if old_files.get(name) != current_files.get(name))
    program_changed = [name for name in changed if name not in PACKAGING_PATHS]
    need(program_changed == [WORKER_SOURCE] and WORKER_SOURCE in current_files
         and not current_files[WORKER_SOURCE].get("deleted"),
         "source_delta_not_single_worker:" + ",".join(program_changed))
    need(old_files.get(WORKER_SOURCE) == {**inventory[WORKER_PAYLOAD], "path": WORKER_SOURCE},
         "base_worker_source_mismatch")
    need(SPEC in old_files and "deleted" not in old_files[SPEC], "raw_data_spec_not_bound")
    return old_files, current_files


def _packaging_changes(old_files, current_files):
    return [{"path": name, "before": old_files.get(name), "after": current_files.get(name)}
            for name in sorted(PACKAGING_PATHS) if old_files.get(name) != current_files.get(name)]


def _sidecar(raw, inventory, version):
    sidecar = _parse(raw)
    need(sidecar.get("schema_version") == 1 and sidecar.get("runtime_id") == "beichen-sidecar"
         and sidecar.get("platform") == "windows-x86_64" and sidecar.get("runtime_version") == version,
         "sidecar_manifest_invalid")
    rows = sidecar.get("files")
    need(isinstance(rows, list) and all(isinstance(row, dict) and set(row) == {"path", "length", "sha256"}
         and isinstance(row["path"], str) for row in rows), "sidecar_manifest_invalid")
    projection = _locks([{"path": "runtime/beichen-sidecar/" + row["path"], "size_bytes": row["length"],
                          "sha256": row["sha256"]} for row in rows])
    need(projection == {name: row for name, row in inventory.items() if name.startswith("runtime/beichen-sidecar/")},
         "sidecar_projection_not_exact")
    return sidecar


def _replace_sidecar_row(sidecar, worker_lock):
    updated = deepcopy(sidecar)
    for row in updated["files"]:
        if row["path"] == WORKER_RELATIVE:
            row.update(length=worker_lock["size_bytes"], sha256=worker_lock["sha256"])
    return updated


def _catalog_projection(old_raw, new_raw, old_sidecar, new_sidecar):
    expected = _parse(old_raw)
    rows = expected.get("sources")
    need(isinstance(rows, list), "catalog_projection_invalid")
    locks = _locks(rows)
    need(locks.get(SIDECAR) == old_sidecar, "catalog_projection_invalid")
    expected["sources"] = [new_sidecar if row["path"] == SIDECAR else row for row in rows]
    need(_parse(new_raw) == expected, "catalog_delta_not_single_sidecar_source")


def _plan(output, base_build_id, base_manifest_sha256, current, inventory, approved, packaging_changes):
    return {"kind": "raw_worker_candidate_derivation", "status": "preflight_only_payload_bytes_not_verified",
        "base_build_id": base_build_id, "base_manifest_sha256": base_manifest_sha256,
        "source_inputs_sha256": current["inputs_sha256"], "source_delta": [WORKER_SOURCE],
        "packaging_source_changes": packaging_changes,
        "packaging_recipe_and_runtime_acceptance_inherited": False,
        "validated_from_build_ids": approved, "reused_payload_files": len(inventory) - len(REPLACED),
        "reused_payload_bytes": sum(row["size_bytes"] for name, row in inventory.items() if name not in REPLACED),
        "runtime_acceptance_inherited": False, "compatibility_runtime_validated": False,
        "first_party_binaries_rebuilt": False, "output_root": str(output)}


def _provenance(plan, base, old_inputs, old_files, current_files, inventory, expected, tool_raw):
    reused = [inventory[name] for name in sorted(inventory) if name not in REPLACED]
    return {**plan, "schema_version": 1, "status": "payload_derived_not_runtime_accepted",
        "method": "verified_copy_with_one_raw_data_replacement", "source_base_root": str(base),
        "base_source_inputs_file_sha256": inventory[INPUTS]["sha256"], "base_source_inputs_sha256": old_inputs["inputs_sha256"],
        "derivation_tool": _lock(TOOL, tool_raw), "raw_data_spec": old_files[SPEC],
        "source_replacement": {"before": old_files[WORKER_SOURCE], "after": current_files[WORKER_SOURCE]},
        "payload_replacement": {"before": inventory[WORKER_PAYLOAD], "after": expected[WORKER_PAYLOAD]},
        "regenerated_metadata": [{"before": inventory[name], "after": expected[name]} for name in sorted(REPLACED - {WORKER_PAYLOAD})],
        "reused_inventory_sha256": _sha(_canonical(reused)), "copied_payload_bytes_verified": True,
        "new_runtime_acceptance_required": True}


def _preserved_contract(manifest, sealed, approved):
    activation = deepcopy(manifest.get("activation"))
    activation["validated_from_build_ids"] = approved
    need(all(sealed.get(key) == manifest[key] for key in HEADER_FIELDS)
         and sealed.get("maintenance") == manifest.get("maintenance") and sealed.get("activation") == activation
         and sealed.get("source_revision") == manifest.get("source_revision")
         and sealed.get("schema_version") == 2 and isinstance(sealed.get("built_at_utc"), str) and bool(sealed["built_at_utc"])
         and isinstance(sealed.get("build_id"), str) and re.fullmatch(r"[0-9a-f]{64}", sealed["build_id"])
         and sealed["build_id"] != manifest["build_id"], "sealed_contract_changed")


def _copy_verified(path, target, expected, before):
    _ordinary(before)
    digest, length = hashlib.sha256(), 0
    with path.open("rb") as incoming, target.open("xb") as outgoing:
        need(_identity(os.fstat(incoming.fileno())) == _identity(before), "input_changed")
        while chunk := incoming.read(COPY_BUFFER):
            outgoing.write(chunk)
            digest.update(chunk)
            length += len(chunk)
    after = path.lstat()
    _ordinary(after)
    _ordinary(target.lstat())
    need(_identity(after) == _identity(before), "input_changed")
    need(length == expected["size_bytes"] and digest.hexdigest() == expected["sha256"],
         "base_file_changed:" + expected["path"])


def _copy_tree(base, output, inventory, already_read):
    seen, folded = set(), set()
    def visit(directory, prefix=""):
        with os.scandir(directory) as entries:
            children = sorted(entries, key=lambda entry: entry.name)
        for entry in children:
            name = _relative(prefix + entry.name)
            need(name.casefold() not in folded, "case_collision")
            folded.add(name.casefold())
            # Windows DirEntry.stat omits link count and file identity fields.
            info = Path(entry.path).lstat()
            if stat.S_ISDIR(info.st_mode):
                _ordinary(info, directory=True)
                (output / name).mkdir()
                visit(Path(entry.path), name + "/")
                continue
            _ordinary(info)
            need(name in inventory or name == MANIFEST, "base_tree_not_exact:" + name)
            seen.add(name)
            if name in already_read:
                need(_identity(info) == _identity(already_read[name]), "input_changed")
            else:
                _copy_verified(Path(entry.path), output / name, inventory[name], info)
    visit(base)
    need(seen == set(inventory) | {MANIFEST}, "base_tree_not_exact")


def _write(output, name, raw):
    path = source.plain(output / name)
    with path.open("xb") as stream:
        stream.write(raw)
    return _lock(name, raw)


def _generate_catalog(root, output):
    subprocess.run([sys.executable, str(root / "tools/release/generate-dependency-catalog.py"),
                    "--resource-root", str(output)], check=True)


def _seal(output, revision, approved, built_at):
    environment = dict(os.environ)
    environment.update(dict(zip(RELEASE_ENV, (built_at, revision, ",".join(approved)))))
    subprocess.run([str(output / HELPER), "seal", str(output)], env=environment, check=True)


def validate_derivation(base: Path, child: Path, *, base_build_id: str, base_manifest_sha256: str,
                        child_build_id: str, child_manifest_sha256: str, root=ROOT):
    """Validate the typed projection, not payload bytes or runtime acceptance.

    The caller must separately bind the child manifest to verified installer /
    companion payload bytes. This reads only control files and the raw worker;
    it is deliberately not another full native verify or a publication gate.
    """
    root = source.plain(Path(root).absolute()).resolve()
    base, child = _owned(base, root), _owned(child, root)
    need(base != child and not child.is_relative_to(base) and not base.is_relative_to(child), "roots_overlap")
    manifest, inventory, _ = _base_manifest(base, base_build_id, base_manifest_sha256)
    child_raw, _ = _read(child / MANIFEST)
    need(_sha(child_raw) == child_manifest_sha256, "child_manifest_pin_mismatch")
    sealed = _parse(child_raw)
    need(sealed.get("build_id") == child_build_id, "child_build_pin_mismatch")
    child_inventory = _locks(sealed.get("program_files"))
    need(child_inventory.keys() == inventory.keys() | {PROVENANCE}
         and all(child_inventory[name] == row for name, row in inventory.items() if name not in REPLACED),
         "sealed_inventory_not_exact")
    controls = {}
    for name in REPLACED:
        before, _ = _read(base / name, expected=inventory[name])
        after, _ = _read(child / name, expected=child_inventory[name])
        controls[name] = before, after
    old_inputs, current = (_parse(raw) for raw in controls[INPUTS])
    old_files, current_files = _source_delta(old_inputs, current, manifest, inventory)
    need(current_files[WORKER_SOURCE] == {**child_inventory[WORKER_PAYLOAD], "path": WORKER_SOURCE},
         "child_worker_source_mismatch")
    ast.parse(controls[WORKER_PAYLOAD][1].decode("utf-8-sig"))
    spec_raw, _ = _read(root / SPEC, expected=old_files[SPEC])
    _prove_raw_spec(spec_raw)
    previous = _sidecar(controls[SIDECAR][0], inventory, manifest["version"])
    updated = _sidecar(controls[SIDECAR][1], child_inventory, manifest["version"])
    need(updated == _replace_sidecar_row(previous, child_inventory[WORKER_PAYLOAD]), "sidecar_delta_not_single_worker")
    _catalog_projection(*controls[CATALOG], inventory[SIDECAR], child_inventory[SIDECAR])
    provenance_raw, _ = _read(child / PROVENANCE, expected=child_inventory[PROVENANCE])
    provenance = _parse(provenance_raw)
    need(isinstance(sealed.get("activation"), dict), "sealed_contract_changed")
    approved = sealed["activation"].get("validated_from_build_ids")
    _compatibility(manifest.get("activation", {}), base_build_id, approved)
    _preserved_contract(manifest, sealed, approved)
    plan = _plan(child, base_build_id, base_manifest_sha256, current, inventory, approved,
                 _packaging_changes(old_files, current_files))
    tool_raw, _ = _read(root / TOOL)
    need(provenance == _provenance(plan, base, old_inputs, old_files, current_files, inventory, child_inventory, tool_raw),
         "provenance_not_exact")
    return {"kind": "raw_worker_candidate_derivation_validation", "schema_version": 1,
        "status": "verified_metadata_and_inventory_projection", "base_build_id": base_build_id,
        "base_manifest_sha256": base_manifest_sha256, "child_build_id": child_build_id,
        "child_manifest_sha256": child_manifest_sha256, "provenance_sha256": child_inventory[PROVENANCE]["sha256"],
        "source_inputs_sha256": current["inputs_sha256"], "validated_from_build_ids": approved,
        "raw_worker": {"source_path": WORKER_SOURCE, "payload_path": WORKER_PAYLOAD,
                       "before": inventory[WORKER_PAYLOAD], "after": child_inventory[WORKER_PAYLOAD]},
        "unchanged_program_files": plan["reused_payload_files"], "unchanged_program_bytes": plan["reused_payload_bytes"],
        "runtime_acceptance_inherited": False, "compatibility_runtime_validated": False}


def derive(base: Path, output: Path, *, base_build_id: str, base_manifest_sha256: str,
           validated_from_build_ids: list[str], execute=False, root=ROOT):
    """Preflight by default. Execution preserves failed attempts; it never cleans a tree."""
    root = source.plain(Path(root).absolute()).resolve()
    base, output = _owned(base, root), _owned(output, root)
    need(base.is_dir() and not output.exists(), "new_candidate_required")
    need(not output.is_relative_to(base) and not base.is_relative_to(output), "roots_overlap")
    need(not any(name in os.environ for name in RELEASE_ENV), "inherited_release_environment")
    manifest, inventory, info = _base_manifest(base, base_build_id, base_manifest_sha256)
    activation = manifest.get("activation", {})
    _compatibility(activation, base_build_id, validated_from_build_ids)

    already_read, controls = {MANIFEST: info}, {}
    for name in REPLACED:
        controls[name], already_read[name] = _read(base / name, expected=inventory[name])
    old_inputs = _parse(controls[INPUTS])
    current = source.snapshot(root)
    old_files, current_files = _source_delta(old_inputs, current, manifest, inventory)
    worker_raw, _ = _read(root / WORKER_SOURCE, expected={**current_files[WORKER_SOURCE], "path": WORKER_SOURCE})
    ast.parse(worker_raw.decode("utf-8-sig"))
    spec_raw, _ = _read(root / SPEC, expected=old_files[SPEC])
    _prove_raw_spec(spec_raw)
    sidecar = _sidecar(controls[SIDECAR], inventory, manifest["version"])
    tool_raw, tool_info = _read(root / TOOL)
    plan = _plan(output, base_build_id, base_manifest_sha256, current, inventory, validated_from_build_ids,
                 _packaging_changes(old_files, current_files))
    if not execute:
        return plan

    print("[raw-worker-derivation] copy and verify reused payload bytes", file=sys.stderr, flush=True)
    output.mkdir(parents=True, exist_ok=False)
    _copy_tree(base, output, inventory, already_read)
    expected = {name: row for name, row in inventory.items() if name not in REPLACED}
    expected[WORKER_PAYLOAD] = _write(output, WORKER_PAYLOAD, worker_raw)
    expected[SIDECAR] = _write(output, SIDECAR, _json_bytes(_replace_sidecar_row(sidecar, expected[WORKER_PAYLOAD])))
    expected[INPUTS] = _write(output, INPUTS, _json_bytes(current))
    header = {"schema_version": 1, **{key: manifest[key] for key in HEADER_FIELDS}}
    _write(output, MANIFEST, _json_bytes(header))
    print("[raw-worker-derivation] generate dependency catalog", file=sys.stderr, flush=True)
    _generate_catalog(root, output)
    catalog_raw, _ = _read(output / CATALOG)
    _catalog_projection(controls[CATALOG], catalog_raw, inventory[SIDECAR], expected[SIDECAR])
    expected[CATALOG] = _lock(CATALOG, catalog_raw)
    need(source.snapshot(root) == current, "source_changed_during_derivation")
    need(_identity((root / TOOL).lstat()) == _identity(tool_info), "tool_changed_during_derivation")
    for name, before in already_read.items():
        need(_identity((base / name).lstat()) == _identity(before), "base_changed_during_derivation")
    provenance = _provenance(plan, base, old_inputs, old_files, current_files, inventory, expected, tool_raw)
    expected[PROVENANCE] = _write(output, PROVENANCE, _json_bytes(provenance))
    print("[raw-worker-derivation] normal maintenance seal; no runtime acceptance claimed", file=sys.stderr, flush=True)
    built_at = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
    _seal(output, current["source_revision"], validated_from_build_ids, built_at)
    sealed_raw, _ = _read(output / MANIFEST)
    sealed = _parse(sealed_raw)
    need(_locks(sealed.get("program_files")) == expected, "sealed_inventory_not_exact")
    _preserved_contract(manifest, sealed, validated_from_build_ids)
    need(sealed.get("built_at_utc") == built_at, "sealed_contract_changed")
    return {**plan, "status": "derived_sealed_not_runtime_accepted", "build_id": sealed["build_id"],
            "manifest_sha256": _sha(sealed_raw), "provenance_sha256": expected[PROVENANCE]["sha256"]}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    parser.add_argument("--base-build-id", required=True)
    parser.add_argument("--base-manifest-sha256", required=True)
    parser.add_argument("--validated-from-build-id", action="append", required=True)
    parser.add_argument("--execute", action="store_true", help="create, copy, catalog and seal; omit for read-only preflight")
    args = parser.parse_args(argv)
    try:
        report = derive(args.base_root, args.output_root, base_build_id=args.base_build_id,
            base_manifest_sha256=args.base_manifest_sha256, validated_from_build_ids=args.validated_from_build_id,
            execute=args.execute)
        print(json.dumps(report, sort_keys=True))
        return 0
    except (ValueError, OSError, KeyError, TypeError, SyntaxError, subprocess.CalledProcessError) as error:
        print(json.dumps({"status": "failed_attempt_preserved", "code": str(error)}))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
