"""One host-owned native dual-weight import, with bounded byte uploads."""
from __future__ import annotations

import base64
import binascii
from dataclasses import dataclass, field
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import threading
import time
from typing import Any, Mapping
from uuid import uuid4
import wave

from core.llm_core.local_deploy.sovits_contract import (
    MAX_WEIGHT_BYTES, SovitsPaths, contained_file, read_package, scan_voices,
)
from core.llm_core.local_deploy.sovits_runtime import select_import_environment
from .local_model_management import LocalModelManagementError, MAX_REFERENCE_BYTES


CHUNK_BYTES = 1024 * 1024
TASK_TIMEOUT = 1800
UPLOAD_TIMEOUT = 1800
TERMINAL = {"succeeded", "failed", "cancelled"}
PHASES = {"upload", "checking_weights", "publishing", "selecting_voice"}
VALIDATION_THREADS = 4
WORKER = Path(__file__).with_name("sovits_importer_worker.py")
UPLOAD_NAMES = {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth", "reference": "reference.wav"}


def _error(code, message):
    return LocalModelManagementError("model." + code, message)


def _plain(path: Path):
    info = path.lstat()
    if path.is_symlink() or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise _error("import_path_invalid", "The managed preparation directory must not contain links.")
    return path


def _python(root: Path):
    relative = "python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3"
    cursor = root
    _plain(root.parent)
    _plain(cursor)
    if not cursor.is_dir():
        raise _error("import_path_invalid", "The managed runtime must be a plain directory.")
    for part in PurePosixPath(relative).parts:
        cursor /= part
        _plain(cursor)
    if not cursor.is_file():
        raise _error("import_path_invalid", "The managed runtime executable must be a plain file.")
    return cursor


def _file_specs(kind: str, values):
    if kind != "native_pair" or not isinstance(values, list):
        raise _error("import_request_invalid", "Choose GPT.ckpt and SoVITS.pth; conversion and ONNX packages are not supported.")
    expected = {"gpt", "sovits", "reference"}
    result = {}
    for value in values:
        if not isinstance(value, dict) or set(value) != {"slot", "file_name", "size_bytes"}:
            raise _error("import_request_invalid", "The selected files are invalid.")
        slot, name, size = value["slot"], value["file_name"], value["size_bytes"]
        if not isinstance(slot, str):
            raise _error("import_file_invalid", "The selected file slot is invalid.")
        extension = {"gpt": ".ckpt", "sovits": ".pth", "reference": ".wav"}.get(slot, "")
        bound = MAX_REFERENCE_BYTES if slot == "reference" else MAX_WEIGHT_BYTES
        if (slot not in expected or slot in result or not isinstance(name, str) or not 1 <= len(name) <= 256
                or any(character in name for character in "/\\:") or any(ord(character) < 32 for character in name)
                or not name.lower().endswith(extension) or type(size) is not int or not 1 <= size <= bound):
            raise _error("import_file_invalid", "Select complete supported files within the displayed size limit.")
        result[slot] = {**value, "received_bytes": 0}
    if not {"gpt", "sovits"} <= set(result):
        raise _error("weights_required", "Select both the GPT checkpoint and the SoVITS weight file.")
    return result


def _wav(path: Path):
    try:
        if not 44 <= path.stat().st_size <= MAX_REFERENCE_BYTES:
            raise ValueError()
        with wave.open(str(path), "rb") as source:
            frames, channels, width, rate = source.getnframes(), source.getnchannels(), source.getsampwidth(), source.getframerate()
            if (source.getcomptype() != "NONE" or frames <= 0 or not 1 <= channels <= 2 or width not in {1, 2, 4}
                    or not 8000 <= rate <= 96000 or len(source.readframes(frames)) != frames * channels * width):
                raise ValueError()
    except (OSError, ValueError, EOFError, wave.Error) as error:
        raise _error("reference_format_invalid", "Choose a complete mono/stereo PCM WAV no larger than 8 MiB.") from error


def _package_contract(package: Path):
    try:
        manifest = read_package(package)
    except (ValueError, OSError, TypeError) as error:
        raise _error("package_manifest_invalid", "Both supported native weights are required.") from error
    files = {path.relative_to(package).as_posix() for path in package.rglob("*") if _plain(path).is_file()}
    required = {"voice.json"}
    required.update(manifest["weights"].values())
    if manifest.get("reference"):
        if not manifest["reference"]["text"].strip():
            raise _error("package_manifest_invalid", "The embedded reference needs its matching transcript.")
        reference = contained_file(package, manifest["reference"]["audio"])
        _wav(reference)
        required.add(manifest["reference"]["audio"])
    if required != files:
        raise ValueError("incomplete voice package")
    return manifest


@dataclass
class _Task:
    task_id: str
    kind: str
    directory: Path
    files: dict[str, dict]
    state: str = "uploading"
    error: str | None = None
    voice_id: str | None = None
    touched: float = field(default_factory=time.monotonic)
    cancelled: threading.Event = field(default_factory=threading.Event)
    thread: threading.Thread | None = None
    process: Any = None
    detail: dict | None = None
    phase: str = "upload"
    reference: dict | None = None
    selected: bool = False
    channel_id: str = "gpt_sovits_minimal"

    def view(self):
        return {"task_id": self.task_id, "kind": self.kind, "state": self.state, "error": self.error,
                "voice_id": self.voice_id, "files": [dict(item) for item in self.files.values()],
                "inference_verified": False, "detail": self.detail, "phase": self.phase,
                "selected": self.selected}


class SovitsVoiceImporter:
    """Model-module task owner; view closure does not retire an active preparation."""

    def __init__(self, paths: SovitsPaths, *, activate_voice=None):
        self.paths = paths
        self._activate_voice = activate_voice
        self._lock = threading.RLock()
        self._tasks: dict[str, _Task] = {}

    def _validation_runtime(self):
        root = self.paths.runtime_root
        try:
            environment = select_import_environment(self.paths)
        except FileNotFoundError:
            raise
        except (OSError, ValueError) as error:
            raise _error("inference_runtime_incompatible", "The selected startup validation environment is invalid or incompatible.") from error
        if not environment.managed:
            _python(root)
        if not _plain(root / "minimal").is_dir():
            raise _error("import_path_invalid", "The installed inference runtime is invalid.")
        runner = _plain(root / "minimal/run_inference.py")
        if not runner.is_file():
            raise _error("import_path_invalid", "The installed inference runtime is invalid.")
        metadata = _plain(root / "runtime.json")
        if metadata.stat().st_size > 1024 * 1024:
            raise _error("import_path_invalid", "The installed inference runtime is invalid.")
        manifest = json.loads(metadata.read_text(encoding="utf-8"))
        if not isinstance(manifest, dict) or manifest.get("schema_version") != 2 or manifest.get("backend") != "minimal_native":
            raise _error("inference_runtime_incompatible", "Install the native inference runtime; the former ONNX runtime is not used.")
        return root

    def capabilities(self):
        package = {"available": False, "code": "model.inference_runtime_missing"}
        try:
            self._validation_runtime()
            package = {"available": True, "code": None, "validation_runtime": "inference",
                       "inference_verified": False}
        except FileNotFoundError:
            pass
        except (OSError, ValueError) as error:
            package["code"] = error.code if isinstance(error, LocalModelManagementError) else "model.import_path_invalid"
        return self._capability_payload(package)

    def cached_capabilities(self, dependency_check: dict | None) -> dict:
        if dependency_check is None:
            package = {"available": False, "code": "model.dependency_check_required"}
        elif dependency_check["available"]:
            package = {"available": True, "code": None, "validation_runtime": "inference",
                       "inference_verified": False}
        else:
            package = {"available": False, "code": "model.inference_runtime_missing"}
        return self._capability_payload(package)

    @staticmethod
    def _capability_payload(package: dict) -> dict:
        if os.name != "nt":
            package = {"available": False, "code": "model.import_platform_unsupported"}
        return {"native_pair": package, "chunk_bytes": CHUNK_BYTES, "max_weight_bytes": MAX_WEIGHT_BYTES,
                "max_reference_bytes": MAX_REFERENCE_BYTES}

    def _cleanup(self, task):
        directory = task.directory
        root = self.paths.data_directory("cache") / "imports"
        if directory.parent != root or not re.fullmatch(r"import-[0-9a-f]{32}", directory.name):
            raise _error("import_path_invalid", "The managed preparation directory is invalid.")
        if directory.exists():
            _plain(root)
            _plain(directory)
            for path in directory.rglob("*"):
                _plain(path)
            shutil.rmtree(directory)

    def _reap(self):
        for task in self._tasks.values():
            if task.state == "uploading" and time.monotonic() - task.touched > UPLOAD_TIMEOUT:
                task.state, task.error = "failed", "model.upload_expired"
                self._finish_cleanup(task)
            elif task.state == "stopping" and task.process is not None and task.process.poll() is not None and not task.thread.is_alive():
                task.process = None
                task.state, task.error = "cancelled", "model.prepare_cancelled"
                self._finish_cleanup(task)
        terminal = [task_id for task_id, task in self._tasks.items() if task.state in TERMINAL]
        for task_id in terminal[:-8]:
            del self._tasks[task_id]

    def status(self):
        with self._lock:
            self._reap()
            for task in self._tasks.values():
                if task.state in {"preparing", "stopping"}:
                    self._read_progress(task)
            return {"tasks": [task.view() for task in self._tasks.values()], "recovery_required": self._orphaned()}

    def _read_progress(self, task):
        path = task.directory / "progress.json"
        try:
            _plain(task.directory)
            _plain(path)
            if path.stat().st_size <= 256:
                progress = json.loads(path.read_text(encoding="utf-8"))
                if isinstance(progress, dict) and set(progress) == {"phase"} and progress["phase"] in PHASES:
                    task.phase = progress["phase"]
        except (OSError, ValueError, TypeError):
            pass

    def _orphaned(self):
        try:
            root = self.paths.data_directory("cache") / "imports"
            if not root.exists():
                return False
            _plain(root)
            # Never guess a PID or erase a previous host's possible live worker.
            return any(path.name not in self._tasks for path in root.iterdir())
        except (OSError, ValueError):
            return True

    def _finish_cleanup(self, task):
        try:
            self._cleanup(task)
        except (OSError, ValueError):
            task.state, task.error = "stopping", "model.prepare_cleanup_failed"

    def begin(self, payload: Mapping[str, Any]):
        if not isinstance(payload, dict) or not {"kind", "files"} <= set(payload) or set(payload) - {"kind", "files", "reference", "channel_id"}:
            raise _error("import_request_invalid", "Choose GPT.ckpt and SoVITS.pth.")
        kind = payload["kind"]
        specs = _file_specs(kind, payload["files"])
        channel_id = payload.get("channel_id", "gpt_sovits_minimal")
        if not isinstance(channel_id, str) or not 1 <= len(channel_id) <= 128 or any(ord(c) < 32 for c in channel_id):
            raise _error("import_request_invalid", "Choose the native speech channel for this voice.")
        reference = payload.get("reference")
        if "reference" in specs:
            if (not isinstance(reference, dict) or set(reference) != {"text", "language"}
                    or not isinstance(reference["text"], str) or not 1 <= len(reference["text"]) <= 2000 or not reference["text"].strip()
                    or reference["language"] not in {"zh", "en"}):
                raise _error("reference_text_required", "The optional reference needs its matching text and language.")
            reference = {**reference, "text": reference["text"].strip()}
        elif reference is not None:
            raise _error("reference_required", "Choose the matching reference WAV or omit its transcript.")
        with self._lock:
            self._reap()
            if any(task.state not in TERMINAL for task in self._tasks.values()):
                raise _error("prepare_busy", "Finish or cancel the current preparation before starting another.")
            if self._orphaned():
                raise _error("prepare_recovery_required", "An interrupted preparation needs local recovery; its files were not erased and no new worker was started.")
            capability = self.capabilities()[kind]
            if not capability["available"]:
                raise LocalModelManagementError(capability["code"], "The required local runtime is not prepared. No files were uploaded or models downloaded.")
            cache = self.paths.data_directory("cache", create=True)
            required_space = sum(file["size_bytes"] for file in specs.values()) + 128 * 1024 ** 2
            if shutil.disk_usage(cache).free < required_space:
                raise _error("import_space_insufficient", "There is insufficient space for the uploaded files and prepared output.")
            imports = cache / "imports"
            if imports.exists() or imports.is_symlink():
                _plain(imports)
                if not imports.is_dir():
                    raise _error("import_path_invalid", "The managed preparation directory is invalid.")
            imports.mkdir(exist_ok=True)
            task_id = "import-" + uuid4().hex
            directory = imports / task_id
            directory.mkdir()
            task = _Task(task_id, kind, directory, specs, reference=reference, channel_id=channel_id)
            self._tasks[task_id] = task
            return task.view()

    def _task(self, task_id):
        if not isinstance(task_id, str) or task_id not in self._tasks:
            raise _error("prepare_task_missing", "The preparation no longer exists. Select the files again.")
        return self._tasks[task_id]

    def upload(self, payload):
        if not isinstance(payload, dict) or set(payload) != {"task_id", "slot", "offset", "content_base64"}:
            raise _error("upload_request_invalid", "The selected file chunk is invalid.")
        encoded = payload["content_base64"]
        if not isinstance(encoded, str) or not 1 <= len(encoded) <= 4 * ((CHUNK_BYTES + 2) // 3):
            raise _error("upload_size_invalid", "The file chunk exceeds 1 MiB.")
        try:
            content = base64.b64decode(encoded, validate=True)
        except (ValueError, binascii.Error) as error:
            raise _error("upload_content_invalid", "The selected file chunk could not be read.") from error
        if not 1 <= len(content) <= CHUNK_BYTES:
            raise _error("upload_size_invalid", "The file chunk exceeds 1 MiB.")
        with self._lock:
            task = self._task(payload["task_id"])
            slot, offset = payload["slot"], payload["offset"]
            if task.state != "uploading" or not isinstance(slot, str) or slot not in task.files or type(offset) is not int:
                raise _error("upload_state_invalid", "The preparation is not accepting this file chunk.")
            file = task.files[slot]
            if offset != file["received_bytes"] or offset + len(content) > file["size_bytes"]:
                raise _error("upload_offset_invalid", "The file chunk is out of order. Cancel and select the files again.")
            _plain(task.directory)
            target = task.directory / UPLOAD_NAMES[slot]
            if target.exists():
                _plain(target)
                if target.stat().st_size != offset:
                    raise _error("upload_offset_invalid", "The managed file changed. Cancel and select the files again.")
            with target.open("xb" if offset == 0 else "ab") as stream:
                stream.write(content)
                stream.flush()
            file["received_bytes"] += len(content)
            task.touched = time.monotonic()
            return task.view()

    def complete(self, task_id):
        with self._lock:
            task = self._task(task_id)
            if task.state != "uploading" or any(file["received_bytes"] != file["size_bytes"] for file in task.files.values()):
                raise _error("upload_incomplete", "Wait for all selected files to finish uploading.")
            task.state = "preparing"
            task.thread = threading.Thread(target=self._run, args=(task,), name="sovits-voice-prepare", daemon=True)
            task.thread.start()
            return task.view()

    def _run(self, task):
        try:
            with self._lock:
                task.phase = "checking_weights"
            package = task.directory / "package"
            package.mkdir()
            manifest = {"schema_version": 2, "backend": "minimal_native", "model_version": "v2ProPlus",
                        "voice_id": "voice-" + task.task_id.removeprefix("import-"),
                        "display_name": Path(task.files["gpt"]["file_name"]).stem[:128],
                        "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}}
            for slot in task.files:
                source = _plain(task.directory / UPLOAD_NAMES[slot])
                if source.stat().st_size != task.files[slot]["size_bytes"]:
                    raise _error("upload_incomplete", "The uploaded weight file changed.")
                os.rename(source, package / UPLOAD_NAMES[slot])
            if task.reference:
                _wav(package / "reference.wav")
                manifest["reference"] = {"audio": "reference.wav", **task.reference}
            with (package / "voice.json").open("x", encoding="utf-8") as output:
                json.dump(manifest, output, ensure_ascii=False)
            _package_contract(package)
            root = self._validation_runtime()
            environment_binding = select_import_environment(self.paths)
            if task.cancelled.is_set():
                raise _error("prepare_cancelled", "Preparation was cancelled.")
            environment = dict(os.environ)
            for key in tuple(environment):
                if key.startswith(("PYTHON", "TORCH_FORCE_", "YICHEN_SOVITS_ENV_")):
                    environment.pop(key)
            environment.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", CUDA_VISIBLE_DEVICES="-1")
            scratch = task.directory / "scratch"
            scratch.mkdir()
            for key in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
                environment[key] = str(scratch)
            threads = str(VALIDATION_THREADS)
            for key in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS", "NUMEXPR_NUM_THREADS", "VECLIB_MAXIMUM_THREADS"):
                environment[key] = threads
            environment.update(TOKENIZERS_PARALLELISM="false", HF_HOME=str(scratch / "hf"))
            with (task.directory / "prepare.log").open("wb") as log:
                process = subprocess.Popen([str(environment_binding.python_executable), "-I", "-B", "-X", "utf8=1", str(WORKER), "validate", str(root), str(task.directory),
                                            *environment_binding.arguments()],
                                           stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, env=environment,
                                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
                with self._lock:
                    task.process = process
                try:
                    deadline = time.monotonic() + TASK_TIMEOUT
                    while process.poll() is None:
                        if task.cancelled.wait(0.2) or time.monotonic() >= deadline:
                            process.terminate()
                            try:
                                process.wait(timeout=5)
                            except subprocess.TimeoutExpired:
                                process.kill()
                                process.wait(timeout=5)
                            raise _error("prepare_cancelled" if task.cancelled.is_set() else "prepare_timeout", "The preparation was cancelled or timed out.")
                    process.wait()
                finally:
                    with self._lock:
                        if process.poll() is not None:
                            task.process = None
            result_path = task.directory / "result.json"
            if not result_path.is_file() or result_path.stat().st_size > 4096:
                raise _error("prepare_worker_failed", "The local preparation worker failed.")
            result = json.loads(result_path.read_text(encoding="utf-8"))
            if process.returncode != 0 or result.get("ok") is not True:
                code = result.get("code", "model.prepare_failed")
                raise LocalModelManagementError(code if re.fullmatch(r"model\.[a-z_]+", str(code)) else "model.prepare_failed", "The package could not be prepared safely.")
            manifest = _package_contract(task.directory / "package")
            with self._lock:
                if task.cancelled.is_set():
                    raise _error("prepare_cancelled", "Preparation was cancelled.")
                model_root = self.paths.data_directory("models", create=True)
                if any(row["voice_id"] == manifest["voice_id"] for row in scan_voices(self.paths)):
                    raise _error("voice_duplicate", "This voice ID is already installed. The existing package was kept.")
                target = model_root / manifest["voice_id"]
                if target.exists() or target.is_symlink():
                    raise _error("voice_duplicate", "The target voice directory already exists. It was not replaced.")
                if os.name != "nt":
                    raise _error("import_platform_unsupported", "This reviewed import profile requires Windows no-replace directory publication.")
                task.phase = "publishing"
                os.rename(task.directory / "package", target)
                task.voice_id = manifest["voice_id"]
                task.phase = "selecting_voice"
                if self._activate_voice is None:
                    raise _error("selection_unavailable", "The weights were installed, but channel selection is unavailable.")
                self._activate_voice(task.voice_id, task.channel_id)
                task.selected, task.state = True, "succeeded"
        except Exception as error:
            with self._lock:
                task.state = "cancelled" if task.cancelled.is_set() else "failed"
                task.error = error.code if isinstance(error, LocalModelManagementError) else "model.prepare_failed"
        finally:
            with self._lock:
                # An unconfirmed child exit retains ownership and its task directory.
                if task.process is not None and task.process.poll() is None:
                    task.state, task.error = "stopping", "model.prepare_exit_unconfirmed"
                else:
                    self._finish_cleanup(task)

    def _retire(self, task):
        try:
            process = task.process
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
            with self._lock:
                task.process = None
                task.state, task.error = "cancelled", "model.prepare_cancelled"
                self._finish_cleanup(task)
        except (OSError, subprocess.TimeoutExpired):
            with self._lock:
                task.state, task.error = "stopping", "model.prepare_exit_unconfirmed"

    def cancel(self, task_id):
        with self._lock:
            task = self._task(task_id)
            if task.state == "uploading":
                task.cancelled.set()
                task.state = "cancelled"
                self._finish_cleanup(task)
            elif task.state not in TERMINAL:
                task.cancelled.set()
                task.state = "stopping"
                if task.thread is None or not task.thread.is_alive():
                    task.thread = threading.Thread(target=self._retire, args=(task,), name="sovits-prepare-retire", daemon=True)
                    task.thread.start()
            return task.view()

    def stop(self):
        with self._lock:
            tasks = list(self._tasks.values())
        for task in tasks:
            self.cancel(task.task_id)
            if task.thread is not None:
                task.thread.join(timeout=12)
        if any(task.process is not None and task.process.poll() is None for task in tasks):
            raise _error("prepare_exit_unconfirmed", "A preparation child has not confirmed exit.")
