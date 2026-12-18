"""The pinned Windows command runtime slot shared by both packaged hosts."""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZipFile

from core.shared import windows_command_tools as tools
from tools.release.release_source_inputs import ROOT, _decode_json, plain, read_json
from tools.release.windows_release_policy import uses_bundled_windows_delivery

RUNTIME_ID = "windows-command-sandbox"
SLOT = f"runtime/{RUNTIME_ID}"
PIN = "architecture/windows_command_sandbox_runtime.json"
PROVENANCE = f"{SLOT}/source.json"
EXE = "codex-app-server.exe"
UPSTREAM_EXE = "codex-app-server-x86_64-pc-windows-msvc.exe"
NOTICE_INPUT = Path("third_party") / RUNTIME_ID / "notices"
NOTICES = ("aws-lc-NOTICE.txt", "aws-lc-sys-LICENSE.txt", "codex-LICENSE.txt", "codex-NOTICE.txt",
           "fiat-crypto-LICENSE.txt", "jitterentropy-LICENSE.bsd.txt", "microsoft-mxc-LICENSE.txt")
# Recipient documents are ordinary sealed program files, not part of the sandbox slot protocol.
SYMPHONIA_DOCS = "docs/third-party/codex-app-server"
SYMPHONIA_EXE_SHA256 = "673affa9804325a72721f76db9f2427d6549f30f3ad0da621f30eceed81df0bf"
SYMPHONIA_NOTICES = {
    "symphonia-0.6.0-LICENSE.txt": (16725, "c76f740d1521b9bed9ca7a04ad526c310493c62621b1341d623b431736533b30"),
    "symphonia-0.6.0-SOURCE.md": (4674, "6173a451ed6fdb4cc84740eb42d137db04d9976b2dcc7fd11eb966e9d563316d"),
}
LIMIT = 64 * 1024
HEX = re.compile(r"[0-9a-f]{64}\Z")
COMMIT = re.compile(r"[0-9a-f]{40}\Z")
PROTOCOL = "yichen.windows-command-sandbox.codex-mxc.v1"
LOCAL_ONLY = "release.command_sandbox_redistribution_not_admitted"
TOOLS_PIN = "architecture/windows_command_tools_runtime.json"
JAVA_PIN = "architecture/windows_command_java_runtime.json"
JAVA_LOCAL_ONLY = "release.command_java_redistribution_not_admitted"
# Supplemental public delivery evidence, separate from the installed v2 probe.
# Changing the latter would invalidate the updater already shipped in 0.2.4.
_REVIEWED_COMMAND_SOURCES = {
    "command/CPython-3.13.17-Expat-2.8.5-COPYING.txt": (1144, "31b15de82aa19a845156169a17a5488bf597e561b2c318d159ed583139b25e87"),
    "command/CPython-3.13.17-HACL-MIT-notice.txt": (1207, "998ce04fb8ad9dedb0bc1b44938f8c3dcf1089780fa105ce1c8c30fb5554d78c"),
    "command/CPython-3.13.17-libmpdec-4.0.0-COPYRIGHT.txt": (1285, "2713324211652ce4a60e6e21e54f9dc3004299e591b0933a352f1a89c5fb53c2"),
    "command/OpenJDK21U-jdk-sources_21.0.13.1_2.tar.gz": (115300994, "427e3eaec042f61c93258b5a42c86f3ddbad45a2ba95132dd4a3e3c07414bc8c"),
    "command/OpenJDK21U-jdk_x64_windows_hotspot_21.0.13.1_2.zip.json": (31266, "eb05ddc92d3be26198938436b58ac49e60a39bfd02a5f1bdf70c45d2b7b9f6a8"),
    "command/temurin-build-8d9fd6fa96e5066571a13823b07c2934e5958d8b.tar.gz": (625949, "0c9489a96b3c58c463327af7b33c147f2855da79a032ccad7aca2b9f377e5eea"),
}


def byte_lock(path: str, raw: bytes) -> dict:
    return {"path": path, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}


def ordinary(path: Path):
    info = plain(path).lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("release.command_sandbox_ordinary_file_required")
    return info


def small_file(path: Path) -> bytes:
    info = ordinary(path)
    if not 0 < info.st_size <= LIMIT:
        raise ValueError("release.command_sandbox_metadata_size_invalid")
    with path.open("rb") as stream:
        raw = stream.read(info.st_size + 1)
    if len(raw) != info.st_size:
        raise ValueError("release.command_sandbox_input_changed")
    return raw


def manifest_bytes(pin: dict) -> bytes:
    value = {"protocol": PROTOCOL, "codex_commit": pin["codex"]["commit"],
             "executable": EXE, "sha256": pin["program_files"][0]["sha256"]}
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode("utf-8")


def load_source(repository: Path = ROOT) -> tuple[dict, bytes]:
    raw = small_file(repository / PIN)
    pin = _decode_json(raw)
    invalid = "release.command_sandbox_source_pin_invalid"
    if (not isinstance(pin, dict) or set(pin) != {"schema_version", "runtime_id", "platform", "distribution_scope",
            "redistribution_gap", "protocol", "codex", "mxc", "aws_lc", "notice_urls", "program_files"}
            or type(pin["schema_version"]) is not int or pin["schema_version"] != 1 or pin["runtime_id"] != RUNTIME_ID
            or pin["platform"] != "windows-x86_64" or pin["distribution_scope"] != "internal_local_validation_only"
            or pin["redistribution_gap"] != "exact_executable_linked_component_notices_not_established"
            or pin["protocol"] != PROTOCOL):
        raise ValueError(invalid)
    codex, mxc = pin["codex"], pin["mxc"]
    if (set(codex) != {"version", "commit", "license", "archive", "binary_url"}
            or set(mxc) != {"version", "commit", "license"}
            or not COMMIT.fullmatch(codex["commit"]) or not COMMIT.fullmatch(mxc["commit"])
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+", codex["version"])
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", mxc["version"])
            or codex["license"] != "Apache-2.0" or mxc["license"] != "MIT"):
        raise ValueError(invalid)
    release = f"https://github.com/openai/codex/releases/download/rust-v{codex['version']}/{UPSTREAM_EXE}"
    archive = codex["archive"]
    if (codex["binary_url"] != release or set(archive) != {"url", "size_bytes", "sha256"}
            or archive["url"] != release + ".tar.gz" or type(archive["size_bytes"]) is not int
            or not 0 < archive["size_bytes"] < 400 * 1024**2 or not HEX.fullmatch(archive["sha256"])):
        raise ValueError(invalid)
    upstream = f"https://raw.githubusercontent.com/openai/codex/{codex['commit']}"
    aws_lc = pin["aws_lc"]
    if (set(aws_lc) != {"version", "source_commit", "native_commit", "archive"}
            or not COMMIT.fullmatch(aws_lc["source_commit"]) or not COMMIT.fullmatch(aws_lc["native_commit"])
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", aws_lc["version"])):
        raise ValueError(invalid)
    crate = f"https://static.crates.io/crates/aws-lc-sys/aws-lc-sys-{aws_lc['version']}.crate"
    crate_pin = aws_lc["archive"]
    if (set(crate_pin) != {"url", "size_bytes", "sha256"} or crate_pin["url"] != crate
            or type(crate_pin["size_bytes"]) is not int or not 0 < crate_pin["size_bytes"] < 64 * 1024**2
            or not HEX.fullmatch(crate_pin["sha256"])):
        raise ValueError(invalid)
    awsnative = f"https://raw.githubusercontent.com/aws/aws-lc/{aws_lc['native_commit']}"
    if pin["notice_urls"] != {
            "aws-lc-NOTICE.txt": f"{awsnative}/NOTICE", "aws-lc-sys-LICENSE.txt": crate,
            "codex-LICENSE.txt": f"{upstream}/LICENSE", "codex-NOTICE.txt": f"{upstream}/NOTICE",
            "fiat-crypto-LICENSE.txt": crate,
            "jitterentropy-LICENSE.bsd.txt": f"{awsnative}/third_party/jitterentropy/jitterentropy-library/LICENSE.bsd",
            "microsoft-mxc-LICENSE.txt": f"https://raw.githubusercontent.com/microsoft/mxc/{mxc['commit']}/LICENSE.md"}:
        raise ValueError(invalid)
    rows = pin["program_files"]
    wanted = [f"{SLOT}/{EXE}", f"{SLOT}/manifest.json", *(f"{SLOT}/notices/{name}" for name in NOTICES)]
    if (not isinstance(rows, list) or len(rows) != len(wanted)
            or any(set(row) != {"path", "size_bytes", "sha256"} or row["path"] != path
                   or type(row["size_bytes"]) is not int or not 0 < row["size_bytes"] <= (400 * 1024**2 if i == 0 else LIMIT)
                   or not HEX.fullmatch(row["sha256"])
                   for i, (row, path) in enumerate(zip(rows, wanted)))
            or rows[1] != byte_lock(wanted[1], manifest_bytes(pin))):
        raise ValueError(invalid)
    return pin, raw


def artifact(pin: dict, raw: bytes) -> dict:
    rows = [*pin["program_files"], byte_lock(PROVENANCE, raw)]
    codex = pin["codex"]
    return {"id": RUNTIME_ID, "kind": "optional_runtime", "profiles": ["cpu", "gpu_fp32", "gpu_fp16"],
            "version": codex["version"], "license": None, "redistribution": "blocked",
            "compressed_size_bytes": codex["archive"]["size_bytes"], "archive_sha256": codex["archive"]["sha256"],
            "installed_size_bytes": sum(row["size_bytes"] for row in rows), "packaging_preference": "must_bundle",
            "startup_required": False, "source_urls": [codex["archive"]["url"],
                *[pin["notice_urls"][name] for name in NOTICES]],
            "depends_on": [], "guidance": [
                "One private standalone Codex MXC runtime serves both harnesses. No Codex installation, login, or host profile is bundled or used.",
                "Local validation only. The Codex, MXC and identified AWS-LC texts are retained; the complete linked third-party notice inventory has not been established.",
                "Missing, damaged or unsupported MXC disables sandboxed commands only. This file check does not launch or qualify MXC."],
            "probe": {"kind": "locked_files", "files": rows, "required_paths": [row["path"] for row in rows]}}


def sandbox_path(path: str) -> bool:
    parts = path.casefold().split("/")
    return RUNTIME_ID in parts[:-1] or path.casefold() == SLOT or parts[-1] in {EXE, UPSTREAM_EXE}


def sandbox_payload(manifest: dict, *, pin: dict | None = None) -> bool:
    if _declares_java(manifest) or any(sandbox_path(path) or tool_path(path) for path in manifest.get("runtime_directories", [])):
        return True
    if pin is None:
        pin, _ = load_source()
    return any(sandbox_path(row["path"]) or tool_path(row["path"]) or row.get("sha256") in
               {pin["program_files"][0]["sha256"], tools.PYTHON_LOCK.sha256}
               for row in manifest.get("program_files", []))


def _internal_manifest(manifest: dict, *, sealed: bool) -> bool:
    return (manifest.get("package_profile") == "internal" and manifest.get("release_channel") == "internal"
            and manifest.get("distribution") == "portable-release"
            and manifest.get("release_role") in {"baseline", "update", "upgrade_probe"}
            and manifest.get("temporary_auth_bypass_capable") is False
            and (not sealed or (manifest.get("schema_version") == 2
                and manifest.get("activation", {}).get("startup_protocol") == 2)))


def validate_sealed_inventory(manifest: dict, row: dict, pin: dict) -> None:
    digest = pin["program_files"][0]["sha256"]
    actual = [entry for entry in manifest.get("program_files", [])
              if sandbox_path(entry["path"]) or entry.get("sha256") == digest]
    if (not _internal_manifest(manifest, sealed=True) or
            [path for path in manifest.get("runtime_directories", []) if sandbox_path(path)] != [SLOT]
            or sorted(actual, key=lambda entry: entry["path"])
                != sorted(row["probe"]["files"], key=lambda entry: entry["path"])):
        raise ValueError("release.command_sandbox_sealed_inventory_mismatch")


def _require_from_source_snapshot(root: Path, raw: bytes, *, pin_path: str = PIN) -> bool:
    path = plain(root / "release-source-inputs.json")
    if not path.exists():
        return False
    rows = [row for row in read_json(path)["files"] if row.get("path") == pin_path]
    if rows and rows != [byte_lock(pin_path, raw)]:
        raise ValueError("release.command_sandbox_source_snapshot_mismatch")
    return bool(rows)


def candidate_artifact(root: Path, schema_version: int, manifest: dict, sidecars: dict, *,
                       repository: Path = ROOT, sealed: bool) -> dict | None:
    pin, raw = load_source(repository)
    slot = plain(root / SLOT)
    digest = pin["program_files"][0]["sha256"]
    for sidecar in sidecars.values():
        if sidecar is not None and any(sandbox_path(row["path"]) or row.get("sha256") == digest
                                      for row in sidecar["files"]):
            raise ValueError("release.command_sandbox_slot_must_be_shared")
    required = (schema_version == 2 and manifest.get("package_profile") == "internal"
                and _require_from_source_snapshot(root, raw))
    if not (slot.exists() or sandbox_payload(manifest, pin=pin) or required):
        return None  # Older sealed releases do not declare this slot.
    if (schema_version != 2 or not _internal_manifest(manifest, sealed=sealed)
            or [path for path in manifest.get("runtime_directories", []) if sandbox_path(path)] != [SLOT]
            or not slot.is_dir()):
        raise ValueError("release.command_sandbox_internal_v2_slot_required")
    row = artifact(pin, raw)
    files = row["probe"]["files"]
    if {path.name for path in slot.iterdir()} != {EXE, "manifest.json", "source.json", "notices"}:
        raise ValueError("release.command_sandbox_slot_inventory_mismatch")
    notice_root = plain(slot / "notices")
    if not notice_root.is_dir() or {path.name for path in notice_root.iterdir()} != set(NOTICES):
        raise ValueError("release.command_sandbox_slot_inventory_mismatch")
    for entry in files:
        path = root / entry["path"]
        if ordinary(path).st_size != entry["size_bytes"]:
            raise ValueError("release.command_sandbox_file_size_mismatch")
        if entry["path"] != f"{SLOT}/{EXE}" and byte_lock(entry["path"], small_file(path)) != entry:
            raise ValueError("release.command_sandbox_metadata_integrity_failed")
    if sealed:
        # The native verifier checks the bytes against this separately bound seal.
        validate_sealed_inventory(manifest, row, pin)
    return row


def bundles_commands_in_release(manifest: dict) -> bool:
    return (uses_bundled_windows_delivery(manifest.get("version")) and _internal_manifest(manifest, sealed=True)
            and manifest.get("release_role") == "update" and manifest.get("platform") == "windows-x86_64"
            and manifest.get("model_assets") == "embedded")


def local_only_command_payload(manifest: dict) -> bool:
    return _declares_java(manifest) or (not bundles_commands_in_release(manifest) and sandbox_payload(manifest))


def _require_command_sources(version: str, packet: Path | None) -> None:
    if (packet is None or not uses_bundled_windows_delivery(version) or tuple(map(int, version.split("."))) < (0, 2, 4)
            or packet.name != f"YiChen-{version}-Notices-and-Sources.zip"
            or tools.JAVA_LOCK.sha256 != "bbebea1469996b276683c9299c227b294f85c847039c82633218186a4ad4fbf2"
            or tools.PYTHON_LOCK.sha256 != "9e35319bffedab8b36ad44d8f377cb4f1733bcec257a0b6d04d94f01486ddb38"):
        raise ValueError(JAVA_LOCAL_ONLY)
    ordinary(packet.absolute())
    invalid = "release.command_sources_mismatch"
    try:
        with ZipFile(packet) as archive:
            entries = archive.infolist()
            names = {e.filename.replace("\\", "/").casefold() for e in entries}
            if len(names) != len(entries):
                raise ValueError(invalid)
            for name, (size, expected) in _REVIEWED_COMMAND_SOURCES.items():
                entry = archive.getinfo(name)
                if entry.file_size != size:
                    raise ValueError(invalid)
                with archive.open(entry) as stream:
                    if hashlib.file_digest(stream, "sha256").hexdigest() != expected:
                        raise ValueError(invalid)
            for name, digests in (
                ("command-runtime-sources.md", (tools.JAVA_LOCK.sha256, tools.PYTHON_LOCK.sha256)),
                ("command-sandbox-sources.md", (SYMPHONIA_EXE_SHA256,)),
            ):
                if not 0 < archive.getinfo(name).file_size <= LIMIT:
                    raise ValueError(invalid)
                text = archive.read(name)
                if not all(digest.encode() in text for digest in digests):
                    raise ValueError(invalid)
    except (KeyError, BadZipFile, RuntimeError) as error:
        raise ValueError(invalid) from error


def admit_sealed_catalog(manifest: dict, catalog: dict, *, signing: bool,
                         notices_and_sources: Path | None = None) -> bool:
    rows = [row for row in catalog["artifacts"] if row.get("id") == RUNTIME_ID]
    java_rows = [row for row in catalog["artifacts"] if row.get("id") == tools.JAVA_ID]
    java_declared = bool(java_rows) or _declares_java(manifest)
    if signing and java_declared and notices_and_sources is None:
        raise ValueError(JAVA_LOCAL_ONLY)
    pin, raw = load_source()
    if not rows and not java_declared and not sandbox_payload(manifest, pin=pin):
        return False
    bundled = bundles_commands_in_release(manifest)
    if signing and not bundled:
        raise ValueError(LOCAL_ONLY)
    # Keep the original catalog/pin bytes compatible with the sealed 0.2.0
    # updater. This is a package admission rule, not a license declaration.
    expected = artifact(pin, raw)
    if (catalog.get("schema_version") != 2 or rows != [expected]
            or any(sandbox_path(row["path"]) or tool_path(row["path"]) or _java_file(row)
                   for row in catalog.get("sources", []))):
        raise ValueError("release.command_sandbox_catalog_lock_invalid")
    validate_sealed_inventory(manifest, expected, pin)
    tool_rows = [row for row in catalog["artifacts"] if row.get("id") == tools.TOOLS_ID]
    if bundled or tool_rows or _declares_tools(manifest) or java_declared:
        tool_reference = tool_artifact()
        if tool_rows != [tool_reference]:
            raise ValueError("release.command_tools_catalog_lock_invalid")
        _validate_sealed_tools(manifest, tool_reference)
    if java_declared:
        java_reference = java_artifact()
        if java_rows != [java_reference]:
            raise ValueError("release.command_java_catalog_lock_invalid")
        _validate_sealed_java(manifest, java_reference)
        if signing:
            _require_command_sources(manifest["version"], notices_and_sources)
    if bundled:
        if pin["program_files"][0]["sha256"] != SYMPHONIA_EXE_SHA256:
            raise ValueError("release.command_sandbox_symphonia_projection_without_reviewed_exe")
        _sealed_symphonia_locks(manifest["program_files"])
    return True


def _stage_root(candidate: Path, profile: str, repository: Path) -> Path:
    if profile != "internal":
        raise ValueError(LOCAL_ONLY)
    candidate = plain(candidate.absolute())
    if not candidate.is_dir() or ".." in candidate.parts or not any(
            candidate != repository / part and candidate.is_relative_to(repository / part)
            for part in ("build", "dist", ".validation")):
        raise ValueError("release.command_sandbox_candidate_not_owned")
    return candidate


def _symphonia_locks(prefix: str) -> list[dict]:
    return [{"path": f"{prefix}/{name}", "size_bytes": size, "sha256": digest}
            for name, (size, digest) in sorted(SYMPHONIA_NOTICES.items())]


def _symphonia_content(root: Path, lock: dict) -> bytes:
    content = small_file(root / lock["path"])
    if byte_lock(lock["path"], content) != lock:
        raise ValueError("release.command_sandbox_symphonia_notice_bytes_mismatch")
    return content


def _sealed_symphonia_locks(files: list[dict]) -> list[dict]:
    projected = [row for row in files if row["path"].casefold().startswith(SYMPHONIA_DOCS + "/")]
    needed = _symphonia_locks(SYMPHONIA_DOCS)
    if sorted(projected, key=lambda row: row["path"]) != needed:
        raise ValueError("release.command_sandbox_symphonia_projection_not_sealed")
    return needed


def check_symphonia_projection(candidate: Path, manifest: dict) -> None:
    files = manifest["program_files"]
    bundled = any(row["path"] == f"{SLOT}/{EXE}" and row["sha256"] == SYMPHONIA_EXE_SHA256 for row in files)
    docs = plain(candidate / SYMPHONIA_DOCS)
    if not bundled:
        if docs.exists() or any(row["path"].casefold().startswith(SYMPHONIA_DOCS + "/") for row in files):
            raise ValueError("release.command_sandbox_symphonia_projection_without_reviewed_exe")
        return
    needed = _sealed_symphonia_locks(files)
    if not docs.is_dir() or {path.name for path in docs.iterdir()} != SYMPHONIA_NOTICES.keys():
        raise ValueError("release.command_sandbox_symphonia_projection_not_sealed")
    source_locks = _symphonia_locks(NOTICE_INPUT.as_posix())
    source_paths = {row["path"].casefold() for row in source_locks}
    source_snapshot = read_json(candidate / "release-source-inputs.json")
    source_rows = [row for row in source_snapshot["files"] if row["path"].casefold() in source_paths]
    if sorted(source_rows, key=lambda row: row["path"]) != source_locks:
        raise ValueError("release.command_sandbox_symphonia_source_inputs_mismatch")
    for lock in needed:
        _symphonia_content(candidate, lock)


def stage(source: Path, candidate: Path, profile: str, *, repository: Path = ROOT) -> None:
    candidate = _stage_root(candidate, profile, repository)
    pin, raw = load_source(repository)
    exe, _, *notice_locks = pin["program_files"]
    before = ordinary(source)
    if source.name != UPSTREAM_EXE or before.st_size != exe["size_bytes"]:
        raise ValueError("release.command_sandbox_source_executable_mismatch")
    projected = []
    if exe["sha256"] == SYMPHONIA_EXE_SHA256:
        projected = [(Path(lock["path"]).name, _symphonia_content(repository, lock))
                     for lock in _symphonia_locks(NOTICE_INPUT.as_posix())]
    notices = []
    for name, lock in zip(NOTICES, notice_locks):
        content = small_file(repository / NOTICE_INPUT / name)
        if byte_lock(lock["path"], content) != lock:
            raise ValueError("release.command_sandbox_source_notice_mismatch")
        notices.append((name, content))
    slot = plain(candidate / SLOT)
    slot.mkdir()
    digest, length = hashlib.sha256(), 0
    with source.open("rb") as src, (slot / EXE).open("xb") as out:
        opened = os.fstat(src.fileno())
        if (opened.st_dev, opened.st_ino, opened.st_nlink) != (before.st_dev, before.st_ino, 1):
            raise ValueError("release.command_sandbox_input_changed")
        for block in iter(lambda: src.read(1024 * 1024), b""):
            length += len(block)
            if length > exe["size_bytes"]:
                raise ValueError("release.command_sandbox_source_executable_mismatch")
            digest.update(block)
            out.write(block)
    if length != exe["size_bytes"] or digest.hexdigest() != exe["sha256"]:
        raise ValueError("release.command_sandbox_source_executable_mismatch")
    (slot / "notices").mkdir()
    for relative, content in [("manifest.json", manifest_bytes(pin)), ("source.json", raw),
                              *[(f"notices/{name}", content) for name, content in notices]]:
        with (slot / relative).open("xb") as out:
            out.write(content)
    if projected:
        docs = plain(candidate / SYMPHONIA_DOCS)
        docs.mkdir(parents=True)
        for name, content in projected:
            with (docs / name).open("xb") as out:
                out.write(content)


def tool_path(path: str) -> bool:
    folded = path.casefold()
    return (folded == tools.TOOLS_SLOT or tools.TOOLS_ID in folded.split("/")[:-1]
            or folded.rsplit("/", 1)[-1] == tools.PYTHON_NAME)


def _tool_inventory(manifest: dict) -> list[dict]:
    return [row for row in manifest.get("program_files", [])
            if tool_path(row["path"]) or row.get("sha256") == tools.PYTHON_LOCK.sha256]


def _declares_tools(manifest: dict) -> bool:
    return bool(_tool_inventory(manifest)) or any(tool_path(path) for path in manifest.get("runtime_directories", []))


def load_tools_source(repository: Path = ROOT) -> tuple[dict, bytes]:
    raw = small_file(repository / TOOLS_PIN)
    value = _decode_json(raw)
    if (type(value) is not dict or type(value.get("schema_version")) is not int
            or type(value.get("archive")) is not dict or type(value["archive"].get("size_bytes")) is not int
            or value != {"schema_version": 1, "platform": "windows-x86_64", "version": tools.PYTHON_VERSION,
                 "archive_url": tools.PYTHON_URL, "archive": {
                    "path": f"{tools.TOOLS_SLOT}/{tools.PYTHON_NAME}", "size_bytes": tools.PYTHON_LOCK.size,
                    "sha256": tools.PYTHON_LOCK.sha256}}):
        raise ValueError("release.command_tools_source_pin_invalid")
    return value, raw


def tool_artifact(pin: dict | None = None) -> dict:
    if pin is None:
        pin, _ = load_tools_source()
    archive = pin["archive"]
    return {"id": tools.TOOLS_ID, "kind": "optional_runtime", "profiles": ["cpu", "gpu_fp32", "gpu_fp16"],
            "version": pin["version"], "license": None, "redistribution": "blocked",
            "compressed_size_bytes": archive["size_bytes"], "archive_sha256": archive["sha256"],
            "installed_size_bytes": archive["size_bytes"], "packaging_preference": "must_bundle",
            "startup_required": False, "source_urls": [pin["archive_url"], pin["archive_url"] + ".spdx.json"],
            "depends_on": [RUNTIME_ID, "data-chart-runtime"], "guidance": [
                "Shared offline command tools for Windows MXC only. No user installation, host PATH or package manager is bundled.",
                "The original CPython archive includes its license material; the Node lock is the existing data chart payload."],
            "probe": {"kind": "locked_files", "files": [archive], "required_paths": [archive["path"]]}}


def _tool_directories(manifest: dict) -> list[str]:
    return [path for path in manifest.get("runtime_directories", []) if tool_path(path)]


def _validate_sealed_tools(manifest: dict, artifact: dict) -> None:
    node_locks = {f"{tools.NODE_SLOT}/{name}": lock for name, lock in tools.NODE_LOCKS.items()}
    node = [row for row in manifest.get("program_files", []) if row["path"] in node_locks]
    if (not _internal_manifest(manifest, sealed=True) or _tool_directories(manifest) != [tools.TOOLS_SLOT]
            or SLOT not in manifest["runtime_directories"] or _tool_inventory(manifest) != artifact["probe"]["files"]
            or len(node) != len(node_locks) or {row["path"] for row in node} != set(node_locks)
            or any(tools.FileLock(row["size_bytes"], row["sha256"]) != node_locks[row["path"]] for row in node)):
        raise ValueError("release.command_tools_sealed_inventory_mismatch")


def candidate_tool_artifact(root: Path, schema_version: int, manifest: dict, sidecars: dict, *,
                            command_sandbox: dict | None, repository: Path = ROOT, sealed: bool) -> dict | None:
    pin, raw = load_tools_source(repository)
    slot = plain(root / tools.TOOLS_SLOT)
    required = (schema_version == 2 and manifest.get("package_profile") == "internal"
                and _require_from_source_snapshot(root, raw, pin_path=TOOLS_PIN))
    if any(sidecar is not None and _tool_inventory({"program_files": sidecar["files"]}) for sidecar in sidecars.values()):
        raise ValueError("release.command_tools_slot_must_be_shared")
    if not (slot.exists() or _declares_tools(manifest) or required):
        return None
    if (schema_version != 2 or command_sandbox is None or not _internal_manifest(manifest, sealed=sealed)
            or _tool_directories(manifest) != [tools.TOOLS_SLOT] or not slot.is_dir()):
        raise ValueError("release.command_tools_internal_v2_slot_required")
    if ({path.name for path in slot.iterdir()} != {tools.PYTHON_NAME}
            or ordinary(slot / tools.PYTHON_NAME).st_size != tools.PYTHON_LOCK.size):
        raise ValueError("release.command_tools_slot_inventory_mismatch")
    artifact = tool_artifact(pin)
    if sealed:
        _validate_sealed_tools(manifest, artifact)
    return artifact


def stage_tools(source: Path, candidate: Path, profile: str, *, repository: Path = ROOT) -> None:
    candidate = _stage_root(candidate, profile, repository)
    pin, _ = load_tools_source(repository)
    before = ordinary(source)
    if source.name != tools.PYTHON_NAME or before.st_size != tools.PYTHON_LOCK.size:
        raise ValueError("release.command_tools_python_archive_mismatch")
    with source.open("rb") as stream:
        opened = os.fstat(stream.fileno())
        if (opened.st_dev, opened.st_ino, opened.st_nlink) != (before.st_dev, before.st_ino, 1):
            raise ValueError("release.command_tools_input_changed")
        payload = stream.read(tools.PYTHON_LOCK.size + 1)
    if byte_lock(pin["archive"]["path"], payload) != pin["archive"]:
        raise ValueError("release.command_tools_python_archive_mismatch")
    tools.python_archive_files(io.BytesIO(payload))
    if not plain(candidate / SLOT / EXE).is_file() or any(
            ordinary(candidate / tools.NODE_SLOT / name).st_size != lock.size for name, lock in tools.NODE_LOCKS.items()):
        raise ValueError("release.command_tools_base_runtime_missing")
    slot = plain(candidate / tools.TOOLS_SLOT)
    slot.mkdir()
    with (slot / tools.PYTHON_NAME).open("xb") as output:
        output.write(payload)


def _java_path(path: str) -> bool:
    folded = path.casefold()
    return (folded == tools.JAVA_SLOT or tools.JAVA_ID in folded.split("/")[:-1]
            or folded.rsplit("/", 1)[-1] == tools.JAVA_NAME.casefold())


def _java_file(row: dict) -> bool:
    return _java_path(row["path"]) or row.get("sha256") == tools.JAVA_LOCK.sha256


def _java_directories(manifest: dict) -> list[str]:
    return [path for path in manifest.get("runtime_directories", []) if _java_path(path)]


def _declares_java(manifest: dict) -> bool:
    return bool(_java_directories(manifest)) or any(_java_file(row) for row in manifest.get("program_files", []))


def load_java_source(repository: Path = ROOT) -> tuple[dict, bytes]:
    raw = small_file(repository / JAVA_PIN)
    value = _decode_json(raw)
    if (type(value) is not dict or type(value.get("schema_version")) is not int
            or type(value.get("archive")) is not dict or type(value["archive"].get("size_bytes")) is not int
            or value != {"schema_version": 1, "platform": "windows-x86_64", "version": tools.JAVA_VERSION,
                         "vendor": "Eclipse Adoptium Temurin", "channel": "LTS",
                         "license": "GPL-2.0-only WITH Classpath-exception-2.0",
                         "distribution_scope": "internal_local_validation_only", "archive_url": tools.JAVA_URL,
                         "source_archive_url": tools.JAVA_SOURCE_URL, "archive": {
                             "path": f"{tools.JAVA_SLOT}/{tools.JAVA_NAME}", "size_bytes": tools.JAVA_LOCK.size,
                             "sha256": tools.JAVA_LOCK.sha256}}):
        raise ValueError("release.command_java_source_pin_invalid")
    return value, raw


def java_artifact(pin: dict | None = None) -> dict:
    if pin is None:
        pin, _ = load_java_source()
    archive = pin["archive"]
    return {"id": tools.JAVA_ID, "kind": "optional_runtime", "profiles": ["cpu", "gpu_fp32", "gpu_fp16"],
            "version": pin["version"], "license": None, "redistribution": "blocked",
            "compressed_size_bytes": archive["size_bytes"], "archive_sha256": archive["sha256"],
            "installed_size_bytes": archive["size_bytes"], "packaging_preference": "must_bundle",
            "startup_required": False, "source_urls": [pin["archive_url"], pin["archive_url"] + ".sha256.txt",
                                                        pin["source_archive_url"]],
            "depends_on": [tools.TOOLS_ID], "guidance": [
                "Eclipse Temurin JDK for offline Windows MXC. The original ZIP retains upstream license texts and notices.",
                "Internal local validation only; this locked-file probe does not run Java or authorize redistribution."],
            "probe": {"kind": "locked_files", "files": [archive], "required_paths": [archive["path"]]}}


def _validate_sealed_java(manifest: dict, artifact: dict) -> None:
    if (not _internal_manifest(manifest, sealed=True) or _java_directories(manifest) != [tools.JAVA_SLOT]
            or [row for row in manifest.get("program_files", []) if _java_file(row)] != artifact["probe"]["files"]):
        raise ValueError("release.command_java_sealed_inventory_mismatch")


def candidate_java_artifact(root: Path, schema_version: int, manifest: dict, sidecars: dict, *,
                            command_tools: dict | None, repository: Path = ROOT, sealed: bool,
                            include_command_java: bool = True) -> dict | None:
    pin, raw = load_java_source(repository)
    slot = plain(root / tools.JAVA_SLOT)
    required = (schema_version == 2 and manifest.get("package_profile") == "internal"
                and _require_from_source_snapshot(root, raw, pin_path=JAVA_PIN))
    if any(sidecar is not None and any(_java_file(row) for row in sidecar["files"]) for sidecar in sidecars.values()):
        raise ValueError("release.command_java_slot_must_be_shared")
    if not include_command_java:
        if schema_version != 2 or not _internal_manifest(manifest, sealed=sealed):
            raise ValueError("release.command_java_omit_requires_internal_v2")
        if slot.exists() or _declares_java(manifest):
            raise ValueError("release.command_java_omitted_but_present")
        return None
    if not (slot.exists() or _declares_java(manifest) or required):
        return None
    if (not required or command_tools is None or not _internal_manifest(manifest, sealed=sealed)
            or _java_directories(manifest) != [tools.JAVA_SLOT] or not slot.is_dir()):
        raise ValueError("release.command_java_internal_v2_slot_required")
    if ({path.name for path in slot.iterdir()} != {tools.JAVA_NAME}
            or ordinary(slot / tools.JAVA_NAME).st_size != tools.JAVA_LOCK.size):
        raise ValueError("release.command_java_slot_inventory_mismatch")
    artifact = java_artifact(pin)
    if sealed:
        _validate_sealed_java(manifest, artifact)
    return artifact


def stage_java(source: Path, candidate: Path, profile: str, *, repository: Path = ROOT) -> None:
    candidate = _stage_root(candidate, profile, repository)
    load_java_source(repository)
    before = ordinary(source)
    archive, error = tools.JAVA_LOCK, "release.command_java_archive_mismatch"
    if source.name != tools.JAVA_NAME or before.st_size != archive.size:
        raise ValueError(error)
    if (not plain(candidate / SLOT / EXE).is_file()
            or ordinary(candidate / tools.TOOLS_SLOT / tools.PYTHON_NAME).st_size != tools.PYTHON_LOCK.size):
        raise ValueError("release.command_java_base_runtime_missing")
    slot = plain(candidate / tools.JAVA_SLOT)
    if slot.exists():
        raise FileExistsError(slot)
    with TemporaryDirectory(prefix="jdk-", dir=slot.parent) as pending:
        ready = Path(pending) / tools.JAVA_ID
        ready.mkdir()
        digest, size = hashlib.sha256(), 0
        with source.open("rb") as stream, (ready / tools.JAVA_NAME).open("x+b") as output:
            opened = os.fstat(stream.fileno())
            if (opened.st_dev, opened.st_ino, opened.st_nlink) != (before.st_dev, before.st_ino, 1):
                raise ValueError("release.command_java_input_changed")
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                size += len(block)
                if size > archive.size:
                    raise ValueError(error)
                digest.update(block)
                output.write(block)
            if size != archive.size or digest.hexdigest() != archive.sha256:
                raise ValueError(error)
            with ZipFile(output) as payload:
                tools.java_archive_members(payload)
        ready.rename(slot)
