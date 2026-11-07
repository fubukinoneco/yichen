"""Standard TTS adapter for a separately installed Minimal inference runtime."""
from __future__ import annotations

import json
import os
from pathlib import Path
import queue
import subprocess
import threading
import wave
from uuid import uuid4

from ..contracts import ErrorInfo, MediaAsset, MediaSource, MediaSourceType, Operation
from ..remote_call.base import ProviderAdapter, ProviderError, ProviderResult
from .sovits_contract import (
    ADAPTER_ID, DISPLAY_NAME, MODES, PACKAGE_FAILURE_CODES, SAFE_FAILURES, SovitsPackageError,
    SovitsPaths, contained_file, effective_options, resolve_package, scan_voices,
)
from .sovits_runtime import PACKAGE_NAME, SovitsRuntimeError, select_environment


_CHECK_TIMEOUT_SECONDS = 45
_dependency_check_lock = threading.Lock()
_CHECK_COMPONENTS = {"sovits-program", "nltk-data", "numpy", "torch", "torchaudio", "onnx", "onnxruntime",
                     "transformers", "librosa", "fast-langdetect", "pytorch-lightning", "soundfile", "g2p-en", "jieba-fast", "nltk"}


def runtime_binary_modes(paths):
    """Declared runtime binaries are not a CUDA device or inference probe."""
    if paths is None:
        return None
    if paths.runtime_binding is not None or os.path.lexists(paths.runtime_root / "sovits-source.json"):
        if paths.runtime_binding is not None and paths.runtime_binding.error:
            return []
        modes = []
        for mode in MODES:
            try:
                select_environment(paths, mode)
                modes.append(mode)
            except (OSError, ValueError, TypeError):
                pass
        return modes
    try:
        path = contained_file(paths.runtime_root, "runtime.json")
        if path.stat().st_size > 1024 * 1024:
            return None
        manifest = json.loads(path.read_text(encoding="utf-8"))
        if (type(manifest) is not dict or manifest.get("schema_version") != 2
                or manifest.get("backend") != "minimal_native"):
            return None
        capabilities = manifest.get("capabilities")
        if type(capabilities) is not dict:
            return None
        modes = capabilities.get("binary_modes")
        gpu = capabilities.get("gpu_binary_available")
        if (type(modes) is not list or not 1 <= len(modes) <= len(MODES)
                or any(type(mode) is not str or mode not in MODES for mode in modes)
                or len(set(modes)) != len(modes) or type(gpu) is not bool
                or gpu != any(mode.startswith("gpu_") for mode in modes)):
            return None
        return list(modes)
    except (OSError, ValueError, TypeError):
        return None


def _worker_command(python, runtime_root, environment, extra=()):
    return [str(python), "-I", "-B", "-X", "utf8=1", str(Path(__file__).with_name("sovits_worker.py")), str(runtime_root),
            *extra, *(environment.arguments() if environment is not None else [])]


def _worker_environment(runtime_root, cache_root, mode):
    inherited = {"PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "LANG"}
    env = {k: v for k, v in os.environ.items() if k.upper() in inherited}
    env.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", HF_DATASETS_OFFLINE="1", PYTHONUTF8="1")
    if mode == "cpu_fp32":
        # The reviewed runner also checks CUDA during CPU warmup.
        env["CUDA_VISIBLE_DEVICES"] = "-1"
    for name in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HF_HOME", "TORCH_HOME", "XDG_CACHE_HOME", "NUMBA_CACHE_DIR", "MPLCONFIGDIR"):
        env[name] = str(cache_root)
    env["TORCHINDUCTOR_CACHE_DIR"] = str(cache_root / "torch-inductor")
    env["NLTK_DATA"] = str(runtime_root / "nltk_data")
    return env


def check_runtime_dependencies(paths):
    """Explicit, bounded dependency probe. Never load a voice or initialize GPU inference."""
    if not _dependency_check_lock.acquire(blocking=False):
        raise SovitsRuntimeError("runtime_probe_busy")
    try:
        return _check_runtime_dependencies(paths)
    finally:
        _dependency_check_lock.release()


def _dependency_failure(code, missing):
    return {"available": False, "modes": [], "missing": list(missing), "code": code}


def _check_runtime_dependencies(paths):
    if paths is None:
        return _dependency_failure("runtime_environment_missing", ["sovits-environment"])
    try:
        environment = select_environment(paths, "cpu_fp32")
        environment.check_executables()
    except (FileNotFoundError, SovitsRuntimeError) as error:
        missing = isinstance(error, FileNotFoundError) or error.code == "runtime_environment_missing"
        return _dependency_failure("runtime_environment_missing" if missing else "runtime_environment_invalid", ["sovits-environment"])
    except ValueError:
        return _dependency_failure("runtime_environment_invalid", ["sovits-environment"])
    except OSError:
        raise SovitsRuntimeError("runtime_probe_failed") from None
    try:
        cache = paths.data_directory("cache", create=True)
        command = _worker_command(environment.python_executable, paths.runtime_root, environment,
                                  ("--check-dependencies", json.dumps(environment.packages, separators=(",", ":"))))
        result = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                timeout=_CHECK_TIMEOUT_SECONDS, env=_worker_environment(paths.runtime_root, cache, "cpu_fp32"),
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if not 0 < len(result.stdout) <= 65536:
            raise ValueError("invalid probe receipt")
        receipt = json.loads(result.stdout)
        if type(receipt) is not dict or set(receipt) != {"ok", "error", "missing"}:
            raise ValueError("invalid probe receipt")
        missing = receipt["missing"]
        if result.returncode == 0 and receipt == {"ok": True, "error": None, "missing": []} and receipt["ok"] is True:
            modes = list(MODES) if environment.family == "shared-gpu" else ["cpu_fp32"]
            return {"available": True, "modes": modes, "missing": [], "code": None}
        expected = {name for name, _ in environment.packages} | _CHECK_COMPONENTS
        if ((result.returncode, receipt["error"]) in {(12, "runtime_dependency_missing"), (13, "runtime_program_invalid")}
                and receipt["ok"] is False and type(missing) is list and 0 < len(missing) <= 256
                and all(isinstance(name, str) and PACKAGE_NAME.fullmatch(name) and name in expected for name in missing)
                and len(set(missing)) == len(missing)):
            return _dependency_failure(receipt["error"], missing)
        raise ValueError("invalid probe receipt")
    except subprocess.TimeoutExpired:
        raise SovitsRuntimeError("runtime_probe_timeout") from None
    except (OSError, ValueError, TypeError, subprocess.SubprocessError):
        raise SovitsRuntimeError("runtime_probe_failed") from None


class SovitsProcess:
    def __init__(self, runtime_root: Path, cache_root: Path, *, diagnostic_path: Path | None = None, environment=None, mode="cpu_fp32"):
        python = (environment.python_executable if environment is not None else
                  runtime_root / ("python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3"))
        if not python.is_file() or not (runtime_root / "minimal/run_inference.py").is_file():
            raise FileNotFoundError("isolated inference runtime is not installed")
        env = _worker_environment(runtime_root, cache_root, mode)
        self.diagnostic_path = diagnostic_path
        self._diagnostics = None
        if diagnostic_path is not None:
            if (":" in diagnostic_path.name or diagnostic_path.parent.resolve() != cache_root.resolve()
                    or diagnostic_path.exists() or diagnostic_path.is_symlink()):
                raise ValueError("worker diagnostics must be a new file in the host-owned cache")
            self._diagnostics = diagnostic_path.open("x", encoding="utf-8")
        try:
            # Isolated mode ignores PYTHONUTF8; frozen text resources require UTF-8.
            self.process = subprocess.Popen(_worker_command(python, runtime_root, environment),
                                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self._diagnostics or subprocess.DEVNULL,
                                            text=True, encoding="utf-8", env=env,
                                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        except Exception:
            if self._diagnostics is not None:
                self._diagnostics.close()
            raise
        self.responses: queue.Queue = queue.Queue(maxsize=1)
        self.reader = threading.Thread(target=self._read, daemon=True, name="sovits-response")
        self.reader.start()

    @property
    def alive(self):
        return self.process.poll() is None

    def _read(self):
        try:
            while True:
                line = self.process.stdout.readline(65537)
                if not line or len(line) > 65536:
                    self.responses.put_nowait({"ok": False, "error": "worker_exited"})
                    return
                self.responses.put_nowait(json.loads(line))
        except (ValueError, OSError, queue.Full):
            try:
                self.responses.put_nowait({"ok": False, "error": "worker_protocol"})
            except queue.Full:
                pass

    def infer(self, payload, timeout=180):
        self.process.stdin.write(json.dumps(payload, ensure_ascii=True) + "\n")
        self.process.stdin.flush()
        return self.responses.get(timeout=timeout)

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
        try:
            self.process.wait(timeout=5)
        finally:
            self.process.stdin.close()
            self.reader.join(timeout=2)
            self.process.stdout.close()
            if self._diagnostics is not None:
                self._diagnostics.close()


class GPTSoVITSMinimalAdapter(ProviderAdapter):
    provider_id = ADAPTER_ID

    def __init__(self, channel, runtime, artifacts, *, paths: SovitsPaths | None = None,
                 diagnostic_path: Path | None = None):
        super().__init__(channel, runtime, artifacts)
        self.paths = paths
        self._diagnostic_path = diagnostic_path
        self._lock = threading.RLock()
        self._busy = threading.Lock()
        self._worker = None
        self._key = None
        self._receipt = None
        self._timer = None
        self._idle_generation = 0
        self._closed_generation = 0
        self._last_error = None
        self._launch_mode = None

    def _create_worker(self):
        if self.paths is None:
            raise ValueError("host local inference roots are not configured")
        cache = self.paths.data_directory("cache", create=True)
        mode = self._launch_mode or self.channel.options.get("mode", "cpu_fp32")
        environment = select_environment(self.paths, mode)
        if self._diagnostic_path is None:
            return SovitsProcess(self.paths.runtime_root, cache, environment=environment, mode=mode)
        return SovitsProcess(self.paths.runtime_root, cache, diagnostic_path=self._diagnostic_path, environment=environment, mode=mode)

    def _runtime_installed(self):
        if self.paths is None:
            return False
        if not (self.paths.runtime_root / "minimal/run_inference.py").is_file():
            return False
        for mode in ("cpu_fp32", "gpu_fp32"):
            try:
                select_environment(self.paths, mode)
                return True
            except (OSError, ValueError, TypeError):
                pass
        return False

    def _runtime_binary_modes(self):
        return runtime_binary_modes(self.paths)

    def health(self, *, check_runtime=True):
        with self._lock:
            voice = self.channel.options.get("voice", "official-base")
            mode = self.channel.options.get("mode", "cpu_fp32")
            runtime_modes = self._runtime_binary_modes() if check_runtime else None
            status = "not_verified"
            voices = []
            preflight_error = None
            try:
                if self.paths is None:
                    raise ValueError("host local inference roots are not configured")
                root = self.paths
                voices = scan_voices(root)
                package = resolve_package(root, voice, mode, self.channel.options.get("references", {}).get(voice))
                current_key = json.dumps([package, mode, self.channel.options.get("num_threads", 4)], sort_keys=True)
            except SovitsPackageError as exc:
                status = exc.status
                preflight_error = {"code": exc.code, "message": str(exc)}
                current_key = None
            except (ValueError, OSError, TypeError):
                status = "needs_preparation" if self.paths is not None else "runtime_missing"
                preflight_error = {"code": "SOVITS-CONFIG", "message": "host inference roots or channel parameters are unavailable"}
                current_key = None
            if check_runtime and not self._runtime_installed():
                status = "runtime_missing"
                if self.paths is not None and self.paths.runtime_binding is not None and self.paths.runtime_binding.error:
                    preflight_error = {"code": "SOVITS-RUNTIME-INCOMPLETE", "message": self.paths.runtime_binding.error}
            elif status == "not_verified" and runtime_modes is not None and mode not in runtime_modes:
                status = "mode_missing"
                preflight_error = {"code": "SOVITS-CONFIG", "message": "selected precision is not provided by the installed native runtime"}
            elif status == "not_verified" and self._key == current_key and self._receipt and self._receipt.get("voice") == voice and self._receipt.get("effective_mode") == mode and self._worker is not None and self._worker.alive:
                status = "ready"
            if status in {"not_verified", "ready"} and self._last_error and self._last_error not in PACKAGE_FAILURE_CODES:
                status = "error"
            return {"provider_id": self.provider_id, "channel_id": self.channel.channel_id, "display_name": DISPLAY_NAME,
                    "status": status, "voice": voice, "mode": mode, "inference_running": self._busy.locked(),
                    "verified_inference": status == "ready", "last_error": self._last_error,
                    "preflight_error": preflight_error, "effective": self._receipt, "voices": voices,
                    "runtime_binary_modes": runtime_modes}

    def execute(self, request, progress=None, resume_state=None):
        del progress, resume_state
        if request.operation != Operation.TEXT_TO_SPEECH:
            raise self._error("SOVITS-OPERATION", "only text_to_speech is supported")
        text = (request.input.text or "").strip()
        if not text or len(text) > 4000:
            raise self._error("SOVITS-INPUT", "TTS text must contain 1 to 4000 characters")
        if not self._busy.acquire(blocking=False):
            raise self._error("SOVITS-BUSY", "previous inference is still running", True)
        target = self.artifacts.artifact_dir / ("speech-" + uuid4().hex + ".wav")
        try:
            try:
                voice, options, reference = effective_options(self.channel, request)
                if self.paths is None:
                    raise ValueError("host local inference roots are not configured")
                package = resolve_package(self.paths, voice, options.mode, reference)
            except SovitsPackageError as exc:
                raise self._error(exc.code, str(exc)) from exc
            except (ValueError, OSError, TypeError) as exc:
                raise self._error("SOVITS-CONFIG", "selected voice, precision or parameters are unavailable") from exc
            if not self._runtime_installed():
                if self.paths.runtime_binding is not None and self.paths.runtime_binding.error:
                    raise self._error("SOVITS-RUNTIME-INCOMPLETE", self.paths.runtime_binding.error)
                raise self._error("SOVITS-RUNTIME-MISSING", "the separate SoVITS inference runtime is not installed")
            runtime_modes = self._runtime_binary_modes()
            if runtime_modes is not None and options.mode not in runtime_modes:
                raise self._error("SOVITS-CONFIG", "selected precision is not provided by the installed native runtime; choose a declared mode or install the matching runtime")
            key = json.dumps([package, options.mode, options.num_threads], sort_keys=True)
            with self._lock:
                self._cancel_timer()
                if self._key != key:
                    self._retire()
                if self._worker is None:
                    self._launch_mode = options.mode
                    self._worker = self._create_worker()
                    self._key = key
                worker = self._worker
                generation = self._closed_generation
            effective = options.model_dump()
            receipt = worker.infer({"text": text, "package": package, "options": effective, "output_path": str(target)})
            with self._lock:
                if generation != self._closed_generation:
                    raise self._error("SOVITS-CANCELLED", "inference was cancelled")
                if not receipt.get("ok"):
                    reason = receipt.get("error")
                    if reason not in SAFE_FAILURES:
                        reason = "runtime_or_model_failure"
                    if reason in {"native_runtime_dependency_missing", "runtime_version_mismatch", "unreviewed_runner_version", "unreviewed_frontend_version", "nltk_resources_invalid"}:
                        raise self._error("SOVITS-RUNTIME-INCOMPLETE", "the separate native runtime is incomplete or incompatible: " + reason)
                    if reason == "cuda_provider_unavailable":
                        raise self._error("SOVITS-CONFIG", "selected GPU mode requires an available CUDA runtime and device: cuda_provider_unavailable")
                    raise self._error("SOVITS-INFERENCE", "local inference unavailable: " + reason)
                if not receipt.get("ok") or receipt.get("effective_options") != effective or receipt.get("voice") != voice or receipt.get("effective_mode") != options.mode:
                    raise self._error("SOVITS-INFERENCE", "inference failed or effective configuration did not match")
                with wave.open(str(target), "rb") as wav:
                    frames, rate = wav.getnframes(), wav.getframerate()
                    if wav.getnchannels() != 1 or wav.getsampwidth() != 2 or not 8000 <= rate <= 96000 or not 0 < frames <= rate * 600:
                        raise ValueError("invalid generated WAV")
                self._receipt = receipt
                self._last_error = None
                self._timer = threading.Timer(options.idle_unload_seconds, self._idle_close, args=(self._idle_generation,))
                self._timer.daemon = True
                self._timer.start()
            data = {"model": request.route.model_id, "voice": voice, "sample_rate": rate, "effective_mode": options.mode}
            return ProviderResult(data=data, artifacts=[MediaAsset(media_type="audio", filename=target.name,
                sources=[MediaSource(kind=MediaSourceType.LOCAL_PATH, value=str(target), mime_type="audio/wav", temporary=True)], metadata=data)])
        except Exception as exc:
            target.unlink(missing_ok=True)
            self.close()
            if isinstance(exc, ProviderError):
                self._last_error = exc.error.code
                raise
            code = "SOVITS-RUNTIME-MISSING" if isinstance(exc, FileNotFoundError) else "SOVITS-TIMEOUT" if isinstance(exc, queue.Empty) else "SOVITS-INFERENCE"
            self._last_error = code
            raise self._error(code, "isolated TTS inference is unavailable", True) from exc
        finally:
            self._busy.release()

    def _cancel_timer(self):
        self._idle_generation += 1
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None

    def _idle_close(self, generation):
        with self._lock:
            if generation == self._idle_generation and not self._busy.locked():
                self._retire()

    def _retire(self):
        self._cancel_timer()
        worker, self._worker = self._worker, None
        self._key = None
        self._receipt = None
        self._closed_generation += 1
        if worker is not None:
            worker.close()

    def close(self):
        with self._lock:
            self._retire()

    def reconnect(self):
        self.close()

    @staticmethod
    def _error(code, message, retryable=False):
        return ProviderError(ErrorInfo(code=code, module="LOCAL_SOVITS", message=message, retryable=retryable))
