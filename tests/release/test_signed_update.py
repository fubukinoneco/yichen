from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import zipfile

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "tools/release/prepare-signed-update.py"
sys.path.insert(0, str(SCRIPT.parent))
from tests.release.fixtures.maintenance_gate_v2 import add_sealed_inputs, frozen_inputs, write_inert_receipt
from tests.release.fixtures.furnace_reviewer import stage_reviewer

SPEC = importlib.util.spec_from_file_location("signed_update", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)
CPU_ROOT = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal"
LLAMA_PATH = "runtime/llm-workbench-sidecar/_internal/runtime/llama-server.exe"


def lock(path, content):
    return {"path": path, "size_bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}


def candidate(tmp_path, profile="test"):
    root = tmp_path / "candidate"
    root.mkdir()
    names = ["yichen.exe", "runtime/maintenance/yichen-updater.exe", "runtime/maintenance/dependencies.json",
             "runtime/ocr-runtime/baseline.bin", "models/tts.bin", "models/stt.bin", "models/sovits.bin"]
    content = b"synthetic non executable"
    artifacts = [{"id": "llama-runtime", "packaging_preference": "optional_external",
                  "probe": {"kind": "locked_files", "files": [lock(LLAMA_PATH, content)]}}]
    for identifier, path in zip(("ocr-runtime", "speech-tts", "speech-stt", "sovits-weights"), names[-4:]):
        probe = {"kind": "release_prefix", "required_paths": [path]} if identifier == "ocr-runtime" else {
            "kind": "locked_files", "required_paths": [path], "files": [lock(path, content)]}
        artifacts.append({"id": identifier, "packaging_preference": "must_bundle", "probe": probe})
    catalog = {"schema_version": 2, "artifacts": artifacts}
    names.extend((f"{CPU_ROOT}/runtime.json", *MODULE.MAINTENANCE_ENTRYPOINTS))
    for name in names:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    catalog_bytes = json.dumps(catalog).encode("utf-8")
    (root / MODULE.CATALOG).write_bytes(catalog_bytes)
    manifest = {"schema_version": 2, "version": "0.1.2", "build_id": "b" * 64,
                "package_profile": profile, "temporary_auth_bypass_capable": False,
                "activation": {"validated_from_build_ids": ["a" * 64], "startup_protocol": 2},
                "program_files": [*(lock(name, content) for name in names), lock(MODULE.CATALOG, catalog_bytes)]}
    (root / "yichen-release-manifest.json").write_text(json.dumps(manifest))
    return root, manifest, catalog


@pytest.mark.parametrize("name", [
    "runtime/.secrets/signing.bin", "nested/.SSH/config", "runtime/OWNER.YID",
    "runtime/ocr-runtime/python-runtime/identity.Key", "nested/member.p12. ",
])
def test_private_member_stops_update_before_archive_or_delta(tmp_path, name):
    _, manifest, catalog = candidate(tmp_path)
    manifest["program_files"].append(lock(name, b"synthetic"))
    with pytest.raises(ValueError, match="release.private_program_member"):
        MODULE.admit_layout(manifest, catalog)


def add_powershell_fixture(root, manifest, catalog, monkeypatch):
    from tools.release import windows_powershell_assets as powershell

    payload = b"synthetic PowerShell archive fixture"
    row = lock(f"{powershell.SLOT}/{powershell.NAME}", payload)
    fixture_pin = {**powershell.pin(), "archive": row}
    monkeypatch.setattr(powershell, "pin", lambda: fixture_pin)
    monkeypatch.setattr(powershell, "ARCHIVE", type(powershell.ARCHIVE)(row["size_bytes"], row["sha256"]))
    path = root / row["path"]
    path.parent.mkdir()
    path.write_bytes(payload)
    manifest.setdefault("runtime_directories", []).append(powershell.SLOT)
    catalog["artifacts"].append(powershell._artifact(2))
    catalog_bytes = json.dumps(catalog).encode("utf-8")
    (root / MODULE.CATALOG).write_bytes(catalog_bytes)
    manifest["program_files"] = [*(item for item in manifest["program_files"] if item["path"] != MODULE.CATALOG),
                                 row, lock(MODULE.CATALOG, catalog_bytes)]
    return row["path"], payload


@pytest.mark.parametrize("evidence", ["missing", "stale", "passed"])
def test_internal_archive_or_signing_requires_gate_for_the_sealed_source_inputs(tmp_path, monkeypatch, evidence):
    root, manifest, _ = candidate(tmp_path, "internal")
    frozen = frozen_inputs()
    add_sealed_inputs(root, manifest, frozen)
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    receipt = None if evidence == "missing" else write_inert_receipt(
        tmp_path, frozen_inputs(b"old source") if evidence == "stale" else frozen)
    verify = MODULE.verify_candidate_receipt
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *a, **kw: verify(*a, root=tmp_path, **kw))
    output = tmp_path / "out"
    key = tmp_path / "external.key"
    key.write_bytes(b"not a secret")
    calls = []

    def inert_child(args, **_kwargs):
        calls.append(args)
        if "-x" in args:
            Path(args[args.index("-x") + 1]).write_bytes(b"fixture signature")

    monkeypatch.setattr(MODULE.subprocess, "run", inert_child)
    args = (root, output, "reviewed notice", [], None, tmp_path / "signer.exe", key)
    if evidence != "passed":
        expected = "receipt_required" if evidence == "missing" else "source_inputs_mismatch"
        with pytest.raises(ValueError, match=expected):
            MODULE.prepare(*args, maintenance_gate_receipt=receipt)
        assert not output.exists() and not calls
    else:
        result = MODULE.prepare(*args, maintenance_gate_receipt=receipt)
        assert result["signature_created"] and len(calls) == 2
        proof = result["maintenance_gate"]
        assert proof["source_inputs_sha256"] == frozen["inputs_sha256"]
        assert proof["candidate_manifest_sha256"] == hashlib.sha256((root / MODULE.MANIFEST).read_bytes()).hexdigest()
        assert "maintenance_gate" not in json.loads((output / "update.json").read_bytes())


def test_unsigned_preparation_is_explicit_and_one_logical_archive(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    calls = []
    monkeypatch.setattr(MODULE.subprocess, "run", lambda args, **kw: calls.append(args))
    result = MODULE.prepare(root, tmp_path / "out", "Reviewed notice", [], None, None, None)
    assert result["signature_created"] is False
    assert result["publishable"] is False
    note = json.loads((tmp_path / "out/update.json").read_text())
    monkeypatch.setattr(MODULE, "_verify_archive_members", lambda *_a: pytest.fail("Builder decoded the archive again."))
    descriptor = MODULE.check_installer_archive(root, tmp_path / "out")
    assert descriptor["program"] == note["program"]
    assert descriptor["manifest_sha256"] == note["manifest_sha256"]
    receipt = json.loads((tmp_path / "out" / MODULE.ARCHIVE_VERIFICATION).read_bytes())
    assert receipt["descriptor_sha256"] == descriptor["descriptor_sha256"]
    assert note["official_provider_ids"] == MODULE.OFFICIAL_IDS
    assert note["user_data_changes"] == []
    assert note["program"]["format"] == "zip"
    assert len(note["program"]["parts"]) == 1
    assert calls[0][1] == "verify"
    with zipfile.ZipFile(tmp_path / "out/program.zip") as archive:
        assert "yichen-release-manifest.json" in archive.namelist()


def test_formal_archive_preserves_both_setup_sources_but_signs_repair_only_baseline(tmp_path, monkeypatch):
    from tools.release.formal_upgrade_policy import FormalUpgradePolicy, _digest

    root, manifest, _ = candidate(tmp_path, "internal")
    support = {"fixture": "synthetic support"}
    policy = FormalUpgradePolicy(("1" * 64, "2" * 64), _digest(support))
    manifest.update(version="0.2.0", release_channel="internal", release_role="update", distribution="portable-release",
                    maintenance=support)
    manifest["activation"]["validated_from_build_ids"] = policy.candidate_sources
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    monkeypatch.setattr(MODULE, "load_policy", lambda _root: policy)
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *_a, **_kw: {"fixture": True})
    signer, key = tmp_path / "minisign.exe", tmp_path / "external-test-key"
    signer.write_bytes(b"inert signer")
    key.write_bytes(b"inert test key")

    def inert_child(args, **_kwargs):
        if args[0] == str(signer):
            Path(args[args.index("-x") + 1]).write_bytes(b"inert signature")

    monkeypatch.setattr(MODULE.subprocess, "run", inert_child)
    output = tmp_path / "out"
    with pytest.raises(ValueError, match="formal_online_sources_mismatch"):
        MODULE.prepare(root, output, "notice", [], None, signer, key, online_sources=policy.candidate_sources)
    assert not output.exists()
    assert MODULE.prepare(root, output, "notice", [], None, signer, key)["signature_created"]
    note = json.loads((output / "update.json").read_bytes())
    assert note["supported_sources"] == []
    assert "source_manifest_sha256" not in note
    with zipfile.ZipFile(output / "program.zip") as archive:
        assert json.loads(archive.read(MODULE.MANIFEST))["activation"]["validated_from_build_ids"] == policy.candidate_sources


@pytest.mark.parametrize(("validated", "online", "signed_sources"), [
    (["1" * 64, "2" * 64], None, ["1" * 64, "2" * 64]),
    (["1" * 64, "2" * 64], ["2" * 64], ["2" * 64]),
    (["1" * 64], [], []),
    ([], None, []),
])
def test_future_release_signs_only_selected_online_edges_or_repairs(tmp_path, monkeypatch, validated, online, signed_sources):
    root, manifest, catalog = candidate(tmp_path)
    manifest["version"] = "0.3.1"
    manifest["activation"]["validated_from_build_ids"] = validated
    # Test the actual inventory/catalog requirement with a tiny fixture
    # instead of adding a large production ZIP to every signing test case.
    member, payload = add_powershell_fixture(root, manifest, catalog, monkeypatch)
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    key = tmp_path / "key"
    key.write_bytes(b"inert fixture key")

    def child(args, **_kwargs):
        if "-x" in args:
            Path(args[args.index("-x") + 1]).write_bytes(b"inert signature")

    monkeypatch.setattr(MODULE.subprocess, "run", child)
    output = tmp_path / "out"
    assert MODULE.prepare(root, output, "notice", [], None, tmp_path / "signer.exe", key,
                          online_sources=online)["signature_created"]
    note = json.loads((output / "update.json").read_bytes())
    assert note["version"] == "0.3.1" and note["supported_sources"] == signed_sources
    with zipfile.ZipFile(output / "program.zip") as archive:
        assert json.loads(archive.read(MODULE.MANIFEST))["activation"]["validated_from_build_ids"] == validated
        assert archive.read(member) == payload


def online_release_manifest(version, build, role="update"):
    return {"schema_version": 2, "version": version, "build_id": build, "package_profile": "internal",
            "release_channel": "internal", "release_role": role, "distribution": "portable-release",
            "platform": "windows-x86_64", "temporary_auth_bypass_capable": False,
            "activation": {"startup_protocol": 2, "validated_from_build_ids": ["a" * 64]}}


def test_public_024_rejects_rehearsal_or_reencoded_predecessor_and_implicit_repair(tmp_path, monkeypatch):
    source = online_release_manifest("0.2.4", MODULE.PUBLIC_024_BUILD)
    target = online_release_manifest("0.2.5", "b" * 64)
    target["activation"]["validated_from_build_ids"] = [MODULE.PUBLIC_024_BUILD]
    original = json.dumps(source).encode()
    with pytest.raises(ValueError, match="public_024_source_mismatch"):
        MODULE._bind_online_source(original, target, None)
    digest = hashlib.sha256(original).hexdigest()
    monkeypatch.setattr(MODULE, "PUBLIC_024_MANIFEST", digest)
    assert MODULE._bind_online_source(original, target, None) == ([MODULE.PUBLIC_024_BUILD], digest)
    with pytest.raises(ValueError, match="public_024_source_mismatch"):
        MODULE._bind_online_source(original + b" ", target, None)
    with pytest.raises(ValueError, match="online_sources_not_validated"):
        MODULE._bind_online_source(original, online_release_manifest("0.2.5", "b" * 64), None)
    monkeypatch.setattr(MODULE, "_sealed_layout", lambda *a, **kw: (target, b"", [{"model":"fixture"}]))
    root = tmp_path / "candidate"
    root.mkdir()
    for sources, code in [(None, "explicit_online_sources"), ([MODULE.PUBLIC_024_BUILD], "original_manifest_required")]:
        with pytest.raises(ValueError, match=code):
            MODULE.prepare(root, tmp_path / "out", "notice", [], None, None, None, online_framework=True, online_sources=sources)
    assert not (tmp_path / "out").exists()


@pytest.mark.parametrize("declare_online_source", [True, False])
def test_online_framework_with_bundled_commands_uses_only_explicit_online_source(tmp_path, monkeypatch, declare_online_source):
    from tools.release.windows_command_sandbox_assets import SLOT

    root, fixture, _ = candidate(tmp_path)
    target = {**fixture, **online_release_manifest("0.2.3", "b" * 64), "runtime_directories": [SLOT]}
    raw_target = json.dumps(target).encode()
    original = online_release_manifest("0.2.2", "a" * 64)
    raw_source = json.dumps(original, indent=2).encode() + b"\n"
    source = tmp_path / "original-manifest.json"
    source.write_bytes(raw_source)
    # Layout admission and archiving have separate tests. This runs the note producer.
    monkeypatch.setattr(MODULE, "_sealed_layout", lambda *a, **kw: (target, raw_target, [{"model": "fixture"}]))
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *a, **kw: {})
    monkeypatch.setattr(MODULE, "_create_archive", lambda *a: {"parts": []})

    def run(args, **_kwargs):
        if "-x" in args:
            note = json.loads(Path(args[args.index("-m") + 1]).read_bytes())
            assert note.get("source_manifest_sha256") == (hashlib.sha256(raw_source).hexdigest() if declare_online_source else None)
            Path(args[args.index("-x") + 1]).write_bytes(b"fixture signature")

    monkeypatch.setattr(MODULE.subprocess, "run", run)
    key = tmp_path / "fixture-key"
    key.write_bytes(b"not a real key")
    output = tmp_path / "out"
    if not declare_online_source:
        with pytest.raises(ValueError, match="online_source_manifest_build_mismatch"):
            MODULE.prepare(root, output, "notice", [], None, tmp_path / "signer.exe", key,
                           online_framework=True, online_source_manifest=source)
        assert not output.exists()
    assert MODULE.prepare(root, output, "notice", [], None, tmp_path / "signer.exe", key,
                          online_framework=True, online_sources=["a" * 64] if declare_online_source else None,
                          online_source_manifest=source if declare_online_source else None)["signature_created"]
    note = json.loads((output / "update.json").read_bytes())
    assert note["supported_sources"] == (["a" * 64] if declare_online_source else [])
    assert ("source_manifest_sha256" in note) == declare_online_source


@pytest.mark.parametrize("version,sources,code", [
    ("0.2.6", [], "026_local_setup_only"),
    ("0.2.6", [MODULE.PUBLIC_024_BUILD], "026_local_setup_only"),
    ("0.2.7", [], "public_v1_requires_one_digest_bound_online_source"),
    ("0.2.7", ["c" * 64], "public_source_readers_required_for_signing"),
])
def test_successor_signing_cannot_skip_reader_gate_with_repair_or_generic_build(tmp_path, monkeypatch, version, sources, code):
    root, fixture, _ = candidate(tmp_path)
    target = {**fixture, **online_release_manifest(version, "b" * 64)}
    target["activation"]["validated_from_build_ids"] = [MODULE.PUBLIC_024_BUILD, MODULE.PUBLIC_025_BUILD, "c" * 64]
    monkeypatch.setattr(MODULE, "_sealed_layout", lambda *a, **kw: (target, json.dumps(target).encode(), [{"model": "fixture"}]))
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *a, **kw: {})
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *a, **kw: pytest.fail("launched tool without source evidence"))
    key = tmp_path / "inert.key"
    key.write_bytes(b"fixture")
    with pytest.raises(ValueError, match=code):
        MODULE.prepare(root, tmp_path / "out", "notice", [], None, tmp_path / "inert.exe", key,
                       online_framework=True, online_sources=sources)
    assert not (tmp_path / "out").exists()


def test_public_v1_keeps_one_exact_digest_with_two_validated_setup_edges(tmp_path, monkeypatch):
    import release_upgrade_sources
    from types import SimpleNamespace

    root, fixture, _ = candidate(tmp_path)
    alternate, shipped = "d" * 64, "a" * 64
    target = {**fixture, **online_release_manifest("0.2.7", "b" * 64)}
    target["activation"]["validated_from_build_ids"] = [alternate, shipped]
    raw_target = json.dumps(target).encode()
    receipt = {"path": str(tmp_path / ".validation/readers/receipt.json"), "sha256": "e" * 64}
    verified = [({}, {"version": "0.2.6", "build_id": alternate, "manifest_sha256": "e" * 64}),
                ({}, {"version": "0.2.6", "build_id": shipped, "manifest_sha256": "c" * 64})]

    def checked(workspace, ref, observed, sha):
        assert (workspace, ref, observed, sha) == (tmp_path, receipt, target, hashlib.sha256(raw_target).hexdigest())
        return verified, "unused", [], SimpleNamespace(identity=verified[1][1])

    monkeypatch.setattr(MODULE, "ROOT", tmp_path)
    monkeypatch.setattr(release_upgrade_sources, "verify", checked)
    monkeypatch.setattr(MODULE, "_sealed_layout", lambda *a, **kw: (target, raw_target, [{"model": "fixture"}]))
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *a, **kw: {})
    monkeypatch.setattr(MODULE, "_create_archive", lambda *a: {"parts": []})
    calls = []
    monkeypatch.setattr(MODULE.subprocess, "run", lambda args, **kw: calls.append(args))
    output = tmp_path / "out"
    with pytest.raises(ValueError, match="public_v1_requires_one_digest_bound_online_source"):
        MODULE.prepare(root, output, "notice", [], None, None, None, online_framework=True,
                       online_sources=[shipped, alternate], public_source_readers=receipt)
    with pytest.raises(ValueError, match="missing_validated_online_source"):
        MODULE.prepare(root, output, "notice", [], None, None, None, online_framework=True,
                       online_sources=[alternate], public_source_readers=receipt)
    assert not output.exists()
    MODULE.prepare(root, output, "notice", [], None, None, None, online_framework=True,
                   online_sources=[shipped], public_source_readers=receipt)
    note = json.loads((output / "update.json").read_bytes())
    assert note["supported_sources"] == [shipped] and note["source_manifest_sha256"] == "c" * 64
    assert target["activation"]["validated_from_build_ids"] == [alternate, shipped]
    assert calls == [[str(root / "runtime/maintenance/yichen-updater.exe"), "verify", str(root)]]


def test_026_local_media_keeps_two_setup_sources_and_can_be_a_later_online_source(tmp_path, monkeypatch):
    root, fixture, _ = candidate(tmp_path)
    target = {**fixture, **online_release_manifest("0.2.6", "b" * 64)}
    q1, a25 = MODULE.PUBLIC_024_BUILD, MODULE.PUBLIC_025_BUILD
    target["activation"]["validated_from_build_ids"] = [q1, a25]
    raw = json.dumps(target).encode()
    monkeypatch.setattr(MODULE, "_sealed_layout", lambda *_a, **_kw: (target, raw, [{"size_bytes": 123}]))
    monkeypatch.setattr(MODULE, "verify_candidate_receipt", lambda *_a, **_kw: {})
    monkeypatch.setattr(MODULE, "_create_archive", lambda *a: {"parts": [{"name": "program.zip"}]})
    commands = []
    monkeypatch.setattr(MODULE.subprocess, "run", lambda args, **kw: commands.append(args))
    output = tmp_path / "out"
    for options in ({"online_framework": True}, {"online_sources": []}, {"online_sources": [q1]},
                    {"online_source_manifest": root / "none"}, {"public_source_readers": {}}):
        with pytest.raises(ValueError, match="026_local_setup_only"):
            MODULE.prepare(root, output, "notice", [], None, None, None, **options)
    for missing in ([q1], [a25], [q1, a25, "d" * 64]):
        with pytest.raises(ValueError, match="026_exact_q1_and_a25_sources_required"):
            MODULE.require_local_setup({**target, "activation": {"startup_protocol": 2, "validated_from_build_ids": missing}}, [{}])
    assert not commands and not output.exists()
    report = MODULE.prepare(root, output, "notice", [], None, None, None)
    assert not report["signature_created"] and not report["publishable"]
    assert sorted(p.name for p in output.iterdir()) == sorted([MODULE.ARCHIVE_VERIFICATION, MODULE.INSTALLER_DESCRIPTOR])
    assert commands == [[str(root / "runtime/maintenance/yichen-updater.exe"), "verify", str(root)]]
    (output / "UPDATE-delta.json").write_text("{}", encoding="utf-8")
    with pytest.raises(ValueError, match="026_local_setup_only"):
        MODULE.reject_online_controls(output)
    later = online_release_manifest("0.2.7", "c" * 64)
    later["activation"]["validated_from_build_ids"] = [target["build_id"]]
    assert MODULE._bind_online_source(raw, later, [target["build_id"]]) == (
        [target["build_id"]], hashlib.sha256(raw).hexdigest())


@pytest.mark.parametrize(("source_changes", "sources", "error"), [
    ({"build_id": "c" * 64}, ["a" * 64], "build_mismatch"),
    ({}, ["a" * 64, "c" * 64], "build_mismatch"),
    ({"version": "0.2.2-rc.1"}, ["a" * 64], "profile_invalid"),
    ({"version": "0.2.3"}, ["a" * 64], "profile_invalid"),
    ({"release_role": "upgrade_probe"}, ["a" * 64], "profile_invalid"),
])
def test_exact_online_source_binding_rejects_unapproved_or_unstable_sources(tmp_path, source_changes, sources, error):
    source = tmp_path / "original-manifest.json"
    source.write_text(json.dumps({**online_release_manifest("0.2.2", "a" * 64), **source_changes}), encoding="utf-8")
    with pytest.raises(ValueError, match="release.online_source_manifest_" + error):
        MODULE.exact_online_source_digest(source, online_release_manifest("0.2.3", "b" * 64), sources)


@pytest.mark.parametrize(("online", "error"), [(["c" * 64], "online_sources_not_validated"),
    (["a" * 64, "a" * 64], "online_source_build_ids_invalid"), (["b" * 64], "online_source_build_ids_invalid")])
def test_invalid_online_edges_stop_before_archive_creation(tmp_path, monkeypatch, online, error):
    root, manifest, _ = candidate(tmp_path)
    manifest["version"] = "0.3.1"
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: pytest.fail("Reached child process."))
    output = tmp_path / "out"
    with pytest.raises(ValueError, match=error):
        MODULE.prepare(root, output, "notice", [], None, None, None, online_sources=online)
    assert not output.exists()


def test_signer_receipt_includes_real_created_minisig(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    key = tmp_path / "external.key"
    key.write_bytes(b"synthetic not a key")
    signer = tmp_path / "minisign.exe"
    signer.write_bytes(b"synthetic not executable")
    def execute(args, **kw):
        if "-x" in args:
            Path(args[args.index("-x") + 1]).write_text("synthetic signature fixture")
    monkeypatch.setattr(MODULE.subprocess, "run", execute)
    result = MODULE.prepare(root, tmp_path / "out", "notice", [], None, signer, key)
    assert result["signature_created"] is True
    assert str(tmp_path / "out/update.json.minisig") in result["assets"]
    assert key.read_bytes() == b"synthetic not a key"


def test_signer_success_without_output_is_not_signature_success(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    key = tmp_path / "external.key"
    key.write_bytes(b"fixture")
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *a, **kw: None)
    with pytest.raises(ValueError, match="signature_missing"):
        MODULE.prepare(root, tmp_path / "out", "notice", [], None, tmp_path / "signer.exe", key)


@pytest.mark.parametrize("name,code", [
    ("models/stt.bin", "archive_member_hash_mismatch:models/stt.bin"),
    (MODULE.MANIFEST, "archive_manifest_bytes_mismatch"),
])
def test_valid_zip_cannot_sign_same_length_source_changed_after_input_gate(tmp_path, monkeypatch, name, code):
    root, _, _ = candidate(tmp_path)
    key = tmp_path / "external.key"
    key.write_bytes(b"fixture")
    original = (root / name).read_bytes()
    changed = original.replace(b"0.1.2", b"0.1.3", 1) if name == MODULE.MANIFEST else b"X" + original[1:]
    assert len(changed) == len(original) and changed != original

    def run(args, **kwargs):
        assert args[1:] == ["verify", str(root)], "Signing must not begin."
        (root / name).write_bytes(changed)

    monkeypatch.setattr(MODULE.subprocess, "run", run)
    output = tmp_path / "out"
    with pytest.raises(ValueError, match=code):
        MODULE.prepare(root, output, "notice", [], None, tmp_path / "signer.exe", key)
    assert {path.name for path in output.iterdir()} == {"program.zip"}
    with zipfile.ZipFile(output / "program.zip") as archive:
        assert archive.testzip() is None
        assert archive.read(name) == changed


@pytest.mark.parametrize("mutation", ["extra", "missing"])
def test_unsealed_zip_member_set_never_gets_release_metadata(tmp_path, monkeypatch, mutation):
    root, _, _ = candidate(tmp_path)
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: None)
    original_write = zipfile.ZipFile.write

    def write(bundle, filename, arcname=None):
        if arcname == "models/stt.bin":
            if mutation == "missing":
                return
            bundle.writestr("unexpected.bin", b"not in seal")
        original_write(bundle, filename, arcname)

    monkeypatch.setattr(zipfile.ZipFile, "write", write)
    output = tmp_path / "out"
    with pytest.raises(ValueError, match="archive_member_set_mismatch"):
        MODULE.prepare(root, output, "notice", [], None, None, None)
    assert {path.name for path in output.iterdir()} == {"program.zip"}


@pytest.mark.parametrize("mutation,code", [
    ("v1", "explicit_catalog_v2"),
    ("cpu", "optional_sovits_environment"),
    ("llama", "optional_llm_assets"),
    ("missing_model", "required_bundled_asset_missing"),
    ("missing_native_lock", "required_bundled_asset_lock_missing"),
    ("missing_native_common", "required_bundled_asset_missing"),
    ("wrong_model_hash", "required_bundled_asset_lock_mismatch"),
    ("optional_ocr", "required_models_and_ocr"),
])
def test_new_release_never_relabels_legacy_cpu_recipe_as_external(tmp_path, mutation, code):
    _, manifest, catalog = candidate(tmp_path)
    artifacts = {entry["id"]: entry for entry in catalog["artifacts"]}
    if mutation == "v1":
        catalog["schema_version"] = 1
    elif mutation == "cpu":
        manifest["program_files"].append(lock(f"{CPU_ROOT}/Python-Runtime/python.exe", b"embedded runtime"))
    elif mutation == "llama":
        manifest["program_files"].append(lock(LLAMA_PATH.upper(), b"embedded runtime"))
    elif mutation == "missing_model":
        manifest["program_files"] = [p for p in manifest["program_files"] if p["path"] != "models/stt.bin"]
    elif mutation == "missing_native_lock":
        artifacts["sovits-weights"]["probe"]["files"].clear()
    elif mutation == "missing_native_common":
        artifacts["sovits-weights"]["probe"]["files"].append(lock("models/common.bin", b"bundled common"))
    elif mutation == "wrong_model_hash":
        next(entry for entry in manifest["program_files"] if entry["path"] == "models/sovits.bin")["sha256"] = "a" * 64
    else:
        artifacts["ocr-runtime"]["packaging_preference"] = "optional_external"
    with pytest.raises(ValueError, match=code):
        MODULE.admit_layout(manifest, catalog)


@pytest.fixture
def internal_reviewer(tmp_path, monkeypatch):
    root, manifest, catalog = candidate(tmp_path, "internal")
    manifest.update(release_channel="internal", release_role="update", distribution="portable-release", model_assets="embedded")
    authority = tmp_path / "asset-source"
    reviewer = stage_reviewer(authority, root)
    monkeypatch.setattr(MODULE, "ROOT", authority)
    catalog["artifacts"] = [artifact for artifact in catalog["artifacts"] if artifact["id"] not in reviewer]
    for identifier, rows in reviewer.items():
        catalog["artifacts"].append({"id": identifier, "startup_required": False, "packaging_preference": "must_bundle",
            "probe": {"kind": "locked_files", "files": rows, "required_paths": [entry["path"] for entry in rows]}})
        manifest["program_files"].extend(dict(row) for row in rows)
    return root, manifest, catalog


def test_internal_layout_accepts_exact_furnace_reviewer_without_a_version_or_source_exception(internal_reviewer):
    _, manifest, catalog = internal_reviewer
    manifest["version"] = "0.2.0"
    MODULE.admit_layout(manifest, catalog)


@pytest.mark.parametrize("mutation,error", [
    ("test", "requires_internal_installer"), ("temporary_auth", "requires_internal_installer"),
    ("missing_model", "required_bundled_asset_missing"), ("model_hash", "required_bundled_asset_lock_mismatch"),
    ("incomplete_locks", "reviewer_lock_invalid"), ("runtime_startup", "reviewer_lock_invalid"),
    ("mixed_layout", "reviewer_inventory_invalid"), ("extra_workbench", "reviewer_inventory_invalid"),
    ("extra_projector", "reviewer_inventory_invalid"), ("hide_bundled", "optional_llm_assets_must_be_external"),
])
def test_furnace_archive_layout_refuses_unapproved_scope_or_inexact_assets(internal_reviewer, mutation, error):
    _, manifest, catalog = internal_reviewer
    model, runtime = (next(item for item in catalog["artifacts"] if item["id"] == identifier)
                      for identifier in ("local-llm-weights", "llama-runtime"))
    if mutation == "test":
        manifest["package_profile"] = "test"
    elif mutation == "temporary_auth":
        manifest["temporary_auth_bypass_capable"] = True
    elif mutation == "missing_model":
        manifest["program_files"] = [row for row in manifest["program_files"] if row["path"] != MODULE.MODEL_PATH]
    elif mutation == "model_hash":
        next(row for row in manifest["program_files"] if row["path"] == MODULE.MODEL_PATH)["sha256"] = "0" * 64
    elif mutation == "incomplete_locks":
        row = runtime["probe"]["files"].pop()
        runtime["probe"]["required_paths"].remove(row["path"])
    elif mutation == "runtime_startup":
        runtime["startup_required"] = True
    elif mutation == "mixed_layout":
        model["packaging_preference"] = "optional_external"
    elif mutation == "extra_workbench":
        manifest["program_files"].append(lock("runtime/llm-workbench-sidecar/_internal/core/shared/local_llm/runtime.dll", b"extra"))
    elif mutation == "extra_projector":
        manifest["program_files"].append(lock("runtime/model-assets/models/MMPROJ-external.bin", b"extra"))
    else:
        for row in (model, runtime):
            row["packaging_preference"] = "optional_external"
            row["probe"]["files"].clear()
    with pytest.raises(ValueError, match=error):
        MODULE.admit_layout(manifest, catalog)


def test_bundled_furnace_installer_candidate_cannot_enter_original_signer(internal_reviewer, tmp_path, monkeypatch):
    root, manifest, catalog = internal_reviewer
    raw = json.dumps(catalog).encode()
    manifest["program_files"] = [row for row in manifest["program_files"] if row["path"] != MODULE.CATALOG]
    manifest["program_files"].append(lock(MODULE.CATALOG, raw))
    (root / MODULE.CATALOG).write_bytes(raw)
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    assert MODULE.check_sealed_layout(root)["build_id"] == manifest["build_id"]
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: pytest.fail("Signing reached a child."))
    output = tmp_path / "not-created"
    with pytest.raises(ValueError, match="requires_internal_installer"):
        MODULE.prepare(root, output, "internal only", [], None, tmp_path / "signer", tmp_path / "key")
    assert not output.exists()


def test_layout_only_reads_sealed_metadata_without_helper_or_outputs(tmp_path, monkeypatch, capsys):
    root, manifest, _ = candidate(tmp_path)
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: pytest.fail("Layout mode executed a child process."))
    monkeypatch.setattr(sys, "argv", [str(SCRIPT), "--candidate", str(root), "--check-layout-only"])
    MODULE.main()
    assert json.loads(capsys.readouterr().out) == {"status": "sealed_catalog_layout_admitted",
        "schema_version": 2, "build_id": manifest["build_id"]}
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before
    assert list(tmp_path.iterdir()) == [root]


def test_layout_check_loads_release_policy_under_installer_python_isolation(tmp_path):
    root, manifest, _ = candidate(tmp_path)
    result = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--candidate", str(root), "--check-layout-only"],
                            text=True, capture_output=True, encoding="utf-8", check=True)
    assert json.loads(result.stdout)["build_id"] == manifest["build_id"]


@pytest.mark.parametrize("mutation,code", [
    ("missing_binding", "dependency_catalog_not_sealed"),
    ("changed_catalog", "dependency_catalog_seal_mismatch"),
    ("unsealed", "sealed_candidate_required"),
    ("official", "sealed_candidate_required"),
    ("temporary_auth", "sealed_candidate_required"),
    ("old_protocol", "short_slot_startup_protocol_required"),
    ("missing_entrypoint", "sealed_maintenance_entrypoints_required"),
])
def test_layout_only_requires_catalog_bytes_bound_to_sealed_normal_auth_candidate(tmp_path, mutation, code):
    root, manifest, _ = candidate(tmp_path)
    if mutation == "missing_binding":
        manifest["program_files"] = [entry for entry in manifest["program_files"] if entry["path"] != MODULE.CATALOG]
    elif mutation == "changed_catalog":
        path = root / MODULE.CATALOG
        path.write_bytes(path.read_bytes().replace(b'"schema_version": 2', b'"schema_version": 1'))
    elif mutation == "unsealed":
        manifest["schema_version"] = 1
    elif mutation == "official":
        manifest["package_profile"] = "official"
    elif mutation == "old_protocol":
        manifest["activation"]["startup_protocol"] = 1
    elif mutation == "missing_entrypoint":
        manifest["program_files"] = [entry for entry in manifest["program_files"] if entry["path"] != "update.bat"]
    else:
        manifest["temporary_auth_bypass_capable"] = True
    (root / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    with pytest.raises(ValueError, match=code):
        MODULE.check_sealed_layout(root)


@pytest.mark.parametrize("args,expected", [
    (["--check-layout-only"], "--candidate"),
    (["--candidate", "not-read"], "--output, --notice"),
    (["--candidate", "not-read", "--check-layout-only", "--output", "not-created"], "cannot be combined"),
    (["--candidate", "not-read", "--check-layout-only", "--secret-key", "not-read"], "cannot be combined"),
])
def test_layout_and_archive_cli_modes_refuse_missing_or_mixed_arguments(monkeypatch, capsys, args, expected):
    monkeypatch.setattr(sys, "argv", [str(SCRIPT), *args])
    monkeypatch.setattr(MODULE, "check_sealed_layout", lambda *_a: pytest.fail("Invalid arguments reached layout inputs."))
    monkeypatch.setattr(MODULE, "prepare", lambda *_a: pytest.fail("Invalid arguments reached archive preparation."))
    with pytest.raises(SystemExit) as error:
        MODULE.main()
    assert error.value.code == 2
    assert expected in capsys.readouterr().err


def test_existing_output_and_private_key_inside_program_are_rejected(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *a, **kw: None)
    with pytest.raises(ValueError, match="fresh_external_output"):
        MODULE.prepare(root, root, "notice", [], None, None, None)
    key = root / "private.key"
    key.write_bytes(b"fixture")
    with pytest.raises(ValueError, match="key_must_remain_external"):
        MODULE.prepare(root, tmp_path / "out", "notice", [], None, tmp_path / "signer.exe", key)


@pytest.mark.parametrize("mutation,code", [
    ("binding", "installer_archive_binding_mismatch"),
    ("missing", "installer_archive_volume_missing"),
    ("size", "installer_archive_volume_size_mismatch"),
    ("same_length_content", "installer_archive_volume_digest_mismatch"),
    ("extra", "installer_archive_volume_set_mismatch"),
    ("receipt_missing", "installer_archive_verification_required"),
    ("receipt_mismatch", "installer_archive_verification_mismatch"),
])
def test_wrapper_rejects_archive_metadata_or_volume_set_drift(tmp_path, monkeypatch, mutation, code):
    root, _, _ = candidate(tmp_path)
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: None)
    output = tmp_path / "out"
    MODULE.prepare(root, output, "reviewed notice", [], None, None, None)
    if mutation == "binding":
        path = output / MODULE.INSTALLER_DESCRIPTOR
        value = json.loads(path.read_bytes())
        value["build_id"] = "a" * 64
        path.write_text(json.dumps(value))
    elif mutation == "missing":
        (output / "program.zip").unlink()
    elif mutation == "size":
        (output / "program.zip").write_bytes(b"truncated fixture")
    elif mutation == "same_length_content":
        path = output / "program.zip"
        raw = path.read_bytes()
        path.write_bytes(bytes([raw[0] ^ 1]) + raw[1:])
    elif mutation == "extra":
        (output / "program.zip.001").write_bytes(b"unexpected fixture volume")
    elif mutation == "receipt_missing":
        (output / MODULE.ARCHIVE_VERIFICATION).unlink()
    else:
        path = output / MODULE.INSTALLER_DESCRIPTOR
        value = json.loads(path.read_bytes())
        value["program"]["sha256"] = value["program"]["parts"][0]["sha256"] = "c" * 64
        path.write_text(json.dumps(value))
    with pytest.raises(ValueError, match=code):
        MODULE.check_installer_archive(root, output)


def test_held_zip_reader_seeks_across_volume_boundaries_and_detects_short_reads():
    def reader(*parts):
        return io.BufferedReader(MODULE.VolumeReader([(io.BytesIO(data), size) for data, size in parts]), buffer_size=3)

    with reader((b"01", 2), (b"2345", 4), (b"67", 2)) as stream:
        assert stream.read(5) == b"01234" and stream.tell() == 5
        assert stream.seek(-2, os.SEEK_CUR) == 3 and stream.read(4) == b"3456"
        assert stream.seek(-6, os.SEEK_END) == 2 and stream.read() == b"234567"
        assert stream.seek(8) == 8 and stream.read(1) == b""
    with reader((b"0", 2)) as stream, pytest.raises(OSError, match="volume_changed"):
        stream.read(2)


@pytest.mark.skipif(os.name != "nt", reason="requires Windows file sharing")
def test_windows_archive_zip_decode_holds_original_parts_read_only_without_a_full_copy(tmp_path, monkeypatch):
    import mmap

    root, _, _ = candidate(tmp_path)
    output = tmp_path / "out"
    part = output / "program.zip"
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: None)
    monkeypatch.setattr(MODULE.tempfile, "TemporaryFile", lambda **_kw: pytest.fail("Unexpected second full archive"))
    verify_members = MODULE._verify_archive_members

    def verify(snapshot, manifest, raw, model_rows=()):
        with pytest.raises(PermissionError), part.open("r+b"):
            pytest.fail("A new writer reached sealed bytes")
        with pytest.raises(PermissionError):
            part.rename(output / "replaced.zip")
        verify_members(snapshot, manifest, raw, model_rows)

    monkeypatch.setattr(MODULE, "_verify_archive_members", verify)
    MODULE.prepare(root, output, "notice", [], None, None, None)
    with part.open("r+b"), pytest.raises(OSError, match="cannot be held read-only"):
        MODULE.check_installer_archive(root, output)
    with part.open("r+b") as writer:
        mapping = mmap.mmap(writer.fileno(), 0, access=mmap.ACCESS_WRITE)
    with mapping, pytest.raises(OSError, match="cannot be held read-only"):
        MODULE.check_installer_archive(root, output)
    assert MODULE.check_installer_archive(root, output)["status"] == "sealed_catalog_layout_admitted"


def test_actual_7zip_volumes_are_one_archive_for_setup_and_update(tmp_path, monkeypatch):
    configured = os.environ.get("YICHEN_TEST_SEVEN_ZIP")
    if not configured:
        pytest.skip("set YICHEN_TEST_SEVEN_ZIP to use the verified local 7-Zip tool")
    tool = Path(configured)
    root, manifest, _ = candidate(tmp_path)
    name = "runtime/fixture-\u5b57.bin"
    content = random.Random(0).randbytes(24_000)
    (root / name).write_bytes(content)
    manifest["program_files"].append(lock(name, content))
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    original = MODULE.subprocess.run
    calls = []
    def run(args, **kwargs):
        calls.append(args)
        if args[0] == str(tool):
            return original(args, **kwargs)
        assert args[1:] == ["verify", str(root)]  # Inert program fixture; no helper can run.
    monkeypatch.setattr(MODULE.subprocess, "run", run)
    monkeypatch.setattr(MODULE, "VOLUME_SIZE", 4096)
    output = tmp_path / "out"
    MODULE.prepare(root, output, "reviewed notice", [], tool, None, None)
    descriptor = MODULE.check_installer_archive(root, output)
    program = descriptor["program"]
    assert program["format"] == "7zip_split_zip" and len(program["parts"]) > 1
    assert program == json.loads((output / "update.json").read_bytes())["program"]
    assert len(calls) == 2 and not (output / "program.zip").exists()
    combined = b"".join((output / part["name"]).read_bytes() for part in program["parts"])
    assert hashlib.sha256(combined).hexdigest() == program["sha256"]
    with zipfile.ZipFile(io.BytesIO(combined)) as archive:
        assert archive.read(name) == content
