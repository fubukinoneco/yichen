from __future__ import annotations

import hashlib
import json
from pathlib import Path
import tomllib


ROOT = Path(__file__).resolve().parents[2]


def test_sidecar_builds_preserve_reusable_pyinstaller_caches() -> None:
    for script in ("build-beichen-sidecar.ps1", "build-llm-workbench-sidecar.ps1"):
        build = (ROOT / "tools/sidecar" / script).read_text(encoding="utf-8")
        assert "--clean" not in build
        assert "--workpath $work" in build
        assert "--noconfirm" in build


def test_sidecar_build_is_locked_and_uses_a_reviewable_directory_bundle() -> None:
    lock = (
        ROOT / "tools/sidecar/requirements-sidecar-build.lock"
    ).read_text(encoding="utf-8")
    spec = (ROOT / "tools/sidecar/beichen-sidecar.spec").read_text(
        encoding="utf-8"
    )
    build = (ROOT / "tools/sidecar/build-beichen-sidecar.ps1").read_text(
        encoding="utf-8"
    )
    project = (ROOT / "pyproject.toml").read_text(encoding="utf-8")

    assert "pyinstaller==6.21.0" in lock
    assert "tzdata==2026.2" in lock
    [timezone_pin] = [line for line in lock.splitlines() if line.startswith("tzdata==")]
    assert timezone_pin in tomllib.loads(project)["project"]["dependencies"]
    assert "websockets==16.0" in lock
    assert "pillow==12.0.0" in lock
    assert '"websockets>=16,<17"' in project
    assert "COLLECT(" in spec
    assert "exclude_binaries=True" in spec
    assert "upx=False" in spec
    assert 'collect_submodules("websockets")' in spec
    assert 'collect_data_files("core")' not in spec
    assert 'collect_submodules("core")' not in spec
    assert 'collect_data_files("core.beichen_hub", excludes=["data_chart_toolkit/assets/vendor"])' in spec
    assert "*chart_vendor_datas," in spec
    assert 'collect_data_files("core.llm_core")' in spec
    assert '"core.yichen_llm_workbench"' in spec
    assert 'Path(source).suffix not in {".py", ".pyc"}' in spec
    assert "requirements-sidecar-build.lock" in build
    assert '$requiredPython = "3.13.9"' in build
    assert "--cache-dir $pipCache" in build
    assert "--only-binary=:all:" in build
    assert "--no-build-isolation" in build
    assert "--no-deps" in build
    assert "--onefile" not in build.lower()
    assert "Push-Location $root" in build
    assert "Pop-Location" in build
    assert build.index("Push-Location $root") < build.index("-m PyInstaller")
    assert build.index("Pop-Location") > build.index("-m PyInstaller")


def test_beichen_builder_pins_local_runtime_layout_for_pyinstaller() -> None:
    build = (ROOT / "tools/sidecar/build-beichen-sidecar.ps1").read_text(encoding="utf-8")
    pyinstaller = build.index("-m PyInstaller")
    assert build.index("$env:YICHEN_LOCAL_RUNTIME_LAYOUT = 'bundled'") < pyinstaller
    assert build.index("} finally {", pyinstaller) < build.index(
        "SetEnvironmentVariable('YICHEN_LOCAL_RUNTIME_LAYOUT', $previousRuntimeLayout"
    )


def test_sidecar_build_lock_includes_native_schedule_dependencies() -> None:
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    schedule_dependency = next(requirement for requirement in project["project"]["dependencies"]
                               if requirement.startswith("python-dateutil=="))
    lock = (ROOT / "tools/sidecar/requirements-sidecar-build.lock").read_text(encoding="utf-8").splitlines()

    # Both frozen builders install the local project without resolving its dependencies.
    assert {schedule_dependency, "six==1.17.0"} <= set(lock)


def test_sidecar_bootstrap_requires_separate_explicit_roots() -> None:
    source = (ROOT / "core/beichen_hub/sidecar.py").read_text(encoding="utf-8")

    assert 'parser.add_argument("--data-root", required=True)' in source
    assert 'parser.add_argument("--resource-root", required=True)' in source
    assert 'raise SidecarBootstrapError("sidecar.root_overlap")' in source
    assert "yichen-postgres" not in source
    assert "psycopg" not in source
    assert "_verify_runtime_dependencies()" in source
    assert 'import websockets' in source
    assert '"sidecar.runtime_dependency_unavailable"' in source


def test_sidecar_entry_dispatches_packaged_vision_utility_without_python_source() -> None:
    entry = (ROOT / "tools/sidecar/beichen-sidecar-entry.py").read_text(
        encoding="utf-8"
    )
    utility = (
        ROOT / "core/beichen_hub/tools/vision_control/utility_cli.py"
    ).read_text(encoding="utf-8")

    assert 'VISION_CONTROL_UTILITY_SWITCH = "--vision-control-utility"' in entry
    assert "vision_control_main(sys.argv[2:])" in entry
    assert 'choices=("quick-capture", "input-control")' in utility
    assert '"runtime_state"' in utility
    assert '"vision-control"' in utility


def test_sidecar_release_verification_pins_python_scripts_and_system_python() -> None:
    source = (ROOT / "tools/sidecar/verify-beichen-sidecar.ps1").read_text(
        encoding="utf-8"
    )

    assert '$env:PATH = ""' in source
    assert '$_.Extension -eq ".pyc"' in source
    assert '$_.Extension -eq ".py"' in source
    assert 'Name -like "python*.exe"' in source
    assert "verify-beichen-sidecar-manifest.ps1" in source
    assert "bundled_script_manifest.json" in source
    assert "source_sha256" in source
    assert "Get-FileHash" in source
    assert "Unexpected Python source in sidecar bundle" in source


def test_local_speech_manifest_pins_notice_and_vits_license() -> None:
    deploy_root = ROOT / "core/llm_core/local_deploy"
    attributes = (ROOT / ".gitattributes").read_text(encoding="utf-8")
    assert "core/llm_core/local_deploy/models/** -text" in attributes
    manifest = json.loads(
        (deploy_root / "speech_models.json").read_text(encoding="utf-8")
    )

    notice = manifest["third_party_notice"]
    _assert_small_manifest_asset(deploy_root, notice)

    vits = next(
        model
        for model in manifest["models"]
        if model["model_id"] == "vits_aishell3_zh_int8"
    )
    license_entry = next(
        item
        for item in vits["files"]
        if item["path"] == "LICENSE-APACHE-2.0.txt"
    )
    license_path = deploy_root / "models" / vits["directory"] / license_entry["path"]
    _assert_small_manifest_asset(license_path.parent, license_entry)
    license_text = license_path.read_text(encoding="utf-8")
    assert "Apache License" in license_text
    assert "Version 2.0, January 2004" in license_text
    assert "END OF TERMS AND CONDITIONS" in license_text
    assert "APPENDIX: How to apply the Apache License to your work." in license_text


def _assert_small_manifest_asset(root: Path, entry: dict[str, object]) -> None:
    path = root / str(entry["path"])
    payload = path.read_bytes()
    assert len(payload) == entry["size"]
    assert hashlib.sha256(payload).hexdigest() == entry["sha256"]


def test_sidecar_vendor_metadata_and_commands_are_present() -> None:
    metadata = json.loads(
        (ROOT / "third_party/beichen-sidecar/windows-x86_64.json").read_text(
            encoding="utf-8"
        )
    )
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))

    assert metadata["version"] == "6.21.0"
    assert metadata["packaging_mode"] == "onedir"
    assert "Bootloader-exception" in metadata["license"]
    assert "build-beichen-sidecar.ps1" in package["scripts"]["sidecar:build"]
    assert "verify-beichen-sidecar.ps1" in package["scripts"]["sidecar:verify"]
    assert "verify-beichen-sidecar-protocol.ps1" in package["scripts"][
        "sidecar:verify"
    ]
