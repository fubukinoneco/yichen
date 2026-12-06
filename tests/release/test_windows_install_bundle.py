import hashlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import zipfile

import pytest


TOOLS = Path(__file__).resolve().parents[2] / "tools" / "release"
sys.path.insert(0, str(TOOLS))
from verify_internal_maintenance import KIND, V2_REQUIRED, V2_SCOPE

BUNDLE = runpy.run_path(str(TOOLS / "prepare-windows-install-bundle.py"))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fake_delivery(tmp_path):
    source = tmp_path / "delivery"
    source.mkdir()
    installer = source / "YiChen-0.1.4-Setup.exe"
    image = b"inert setup fixture"
    installer.write_bytes(image)
    parts = []
    for index, data in enumerate((b"volume-one", b"volume-two"), 1):
        name = f"program.zip.{index:03}"
        (source / name).write_bytes(data)
        parts.append({"name": name, "size_bytes": len(data), "sha256": digest(data)})
    descriptor = {"schema_version": 1, "kind": "installer_whole_program_archive",
                  "build_id": "a" * 64, "version": "0.1.4", "manifest_sha256": "b" * 64,
                  "dependency_lock_sha256": "c" * 64,
                  "program": {"name": "program.zip", "format": "7zip_split_zip", "size_bytes": 20, "parts": parts}}
    raw = json.dumps(descriptor).encode()
    (source / "installer-program.json").write_bytes(raw)
    (source / "update.json").write_bytes(b"machine-only")
    (source / "update.json.minisig").write_bytes(b"machine-only signature")
    (source / "archive-files.txt").write_bytes(b"internal-only")
    receipt = {"status": "compiled_not_runtime_accepted", "package_profile": "internal",
               "startup_protocol": 2, "human_install_payload_directory": "payload",
               "repair_same_build_v1": True,
               "maintenance_gate": {"schema_version": 2, "kind": KIND, "status": "passed", "scope": V2_SCOPE,
                                    "source_inputs_sha256": "1" * 64, "receipt_sha256": "2" * 64, "stdout_sha256": "3" * 64,
                                    "test_count": len(V2_REQUIRED), "candidate_build_id": descriptor["build_id"],
                                    "candidate_manifest_sha256": descriptor["manifest_sha256"]},
               "output": str(installer), "version": descriptor["version"], "build_id": descriptor["build_id"],
               "length": len(image), "sha256": digest(image),
               "program_archive": {**descriptor, "status": "sealed_catalog_layout_admitted",
                                   "archive_root": str(source), "descriptor_sha256": digest(raw)}}
    (source / (installer.name + ".json")).write_text(json.dumps(receipt))
    return installer


def test_explicit_human_payload_names_and_standard_outer_byte_split(tmp_path):
    installer = fake_delivery(tmp_path)
    _, entries = BUNDLE["bundle_plan"](installer)
    sink = BUNDLE["VolumeSink"](tmp_path / "Setup.zip", 200)
    try:
        BUNDLE["write_zip"](sink, entries, BUNDLE["generated_members"](installer.name))
    finally:
        sink.close()
    assert len(sink.rows) > 1
    assembled = bytearray()
    for index, row in enumerate(sink.rows, 1):
        assert row["name"] == f"Setup.zip.{index:03}"
        part = (tmp_path / row["name"]).read_bytes()
        assert 0 < len(part) == row["size_bytes"] <= 200
        assert digest(part) == row["sha256"]
        assembled.extend(part)
    with zipfile.ZipFile(io.BytesIO(assembled)) as archive:
        assert archive.namelist() == [installer.name, "payload/program.zip.001", "payload/program.zip.002", "INSTALL.txt", "repair.bat"]
        assert archive.testzip() is None
        assert archive.read("payload/program.zip.002") == b"volume-two"
        bat = archive.read("repair.bat")
        assert f'start "" /wait "%~dp0{installer.name}" /REPAIR\r\n'.encode("ascii") in bat
        assert b"exit /b %result%" in bat
        assert b"*" not in bat and b"update-online" not in bat and b"github" not in bat.lower()
        assert b"\n" not in bat.replace(b"\r\n", b"")


@pytest.mark.parametrize("version", ["0.2.1", "0.2.2", "0.2.2-rc.1"])
def test_windows_11_requirement_is_the_first_modern_install_instruction_only(version):
    install_modern = dict(BUNDLE["generated_members"](f"YiChen-{version}-Setup.exe"))["INSTALL.txt"]
    install_020 = dict(BUNDLE["generated_members"]("YiChen-0.2.0-Setup.exe"))["INSTALL.txt"]
    assert install_modern.startswith(b"\xef\xbb\xbf")
    lines = install_modern.decode("utf-8-sig").split("\r\n", 3)
    assert lines[:3] == [
        "系统要求：Windows 11（x64）。不支持 Windows 10、Windows Server 或 ARM64。",
        "Requires Windows 11 on x64 (AMD64). Windows 10, Windows Server and ARM64 are not supported.",
        "",
    ]
    assert lines[3].encode("utf-8-sig") == install_020
    assert install_020.decode("utf-8-sig").startswith("将同一发行的所有下载分卷放在同一目录。")


def test_rejects_payload_same_size_tamper_and_old_flat_wrapper(tmp_path):
    installer = fake_delivery(tmp_path)
    _, entries = BUNDLE["bundle_plan"](installer)
    (installer.parent / "program.zip.002").write_bytes(b"volume-bad")
    sink = BUNDLE["VolumeSink"](tmp_path / "Setup.zip", 200)
    try:
        with pytest.raises(ValueError, match="member_changed"):
            BUNDLE["write_zip"](sink, entries, BUNDLE["generated_members"](installer.name))
    finally:
        sink.close()
    path = installer.with_name(installer.name + ".json")
    receipt = json.loads(path.read_text())
    del receipt["human_install_payload_directory"]
    path.write_text(json.dumps(receipt))
    with pytest.raises(ValueError, match="installer_binding_invalid"):
        BUNDLE["bundle_plan"](installer)


@pytest.mark.parametrize("capability", [None, False, "true", 1])
def test_rejects_installer_without_actual_repair_capability(tmp_path, capability):
    installer = fake_delivery(tmp_path)
    path = installer.with_name(installer.name + ".json")
    receipt = json.loads(path.read_text())
    receipt["repair_same_build_v1"] = capability
    path.write_text(json.dumps(receipt))
    with pytest.raises(ValueError, match="installer_binding_invalid"):
        BUNDLE["bundle_plan"](installer)


@pytest.mark.parametrize("change", [None, {"schema_version": 1}, {"status": "failed"}, {"test_count": 0},
                                     {"candidate_manifest_sha256": "f" * 64}])
def test_bundle_requires_the_compiled_receipt_to_bind_the_v2_gate(tmp_path, change):
    installer = fake_delivery(tmp_path)
    path = installer.with_name(installer.name + ".json")
    receipt = json.loads(path.read_text())
    if change is None:
        del receipt["maintenance_gate"]
    else:
        receipt["maintenance_gate"].update(change)
    path.write_text(json.dumps(receipt))
    with pytest.raises(ValueError, match="maintenance_gate_compiled_binding_invalid"):
        BUNDLE["bundle_plan"](installer)


@pytest.mark.parametrize("name", ["Setup.exe", "YiChen-*-Setup.exe", 'YiChen-0.1.4\"&exit-Setup.exe'])
def test_repair_launcher_rejects_unbound_or_command_injected_names(name):
    with pytest.raises(ValueError, match="installer_binding_invalid"):
        BUNDLE["generated_members"](name)


def test_small_bundle_is_one_zip_and_receipt_is_not_an_attachment(tmp_path, monkeypatch):
    installer = fake_delivery(tmp_path)
    output = tmp_path / "attachments"
    evidence = tmp_path / "bundle.json"
    tool = tmp_path / "7za.exe"
    tool.write_bytes(b"inert tool fixture")

    def inspect(args, **kwargs):
        with zipfile.ZipFile(args[-1]) as bundle:
            if args[1] == "l":
                return subprocess.CompletedProcess(args, 0, "".join(f"Path = {name}\n" for name in bundle.namelist()))
            assert args[1] == "t" and bundle.testzip() is None
            return subprocess.CompletedProcess(args, 0)

    monkeypatch.setattr(subprocess, "run", inspect)
    with pytest.raises(ValueError, match="paths_conflict"):
        BUNDLE["prepare"](installer, installer.parent / ".." / "delivery" / "unsafe", evidence, tool)
    result = BUNDLE["prepare"](installer, output, evidence, tool)
    assert result["status"] == "package_integrity_checked_not_installation_accepted"
    assert len(result["volumes"]) == 1
    only = result["volumes"][0]
    assert only["name"].endswith(".zip")
    assert list(output.iterdir()) == [output / only["name"]]
    assert json.loads(evidence.read_text()) == result
