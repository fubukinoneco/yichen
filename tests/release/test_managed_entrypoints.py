from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import pytest

ROOT = Path(__file__).resolve().parents[2]
ASSETS = ROOT / "assets/maintenance"


def write_manifest(root, build, helper_bytes, protocol=1, *, version=None):
    helper = root / "runtime/maintenance/yichen-updater.exe"
    helper.parent.mkdir(parents=True, exist_ok=True)
    helper.write_bytes(helper_bytes)
    manifest = {"schema_version": 2, "build_id": build,
        "activation": {"startup_protocol": protocol},
        "program_files": [{"path": "runtime/maintenance/yichen-updater.exe", "size_bytes": len(helper_bytes),
                           "sha256": hashlib.sha256(helper_bytes).hexdigest()}]}
    if version is not None:
        manifest["version"] = version
    (root / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return helper


def resolve(root):
    return subprocess.run(["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                           str(root / "maintenance.ps1"), "-Operation", "check-deps", "-ResolveOnly"],
                          capture_output=True, timeout=20)


@pytest.mark.parametrize("protocol", [1, 2])
def test_launcher_tracks_active_helper_through_chinese_space_installation(tmp_path, protocol):
    root = tmp_path / "易辰 program space"
    root.mkdir()
    shutil.copyfile(ASSETS / "maintenance.ps1", root / "maintenance.ps1")
    base = write_manifest(root, "a" * 64, b"initial helper never executed", protocol)
    first = resolve(root)
    assert first.returncode == 0, first.stderr
    assert first.stdout.strip()
    active_root = root / ("releases" if protocol == 1 else ".r") / ("b" * (64 if protocol == 1 else 16))
    active_root.mkdir(parents=True)
    assert resolve(root).returncode == 2
    active = write_manifest(active_root, "b" * 64, b"active helper never executed", protocol)
    descriptor = {"schema_version": protocol, "installation_root": "\\\\?\\" + str(root), "data_root": str(root / "data"),
                  "base_build_id": "a" * 64, "active_build_id": "b" * 64, "previous_build_id": None, "session_id": "c" * 64}
    (root / "active-release.json").write_text(json.dumps(descriptor), encoding="utf-8")
    second = resolve(root)
    assert second.returncode == 0, second.stderr
    assert active_root.name.encode() in second.stdout
    assert first.stdout != second.stdout
    if protocol == 2:
        descriptor["active_build_id"] = "b" * 16 + "f" * 48
        (root / "active-release.json").write_text(json.dumps(descriptor), encoding="utf-8")
        assert resolve(root).returncode == 2
        descriptor["active_build_id"] = "b" * 64
        (root / "active-release.json").write_text(json.dumps(descriptor), encoding="utf-8")
    active.write_bytes(b"tampered")
    assert resolve(root).returncode == 2
    assert base.read_bytes() == b"initial helper never executed"


def test_stage_copies_exact_thin_entrypoints_and_reviewed_control_inputs(tmp_path):
    target = tmp_path / "candidate"
    (target / "runtime/maintenance").mkdir(parents=True)
    # The historical blocked-lock layout has no publisher inputs and must not try to fetch any.
    sources = tmp_path / "fixture-source"
    stage_assets = sources / "assets/maintenance"
    shutil.copytree(ASSETS, stage_assets)
    lock = json.loads((stage_assets / "dependencies.json").read_bytes())
    shared = next(row for row in lock["families"] if row["family"] == "shared-gpu")
    shared.update(admission="blocked", blockers=["fixture_not_admitted"], wheels=[], python=None, installed_size_bytes=None)
    (stage_assets / "dependencies.json").write_text(json.dumps(lock), encoding="utf-8")
    stage_tools = sources / "tools/release"
    stage_tools.mkdir(parents=True)
    for name in ("stage-managed-maintenance.ps1", "stage_sovits_bundled_wheels.py", "prepare_sovits_managed_lock.py",
                 "prepare_sovits_source_wheels.py", "prepare_sovits_dependency_candidate.py"):
        shutil.copyfile(ROOT / "tools/release" / name, stage_tools / name)
    script = stage_tools / "stage-managed-maintenance.ps1"
    result = subprocess.run(["pwsh", "-NoProfile", "-File", str(script), "-CandidateRoot", str(target)],
                            capture_output=True, timeout=20)
    assert result.returncode == 0, result.stderr
    for name in ("update.bat", "repair.bat", "maintenance.ps1"):
        assert (target / name).read_bytes() == (stage_assets / name).read_bytes()
    for name in ("check-deps.bat", "update-deps.bat"):
        assert (stage_assets / name).is_file()  # historical source compatibility
        assert not (target / name).exists()
    for name in ("update.json", "dependencies.json"):
        assert (target / "runtime/maintenance" / name).read_bytes() == (stage_assets / name).read_bytes()
    assert (target / "runtime/maintenance/LICENSE-minisign-verify.txt").read_bytes() == (stage_assets / "LICENSE-minisign-verify.txt").read_bytes()
    assert not (target / "runtime/maintenance/sovits-wheels").exists()
    repeat = subprocess.run(["pwsh", "-NoProfile", "-File", str(script), "-CandidateRoot", str(target)],
                            capture_output=True, timeout=20)
    assert repeat.returncode != 0


def test_admitted_lock_requires_explicit_wheelhouse_before_staging_or_building(tmp_path):
    target = tmp_path / "candidate"
    maintenance = target / "runtime/maintenance"
    maintenance.mkdir(parents=True)
    command = ["pwsh", "-NoProfile", "-NonInteractive", "-File"]
    stage = subprocess.run([*command, str(ROOT / "tools/release/stage-managed-maintenance.ps1"),
                            "-CandidateRoot", str(target)], capture_output=True, timeout=20)
    assert stage.returncode != 0 and b"requires an explicit -SoVitsPublisherWheelhouse" in stage.stderr
    assert not list(maintenance.iterdir()) and not (target / "update-deps.bat").exists()
    build = subprocess.run([*command, str(ROOT / "tools/release/build-windows-test-candidate.ps1"),
                            "-OutputRoot", str(target), "-ReleaseVersion", "0.1.1", "-NodeHome", str(tmp_path / "no-node")],
                           capture_output=True, timeout=20)
    assert build.returncode != 0 and b"Supply -SoVitsPublisherWheelhouse" in build.stderr
    assert not list(maintenance.iterdir()) and not (target / "update-deps.bat").exists()


@pytest.fixture(scope="module")
def independent_helper_bytes(tmp_path_factory):
    compiler = Path(os.environ.get("SystemRoot", "C:/Windows")) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    if os.name != "nt" or not compiler.is_file():
        pytest.skip("The Windows .NET console-fixture compiler is required")
    root = tmp_path_factory.mktemp("updater-fixture")
    source = root / "Fixture.cs"
    executable = root / "fixture.exe"
    source.write_text(r"""
using System;
using System.IO;
using System.Reflection;

class Fixture {
    static int Main(string[] args) {
        if (args.Length == 1 && args[0] == "check-install-platform") {
            var observation = Environment.GetEnvironmentVariable("TEST_UPDATE_PLATFORM");
            if (observation == "refused") {
                Console.Error.WriteLine("maintenance.platform.windows_11_x64_required");
                return 2;
            }
            if (observation == "malformed") {
                Console.WriteLine("unexpected result");
                return 0;
            }
            Console.WriteLine("maintenance.platform.windows_11_x64_supported");
            return 0;
        }
        var operation = Environment.GetEnvironmentVariable("TEST_UPDATE_OPERATION");
        var original = Environment.GetEnvironmentVariable("TEST_UPDATE_ORIGINAL");
        var root = Environment.GetEnvironmentVariable("TEST_UPDATE_ROOT");
        var folder = Environment.GetEnvironmentVariable("TEST_UPDATE_FOLDER");
        if (args.Length != (operation == "update-offline" ? 3 : 2) || args[0] != operation ||
            args[1] != root || (operation == "update-offline" && args[2] != folder)) return 91;
        var self = Assembly.GetExecutingAssembly().Location;
        if (self.StartsWith(root + "\\", StringComparison.OrdinalIgnoreCase) ||
            Path.GetDirectoryName(self) != Environment.CurrentDirectory) return 92;
        using (File.Open(original, FileMode.Open, FileAccess.ReadWrite, FileShare.None)) {}
        if (Environment.GetEnvironmentVariable("TEST_UPDATE_NEIGHBOR") == "1")
            File.WriteAllText("unowned.txt", "must be retained");
        Console.WriteLine("fixture:verified independent console");
        var code = int.Parse(Environment.GetEnvironmentVariable("TEST_UPDATE_EXIT"));
        if (code != 0) Console.Error.WriteLine("fixture: original failure");
        return code;
    }
}
""", encoding="ascii")
    compiled = subprocess.run([str(compiler), "/nologo", "/target:exe", f"/out:{executable}", str(source)],
        env={**os.environ, "TEMP": str(root), "TMP": str(root)}, capture_output=True, timeout=30)
    assert compiled.returncode == 0, compiled.stdout + compiled.stderr
    return executable.read_bytes()


def _update_fixture(tmp_path, helper_bytes, *, active=False, version=None):
    root = tmp_path / "易辰 program space"
    root.mkdir()
    shutil.copyfile(ASSETS / "maintenance.ps1", root / "maintenance.ps1")
    data = tmp_path / "external Data" if active else root / "data"
    data.mkdir()
    if active:
        write_manifest(root, "a" * 64, b"inert initial helper", 2)
        helper = write_manifest(root / ".r" / ("b" * 16), "b" * 64, helper_bytes, 2, version=version)
        descriptor = {"schema_version": 2, "installation_root": str(root), "data_root": str(data),
                      "base_build_id": "a" * 64, "active_build_id": "b" * 64, "previous_build_id": None, "session_id": "c" * 64}
        (root / "active-release.json").write_text(json.dumps(descriptor), encoding="utf-8")
    else:
        helper = write_manifest(root, "a" * 64, helper_bytes, version=version)
    temp = tmp_path / "independent [temp] 目录"
    temp.mkdir()
    return root, data, helper, temp


def _run_update(root, helper, temp, operation="update-online", *, folder=None, code=0, neighbor=False, script=None,
                platform="supported"):
    env = {**os.environ, "TEMP": str(temp), "TMP": str(temp), "TEST_UPDATE_OPERATION": operation,
           "TEST_UPDATE_ROOT": str(root), "TEST_UPDATE_ORIGINAL": str(helper), "TEST_UPDATE_EXIT": str(code),
           "TEST_UPDATE_FOLDER": str(folder) if folder else "", "TEST_UPDATE_NEIGHBOR": "1" if neighbor else "0",
           "TEST_UPDATE_PLATFORM": platform}
    cmd = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
           str(script or root / "maintenance.ps1"), "-Operation", operation]
    if folder is not None:
        cmd.extend(["-OfflineFolder", str(folder)])
    return subprocess.run(cmd, cwd=root, env=env, capture_output=True, timeout=30)


@pytest.mark.parametrize("operation", ["update-online", "update-offline", "repair-online"])
@pytest.mark.parametrize("platform", ["refused", "malformed"])
@pytest.mark.parametrize("version", ["0.2.1", "0.2.2"])
def test_launcher_refuses_unknown_or_unsupported_platform_before_staging(
    tmp_path, independent_helper_bytes, operation, platform, version,
):
    root, data, helper, temp = _update_fixture(tmp_path, independent_helper_bytes, active=True, version=version)
    folder = tmp_path / "unopened release folder" if operation == "update-offline" else None
    result = _run_update(root, helper, temp, operation, folder=folder, platform=platform)
    assert result.returncode == 2, result.stdout + result.stderr
    marker = b"windows_11_x64_required" if platform == "refused" else b"windows_11_x64_detection_unavailable"
    assert marker in result.stderr
    assert b"failure_receipt" not in result.stderr
    assert b"fixture:verified" not in result.stdout
    assert not list(temp.iterdir())
    assert not list(data.iterdir())


def test_platform_admission_keeps_021_detached_launch_and_older_release_contract(tmp_path, independent_helper_bytes):
    for version, platform in [("0.2.1", "supported"), ("0.2.0", "refused")]:
        fixture = tmp_path / version
        fixture.mkdir()
        root, _, helper, temp = _update_fixture(fixture, independent_helper_bytes, version=version)
        result = _run_update(root, helper, temp, platform=platform)
        assert result.returncode == 0, result.stdout + result.stderr
        assert b"fixture:verified independent console" in result.stdout
        assert not list(temp.iterdir())


@pytest.mark.parametrize("operation", ["update-online", "update-offline"])
def test_update_uses_independent_sealed_copy_and_frees_installed_executable(tmp_path, independent_helper_bytes, operation):
    offline = operation == "update-offline"
    root, _, helper, temp = _update_fixture(tmp_path, independent_helper_bytes, active=offline)
    folder = tmp_path / "更新包 release files" if offline else None
    if folder:
        folder.mkdir()
    result = _run_update(root, helper, temp, operation, folder=folder)
    assert result.returncode == 0, result.stdout + result.stderr
    assert b"fixture:verified independent console" in result.stdout
    assert helper.read_bytes() == independent_helper_bytes
    assert not list(temp.iterdir())


@pytest.mark.parametrize("active", [False, True])
def test_repair_stages_helper_and_passes_installation_root_even_from_selected_slot(
    tmp_path, independent_helper_bytes, active,
):
    root, _, helper, temp = _update_fixture(tmp_path, independent_helper_bytes, active=active)
    script = helper.parents[2] / "maintenance.ps1"
    if active:
        shutil.copyfile(ASSETS / "maintenance.ps1", script)
        (root / "maintenance.ps1").unlink()
    result = _run_update(root, helper, temp, "repair-online", code=3, script=script)
    assert result.returncode == 3, result.stdout + result.stderr
    assert b"fixture:verified independent console" in result.stdout
    assert b"failure_receipt" not in result.stderr
    assert not list(temp.iterdir())


def test_repair_refuses_a_previous_slot_without_staging_or_executing_it(tmp_path, independent_helper_bytes):
    root, _, helper, temp = _update_fixture(tmp_path, independent_helper_bytes, active=True)
    previous = root / ".r" / ("c" * 16)
    previous.mkdir()
    script = previous / "maintenance.ps1"
    shutil.copyfile(ASSETS / "maintenance.ps1", script)
    result = _run_update(root, helper, temp, "repair-online", script=script)
    assert result.returncode == 2
    assert b"maintenance.launcher.repair_requires_active_slot" in result.stderr
    assert b"fixture:verified" not in result.stdout
    assert not list(temp.iterdir())


def test_update_keeps_failure_receipt_and_original_child_status(tmp_path, independent_helper_bytes):
    root, _, helper, temp = _update_fixture(tmp_path, independent_helper_bytes)
    result = _run_update(root, helper, temp, code=7)
    assert result.returncode == 7, result.stdout + result.stderr
    assert b"fixture: original failure" in result.stderr
    stage, = list(temp.iterdir())
    assert (stage / "yichen-updater.exe").read_bytes() == independent_helper_bytes
    assert json.loads((stage / "failure.json").read_bytes()) == {
        "schema_version": 1, "operation": "update-online", "state": "helper_exit", "exit_code": 7,
    }


def test_update_cleanup_never_removes_an_unowned_neighbor(tmp_path, independent_helper_bytes):
    root, _, helper, temp = _update_fixture(tmp_path, independent_helper_bytes)
    result = _run_update(root, helper, temp, neighbor=True)
    assert result.returncode == 0, result.stdout + result.stderr
    stage, = list(temp.iterdir())
    assert [entry.name for entry in stage.iterdir()] == ["unowned.txt"]
    assert (stage / "unowned.txt").read_text(encoding="ascii") == "must be retained"


@pytest.mark.parametrize("boundary", ["program", "data"])
def test_update_refuses_a_temp_location_inside_program_or_data(tmp_path, independent_helper_bytes, boundary):
    root, data, helper, _ = _update_fixture(tmp_path, independent_helper_bytes, active=True)
    unsafe = (root if boundary == "program" else data) / "temporary"
    unsafe.mkdir()
    result = _run_update(root, helper, unsafe)
    assert result.returncode == 2 and b"maintenance.launcher.independent_temp_required" in result.stderr
    assert b"fixture:verified" not in result.stdout
    assert not list(unsafe.iterdir())
