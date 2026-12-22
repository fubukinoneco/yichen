from __future__ import annotations

import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

from tests.release.test_signed_update import add_powershell_fixture, candidate, lock

delta = importlib.import_module("prepare-file-delta")


@pytest.fixture
def release(tmp_path):
    for name in ("build", "dist", ".validation"):
        (tmp_path / name).mkdir()
    root, manifest, _ = candidate(tmp_path / "build")
    manifest.update(product="\u6613\u8fb0", version="0.1.9", platform="windows-x86_64", executable="yichen.exe",
                    distribution="portable-release", data_directory="data")
    for path, data in {"0-empty": b"", "a.bin": b"first-data!", "empty-after-first": b"", "zz-empty": b""}.items():
        (root / path).write_bytes(data)
        manifest["program_files"].append(lock(path, data))
    verifier = tmp_path / "first-party-updater.exe"
    verifier.write_bytes(b"inert verifier fixture")
    fx = SimpleNamespace(root=tmp_path, candidate=root, manifest=manifest, verifier=verifier,
                         output=tmp_path / "dist" / "file-delta", evidence=tmp_path / ".validation" / "file-delta.json")
    write_manifest(fx)
    return fx


def write_manifest(fx):
    raw = (json.dumps(fx.manifest, ensure_ascii=False, indent=2) + "\n").replace("\n", "\r\n").encode("utf-8")
    (fx.candidate / delta.archive.MANIFEST).write_bytes(raw)
    return raw


def prepare(fx, **kwargs):
    return delta.prepare(fx.candidate, fx.output, fx.evidence, fx.verifier, root=fx.root, **kwargs)


def fake_native_verifier(fx, monkeypatch, mutate=lambda: None):
    def process(command, *, cwd, check, stdout):
        assert command == [str(fx.verifier), "verify", str(fx.candidate)]
        assert cwd == fx.verifier.parent and check and stdout == subprocess.DEVNULL
        mutate()

    monkeypatch.setattr(delta.subprocess, "run", process)


def read_json(path):
    return json.loads(path.read_bytes())


def test_private_member_is_rejected_without_reading_it_or_writing_a_volume(release, monkeypatch):
    fake_native_verifier(release, monkeypatch)
    release.manifest["program_files"].append(lock("runtime/.secrets/opaque.bin", b"absent"))
    write_manifest(release)
    with pytest.raises(ValueError, match="release.private_program_member"):
        prepare(release)
    assert not release.output.exists()


def test_immutable_target_raw_bytes_exact_asset_coverage_and_zero_rows(release, monkeypatch):
    fx = release
    first_asset_capacity = (fx.candidate / delta.archive.CATALOG).stat().st_size + (fx.candidate / "a.bin").stat().st_size
    monkeypatch.setattr(delta, "MAX_ASSET", first_asset_capacity)
    fake_native_verifier(fx, monkeypatch)
    summary = delta.plan(fx.candidate, root=fx.root)
    assert not fx.output.exists() and not fx.evidence.exists()
    assert summary["status"] == "metadata_plan_only" and not summary["payload_verified"]
    raw_manifest = (fx.candidate / delta.archive.MANIFEST).read_bytes()

    result = prepare(fx)
    raw_index = (fx.output / delta.INDEX).read_bytes()
    assert result == read_json(fx.evidence)
    assert result["status"] == "prepared_unsigned_diagnostic_only"
    assert not result["signature_created"] and not result["publishable"]
    assert result["index_sha256"] == hashlib.sha256(raw_index).hexdigest()
    assert summary["index_size_bytes"] == len(raw_index)
    assert (fx.output / delta.MANIFEST_ASSET).read_bytes() == raw_manifest
    assert not (fx.output / delta.SIGNATURE).exists()
    assert set(result["attachments"]) == {path.name for path in fx.output.iterdir()}
    index = json.loads(raw_index)
    assert index["schema_version"] == 1 and index["kind"] == "yichen_file_delta_v1" and index["procedure_id"] is None
    assert index["target"] == {"version": "0.1.9", "build_id": fx.manifest["build_id"],
                               "manifest_sha256": hashlib.sha256(raw_manifest).hexdigest(), "manifest_size_bytes": len(raw_manifest)}
    sorted_rows = sorted(fx.manifest["program_files"], key=lambda row: row["path"])
    assert [{k: f[k] for k in ("path", "size_bytes", "sha256")} for f in index["files"]] == sorted_rows
    assert len(index["assets"]) == 2
    for i, asset in enumerate(index["assets"], 1):
        assert asset["name"] == f"delta-{i:03}.bin"
        payload = (fx.output / asset["name"]).read_bytes()
        assert 0 < asset["size_bytes"] == len(payload) <= first_asset_capacity
        assert asset["sha256"] == hashlib.sha256(payload).hexdigest()
        offset = 0
        for row in (row for row in index["files"] if row["asset"] == asset["name"]):
            assert row["offset"] == offset
            end = offset + row["size_bytes"]
            assert payload[offset:end] == (fx.candidate / row["path"]).read_bytes()
            offset = end
        assert offset == len(payload)
    empty = {row["path"]: (row["asset"], row["offset"]) for row in index["files"] if not row["size_bytes"]}
    assert empty == {"0-empty": ("delta-001.bin", 0), "empty-after-first": ("delta-001.bin", first_asset_capacity),
                     "zz-empty": ("delta-002.bin", index["assets"][1]["size_bytes"])}


@pytest.mark.parametrize("version,role", [("0.2.6", "update"), ("0.2.7", "update"), ("0.2.7", "baseline")])
def test_successor_delta_never_reaches_tools_without_original_readers(release, monkeypatch, version, role):
    fx = release
    fx.manifest.update(version=version, release_role=role, package_profile="internal")
    fx.manifest["activation"]["validated_from_build_ids"] = [] if role == "baseline" else [
        delta.archive.PUBLIC_024_BUILD, delta.archive.PUBLIC_025_BUILD]
    raw = write_manifest(fx)
    monkeypatch.setattr(delta.archive, "_sealed_layout", lambda *a, **kw: (fx.manifest, raw, []))
    monkeypatch.setattr(delta.archive, "verify_candidate_receipt", lambda *a, **kw: {})
    monkeypatch.setattr(delta.subprocess, "run", lambda *a, **kw: pytest.fail("launched tool without source evidence"))
    for name in ("inert.exe", "inert.sec", "inert.pub"):
        (fx.root / name).write_bytes(b"fixture")
    code = "026_local_setup_only" if version == "0.2.6" else "public_source_readers_required_for_signing"
    with pytest.raises(ValueError, match=code):
        prepare(fx, signer=fx.root / "inert.exe", key=fx.root / "inert.sec", public_key=fx.root / "inert.pub")
    assert not fx.output.exists()
    assert not read_json(fx.evidence)["signature_created"]


@pytest.mark.parametrize("fault", ["changed", "foreign", "no_delivery", "repacked", None])
def test_delta_cli_reopens_reader_proof_for_its_exact_target_before_tools(release, monkeypatch, fault):
    import release_upgrade_sources
    from types import SimpleNamespace

    fx = release
    fx.manifest.update(version="0.2.7", release_role="update", package_profile="internal")
    fx.manifest["activation"]["validated_from_build_ids"] = ["a" * 64, "d" * 64]
    raw = write_manifest(fx)
    monkeypatch.setattr(delta.archive, "_sealed_layout", lambda *a, **kw: (fx.manifest, raw, []))
    monkeypatch.setattr(delta.archive, "verify_candidate_receipt", lambda *a, **kw: {})
    receipt = (fx.root / ("foreign" if fault == "foreign" else ".") / ".validation/readers/receipt.json")
    pin = {"path": str(receipt), "sha256": "e" * 64}
    calls = []

    def check(workspace, ref, target, digest):
        assert (workspace, ref, target, digest) == (fx.root, pin, fx.manifest, hashlib.sha256(raw).hexdigest())
        calls.append("reader")
        if fault == "changed":
            raise ValueError("release.upgrade_evidence_digest_changed")
        shipped = {"build_id": "d" * 64, "manifest_sha256": "2" * 64, "version": "0.2.6"}
        observed = {**shipped, "manifest_sha256": "0" * 64} if fault == "repacked" else shipped
        rows = [({}, {"build_id": "a" * 64, "manifest_sha256": "1" * 64, "version": "0.2.6"}), ({}, observed)]
        return rows, None, [], None if fault == "no_delivery" else SimpleNamespace(identity=shipped)

    def invoke(command, **_):
        calls.append(command[1])
        if command[1] == "-S":
            Path(command[7]).write_bytes(b"fixture only")

    monkeypatch.setattr(release_upgrade_sources, "verify", check)
    monkeypatch.setattr(delta.subprocess, "run", invoke)
    for name in ("inert.exe", "inert.sec", "inert.pub"):
        (fx.root / name).write_bytes(b"fixture")
    real_prepare = delta.prepare
    monkeypatch.setattr(delta, "prepare", lambda *a, **kw: real_prepare(*a, root=fx.root, **kw))
    monkeypatch.setattr(sys, "argv", list(map(str, ["prepare-file-delta.py", "--candidate", fx.candidate, "--output", fx.output,
        "--evidence", fx.evidence, "--verifier", fx.verifier, "--minisign", fx.root / "inert.exe", "--secret-key", fx.root / "inert.sec",
        "--public-key", fx.root / "inert.pub", "--public-source-readers", receipt, "--public-source-readers-sha256", pin["sha256"]])))
    if fault:
        with pytest.raises(SystemExit) as exc:
            delta.main()
        assert exc.value.code == 2 and not fx.output.exists()
        assert calls == ([] if fault == "foreign" else ["reader"])
        assert read_json(fx.evidence)["failure"] == {"changed": "release.upgrade_evidence_digest_changed",
            "foreign": "release.public_source_readers_workspace_mismatch"}.get(fault, "release.delivered_predecessor_unproved")
    else:
        delta.main()
        assert calls == ["reader", "verify", "-S", "-V"]
        assert read_json(fx.evidence)["source_readers"] == pin
        assert "source_readers" not in read_json(fx.output / delta.INDEX)


def test_future_repair_only_baseline_can_prepare_exact_build_delta(release, monkeypatch):
    release.manifest.update(version="0.4.0", release_role="baseline")
    release.manifest["activation"]["validated_from_build_ids"] = []
    catalog = read_json(release.candidate / delta.archive.CATALOG)
    add_powershell_fixture(release.candidate, release.manifest, catalog, monkeypatch)
    raw = write_manifest(release)
    fake_native_verifier(release, monkeypatch)
    result = prepare(release)
    assert result["target"]["version"] == "0.4.0"
    assert result["target"]["manifest_sha256"] == hashlib.sha256(raw).hexdigest()
    assert result["file_count"] == len(release.manifest["program_files"])
    assert not result["publishable"]


@pytest.mark.parametrize("sources", [None, ["a" * 64, "a" * 64], ["b" * 64], ["0.3.0"]])
def test_invalid_sealed_source_builds_never_generate_delta_payload(release, sources):
    release.manifest["activation"]["validated_from_build_ids"] = sources
    write_manifest(release)
    with pytest.raises(ValueError, match="validated_source_build_ids_invalid"):
        delta.plan(release.candidate, root=release.root)
    assert not release.output.exists() and not release.evidence.exists()


@pytest.mark.parametrize(("condition", "error"), [("same-size-program", "sealed_file_changed"),
                                                   ("raw-manifest", "candidate_manifest_changed")])
def test_rejects_input_changed_after_native_verification(release, monkeypatch, condition, error):
    fx = release

    def mutate():
        if condition == "same-size-program":
            path = fx.candidate / "a.bin"
            path.write_bytes(b"x" * path.stat().st_size)
        else:
            path = fx.candidate / delta.archive.MANIFEST
            path.write_bytes(path.read_bytes().replace(b'  "version"', b'\t "version"'))

    fake_native_verifier(fx, monkeypatch, mutate)
    with pytest.raises(ValueError, match=error):
        prepare(fx)
    report = read_json(fx.evidence)
    assert report["status"] == "HOLD_file_delta_preparation_failed" and error in report["failure"]
    assert not report["publishable"] and not report["signature_created"]
    assert not fx.output.exists()
    assert not (Path(report["staged_output"]) / delta.INDEX).exists()


@pytest.mark.parametrize(("limit", "value", "error"), [("MAX_ASSET", 1, "file_exceeds_asset_limit"),
    ("MAX_ASSETS", 1, "asset_count_exceeded"), ("MAX_INDEX_BYTES", 1, "index_limit_exceeded"),
    ("MAX_MANIFEST_BYTES", 1, "manifest_limit_exceeded"), ("MAX_FILES", 1, "file_count_invalid")])
def test_metadata_limits_fail_without_payload_or_writes(release, monkeypatch, limit, value, error):
    fx = release
    monkeypatch.setattr(delta, "MAX_ASSET", (fx.candidate / delta.archive.CATALOG).stat().st_size)
    monkeypatch.setattr(delta, limit, value)
    with pytest.raises(ValueError, match=error):
        delta.plan(fx.candidate, root=fx.root)
    assert not fx.output.exists() and not fx.evidence.exists()


@pytest.mark.parametrize("path", ["/absolute", "dir//bad", "dir/../bad", "dir/./bad", "r:a", "x/CONIN$.txt",
    "x/COM\u00b9.bin", "x/LPT1 .txt", "dir\\escape", "dir/\x1fbad", "dir/trailing. ", ".yu/marker",
    "data/user.db", "resource-data/work", "SHA256SUMS.txt/file", "yichen-release-manifest.json/file"])
def test_rejects_unmaterializable_paths_before_access(release, path):
    release.manifest["program_files"].append(lock(path, b"x"))
    write_manifest(release)
    with pytest.raises(ValueError, match="program_path_invalid"):
        delta.plan(release.candidate, root=release.root)


@pytest.mark.parametrize("second", ["Alias/second", "alias"])
def test_rejects_windows_directory_alias_and_file_prefix(release, second):
    release.manifest["program_files"].extend([lock("alias/first", b"x"), lock(second, b"y")])
    write_manifest(release)
    with pytest.raises(ValueError, match="program_path_collision"):
        delta.plan(release.candidate, root=release.root)


def test_requires_existing_release_gates_before_packing(release):
    fx = release
    fx.manifest.update(package_profile="internal", release_channel="internal", release_role="update")
    write_manifest(fx)
    with pytest.raises(ValueError, match="maintenance_gate_receipt_required"):
        prepare(fx)
    assert not fx.output.exists()
    assert read_json(fx.evidence)["staged_output"] is None
    fx.manifest["version"] = "0.2.0"
    write_manifest(fx)
    with pytest.raises(FileNotFoundError, match="reviewed_formal_upgrade_0_2_0.json"):
        delta.plan(fx.candidate, root=fx.root)


@pytest.mark.parametrize("outcome", ["signed-and-verified", "signer-output-missing", "wrong-key", "signer-changed-index"])
def test_signs_exact_index_and_promotes_only_after_signature_check(release, monkeypatch, outcome):
    fx = release
    signer, key, public_key = (fx.root / name for name in ("minisign.exe", "inert.sec", "inert.pub"))
    for path in (signer, key, public_key):
        path.write_bytes(b"fixture only")
    calls = []

    def run(command, *, cwd, check, stdout):
        calls.append(command[1])
        if command[1] == "verify":
            assert command == [str(fx.verifier), "verify", str(fx.candidate)]
            return
        assert cwd == signer.parent and check and stdout == subprocess.DEVNULL
        assert not fx.output.exists()
        index, sig = Path(command[5]), Path(command[7])
        assert index.name == delta.INDEX and sig == index.with_name(delta.SIGNATURE)
        assert command[0] == str(signer) and command[4] == "-m" and command[6] == "-x"
        raw = index.read_bytes()
        if command[1] == "-S":
            assert command[2:4] == ["-s", str(key)]
            if outcome != "signer-output-missing":
                if outcome == "signer-changed-index":
                    raw += b"\n"
                    index.write_bytes(raw)
                sig.write_text(hashlib.sha256(raw).hexdigest(), encoding="ascii")
        else:
            assert command[1:4] == ["-V", "-p", str(public_key)]
            assert sig.read_text(encoding="ascii") == hashlib.sha256(raw).hexdigest()
            if outcome == "wrong-key":
                raise subprocess.CalledProcessError(1, command)

    monkeypatch.setattr(delta.subprocess, "run", run)
    expected = {"signer-output-missing": "signature_missing_or_invalid", "wrong-key": "signature_verification_failed",
                "signer-changed-index": "index_changed_during_signing"}.get(outcome)
    if expected:
        with pytest.raises(ValueError, match=expected):
            prepare(fx, signer=signer, key=key, public_key=public_key)
        assert not fx.output.exists()
        assert not read_json(fx.evidence)["signature_created"]
    else:
        result = prepare(fx, signer=signer, key=key, public_key=public_key)
        assert result["status"] == "prepared_signed_delta_not_accepted"
        assert result["signature_created"] and not result["publishable"]
        assert (fx.output / delta.SIGNATURE).is_file()
    assert calls == ["verify", "-S"] + ([] if outcome == "signer-output-missing" else ["-V"])


def test_fresh_disjoint_output_and_keys_outside_candidate(release):
    fx = release
    fx.output.mkdir()
    sentinel = fx.output / "keep"
    sentinel.write_bytes(b"untouched")
    with pytest.raises(ValueError, match="fresh_disjoint_output"):
        prepare(fx)
    assert sentinel.read_bytes() == b"untouched" and not fx.evidence.exists()
    fx.output = fx.candidate / "forbidden-output"
    with pytest.raises(ValueError, match="fresh_disjoint_output"):
        prepare(fx)
    fx.output = fx.root / "dist" / "new-output"
    with pytest.raises(ValueError, match="tools_and_keys_must_remain_external"):
        prepare(fx, signer=fx.verifier, key=fx.candidate / "a.bin", public_key=fx.verifier)
    assert not fx.output.exists() and not fx.evidence.exists()


def test_cli_starts_under_isolated_python():
    result = subprocess.run([sys.executable, "-I", "-B", str(Path(delta.__file__)), "--help"],
                            check=True, capture_output=True, text=True)
    assert "--plan" in result.stdout and "--verifier" in result.stdout
