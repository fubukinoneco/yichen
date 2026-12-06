from __future__ import annotations

import importlib
import importlib.util
import json
from pathlib import Path

import pytest

from tests.release.test_builtin_model_assets import FIXTURE_MODELS, source_fixture
from tests.release.test_signed_update import MODULE as update, candidate, lock
from tools.release import builtin_model_assets as models
from tools.release import furnace_release_assets as policy
from tools.release import windows_command_sandbox_assets as commands
from tools.release import windows_powershell_assets as powershell
from tools.release.release_source_inputs import ROOT, selected


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"tools/release/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


stager = load("stage-furnace-openmp")
generator = load("generate-dependency-catalog")
delta = importlib.import_module("prepare-file-delta")


def encoded(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def dump(root, name, data):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return lock(name, data)


scope = {"version": "0.2.1", "platform": "windows-x86_64", "package_profile": "internal",
         "distribution": "portable-release", "model_assets": "embedded", "release_channel": "internal",
         "release_role": "update", "temporary_auth_bypass_capable": False}


def snapshot_rows():
    return [lock(path, (ROOT / path).read_bytes()) for path in [policy.ASSET_SOURCE, policy.OPENMP_PIN,
        *(f"{policy.QWEN_NOTICE_SOURCE}/{Path(row['path']).name}"
          for row in [*policy.qwen_notice_locks(), *policy.openmp_notices(ROOT)])]]


def add_powershell(manifest, catalog):
    artifact = powershell._artifact(2)
    catalog["artifacts"].append(artifact)
    manifest.setdefault("runtime_directories", []).append(powershell.SLOT)
    manifest["program_files"].extend(artifact["probe"]["files"])


def test_projection_changes_only_loader_row_and_binds_source_not_cache():
    original, raw_before, locks_before = policy._reviewer(ROOT, False)
    candidate_manifest, raw_after, locks_after = policy._reviewer(ROOT, True)
    assert raw_before == (ROOT / policy.ASSET_SOURCE).read_bytes() != raw_after
    assert locks_after["local-llm-weights"] == locks_before["local-llm-weights"]
    assert [row["path"] for row, prior in zip(locks_after["llama-runtime"], locks_before["llama-runtime"], strict=True)
            if row != prior] == [policy.FURNACE_MANIFEST, policy.OPENMP_INNER]
    index = next(i for i, row in enumerate(candidate_manifest["runtime"]["files"]) if row["path"] == policy.OPENMP_NAME)
    assert {key: original["runtime"]["files"][index][key] for key in ("size", "sha256")} == {
        "size": policy.STOCK_OPENMP["size_bytes"], "sha256": policy.STOCK_OPENMP["sha256"]}
    candidate_manifest["runtime"]["files"][index] = original["runtime"]["files"][index]
    assert candidate_manifest == original
    rows = snapshot_rows()
    assert all(selected(row["path"]) for row in rows)
    assert selected("tools/release/stage-furnace-openmp.py") and not selected(policy.OPENMP_CACHE)
    policy.assert_openmp_snapshot(ROOT, {"files": rows})
    with pytest.raises(ValueError, match="snapshot_not_bound"):
        policy.assert_openmp_snapshot(ROOT, {"files": [row for row in rows if row["path"] != policy.OPENMP_PIN]})


@pytest.fixture
def approved(tmp_path):
    (tmp_path / "build").mkdir()
    _, manifest, catalog = candidate(tmp_path / "build", "internal")
    data, locks = policy.canonical_reviewer(ROOT, llvm_openmp=True)
    weights = locks["local-llm-weights"]
    locks["llama-runtime"].extend(policy.openmp_companions(ROOT))
    manifest.update(scope, program_files=[*manifest["program_files"], *(row.copy() for row in locks["llama-runtime"]),
        *policy.qwen_notice_locks()])
    pin = policy.openmp_pin(ROOT)
    catalog["artifacts"] = [row for row in catalog["artifacts"] if row["id"] not in locks]
    catalog["artifacts"] += [{"id": identifier, "packaging_preference": "must_bundle", "startup_required": False,
        "probe": {"kind": "locked_files", "files": rows, "required_paths": [row["path"] for row in rows]}}
        for identifier, rows in locks.items()]
    llama = next(row for row in catalog["artifacts"] if row["id"] == "llama-runtime")
    llama.update(license="MIT AND (Apache-2.0 WITH LLVM-exception)", source_urls=[data["runtime"]["archive"]["url"],
                 pin["installer"]["url"], pin["license_source"]["url"]])
    return manifest, catalog, weights


@pytest.mark.parametrize("version", ["0.2.1", "0.2.2"])
def test_exact_bundled_furnace_can_plan_framework_only_delta(approved, tmp_path, version):
    manifest, catalog, weights = approved
    manifest["version"] = version
    if version == "0.2.2":
        with pytest.raises(ValueError, match="windows_powershell_required"):
            update.admit_layout(manifest, catalog, signing=True, model_rows=weights)
        add_powershell(manifest, catalog)
    for signing in (True, False):
        with pytest.raises(ValueError, match="command_sandbox_catalog_lock_missing"):
            update.admit_layout(manifest, catalog, signing=signing, model_rows=weights)

    sandbox = commands.artifact(*commands.load_source())
    tools = commands.tool_artifact()
    catalog["artifacts"].append(sandbox)
    with pytest.raises(ValueError, match="command_sandbox_sealed_inventory_mismatch"):
        update.admit_layout(manifest, catalog, signing=True, model_rows=weights)
    catalog["artifacts"].append(tools)
    manifest.setdefault("runtime_directories", []).extend([commands.SLOT, commands.tools.TOOLS_SLOT])
    manifest["program_files"].extend([
        *sandbox["probe"]["files"], *tools["probe"]["files"], *commands._symphonia_locks(commands.SYMPHONIA_DOCS),
        *({"path": f"{commands.tools.NODE_SLOT}/{name}", "size_bytes": binding.size, "sha256": binding.sha256}
          for name, binding in commands.tools.NODE_LOCKS.items()),
    ])
    for signing in (True, False):
        update.admit_layout(manifest, catalog, signing=signing, model_rows=weights)

    # Exercise the real attachment planner using pinned inventories and small
    # metadata fixtures, without copying model bytes or creating a signature.
    root = tmp_path / "build/candidate"
    rows = list(weights)
    for artifact in catalog["artifacts"]:
        role = artifact["id"].removeprefix("speech-").removesuffix("-weights")
        if role in FIXTURE_MODELS:
            entry = lock(FIXTURE_MODELS[role], b"optional model fixture")
            rows.append(entry)
            artifact["probe"].update(files=[entry], required_paths=[entry["path"]])
    rows.sort(key=lambda row: row["path"])
    manifest["program_files"] = [row for row in manifest["program_files"]
                                 if not row["path"].startswith("models/") and row["path"] != update.CATALOG]
    manifest["program_files"].extend([
        dump(root, update.CATALOG, encoded(catalog)),
        dump(root, models.SOURCE_CATALOG, encoded(source_fixture(rows))),
        dump(root, models.MODEL_CATALOG, encoded({"schema_version": 1, "kind": models.ASSET_KIND, "files": rows})),
        dump(root, policy.SOURCE_SNAPSHOT, encoded({"files": snapshot_rows()})),
    ])
    manifest.update(product="\u6613\u8fb0", executable="yichen.exe", data_directory="data")
    dump(root, update.MANIFEST, encoded(manifest))
    result = delta.plan(root, root=tmp_path)
    assert result["target"]["version"] == version
    assert not result["payload_verified"] and not result["publishable"]
    assert result["file_count"] == len(manifest["program_files"])
    assert result["payload_size_bytes"] == sum(row["size_bytes"] for row in manifest["program_files"])


@pytest.mark.parametrize("mutation,error", [
    ("old_inner", "unapproved_alias_or_bytes"), ("old_outer", "unapproved_alias_or_bytes"),
    ("missing_outer", "sealed_members_required"), ("stock_hidden", "unapproved_alias_or_bytes"),
    ("stock_archive", "unapproved_alias_or_bytes"), ("same_binary_duplicate", "unapproved_alias_or_bytes"),
    ("extra_alias", "unapproved_alias_or_bytes"), ("inexact_notice", "sealed_members_required"),
    ("unsealed_qwen_notice", "qwen_notices_not_sealed"), ("catalog_license", "catalog_provenance_required"),
    ("catalog_source", "catalog_provenance_required"), ("catalog_archive", "catalog_provenance_required"),
    ("wrong_version", "requires_internal_installer"),
    ("wrong_platform", "requires_internal_installer"), ("wrong_role", "requires_internal_installer"),
    ("missing_weights", "model_split_required"), ("weights_changed", "required_bundled_asset_lock_mismatch"),
    ("hidden_reviewer", "reviewer_inventory_invalid"),
])
def test_admission_refuses_wrong_furnace_bytes_or_scope(approved, mutation, error):
    manifest, catalog, weights = approved
    files = manifest["program_files"]
    item = lambda key: next(row for row in files if row["path"] == key)
    llama = next(row for row in catalog["artifacts"] if row["id"] == "llama-runtime")
    if mutation in {"old_inner", "old_outer"}:
        item(policy.OPENMP_INNER if mutation == "old_inner" else policy.OPENMP_OUTER).update(policy.STOCK_OPENMP)
    elif mutation == "missing_outer":
        files.remove(item(policy.OPENMP_OUTER))
    elif mutation == "stock_hidden":
        files.append({"path": "runtime/backup/payload.dat", **policy.STOCK_OPENMP})
    elif mutation == "stock_archive":
        files.append({"path": "runtime/backup/runtime.dat", "size_bytes": 18016524, "sha256": policy.STOCK_LLAMA_ARCHIVE})
    elif mutation == "same_binary_duplicate":
        files.append({**item(policy.OPENMP_OUTER), "path": "runtime/backup/openmp.dll"})
    elif mutation == "extra_alias":
        files.append(lock("runtime/other/LIBOMP.DLL", b"unknown"))
    elif mutation == "inexact_notice":
        item(policy.openmp_notices(ROOT)[0]["path"])["sha256"] = "a" * 64
    elif mutation == "unsealed_qwen_notice":
        files.remove(item(policy.qwen_notice_locks()[0]["path"]))
    elif mutation == "catalog_license":
        llama["license"] = "MIT"
    elif mutation == "catalog_source":
        llama["source_urls"].pop()
    elif mutation == "catalog_archive":
        llama.update(archive_sha256=policy.STOCK_LLAMA_ARCHIVE, compressed_size_bytes=18016524)
    elif mutation == "wrong_version":
        manifest["version"] = "0.2.2-rc.1"
        add_powershell(manifest, catalog)
    elif mutation == "wrong_platform":
        manifest["platform"] = "windows-arm64"
    elif mutation == "wrong_role":
        manifest["release_role"] = "baseline"
    elif mutation == "missing_weights":
        weights = []
    elif mutation == "weights_changed":
        weights = [{**weights[0], "sha256": "f" * 64}]
    else:
        for artifact in catalog["artifacts"]:
            if artifact["id"] in policy.REVIEWER_IDS:
                artifact["packaging_preference"] = "optional_external"
    with pytest.raises(ValueError, match=error):
        update.admit_layout(manifest, catalog, signing=True, model_rows=weights)


@pytest.fixture
def actual_bytes(monkeypatch, tmp_path):
    # The assembly test exercises identical mechanics with tiny stand-ins, not redistributed executables.
    old, new = b"original-debug", b"reviewed-replacement"
    old_bytes = {key: val for key, val in lock("ignored", old).items() if key != "path"}
    new_bytes = {key: val for key, val in lock("ignored", new).items() if key != "path"}
    for module in (policy, stager):
        monkeypatch.setattr(module, "STOCK_OPENMP", old_bytes)
    source = tmp_path / "repo"
    staged = tmp_path / "candidate"
    source_manifest, _, _ = policy._reviewer(ROOT, False)
    members = source_manifest["runtime"]["files"]
    survivor = next(row for row in members if row["path"] == "llama-server.exe")
    orig = next(row for row in members if row["path"] == policy.OPENMP_NAME)
    for row, payload in ((orig, old), (survivor, b"b10082")):
        row.update(size=len(payload), sha256=lock("unused", payload)["sha256"])
    source_manifest["runtime"]["files"] = [orig, survivor]
    source_manifest["notices"] = []
    source_row = dump(source, policy.ASSET_SOURCE, encoded(source_manifest))
    monkeypatch.setattr(policy, "_STOCK_MANIFEST_SHA256", source_row["sha256"])
    pin = policy.openmp_pin(ROOT)
    pin["library"].update(new_bytes)
    pin_row = dump(source, policy.OPENMP_PIN, encoded(pin))
    monkeypatch.setattr(policy, "OPENMP_PIN_SHA256", pin_row["sha256"])
    monkeypatch.setattr(policy, "OPENMP_PIN_SIZE", pin_row["size_bytes"])
    dump(source, policy.OPENMP_CACHE, new)
    notices = [*policy.openmp_notices(source), *policy.qwen_notice_locks()]
    source_inputs = [pin_row, source_row]
    for row in notices:
        path = f"{policy.QWEN_NOTICE_SOURCE}/{Path(row['path']).name}"
        source_inputs.append(dump(source, path, (ROOT / path).read_bytes()))
    stock = policy.canonical_reviewer(source)[1]["llama-runtime"]
    untouched, = (row for row in stock if row["path"].endswith("llama-server.exe"))
    dump(staged, untouched["path"], b"b10082")
    dump(staged, policy.OPENMP_INNER, old)
    outer = dump(staged, policy.OPENMP_OUTER, old)
    dump(staged, policy.FURNACE_MANIFEST, encoded(source_manifest))
    payload = [*stock, outer]
    dump(staged, stager.SIDECAR, encoded({"schema_version": 1, "runtime_id": "beichen-sidecar", "platform": "windows-x86_64",
        "files": [{"path": row["path"].removeprefix(stager.SIDECAR_ROOT + "/"), "length": row["size_bytes"], "sha256": row["sha256"]}
                  for row in payload]}))
    dump(staged, stager.MANIFEST, encoded({"schema_version": 1, **scope}))
    return source, staged, source_inputs, old, new, untouched


@pytest.mark.parametrize(("version", "role"), [("0.2.1", "update"), ("0.2.2", "baseline")])
def test_assembly_and_final_readback_keep_other_runtime_files_unchanged(actual_bytes, monkeypatch, version, role):
    source, staged, source_inputs, _, new, untouched = actual_bytes
    monkeypatch.setattr(generator, "REPO", source)
    package = {**scope, "version": version, "release_role": role}
    assert policy.uses_llvm_openmp(package)
    dump(staged, stager.MANIFEST, encoded({"schema_version": 1, **package}))
    result = stager.stage(staged, source)
    assert result["replacements"] == sorted([policy.OPENMP_INNER, policy.OPENMP_OUTER])
    assert (staged / policy.OPENMP_INNER).read_bytes() == (staged / policy.OPENMP_OUTER).read_bytes() == new
    weights = policy.MODEL_PATH
    weight_lock = dump(staged, weights, b"fake_gguf")
    canonical = policy.canonical_reviewer(source, llvm_openmp=True)[1]
    canonical["local-llm-weights"] = [weight_lock]
    beichen, _ = stager.sidecar_inventory(staged)
    sides = {"beichen-sidecar": beichen, "llm-workbench-sidecar": {"files": []}}
    generator.validate_reviewer_layout(staged, canonical, sides, {"schema_version": 1, **package},
                                       schema_version=2, check=False, llvm_openmp=True)
    files = [*canonical["llama-runtime"], policy.openmp_replacements(source)[policy.OPENMP_OUTER], *policy.openmp_notices(source),
             lock(stager.SIDECAR, (staged / stager.SIDECAR).read_bytes()),
             dump(staged, policy.SOURCE_SNAPSHOT, encoded({"files": source_inputs}))]
    dump(staged, stager.MANIFEST, encoded({"schema_version": 2, **package, "build_id": "b" * 64,
        "activation": {"startup_protocol": 2}, "program_files": files}))
    assert stager.check_seal(staged, source)["status"] == "sealed_021_furnace_openmp_verified"
    dump(staged, untouched["path"], b"tamper")
    with pytest.raises(ValueError, match="furnace_member_changed:llama-server.exe"):
        stager.check_seal(staged, source)


@pytest.mark.parametrize("tamper", ["dll", "license"])
def test_wrong_source_stops_before_any_dll_modification(actual_bytes, tamper):
    source, staged, _, old, new, _ = actual_bytes
    if tamper == "dll":
        dump(source, policy.OPENMP_CACHE, new[:-1] + b"!")
    else:
        path = source / policy.QWEN_NOTICE_SOURCE / "LLVM-OpenMP-20.1.8-LICENSE.txt"
        path.write_bytes(b"!" + path.read_bytes()[1:])
    with pytest.raises(ValueError, match="furnace_member_changed"):
        stager.stage(staged, source)
    assert (staged / policy.OPENMP_INNER).read_bytes() == (staged / policy.OPENMP_OUTER).read_bytes() == old
