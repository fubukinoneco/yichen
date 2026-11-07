"""Immutable host-selected Python environments for the SoVITS module only."""
from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re

from .sovits_contract import contained_file, plain


SNAPSHOT_LIMIT = 16 * 1024
_ENV_FIELDS = {"env_id", "family", "lock_sha256", "python_executable", "site_packages", "python_sha256", "supported_program", "packages"}
PACKAGE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")
PACKAGE_VERSION = re.compile(r"[0-9][A-Za-z0-9_.+-]{0,127}")


class SovitsRuntimeError(ValueError):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


def _need(value, code="runtime_snapshot_invalid"):
    if not value:
        raise SovitsRuntimeError(code)


def _object(pairs):
    value = {}
    for key, item in pairs:
        _need(key not in value)
        value[key] = item
    return value


def _json(path, limit):
    path = plain(path)
    _need(path.is_file() and path.stat().st_size <= limit)
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_object)


def _path(value):
    _need(type(value) is str and value and "\0" not in value)
    path = Path(value)
    _need(path.is_absolute() and ".." not in path.parts, "runtime_snapshot_scope_invalid")
    return plain(path)


def _key(path):
    value = str(path).replace("/", "\\")
    if value.upper().startswith("\\\\?\\UNC\\"):
        value = "\\\\" + value[8:]
    elif value.startswith("\\\\?\\"):
        value = value[4:]
    return os.path.normcase(value)


@dataclass(frozen=True)
class SovitsEnvironment:
    python_executable: Path
    site_packages: Path
    torch_version: str
    family: str
    env_id: str | None = None
    base_root: Path | None = None
    packages: tuple[tuple[str, str], ...] = ()
    python_sha256: str | None = None
    base_python_sha256: str | None = None

    @property
    def managed(self):
        return self.env_id is not None

    def arguments(self):
        if not self.managed:
            return []
        return ["--managed-python", str(self.python_executable), "--managed-site-packages", str(self.site_packages),
                "--managed-base-root", str(self.base_root), "--managed-torch-version", self.torch_version]

    def check_executables(self):
        """Recheck the pinned binaries only on an explicit dependency check."""
        executable = plain(self.python_executable)
        _need(executable.is_file(), "runtime_environment_missing")
        if self.managed:
            _need(plain(self.site_packages).is_dir(), "runtime_environment_missing")
            _verify_python(executable, self.python_sha256)
            _verify_python(contained_file(self.base_root, "python.exe"), self.base_python_sha256)


def _verify_python(path, digest):
    info = path.stat()
    _need(path.name == "python.exe" and path.is_file() and info.st_nlink == 1
          and info.st_size <= 64 * 1024 * 1024 and isinstance(digest, str) and re.fullmatch(r"[a-f0-9]{64}", digest))
    _need(hashlib.sha256(path.read_bytes()).hexdigest() == digest, "runtime_snapshot_python_mismatch")


def _package_versions(values, name_key):
    _need(type(values) is list and len(values) <= 256)
    result = []
    for item in values:
        _need(type(item) is dict and set(item) == {name_key, "version"}
              and type(item[name_key]) is str and PACKAGE_NAME.fullmatch(item[name_key])
              and type(item["version"]) is str and PACKAGE_VERSION.fullmatch(item["version"]))
        result.append((item[name_key], item["version"]))
    _need(len({name.lower().replace("_", "-") for name, _ in result}) == len(result))
    return tuple(result)


@dataclass(frozen=True)
class SovitsStartupBinding:
    cpu: SovitsEnvironment | None = None
    gpu: SovitsEnvironment | None = None
    error: str | None = None

    @classmethod
    def read(cls, raw, resource_root):
        if raw is None:
            return cls()
        try:
            _need(type(raw) is str and 0 < len(raw.encode("utf-8")) <= SNAPSHOT_LIMIT)
            value = json.loads(raw, object_pairs_hook=_object)
            _need(type(value) is dict and set(value) == {"schema_version", "installation_root", "program_build_id", "cpu", "gpu"}
                  and type(value["schema_version"]) is int and value["schema_version"] == 1)
            _need(type(value["program_build_id"]) is str and re.fullmatch(r"[a-f0-9]{64}", value["program_build_id"]))
            installation = _path(value["installation_root"])
            _need(installation.is_dir())
            resource = _path(str(resource_root))
            release_root = next((root for root in (resource, *list(resource.parents)[:4])
                                 if (root / "yichen-release-manifest.json").is_file()), None)
            _need(release_root is not None, "runtime_snapshot_program_mismatch")
            release = _json(release_root / "yichen-release-manifest.json", 32 * 1024 * 1024)
            _need(release.get("build_id") == value["program_build_id"], "runtime_snapshot_program_mismatch")
            protocol = (release.get("activation") or {}).get("startup_protocol", 1)
            _need(type(protocol) is int and protocol in (1, 2), "runtime_snapshot_program_mismatch")
            build = value["program_build_id"]
            expected = installation / ".r" / build[:16] if protocol == 2 else installation / "releases" / build
            _need(_key(release_root) in {_key(installation), _key(expected)}, "runtime_snapshot_program_mismatch")
            if value["cpu"] is None and value["gpu"] is None:
                return cls()
            lock_path = contained_file(release_root, "runtime/maintenance/dependencies.json")
            _need(lock_path.stat().st_size <= 2 * 1024 * 1024)
            lock_bytes = lock_path.read_bytes()
            lock_hash = hashlib.sha256(lock_bytes).hexdigest()
            lock = json.loads(lock_bytes, object_pairs_hook=_object)
            _need(type(lock) is dict and lock.get("schema_version") == 1 and lock.get("platform") == "windows-x86_64"
                  and type(lock.get("families")) is list)
            digest = hashlib.sha256(str(installation).lower().encode("utf-8")).hexdigest()
            state_root = installation.parent / ("yc-" + digest[:12])
            owner = _json(state_root / "owner.json", 16 * 1024)
            _need(owner.get("schema_version") == 1 and _key(owner.get("installation_root", "")) == _key(installation),
                  "runtime_snapshot_scope_invalid")
            cpu = cls._environment(value["cpu"], "cpu", state_root, lock, lock_hash)
            gpu = cls._environment(value["gpu"], "shared-gpu", state_root, lock, lock_hash)
            return cls(cpu=cpu, gpu=gpu)
        except (OSError, ValueError, TypeError, KeyError, StopIteration, AttributeError, RecursionError) as error:
            return cls(error=error.code if isinstance(error, SovitsRuntimeError) else "runtime_snapshot_invalid")

    @staticmethod
    def _environment(value, family, state_root, lock, lock_hash):
        if value is None:
            return None
        _need(type(value) is dict and set(value) == _ENV_FIELDS and value["family"] == family)
        _need(type(value["env_id"]) is str and re.fullmatch(r"[A-Za-z0-9_-]{1,128}", value["env_id"]))
        _need(value["lock_sha256"] == lock_hash, "runtime_snapshot_lock_mismatch")
        families = [item for item in lock["families"] if type(item) is dict and item.get("family") == family]
        _need(len(families) == 1)
        selected = families[0]
        _need(selected.get("admission") == "admitted" and selected.get("consumers") == ["sovits"]
              and selected.get("python_abi") == "cp310" and value["supported_program"] == selected.get("supported_program"))
        actual = _package_versions(value["packages"], "distribution")
        expected = [(item["distribution"], item["version"]) for item in selected.get("wheels", [])]
        _need(actual and sorted(actual) == sorted(expected), "runtime_snapshot_lock_mismatch")
        versions = dict(actual)
        torch_version = versions.get("torch")
        _need(torch_version == "2.10.0+cpu" if family == "cpu" else type(torch_version) is str
              and re.fullmatch(r"2\.10\.0\+cu[0-9]+", torch_version), "runtime_snapshot_lock_mismatch")
        _need(versions.get("torchaudio") == torch_version, "runtime_snapshot_lock_mismatch")
        root = plain(state_root / "deps/env" / value["env_id"])
        python = _path(value["python_executable"])
        site = _path(value["site_packages"])
        _need(_key(python) == _key(root / "Scripts/python.exe") and _key(site) == _key(root / "Lib/site-packages")
              and python.is_file() and python.stat().st_nlink == 1 and site.is_dir(), "runtime_snapshot_scope_invalid")
        _verify_python(python, value["python_sha256"])
        _need(_json(root / "ready.json", 256 * 1024) == value, "runtime_snapshot_receipt_mismatch")
        python_lock = selected.get("python")
        _need(type(python_lock) is dict and type(python_lock.get("archive")) is dict
              and type(python_lock["archive"].get("sha256")) is str
              and re.fullmatch(r"[a-f0-9]{64}", python_lock["archive"]["sha256"]))
        base_index = _json(state_root / "deps/py/index" / (python_lock["archive"]["sha256"] + ".json"), 16 * 1024)
        _need(type(base_index) is dict and set(base_index) == {"root_name", "archive_sha256", "python_sha256"}
              and type(base_index["root_name"]) is str and re.fullmatch(r"[A-Za-z0-9_-]{1,128}", base_index["root_name"])
              and base_index["archive_sha256"] == python_lock["archive"]["sha256"]
              and type(base_index["python_sha256"]) is str and re.fullmatch(r"[a-f0-9]{64}", base_index["python_sha256"]),
              "runtime_snapshot_receipt_mismatch")
        base_directory = plain(state_root / "deps/py" / base_index["root_name"])
        base_python = contained_file(base_directory, python_lock.get("executable"))
        _verify_python(base_python, base_index["python_sha256"])
        return SovitsEnvironment(python, site, torch_version, family, value["env_id"], base_python.parent,
                                 actual, value["python_sha256"], base_index["python_sha256"])


def select_environment(paths, mode):
    _need(mode in {"cpu_fp32", "gpu_fp32", "gpu_fp16"}, "runtime_environment_missing")
    binding = paths.runtime_binding
    if binding is not None and binding.error:
        raise SovitsRuntimeError(binding.error)
    if binding is not None and binding.gpu is not None:
        return binding.gpu
    root = paths.runtime_root
    # A program-only release never gets a second, unbound Python from its payload.
    if mode.startswith("gpu_") or os.path.lexists(root / "sovits-source.json"):
        raise SovitsRuntimeError("runtime_environment_missing")
    if binding is not None and binding.cpu is not None:
        return binding.cpu
    python = contained_file(root, "python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3")
    metadata = _json(root / "runtime.json", 1024 * 1024)
    _need(metadata.get("schema_version") == 2 and metadata.get("backend") == "minimal_native"
          and metadata.get("torch_version") == "2.10.0+cpu", "runtime_environment_incompatible")
    contained_file(root, "minimal/run_inference.py")
    return SovitsEnvironment(python, root / "python-runtime/Lib/site-packages", "2.10.0+cpu", "cpu",
                             packages=_package_versions(metadata.get("dependencies", []), "name"))


def select_import_environment(paths):
    return select_environment(paths, "cpu_fp32")
