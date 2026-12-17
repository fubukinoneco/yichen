from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import sys
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "architecture"))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from check_release_schema_matrix import PERSISTENT_CATALOG_PATH, uncomposed_codec_admission_failures, validate_persistent_catalog
from tools.release.release_source_inputs import private_release_member
from tools.release.windows_command_sandbox_assets import LOCAL_ONLY, sandbox_payload


FORBIDDEN_PERSISTENT_SEGMENTS = frozenset({"data", "runtime_state", "resource-data"})
VERIFIED_OCR_DEPENDENCY_PREFIX = ("runtime", "ocr-runtime", "python-runtime")
APPROVED_BUNDLED_MODEL_PATH = (
    "runtime",
    "model-assets",
    "models",
    "qwen3.5-0.8b-q8_0",
    "Qwen3.5-0.8B-Q8_0.gguf",
)
REQUIRED_MODEL_IDS = frozenset(
    {
        "pp_ocr_detector_params",
        "pp_ocr_detector_graph",
        "pp_ocr_recognizer_params",
        "pp_ocr_recognizer_graph",
        "deepseek_ocr_index",
        "deepseek_ocr_weights",
        "deepseek_ocr_config",
        "qwen3_5_0_8b_q8_0",
    }
)
REQUIRED_RELATIVE_PATHS = (
    "SHA256SUMS.txt",
    "yichen-model-assets-manifest.json",
    "yichen-release-manifest.json",
    "yichen.exe",
    "runtime/beichen-sidecar-manifest.json",
    "runtime/beichen-sidecar/beichen-sidecar.exe",
    "runtime/llm-workbench-sidecar-manifest.json",
    "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
    "runtime/llm-workbench-sidecar/_internal/base_library.zip",
    "runtime/llm-workbench-sidecar/_internal/python313.dll",
    "runtime/llm-workbench-sidecar/_internal/tool_packages/browser.service/manifest.json",
    "runtime/ocr-runtime-manifest.json",
    "runtime/ocr-runtime/assets/fonts/NotoSansSC-VF.ttf",
    "runtime/postgresql/bin/postgres.exe",
    "runtime/model-assets/models/ocr/pp-ocrv5/det/inference.json",
    "runtime/model-assets/models/ocr/pp-ocrv5/det/inference.pdiparams",
    "runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.json",
    "runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.pdiparams",
    "runtime/model-assets/models/ocr/deepseek-ocr/config.json",
    "runtime/model-assets/models/ocr/deepseek-ocr/model.safetensors.index.json",
    "runtime/model-assets/models/ocr/deepseek-ocr/model-00001-of-000001.safetensors",
    "/".join(APPROVED_BUNDLED_MODEL_PATH),
    "tool_packages/resource_index.stage1/manifest.json",
    "tool_packages/resource_index.stage1/versions/4/manifest.json",
    "tool_packages/resource_index.stage1/versions/3/manifest.json",
    "tool_packages/resource_index.stage1/versions/2/manifest.json",
    "tool_packages/resource_index.stage1/versions/1/manifest.json",
    "tool_packages/resource_index.stage2/manifest.json",
    "tool_packages/resource_index.stage2/versions/5/manifest.json",
    "tool_packages/resource_index.stage3/manifest.json",
    "tool_packages/resource_index.stage3/versions/2/manifest.json",
    "tool_packages/resource_index.stage3/versions/1/manifest.json",
    "tool_packages/browser.service/manifest.json",
)
SHA256_LINE = re.compile(r"^([0-9a-f]{64})  (.+)$")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
RESOURCE_STAGE1_MANIFESTS = {
    "tool_packages/resource_index.stage1/manifest.json": {
        "version": 5,
        "package_digest": "a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0",
        "file_sha256": "d00142f118ccc38eeca2f0910756f53a0a1366d28cafd698003bf515ba591b16",
        "fact_hint_marker": "缺失来源",
    },
    "tool_packages/resource_index.stage1/versions/4/manifest.json": {
        "version": 4,
        "package_digest": "94b2e92b67525b2d512711d2f276d1432350c8ff1579456b2f3dbd83882cb636",
        "file_sha256": "8d4ff6cbb636a6a36c611c2d0a1270f46553d13e3407b5be57d78c346e9f69eb",
        "fact_hint_marker": "暂无使用",
    },
    "tool_packages/resource_index.stage1/versions/3/manifest.json": {
        "version": 3,
        "package_digest": "f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5",
        "file_sha256": "c71750e1d496764f3bc81b9c4bd833498b552e0cff2226f08c55bb9e57d3cf15",
        "fact_hint_marker": "dirty=2、value=null",
    },
    "tool_packages/resource_index.stage1/versions/2/manifest.json": {
        "version": 2,
        "package_digest": "ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506",
        "file_sha256": "f29afeca3b03a7730d7e5294653a840237f9c20e48d9966506520be8650692bf",
        "fact_hint_marker": "dirty=2 的 value 必须是无引号 JSON null",
    },
    "tool_packages/resource_index.stage1/versions/1/manifest.json": {
        "version": 1,
        "package_digest": "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6",
        "file_sha256": "01be924e9ccc6708a329f22a05535498f62f4f63021fbba15bddd19ac7ed952f",
        "fact_hint_marker": "合法格不要重复提交",
    },
}
RESOURCE_STAGE2_MANIFESTS = {
    "tool_packages/resource_index.stage2/manifest.json": {
        "version": 6,
        "package_digest": "3632df142cc0ea7d810041378e08bae332882da722dd81141feed49155337177",
        "file_sha256": "9543997fe37071f089814e3b6b98be0d852ce2db53550f5edab3fac0624773f1",
        "completion_predicate": True,
    },
    "tool_packages/resource_index.stage2/versions/5/manifest.json": {
        "version": 5,
        "package_digest": "f2efd8932a2a3899ccfeb504d73f679fcce7ad7e8278efa4458fe6365a3d3d38",
        "file_sha256": "db827676a7ed829d7beed2ad7550ea69eb2ba7ff1b50beee8e17cb09d0786f23",
        "completion_predicate": False,
    },
}
RESOURCE_STAGE3_MANIFESTS = {
    "tool_packages/resource_index.stage3/manifest.json": {
        "version": 3,
        "package_digest": "772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f",
        "file_sha256": "88c26982adcfcea3c8a34a798402a2b08bc8d1d0bee52e36fc85d6f8bd6ad5a2",
        "completion_predicate": True,
    },
    "tool_packages/resource_index.stage3/versions/2/manifest.json": {
        "version": 2,
        "package_digest": "7fa1e2128392337f7f8b63df0e3a616b00dafef7d61f514ee1a1cf939299a18c",
        "file_sha256": "a1fb68646a5b4cb73f839bd26d6ba780b77befa1c056a2f12e9fa846c0a91705",
        "completion_predicate": True,
    },
    "tool_packages/resource_index.stage3/versions/1/manifest.json": {
        "version": 1,
        "package_digest": "164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6",
        "file_sha256": "f893f5d73395ccbdd05f71b7dcd59c14a3ae363df6480f811cc61449d4cc7d3e",
        "completion_predicate": False,
    },
}
FIXED_ZIP_TIMESTAMP = (2026, 1, 1, 0, 0, 0)
COPY_BUFFER_BYTES = 4 * 1024 * 1024
MAX_CONTROL_FILE_BYTES = 32 * 1024 * 1024
FILE_ATTRIBUTE_REPARSE_POINT = 0x400


class ArchiveValidationError(RuntimeError):
    pass


def _is_reparse_point(path: Path) -> bool:
    metadata = path.stat(follow_symlinks=False)
    return stat.S_ISLNK(metadata.st_mode) or bool(
        getattr(metadata, "st_file_attributes", 0)
        & FILE_ATTRIBUTE_REPARSE_POINT
    )


def _resolve_candidate_root(path: Path) -> Path:
    absolute = path.absolute()
    if _is_reparse_point(absolute):
        raise ArchiveValidationError("release candidate root is a reparse point")
    return absolute.resolve(strict=True)


def _validate_relative_path(relative: PurePosixPath) -> None:
    parts = relative.parts
    if not parts or relative.is_absolute():
        raise ArchiveValidationError(f"unsafe release path: {relative}")
    if private_release_member(parts):
        raise ArchiveValidationError(f"release contains forbidden persistent path: {relative}")
    folded_parts = tuple(part.casefold() for part in parts)
    normalized_parts = tuple(part.casefold().rstrip(" .") for part in parts)
    if (
        {"qwen3.5-2b-q8_0", "qwen3.5-2b-q8_0.gguf"}.intersection(normalized_parts)
        or (
            {"qwen3.5-0.8b-q8_0", "qwen3.5-0.8b-q8_0.gguf"}.intersection(normalized_parts)
            and parts not in (
                APPROVED_BUNDLED_MODEL_PATH[:-1],
                APPROVED_BUNDLED_MODEL_PATH,
            )
        )
    ):
        raise ArchiveValidationError(f"release contains a retired bundled model: {relative}")
    if any(normalized_parts[index:index + 2] == ("vision_control", ".runtime") for index in range(len(parts) - 1)):
        raise ArchiveValidationError("release contains unadmitted vision tool-local persistent state")
    is_verified_ocr_dependency = (
        folded_parts[: len(VERIFIED_OCR_DEPENDENCY_PREFIX)]
        == VERIFIED_OCR_DEPENDENCY_PREFIX
    )
    for part in parts:
        folded_part = part.casefold()
        if (
            part in {"", ".", ".."}
            or "\\" in part
            or "/" in part
            or "\x00" in part
            or ":" in part
        ):
            raise ArchiveValidationError(f"unsafe release path: {relative}")
        if folded_part.rstrip(" .") == "resource-data" or (folded_part in FORBIDDEN_PERSISTENT_SEGMENTS and (
            folded_part != "data" or not is_verified_ocr_dependency
        )):
            raise ArchiveValidationError(
                f"release contains forbidden persistent path: {relative}"
            )


def _collect_candidate_files(candidate_root: Path) -> dict[str, Path]:
    if _is_reparse_point(candidate_root):
        raise ArchiveValidationError("release candidate root is a reparse point")
    _validate_relative_path(PurePosixPath(candidate_root.name))

    files: dict[str, Path] = {}
    folded_names: set[str] = set()
    for path in candidate_root.rglob("*"):
        if _is_reparse_point(path):
            raise ArchiveValidationError(
                f"release candidate contains a reparse point: {path}"
            )
        relative = PurePosixPath(path.relative_to(candidate_root).as_posix())
        _validate_relative_path(relative)
        if path.is_dir():
            continue
        if not path.is_file():
            raise ArchiveValidationError(
                f"release candidate contains an unsupported filesystem entry: {path}"
            )
        relative_name = relative.as_posix()
        folded = relative_name.casefold()
        if folded in folded_names:
            raise ArchiveValidationError(
                f"release candidate has a case-colliding path: {relative_name}"
            )
        folded_names.add(folded)
        files[relative_name] = path
    return dict(sorted(files.items()))


def _parse_json_object(raw: bytes, label: str) -> dict[str, object]:
    if raw.startswith(b"\xef\xbb\xbf"):
        raise ArchiveValidationError(f"{label} must be UTF-8 without BOM")
    try:
        value = json.loads(raw.decode("utf-8", errors="strict"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ArchiveValidationError(f"{label} is not valid UTF-8 JSON") from error
    if not isinstance(value, dict):
        raise ArchiveValidationError(f"{label} must be a JSON object")
    return value


def _validate_persistent_owner_matrix(value: object, *, current: bool) -> bool:
    historical = [
        ("beichen.runtime_state", "sqlite", "runtime_state"),
        ("yichen.personal_pixel_room", "sqlite", "personal_pixel_room"),
    ]
    expected = [
        historical[0],
        ("yichen.component_instance_metadata", "json", "component_instance_metadata"),
        ("yichen.component_user_data.document", "chunked_files", "document"),
        ("yichen.multimedia", "json", "playlists"),
        ("yichen.notebook", "sqlite", "notebook"),
        historical[1],
        ("yichen.research_reader", "json", "research_reader_state"),
        ("yichen.transfer.conversation_receive_cache", "json", "receive_cache"),
        ("yichen.transfer.conversation_submitted_media", "json", "submitted_media"),
    ]
    if not isinstance(value, dict) or set(value) != {"schema_version", "families"}:
        return False
    version = value["schema_version"]
    if type(version) is not int or version not in ((2,) if current else (1, 2)):
        return False
    identities = expected if version == 2 else historical
    families = value["families"]
    return isinstance(families, list) and len(families) == len(identities) and all(
        isinstance(family, dict) and set(family) == {"owner", "engine", "schema_name", "target_version"}
        and (family["owner"], family["engine"], family["schema_name"]) == identity
        and type(family["target_version"]) is int and 1 <= family["target_version"] <= 2**32 - 1
        for family, identity in zip(families, identities)
    )


def _validate_release_manifest(raw: bytes, *, require_current_owner_contract: bool = False) -> dict[str, object]:
    manifest = _parse_json_object(raw, "release manifest")
    if (
        type(manifest.get("schema_version")) is not int or manifest.get("schema_version") not in (1, 2)
        or manifest.get("product") != "\u6613\u8fb0"
        or not isinstance(manifest.get("version"), str)
        or not re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", manifest["version"])
        or manifest.get("platform") != "windows-x86_64"
        or manifest.get("executable") != "yichen.exe"
        or manifest.get("distribution") != "portable-release"
        or manifest.get("package_profile") != "official"
        or manifest.get("model_assets") != "embedded"
        or manifest.get("temporary_auth_bypass_capable") is not False
    ):
        raise ArchiveValidationError(
            "release manifest is not an official embedded-model manifest"
        )
    if require_current_owner_contract and manifest["schema_version"] != 2:
        raise ArchiveValidationError("new release archive requires the current persistent owner baseline")
    if sandbox_payload(manifest):
        raise ArchiveValidationError(LOCAL_ONLY)
    if manifest.get("schema_version") == 2:
        support = manifest.get("maintenance")
        files = manifest.get("program_files")
        if (not isinstance(support, dict) or type(support.get("schema_version")) is not int
            or support.get("schema_version") not in (1, 2, 3)
            or support.get("helper") != "runtime/maintenance/yichen-updater.exe"
            or support.get("postgres_major_version") != 17
            or support.get("design_layout_version") != 5
            or not isinstance(support.get("owner_schema_matrix"), dict)
            or not isinstance(files, list) or not files
            or not isinstance(manifest.get("build_id"), str)
            or SHA256_HEX.fullmatch(str(manifest["build_id"])) is None):
            raise ArchiveValidationError("release manifest maintenance declaration is invalid")
        expected_fields = {"schema_version", "postgres_major_version", "owner_schema_matrix", "design_layout_version", "helper"}
        if support["schema_version"] >= 2:
            expected_fields.add("sidecar_schema_matrix")
        if support["schema_version"] == 3:
            expected_fields.add("persistent_owner_catalog")
        if set(support) != expected_fields:
            raise ArchiveValidationError("release manifest maintenance declaration fields are invalid")
        if support["schema_version"] >= 2 and not _validate_persistent_owner_matrix(
            support.get("sidecar_schema_matrix"), current=require_current_owner_contract,
        ):
            raise ArchiveValidationError("release manifest persistent owner matrix is invalid")
        if support["schema_version"] == 3:
            try:
                reference = json.loads(PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
                validate_persistent_catalog(support.get("persistent_owner_catalog"), reference=reference)
                if require_current_owner_contract and uncomposed_codec_admission_failures(reference):
                    raise ValueError("unadmitted tool-local writer became reachable")
                if support["sidecar_schema_matrix"]["schema_version"] != 2:
                    raise ValueError("persistent catalog requires sidecar matrix two")
            except (OSError, ValueError) as error:
                raise ArchiveValidationError("release manifest typed persistent owner catalog is invalid") from error
        if require_current_owner_contract and support["schema_version"] != 3:
            raise ArchiveValidationError("new release archive requires the current persistent owner baseline")
    return manifest


def _validate_program_inventory(
    manifest: dict[str, object], files: dict[str, Path], sums: dict[str, str]
) -> None:
    if manifest.get("schema_version") != 2:
        return
    entries = manifest["program_files"]
    assert isinstance(entries, list)
    inventory = {}
    for entry in entries:
        if not isinstance(entry, dict) or not isinstance(entry.get("path"), str):
            raise ArchiveValidationError("release program inventory entry is invalid")
        name = str(entry["path"])
        _validate_relative_path(PurePosixPath(name))
        if name in inventory or name in {"yichen-release-manifest.json", "SHA256SUMS.txt"}:
            raise ArchiveValidationError("release program inventory path is invalid")
        inventory[name] = entry
    if set(inventory) != set(files) - {"yichen-release-manifest.json", "SHA256SUMS.txt"}:
        raise ArchiveValidationError("release program inventory does not exactly cover program files")
    if "runtime/maintenance/yichen-updater.exe" not in inventory:
        raise ArchiveValidationError("release independent updater is missing")
    for name, entry in inventory.items():
        if type(entry.get("size_bytes")) is not int or entry["size_bytes"] != files[name].stat().st_size or entry.get("sha256") != sums[name]:
            raise ArchiveValidationError(f"release program inventory conflicts with checksums: {name}")


def _validate_model_manifest(raw: bytes) -> dict[str, object]:
    manifest = _parse_json_object(raw, "model asset manifest")
    present = manifest.get("present")
    if (
        manifest.get("schema_version") != 1
        or manifest.get("profile") != "official"
        or manifest.get("source_kind") != "embedded"
        or not isinstance(present, list)
        or any(not isinstance(item, str) for item in present)
        or len(present) != len(REQUIRED_MODEL_IDS)
        or set(present) != REQUIRED_MODEL_IDS
        or manifest.get("missing") != []
        or type(manifest.get("file_count")) is not int
        or int(manifest["file_count"]) <= 0
        or type(manifest.get("total_bytes")) is not int
        or int(manifest["total_bytes"]) <= 0
        or not isinstance(manifest.get("tree_sha256"), str)
        or SHA256_HEX.fullmatch(str(manifest.get("tree_sha256"))) is None
    ):
        raise ArchiveValidationError(
            "model asset manifest is not a complete official manifest"
        )
    return manifest


def _validate_resource_stage3_manifests(files: dict[str, Path]) -> None:
    expected_handlers = {
        "resource_stage3_read": "resource.stage3.resource_stage3_read",
        "resource_stage3_write": "resource.stage3.resource_stage3_write",
    }
    for relative, contract in RESOURCE_STAGE3_MANIFESTS.items():
        raw = files[relative].read_bytes()
        if hashlib.sha256(raw).hexdigest() != contract["file_sha256"]:
            raise ArchiveValidationError(
                f"resource Stage 3 manifest bytes changed: {relative}"
            )
        manifest = _parse_json_object(raw, f"resource Stage 3 manifest {relative}")
        if (
            manifest.get("schema_id") != "yichen.llm_workbench.tool_package.v1"
            or manifest.get("schema_version") != 1
            or manifest.get("package_id") != "resource_index.stage3"
            or manifest.get("package_version") != contract["version"]
            or manifest.get("package_digest") != contract["package_digest"]
            or manifest.get("owner_module") != "resource_index"
        ):
            raise ArchiveValidationError(
                f"resource Stage 3 manifest identity changed: {relative}"
            )
        tools = manifest.get("tools")
        if not isinstance(tools, list) or len(tools) != len(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 3 handler set is incomplete: {relative}"
            )
        tools_by_name = {
            tool.get("name"): tool for tool in tools if isinstance(tool, dict)
        }
        if set(tools_by_name) != set(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 3 handler set changed: {relative}"
            )
        for name, handler_ref in expected_handlers.items():
            tool = tools_by_name[name]
            if (
                tool.get("handler_ref") != handler_ref
                or tool.get("host_operation") != "llm.workbench.tool_packages.call"
            ):
                raise ArchiveValidationError(
                    f"resource Stage 3 handler contract changed: {relative}"
                )
        write_tool = tools_by_name["resource_stage3_write"]
        completion = write_tool.get("completes_run_on_success_when")
        if contract["completion_predicate"]:
            if completion != {"result_json_pointer": "/finalized", "equals": True}:
                raise ArchiveValidationError(
                    f"resource Stage 3 completion predicate changed: {relative}"
                )
        elif completion is not None or any(
            tool.get("completes_run_on_success") is True for tool in tools_by_name.values()
        ):
            raise ArchiveValidationError(
                f"immutable resource Stage 3 v1 completion semantics changed: {relative}"
            )


def _validate_resource_stage2_manifests(files: dict[str, Path]) -> None:
    expected_handlers = {
        "search_baidu_baike": "resource.stage2.search_baidu_baike",
        "read_baidu_baike": "resource.stage2.read_baidu_baike",
        "search_wikipedia": "resource.stage2.search_wikipedia",
        "read_wikipedia_page": "resource.stage2.read_wikipedia_page",
        "read_web_page_full": "resource.stage2.read_web_page_full",
        "submit_stage2_node_result": "resource.stage2.submit_stage2_node_result",
    }
    for relative, contract in RESOURCE_STAGE2_MANIFESTS.items():
        raw = files[relative].read_bytes()
        if hashlib.sha256(raw).hexdigest() != contract["file_sha256"]:
            raise ArchiveValidationError(
                f"resource Stage 2 manifest bytes changed: {relative}"
            )
        manifest = _parse_json_object(raw, f"resource Stage 2 manifest {relative}")
        if (
            manifest.get("schema_id") != "yichen.llm_workbench.tool_package.v1"
            or manifest.get("schema_version") != 1
            or manifest.get("package_id") != "resource_index.stage2"
            or manifest.get("package_version") != contract["version"]
            or manifest.get("package_digest") != contract["package_digest"]
            or manifest.get("owner_module") != "resource_index"
        ):
            raise ArchiveValidationError(
                f"resource Stage 2 manifest identity changed: {relative}"
            )
        tools = manifest.get("tools")
        if not isinstance(tools, list) or len(tools) != len(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 2 handler set is incomplete: {relative}"
            )
        tools_by_name = {
            tool.get("name"): tool for tool in tools if isinstance(tool, dict)
        }
        if set(tools_by_name) != set(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 2 handler set changed: {relative}"
            )
        for name, handler_ref in expected_handlers.items():
            tool = tools_by_name[name]
            if (
                tool.get("handler_ref") != handler_ref
                or tool.get("host_operation") != "llm.workbench.tool_packages.call"
            ):
                raise ArchiveValidationError(
                    f"resource Stage 2 handler contract changed: {relative}"
                )
        submit_tool = tools_by_name["submit_stage2_node_result"]
        completion = submit_tool.get("completes_run_on_success_when")
        if contract["completion_predicate"]:
            if completion != {"result_json_pointer": "/accepted", "equals": True}:
                raise ArchiveValidationError(
                    f"resource Stage 2 completion predicate changed: {relative}"
                )
        elif completion is not None or submit_tool.get("completes_run_on_success") is not True:
            raise ArchiveValidationError(
                f"immutable resource Stage 2 v5 completion semantics changed: {relative}"
            )


def _validate_resource_stage1_manifests(files: dict[str, Path]) -> None:
    expected_handlers = {
        "resource_stage1_read_directory": "resource.stage1.read_directory",
        "resource_stage1_read_directory_full_page": (
            "resource.stage1.read_directory_full_page"
        ),
        "resource_stage1_complete_structure": "resource.stage1.complete_structure",
        "resource_stage1_submit_fact_row": "resource.stage1.submit_fact_row",
    }
    for relative, contract in RESOURCE_STAGE1_MANIFESTS.items():
        raw = files[relative].read_bytes()
        if hashlib.sha256(raw).hexdigest() != contract["file_sha256"]:
            raise ArchiveValidationError(
                f"resource Stage 1 manifest bytes changed: {relative}"
            )
        manifest = _parse_json_object(raw, f"resource Stage 1 manifest {relative}")
        if (
            manifest.get("schema_id") != "yichen.llm_workbench.tool_package.v1"
            or manifest.get("schema_version") != 1
            or manifest.get("package_id") != "resource_index.stage1"
            or manifest.get("package_version") != contract["version"]
            or manifest.get("package_digest") != contract["package_digest"]
            or manifest.get("owner_module") != "resource_index"
        ):
            raise ArchiveValidationError(
                f"resource Stage 1 manifest identity changed: {relative}"
            )
        tools = manifest.get("tools")
        if not isinstance(tools, list) or len(tools) != len(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 1 handler set is incomplete: {relative}"
            )
        tools_by_name = {
            tool.get("name"): tool for tool in tools if isinstance(tool, dict)
        }
        if set(tools_by_name) != set(expected_handlers):
            raise ArchiveValidationError(
                f"resource Stage 1 handler set changed: {relative}"
            )
        for name, handler_ref in expected_handlers.items():
            tool = tools_by_name[name]
            if (
                tool.get("handler_ref") != handler_ref
                or tool.get("host_operation") != "llm.workbench.tool_packages.call"
            ):
                raise ArchiveValidationError(
                    f"resource Stage 1 handler contract changed: {relative}"
                )
        fact_hint = tools_by_name["resource_stage1_submit_fact_row"].get(
            "exposure_planning_hint"
        )
        if not isinstance(fact_hint, str) or contract["fact_hint_marker"] not in fact_hint:
            raise ArchiveValidationError(
                f"resource Stage 1 fact hint changed: {relative}"
            )


def _validate_model_manifest_against_files(
    manifest: dict[str, object],
    files: dict[str, Path],
    sums: dict[str, str],
) -> None:
    prefix = "runtime/model-assets/models/"
    model_names = sorted(name for name in files if name.startswith(prefix))
    digest = hashlib.sha256()
    total_bytes = 0
    for name in model_names:
        relative_name = name[len(prefix) :]
        file_size = files[name].stat().st_size
        total_bytes += file_size
        digest.update(
            f"{relative_name}\0{file_size}\0{sums[name]}\n".encode("utf-8")
        )
    if (
        not model_names
        or manifest["file_count"] != len(model_names)
        or manifest["total_bytes"] != total_bytes
        or manifest["tree_sha256"] != digest.hexdigest()
    ):
        raise ArchiveValidationError(
            "model asset manifest does not match the packaged model tree"
        )


def _parse_sha256_sums(raw: bytes) -> dict[str, str]:
    if raw.startswith(b"\xef\xbb\xbf"):
        raise ArchiveValidationError("SHA256SUMS.txt must be UTF-8 without BOM")
    try:
        text = raw.decode("utf-8", errors="strict")
    except UnicodeDecodeError as error:
        raise ArchiveValidationError("SHA256SUMS.txt is not valid UTF-8") from error

    sums: dict[str, str] = {}
    folded_names: set[str] = set()
    for line_number, line in enumerate(text.splitlines(), start=1):
        match = SHA256_LINE.fullmatch(line)
        if match is None:
            raise ArchiveValidationError(
                f"SHA256SUMS.txt has an invalid line at {line_number}"
            )
        digest, relative_text = match.groups()
        relative = PurePosixPath(relative_text)
        _validate_relative_path(relative)
        name = relative.as_posix()
        if name != relative_text:
            raise ArchiveValidationError(
                f"SHA256SUMS.txt has a non-canonical path at {line_number}"
            )
        if name == "SHA256SUMS.txt":
            raise ArchiveValidationError("SHA256SUMS.txt must not hash itself")
        folded = name.casefold()
        if folded in folded_names:
            raise ArchiveValidationError(
                f"SHA256SUMS.txt contains a duplicate path: {name}"
            )
        folded_names.add(folded)
        sums[name] = digest
    if not sums:
        raise ArchiveValidationError("SHA256SUMS.txt is empty")
    return sums


def _validate_candidate_metadata(files: dict[str, Path], *, require_current_owner_contract: bool = False) -> dict[str, str]:
    missing = sorted(set(REQUIRED_RELATIVE_PATHS) - files.keys())
    if missing:
        raise ArchiveValidationError(
            f"release candidate is missing required files: {', '.join(missing)}"
        )

    release_manifest = _validate_release_manifest(files["yichen-release-manifest.json"].read_bytes(),
                                                 require_current_owner_contract=require_current_owner_contract)
    _validate_resource_stage1_manifests(files)
    _validate_resource_stage2_manifests(files)
    _validate_resource_stage3_manifests(files)
    model_manifest = _validate_model_manifest(
        files["yichen-model-assets-manifest.json"].read_bytes()
    )
    sums = _parse_sha256_sums(files["SHA256SUMS.txt"].read_bytes())
    if sandbox_payload({"program_files": [{"path": path, "sha256": digest} for path, digest in sums.items()]}):
        raise ArchiveValidationError(LOCAL_ONLY)
    expected_sum_paths = set(files) - {"SHA256SUMS.txt"}
    if set(sums) != expected_sum_paths:
        missing_sums = sorted(expected_sum_paths - sums.keys())
        extra_sums = sorted(sums.keys() - expected_sum_paths)
        raise ArchiveValidationError(
            "SHA256SUMS.txt does not exactly cover the candidate files; "
            f"missing={missing_sums[:5]} extra={extra_sums[:5]}"
        )
    _validate_model_manifest_against_files(model_manifest, files, sums)
    _validate_program_inventory(release_manifest, files, sums)
    return sums


def _zip_name(candidate_root: Path, relative_name: str) -> str:
    return f"{candidate_root.name}/{relative_name}"


def _write_file(
    archive: zipfile.ZipFile,
    source: Path,
    archive_name: str,
) -> None:
    metadata = source.stat()
    info = zipfile.ZipInfo(archive_name, date_time=FIXED_ZIP_TIMESTAMP)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.create_system = 3
    info.external_attr = (stat.S_IFREG | 0o644) << 16
    info.file_size = metadata.st_size
    info._compresslevel = 6
    with source.open("rb") as source_stream, archive.open(
        info, mode="w", force_zip64=True
    ) as destination_stream:
        shutil.copyfileobj(
            source_stream,
            destination_stream,
            length=COPY_BUFFER_BYTES,
        )


def _read_control_entry(
    archive: zipfile.ZipFile,
    info: zipfile.ZipInfo,
) -> bytes:
    if info.file_size > MAX_CONTROL_FILE_BYTES:
        raise ArchiveValidationError(f"archive control file is too large: {info.filename}")
    with archive.open(info, mode="r") as source:
        return source.read(MAX_CONTROL_FILE_BYTES + 1)


def _sha256_archive_entry(archive: zipfile.ZipFile, info: zipfile.ZipInfo) -> str:
    digest = hashlib.sha256()
    with archive.open(info, mode="r") as source:
        while chunk := source.read(COPY_BUFFER_BYTES):
            digest.update(chunk)
    # Reading every entry to EOF makes zipfile verify its CRC before this returns.
    return digest.hexdigest()


def _has_zip64_extra(info: zipfile.ZipInfo) -> bool:
    extra = info.extra
    offset = 0
    while offset + 4 <= len(extra):
        header_id = int.from_bytes(extra[offset : offset + 2], "little")
        payload_length = int.from_bytes(extra[offset + 2 : offset + 4], "little")
        offset += 4
        if offset + payload_length > len(extra):
            return False
        if header_id == 0x0001:
            return True
        offset += payload_length
    return False


def verify_archive(candidate_root: Path, archive_path: Path) -> None:
    candidate_root = _resolve_candidate_root(candidate_root)
    files = _collect_candidate_files(candidate_root)
    sums = _validate_candidate_metadata(files)
    expected_names = [_zip_name(candidate_root, name) for name in files]

    with zipfile.ZipFile(archive_path, mode="r", allowZip64=True) as archive:
        infos = archive.infolist()
        names = [info.filename for info in infos]
        if len(names) != len(set(names)):
            raise ArchiveValidationError("release archive contains duplicate entries")
        if names != expected_names:
            missing = sorted(set(expected_names) - set(names))
            extra = sorted(set(names) - set(expected_names))
            raise ArchiveValidationError(
                "release archive file set does not match the candidate; "
                f"missing={missing[:5]} extra={extra[:5]}"
            )

        info_by_relative: dict[str, zipfile.ZipInfo] = {}
        for info in infos:
            archive_path_value = PurePosixPath(info.filename)
            if archive_path_value.is_absolute() or "\\" in info.filename:
                raise ArchiveValidationError(
                    f"release archive contains an unsafe path: {info.filename}"
                )
            parts = archive_path_value.parts
            if not parts or parts[0] != candidate_root.name:
                raise ArchiveValidationError(
                    "release archive has an unexpected top-level directory"
                )
            relative = PurePosixPath(*parts[1:])
            _validate_relative_path(relative)
            if info.is_dir():
                raise ArchiveValidationError(
                    f"release archive contains an unexpected directory entry: {info.filename}"
                )
            if info.compress_type != zipfile.ZIP_DEFLATED:
                raise ArchiveValidationError(
                    f"release archive entry is not Deflate-compressed: {info.filename}"
                )
            relative_name = relative.as_posix()
            source_size = files[relative_name].stat().st_size
            if info.file_size != source_size:
                raise ArchiveValidationError(
                    f"release archive size mismatch: {relative_name}"
                )
            if source_size > zipfile.ZIP64_LIMIT and (
                info.extract_version < 45 or not _has_zip64_extra(info)
            ):
                raise ArchiveValidationError(
                    f"large release entry is not encoded with Zip64: {relative_name}"
                )
            info_by_relative[relative_name] = info

        archive_sums_raw = _read_control_entry(
            archive, info_by_relative["SHA256SUMS.txt"]
        )
        if archive_sums_raw != files["SHA256SUMS.txt"].read_bytes():
            raise ArchiveValidationError(
                "archived SHA256SUMS.txt differs from the verified candidate"
            )
        archive_sums = _parse_sha256_sums(archive_sums_raw)
        if archive_sums != sums:
            raise ArchiveValidationError("archived SHA256SUMS.txt changed during publication")

        _validate_release_manifest(
            _read_control_entry(
                archive, info_by_relative["yichen-release-manifest.json"]
            )
        )
        _validate_model_manifest(
            _read_control_entry(
                archive, info_by_relative["yichen-model-assets-manifest.json"]
            )
        )
        for relative_name, expected_digest in sums.items():
            actual_digest = _sha256_archive_entry(
                archive, info_by_relative[relative_name]
            )
            if actual_digest != expected_digest:
                raise ArchiveValidationError(
                    f"release archive SHA-256 mismatch: {relative_name}"
                )


def create_verified_archive(candidate_root: Path, archive_path: Path) -> None:
    candidate_root = _resolve_candidate_root(candidate_root)
    archive_path = archive_path.resolve(strict=False)
    if not candidate_root.is_dir():
        raise ArchiveValidationError("release candidate root is not a directory")
    if candidate_root in archive_path.parents:
        raise ArchiveValidationError("release archive cannot be inside the candidate")
    if archive_path.exists():
        raise ArchiveValidationError("temporary release archive already exists")
    if not archive_path.parent.is_dir() or _is_reparse_point(archive_path.parent):
        raise ArchiveValidationError(
            "temporary release archive parent is unavailable or linked"
        )

    files = _collect_candidate_files(candidate_root)
    _validate_candidate_metadata(files, require_current_owner_contract=True)
    with zipfile.ZipFile(
        archive_path,
        mode="x",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=6,
        allowZip64=True,
        strict_timestamps=True,
    ) as archive:
        for relative_name, source in files.items():
            _write_file(archive, source, _zip_name(candidate_root, relative_name))

    current_files = _collect_candidate_files(candidate_root)
    if list(current_files) != list(files):
        raise ArchiveValidationError("release candidate changed during archive creation")
    verify_archive(candidate_root, archive_path)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(COPY_BUFFER_BYTES):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Create and fully verify a deterministic Zip64 release archive."
    )
    parser.add_argument("--candidate-root", type=Path, required=True)
    parser.add_argument("--archive-path", type=Path, required=True)
    arguments = parser.parse_args()

    try:
        create_verified_archive(arguments.candidate_root, arguments.archive_path)
    except (ArchiveValidationError, OSError, ValueError, zipfile.BadZipFile) as error:
        print(f"release archive publication failed: {error}", file=sys.stderr)
        return 1

    print(
        json.dumps(
            {
                "archive_path": str(arguments.archive_path.resolve()),
                "archive_sha256": _sha256_file(arguments.archive_path),
            },
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
