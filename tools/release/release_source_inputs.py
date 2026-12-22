"""Bind first-party build inputs without collecting private state or vendored trees."""
from __future__ import annotations

import argparse
import ast
from collections.abc import Iterable
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
from runpy import run_path
import stat
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[2]
CHART_VENDOR_INPUTS = {
    path.as_posix(): digest for path, digest in
    run_path(str(ROOT / "tools/sidecar/pyinstaller_data_chart.py"))["chart_vendor_pins"]().items()
}
CHART_VENDOR_DIRS = frozenset(
    parent.as_posix() for name in CHART_VENDOR_INPUTS for parent in PurePosixPath(name).parents if "vendor" in parent.parts
)
NOTE_CONVERSION_RECIPE = "tools/sidecar/pyinstaller_note_conversion.py"
NOTE_CONVERSION_INPUTS = {
    path.as_posix(): digest for path, digest in
    run_path(str(ROOT / NOTE_CONVERSION_RECIPE))["NOTE_CONVERSION_PINS"].items()
}
SOURCE_ROOTS = {"apps", "crates", "core", "components", "tool_packages", "architecture", "assets", "browser-extension"}
BUILD_TOOL_PREFIXES = ("tools/frontend/", "tools/contracts/", "tools/sidecar/", "tools/runtime/", "tools/powershell/")
ROLLING_INPUTS = (
    "tools/release/release_source_inputs.py", "tools/release/release_provenance.py",
    "architecture/windows_local_setup_0_2_6.json", "tools/release/release_local_026.py",
    "tools/release/release_upgrade_sources.py", "tools/release/stage-forward-codec-review.py",
    "tools/release/release_rolling_upgrade.py", "tools/release/release_setup_live.py", "tools/release/release_notebook_probe.py",
    "tools/release/release_setup_launch.py", "core/beichen_hub/tools/agent_control/bridge_client.py",
    "tools/release/collect-online-rehearsal.py", "tools/release/release_online_upgrade.py",
    "tools/release/release_online_handoff.py",
    "tools/release/collect-setup-rehearsal.py", "tools/release/verify_internal_maintenance.py",
    "tools/release/verify_internal_release_fresh.py", "tools/release/release_data_guard.py",
    "tools/release/verify-public-github-release.py", "tools/release/verify-local-setup-release.py",
    "tools/release/publish-private-github-release.py", "tools/release/publish-public-github-release.py",
    "tools/release/prepare-signed-update.py", "tools/release/prepare-file-delta.py",
)
RELEASE_BUILD_INPUTS = {"tools/release/build-windows-test-candidate.ps1", "tools/release/build-windows-test-installer.ps1",
    "tools/release/windows-test-installer.nsi", "tools/release/windows-test-installer-contract.nsh",
    "tools/release/windows-test-installer-platform.nsh",
    "tools/release/windows_release_policy.py", "tools/release/windows-release-policy.ps1",
    "tools/release/generate-dependency-catalog.py", "tools/release/furnace_release_assets.py",
    "tools/release/builtin_model_assets.py",
    "tools/release/windows_command_sandbox_assets.py",
    "tools/release/windows_powershell_assets.py",
    "tools/release/formal_upgrade_policy.py",
    "tools/release/installer_cpu_companion.py",
    "tools/release/stage_sovits_bundled_wheels.py", "tools/release/prepare_sovits_managed_lock.py",
    "tools/release/prepare_sovits_dependency_candidate.py", "tools/release/prepare_sovits_source_wheels.py",
    "tools/release/release_archive_io.py", *ROLLING_INPUTS,
    "tools/release/release-target-safety.ps1", "tools/release/check-release-purity.ps1",
    "tools/release/assert-resource-tool-package-compatibility.ps1",
    "tools/release/assert-frontend-dev-server-stopped.ps1", "tools/release/README-PORTABLE.txt",
    "tools/release/README-INTERNAL.txt", "tools/release/README-INTERNAL-MANAGED.txt", "tools/release/README-INTERCONNECT-TEST.txt",
    "tools/release/NOTICE-MEDIA-021.txt",
    "tools/architecture/check_release_schema_matrix.py", "tools/architecture/read-ts-persistence-version.mjs",
    "tools/verify/check-windows-executable.ps1"}
WINDOWS_COMMAND_SANDBOX_NOTICE_INPUTS = {
    "third_party/windows-command-sandbox/notices/aws-lc-NOTICE.txt",
    "third_party/windows-command-sandbox/notices/aws-lc-sys-LICENSE.txt",
    "third_party/windows-command-sandbox/notices/codex-LICENSE.txt",
    "third_party/windows-command-sandbox/notices/codex-NOTICE.txt",
    "third_party/windows-command-sandbox/notices/fiat-crypto-LICENSE.txt",
    "third_party/windows-command-sandbox/notices/jitterentropy-LICENSE.bsd.txt",
    "third_party/windows-command-sandbox/notices/microsoft-mxc-LICENSE.txt",
    "third_party/windows-command-sandbox/notices/symphonia-0.6.0-LICENSE.txt",
    "third_party/windows-command-sandbox/notices/symphonia-0.6.0-SOURCE.md",
}
ROOT_INPUTS = {"Cargo.toml", "Cargo.lock", "package.json", "package-lock.json", "pyproject.toml",
               "rust-toolchain.toml", ".node-version", "biome.json", ".cargo/config.toml",
               "runtime/media/manifest.json", "third_party/node/windows-x86_64.json",
               "third_party/furnace-reviewer/llvm-openmp-windows-x64.json",
               "third_party/furnace-reviewer/notices/LLVM-OpenMP-20.1.8-LICENSE.txt",
               "third_party/furnace-reviewer/notices/LLVM-OpenMP-20.1.8-SOURCE.md",
               "third_party/furnace-reviewer/notices/Qwen3.5-0.8B-LICENSE.txt",
               "third_party/furnace-reviewer/notices/Qwen3.5-0.8B-Q8_0-SOURCE.md",
               "third_party/postgresql/windows-x86_64.json", "third_party/webview2/runtime-selection.json",
               "third_party/webview2/windows-x86_64.json", "third_party/webview2/notices/NOTICE.txt"} | WINDOWS_COMMAND_SANDBOX_NOTICE_INPUTS
EXCLUDED_PARTS = {"data", "runtime_state", "runtime_traces", "logs", "backups", "uploads", "private", "credentials",
                  "secrets", "vendor", "third_party", "research", "node_modules", "dist", "target", "__pycache__",
                  ".validation", ".pytest_cache", "models", "tests"}
PRIVATE_MEMBER_NAMES = frozenset({".secrets", ".minisign", ".ssh", ".gnupg"})
PRIVATE_MEMBER_SUFFIXES = (".key", ".pfx", ".p12", ".jks", ".keystore", ".yid")
EXCLUDED_SUFFIXES = {".pyc", ".pyo", ".sqlite", ".sqlite3", ".db", ".log", ".pid", ".pem", ".exe", ".dll"}
RELEASE_VERSION_PATTERN = re.compile(r"([0-9]+)\.([0-9]+)\.([0-9]+)((?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)")
HEX = re.compile(r"[0-9a-f]{64}\Z")


def release_version_parts(version: str) -> tuple[int, int, int, str]:
    match = RELEASE_VERSION_PATTERN.fullmatch(version.strip()) if isinstance(version, str) else None
    if match is None:
        raise ValueError("release.version_invalid: expected an unprefixed integer triplet")
    return int(match[1]), int(match[2]), int(match[3]), match[4]


def normalize_release_version(version: str) -> str:
    major, formal, internal, suffix = release_version_parts(version)
    return f"{major}.{formal}.{internal}{suffix}"


def display_release_version(version: str) -> str:
    major, formal, internal, suffix = release_version_parts(version)
    return f"{major}.{formal:02d}.{internal:02d}{suffix}"


def bump_release_version(version: str, kind: str) -> str:
    if kind not in {"internal", "formal"}:
        raise ValueError("release.version_bump_invalid: select internal or formal")
    major, minor, patch, suffix = release_version_parts(version)
    if suffix:
        raise ValueError("release.version_special_requires_override")
    # Both release profiles advance the patch; test builds use "current".
    patch += 1
    if minor > 99 or patch > 99:
        raise ValueError("release.version_manual_override_required: a segment exceeds 99; specify the approved version explicitly")
    return f"{major}.{minor}.{patch}"


def override_release_version(version: str) -> str:
    # An explicit version is never carried, reset, or truncated, including values above 99.
    return normalize_release_version(version)


def maintenance_activation_fixture(path: PurePosixPath) -> bool:
    return (path.parts[:2] == ("apps", "yichen-maintenance") and len(path.parts) >= 3
            and re.fullmatch(r"\.program-activation-\d+-\d+-[0-9a-f]+", path.parts[2]) is not None)


def private_release_member(parts: Iterable[str]) -> bool:
    # Unlike source-only exclusions, these apply to sealed binaries and assets too.
    for part in parts:
        name = part.casefold().rstrip(" .")
        if name in PRIVATE_MEMBER_NAMES or name.endswith(PRIVATE_MEMBER_SUFFIXES):
            return True
    return False


def selected(name: str) -> bool:
    path = PurePosixPath(name)
    if not path.parts or path.is_absolute() or ".." in path.parts or "\\" in name or ":" in name:
        raise ValueError("release.source_path_invalid")
    if private_release_member(path.parts) or maintenance_activation_fixture(path) or any(
        part.casefold().rstrip(" .") == "resource-data" for part in path.parts
    ):
        return False
    if (name in ROOT_INPUTS or name in RELEASE_BUILD_INPUTS
            or name in CHART_VENDOR_INPUTS or name in NOTE_CONVERSION_INPUTS):
        return True
    build_source = path.parts[0] in SOURCE_ROOTS or name.startswith(BUILD_TOOL_PREFIXES) or name.startswith("tools/release/stage-")
    return (build_source and not set(path.parts) & EXCLUDED_PARTS
            and not any(part.casefold().startswith((".tmp", ".installer-upgrade-", ".yichen-", "yichen-full-rollback-",
                                                   "yichen-copy-security-", "yichen-security-stop-")) for part in path.parts)
            and not path.name.startswith(".env") and path.suffix.lower() not in EXCLUDED_SUFFIXES)


def plain(path: Path) -> Path:
    for item in reversed((path, *path.parents)):
        if item.exists() or item.is_symlink():
            info = item.lstat()
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("release.path_redirected")
            if item != path and not stat.S_ISDIR(info.st_mode):
                raise ValueError("release.parent_not_directory")
    return path


def digest_file(path: Path) -> str:
    plain(path)
    before = path.stat()
    if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1:
        raise ValueError("release.ordinary_file_required")
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    after = path.stat()
    if (before.st_size, before.st_mtime_ns, before.st_ino) != (after.st_size, after.st_mtime_ns, after.st_ino):
        raise ValueError("release.input_changed_during_read")
    return digest


def read_json(path: Path):
    plain(path)
    if path.stat().st_size > 128 * 1024 * 1024:
        raise ValueError("release.json_too_large")
    return _decode_json(path.read_bytes())


def _decode_json(raw: bytes):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("release.duplicate_json_key")
            result[key] = value
        return result
    return json.loads(raw.decode("utf-8-sig"), object_pairs_hook=unique)


def write_new_json(path: Path, value):
    plain(path)
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        json.dump(value, stream, ensure_ascii=True, sort_keys=True, indent=2)
        stream.write("\n")


def _exported_program_names(root: Path):
    explicit = ROOT_INPUTS | RELEASE_BUILD_INPUTS | NOTE_CONVERSION_INPUTS.keys()
    names = {name for name in explicit if (root / name).exists()}
    directories = [root / name for name in SOURCE_ROOTS | {name.rstrip('/') for name in BUILD_TOOL_PREFIXES}]
    for path in plain(root / "tools/release").glob("stage-*"):
        if selected(path.relative_to(root).as_posix()):
            names.add(path.relative_to(root).as_posix())
    while directories:
        directory = plain(directories.pop())
        if not directory.exists():
            continue
        for path in directory.iterdir():
            name = path.relative_to(root).as_posix()
            if ((not selected(name) and name not in CHART_VENDOR_DIRS)
                    or name == "apps/yichen-desktop/src-tauri/gen" or path.name.endswith(".egg-info")):
                continue
            plain(path)
            if path.is_dir():
                directories.append(path)
            else:
                names.add(name)
    return names


def _export_rows(root: Path, receipt: Path, expected: str):
    receipt = plain(receipt.absolute())
    before = receipt.lstat()
    if (receipt.is_relative_to(root) or not HEX.fullmatch(expected) or not stat.S_ISREG(before.st_mode)
            or before.st_nlink != 1 or not 0 < before.st_size <= 16 * 1024**2):
        raise ValueError("release.source_export_receipt_binding_invalid")
    with receipt.open("rb") as stream:
        raw = stream.read(before.st_size + 1)
    if len(raw) != before.st_size or hashlib.sha256(raw).hexdigest() != expected:
        raise ValueError("release.source_export_receipt_binding_invalid")
    value = _decode_json(raw)
    if (not isinstance(value, dict) or set(value) != {"kind", "plan_sha256", "files", "publication_authorized", "git_created", "uploaded"}
            or value["kind"] != "d05_local_snapshot_receipt" or not HEX.fullmatch(str(value["plan_sha256"]))
            or any(value[key] is not False for key in ("publication_authorized", "git_created", "uploaded"))
            or not isinstance(value["files"], list) or not 0 < len(value["files"]) <= 50_000):
        raise ValueError("release.source_export_receipt_invalid")
    names, selected_rows = set(), {}
    for row in value["files"]:
        if (not isinstance(row, dict) or set(row) not in ({"path", "size_bytes", "sha256"}, {"path", "size_bytes", "sha256", "asset_family"})
                or not isinstance(row["path"], str) or type(row["size_bytes"]) is not int or row["size_bytes"] < 0
                or not isinstance(row["sha256"], str) or not HEX.fullmatch(row["sha256"])):
            raise ValueError("release.source_export_receipt_row_invalid")
        name = row["path"]
        if (name != '/'.join(PurePosixPath(name).parts) or not name or name.casefold() in names
                or any(part.endswith((' ', '.')) for part in name.split('/'))):
            raise ValueError("release.source_export_receipt_path_invalid")
        names.add(name.casefold())
        if selected(name):
            selected_rows[name] = {key: row[key] for key in ("path", "size_bytes", "sha256")}
    if selected_rows.keys() != _exported_program_names(root):
        raise ValueError("release.source_export_program_scope_changed")
    for name, row in sorted(selected_rows.items()):
        path = root / name
        if path.stat().st_size != row["size_bytes"] or digest_file(path) != row["sha256"]:
            raise ValueError(f"release.source_export_content_changed:{name}")
        yield row


def snapshot(root: Path, *, source_export: tuple[Path, str] | None = None):
    root = plain(root.absolute()).resolve()
    if source_export is not None:
        rows = list(_export_rows(root, *source_export))
        revision = f"source-export:{source_export[1]}"
    else:
        def git(*arguments):
            return subprocess.run(["git", "-C", str(root), *arguments], check=True, capture_output=True).stdout
        top = Path(git("rev-parse", "--show-toplevel").decode("utf-8").rstrip("\r\n")).resolve()
        if top != root:
            raise ValueError("release.source_checkout_must_have_its_own_git_root")
        names = sorted({name.decode("utf-8") for name in git("ls-files", "--cached", "--others", "--exclude-standard", "-z").split(b"\0") if name})
        rows = []
        for name in names:
            if not selected(name):
                continue
            path = plain(root / name)
            if not path.exists():
                rows.append({"path": name, "deleted": True})
            else:
                rows.append({"path": name, "size_bytes": path.stat().st_size, "sha256": digest_file(path)})
        revision = git("rev-parse", "HEAD").decode("ascii").strip()
    if not rows:
        raise ValueError("release.source_inputs_empty")
    note_inputs = {row["path"]: row.get("sha256") for row in rows if row["path"] in NOTE_CONVERSION_INPUTS}
    if note_inputs or any(row["path"] in (NOTE_CONVERSION_RECIPE, "core/shared/note_conversion/__init__.py")
                          for row in rows):
        for name, expected in NOTE_CONVERSION_INPUTS.items():
            if note_inputs.get(name) is None:
                raise ValueError(f"release.note_conversion_input_missing:{name}")
            if note_inputs[name] != expected:
                raise ValueError(f"release.note_conversion_input_digest_mismatch:{name}")
    content = {"schema_version": 1, "scope": "first_party_build_sources_and_locks",
               "source_revision": revision, "files": rows}
    content["inputs_sha256"] = hashlib.sha256(json.dumps(content, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return content


def check_version(root: Path, expected: str):
    manifests = ["package.json", "apps/yichen-desktop/package.json", "apps/yichen-desktop-ui/package.json",
                 "apps/yichen-remote-client/package.json", "apps/yichen-desktop/src-tauri/tauri.conf.json",
                 "apps/yichen-remote-client/src-tauri/tauri.conf.json"]
    for name in manifests:
        if read_json(root / name)["version"] != expected:
            raise ValueError(f"release.version_mismatch:{name}")
    for manifest in sorted((root / "components/system").glob("*/component.json")):
        if read_json(manifest)["component_version"] != expected:
            raise ValueError(f"release.version_mismatch:{manifest.relative_to(root).as_posix()}")
    # The native built-in preview requires one exact host and component version.
    component = "yichen.inspiration_generator"
    embedded = root / "components/system" / component / "workbench-plugin/yichen-plugin.json"
    plugin = read_json(embedded)
    dependencies = plugin.get("dependencies")
    if (plugin.get("compatible_host_versions") != [expected] or not isinstance(dependencies, list)
            or len(dependencies) != 1 or not isinstance(dependencies[0], dict)
            or dependencies[0].get("kind") != "component" or dependencies[0].get("ref_id") != component
            or dependencies[0].get("version") != expected):
        raise ValueError(f"release.version_mismatch:{embedded.relative_to(root).as_posix()}")
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    python = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    if cargo["workspace"]["package"]["version"] != expected or python["project"]["version"] != expected:
        raise ValueError("release.version_mismatch:workspace")
    for row in tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))["package"]:
        if row["name"].startswith("yichen-") and "source" not in row and row["version"] != expected:
            raise ValueError("release.version_mismatch:cargo_lock")
    lock = read_json(root / "package-lock.json")
    if lock["version"] != expected or any(lock["packages"][name]["version"] != expected for name in
            ("", "apps/yichen-desktop", "apps/yichen-desktop-ui", "apps/yichen-remote-client")):
        raise ValueError("release.version_mismatch:npm_lock")
    for package, label in (("beichen_hub", "beichen_sidecar"), ("yichen_llm_workbench", "llm_workbench_sidecar")):
        tree = ast.parse((root / "core" / package / "sidecar.py").read_text(encoding="utf-8"))
        versions = [node.value.value for node in tree.body if isinstance(node, ast.Assign)
                    and any(isinstance(target, ast.Name) and target.id == "SIDECAR_VERSION" for target in node.targets)
                    and isinstance(node.value, ast.Constant)]
        if versions != [expected]:
            raise ValueError(f"release.version_mismatch:{label}")


def main(argv: list[str] | None = None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--check", type=Path)
    parser.add_argument("--check-version")
    parser.add_argument("--source-export-receipt", type=Path)
    parser.add_argument("--source-export-sha256")
    parser.add_argument("--release-version", choices=("current", "internal", "formal", "override"),
                        help="print the canonical/display version only; never edit files or bump during a build")
    parser.add_argument("--version", help="explicit approved value for --release-version override")
    args = parser.parse_args(argv)
    if bool(args.source_export_receipt) != bool(args.source_export_sha256) or (args.source_export_receipt and not (args.output or args.check)):
        parser.error("source export receipt and digest require output or check together")
    if args.release_version:
        if args.output or args.check or args.check_version:
            parser.error("release version calculation cannot be combined with source snapshot or version checks")
        if (args.version is not None) != (args.release_version == "override"):
            parser.error("--version is required only for --release-version override")
        try:
            if args.release_version == "override":
                version = override_release_version(args.version)
            else:
                current = read_json(args.root / "package.json")["version"]
                version = (normalize_release_version(current) if args.release_version == "current"
                           else bump_release_version(current, args.release_version))
            print(json.dumps({"version": version, "display_version": display_release_version(version)}, sort_keys=True))
        except ValueError as error:
            parser.error(str(error))
        return
    if args.version is not None:
        parser.error("--version requires --release-version override")
    if bool(args.output) == bool(args.check) and not args.check_version:
        parser.error("select output or check")
    if args.check_version:
        check_version(args.root, args.check_version)
    if args.output or args.check:
        source_export = (args.source_export_receipt, args.source_export_sha256) if args.source_export_receipt else None
        current = snapshot(args.root, source_export=source_export) if source_export else snapshot(args.root)
        if args.output:
            output = plain(args.output.absolute())
            output.parent.mkdir(parents=True, exist_ok=True)
            write_new_json(output, current)
        elif read_json(args.check.absolute()) != current:
            raise ValueError("release.source_inputs_changed_during_build")
    print("release.source_inputs_verified")


if __name__ == "__main__":
    main()
