"""Small proof-carrying derivation fixtures; no build, install or model execution."""
from copy import deepcopy
import hashlib
import importlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
derive = importlib.import_module("derive_raw_worker_candidate")
source = importlib.import_module("release_source_inputs")


def put(root, name, raw):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return path


def json_bytes(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


def disk_locks(root):
    return [derive._lock(path.relative_to(root).as_posix(), path.read_bytes())
            for path in sorted(root.rglob("*")) if path.is_file() and path.name != derive.MANIFEST]


@pytest.fixture
def candidate(tmp_path, monkeypatch):
    root = tmp_path / "repo"
    root.mkdir()
    subprocess.run(["git", "init", "-q", str(root)], check=True, capture_output=True)
    subprocess.run(["git", "-C", str(root), "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
                    "commit", "--allow-empty", "-qm", "fixture"], check=True, capture_output=True)
    put(root, derive.WORKER_SOURCE, b"def work():\n    return 'old'\n")
    put(root, "core/unrelated.py", b"value = 1\n")
    put(root, derive.SPEC, (ROOT / derive.SPEC).read_bytes())
    put(root, derive.TOOL, b"# fixture derivation tool, independently bound in provenance\n")
    old_inputs = source.snapshot(root)
    base = root / "build/base"
    base.mkdir(parents=True)
    for name, raw in {
        "yichen.exe": b"old desktop binary",
        derive.HELPER: b"old maintenance binary",
        "runtime/beichen-sidecar/beichen-sidecar.exe": b"old beichen binary without the worker in PYZ",
        "runtime/beichen-sidecar/_internal/payload.bin": b"old sidecar dependency",
        "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe": b"frozen workbench binary",
        derive.WORKER_PAYLOAD: (root / derive.WORKER_SOURCE).read_bytes(),
        derive.INPUTS: json_bytes(old_inputs),
        derive.CATALOG: json_bytes({"schema_version": 1, "old_catalog": True}),
    }.items():
        put(base, name, raw)
    sidecar_rows = [{"path": row["path"].removeprefix("runtime/beichen-sidecar/"),
                     "length": row["size_bytes"], "sha256": row["sha256"]}
                    for row in disk_locks(base) if row["path"].startswith("runtime/beichen-sidecar/")]
    sidecar = {"schema_version": 1, "runtime_id": "beichen-sidecar", "runtime_version": "0.1.1",
               "platform": "windows-x86_64", "packager": "pyinstaller-6.21.0", "files": sidecar_rows}
    put(base, derive.SIDECAR, json_bytes(sidecar))
    put(base, derive.CATALOG, json_bytes({"schema_version": 1, "sources": [
        derive._lock(derive.SIDECAR, (base / derive.SIDECAR).read_bytes())], "artifacts": ["unchanged"]}))
    manifest = {"schema_version": 2, "product": "\u6613\u8fb0", "version": "0.1.1", "platform": "windows-x86_64",
        "executable": "yichen.exe", "data_directory": "data", "distribution": "portable-release",
        "release_channel": "internal", "release_role": "update", "package_profile": "internal", "model_assets": "embedded",
        "temporary_auth_bypass_capable": False, "runtime_directories": ["runtime/maintenance", "runtime/beichen-sidecar"],
        "build_id": "a" * 64, "built_at_utc": "2026-11-03T00:00:00Z", "source_revision": old_inputs["source_revision"],
        "maintenance": {"schema_version": 3, "owner_contract": "unchanged"},
        "activation": {"schema_version": 1, "startup_protocol": 1, "maintenance_policy": "program_only_no_migration",
                       "selection": "whole_release", "validated_from_build_ids": ["b" * 64]},
        "program_files": disk_locks(base)}
    put(base, derive.MANIFEST, json_bytes(manifest))
    put(root, derive.WORKER_SOURCE, b"def work():\n    return 'new'\n")
    fixture = SimpleNamespace(root=root, base=base, output=root / "build/derived", manifest=manifest,
                              old_inputs=old_inputs, calls=[])

    def catalog(repo, output):
        fixture.calls.append("catalog")
        assert repo == root and not (output / derive.CATALOG).exists()
        catalog = source.read_json(base / derive.CATALOG)
        catalog["sources"] = [derive._lock(derive.SIDECAR, (output / derive.SIDECAR).read_bytes())]
        put(output, derive.CATALOG, json_bytes(catalog))

    def seal(output, revision, approved, built_at):
        fixture.calls.append("seal")
        assert (output / derive.HELPER).read_bytes() == (base / derive.HELPER).read_bytes()
        sealed = json.loads((output / derive.MANIFEST).read_bytes())
        assert sealed["schema_version"] == 1 and "build_id" not in sealed
        sealed.update(schema_version=2, built_at_utc=built_at, source_revision=revision,
                      maintenance=deepcopy(manifest["maintenance"]), activation=deepcopy(manifest["activation"]),
                      program_files=disk_locks(output))
        sealed["activation"]["validated_from_build_ids"] = approved
        sealed["build_id"] = hashlib.sha256(json_bytes(sealed)).hexdigest()
        put(output, derive.MANIFEST, json_bytes(sealed))

    monkeypatch.setattr(derive, "_generate_catalog", catalog)
    monkeypatch.setattr(derive, "_seal", seal)
    for name in derive.RELEASE_ENV:
        monkeypatch.delenv(name, raising=False)
    fixture.catalog, fixture.seal = catalog, seal
    return fixture


def run(fixture, *, execute=False, **overrides):
    arguments = {"base_build_id": fixture.manifest["build_id"],
                 "base_manifest_sha256": source.digest_file(fixture.base / derive.MANIFEST),
                 "validated_from_build_ids": ["b" * 64], "root": fixture.root, "execute": execute}
    arguments.update(overrides)
    return derive.derive(fixture.base, fixture.output, **arguments)


def refresh_manifest(fixture):
    put(fixture.base, derive.MANIFEST, json_bytes(fixture.manifest))


def refresh_lock(fixture, name):
    replacement = derive._lock(name, (fixture.base / name).read_bytes())
    fixture.manifest["program_files"] = [replacement if row["path"] == name else row
                                           for row in fixture.manifest["program_files"]]
    refresh_manifest(fixture)


def test_preflight_is_read_only_and_never_claims_payload_or_runtime_acceptance(candidate):
    report = run(candidate)
    assert not candidate.output.exists() and candidate.calls == []
    assert report["status"] == "preflight_only_payload_bytes_not_verified"
    assert report["source_delta"] == [derive.WORKER_SOURCE]
    assert report["runtime_acceptance_inherited"] is False
    assert report["compatibility_runtime_validated"] is False
    assert report["first_party_binaries_rebuilt"] is False


def test_four_packaging_changes_are_separate_and_do_not_expand_payload_derivation(candidate):
    for name in derive.PACKAGING_PATHS:
        put(candidate.root, name, b"# inert reviewed packaging-only change\n")
    preflight = run(candidate)
    assert preflight["source_delta"] == [derive.WORKER_SOURCE]
    changes = preflight["packaging_source_changes"]
    assert [row["path"] for row in changes] == sorted(derive.PACKAGING_PATHS)
    assert all(row["before"] is None and row["after"]["path"] == row["path"] for row in changes)
    assert preflight["packaging_recipe_and_runtime_acceptance_inherited"] is False
    result = run(candidate, execute=True)
    provenance = source.read_json(candidate.output / derive.PROVENANCE)
    assert provenance["packaging_source_changes"] == changes
    assert provenance["source_delta"] == [derive.WORKER_SOURCE]
    assert {row["after"]["path"] for row in provenance["regenerated_metadata"]} == derive.REPLACED - {derive.WORKER_PAYLOAD}
    validate(candidate, result)


def test_packaging_changes_cannot_hide_a_second_program_change(candidate):
    for name in derive.PACKAGING_PATHS:
        put(candidate.root, name, b"# inert packaging-only change\n")
    put(candidate.root, derive.SPEC, (candidate.root / derive.SPEC).read_bytes() + b"\n# unrelated program input change\n")
    with pytest.raises(ValueError, match="source_delta_not_single_worker"):
        run(candidate)
    assert not candidate.output.exists() and candidate.calls == []


@pytest.mark.parametrize("append_base", [False, True])
def test_derivation_reuses_exact_bytes_and_seals_only_the_finite_delta(candidate, append_base):
    before = {path.relative_to(candidate.base): path.read_bytes() for path in candidate.base.rglob("*") if path.is_file()}
    approved = ["b" * 64] + (["a" * 64] if append_base else [])
    report = run(candidate, execute=True, validated_from_build_ids=approved)
    assert candidate.calls == ["catalog", "seal"]
    assert report["status"] == "derived_sealed_not_runtime_accepted"
    assert report["build_id"] != candidate.manifest["build_id"]
    assert before == {path.relative_to(candidate.base): path.read_bytes() for path in candidate.base.rglob("*") if path.is_file()}
    new = json.loads((candidate.output / derive.MANIFEST).read_bytes())
    old = {row["path"]: row for row in candidate.manifest["program_files"]}
    changed = {row["path"] for row in new["program_files"] if row != old.get(row["path"])}
    assert changed == derive.REPLACED | {derive.PROVENANCE}
    assert new["maintenance"] == candidate.manifest["maintenance"]
    assert new["activation"]["validated_from_build_ids"] == approved
    for name in old.keys() - derive.REPLACED:
        assert (candidate.output / name).read_bytes() == (candidate.base / name).read_bytes()
        assert (candidate.output / name).stat().st_nlink == 1
        assert (candidate.output / name).stat().st_ino != (candidate.base / name).stat().st_ino
    provenance = json.loads((candidate.output / derive.PROVENANCE).read_bytes())
    assert provenance["status"] == "payload_derived_not_runtime_accepted"
    assert provenance["copied_payload_bytes_verified"] is True
    assert provenance["runtime_acceptance_inherited"] is False and provenance["new_runtime_acceptance_required"] is True
    assert provenance["compatibility_runtime_validated"] is False
    assert provenance["derivation_tool"]["sha256"] == source.digest_file(candidate.root / derive.TOOL)
    assert source.read_json(candidate.output / derive.INPUTS) == source.snapshot(candidate.root)
    updated = source.read_json(candidate.output / derive.SIDECAR)
    previous = source.read_json(candidate.base / derive.SIDECAR)
    assert {key: value for key, value in updated.items() if key != "files"} == {
        key: value for key, value in previous.items() if key != "files"}
    assert [row for row in updated["files"] if row not in previous["files"]] == [{
        "path": derive.WORKER_RELATIVE, "length": (candidate.root / derive.WORKER_SOURCE).stat().st_size,
        "sha256": source.digest_file(candidate.root / derive.WORKER_SOURCE)}]


@pytest.mark.parametrize("ids", [[], ["c" * 64], ["a" * 64], ["b" * 64, "c" * 64],
                                  ["a" * 64, "b" * 64], ["b" * 64, "a" * 64, "a" * 64]])
def test_only_original_sources_plus_optional_exact_base_build_are_declared(candidate, ids):
    with pytest.raises(ValueError, match="compatibility_expansion_forbidden"):
        run(candidate, validated_from_build_ids=ids)
    assert not candidate.output.exists()


@pytest.mark.parametrize("pin", ["base_build_id", "base_manifest_sha256"])
def test_both_external_base_pins_are_required(candidate, pin):
    with pytest.raises(ValueError, match="base_.*(invalid|mismatch)"):
        run(candidate, **{pin: "0" * 64})
    assert not candidate.output.exists()


@pytest.mark.parametrize("mutation", ["other_source", "added_source", "deleted_worker", "no_delta", "spec"])
def test_no_other_production_source_delta_is_allowed(candidate, mutation):
    if mutation == "other_source":
        put(candidate.root, "core/unrelated.py", b"value = 2\n")
    elif mutation == "added_source":
        put(candidate.root, "core/new.py", b"value = 1\n")
    elif mutation == "deleted_worker":
        (candidate.root / derive.WORKER_SOURCE).unlink()
    elif mutation == "no_delta":
        put(candidate.root, derive.WORKER_SOURCE, (candidate.base / derive.WORKER_PAYLOAD).read_bytes())
    else:
        with (candidate.root / derive.SPEC).open("ab") as stream:
            stream.write(b"\n# another build policy\n")
    with pytest.raises(ValueError, match="source_delta_not_single_worker"):
        run(candidate)
    assert not candidate.output.exists()


def test_snapshot_digest_and_base_raw_source_binding_are_checked(candidate):
    inputs = deepcopy(candidate.old_inputs)
    inputs["inputs_sha256"] = "0" * 64
    put(candidate.base, derive.INPUTS, json_bytes(inputs))
    refresh_lock(candidate, derive.INPUTS)
    with pytest.raises(ValueError, match="source_snapshot_digest_invalid"):
        run(candidate)


def test_base_raw_worker_must_be_the_frozen_source_bytes(candidate):
    put(candidate.base, derive.WORKER_PAYLOAD, b"unexpected = True\n")
    refresh_lock(candidate, derive.WORKER_PAYLOAD)
    with pytest.raises(ValueError, match="base_worker_source_mismatch"):
        run(candidate)


def test_base_beichen_manifest_must_project_every_sealed_sidecar_file_exactly(candidate):
    sidecar = source.read_json(candidate.base / derive.SIDECAR)
    sidecar["files"][0]["sha256"] = "0" * 64
    put(candidate.base, derive.SIDECAR, json_bytes(sidecar))
    refresh_lock(candidate, derive.SIDECAR)
    with pytest.raises(ValueError, match="sidecar_projection_not_exact"):
        run(candidate)


def test_worker_cannot_have_a_second_raw_or_compiled_payload(candidate):
    name = "runtime/other/sovits_worker.pyc"
    path = put(candidate.base, name, b"compiled worker")
    candidate.manifest["program_files"].append(derive._lock(name, path.read_bytes()))
    refresh_manifest(candidate)
    with pytest.raises(ValueError, match="worker_payload_not_unique"):
        run(candidate)


@pytest.mark.parametrize("replacement", [
    ('(str(project_root / "core/llm_core/local_deploy/sovits_worker.py"), "core/llm_core/local_deploy"),', ""),
    ('filter=lambda name: name != "core.llm_core.local_deploy.sovits_worker"', "filter=lambda name: True"),
    ('        "core.llm_core.local_deploy.sovits_worker",', ""),
    ("PYZ(analysis.pure)", "PYZ(analysis.scripts)"),
    ("    analysis.datas,", ""),
])
def test_spec_proof_requires_raw_data_and_both_pyz_exclusions(replacement):
    raw = (ROOT / derive.SPEC).read_text(encoding="utf-8")
    assert replacement[0] in raw
    with pytest.raises(ValueError, match="raw_data_spec_not_proven"):
        derive._prove_raw_spec(raw.replace(*replacement).encode())


@pytest.mark.parametrize("mutation", ["corrupt", "extra", "missing", "hardlink"])
def test_copy_rejects_changed_or_nonexact_base_before_seal(candidate, mutation):
    path = candidate.base / "runtime/beichen-sidecar/_internal/payload.bin"
    if mutation == "corrupt":
        path.write_bytes(b"corrupted dependency")
    elif mutation == "extra":
        put(candidate.base, "runtime/unsealed.bin", b"not in the sealed inventory")
    elif mutation == "missing":
        path.unlink()
    else:
        try:
            os.link(path, candidate.root / "second-link.bin")
        except OSError as error:
            pytest.skip(str(error))
    with pytest.raises(ValueError, match="base_file_changed|base_tree_not_exact|ordinary_file_required"):
        run(candidate, execute=True)
    assert candidate.calls == []


@pytest.mark.parametrize("name", ["../escape", "data/private.json", "runtime/resource-data/private.json", "x./file",
                                  "x/CON.txt", "x\\file", "x/file:stream", "x//file"])
def test_manifest_cannot_redirect_or_copy_personal_state(candidate, name):
    candidate.manifest["program_files"].append({"path": name, "size_bytes": 0, "sha256": "0" * 64})
    refresh_manifest(candidate)
    with pytest.raises(ValueError, match="path_invalid"):
        run(candidate)
    assert not candidate.output.exists()


@pytest.mark.parametrize("output", ["existing", "inside_base", "outside_build"])
def test_destination_is_create_only_owned_and_separate(candidate, output):
    if output == "existing":
        candidate.output.mkdir()
        put(candidate.output, "preserve.txt", b"existing")
    elif output == "inside_base":
        candidate.output = candidate.base / "nested"
    else:
        candidate.output = candidate.root / "elsewhere"
    with pytest.raises(ValueError, match="new_candidate_required|roots_overlap|root_not_owned"):
        run(candidate, execute=True)
    assert candidate.calls == []
    if output == "existing":
        assert (candidate.output / "preserve.txt").read_bytes() == b"existing"


def test_reparse_attributes_are_rejected_without_traversal():
    info = SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=0x400)
    with pytest.raises(ValueError, match="redirected_path"):
        derive._ordinary(info, directory=True)


def test_inherited_release_compatibility_environment_is_not_an_approval(candidate, monkeypatch):
    monkeypatch.setenv("YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS", "b" * 64)
    with pytest.raises(ValueError, match="inherited_release_environment"):
        run(candidate)


def test_source_change_during_copy_or_catalog_cannot_be_sealed(candidate, monkeypatch):
    def catalog(root, output):
        candidate.catalog(root, output)
        put(root, "core/unrelated.py", b"changed during derivation\n")
    monkeypatch.setattr(derive, "_generate_catalog", catalog)
    with pytest.raises(ValueError, match="source_changed_during_derivation"):
        run(candidate, execute=True)
    assert candidate.calls == ["catalog"]
    assert candidate.output.exists()
    assert "build_id" not in source.read_json(candidate.output / derive.MANIFEST)


@pytest.mark.parametrize("mutation", ["foreign_file", "maintenance", "activation", "reused_byte"])
def test_final_seal_must_preserve_contracts_and_exact_copied_locks(candidate, monkeypatch, mutation):
    def seal(output, revision, approved, built_at):
        if mutation == "foreign_file":
            put(output, "foreign.bin", b"not authorized")
        elif mutation == "reused_byte":
            put(output, "yichen.exe", b"changed after copy")
        candidate.seal(output, revision, approved, built_at)
        sealed = source.read_json(output / derive.MANIFEST)
        if mutation in {"maintenance", "activation"}:
            sealed[mutation]["unapproved"] = True
            put(output, derive.MANIFEST, json_bytes(sealed))
    monkeypatch.setattr(derive, "_seal", seal)
    with pytest.raises(ValueError, match="sealed_inventory_not_exact|sealed_contract_changed"):
        run(candidate, execute=True)


def test_production_finalization_uses_the_existing_catalog_and_copied_helper(monkeypatch, tmp_path):
    calls = []
    monkeypatch.setattr(derive.subprocess, "run", lambda arguments, **kwargs: calls.append((arguments, kwargs)))
    derive._generate_catalog(ROOT, tmp_path)
    derive._seal(tmp_path, "a" * 40, ["b" * 64, "c" * 64], "2026-11-03T00:00:00Z")
    assert calls[0] == ([sys.executable, str(ROOT / "tools/release/generate-dependency-catalog.py"),
                         "--resource-root", str(tmp_path)], {"check": True})
    arguments, options = calls[1]
    assert arguments == [str(tmp_path / derive.HELPER), "seal", str(tmp_path)]
    assert options["check"] is True
    assert options["env"]["YICHEN_RELEASE_VALIDATED_FROM_BUILD_IDS"] == "b" * 64 + "," + "c" * 64
    assert options["env"]["YICHEN_RELEASE_SOURCE_REVISION"] == "a" * 40


def test_duplicate_json_keys_and_case_colliding_inventory_are_not_normalized_away(candidate):
    with pytest.raises(ValueError, match="duplicate_json_key"):
        derive._parse(b'{"schema_version": 1, "schema_version": 2}')
    candidate.manifest["program_files"].append({**candidate.manifest["program_files"][0],
                                               "path": candidate.manifest["program_files"][0]["path"].upper()})
    refresh_manifest(candidate)
    with pytest.raises(ValueError, match="inventory_invalid"):
        run(candidate)


def validate(fixture, report, **overrides):
    arguments = {"base_build_id": fixture.manifest["build_id"],
        "base_manifest_sha256": source.digest_file(fixture.base / derive.MANIFEST),
        "child_build_id": report["build_id"], "child_manifest_sha256": report["manifest_sha256"], "root": fixture.root}
    arguments.update(overrides)
    return derive.validate_derivation(fixture.base, fixture.output, **arguments)


def rebind_child(fixture, report):
    sealed = source.read_json(fixture.output / derive.MANIFEST)
    sealed["program_files"] = disk_locks(fixture.output)
    sealed["build_id"] = hashlib.sha256(json_bytes(sealed)).hexdigest()
    put(fixture.output, derive.MANIFEST, json_bytes(sealed))
    report.update(build_id=sealed["build_id"], manifest_sha256=source.digest_file(fixture.output / derive.MANIFEST))


def test_readonly_validator_binds_all_projection_evidence_without_runtime_rehash(candidate, monkeypatch):
    report = run(candidate, execute=True, validated_from_build_ids=["b" * 64, "a" * 64])
    before = {path.relative_to(candidate.root): path.read_bytes()
              for path in candidate.root.rglob("*") if path.is_file() and ".git" not in path.parts}
    original_read = derive._read
    def small_read(path, **arguments):
        assert path.name not in {"yichen.exe", "yichen-updater.exe", "beichen-sidecar.exe", "payload.bin"}
        return original_read(path, **arguments)
    monkeypatch.setattr(derive, "_read", small_read)
    monkeypatch.setattr(source, "snapshot", lambda _: pytest.fail("validation must use sealed snapshots, not mutable current source"))
    proof = validate(candidate, report)
    assert proof["status"] == "verified_metadata_and_inventory_projection"
    assert proof["child_build_id"] == report["build_id"]
    assert proof["provenance_sha256"] == report["provenance_sha256"]
    assert proof["validated_from_build_ids"] == ["b" * 64, "a" * 64]
    assert proof["raw_worker"]["after"]["sha256"] == source.digest_file(candidate.root / derive.WORKER_SOURCE)
    assert proof["runtime_acceptance_inherited"] is False and proof["compatibility_runtime_validated"] is False
    assert candidate.calls == ["catalog", "seal"]
    assert before == {path.relative_to(candidate.root): path.read_bytes()
                      for path in candidate.root.rglob("*") if path.is_file() and ".git" not in path.parts}


@pytest.mark.parametrize("pin", ["child_build_id", "child_manifest_sha256"])
def test_readonly_validator_requires_exact_child_pins(candidate, pin):
    report = run(candidate, execute=True)
    with pytest.raises(ValueError, match="child_.*pin_mismatch"):
        validate(candidate, report, **{pin: "0" * 64})


@pytest.mark.parametrize("mutation", ["source_delta", "worker", "sidecar", "catalog", "provenance", "reused_lock", "extra_file"])
def test_validator_does_not_trust_provenance_booleans_or_resealed_unrelated_changes(candidate, mutation):
    report = run(candidate, execute=True)
    if mutation == "source_delta":
        inputs = source.read_json(candidate.output / derive.INPUTS)
        next(row for row in inputs["files"] if row["path"] == "core/unrelated.py")["sha256"] = "c" * 64
        inputs["inputs_sha256"] = derive._sha(derive._canonical({key: value for key, value in inputs.items() if key != "inputs_sha256"}))
        put(candidate.output, derive.INPUTS, json_bytes(inputs))
    elif mutation == "worker":
        put(candidate.output, derive.WORKER_PAYLOAD, b"def work():\n    return 'other change'\n")
    elif mutation == "sidecar":
        sidecar = source.read_json(candidate.output / derive.SIDECAR)
        sidecar["packager"] = "other-packager"
        put(candidate.output, derive.SIDECAR, json_bytes(sidecar))
    elif mutation == "catalog":
        catalog = source.read_json(candidate.output / derive.CATALOG)
        catalog["artifacts"] = ["unapproved new dependency"]
        put(candidate.output, derive.CATALOG, json_bytes(catalog))
    elif mutation == "provenance":
        provenance = source.read_json(candidate.output / derive.PROVENANCE)
        provenance["runtime_acceptance_inherited"] = True
        put(candidate.output, derive.PROVENANCE, json_bytes(provenance))
    elif mutation == "reused_lock":
        put(candidate.output, "yichen.exe", b"another desktop binary")
    else:
        put(candidate.output, "foreign.bin", b"another overlay")
    rebind_child(candidate, report)
    with pytest.raises(ValueError, match="source_delta_not_single_worker|child_worker_source_mismatch|sidecar_delta_not_single_worker|"
                       "catalog_delta_not_single_sidecar_source|provenance_not_exact|sealed_inventory_not_exact"):
        validate(candidate, report)


def test_catalog_generator_cannot_change_unrelated_dependency_semantics(candidate, monkeypatch):
    def catalog(root, output):
        candidate.catalog(root, output)
        value = source.read_json(output / derive.CATALOG)
        value["artifacts"] = ["unapproved"]
        put(output, derive.CATALOG, json_bytes(value))
    monkeypatch.setattr(derive, "_generate_catalog", catalog)
    with pytest.raises(ValueError, match="catalog_delta_not_single_sidecar_source"):
        run(candidate, execute=True)
    assert candidate.calls == ["catalog"]
