"""The canonical Furnace reviewer inventory in a portable program."""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import stat

from tools.release.release_source_inputs import _decode_json, digest_file, plain
from tools.release.windows_release_policy import uses_bundled_windows_delivery


FURNACE_ROOT = "runtime/beichen-sidecar/_internal/core/shared/local_llm"
FURNACE_MANIFEST = f"{FURNACE_ROOT}/local_llm_assets.json"
MODEL_ID = "qwen3_5_0_8b_q8_0"
MODEL_PATH = "runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf"
QWEN_NOTICE_SOURCE = "third_party/furnace-reviewer/notices"
QWEN_NOTICE_DEST = "docs/third-party/furnace-reviewer"
_QWEN_NOTICE_PINS = {
    "Qwen3.5-0.8B-LICENSE.txt": (11544, "bbedc3fda3305820b977265f01b8619d87570a6739de3a5582c3464840f1e57a"),
    "Qwen3.5-0.8B-Q8_0-SOURCE.md": (1149, "66a824fa2939b0b59faeb26949d9b8f9764aa10bc9322c515243f626879a5ce4"),
}
REVIEWER_IDS = ("llama-runtime", "local-llm-weights")
ASSET_SOURCE = "core/yichen_llm_workbench/local_deploy/local_llm_assets.json"
OPENMP_PIN = "third_party/furnace-reviewer/llvm-openmp-windows-x64.json"
OPENMP_PIN_SHA256 = "d690eefc88cc5bae424f2534008c9b65226d22a9417261cf5d00435d72c3ec6c"
OPENMP_PIN_SIZE = 797
OPENMP_CACHE = "var/build-tools/furnace-reviewer/llvm-20.1.8/libomp.dll"
OPENMP_NAME = "libomp140.x86_64.dll"
OPENMP_INNER = f"{FURNACE_ROOT}/runtime/llama.cpp-b10082-win-cpu-x64/{OPENMP_NAME}"
OPENMP_OUTER = f"runtime/beichen-sidecar/_internal/{OPENMP_NAME}"
STOCK_OPENMP = {"size_bytes": 661856, "sha256": "4a20c1e5c115c29771a12324513eb109badac72180f79481527ad79d996ffb33"}
STOCK_LLAMA_ARCHIVE = "d606bd97164b61a3f504ded91d5c9a19f94281c6ac2e4672e09f85f41a232076"
_STOCK_MANIFEST_SHA256 = "c7a34c23441f3efbc1744b573ed2482942f5512b98698d6cbc2782719864f935"
_OPENMP_SOURCE_NOTICE = (1191, "bdc4fe677a3aa66dfac42173f59aea3835dc63122b3e770e64d02234aa9cd61a")
SOURCE_SNAPSHOT = "release-source-inputs.json"
_WORKBENCH_PREFIX = "runtime/llm-workbench-sidecar/"
_WORKBENCH_ROOTS = (
    f"{_WORKBENCH_PREFIX}_internal/core/shared/local_llm",
    f"{_WORKBENCH_PREFIX}_internal/core/yichen_llm_workbench/local_deploy",
)


def under(path: str, prefix: str) -> bool:
    path, prefix = path.casefold(), prefix.casefold()
    return path == prefix or path.startswith(prefix + "/")


def qwen_notice_locks() -> list[dict]:
    return [{"path": f"{QWEN_NOTICE_DEST}/{name}", "size_bytes": size, "sha256": digest}
            for name, (size, digest) in sorted(_QWEN_NOTICE_PINS.items())]


def foreign_reviewer_asset(path: str) -> bool:
    folded = path.casefold()
    if any(under(path, prefix) for prefix in _WORKBENCH_ROOTS):
        return True
    if any(part.endswith(".gguf") or part.startswith("mmproj") for part in folded.split("/")):
        return path != MODEL_PATH
    return folded.startswith(_WORKBENCH_PREFIX) and folded.endswith(("/llama-server.exe", "/llama-server-impl.dll"))


def uses_llvm_openmp(manifest: dict) -> bool:
    return (uses_bundled_windows_delivery(manifest.get("version")) and manifest.get("package_profile") == "internal"
            and manifest.get("release_channel") == "internal" and manifest.get("release_role") in ("baseline", "update")
            and manifest.get("distribution") == "portable-release" and manifest.get("platform") == "windows-x86_64"
            and manifest.get("model_assets") == "embedded" and manifest.get("temporary_auth_bypass_capable") is False)


def openmp_pin(root: Path) -> dict:
    path = plain(root / OPENMP_PIN)
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != OPENMP_PIN_SIZE:
        raise ValueError("release.furnace_openmp_source_pin_changed")
    with path.open("rb") as stream:
        raw = stream.read(OPENMP_PIN_SIZE + 1)
    if hashlib.sha256(raw).hexdigest() != OPENMP_PIN_SHA256:
        raise ValueError("release.furnace_openmp_source_pin_changed")
    return _decode_json(raw)


def openmp_replacements(root: Path) -> dict[str, dict]:
    pin = openmp_pin(root)
    lock = {key: pin["library"][key] for key in ("size_bytes", "sha256")}
    return {name: {"path": name, **lock} for name in (OPENMP_INNER, OPENMP_OUTER)}


def openmp_notices(root: Path) -> list[dict]:
    license_source = openmp_pin(root)["license_source"]
    size, sha = _OPENMP_SOURCE_NOTICE
    return [{"path": f"{QWEN_NOTICE_DEST}/LLVM-OpenMP-20.1.8-LICENSE.txt",
             **{key: license_source[key] for key in ("size_bytes", "sha256")}},
            {"path": f"{QWEN_NOTICE_DEST}/LLVM-OpenMP-20.1.8-SOURCE.md", "size_bytes": size, "sha256": sha}]


def openmp_companions(root: Path) -> list[dict]:
    return [openmp_replacements(root)[OPENMP_OUTER], *openmp_notices(root)]


def assert_openmp_locks(root: Path, files: dict[str, dict]) -> None:
    required = openmp_replacements(root)
    for path, row in files.items():
        name = path.rsplit("/", 1)[-1].rstrip(" .").casefold()
        if (name in {OPENMP_NAME, "libomp.dll", "llama-b10082-bin-win-cpu-x64.zip"}
                or row.get("sha256") in {STOCK_OPENMP["sha256"], STOCK_LLAMA_ARCHIVE, required[OPENMP_INNER]["sha256"]}):
            if required.get(path) != row:
                raise ValueError("release.furnace_openmp_unapproved_alias_or_bytes")
    for row in (*required.values(), *openmp_notices(root)):
        if files.get(row["path"]) != row:
            raise ValueError("release.furnace_openmp_sealed_members_required")


def assert_openmp_snapshot(root: Path, snapshot: dict) -> None:
    required = [{"path": OPENMP_PIN, "size_bytes": OPENMP_PIN_SIZE, "sha256": OPENMP_PIN_SHA256},
                {"path": ASSET_SOURCE, "size_bytes": plain(root / ASSET_SOURCE).stat().st_size,
                 "sha256": _STOCK_MANIFEST_SHA256},
                *({**row, "path": f"{QWEN_NOTICE_SOURCE}/{Path(row['path']).name}"}
                  for row in [*qwen_notice_locks(), *openmp_notices(root)])]
    paths = {row["path"].casefold() for row in required}
    order = lambda row: row["path"]
    if (not isinstance(snapshot.get("files"), list)
            or sorted((row for row in snapshot["files"] if row["path"].casefold() in paths), key=order)
            != sorted(required, key=order)):
        raise ValueError("release.furnace_openmp_snapshot_not_bound")


def require_bytes(path: Path, row: dict) -> None:
    info = plain(path).stat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != row["size_bytes"] or digest_file(path) != row["sha256"]:
        raise ValueError(f"release.furnace_member_changed:{path.name}")


def _reviewer(root: Path, llvm_openmp: bool) -> tuple[dict, bytes, dict[str, list[dict]]]:
    source = plain(root / ASSET_SOURCE)
    if not source.is_file() or source.stat().st_size > 1024 * 1024:
        raise ValueError("release.furnace_asset_source_invalid")
    raw = source.read_bytes()
    manifest = _decode_json(raw)
    runtime = manifest["runtime"]
    models = manifest["models"]
    if (manifest["schema_version"] != "1.0" or manifest["purpose"] != "managed_local_conversation_review"
            or runtime["runtime_id"] != "llama_cpp_windows_x64_cpu"
            or runtime["executable"] != "llama-server.exe" or len(models) != 1
            or models[0]["model_id"] != MODEL_ID):
        raise ValueError("release.furnace_reviewer_identity_invalid")
    if llvm_openmp:
        if hashlib.sha256(raw).hexdigest() != _STOCK_MANIFEST_SHA256:
            raise ValueError("release.furnace_openmp_base_manifest_changed")
        row, = (item for item in runtime["files"] if item["path"] == OPENMP_NAME)
        replacement = openmp_replacements(root)[OPENMP_INNER]
        row.update(size=replacement["size_bytes"], sha256=replacement["sha256"])
        raw = (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8")

    def lock(prefix: str, row: dict) -> dict:
        return {"path": f"{prefix}/{row['path']}", "size_bytes": row["size"], "sha256": row["sha256"]}

    model = models[0]
    weights = lock(f"runtime/model-assets/{model['directory']}", model["file"])
    if weights["path"] != MODEL_PATH or runtime["executable"] not in {row["path"] for row in runtime["files"]}:
        raise ValueError("release.furnace_reviewer_identity_invalid")
    runtime_locks = [
        {"path": FURNACE_MANIFEST, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()},
        *(lock(FURNACE_ROOT, row) for row in manifest["notices"]),
        *(lock(f"{FURNACE_ROOT}/{runtime['directory']}", row) for row in runtime["files"]),
    ]
    if len({row["path"].casefold() for row in runtime_locks}) != len(runtime_locks):
        raise ValueError("release.furnace_reviewer_inventory_invalid")
    return manifest, raw, dict(zip(REVIEWER_IDS, (runtime_locks, [weights])))


def canonical_reviewer(root: Path, *, llvm_openmp: bool = False) -> tuple[dict, dict[str, list[dict]]]:
    manifest, _, locks = _reviewer(root, llvm_openmp)
    return manifest, locks
