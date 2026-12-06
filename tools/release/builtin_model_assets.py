"""The signed, non-executable model members of a split Windows delivery."""
from __future__ import annotations

from collections.abc import Callable
import hashlib
import json
from os import stat_result
from pathlib import Path
import re
import stat
from urllib.parse import urlsplit

from tools.release.furnace_release_assets import MODEL_PATH, QWEN_NOTICE_DEST, QWEN_NOTICE_SOURCE, qwen_notice_locks
from tools.release.release_source_inputs import HEX, _decode_json, plain


MODEL_CATALOG = "runtime/maintenance/builtin-model-assets.json"
SOURCE_CATALOG = "runtime/maintenance/builtin-model-sources.json"
SOURCE_LOCK = "architecture/windows_builtin_model_assets.json"
MAX_CATALOG_BYTES = 256 * 1024
ASSET_KIND = "yichen_builtin_model_assets"
SOURCE_KIND = "yichen_builtin_model_sources"
ROW_FIELDS = ("path", "size_bytes", "sha256")
MODEL_ROOTS = (
    "runtime/model-assets/models/",
    "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/",
)
MODEL_TREE_METADATA = frozenset({
    *(MODEL_ROOTS[0] + "ocr/pp-ocrv5/" + directory + "/" + name
      for directory in ("det", "rec") for name in (".gitattributes", "README.md")),
    MODEL_ROOTS[1] + "THIRD_PARTY_NOTICES.md",
    *(MODEL_ROOTS[1] + "sensevoice-zh-int8/" + name for name in ("MODEL_LICENSE", "UPSTREAM_LICENSE", "UPSTREAM_README.md")),
    *(MODEL_ROOTS[1] + "vits-aishell3-zh-int8/" + name for name in ("LICENSE-APACHE-2.0.txt", "UPSTREAM_README.md")),
    *(MODEL_ROOTS[1] + "sovits-native/" + name for name in (
        "common/g2pw/config.py", "official-base/voice.json", "sovits-native-assets-manifest.json")),
})
MODEL_INSTALL_DIRECTORY = "model-assets"
SOVITS_LICENSES = MODEL_ROOTS[1] + "sovits-native/licenses/"
DATA_SUFFIXES = {".bin", ".ckpt", ".fst", ".gguf", ".json", ".onnx", ".pdiparams", ".pth", ".txt", ".yml"}
WINDOWS_DEVICE = re.compile(r"(?i)(?:aux|con|nul|prn|(?:com|lpt)[0-9])(?:\..*)?\Z")


def split_version(version: object) -> bool:
    match = re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:[-+][0-9A-Za-z.+-]+)?", version) if isinstance(version, str) else None
    return match is not None and tuple(map(int, match.groups())) > (0, 2, 0)


def _relative(name: object) -> bool:
    return isinstance(name, str) and all(
        re.fullmatch(r"[A-Za-z0-9_.=-]+", part) and not part.endswith(".") and not WINDOWS_DEVICE.fullmatch(part)
        for part in name.split("/")
    )


def _sha(value: object) -> bool:
    return isinstance(value, str) and HEX.fullmatch(value) is not None


def _size(value: object) -> bool:
    return type(value) is int and 0 < value <= 2 * 1024**3 - 1


def _url(value: object, *, download: bool) -> str:
    if not isinstance(value, str) or not value.isascii() or any(c.isspace() or ord(c) < 32 for c in value):
        raise ValueError("release.model_source_url_invalid")
    parsed = urlsplit(value)
    if (parsed.scheme != "https" or not parsed.hostname or parsed.username is not None or parsed.password is not None
            or parsed.port is not None or parsed.query or (download and parsed.fragment)):
        raise ValueError("release.model_source_url_invalid")
    return parsed.path


def _envelope(value: object, kind: str, keys: set[str]) -> bool:
    return (isinstance(value, dict) and set(value) == {"schema_version", "kind", *keys}
            and type(value["schema_version"]) is int and value["schema_version"] == 1 and value["kind"] == kind)


def _framework_metadata(path: str) -> bool:
    return path in MODEL_TREE_METADATA or (
        path.startswith(SOVITS_LICENSES) and Path(path).suffix in {".txt", ".json", ".md"})


def installed_model_path(transport_path: str) -> str:
    if _relative(transport_path):
        for prefix in MODEL_ROOTS:
            if transport_path.startswith(prefix):
                return MODEL_INSTALL_DIRECTORY + "/models/" + transport_path[len(prefix):]
    raise ValueError("release.model_payload_member_invalid")


def _check_install_layout(rows: list[dict]) -> None:
    files = set()
    directories = {}
    for row in rows:
        path = installed_model_path(row["path"])
        key = path.casefold()
        if key in files:
            raise ValueError("release.model_install_path_conflict")
        files.add(key)
        while "/" in path:
            path = path.rsplit("/", 1)[0]
            if directories.setdefault(path.casefold(), path) != path:
                raise ValueError("release.model_install_path_conflict")
    if not files.isdisjoint(directories):
        raise ValueError("release.model_install_path_conflict")


def model_rows_from_source(raw: bytes) -> list[dict]:
    lock = _decode_json(raw)
    if not _envelope(lock, SOURCE_KIND, {"files", "sources"}):
        raise ValueError("release.model_source_catalog_invalid")
    sources, files = lock["sources"], lock["files"]
    if not isinstance(sources, dict) or not sources or not isinstance(files, list) or not 1 <= len(files) <= 200:
        raise ValueError("release.model_source_catalog_invalid")
    for identifier, source in sources.items():
        if (not re.fullmatch(r"[a-z0-9_.-]{1,80}", identifier) or not isinstance(source, dict)
                or source.get("family") not in {"official", "conversion"}):
            raise ValueError("release.model_source_invalid")
        kind, revision = source.get("kind"), source.get("revision")
        common = {"kind", "family", "revision", "upstream"}
        _url(source.get("upstream"), download=False)
        if not isinstance(revision, str) or not revision:
            raise ValueError("release.model_source_revision_invalid")
        if kind == "file_repo":
            if (set(source) != {*common, "base_url"} or not re.fullmatch(r"[0-9a-f]{40}", revision)
                    or not _url(source["base_url"], download=True).endswith(f"/resolve/{revision}/")):
                raise ValueError("release.model_source_revision_invalid")
        elif kind == "zip":
            if (set(source) != {*common, "url", "size_bytes", "sha256"} or not re.fullmatch(r"[0-9a-f]{40}", revision)
                    or f"/resolve/{revision}/" not in _url(source["url"], download=True)
                    or not _size(source["size_bytes"]) or not _sha(source["sha256"])):
                raise ValueError("release.model_source_archive_invalid")
        elif kind == "direct":
            if (set(source) != {*common, "url"} or not _relative(revision) or "/" in revision
                    or not _url(source["url"], download=True).endswith("/" + revision)):
                raise ValueError("release.model_source_direct_invalid")
        else:
            raise ValueError("release.model_source_kind_invalid")

    rows, seen, used = [], set(), set()
    previous = ""
    for entry in files:
        if not isinstance(entry, dict) or set(entry) != {*ROW_FIELDS, "source_id", "source_member"}:
            raise ValueError("release.model_source_member_invalid")
        path, source_id, member = entry["path"], entry["source_id"], entry["source_member"]
        if (not _relative(path) or not path.startswith(MODEL_ROOTS) or _framework_metadata(path) or Path(path).suffix not in DATA_SUFFIXES
                or path <= previous or path.casefold() in seen or not _size(entry["size_bytes"]) or not _sha(entry["sha256"])):
            raise ValueError("release.model_payload_member_invalid")
        if (not isinstance(source_id, str) or source_id not in sources
                or (member is not None if sources[source_id]["kind"] == "direct" else not _relative(member))):
            raise ValueError("release.model_source_member_invalid")
        rows.append({key: entry[key] for key in ROW_FIELDS})
        previous = path
        seen.add(path.casefold())
        used.add(source_id)
    if used != sources.keys():
        raise ValueError("release.model_source_catalog_unused_source")
    _check_install_layout(rows)
    return rows


def _stat_file(path: Path) -> stat_result:
    info = plain(path).lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("release.model_ordinary_file_required")
    return info


def read_bounded(path: Path, limit: int) -> bytes:
    before = _stat_file(path)
    if not 0 < before.st_size <= limit:
        raise ValueError("release.model_catalog_size_invalid")
    with path.open("rb") as stream:
        raw = stream.read(before.st_size + 1)
    after = _stat_file(path)
    if len(raw) != before.st_size or (before.st_ino, before.st_mtime_ns, before.st_size) != (
        after.st_ino, after.st_mtime_ns, after.st_size
    ):
        raise ValueError("release.model_catalog_changed")
    return raw


def stage(root: Path, project: Path) -> list[dict]:
    root = plain(root.absolute())
    if (".." in root.parts or not root.is_dir() or not any(
            root.is_relative_to(project / area) and root != project / area for area in ("build", "dist"))):
        raise ValueError("release.model_fresh_candidate_required")
    manifest = _decode_json(read_bounded(root / "yichen-release-manifest.json", MAX_CATALOG_BYTES))
    if (type(manifest.get("schema_version")) is not int or manifest["schema_version"] != 1 or "program_files" in manifest
            or manifest.get("model_assets") != "embedded" or not split_version(manifest.get("version"))):
        raise ValueError("release.model_fresh_candidate_required")
    raw_sources = read_bounded(project / SOURCE_LOCK, MAX_CATALOG_BYTES)
    rows = model_rows_from_source(raw_sources)
    asset_file, source_file = plain(root / MODEL_CATALOG), plain(root / SOURCE_CATALOG)
    if (asset_file.exists() or source_file.exists() or not asset_file.parent.is_dir()
            or plain(root / MODEL_INSTALL_DIRECTORY).exists()):
        raise ValueError("release.model_catalog_destination_invalid")
    # The native seal checks the actual hashes once. This step declares the exact release input, not observations.
    for row in rows:
        if _stat_file(root / row["path"]).st_size != row["size_bytes"]:
            raise ValueError(f"release.model_payload_size_mismatch:{row['path']}")
    notices = []
    if any(row["path"] == MODEL_PATH for row in rows):
        docs = plain(root / QWEN_NOTICE_DEST)
        if docs.exists():
            raise ValueError("release.qwen_notice_destination_already_exists")
        for row in qwen_notice_locks():
            name = Path(row["path"]).name
            notice = read_bounded(project / QWEN_NOTICE_SOURCE / name, row["size_bytes"])
            if len(notice) != row["size_bytes"] or hashlib.sha256(notice).hexdigest() != row["sha256"]:
                raise ValueError(f"release.qwen_notice_source_mismatch:{name}")
            notices.append((docs / name, notice))
        docs.mkdir(parents=True)
    raw = (json.dumps({"schema_version": 1, "kind": ASSET_KIND, "files": rows}, ensure_ascii=True,
                      separators=(",", ":")) + "\n").encode("utf-8")
    for path, data in (*notices, (asset_file, raw), (source_file, raw_sources)):
        with path.open("xb") as stream:
            stream.write(data)
    return rows


def sealed_model_rows(manifest: dict, read_asset: Callable[[str, int], bytes]) -> list[dict]:
    framework = {row["path"].casefold(): row for row in manifest["program_files"]}
    if any(name.split("/", 1)[0].rstrip(". ") == MODEL_INSTALL_DIRECTORY for name in framework):
        raise ValueError("release.model_install_directory_in_framework_inventory")
    model_entry, source_entry = framework.get(MODEL_CATALOG.casefold()), framework.get(SOURCE_CATALOG.casefold())
    if model_entry is None and source_entry is None:
        return []
    if (manifest.get("model_assets") != "embedded" or not split_version(manifest.get("version"))
            or len(framework) != len(manifest["program_files"])):
        raise ValueError("release.model_split_manifest_invalid")

    def bound(entry: dict | None, path: str) -> bytes:
        if entry is None or entry["path"] != path:
            raise ValueError("release.model_catalog_not_sealed")
        raw = read_asset(path, MAX_CATALOG_BYTES)
        if (not 0 < len(raw) <= MAX_CATALOG_BYTES or len(raw) != entry["size_bytes"]
                or hashlib.sha256(raw).hexdigest() != entry["sha256"]):
            raise ValueError("release.model_catalog_seal_mismatch")
        return raw

    asset = _decode_json(bound(model_entry, MODEL_CATALOG))
    rows = model_rows_from_source(bound(source_entry, SOURCE_CATALOG))
    if not _envelope(asset, ASSET_KIND, {"files"}) or asset["files"] != rows:
        raise ValueError("release.model_catalog_source_mismatch")
    if any(row["path"].casefold() in framework for row in rows):
        raise ValueError("release.model_payload_in_framework_inventory")
    for key, entry in framework.items():
        if key.startswith(MODEL_ROOTS) and not _framework_metadata(entry["path"]):
            raise ValueError(f"release.unclassified_framework_model_member:{entry['path']}")
    return rows


def local_sealed_model_rows(root: Path, manifest: dict) -> list[dict]:
    rows = sealed_model_rows(manifest, lambda path, limit: read_bounded(root / path, limit))
    if not rows and any(plain(root / name).exists() for name in (MODEL_CATALOG, SOURCE_CATALOG)):
        raise ValueError("release.model_catalog_not_sealed")
    return rows
