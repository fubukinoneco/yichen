from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import uuid
import zipfile

import pytest


ROOT = Path(__file__).resolve().parents[2]
SAFETY_SCRIPT = ROOT / "tools/release/release-target-safety.ps1"
PUBLISH_SCRIPT = ROOT / "tools/release/publish-release-archive.ps1"
BUILD_CLEANUP_SCRIPT = ROOT / "tools/release/clean-build-children.ps1"
SOURCE_CLEANUP_SCRIPT = ROOT / "tools/release/clean-source-worktree.ps1"
ARCHIVE_WRITER_PATH = ROOT / "tools/release/create_verified_release_archive.py"
ARCHIVE_WRITER_SPEC = importlib.util.spec_from_file_location(
    "create_verified_release_archive_for_target_safety",
    ARCHIVE_WRITER_PATH,
)
assert ARCHIVE_WRITER_SPEC is not None and ARCHIVE_WRITER_SPEC.loader is not None
ARCHIVE_WRITER = importlib.util.module_from_spec(ARCHIVE_WRITER_SPEC)
ARCHIVE_WRITER_SPEC.loader.exec_module(ARCHIVE_WRITER)


def _pwsh() -> str:
    executable = shutil.which("pwsh")
    assert executable is not None
    return executable


def _target() -> Path:
    return ROOT / "build" / f".release-target-safety-{uuid.uuid4().hex}"


def _run_guard(
    target: Path,
    *,
    remove: bool = False,
    allow_embedded_dependency_data: bool = False,
) -> subprocess.CompletedProcess[str]:
    command = [
        _pwsh(),
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        str(SAFETY_SCRIPT),
        "-TargetRoot",
        str(target),
    ]
    if remove:
        command.append("-Remove")
    if allow_embedded_dependency_data:
        command.append("-AllowEmbeddedDependencyData")
    return subprocess.run(
        command,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def _run_publisher(candidate: Path, archive: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(PUBLISH_SCRIPT),
            "-CandidateRoot",
            str(candidate),
            "-ArchivePath",
            str(archive),
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def _run_build_cleanup(
    build_root: Path, *, script: Path = BUILD_CLEANUP_SCRIPT, execute: bool = False,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(script),
            "-BuildRoot",
            str(build_root),
            *(["-Execute"] if execute else []),
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def _write_archive_candidate(candidate: Path) -> None:
    candidate.mkdir(parents=True)
    for relative in ARCHIVE_WRITER.REQUIRED_RELATIVE_PATHS:
        if relative == "SHA256SUMS.txt":
            continue
        path = candidate / Path(relative)
        path.parent.mkdir(parents=True, exist_ok=True)
        if relative in (
            ARCHIVE_WRITER.RESOURCE_STAGE1_MANIFESTS
            | ARCHIVE_WRITER.RESOURCE_STAGE2_MANIFESTS
            | ARCHIVE_WRITER.RESOURCE_STAGE3_MANIFESTS
        ):
            path.write_bytes((ROOT / relative).read_bytes())
        else:
            path.write_bytes((relative + "\n").encode("utf-8"))

    (candidate / "yichen-release-manifest.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "product": "\u6613\u8fb0",
                "version": "0.1.0",
                "platform": "windows-x86_64",
                "executable": "yichen.exe",
                "distribution": "portable-release",
                "package_profile": "official",
                "model_assets": "embedded",
                "temporary_auth_bypass_capable": False,
            }
        ),
        encoding="utf-8",
    )

    model_root = candidate / "runtime/model-assets/models"
    model_files = sorted(path for path in model_root.rglob("*") if path.is_file())
    model_digest = hashlib.sha256()
    model_total_bytes = 0
    for path in model_files:
        content = path.read_bytes()
        relative = path.relative_to(model_root).as_posix()
        model_total_bytes += len(content)
        model_digest.update(
            f"{relative}\0{len(content)}\0{hashlib.sha256(content).hexdigest()}\n".encode(
                "utf-8"
            )
        )
    (candidate / "yichen-model-assets-manifest.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "profile": "official",
                "source_kind": "embedded",
                "present": sorted(ARCHIVE_WRITER.REQUIRED_MODEL_IDS),
                "missing": [],
                "file_count": len(model_files),
                "total_bytes": model_total_bytes,
                "tree_sha256": model_digest.hexdigest(),
            }
        ),
        encoding="utf-8",
    )

    sums = []
    for path in sorted(item for item in candidate.rglob("*") if item.is_file()):
        relative = path.relative_to(candidate).as_posix()
        if relative != "SHA256SUMS.txt":
            sums.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {relative}")
    (candidate / "SHA256SUMS.txt").write_text(
        "\n".join(sums) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def test_release_target_guard_removes_only_an_unoccupied_generated_tree() -> None:
    target = _target()
    target.mkdir(parents=True)
    (target / "sentinel.txt").write_text("generated", encoding="utf-8")

    result = _run_guard(target, remove=True)

    assert result.returncode == 0, result.stderr
    assert not target.exists()


def test_release_target_guard_preserves_nested_persistent_data() -> None:
    target = _target()
    data_root = target / "nested-release" / "data"
    data_root.mkdir(parents=True)
    sentinel = data_root / "sentinel.txt"
    sentinel.write_text("personal", encoding="utf-8")

    result = _run_guard(target, remove=True)

    assert result.returncode != 0
    assert "contains persistent data" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "personal"
    shutil.rmtree(target)


@pytest.mark.parametrize("relative", ["resource-data", "nested/RESOURCE-DATA", "runtime/ocr-runtime/python-runtime/numpy/resource-data"])
@pytest.mark.parametrize("candidate_mode", [False, True])
def test_resource_data_prevents_release_target_removal(relative: str, candidate_mode: bool) -> None:
    target = _target()
    resources = target / relative
    resources.mkdir(parents=True)
    sentinel = resources / "ordinary.xlsx"
    sentinel.write_bytes(b"synthetic user export")
    try:
        result = _run_guard(target, remove=True, allow_embedded_dependency_data=candidate_mode)
        assert result.returncode != 0
        assert "contains persistent data" in result.stderr
        assert sentinel.read_bytes() == b"synthetic user export"
    finally:
        shutil.rmtree(target)


@pytest.mark.parametrize("child", ["", "new-empty-program"])
@pytest.mark.parametrize("name", ["RESOURCE-DATA", "resource-data.", "resource-data "])
def test_resource_data_cannot_be_a_release_target_or_its_ancestor(child: str, name: str) -> None:
    fixture = _target()
    resources = fixture / name
    target = resources / child if child else resources
    physical_resources = fixture / name.rstrip(" .")
    physical_target = physical_resources / child if child else physical_resources
    physical_target.mkdir(parents=True)
    sentinel = physical_target / "ordinary.docx"
    sentinel.write_bytes(b"independent user file")
    try:
        result = _run_guard(target, remove=True)
        assert result.returncode != 0 and "inside persistent user resources" in result.stderr
        assert sentinel.read_bytes() == b"independent user file"
    finally:
        shutil.rmtree(fixture)


def test_resource_data_alone_marks_a_deployment_ancestor() -> None:
    fixture = _target()
    (fixture / "resource-data").mkdir(parents=True)
    target = fixture / "runtime"
    target.mkdir()
    sentinel = target / "ordinary.txt"
    sentinel.write_bytes(b"preserve deployment sibling")
    try:
        result = _run_guard(target, remove=True)
        assert result.returncode != 0 and "nested inside a deployment" in result.stderr
        assert sentinel.read_bytes() == b"preserve deployment sibling"
    finally:
        shutil.rmtree(fixture)


def test_release_target_guard_allows_vendor_data_only_in_candidate_mode() -> None:
    target = _target()
    vendor_data = (
        target
        / "runtime"
        / "ocr-runtime"
        / "python-runtime"
        / "numpy"
        / "lib"
        / "tests"
        / "data"
    )
    vendor_data.mkdir(parents=True)
    (vendor_data / "fixture.bin").write_bytes(b"dependency fixture")

    result = _run_guard(
        target,
        remove=True,
        allow_embedded_dependency_data=True,
    )

    assert result.returncode == 0, result.stderr
    assert not target.exists()


@pytest.mark.parametrize(
    "relative",
    [
        "runtime/nested/data",
        "runtime/ocr-runtime/assets/data",
        "runtime/ocr-runtime/python-runtime/numpy/runtime_state",
    ],
)
def test_release_target_guard_candidate_mode_rejects_non_dependency_state(
    relative: str,
) -> None:
    target = _target()
    state = target / relative
    state.mkdir(parents=True)
    sentinel = state / "sentinel.txt"
    sentinel.write_text("personal", encoding="utf-8")

    result = _run_guard(
        target,
        remove=True,
        allow_embedded_dependency_data=True,
    )

    assert result.returncode != 0
    assert "contains persistent data" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "personal"
    shutil.rmtree(target)


@pytest.mark.parametrize("owned_name", ["data", "runtime_state"])
def test_release_target_guard_candidate_mode_preserves_owned_state(
    owned_name: str,
) -> None:
    target = _target()
    owned_root = target / owned_name
    owned_root.mkdir(parents=True)
    sentinel = owned_root / "sentinel.txt"
    sentinel.write_text("personal", encoding="utf-8")

    result = _run_guard(
        target,
        remove=True,
        allow_embedded_dependency_data=True,
    )

    assert result.returncode != 0
    assert "contains persistent data" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "personal"
    shutil.rmtree(target)


def test_release_target_guard_rejects_a_data_directory_as_the_target() -> None:
    parent = _target()
    target = parent / "data"
    target.mkdir(parents=True)
    sentinel = target / "sentinel.txt"
    sentinel.write_text("personal", encoding="utf-8")

    result = _run_guard(target, remove=True)

    assert result.returncode != 0
    assert "cannot itself be a persistent data directory" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "personal"
    shutil.rmtree(parent)


def test_release_target_guard_rejects_a_child_of_a_deployment_root() -> None:
    deployment = _target()
    runtime = deployment / "runtime"
    data_root = deployment / "data"
    runtime.mkdir(parents=True)
    data_root.mkdir()
    (deployment / "yichen.exe").write_bytes(b"portable-executable")
    sentinel = runtime / "sentinel.txt"
    sentinel.write_text("runtime", encoding="utf-8")

    result = _run_guard(runtime, remove=True)

    assert result.returncode != 0
    assert "nested inside a deployment or persistent data root" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "runtime"
    shutil.rmtree(deployment)


def test_release_target_guard_checks_the_build_root_for_deployment_markers() -> None:
    marker = ROOT / "build" / "yichen-release-manifest.json"
    if marker.exists():
        pytest.skip("build root already has a release manifest")
    target = _target()
    target.mkdir(parents=True)
    token = uuid.uuid4().hex
    marker.write_text(token, encoding="utf-8")
    try:
        result = _run_guard(target, remove=True)

        assert result.returncode != 0
        assert "root that is itself being used as a deployment" in result.stderr
        assert target.exists()
    finally:
        if marker.exists() and marker.read_text(encoding="utf-8") == token:
            marker.unlink()
        shutil.rmtree(target)


def test_archive_publisher_keeps_the_previous_archive_when_validation_fails() -> None:
    candidate = _target()
    archive = ROOT / "dist" / f".release-archive-safety-{uuid.uuid4().hex}.zip"
    candidate.mkdir(parents=True)
    (candidate / "yichen.exe").write_bytes(b"incomplete")
    archive.write_bytes(b"previous-verified-archive")
    try:
        result = _run_publisher(candidate, archive)

        assert result.returncode != 0
        assert "missing an archive requirement" in result.stderr
        assert archive.read_bytes() == b"previous-verified-archive"
    finally:
        shutil.rmtree(candidate)
        archive.unlink(missing_ok=True)


def test_archive_publisher_atomically_replaces_with_a_clean_top_level() -> None:
    candidate = _target()
    archive = ROOT / "dist" / f".release-archive-safety-{uuid.uuid4().hex}.zip"
    _write_archive_candidate(candidate)
    archive.write_bytes(b"previous-verified-archive")
    try:
        result = _run_publisher(candidate, archive)

        assert result.returncode == 0, result.stderr
        with zipfile.ZipFile(archive) as published:
            names = published.namelist()
        expected_root = candidate.name + "/"
        assert names
        assert all(name.startswith(expected_root) for name in names)
        assert not any("data" in Path(name).parts for name in names)
    finally:
        shutil.rmtree(candidate)
        archive.unlink(missing_ok=True)


def test_archive_publisher_rejects_nested_dist_destinations() -> None:
    candidate = _target()
    archive_parent = ROOT / "dist" / f".release-archive-parent-{uuid.uuid4().hex}"
    archive = archive_parent / "victim.zip"
    _write_archive_candidate(candidate)
    archive_parent.mkdir(parents=True)
    try:
        result = _run_publisher(candidate, archive)

        assert result.returncode != 0
        assert "must be a direct child of dist" in result.stderr
        assert not archive.exists()
    finally:
        shutil.rmtree(candidate)
        shutil.rmtree(archive_parent)


def _cleanup_workspace(tmp_path: Path) -> tuple[Path, Path, Path]:
    workspace = tmp_path / "workspace"
    scripts = workspace / "tools/release"
    scripts.mkdir(parents=True)
    for source in (BUILD_CLEANUP_SCRIPT, SOURCE_CLEANUP_SCRIPT):
        shutil.copy2(source, scripts / source.name)
    return workspace, scripts / BUILD_CLEANUP_SCRIPT.name, scripts / SOURCE_CLEANUP_SCRIPT.name


def _run_source_cleanup(script: Path, path: str, *, execute: bool = False):
    return subprocess.run(
        [_pwsh(), "-NoProfile", "-File", str(script), "-Paths", path,
         *(["-Execute"] if execute else [])],
        check=False, capture_output=True, text=True, encoding="utf-8", errors="replace",
    )


@pytest.mark.parametrize("relative", ["resource-data", "core/resource-data/__pycache__", "build/lib/RESOURCE-DATA",
    "core/resource-data./__pycache__", "core/resource-data /__pycache__"])
def test_resource_data_cannot_be_a_source_cleanup_target(tmp_path: Path, relative: str) -> None:
    workspace, _, script = _cleanup_workspace(tmp_path)
    physical_target = workspace.joinpath(*(part.rstrip(" .") for part in Path(relative).parts))
    physical_target.mkdir(parents=True)
    sentinel = physical_target / "ordinary.pdf"
    sentinel.write_bytes(b"user resource bytes")
    result = _run_source_cleanup(script, relative, execute=True)
    assert result.returncode != 0 and "inside persistent user resources" in result.stderr
    assert sentinel.read_bytes() == b"user resource bytes"


def test_resource_data_prevents_generated_cache_batch_cleanup_and_plan_output(tmp_path: Path) -> None:
    workspace, _, script = _cleanup_workspace(tmp_path)
    generated = workspace / "build/lib"
    resources = generated / "resource-data"
    resources.mkdir(parents=True)
    (resources / "ordinary.pptx").write_bytes(b"synthetic user export")
    result = _run_source_cleanup(script, "build/lib", execute=True)
    assert result.returncode != 0 and "persistent user resources" in result.stderr
    assert (resources / "ordinary.pptx").read_bytes() == b"synthetic user export"
    destination = workspace / "resource-data"
    destination.mkdir()
    result = subprocess.run([_pwsh(), "-NoProfile", "-File", str(script), "-Paths", "build/__pycache__",
        "-PlanPath", str(destination / "plan.json")], check=False, capture_output=True, text=True,
        encoding="utf-8", errors="replace")
    assert result.returncode != 0 and "persistent user resources" in result.stderr
    assert not (destination / "plan.json").exists()


def test_build_cleanup_preserves_local_deployment_and_unique_sources(tmp_path: Path) -> None:
    workspace, script, _ = _cleanup_workspace(tmp_path)
    protected = (
        "build/yichen-local-test/data", "build/model-assets/models",
        "build/ocr-runtime-source", "build/ocr-cuda-runtime-source",
        "build/acceptance-old", "build/runtime", "node_modules",
        "runtime_state", "logs", "var", "artifacts/test_runs/current",
        "dist/.release-staging/current", ".tmp/current-release-evidence",
    )
    for relative in (*protected, "build/lib", "build/bdist.win-amd64"):
        directory = workspace / relative
        directory.mkdir(parents=True)
        (directory / "sentinel.txt").write_text(relative, encoding="utf-8")
    archive = workspace / "dist/yichen-v0.1.0-windows-x64.zip"
    archive.write_bytes(b"release archive")
    plan = _run_build_cleanup(workspace / "build", script=script)
    assert plan.returncode == 0, plan.stderr
    payload = json.loads(plan.stdout)
    assert payload["mode"] == "dry_run"
    assert all((workspace / relative / "sentinel.txt").exists() for relative in protected)
    assert (workspace / "build/lib/sentinel.txt").exists()

    result = _run_build_cleanup(workspace / "build", script=script, execute=True)
    assert result.returncode == 0, result.stderr
    assert not (workspace / "build/lib").exists()
    assert not (workspace / "build/bdist.win-amd64").exists()
    assert all((workspace / relative / "sentinel.txt").exists() for relative in protected)
    assert archive.read_bytes() == b"release archive"


def test_build_cleanup_preflights_all_children_before_removal(tmp_path: Path) -> None:
    workspace, script, _ = _cleanup_workspace(tmp_path)
    safe = workspace / "build/lib"
    unsafe = workspace / "build/bdist.win-amd64/data"
    safe.mkdir(parents=True)
    unsafe.mkdir(parents=True)
    sentinel = safe / "sentinel.txt"
    sentinel.write_text("must-remain", encoding="utf-8")
    result = _run_build_cleanup(workspace / "build", script=script, execute=True)
    assert result.returncode != 0
    assert "persistent data" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "must-remain"
    assert unsafe.exists()


def test_build_cleanup_rejects_a_local_deployment_descendant_as_its_root(tmp_path: Path) -> None:
    workspace, script, _ = _cleanup_workspace(tmp_path)
    target = workspace / "build/yichen-local-test/empty"
    target.mkdir(parents=True)
    result = _run_build_cleanup(target, script=script, execute=True)
    assert result.returncode != 0
    assert "must be build/" in result.stderr
    assert target.exists()


@pytest.mark.skipif(os.name != "nt", reason="Windows junctions are required")
def test_build_cleanup_rejects_a_reparse_root_without_following_it(tmp_path: Path) -> None:
    workspace, script, _ = _cleanup_workspace(tmp_path)
    junction = workspace / "build"
    outside = tmp_path / "outside"
    outside.mkdir()
    result = subprocess.run(
        ["cmd.exe", "/d", "/c", "mklink", "/J", str(junction), str(outside)],
        check=False, capture_output=True, text=True, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if result.returncode != 0:
        pytest.skip(f"junction creation unavailable: {result.stderr}")
    try:
        result = _run_build_cleanup(junction, script=script, execute=True)
        assert result.returncode != 0
        assert "reparse point" in result.stderr
        assert outside.exists()
    finally:
        os.rmdir(junction)


@pytest.mark.parametrize("relative", (
    "build/model-assets", "build/ocr-runtime-source", "node_modules", "runtime_state",
    "logs", "var", ".tmp/unclassified-test-output", "target/debug/deps", "target/release",
))
def test_source_cleanup_refuses_unclassified_or_protected_targets(tmp_path: Path, relative: str) -> None:
    workspace, _, script = _cleanup_workspace(tmp_path)
    target = workspace / relative
    target.mkdir(parents=True)
    result = _run_source_cleanup(script, relative, execute=True)
    assert result.returncode != 0
    assert "Unclassified cleanup target is preserved" in result.stderr
    assert target.exists()


def test_source_cleanup_rejects_root_escape(tmp_path: Path) -> None:
    _, _, script = _cleanup_workspace(tmp_path)
    outside = tmp_path / "outside"
    outside.mkdir()
    result = _run_source_cleanup(script, str(outside), execute=True)
    assert result.returncode != 0
    assert "escaped the project root" in result.stderr
    assert outside.exists()


def test_source_cleanup_requires_explicit_obsolete_targets_for_execution(tmp_path: Path) -> None:
    workspace, _, script = _cleanup_workspace(tmp_path)
    cache = workspace / ".pytest_cache"
    cache.mkdir()
    sentinel = cache / "valid-cache"
    sentinel.write_text("reusable", encoding="utf-8")
    result = subprocess.run(
        [_pwsh(), "-NoProfile", "-File", str(script), "-Execute"],
        check=False, capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    assert result.returncode != 0
    assert "Explicit -Paths are required" in result.stderr
    assert sentinel.read_text(encoding="utf-8") == "reusable"


def test_source_cleanup_plans_exact_incremental_cache_without_removing_it(tmp_path: Path) -> None:
    workspace, _, script = _cleanup_workspace(tmp_path)
    target = workspace / "target/debug/incremental"
    target.mkdir(parents=True)
    (target / "cache.bin").write_bytes(b"regenerable")
    result = _run_source_cleanup(script, "target/debug/incremental")
    assert result.returncode == 0, result.stderr
    plan = json.loads(result.stdout)
    assert len(plan["targets"]) == 1
    assert plan["targets"][0]["relative_path"] == "target/debug/incremental"
    assert plan["targets"][0]["bytes"] == len(b"regenerable")
    assert (target / "cache.bin").exists()


@pytest.mark.skipif(os.name != "nt", reason="Windows process image paths are required")
def test_build_cleanup_preserves_running_generated_binary(tmp_path: Path) -> None:
    workspace, script, _ = _cleanup_workspace(tmp_path)
    target = workspace / "build/lib"
    target.mkdir(parents=True)
    probe = target / "cleanup-probe.exe"
    shutil.copy2(Path(os.environ["SystemRoot"]) / "System32/cmd.exe", probe)
    process = subprocess.Popen(
        [str(probe), "/d", "/c", "ping 127.0.0.1 -n 30 >NUL"],
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        result = _run_build_cleanup(workspace / "build", script=script, execute=True)
        assert result.returncode != 0
        assert "running processes" in result.stderr or "busy executable" in result.stderr
        assert probe.exists()
    finally:
        process.terminate()
        process.wait(timeout=10)


@pytest.mark.skipif(os.name != "nt", reason="Windows process image paths are required")
def test_release_target_guard_preserves_a_tree_with_a_running_executable() -> None:
    target = _target()
    target.mkdir(parents=True)
    probe = target / "release-target-probe.exe"
    shutil.copy2(Path(os.environ["SystemRoot"]) / "System32" / "cmd.exe", probe)
    process = subprocess.Popen(
        [str(probe), "/d", "/c", "ping 127.0.0.1 -n 30 >NUL"],
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        time.sleep(0.5)
        result = _run_guard(target, remove=True)

        assert result.returncode != 0
        assert "contains running processes" in result.stderr
        assert probe.exists()
    finally:
        process.terminate()
        process.wait(timeout=10)
        shutil.rmtree(target)


@pytest.mark.skipif(os.name != "nt", reason="Windows exclusive file handles are required")
def test_release_target_guard_rejects_an_executable_locked_by_an_external_process() -> None:
    target = _target()
    target.mkdir(parents=True)
    probe = target / "locked-but-not-running.exe"
    probe.write_bytes(b"not-a-process-image")
    escaped_probe = str(probe).replace("'", "''")
    lock_command = (
        f"$stream=[System.IO.File]::Open('{escaped_probe}',"
        "[System.IO.FileMode]::Open,[System.IO.FileAccess]::Read,"
        "[System.IO.FileShare]::None);"
        "[Console]::Out.WriteLine('ready');"
        "[Console]::Out.Flush();"
        "Start-Sleep -Seconds 30;"
        "$stream.Dispose()"
    )
    process = subprocess.Popen(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            lock_command,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        assert process.stdout is not None
        assert process.stdout.readline().strip() == "ready"
        result = _run_guard(target, remove=True)

        assert result.returncode != 0
        assert "cannot be opened exclusively" in result.stderr
        assert probe.exists()
    finally:
        process.terminate()
        process.wait(timeout=10)
        shutil.rmtree(target)
