"""Host-owned contracts for the single Minimal native GPT/SoVITS route."""
from __future__ import annotations

import json
import re
import stat
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

DISPLAY_NAME = "GPT-SoVITS Minimal Native Inference"
ADAPTER_ID = "gpt_sovits_minimal"
MODEL_ID = "gpt_sovits_minimal_v2proplus"
MODES = ("cpu_fp32", "gpu_fp32", "gpu_fp16")
MAX_WEIGHT_BYTES = 1024 ** 3
VOICE_SCHEMA_VERSION = 2
SAFE_FAILURES = {
    "runtime_version_mismatch", "unreviewed_runner_version", "cuda_provider_unavailable",
    "native_precision_mismatch", "native_weights_rejected", "native_pair_incompatible",
    "native_state_incomplete", "native_shared_missing", "empty_or_invalid_audio",
    "network_disabled_for_local_inference", "unreviewed_frontend_version",
    "nltk_resources_invalid", "native_runtime_dependency_missing", "cuda_session_fell_back", "external_tensor_escapes_package",
    "custom_operator_domain_rejected", "custom_graph_functions_rejected",
}
# Mirrored in the standalone worker, which cannot import host application code.
WORKER_FAILURE_STAGES = {
    "worker_request", "runtime_validation", "runtime_init", "native_weights", "frontend_setup", "model_load",
    "synthesis", "audio_write", "audio_validation", "worker_response",
}
SAFE_EXCEPTION_TYPES = {
    "AttributeError", "BrokenPipeError", "EOFError", "Error", "FileNotFoundError", "ImportError",
    "IndexError", "JSONDecodeError", "KeyError", "MemoryError", "ModuleNotFoundError", "OSError",
    "OutOfMemoryError", "PermissionError", "RuntimeError", "TimeoutError", "TypeError", "UnicodeDecodeError",
    "UnicodeEncodeError", "ValueError",
}
PACKAGE_FAILURE_CODES = {
    "SOVITS-MODEL-MISSING", "SOVITS-VOICE-DUPLICATE", "SOVITS-MODE-NOT-PREPARED",
    "SOVITS-PACKAGE-INCOMPLETE", "SOVITS-REFERENCE-MISSING", "SOVITS-SHARED-MISSING",
}
SHARED_FILES = (
    "hubert/config.json", "hubert/preprocessor_config.json", "hubert/pytorch_model.bin",
    "bert/config.json", "bert/tokenizer.json", "bert/pytorch_model.bin",
    "sv/pretrained_eres2netv2w24s4ep4.ckpt",
    "g2pw/g2pW.onnx", "g2pw/config.py", "g2pw/bopomofo_to_pinyin_wo_tune_dict.json",
    "g2pw/char_bopomofo_dict.json", "g2pw/MONOPHONIC_CHARS.txt", "g2pw/POLYPHONIC_CHARS.txt",
    "language/lid.176.bin",
)


class SovitsPackageError(ValueError):
    def __init__(self, code: str, message: str, status: str) -> None:
        super().__init__(message)
        self.code, self.status = code, status


def plain(path: Path, *, missing: bool = False) -> Path:
    path = Path(path).absolute()
    for current in reversed((path, *path.parents)):
        if not current.exists() and not current.is_symlink():
            if missing:
                continue
            raise FileNotFoundError(current)
        info = current.lstat()
        if current.is_symlink() or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("managed model paths must not contain links")
        if current != path and not current.is_dir():
            raise ValueError("managed path parent is not a directory")
    return path


@dataclass(frozen=True)
class SovitsPaths:
    data_root: Path
    resource_root: Path
    runtime_binding: Any = None
    model_asset_root: Path | None = None

    def __post_init__(self):
        object.__setattr__(self, "data_root", Path(self.data_root).resolve())
        object.__setattr__(self, "resource_root", Path(self.resource_root).resolve())
        if self.model_asset_root is not None:
            object.__setattr__(self, "model_asset_root", Path(self.model_asset_root).resolve())

    def data_directory(self, kind: str, *, create: bool = False) -> Path:
        if kind not in {"models", "cache"}:
            raise ValueError("unsupported local inference directory")
        path = self.data_root
        for part in (kind, "gpt-sovits-minimal"):
            path /= part
            plain(path, missing=not create or not path.exists())
            if path.exists() and not path.is_dir():
                raise ValueError("local inference directory must be a directory")
            if create:
                path.mkdir(exist_ok=True)
        return path

    @property
    def model_root(self):
        return self.data_directory("models")

    @property
    def runtime_root(self):
        return self.resource_root / "runtime/gpt-sovits-minimal"

    @property
    def framework_bundled_root(self):
        return self.resource_root / "core/llm_core/local_deploy/models/sovits-native"

    @property
    def bundled_root(self):
        if self.model_asset_root is not None:
            return self.model_asset_root / "models/sovits-native"
        return self.framework_bundled_root

    @property
    def shared_root(self):
        return self.bundled_root / "common"

    def reference_root(self, voice: str, *, create: bool = False):
        if not isinstance(voice, str) or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", voice):
            raise ValueError("invalid voice ID")
        root = self.data_directory("models", create=create)
        for part in (".references", voice):
            root /= part
            plain(root, missing=not root.exists())
            if create:
                root.mkdir(exist_ok=True)
        return root


class InferenceOptions(BaseModel):
    model_config = ConfigDict(extra="forbid", allow_inf_nan=False)
    mode: Literal["cpu_fp32", "gpu_fp32", "gpu_fp16"] = "cpu_fp32"
    speed: float = Field(default=1.0, ge=0.5, le=2.0)
    temperature: float = Field(default=1.0, ge=0.1, le=2.0)
    top_k: int = Field(default=5, ge=1, le=100)
    top_p: float = Field(default=1.0, gt=0, le=1)
    pause_length: float = Field(default=0.3, ge=0, le=2)
    text_language: Literal["zh", "en", "auto"] = "zh"
    num_threads: int = Field(default=4, ge=1, le=32)
    idle_unload_seconds: int = Field(default=300, ge=30, le=3600)


class ReferenceOptions(BaseModel):
    model_config = ConfigDict(extra="forbid")
    audio: str = Field(min_length=1, max_length=256)
    text: str = Field(min_length=1, max_length=2000)
    language: Literal["zh", "en"] = "zh"


class ChannelOptions(InferenceOptions):
    # Read old saved settings without making the retired modes executable.
    mode: Literal["cpu_fp32", "gpu_fp32", "gpu_fp16", "cpu_int8_mixed", "cpu_int4"] = "cpu_fp32"
    noise_scale: float | None = Field(default=None, ge=0, le=1)
    voice: str = Field(default="official-base", pattern=r"^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$")
    references: dict[str, ReferenceOptions] = Field(default_factory=dict, max_length=128)

    @model_validator(mode="before")
    @classmethod
    def discard_retired_default(cls, value):
        if isinstance(value, dict) and value.get("noise_scale") == 0.5:
            value = {key: item for key, item in value.items() if key != "noise_scale"}
        return value


def effective_options(channel: Any, request: Any):
    if request.parameters.audio_format not in {None, "wav"}:
        raise ValueError("native audio output must be WAV")
    defaults = {}
    for model in channel.models:
        if model.model_id == request.route.model_id:
            defaults = dict(model.default_parameters)
            break
    provider = defaults.pop("provider_options", {})
    voice = request.parameters.voice or channel.options.get("voice") or defaults.pop("voice", "official-base")
    defaults.pop("voice", None)
    defaults.update(provider)
    defaults.update({k: v for k, v in channel.options.items() if k not in {"voice", "references"}})
    defaults.update(request.parameters.provider_options)
    # The old ONNX setting was never a native infer parameter. Do not silently
    # honor a non-default value or prevent existing default settings from opening.
    if defaults.pop("noise_scale", 0.5) != 0.5:
        raise ValueError("noise_scale is not a configurable Minimal native parameter")
    if request.parameters.temperature is not None:
        defaults["temperature"] = request.parameters.temperature
    if request.parameters.top_p is not None:
        defaults["top_p"] = request.parameters.top_p
    options = InferenceOptions.model_validate(defaults)
    if not isinstance(voice, str) or re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", voice) is None:
        raise ValueError("invalid voice ID")
    return voice, options, channel.options.get("references", {}).get(voice)


def contained_file(root: Path, relative: str) -> Path:
    if not isinstance(relative, str) or not relative or "\\" in relative:
        raise ValueError("package path must be relative")
    candidate = Path(relative)
    if candidate.is_absolute() or ":" in relative or ".." in candidate.parts:
        raise ValueError("package path escapes model directory")
    plain(root)
    target = plain(root / candidate)
    if not target.resolve().is_relative_to(root.resolve()) or not target.is_file():
        raise ValueError("package file is missing or escapes model directory")
    return target


def _voice_manifest(directory: Path, paths=None) -> Path:
    if isinstance(paths, SovitsPaths) and paths.model_asset_root is not None:
        if directory == paths.bundled_root / "official-base":
            return contained_file(paths.framework_bundled_root, "official-base/voice.json")
    return contained_file(directory, "voice.json")


def read_package(directory: Path, *, paths=None):
    path = _voice_manifest(directory, paths)
    if path.stat().st_size > 65536:
        raise ValueError("voice manifest is too large")
    value = json.loads(path.read_text(encoding="utf-8"))
    if (not isinstance(value, dict) or value.get("schema_version") != VOICE_SCHEMA_VERSION
            or value.get("backend") != "minimal_native" or value.get("model_version") != "v2ProPlus"
            or not isinstance(value.get("voice_id"), str)
            or re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", value["voice_id"]) is None):
        raise ValueError("a Minimal native v2ProPlus pair is required; ONNX voice packages are unsupported")
    if set(value.get("weights", {})) != {"gpt", "sovits"}:
        raise ValueError("the voice needs both GPT and SoVITS files")
    for key, suffix in (("gpt", ".ckpt"), ("sovits", ".pth")):
        relative = value["weights"][key]
        if not isinstance(relative, str) or not relative.lower().endswith(suffix):
            raise ValueError("invalid native weight filename")
        target = contained_file(directory, relative)
        if not 1 <= target.stat().st_size <= MAX_WEIGHT_BYTES:
            raise ValueError("native weight size is invalid")
    if value.get("reference") is not None:
        value["reference"] = ReferenceOptions.model_validate(value["reference"]).model_dump()
        if not value["reference"]["text"].strip():
            raise ValueError("reference transcript is empty")
    return value


def _roots(paths):
    return (paths.model_root, paths.bundled_root) if isinstance(paths, SovitsPaths) else (Path(paths),)


def voice_packages(paths, voice):
    matches = []
    for root in _roots(paths):
        if not root.is_dir():
            continue
        plain(root)
        for directory in sorted(root.iterdir()):
            if not directory.is_dir() or directory.name.startswith(".") or directory.name == "common":
                continue
            try:
                manifest = read_package(directory, paths=paths)
            except (ValueError, OSError, TypeError) as error:
                if directory.name == voice:
                    matches.append((directory, error))
                continue
            if manifest["voice_id"] == voice:
                matches.append((directory, manifest))
    return matches


def selected_package(paths, voice):
    matches = voice_packages(paths, voice)
    if not matches:
        raise SovitsPackageError("SOVITS-MODEL-MISSING", "selected native GPT/SoVITS pair is not installed", "model_missing")
    if len(matches) != 1:
        raise SovitsPackageError("SOVITS-VOICE-DUPLICATE", "selected voice has duplicate IDs", "duplicate_id")
    directory, manifest = matches[0]
    if isinstance(manifest, Exception):
        raise SovitsPackageError("SOVITS-PACKAGE-INCOMPLETE", "both supported native weights are required; old ONNX packages are not supported", "needs_preparation") from manifest
    return directory, manifest


def resolve_package(paths, voice, mode, reference=None):
    directory, manifest = selected_package(paths, voice)
    if mode not in MODES:
        raise SovitsPackageError("SOVITS-MODE-NOT-PREPARED", "select a supported native CPU/GPU precision mode", "mode_missing")
    try:
        chosen = reference if reference is not None else manifest.get("reference")
        if chosen is None:
            raise SovitsPackageError("SOVITS-REFERENCE-MISSING", "the native pair needs reference audio and matching text", "reference_missing")
        ref = ReferenceOptions.model_validate(chosen)
        if not ref.text.strip():
            raise SovitsPackageError("SOVITS-REFERENCE-MISSING", "reference transcript is empty", "reference_missing")
        try:
            if reference is not None and ref.audio.startswith("references/") and isinstance(paths, SovitsPaths):
                audio = contained_file(paths.reference_root(voice), ref.audio.removeprefix("references/"))
            else:
                audio = contained_file(directory, ref.audio)
        except (OSError, ValueError) as error:
            raise SovitsPackageError("SOVITS-REFERENCE-MISSING", "the selected reference audio is missing or invalid; select audio and matching text", "reference_missing") from error
        weights = {key: contained_file(directory, name) for key, name in manifest["weights"].items()}
        shared_root = paths.shared_root if isinstance(paths, SovitsPaths) else Path(paths) / "common"
        detached = isinstance(paths, SovitsPaths) and paths.model_asset_root is not None
        try:
            shared = [
                contained_file(
                    paths.framework_bundled_root / "common" if detached and name == "g2pw/config.py" else shared_root,
                    name,
                )
                for name in SHARED_FILES
            ]
        except (OSError, ValueError) as error:
            raise SovitsPackageError("SOVITS-SHARED-MISSING", "required native HuBERT/BERT/SV/text resources are missing", "shared_missing") from error
    except SovitsPackageError:
        raise
    except (OSError, ValueError, TypeError) as error:
        raise SovitsPackageError("SOVITS-PACKAGE-INCOMPLETE", "native weights or reference data are incomplete", "needs_preparation") from error
    files = [_voice_manifest(directory, paths), *weights.values(), audio, *shared]
    return {"voice": voice, "mode": mode, "directory": str(directory), "gpt": str(weights["gpt"]),
            "sovits": str(weights["sovits"]), "shared_root": str(shared_root),
            "reference_audio": str(audio), "reference_text": ref.text, "reference_language": ref.language,
            "detached_models": detached,
            "fingerprint": [(str(p), p.stat().st_size, p.stat().st_mtime_ns) for p in files]}


def scan_voices(paths):
    rows = []
    for root in _roots(paths):
        if not root.is_dir():
            continue
        plain(root)
        for directory in sorted(root.iterdir()):
            if directory.name.startswith(".") or directory.name == "common":
                continue
            # Bundled license notices are metadata, not user voice packages.
            if isinstance(paths, SovitsPaths) and root == paths.bundled_root and directory.name == "licenses":
                continue
            if not directory.is_dir():
                if directory.suffix.lower() in {".ckpt", ".pth"}:
                    rows.append({"voice_id": "", "label": directory.name, "status": "pair_required", "modes": []})
                continue
            try:
                manifest = read_package(directory, paths=paths)
                reference = manifest.get("reference") or {}
                if reference:
                    try:
                        contained_file(directory, reference["audio"])
                    except (OSError, ValueError):
                        reference = {}
                rows.append({"voice_id": manifest["voice_id"], "label": str(manifest.get("display_name") or manifest["voice_id"])[:128],
                    "status": "not_verified", "modes": list(MODES), "weights": {key: Path(name).name for key, name in manifest["weights"].items()},
                    "reference": reference, "reference_status": "embedded" if reference else "required"})
            except (OSError, ValueError, TypeError):
                rows.append({"voice_id": directory.name, "label": directory.name, "status": "needs_preparation", "modes": []})
    for row in rows:
        if row["voice_id"] and sum(other["voice_id"] == row["voice_id"] for other in rows) > 1:
            row["status"] = "duplicate_id"
    return rows
