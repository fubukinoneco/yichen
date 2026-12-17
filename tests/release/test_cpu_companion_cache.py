"""Small, real Windows I/O fixtures. No product process, installer, model or user Data is executed."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

import pytest


REPO = Path(__file__).resolve().parents[2]
TOOLS = REPO / "tools" / "release"


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


previous = sys.modules.get("release_source_inputs")
sys.modules["release_source_inputs"] = _load("release_source_inputs", TOOLS / "release_source_inputs.py")
try:
    cpu = _load("cpu_cache_under_test", TOOLS / "installer_cpu_companion.py")
    legacy_cpu = _load("cpu_companion_baseline", REPO / "tests/release/fixtures/installer_cpu_companion_v1.py")
finally:
    if previous is None:
        sys.modules.pop("release_source_inputs", None)
    else:
        sys.modules["release_source_inputs"] = previous


def _candidate(directory, build="a", payload=b"owned small CPU fixture\x00\xff" * 89):
    directory.mkdir()
    records = []
    for root in cpu.CPU_ROOTS:
        relative = root + "/model-\u6d4b\u8bd5.bin"
        path = directory / relative
        path.parent.mkdir(parents=True)
        path.write_bytes(payload)
        records.append({"path": relative, "size_bytes": len(payload), "sha256": hashlib.sha256(payload).hexdigest()})
    executable = directory / "yichen.exe"
    executable.write_bytes(b"inert fixture, never execute " + build.encode("ascii"))
    records.append({"path": "yichen.exe", "size_bytes": executable.stat().st_size,
                    "sha256": hashlib.sha256(executable.read_bytes()).hexdigest()})
    manifest = {"schema_version": 2, "package_profile": "internal", "release_channel": "internal",
                "temporary_auth_bypass_capable": False, "build_id": build * 64, "program_files": records}
    (directory / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return directory, manifest


def _create(candidate, output, root, *, policy="prefer"):
    observed = {}
    binding = cpu.create_companion(candidate, output, assets_local_only=True, cache_root=root,
                                  cache_policy=policy, cache_observation=observed)
    return binding, observed


@pytest.fixture(autouse=True)
def _bounded_workspace(tmp_path):
    assert os.name == "nt", "This gate requires actual Windows handles; do not silently skip it."
    assert tmp_path.is_relative_to(REPO / ".tmp"), "Use the documented mirror-local --basetemp."


def _prebuilt_fixture(tmp_path, monkeypatch):
    monkeypatch.setattr(cpu, "ROOT", tmp_path)
    build = tmp_path / "build"
    build.mkdir()
    previous, manifest = _candidate(build / "old-candidate")
    current, current_manifest = _candidate(build / "new-candidate", "b")
    installer = build / "old-setup.exe"
    installer.write_bytes(b"inert historical EXE, never execute")
    archive = Path(str(installer) + cpu.SUFFIX)
    binding = legacy_cpu.create_companion(previous, archive, assets_local_only=True)
    receipt = {"schema_version": 2, "kind": "fresh_or_managed_program_update_test_installer",
        "status": "compiled_not_runtime_accepted", "package_profile": "internal",
        "release_channel": "internal", "build_id": manifest["build_id"], "output": str(installer),
        "length": installer.stat().st_size, "sha256": hashlib.sha256(installer.read_bytes()).hexdigest(),
        "source_root": str(previous), "cpu_data_companion": binding}
    Path(str(installer) + ".json").write_text(json.dumps(receipt), encoding="utf-8")
    return current, current_manifest, installer, archive, receipt, build / "new-setup.exe.cpu-data.zip"


def test_verified_prebuilt_rebinds_new_build_without_compression_cache_or_second_zip_handle(tmp_path, monkeypatch):
    current, manifest, installer, archive, receipt, output = _prebuilt_fixture(tmp_path, monkeypatch)
    metadata = cpu.prebuilt_source_binding(manifest, installer)
    assert metadata["payload_bytes_verified"] is False and metadata["source_build_id"] == "a" * 64
    assert metadata["source_exe_bytes_reverified"] is False
    old_bytes, observed, streams = archive.read_bytes(), {}, []
    real_validate, real_copy = cpu._validate_cached_archive, cpu._copy_archive

    def validate(stream, rows, observation):
        streams.append(stream.fileno())
        with pytest.raises(OSError):
            archive.open("r+b")
        return real_validate(stream, rows, observation)

    def copy(stream, target, guard, observation):
        assert streams == [stream.fileno()]
        return real_copy(stream, target, guard, observation)

    def forbidden(*args, **kwargs):
        raise AssertionError("A verified prebuilt source must neither recompress nor claim a current-writer cache identity.")

    monkeypatch.setattr(cpu, "_validate_cached_archive", validate)
    monkeypatch.setattr(cpu, "_copy_archive", copy)
    monkeypatch.setattr(cpu, "_write_archive", forbidden)
    monkeypatch.setattr(cpu, "_identity", forbidden)
    binding = cpu.create_companion(current, output, assets_local_only=True, source_installer=installer, cache_observation=observed)
    assert binding == {**receipt["cpu_data_companion"], "build_id": manifest["build_id"]}
    assert archive.read_bytes() == output.read_bytes() == old_bytes and output.stat().st_nlink == 1
    assert observed["mode"] == "prebuilt_verified_copy" and observed["candidate_cpu_source_bytes_read"] == 0
    assert observed["archive_files_verified"] == len(cpu.selected_files(manifest))
    assert observed["archive_bytes_copied_and_hashed"] == len(old_bytes)
    assert observed["source_runtime_acceptance_inherited"] is False and "writer" not in observed
    assert all(observed["phase_duration_ms"][key] >= 0 for key in ("prebuilt_archive_validation", "archive_copy_and_hash", "total"))
    assert observed["phase_duration_ms"]["archive_write"] is None


@pytest.mark.parametrize("damage", ["inventory", "zip-content", "compressed-binding"], ids=["new-inventory", "bad-zip", "bad-binding"])
def test_rejected_prebuilt_never_falls_back_or_overwrites_its_source(tmp_path, monkeypatch, damage):
    current, manifest, installer, archive, receipt, output = _prebuilt_fixture(tmp_path, monkeypatch)
    if damage == "inventory":
        manifest["program_files"][0]["sha256"] = "f" * 64
        (current / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    elif damage == "zip-content":
        archive.write_bytes(b"X" * archive.stat().st_size)
    else:
        receipt["cpu_data_companion"]["sha256"] = "f" * 64
        Path(str(installer) + ".json").write_text(json.dumps(receipt), encoding="utf-8")
    source_bytes = archive.read_bytes()

    def forbidden(*args, **kwargs):
        raise AssertionError("An explicit prebuilt failure must not be hidden by recompression or a fallback.")

    monkeypatch.setattr(cpu, "_write_archive", forbidden)
    with pytest.raises(ValueError, match="release.cpu_prebuilt_|release.cpu_cache_archive_"):
        cpu.create_companion(current, output, assets_local_only=True, source_installer=installer, cache_policy="prefer")
    assert archive.read_bytes() == source_bytes
    assert output.exists() is (damage == "compressed-binding")


def test_miss_then_cross_candidate_hit_proves_content_and_keeps_one_locked_handle(tmp_path, monkeypatch):
    first, manifest = _candidate(tmp_path / "candidate-a")
    second, _ = _candidate(tmp_path / "candidate-b", "b")
    root = tmp_path / "cache"
    out_a, out_b = tmp_path / "first.cpu-data.zip", tmp_path / "\u7f13\u5b58 result.cpu-data.zip"
    binding_a, miss = _create(first, out_a, root)
    legacy_output = tmp_path / "legacy.cpu-data.zip"
    legacy_binding = legacy_cpu.create_companion(first, legacy_output, assets_local_only=True)
    assert binding_a == legacy_binding and out_a.read_bytes() == legacy_output.read_bytes()
    assert miss["mode"] == "miss_created"
    if cpu.zlib.__spec__.origin == "built-in":
        assert miss["writer"]["zlib_implementation"] == {"kind": "built-in", "origin": "built-in",
            "python_runtime_sha256": miss["writer"]["python_runtime_sha256"]}
    else:
        assert miss["writer"]["zlib_implementation"]["kind"] == "extension"
    assert miss["candidate_cpu_source_bytes_read"] == sum(row["size_bytes"] for row in cpu.selected_files(manifest))
    assert miss["archive_uncompressed_bytes_verified"] == 0
    cache_file = Path(miss["cache_entry"]) / "payload.cpu-data.zip"
    observed_locks = []
    real_copy = cpu._copy_archive

    def guarded_copy(stream, output, guard, observation):
        assert stream.fileno() >= 0
        with pytest.raises(PermissionError):
            with cache_file.open("r+b"):
                pass
        with pytest.raises(PermissionError):
            cache_file.rename(cache_file.with_name("must-not-rename.zip"))
        observed_locks.append(os.fstat(stream.fileno()).st_ino)
        return real_copy(stream, output, guard, observation)

    def no_compression(*args, **kwargs):
        pytest.fail("A verified cache hit must not compress or read candidate CPU source files.")

    monkeypatch.setattr(cpu, "_write_archive", no_compression)
    monkeypatch.setattr(cpu, "_copy_archive", guarded_copy)
    binding_b, hit = _create(second, out_b, root)
    assert hit["mode"] == "hit_verified" and hit["content_key"] == miss["content_key"]
    assert hit["candidate_cpu_source_bytes_read"] == 0
    assert hit["archive_uncompressed_bytes_verified"] == binding_b["uncompressed_bytes"]
    assert hit["archive_files_verified"] == binding_b["file_count"]
    assert hit["phase_duration_ms"]["cache_archive_validation"] is not None
    assert hit["phase_duration_ms"]["archive_copy_and_hash"] is not None
    assert hit["phase_duration_ms"]["archive_write"] is None
    assert hit["phase_duration_ms"]["total"] >= hit["phase_duration_ms"]["cache_archive_validation"]
    assert observed_locks == [cache_file.stat().st_ino]
    assert binding_a["build_id"] != binding_b["build_id"]
    assert binding_a["sha256"] == binding_b["sha256"] == hashlib.sha256(out_b.read_bytes()).hexdigest()
    assert out_a.read_bytes() == out_b.read_bytes()
    assert len({path.stat().st_ino for path in (out_a, out_b, cache_file)}) == 3
    assert all(path.stat().st_nlink == 1 for path in (out_a, out_b, cache_file))
    assert not list(root.glob(".pending-*")) and not list(root.glob("*.lock"))


def test_poisoned_cache_is_not_authority_and_prefer_has_one_uncached_fallback(tmp_path, monkeypatch):
    candidate, manifest = _candidate(tmp_path / "candidate")
    root = tmp_path / "cache"
    _, original = _create(candidate, tmp_path / "original.cpu-data.zip", root)
    entry = Path(original["cache_entry"])
    archive_path = entry / "payload.cpu-data.zip"
    index_before = (entry / "index.json").read_bytes()
    # Valid CRC, metadata and index, but incorrect payload SHA. A self-consistent ZIP/index is not sufficient.
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as archive:
        for record in cpu.selected_files(manifest):
            info = zipfile.ZipInfo(record["path"], cpu.ZIP_TIME)
            info.compress_type, info.create_system, info.external_attr = zipfile.ZIP_DEFLATED, 3, cpu.ZIP_ATTRIBUTES
            info._compresslevel = 6
            with archive.open(info, "w", force_zip64=True) as stream:
                stream.write(b"x" * record["size_bytes"])
    poisoned = archive_path.read_bytes()
    strict_output = tmp_path / "strict.cpu-data.zip"
    with pytest.raises(ValueError, match="release.cpu_cache_archive_content_invalid"):
        _create(candidate, strict_output, root, policy="strict")
    assert not strict_output.exists()
    compressions = []
    writer = cpu._write_archive

    def count_once(*args, **kwargs):
        compressions.append(True)
        return writer(*args, **kwargs)

    monkeypatch.setattr(cpu, "_write_archive", count_once)
    fallback, rejected = _create(candidate, tmp_path / "fallback.cpu-data.zip", root)
    assert rejected["mode"] == "cache_rejected_uncached"
    assert rejected["rejection_code"] == "release.cpu_cache_archive_content_invalid"
    assert len(compressions) == 1 and fallback["uncompressed_bytes"] == original["uncompressed_bytes"]
    assert rejected["archive_uncompressed_bytes_read"] > 0 and rejected["archive_files_verified"] == 0
    assert rejected["phase_duration_ms"]["cache_archive_validation"] is not None
    assert rejected["phase_duration_ms"]["archive_write"] is not None and rejected["phase_duration_ms"]["archive_hash"] is not None
    assert archive_path.read_bytes() == poisoned and (entry / "index.json").read_bytes() == index_before
    bad_source = candidate / cpu.selected_files(manifest)[0]["path"]
    bad_source.write_bytes(b"y" * bad_source.stat().st_size)
    with pytest.raises(ValueError, match="release.cpu_companion_source_changed"):
        _create(candidate, tmp_path / "bad-source.cpu-data.zip", root)
    assert len(compressions) == 2, "A failed uncached fallback must not retry source compression."


def test_content_writer_invalidation_create_only_and_unsafe_alias_never_fall_back(tmp_path, monkeypatch):
    candidate, manifest = _candidate(tmp_path / "candidate")
    changed, _ = _candidate(tmp_path / "changed", "b", b"new content" * 71)
    root = tmp_path / "cache"
    output = tmp_path / "original.cpu-data.zip"
    _, baseline = _create(candidate, output, root)
    _, content_changed = _create(changed, tmp_path / "changed.cpu-data.zip", root)
    assert content_changed["mode"] == "miss_created" and content_changed["content_key"] != baseline["content_key"]
    with monkeypatch.context() as scope:
        scope.setattr(cpu, "BUFFER_BYTES", cpu.BUFFER_BYTES + 1)
        _, writer_changed = _create(candidate, tmp_path / "writer.cpu-data.zip", root)
    assert writer_changed["mode"] == "miss_created" and writer_changed["content_key"] != baseline["content_key"]
    before = output.read_bytes()
    with pytest.raises(ValueError, match="release.cpu_companion_create_only_output_required"):
        _create(candidate, output, root)
    assert output.read_bytes() == before
    cached = Path(baseline["cache_entry"]) / "payload.cpu-data.zip"
    os.link(cached, tmp_path / "deliberate-alias.zip")
    alias_output = tmp_path / "unsafe.cpu-data.zip"
    incomplete_root, occupied_root = tmp_path / "incomplete-cache", tmp_path / "occupied-cache"
    incomplete = incomplete_root / baseline["content_key"]
    incomplete.mkdir(parents=True)
    marker = incomplete / "keep-unknown-partial"
    marker.write_bytes(b"do not repair or take over")
    occupied_root.mkdir()
    occupied_lock = occupied_root / (baseline["content_key"] + ".lock")
    occupied_lock.write_bytes(b"unknown owner: do not acquire")
    with monkeypatch.context() as scope:
        def no_fallback(*args, **kwargs):
            pytest.fail("Unsafe, locked or incomplete cache must never start source compression.")
        scope.setattr(cpu, "_write_archive", no_fallback)
        with pytest.raises(ValueError, match="release.cpu_cache_ordinary_file_required"):
            _create(candidate, alias_output, root)
        with pytest.raises(ValueError, match="release.cpu_cache_entry_incomplete"):
            _create(candidate, tmp_path / "partial.cpu-data.zip", incomplete_root)
        with pytest.raises(ValueError, match="release.cpu_cache_entry_in_use"):
            _create(candidate, tmp_path / "occupied.cpu-data.zip", occupied_root)
    assert not alias_output.exists() and cached.stat().st_nlink == 2
    assert not (tmp_path / "partial.cpu-data.zip").exists() and not (tmp_path / "occupied.cpu-data.zip").exists()
    assert marker.read_bytes() == b"do not repair or take over" and not list(incomplete_root.glob("*.lock"))
    assert occupied_lock.read_bytes() == b"unknown owner: do not acquire"
    guard = cpu._WindowsCacheIO()
    source, destination = tmp_path / "publish-source", tmp_path / "publish-existing"
    source.mkdir()
    destination.mkdir()
    (destination / "keep").write_bytes(b"existing entry is never replaced")
    try:
        guard.directory(tmp_path)
        guard.directory(source, rename_source=True)
        with pytest.raises(OSError) as error:
            guard.publish(source, destination)
        assert error.value.winerror in (80, 183), "The refusal must prove target collision, not an unrelated sharing failure."
    finally:
        guard.close()
    assert source.is_dir() and (destination / "keep").read_bytes() == b"existing entry is never replaced"


def test_wrapper_native_probe_and_failure_capture_are_redirected_durable_and_before_compression(tmp_path):
    wrapper = TOOLS / "build-windows-test-installer.ps1"
    source = wrapper.read_text(encoding="utf-8-sig")
    assert source.index("Invoke-PackagingProcess 'python-version'") < source.index("Invoke-PackagingProcess 'candidate-verify'")
    assert source.index("Invoke-PackagingProcess 'compiler-version'") < source.index("Invoke-PackagingProcess 'candidate-verify'")
    assert source.index("Invoke-PackagingProcess 'cpu-readiness'") < source.index("Invoke-PackagingProcess 'cpu-companion'")
    assert source.index("Invoke-PackagingProcess 'packaging-provenance-before'") < source.index("Invoke-PackagingProcess 'cpu-companion'")
    assert source.index("Invoke-PackagingProcess 'packaging-provenance-after'") < source.index("Write-NewPackagingJson ($output + '.json')")
    pwsh = os.environ.get("YICHEN_CACHE_TEST_PWSH", shutil.which("pwsh"))
    compiler = Path(os.environ.get("YICHEN_CACHE_TEST_NSIS",
        REPO / ".validation/r13-20261016/nsis-tool/portable-a01/nsis-3.13/Bin/makensis.exe"))
    assert pwsh and Path(pwsh).is_file(), "Set YICHEN_CACHE_TEST_PWSH to an existing PowerShell 7 executable."
    assert compiler.is_file(), "Set YICHEN_CACHE_TEST_NSIS to an existing NSIS compiler; no downloads or silent skips."
    evidence = tmp_path / "native evidence \u6d4b\u8bd5"
    result = subprocess.run([str(pwsh), "-NoProfile", "-File", str(REPO / "tests/release/fixtures/packaging-process.ps1"),
        "-Wrapper", str(wrapper), "-Python", sys.executable, "-Compiler", str(compiler), "-Evidence", str(evidence)],
        capture_output=True, timeout=45, check=False)
    assert result.returncode == 0, result.stderr.decode("utf-8", errors="replace")[-4000:]
    observed = json.loads((evidence / "fixture-observation.json").read_text(encoding="utf-8"))
    assert observed["child_exit"] == 17 and observed["version_exit"] == 0
    assert observed["discovery_count"] >= 2 and observed["ambiguous_rejected"] is True
    assert observed["missing_rejected"] is True and observed["actual_python_probed"] is True
    assert os.path.normcase(observed["selected_python"]) == os.path.normcase(sys.executable)
    assert (evidence / "fixture-child.stdout.log").read_text(encoding="utf-8") == str(evidence) + "\n"
    assert (evidence / "fixture-child.stderr.log").read_text(encoding="utf-8") == "explicit fixture failure\n"
    assert (evidence / "fixture-version.stdout.log").read_text(encoding="utf-8").strip() == "v3.13"
    events = [json.loads(line) for line in (evidence / "events.jsonl").read_text(encoding="utf-8").splitlines()]
    exits = [event for event in events if event["event"] == "natural_exit"]
    assert [(event["stage"], event["exit_code"]) for event in exits] == [
        ("fixture-python-version", 0), ("fixture-child", 17), ("fixture-version", 0)]
    assert all(type(event["pid"]) is int and event["pid"] > 0 for event in exits)
    assert all(event["duration_ms"] >= 0 for event in exits)
