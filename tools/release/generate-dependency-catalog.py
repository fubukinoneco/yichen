"""Derive the finite, offline dependency catalog before the final program seal."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat
import sys
from urllib.parse import urlsplit


REPO = Path(__file__).resolve().parents[2]
if __name__ == "__main__":
    sys.path.insert(0, str(REPO))

from tools.release.builtin_model_assets import local_sealed_model_rows
from tools.release.furnace_release_assets import (
    FURNACE_ROOT, MODEL_PATH, assert_openmp_locks, canonical_reviewer, foreign_reviewer_asset,
    openmp_companions, openmp_notices, openmp_pin, under, uses_llvm_openmp,
)
from tools.release.release_source_inputs import digest_file
from tools.release.windows_command_sandbox_assets import candidate_artifact, candidate_java_artifact, candidate_tool_artifact
from tools.release.windows_powershell_assets import candidate_artifact as candidate_powershell_artifact
from tools.release.windows_release_policy import uses_bundled_windows_delivery

CATALOG = "dependency-catalog.json"
BEICHEN = "runtime/beichen-sidecar/_internal"
PROGRAM_MANIFEST = "yichen-release-manifest.json"
WEBVIEW2 = "runtime/webview2"
WEBVIEW2_MANIFEST = "runtime/webview2-runtime-manifest.json"
WEBVIEW2_SOURCE = "dependency-sources/webview2-windows-x86_64.json"
WEBVIEW2_SOURCE_REPOSITORY = REPO / "third_party/webview2/windows-x86_64.json"
WEBVIEW2_SELECTION = "runtime/webview2-selection.json"
WEBVIEW2_SELECTION_REPOSITORY = REPO / "third_party/webview2/runtime-selection.json"
WEBVIEW2_NOTICE = "docs/third-party/webview2/NOTICE.txt"
WEBVIEW2_NOTICE_REPOSITORY = REPO / "third_party/webview2/notices/NOTICE.txt"
DATA_CHART = "runtime/data-chart"
DATA_CHART_MANIFEST = "runtime/data-chart-runtime-manifest.json"
DATA_CHART_SELECTION = f"{DATA_CHART}/runtime-selection.json"
DATA_CHART_NODE_SOURCE = "dependency-sources/node-windows-x86_64.json"
DATA_CHART_NODE_SOURCE_REPOSITORY = REPO / "third_party/node/windows-x86_64.json"
MEDIA = "runtime/media"
MEDIA_MANIFEST = f"{MEDIA}/manifest.json"
MEDIA_RECEIPT = "runtime/media-runtime-manifest.json"
MEDIA_MANIFEST_REPOSITORY = REPO / MEDIA_MANIFEST
MEDIA_NOTICE = "docs/third-party/media/UPSTREAM-SOURCE.txt"
MEDIA_NOTICE_REPOSITORY = REPO / "tools/release/NOTICE-MEDIA-021.txt"
MEDIA_REVIEW = "Internal development runtime only; review exact binaries and included licenses before release."
MEDIA_FILES = ("avcodec-63.dll", "avdevice-63.dll", "avfilter-12.dll", "avformat-63.dll", "avutil-61.dll",
    "ffmpeg.exe", "ffprobe.exe", "notices/LICENSE.txt", "notices/yt-dlp-LICENSE",
    "notices/yt-dlp-THIRD_PARTY_LICENSES.txt", "swresample-7.dll", "swscale-10.dll", "yt-dlp.exe")
ALL = ["core_only", "cpu", "gpu_fp32", "gpu_fp16"]
LOCAL = ALL[1:]
GPU = ALL[2:]
MAX_JSON = 32 * 1024 * 1024
STARTUP_IDS = frozenset({
    "desktop-runtime", "beichen-runtime", "workbench-runtime", "postgresql-runtime",
    "webview2-runtime", "data-chart-runtime", "vc-runtime", "ocr-runtime",
})
EXTERNAL_IDS = frozenset({
    "sovits-runtime-cpu", "sovits-runtime-gpu",
})


def relative(value):
    if (not isinstance(value, str) or not value or "\\" in value or ":" in value
            or "//" in value or "\x00" in value or any(p in {"", ".", ".."} for p in value.split("/"))
            or PurePosixPath(value).is_absolute()
            or value.split("/")[0].casefold() in {"data", "runtime_state", "logs", "backups", ".validation"}):
        raise ValueError("dependencies.path_invalid")
    for part in value.split("/"):
        stem = part.split(".")[0].casefold()
        if (part.endswith((".", " ")) or re.search(r'[<>"|?*]', part)
                or stem in {"con", "prn", "aux", "nul"} or re.fullmatch(r"(?:com|lpt)[0-9]", stem)):
            raise ValueError("dependencies.path_invalid")
    return value


def plain(path: Path):
    for ancestor in reversed((path, *path.parents)):
        if ancestor.exists() or ancestor.is_symlink():
            info = ancestor.lstat()
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError("dependencies.link_not_allowed")
            if ancestor != path and not stat.S_ISDIR(info.st_mode):
                raise ValueError("dependencies.parent_not_directory")
    return path


def resource_root(path: Path):
    path = plain(path.absolute())
    if ".." in path.parts or not path.is_dir():
        raise ValueError("dependencies.root_invalid")
    path = path.resolve()
    if not any(path.is_relative_to(REPO / part) and path != REPO / part for part in ("build", "dist", ".validation")):
        raise ValueError("dependencies.root_not_owned")
    return path


def _pairs(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("dependencies.duplicate_json_key")
        value[key] = item
    return value


def read_json(path: Path):
    path = plain(path)
    if not path.is_file() or path.stat().st_size > MAX_JSON:
        raise ValueError("dependencies.source_invalid")
    return json.loads(path.read_text(encoding="utf-8-sig"), object_pairs_hook=_pairs)


def file_lock(path, size, sha256):
    if type(size) is not int or size < 0 or not isinstance(sha256, str) or not re.fullmatch(r"[0-9a-f]{64}", sha256):
        raise ValueError("dependencies.file_lock_invalid")
    return {"path": relative(path), "size_bytes": size, "sha256": sha256}


def valid_version(value):
    return (isinstance(value, str) and len(value) <= 64 and re.fullmatch(r"\d+\.\d+\.\d+\.\d+", value)
        and any(int(part) for part in value.split(".")) and all(int(part) <= 0xffffffff for part in value.split(".")))


def validate_reviewer_layout(root, locks, sidecars, manifest, *, schema_version, check, llvm_openmp=False):
    if manifest is None and not any(sidecars.values()):
        return  # Metadata-only catalog projection, not a package receipt.
    beichen, workbench = (sidecars[name] for name in ("beichen-sidecar", "llm-workbench-sidecar"))
    if beichen is None or (manifest is not None and workbench is None):
        raise ValueError("dependencies.furnace_owner_inventory_missing")
    for name, receipt in (("beichen-sidecar", beichen), ("llm-workbench-sidecar", workbench)):
        if receipt is not None and any(foreign_reviewer_asset(f"runtime/{name}/{entry['path']}") for entry in receipt["files"]):
            raise ValueError("dependencies.foreign_furnace_asset")

    bundled = schema_version == 2
    if bundled and manifest is not None and manifest.get("model_assets") != "embedded":
        raise ValueError("dependencies.furnace_reviewer_must_bundle")
    runtime = locks["llama-runtime"]
    actual = [file_lock(f"runtime/beichen-sidecar/{entry['path']}", entry["length"], entry["sha256"])
              for entry in beichen["files"] if under(f"runtime/beichen-sidecar/{entry['path']}", FURNACE_ROOT)]
    # Schema 1 can describe an external runtime; only the full current reviewer
    # bundle is admitted for V2. Metadata and notices always belong to Beichen.
    material = runtime if bundled or any(under(row["path"], f"{FURNACE_ROOT}/runtime") for row in actual) else [
        row for row in runtime if not under(row["path"], f"{FURNACE_ROOT}/runtime")]
    order = lambda row: row["path"]
    if sorted(actual, key=order) != sorted(material, key=order):
        raise ValueError("dependencies.furnace_owner_inventory_mismatch")
    if llvm_openmp:
        notices = openmp_notices(REPO)
        all_sidecar_locks = {path: file_lock(path, entry["length"], entry["sha256"])
            for name, receipt in sidecars.items() for entry in receipt["files"]
            for path in [f"runtime/{name}/{entry['path']}"]}
        assert_openmp_locks(REPO, all_sidecar_locks | {row["path"]: row for row in notices})
        material = [*material, *openmp_companions(REPO)]
    if bundled or plain(root / MODEL_PATH).exists():
        material = [*material, *locks["local-llm-weights"]]
    sealed = None if not check or manifest is None else {
        row["path"]: row for row in [*manifest["program_files"], *local_sealed_model_rows(root, manifest)]}
    if llvm_openmp and sealed is not None:
        assert_openmp_locks(REPO, sealed)
    for row in material:
        path = plain(root / row["path"])
        if not path.is_file() or path.stat().st_size != row["size_bytes"]:
            raise ValueError(f"dependencies.furnace_reviewer_payload_missing_or_wrong_size:{row['path']}")
        # Build checks the actual staged bytes; release/installer --check joins
        # the native seal, which is independently verified by its caller.
        if (sealed is None and digest_file(path) != row["sha256"]
                or sealed is not None and sealed.get(row["path"]) != row):
            raise ValueError(f"dependencies.furnace_reviewer_payload_mismatch:{row['path']}")


def generate(root: Path, *, check=False, schema_version=1, include_command_java=True):
    if type(schema_version) is not int or schema_version not in {1, 2}:
        raise ValueError("dependencies.catalog_schema_unsupported")
    root = resource_root(root)
    sources, projections = [], {}

    def source(relative_path, repository_fallback=None, *, projection_path=None):
        path = plain(root / relative(relative_path))
        if not path.exists():
            if repository_fallback is None:
                return None
            path = plain(REPO / repository_fallback)
            if path.stat().st_size > MAX_JSON:
                raise ValueError("dependencies.source_too_large")
            raw = path.read_bytes()
            projected = projection_path or "dependency-sources/" + Path(repository_fallback).name
            projections[projected] = raw
            relative_path = projected
        else:
            if path.stat().st_size > MAX_JSON:
                raise ValueError("dependencies.source_too_large")
            raw = path.read_bytes()
        if len(raw) > MAX_JSON:
            raise ValueError("dependencies.source_too_large")
        payload = json.loads(raw.decode("utf-8-sig"), object_pairs_hook=_pairs)
        sources.append({"path": relative_path, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
        return payload

    speech = source(f"{BEICHEN}/core/llm_core/local_deploy/speech_models.json", "core/llm_core/local_deploy/speech_models.json")
    # W22T06 accepts extra pinned sources, but its core/optional program artifact IDs are closed.
    model_source = "dependency-sources/live2d-optional-model.json"
    if schema_version == 2 and plain(root / model_source).exists():
        source(model_source)
        if (root / model_source).read_bytes() != plain(REPO / "architecture/live2d_optional_model.json").read_bytes():
            raise ValueError("dependencies.optional_avatar_source_mismatch")
    postgres = source("dependency-sources/windows-x86_64.json", "third_party/postgresql/windows-x86_64.json")
    webview2_selection = source(WEBVIEW2_SELECTION, WEBVIEW2_SELECTION_REPOSITORY, projection_path=WEBVIEW2_SELECTION)
    projected_selection = plain(root / WEBVIEW2_SELECTION)
    if projected_selection.exists() and projected_selection.read_bytes() != plain(WEBVIEW2_SELECTION_REPOSITORY).read_bytes():
        raise ValueError("dependencies.webview2_selection_source_mismatch")
    if (webview2_selection.get("schema_version") != 1 or webview2_selection.get("platform") != "windows-x86_64"
            or webview2_selection.get("distribution_mode") not in {"fixed_version", "system_registered", "bundled_preview"}
            or not valid_version(webview2_selection.get("required_version"))):
        raise ValueError("dependencies.webview2_selection_invalid")
    webview2_fixed = webview2_selection["distribution_mode"] == "fixed_version"
    webview2_preview = webview2_selection["distribution_mode"] == "bundled_preview"
    webview2_bundled = webview2_fixed or webview2_preview
    if webview2_preview and (webview2_selection.get("required_version") != "157.0.4341.24"
            or webview2_selection.get("channel") != "beta" or webview2_selection.get("acceptance") != "internal_testing"):
        raise ValueError("dependencies.webview2_selection_invalid")
    if not webview2_bundled and (plain(root / WEBVIEW2).exists() or plain(root / WEBVIEW2_MANIFEST).exists()):
        raise ValueError("dependencies.webview2_selection_payload_conflict")
    if webview2_bundled and not plain(WEBVIEW2_SOURCE_REPOSITORY).is_file():
        raise ValueError("dependencies.webview2_fixed_target_unavailable")
    webview2 = source(WEBVIEW2_SOURCE, WEBVIEW2_SOURCE_REPOSITORY, projection_path=WEBVIEW2_SOURCE) if webview2_bundled else None
    if webview2_bundled:
        projected_source = plain(root / WEBVIEW2_SOURCE)
        if projected_source.exists() and projected_source.read_bytes() != plain(WEBVIEW2_SOURCE_REPOSITORY).read_bytes():
            raise ValueError("dependencies.webview2_source_mismatch")
    webview2_manifest = source(WEBVIEW2_MANIFEST) if webview2_bundled else None
    if webview2_bundled and webview2_manifest is None and plain(root / WEBVIEW2).exists():
        raise ValueError("dependencies.webview2_manifest_missing")
    chart_node = source(DATA_CHART_NODE_SOURCE, DATA_CHART_NODE_SOURCE_REPOSITORY, projection_path=DATA_CHART_NODE_SOURCE)
    projected_node_source = plain(root / DATA_CHART_NODE_SOURCE)
    if projected_node_source.exists() and projected_node_source.read_bytes() != plain(DATA_CHART_NODE_SOURCE_REPOSITORY).read_bytes():
        raise ValueError("dependencies.data_chart_node_source_mismatch")
    chart_manifest = source(DATA_CHART_MANIFEST)
    media_manifest = source(MEDIA_MANIFEST)
    media_receipt = source(MEDIA_RECEIPT)
    sidecars = {name: source(f"runtime/{name}-manifest.json") for name in ("beichen-sidecar", "llm-workbench-sidecar")}
    ocr = source("runtime/ocr-runtime-manifest.json")
    sovits_runtime = source(f"{BEICHEN}/runtime/gpt-sovits-minimal/sovits-runtime-manifest.json")
    sovits_assets = source(f"{BEICHEN}/core/llm_core/local_deploy/models/sovits-native/sovits-native-assets-manifest.json")
    artifacts = []

    def add(id, kind, probe, *, profiles=LOCAL, version=None, license=None, redistribution="unknown",
            urls=(), guidance=(), installed=None, compressed=None, archive_hash=None, depends=(), preference="optional_external"):
        artifacts.append({"id": id, "kind": kind, "profiles": profiles, "version": version,
            "license": license, "redistribution": redistribution,
            "compressed_size_bytes": compressed, "archive_sha256": archive_hash,
            "installed_size_bytes": installed, "packaging_preference": preference,
            "source_urls": list(urls), "guidance": list(guidance), "depends_on": list(depends), "probe": probe})

    def prefix(path, required, excluded=()):
        return {"kind": "release_prefix", "prefix": path,
            "required_paths": list(required), "exclude_prefixes": list(excluded)}

    def locked(rows, required=()):
        return {"kind": "locked_files", "files": rows, "required_paths": list(required)}

    def manifest_files(manifest, base):
        if manifest is None:
            return []
        rows = [file_lock(f"{base}/{entry['path']}", entry["length"], entry["sha256"]) for entry in manifest["files"]]
        if len({row["path"].casefold() for row in rows}) != len(rows) or len(rows) > 100_000:
            raise ValueError("dependencies.source_inventory_invalid")
        return rows

    for name, manifest in sidecars.items():
        if manifest is not None and (manifest.get("schema_version") != 1 or manifest.get("runtime_id") != name
                or manifest.get("platform") != "windows-x86_64"):
            raise ValueError("dependencies.sidecar_manifest_invalid")
    release_path = plain(root / PROGRAM_MANIFEST)
    release_manifest = read_json(release_path) if release_path.exists() else None
    llvm_openmp = schema_version == 2 and uses_llvm_openmp(release_manifest or {})
    local, reviewer_locks = canonical_reviewer(REPO, llvm_openmp=llvm_openmp)
    reviewer_locks = {identifier: [file_lock(row["path"], row["size_bytes"], row["sha256"])
        for row in rows] for identifier, rows in reviewer_locks.items()}
    validate_reviewer_layout(root, reviewer_locks, sidecars, release_manifest, schema_version=schema_version, check=check,
                             llvm_openmp=llvm_openmp)
    sealed = check and (release_manifest or {}).get("schema_version") == 2
    command_sandbox = candidate_artifact(root, schema_version, release_manifest or {}, sidecars, sealed=sealed)
    command_tools = candidate_tool_artifact(root, schema_version, release_manifest or {}, sidecars,
        command_sandbox=command_sandbox, sealed=sealed)
    command_java = candidate_java_artifact(root, schema_version, release_manifest or {}, sidecars,
        command_tools=command_tools, sealed=sealed, include_command_java=include_command_java)
    powershell = candidate_powershell_artifact(root, schema_version, release_manifest or {}, sealed=sealed)
    webview2_required = []
    webview2_rows = []
    if webview2_bundled:
        if (webview2.get("schema_version") != 1 or webview2.get("platform") != "windows-x86_64"
                or webview2.get("distribution_provider") != "Microsoft"
                or webview2.get("distribution_mode") != webview2_selection["distribution_mode"]
                or webview2.get("release_directory") != WEBVIEW2 or not valid_version(webview2.get("version"))
                or type(webview2.get("archive_size_bytes")) is not int or not 0 < webview2["archive_size_bytes"] <= 2 * 1024**3
                or not isinstance(webview2.get("archive_file"), str) or "/" in relative(webview2["archive_file"])
                or not isinstance(webview2.get("archive_sha256"), str)
                or not re.fullmatch(r"[0-9a-f]{64}", webview2.get("archive_sha256", ""))
                or not isinstance(webview2.get("required_files"), list) or not webview2["required_files"]):
            raise ValueError("dependencies.webview2_source_invalid")
        if webview2["version"] != webview2_selection["required_version"]:
            raise ValueError("dependencies.webview2_fixed_target_unavailable")
        if webview2_fixed and (webview2.get("product") != "Microsoft Edge WebView2 Runtime"
                or webview2.get("archive_root") != f"Microsoft.WebView2.FixedVersionRuntime.{webview2['version']}.x64/"):
            raise ValueError("dependencies.webview2_source_invalid")
        if webview2_fixed and "release_notice" in webview2:
            notice = plain(root / WEBVIEW2_NOTICE)
            if (webview2["release_notice"] != WEBVIEW2_NOTICE or not notice.is_file()
                    or not 0 < notice.stat().st_size <= 64 * 1024):
                raise ValueError("dependencies.webview2_notice_missing")
            raw_notice = notice.read_bytes()
            if raw_notice != plain(WEBVIEW2_NOTICE_REPOSITORY).read_bytes():
                raise ValueError("dependencies.webview2_notice_source_mismatch")
            sources.append({"path": WEBVIEW2_NOTICE, "size_bytes": len(raw_notice), "sha256": hashlib.sha256(raw_notice).hexdigest()})
        if webview2_preview:
            if (webview2.get("product") != "Microsoft Edge Beta" or webview2.get("version") != "157.0.4341.24"
                    or webview2.get("channel") != "beta" or webview2.get("acceptance") != "internal_testing"
                    or webview2.get("archive_format") != "msi" or "archive_root" in webview2
                    or webview2.get("archive_file") != "MicrosoftEdgeBetaEnterpriseX64.msi"
                    or webview2.get("source_kind") != "installed_version_directory"):
                raise ValueError("dependencies.webview2_source_invalid")
            relative(webview2.get("source_directory"))
            relative(webview2.get("archive_source"))
        webview2_required = [f"{WEBVIEW2}/{relative(path)}" for path in webview2["required_files"]]
        if len(webview2_required) > 1024 or len({path.casefold() for path in webview2_required}) != len(webview2_required):
            raise ValueError("dependencies.webview2_source_invalid")
        if webview2_manifest is not None:
            if (webview2_manifest.get("schema_version") != 1 or webview2_manifest.get("runtime_id") != "webview2"
                    or webview2_manifest.get("platform") != "windows-x86_64"
                    or webview2_manifest.get("distribution_mode") != webview2_selection["distribution_mode"]
                    or webview2_manifest.get("runtime_version") != webview2["version"]
                    or webview2_manifest.get("source_pin") != WEBVIEW2_SOURCE
                    or webview2_manifest.get("runtime_acceptance") != "not_yet_verified"
                    or any(webview2_manifest.get(key) != webview2[key]
                        for key in ("archive_file", "archive_size_bytes", "archive_sha256"))):
                raise ValueError("dependencies.webview2_manifest_invalid")
            if webview2_preview and ("archive_root" in webview2_manifest
                    or any(webview2_manifest.get(key) != webview2[key] for key in ("archive_format", "channel", "source_kind"))):
                raise ValueError("dependencies.webview2_manifest_invalid")
            webview2_rows = manifest_files(webview2_manifest, WEBVIEW2)
            if (not webview2_rows or type(webview2_manifest.get("file_count")) is not int
                    or type(webview2_manifest.get("total_bytes")) is not int
                    or webview2_manifest.get("file_count") != len(webview2_rows)
                    or webview2_manifest.get("total_bytes") != sum(row["size_bytes"] for row in webview2_rows)
                    or webview2_manifest["total_bytes"] > 8 * 1024**3
                    or not set(webview2_required).issubset(row["path"] for row in webview2_rows)):
                raise ValueError("dependencies.webview2_manifest_invalid")
            receipt = next(row for row in sources if row["path"] == WEBVIEW2_MANIFEST)
            webview2_rows.append(file_lock(receipt["path"], receipt["size_bytes"], receipt["sha256"]))
    if (chart_node.get("schema_version") != 1 or chart_node.get("product") != "Node.js"
            or chart_node.get("platform") != "windows-x86_64" or chart_node.get("distribution_provider") != "Node.js project"
            or not isinstance(chart_node.get("version"), str) or not re.fullmatch(r"\d+\.\d+\.\d+", chart_node["version"])
            or chart_node.get("source_directory") != f"var/build-tools/node-v{chart_node['version']}-win-x64"
            or chart_node.get("release_directory") != f"{DATA_CHART}/node"
            or not isinstance(chart_node.get("files"), list) or len(chart_node["files"]) != 2):
        raise ValueError("dependencies.data_chart_node_source_invalid")
    chart_node_rows = []
    for entry in chart_node["files"]:
        if (entry.get("path") not in {"node.exe", "LICENSE"} or type(entry.get("size_bytes")) is not int
                or not 0 < entry["size_bytes"] <= (1024 * 1024 if entry["path"] == "LICENSE" else 256 * 1024 * 1024)):
            raise ValueError("dependencies.data_chart_node_source_invalid")
        chart_node_rows.append(file_lock(f"{DATA_CHART}/node/{entry['path']}", entry["size_bytes"], entry["sha256"]))
    if len({row["path"] for row in chart_node_rows}) != 2:
        raise ValueError("dependencies.data_chart_node_source_invalid")
    chart_payload_required = [*(row["path"] for row in chart_node_rows),
        f"{DATA_CHART}/yichen-data-chart-renderer.exe", DATA_CHART_SELECTION]
    chart_rows = list(chart_node_rows)
    chart_selection = plain(root / DATA_CHART_SELECTION)
    if chart_manifest is None:
        if plain(root / DATA_CHART).exists():
            raise ValueError("dependencies.data_chart_manifest_missing")
    else:
        if (chart_manifest.get("schema_version") != 1 or chart_manifest.get("runtime_id") != "data-chart"
                or chart_manifest.get("platform") != "windows-x86_64" or chart_manifest.get("node_version") != chart_node["version"]
                or chart_manifest.get("source_pin") != DATA_CHART_NODE_SOURCE
                or chart_manifest.get("shared_webview2_selection") != WEBVIEW2_SELECTION
                or chart_manifest.get("runtime_acceptance") != "not_yet_verified"):
            raise ValueError("dependencies.data_chart_manifest_invalid")
        chart_rows = manifest_files(chart_manifest, DATA_CHART)
        if (len(chart_rows) != 4 or {row["path"] for row in chart_rows} != set(chart_payload_required)
                or chart_manifest.get("file_count") != len(chart_rows)
                or chart_manifest.get("total_bytes") != sum(row["size_bytes"] for row in chart_rows)
                or any(row not in chart_rows for row in chart_node_rows)):
            raise ValueError("dependencies.data_chart_manifest_invalid")
        selection_raw = plain(WEBVIEW2_SELECTION_REPOSITORY).read_bytes()
        if not chart_selection.is_file() or chart_selection.read_bytes() != selection_raw:
            raise ValueError("dependencies.data_chart_selection_source_mismatch")
        if file_lock(DATA_CHART_SELECTION, len(selection_raw), hashlib.sha256(selection_raw).hexdigest()) not in chart_rows:
            raise ValueError("dependencies.data_chart_manifest_invalid")
        receipt = next(row for row in sources if row["path"] == DATA_CHART_MANIFEST)
        chart_rows.append(file_lock(receipt["path"], receipt["size_bytes"], receipt["sha256"]))
    media_required = [*(f"{MEDIA}/{path}" for path in MEDIA_FILES), MEDIA_MANIFEST, MEDIA_RECEIPT]
    bundled_media = uses_bundled_windows_delivery((release_manifest or {}).get("version"))
    media_urls = ()
    if media_manifest is not None or media_receipt is not None or plain(root / MEDIA).exists():
        if media_manifest is None or media_receipt is None:
            raise ValueError("dependencies.media_manifest_missing")
        if (media_manifest.get("schema_version") != 1
                or not isinstance(media_manifest.get("files"), dict) or set(media_manifest["files"]) != set(MEDIA_FILES)
                or not isinstance(media_manifest.get("tools"), dict)
                or set(media_manifest["tools"]) != {"ffmpeg", "ffprobe", "yt_dlp"}):
            raise ValueError("dependencies.media_source_invalid")
        pinned_manifest = plain(MEDIA_MANIFEST_REPOSITORY)
        if pinned_manifest.stat().st_size > 1024 * 1024 or (root / MEDIA_MANIFEST).read_bytes() != pinned_manifest.read_bytes():
            raise ValueError("dependencies.media_source_mismatch")
        for name, path in (("ffmpeg", "ffmpeg.exe"), ("ffprobe", "ffprobe.exe"), ("yt_dlp", "yt-dlp.exe")):
            tool = media_manifest["tools"][name]
            if (not isinstance(tool, dict) or tool.get("path") != path
                    or tool.get("sha256") != media_manifest["files"][path]
                    or not isinstance(tool.get("version"), str) or not 0 < len(tool["version"].strip()) <= 512):
                raise ValueError("dependencies.media_source_invalid")
        if not bundled_media:
            media_sources = media_manifest.get("sources")
            if (media_manifest.get("redistribution_review") != MEDIA_REVIEW
                    or not isinstance(media_sources, list) or len(media_sources) != 2
                    or any(not isinstance(asset, dict) for asset in media_sources)
                    or {asset.get("Name") for asset in media_sources} != {"ffmpeg.zip", "yt-dlp.exe"}):
                raise ValueError("dependencies.media_source_invalid")
            for asset in media_sources:
                url = urlsplit(asset.get("Url", ""))
                if (url.scheme != "https" or url.hostname != "github.com" or url.username is not None
                        or not isinstance(asset.get("Hash"), str) or not re.fullmatch(r"[0-9a-f]{64}", asset["Hash"])):
                    raise ValueError("dependencies.media_source_invalid")
            media_urls = [asset["Url"] for asset in media_sources]
        else:
            notice = plain(root / MEDIA_NOTICE)
            pinned_notice = plain(MEDIA_NOTICE_REPOSITORY).read_bytes()
            if not notice.is_file() or notice.stat().st_size != len(pinned_notice) or notice.read_bytes() != pinned_notice:
                raise ValueError("dependencies.media_notice_mismatch")
        if (media_receipt.get("schema_version") != 1 or media_receipt.get("runtime_id") != "media"
                or media_receipt.get("platform") != "windows-x86_64"
                or media_receipt.get("package_profile") not in {"test", "internal"}
                or media_receipt.get("distribution_scope") != ("bundled_package" if bundled_media else "internal_testing_only")
                or media_receipt.get("source_manifest") != MEDIA_MANIFEST
                or media_receipt.get("redistribution_review") != (None if bundled_media else MEDIA_REVIEW)
                or media_receipt.get("runtime_acceptance") != "not_yet_verified"):
            raise ValueError("dependencies.media_receipt_invalid")
        if release_manifest is not None and release_manifest.get("package_profile") != media_receipt["package_profile"]:
            raise ValueError("dependencies.media_package_profile_invalid")
        media_rows = manifest_files(media_receipt, MEDIA)
        if (len(media_rows) != len(MEDIA_FILES) + 1 or {row["path"] for row in media_rows} != set(media_required) - {MEDIA_RECEIPT}
                or type(media_receipt.get("file_count")) is not int or media_receipt["file_count"] != len(media_rows)
                or type(media_receipt.get("total_bytes")) is not int
                or media_receipt["total_bytes"] != sum(row["size_bytes"] for row in media_rows)):
            raise ValueError("dependencies.media_receipt_invalid")
        manifest_lock = next(row for row in sources if row["path"] == MEDIA_MANIFEST)
        for row in media_rows:
            path = plain(root / row["path"])
            limit = (1024 * 1024 if row["path"] == MEDIA_MANIFEST else
                2 * 1024 * 1024 if row["path"].startswith(f"{MEDIA}/notices/") else 256 * 1024 * 1024)
            if not path.is_file() or not 0 < row["size_bytes"] <= limit or path.stat().st_size != row["size_bytes"]:
                raise ValueError("dependencies.media_payload_invalid")
            expected = manifest_lock["sha256"] if row["path"] == MEDIA_MANIFEST else media_manifest["files"][row["path"][len(MEDIA) + 1:]]
            if row["sha256"] != expected:
                raise ValueError("dependencies.media_receipt_invalid")
        for directory in (plain(root / MEDIA), plain(root / MEDIA / "notices")):
            for path in directory.iterdir():
                plain(path)
                if path == root / MEDIA / "notices" and path.is_dir():
                    continue
                if not path.is_file() or path.relative_to(root).as_posix() not in set(media_required) - {MEDIA_RECEIPT}:
                    raise ValueError("dependencies.media_payload_invalid")
    host_paths = ["yichen.exe", "runtime/maintenance/yichen-updater.exe", "runtime/file-worker/yichen-file-worker.exe", *media_required]
    if bundled_media:
        host_paths.append(MEDIA_NOTICE)
    add("desktop-runtime", "core_runtime", {"kind": "release_files", "paths": host_paths}, profiles=ALL,
        urls=media_urls,
        guidance=["Use the complete original YiChen package. No system Python, Node or model installation is required.",
            ("The media executables, shared DLLs and notices ship with YiChen. Repair them with the same YiChen build; do not download replacement media executables."
             if bundled_media else
             "The private media tools, shared DLLs, complete notices, unchanged source manifest and staging receipt are sealed desktop dependencies for test/internal use only. Internal-development provenance is not public redistribution approval or runtime acceptance.")], preference="must_bundle")
    exclusions = [f"{BEICHEN}/core/llm_core/local_deploy/models", f"{BEICHEN}/runtime/gpt-sovits-minimal", f"{BEICHEN}/sherpa_onnx", FURNACE_ROOT]
    add("beichen-runtime", "core_runtime", prefix("runtime/beichen-sidecar", ["runtime/beichen-sidecar/beichen-sidecar.exe"], exclusions),
        profiles=ALL, version=(sidecars["beichen-sidecar"] or {}).get("runtime_version"), preference="must_bundle",
        guidance=["The frozen core runtime is mandatory; optional speech/model assets are separate and must not block remote-model use."])
    add("workbench-runtime", "core_runtime", prefix("runtime/llm-workbench-sidecar", ["runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe"]), profiles=ALL,
        version=(sidecars["llm-workbench-sidecar"] or {}).get("runtime_version"), preference="must_bundle")
    add("postgresql-runtime", "core_runtime", prefix("runtime/postgresql",
        ["runtime/postgresql/" + relative(path) for path in postgres["required_files"]]), profiles=ALL,
        version=postgres["version"], compressed=postgres.get("archive_size_bytes"), archive_hash=postgres.get("archive_sha256"),
        urls=[postgres["source_page"]], guidance=["The private PostgreSQL binaries must ship with YiChen. Do not install a separate system server or change the data cluster."], preference="must_bundle")
    if webview2_bundled:
        webview2_guidance = ([
            "The complete package-local Microsoft Edge Beta 157.0.4341.24 preview version directory and original notices must ship with YiChen for approved internal testing. It is not a Microsoft Fixed Version Runtime CAB or public production approval.",
            "The pinned MSI records the original source provenance; staging copies the exact prepared software directory without running MSI/setup or importing any user profile. A system registration never replaces missing bundled files.",
        ] if webview2_preview else [
            "The complete official package-local Fixed WebView2 Runtime and notices must ship with YiChen. A system registration or the Edge browser does not replace missing bundled files.",
            "The original software credits are opened by the Microsoft script shipped with the runtime. The separate YiChen notice points to the applicable Microsoft terms; external redistribution requires compliance and does not follow from the package pin.",
        ])
        webview2_guidance.append("A sealed file inventory is not runtime initialization or clean-Windows acceptance. Never run an older bundled version against an existing newer-version browser profile; use a fresh dedicated acceptance profile.")
        add("webview2-runtime", "core_runtime", locked(webview2_rows, [WEBVIEW2_MANIFEST, *webview2_required]), profiles=ALL,
            version=webview2["version"], compressed=webview2["archive_size_bytes"], archive_hash=webview2["archive_sha256"],
            license="Microsoft Fixed Version WebView2 Runtime license terms" if webview2_fixed else None,
            installed=(webview2_manifest or {}).get("total_bytes"), urls=[webview2["source_page"], webview2["distribution_documentation"]],
            guidance=webview2_guidance, preference="must_bundle")
    else:
        add("webview2-runtime", "core_runtime", {"kind": "webview2_system_registered", "required_version": webview2_selection["required_version"]}, profiles=ALL,
            version=webview2_selection["required_version"], preference="system_registered_local_validation_only",
            urls=["https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution", "https://developer.microsoft.com/en-us/microsoft-edge/webview2/"],
            guidance=["This local-validation package explicitly requires the exact selected system-registered WebView2 version. The official loader's available version is checked; an arbitrary registry version or the Edge browser alone is not sufficient.",
                "This is not a complete bundled Fixed Runtime, an offline core closure, or approval for a final self-contained release. No matching official Fixed Runtime archive is declared by this package."])
    add("data-chart-runtime", "core_runtime", locked(chart_rows, [*chart_payload_required, DATA_CHART_MANIFEST]), profiles=ALL,
        installed=(chart_manifest or {}).get("total_bytes"), depends=["webview2-runtime"], preference="must_bundle",
        urls=[chart_node["source_page"], chart_node["checksums_url"], next(entry["source_url"] for entry in chart_node["files"] if entry["path"] == "LICENSE")],
        guidance=["The independent chart runtime contains only the pinned Node.js executable, its complete LICENSE with bundled third-party notices, the first-party renderer and an exact copy of the shared WebView2 selection.",
            "Charts use the same selected WebView2 core as YiChen, not npm, Playwright or a second Chromium distribution. The aggregate helper/runtime license and compressed package size are not inferred from the Node.js archive.",
            "Sealed files are not chart rendering or clean-Windows acceptance. A local-validation-only shared WebView2 selection remains blocked for official/internal candidates."])
    add("vc-runtime", "core_runtime", {"kind": "vc_runtime"}, profiles=ALL,
        urls=["https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist"],
        guidance=["Prefer verified app-local redistributable DLLs. A system VC++ x64 registration is only an installed-runtime observation, not a complete DLL-loader or redistribution-license audit."], preference="must_bundle")
    add("speech-runtime", "optional_runtime", prefix(f"{BEICHEN}/sherpa_onnx", [], []),
        version=speech["runtime"]["version"], license=speech["runtime"]["license"],
        urls=[speech["runtime"]["source"]], preference="prefer_bundled", guidance=["Baseline VITS/SenseVoice uses the bundled sherpa-onnx adapter, not the optional SoVITS Python environment."])
    for model in speech["models"]:
        rows = [file_lock(f"{BEICHEN}/core/llm_core/local_deploy/models/{relative(model['directory'])}/{relative(item['path'])}", item["size"], item["sha256"]) for item in model["files"]]
        add("speech-" + ("tts" if model["operation"] == "text_to_speech" else "stt"), "model_weights", locked(rows),
            version=model["revision"], license=model["license"], urls=[model["license_url"]],
            installed=sum(row["size_bytes"] for row in rows), depends=["speech-runtime"],
            preference="prefer_bundled" if model["operation"] == "text_to_speech" else "optional_external_size_unconfirmed",
            guidance=["Model weights and their pinned notices are verified separately from the runtime. Compressed download size and redistribution approval remain unknown unless independently evidenced."])
    add("ocr-runtime", "optional_runtime", prefix("runtime/ocr-runtime", ["runtime/ocr-runtime/python-runtime/paddle/__init__.py"]),
        version=(ocr or {}).get("runtime_id"), installed=(ocr or {}).get("total_bytes"),
        urls=["https://github.com/PaddlePaddle/PaddleOCR"], guidance=["Optional OCR absence must not prevent the main frozen sidecar or remote models from starting. Presence is not OCR inference acceptance."])
    for id, manifest, base, required in (
        ("sovits-runtime-cpu", sovits_runtime, f"{BEICHEN}/runtime/gpt-sovits-minimal", ["runtime.json", "python-runtime/python.exe", "minimal/run_inference.py"]),
        ("sovits-weights", sovits_assets, f"{BEICHEN}/core/llm_core/local_deploy/models/sovits-native", ["official-base/GPT.ckpt", "official-base/SoVITS.pth"]),
    ):
        if manifest is not None and (manifest.get("schema_version") != 2 or manifest.get("backend") != "minimal_native"
                or manifest.get("platform") != "windows-x86_64" or manifest.get("profile") != "torch-2.10.0-cpu-native"):
            raise ValueError("dependencies.sovits_manifest_invalid")
        rows = manifest_files(manifest, base)
        add(id, "optional_runtime" if id.endswith("cpu") else "model_weights", locked(rows, [f"{base}/{path}" for path in required]),
            version=(manifest or {}).get("profile"), redistribution=(manifest or {}).get("redistribution_review", {}).get("status", "unknown"),
            installed=(manifest or {}).get("bytes"), urls=["https://github.com/RVC-Boss/GPT-SoVITS", "https://pytorch.org/get-started/locally/"],
            guidance=["SoVITS native weights are not a Python environment. CPU uses a separately locked private CPU runtime and does not require CUDA.",
                "The current test package may omit these large optional assets. Unknown G2PW exact-weight redistribution permission is not public redistribution approval. No global pip or PATH changes."],
            depends=[] if id.endswith("cpu") else ["sovits-runtime-cpu"])
    runtime = local["runtime"]
    rows = reviewer_locks["llama-runtime"]
    runtime_license, runtime_urls, runtime_guidance = runtime["license"], [runtime["archive"]["url"]], []
    archive_size, archive_sha256 = runtime["archive"]["size"], runtime["archive"]["sha256"]
    if llvm_openmp:
        pin = openmp_pin(REPO)
        runtime_license = f"{runtime_license} AND ({pin['license']})"
        runtime_urls.extend((pin["installer"]["url"], pin["license_source"]["url"]))
        rows = [*rows, *openmp_companions(REPO)]
        archive_size, archive_sha256 = None, None  # Neither upstream archive contains the composed payload.
        runtime_guidance.append("Original llama.cpp b10082 CPU bytes except reviewed LLVM 20.1.8 OpenMP in both loader locations; the upstream archives are provenance, not a drop-in packaged runtime. See docs/third-party/furnace-reviewer.")
    add("llama-runtime", "optional_runtime", locked(rows, [row["path"] for row in rows]), version=runtime["version"], license=runtime_license,
        compressed=archive_size, archive_hash=archive_sha256,
        installed=sum(row["size_bytes"] for row in rows), urls=runtime_urls, preference="prefer_bundled", guidance=runtime_guidance)
    model_rows = reviewer_locks["local-llm-weights"]
    add("local-llm-weights", "model_weights", locked(model_rows, [MODEL_PATH]), version=None,
        installed=sum(row["size_bytes"] for row in model_rows), urls=[model["file"]["url"] for model in local["models"]],
        depends=["llama-runtime"], guidance=["The bundled Furnace approval reviewer is independent of normal remote-model startup."])
    add("sovits-runtime-gpu", "optional_runtime", {"kind": "unavailable", "reason": "gpu_profile_not_validated"}, profiles=GPU,
        urls=["https://pytorch.org/get-started/locally/"], depends=["nvidia-driver"],
        guidance=["GPU FP32 and FP16 are explicit requested profiles, not validated GPU packages. No current approved CUDA/torch environment or provider/hardware acceptance is declared. Use CPU or wait for a validated profile."])
    add("nvidia-driver", "driver_guidance", {"kind": "unavailable", "reason": "hardware_and_driver_not_probed"}, profiles=GPU,
        urls=["https://www.nvidia.com/drivers", "https://docs.nvidia.com/cuda/cuda-installation-guide-microsoft-windows/"],
        guidance=["CPU needs neither CUDA nor an NVIDIA driver. NVIDIA GPU use requires compatible hardware, driver and the selected validated runtime; CUDA Toolkit is not a substitute for a driver. Install only through explicit user action."])
    if schema_version == 2:
        for artifact in artifacts:
            id = artifact["id"]
            artifact["startup_required"] = id in STARTUP_IDS
            # This is release policy, never proof that files were shipped or installed.
            artifact["packaging_preference"] = (
                "guidance_only" if id == "nvidia-driver" else
                "optional_external" if id in EXTERNAL_IDS else "must_bundle")
            if id == "webview2-runtime" and not webview2_bundled:
                artifact["packaging_preference"] = "system_registered_local_validation_only"
            if id == "ocr-runtime":
                artifact["profiles"] = list(ALL)
                artifact["guidance"] = [
                    "The current frozen workbench requires this bundled PP-OCR environment at startup. Do not remove it based on the historical optional-runtime kind. File readiness is not OCR inference acceptance."]
    if command_sandbox is not None:
        artifacts.append(command_sandbox)
    if command_tools is not None:
        artifacts.append(command_tools)
    if command_java is not None:
        artifacts.append(command_java)
    if powershell is not None:
        artifacts.append(powershell)
    catalog = {"schema_version": schema_version, "platform": "windows-x86_64", "sources": sorted(sources, key=lambda row: row["path"]),
        "artifacts": artifacts, "automatic_download": False, "automatic_install": False, "offline_import_supported": False}
    raw = (json.dumps(catalog, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")
    if check:
        if plain(root / CATALOG).read_bytes() != raw:
            raise ValueError("dependencies.catalog_stale")
        for path, expected in projections.items():
            if plain(root / path).read_bytes() != expected:
                raise ValueError("dependencies.source_projection_stale")
    else:
        if (root / CATALOG).exists():
            raise ValueError("dependencies.catalog_already_exists")
        for path, content in projections.items():
            target = plain(root / path)
            target.parent.mkdir(exist_ok=True)
            if target.exists():
                if target.read_bytes() != content:
                    raise ValueError("dependencies.source_projection_conflict")
            else:
                with target.open("xb") as stream:
                    stream.write(content)
        with plain(root / CATALOG).open("xb") as stream:
            stream.write(raw)
    return catalog


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--resource-root", type=Path, required=True)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--omit-command-java", action="store_true",
        help="Generate or check an internal v2 candidate that does not stage or declare command Java.")
    parser.add_argument("--schema-version", type=int, choices=(1, 2), default=1,
        help="Explicitly opt in to v2 release-policy metadata; existing recipes remain v1.")
    args = parser.parse_args()
    try:
        catalog = generate(args.resource_root, check=args.check, schema_version=args.schema_version,
                           include_command_java=not args.omit_command_java)
        print(json.dumps({"status": "catalog_verified" if args.check else "catalog_generated",
            "schema_version": catalog["schema_version"], "artifacts": len(catalog["artifacts"]), "automatic_install": False}))
        return 0
    except (ValueError, OSError, KeyError, TypeError) as error:
        print(json.dumps({"status": "failed", "code": str(error) if isinstance(error, ValueError) else "dependencies.source_unavailable"}))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
