"""Create the human Windows download bundle, separate from machine update assets."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import zipfile

if __name__ == "__main__" and sys.flags.safe_path:
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from verify_internal_maintenance import verify_compiled_gate
from windows_release_policy import requires_windows_11_x64


VOLUME_BYTES = 1900 * 1024**2
HEX = re.compile(r"[0-9a-f]{64}\Z")
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?\Z")
INSTALL_TEXT = (
    "将同一发行的所有下载分卷放在同一目录。\r\n"
    "用支持分卷 ZIP 的工具（例如 7-Zip）打开第一卷并全部解压。\r\n"
    "解压后运行 YiChen-*-Setup.exe；不要移动或改名旁边的 payload 目录。\r\n"
    "需要检查或修复同一版本时，运行此目录的 repair.bat；它只使用旁边的安装包。\r\n"
    "\r\n"
    "Keep all volumes together, open the first with a split-ZIP tool such as 7-Zip,\r\n"
    "extract everything, then run YiChen-*-Setup.exe beside its payload folder.\r\n"
    "Run repair.bat here to check or repair the exact release using this local package.\r\n"
)
INSTALL_WINDOWS_11_REQUIREMENT = (
    "系统要求：Windows 11（x64）。不支持 Windows 10、Windows Server 或 ARM64。\r\n"
    "Requires Windows 11 on x64 (AMD64). Windows 10, Windows Server and ARM64 are not supported.\r\n"
    "\r\n"
)


def plain(path: Path) -> os.stat_result:
    for ancestor in (path, *path.parents):
        info = ancestor.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("release.bundle_link_not_supported")
    return path.stat()


def ordinary(path: Path) -> os.stat_result:
    info = plain(path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("release.bundle_ordinary_file_required")
    return info


def read_metadata(path: Path, limit: int) -> bytes:
    if ordinary(path).st_size > limit:
        raise ValueError("release.bundle_metadata_too_large")
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if not data or len(data) > limit:
        raise ValueError("release.bundle_metadata_invalid")
    return data


def bundle_plan(installer: Path) -> tuple[dict, list[tuple[str, Path, int, str]]]:
    receipt = json.loads(read_metadata(installer.with_name(installer.name + ".json"), 1024**2))
    version = receipt.get("version")
    if (receipt.get("status") != "compiled_not_runtime_accepted" or receipt.get("package_profile") != "internal"
            or receipt.get("startup_protocol") != 2 or receipt.get("human_install_payload_directory") != "payload"
            or receipt.get("repair_same_build_v1") is not True
            or not isinstance(version, str) or not VERSION.fullmatch(version) or len(version) > 64
            or installer.name != f"YiChen-{version}-Setup.exe" or Path(receipt["output"]).absolute() != installer):
        raise ValueError("release.bundle_installer_binding_invalid")
    binding = receipt["program_archive"]
    if (binding.get("status") != "sealed_catalog_layout_admitted"
            or Path(binding["archive_root"]).absolute() != installer.parent
            or binding.get("build_id") != receipt.get("build_id") or binding.get("version") != version):
        raise ValueError("release.bundle_program_binding_invalid")
    raw = read_metadata(installer.parent / "installer-program.json", 256 * 1024)
    descriptor = json.loads(raw)
    if (hashlib.sha256(raw).hexdigest() != binding.get("descriptor_sha256")
            or descriptor.get("schema_version") != 1 or descriptor.get("kind") != "installer_whole_program_archive"
            or any(descriptor.get(key) != binding.get(key) for key in
                   ("build_id", "version", "manifest_sha256", "dependency_lock_sha256", "program"))):
        raise ValueError("release.bundle_descriptor_binding_invalid")
    verify_compiled_gate(receipt.get("maintenance_gate"), build_id=descriptor["build_id"],
                         manifest_sha256=descriptor["manifest_sha256"])
    program = descriptor["program"]
    parts = program["parts"]
    split = program.get("format") == "7zip_split_zip"
    if (program.get("name") != "program.zip" or program.get("format") not in {"zip", "7zip_split_zip"}
            or not isinstance(parts, list) or not 1 <= len(parts) <= 100 or split != (len(parts) > 1)):
        raise ValueError("release.bundle_program_invalid")
    entries = [(installer.name, installer, receipt["length"], receipt["sha256"])]
    for index, part in enumerate(parts, 1):
        expected = f"program.zip.{index:03}" if split else "program.zip"
        if part["name"] != expected:
            raise ValueError("release.bundle_volume_name_invalid")
        entries.append((f"payload/{expected}", installer.parent / expected, part["size_bytes"], part["sha256"]))
    if sum(row[2] for row in entries[1:]) != program["size_bytes"]:
        raise ValueError("release.bundle_volume_total_invalid")
    for _, source, size, digest in entries:
        if type(size) is not int or size <= 0 or not isinstance(digest, str) or not HEX.fullmatch(digest) or ordinary(source).st_size != size:
            raise ValueError("release.bundle_member_binding_invalid")
    return binding, entries


class VolumeSink:
    """One byte stream split into standard .zip.001 volumes, not spanned ZIP."""

    def __init__(self, path: Path, volume_bytes: int):
        self.path = path
        self.volume_bytes = volume_bytes
        self.position = 0
        self.stream = None
        self.rows: list[dict] = []

    def tell(self) -> int:
        return self.position

    def flush(self) -> None:
        if self.stream is not None:
            self.stream.flush()

    def close(self) -> None:
        if self.stream is not None:
            self.stream.close()
            self.rows[-1]["sha256"] = self.digest.hexdigest()
            self.stream = None

    def write(self, data: bytes) -> int:
        remaining = memoryview(data)
        while remaining:
            if self.stream is None or self.rows[-1]["size_bytes"] == self.volume_bytes:
                self.close()
                name = f"{self.path.name}.{len(self.rows) + 1:03}"
                self.stream = self.path.with_name(name).open("xb")
                self.rows.append({"name": name, "size_bytes": 0})
                self.digest = hashlib.sha256()
            row = self.rows[-1]
            chunk = remaining[: self.volume_bytes - row["size_bytes"]]
            self.stream.write(chunk)
            self.digest.update(chunk)
            row["size_bytes"] += len(chunk)
            self.position += len(chunk)
            remaining = remaining[len(chunk):]
        return len(data)


def generated_members(installer_name: str) -> list[tuple[str, bytes]]:
    match = re.fullmatch(r"YiChen-(.+)-Setup\.exe", installer_name)
    if not match or not VERSION.fullmatch(match[1]):
        raise ValueError("release.bundle_installer_binding_invalid")
    launcher = (
        "@echo off\r\nsetlocal\r\n"
        f'if not exist "%~dp0{installer_name}" (\r\n'
        "  echo Missing matching Setup EXE. Extract every volume beside this BAT.\r\n"
        "  pause >nul\r\n  exit /b 2\r\n)\r\n"
        f'start "" /wait "%~dp0{installer_name}" /REPAIR\r\n'
        'set "result=%errorlevel%"\r\n'
        'if not "%result%"=="0" pause >nul\r\n'
        "exit /b %result%\r\n"
    ).encode("ascii")
    requirement = INSTALL_WINDOWS_11_REQUIREMENT if requires_windows_11_x64(match[1]) else ""
    return [("INSTALL.txt", (requirement + INSTALL_TEXT).encode("utf-8-sig")), ("repair.bat", launcher)]


def write_zip(sink: VolumeSink, entries: list[tuple[str, Path, int, str]],
              generated: list[tuple[str, bytes]]) -> None:
    with zipfile.ZipFile(sink, "w", compression=zipfile.ZIP_STORED, allowZip64=True) as archive:
        for name, path, size, expected in entries:
            digest = hashlib.sha256()
            snapshot = ordinary(path)
            with path.open("rb") as source, archive.open(name, "w", force_zip64=True) as target:
                original = os.fstat(source.fileno())
                def identity(info: os.stat_result):
                    return info.st_dev, info.st_ino, info.st_nlink, info.st_size, info.st_mtime_ns
                if identity(original) != identity(snapshot) or original.st_size != size:
                    raise ValueError("release.bundle_member_changed")
                remaining = size
                while remaining:
                    data = source.read(min(remaining, 1024 * 1024))
                    if not data:
                        raise ValueError("release.bundle_member_changed")
                    digest.update(data)
                    target.write(data)
                    remaining -= len(data)
                if (source.read(1) or digest.hexdigest() != expected
                        or identity(os.fstat(source.fileno())) != identity(original)):
                    raise ValueError("release.bundle_member_changed")
        for name, content in generated:
            archive.writestr(name, content)


def prepare(installer: Path, output: Path, evidence: Path, seven_zip: Path) -> dict:
    installer, output, evidence, seven_zip = (Path(os.path.abspath(p)) for p in (installer, output, evidence, seven_zip))
    if (evidence.is_relative_to(output) or evidence.is_relative_to(installer.parent)
            or evidence.exists() or evidence.is_symlink()
            or output.is_relative_to(installer.parent) or installer.parent.is_relative_to(output)):
        raise ValueError("release.bundle_paths_conflict")
    for parent in (output.parent, evidence.parent):
        if not stat.S_ISDIR(plain(parent).st_mode):
            raise ValueError("release.bundle_output_parent_invalid")
    ordinary(seven_zip)
    binding, entries = bundle_plan(installer)
    generated = generated_members(installer.name)
    output.mkdir()
    archive = output / f"YiChen-{binding['version']}-Windows-x64-Setup.zip"
    sink = VolumeSink(archive, VOLUME_BYTES)
    try:
        write_zip(sink, entries, generated)
    finally:
        sink.close()
    if len(sink.rows) == 1:
        archive.with_name(sink.rows[0]["name"]).rename(archive)
        sink.rows[0]["name"] = archive.name
    first = output / sink.rows[0]["name"]
    names = [row[0] for row in entries] + [row[0] for row in generated]
    listing = subprocess.run([str(seven_zip), "l", "-slt", "-ba", "-sccUTF-8", str(first)],
                             check=True, capture_output=True, encoding="utf-8").stdout
    actual = [line[7:].replace("\\", "/") for line in listing.splitlines() if line.startswith("Path = ")]
    if sorted(actual) != sorted(names):
        raise ValueError("release.bundle_contents_mismatch")
    subprocess.run([str(seven_zip), "t", "-bd", str(first)], check=True, capture_output=True)
    result = {"schema_version": 1, "status": "package_integrity_checked_not_installation_accepted",
              "version": binding["version"], "build_id": binding["build_id"],
              "descriptor_sha256": binding["descriptor_sha256"], "members": names, "volumes": sink.rows}
    with evidence.open("x", encoding="utf-8", newline="\n") as stream:
        json.dump(result, stream, indent=2)
        stream.write("\n")
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("installer", "output", "evidence", "seven-zip"):
        parser.add_argument("--" + flag, type=Path, required=True)
    args = parser.parse_args()
    try:
        result = prepare(args.installer, args.output, args.evidence, args.seven_zip)
    except (ValueError, OSError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
        parser.exit(2, f"{error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
