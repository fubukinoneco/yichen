"""Fixed packaged JSON worker. User code is trusted process.control code, not a sandbox."""
from __future__ import annotations

import ast
import contextlib
import hashlib
import importlib
import importlib.machinery
import importlib.util
import json
import keyword
import os
import re
import stat
import sys
from pathlib import Path
from typing import Any


SCRIPT_WORKER_SWITCH = "--managed-script-worker"
WINDOWS_OPERATION_SWITCH = "--windows-operation"
WORKER_PROTOCOL = "beichen.managed-script.v2"
RUNTIME_PROFILE = "python_run_json_v1"
RUNTIME_OWNER_ID = "beichen.managed-script.python_run_json_v1"
MAX_INPUT_BYTES = 1024 * 1024
MAX_SOURCE_BYTES = 512 * 1024
MAX_SOURCE_FILES = 128
MAX_ARGUMENT_BYTES = 128 * 1024
MAX_RESULT_BYTES = 256 * 1024

# These are runtime contents, not a permission list. The release spec carries
# them explicitly; inventory still imports each to prove its actual availability.
BUNDLED_IMPORTS = (
    "array", "ast", "asyncio", "base64", "binascii", "bisect", "builtins",
    "calendar", "cmath", "collections", "collections.abc", "concurrent.futures", "contextlib",
    "copy", "csv", "dataclasses", "datetime", "decimal", "enum", "fnmatch",
    "fractions", "functools", "gzip", "hashlib", "heapq", "hmac", "html",
    "http.client", "importlib", "importlib.machinery", "importlib.util",
    "inspect", "io", "itertools", "json", "keyword", "math", "operator",
    "os", "pathlib", "random", "re", "shutil", "socket", "statistics",
    "string", "struct", "subprocess", "sys", "tempfile", "textwrap",
    "threading", "time", "types", "typing", "unicodedata", "urllib", "urllib.parse",
    "urllib.request", "uuid", "xml", "xml.etree.ElementTree", "zipfile", "zlib",
)


def _isolated_runtime_paths() -> None:
    if getattr(sys, "frozen", False):
        roots = [Path(sys._MEIPASS).resolve()]
    else:
        library = Path(json.__file__).resolve().parent.parent
        roots = [library, Path(sys.base_prefix).resolve() / "DLLs"]
    retained = []
    for value in sys.path:
        if not value:
            continue
        path = Path(value).resolve()
        if any(part.casefold() in {"site-packages", "dist-packages"} for part in path.parts):
            continue
        if any(path == root or root in path.parents for root in roots):
            retained.append(value)
    sys.path[:] = retained
    if not getattr(sys, "frozen", False):
        sys.meta_path[:] = [
            finder for finder in sys.meta_path
            if finder in {
                importlib.machinery.BuiltinImporter,
                importlib.machinery.FrozenImporter,
                importlib.machinery.PathFinder,
            }
        ]


def runtime_inventory() -> dict[str, Any]:
    _isolated_runtime_paths()
    modules: dict[str, dict[str, Any]] = {}
    version = ".".join(map(str, sys.version_info[:3]))
    for name in BUNDLED_IMPORTS:
        try:
            importlib.import_module(name)
        except (ImportError, OSError) as exc:
            modules[name] = {"available": False, "reason": type(exc).__name__}
        else:
            modules[name] = {"available": True, "version": version}
    return {
        "protocol": WORKER_PROTOCOL, "runtime_profile": RUNTIME_PROFILE,
        "owner_id": RUNTIME_OWNER_ID, "python_version": version,
        "deployment": "packaged" if getattr(sys, "frozen", False) else "source_test_only",
        "modules": modules,
    }


def _json_bytes(value: Any) -> bytes:
    return json.dumps(value, ensure_ascii=False, allow_nan=False,
                      separators=(",", ":"), sort_keys=True).encode("utf-8")


def _json_object(value: Any, limit: int) -> dict[str, Any]:
    if not isinstance(value, dict) or len(_json_bytes(value)) > limit:
        raise ValueError("JSON object exceeds its runtime contract")
    pending: list[tuple[Any, int]] = [(value, 0)]
    count = 0
    while pending:
        item, depth = pending.pop()
        count += 1
        if depth > 32 or count > 32768:
            raise ValueError("JSON object exceeds its structural budget")
        if isinstance(item, dict):
            if any(not isinstance(key, str) for key in item):
                raise ValueError("JSON object keys must be strings")
            pending.extend((child, depth + 1) for child in item.values())
        elif isinstance(item, list):
            pending.extend((child, depth + 1) for child in item)
        elif not isinstance(item, (str, int, float, bool, type(None))):
            raise ValueError("JSON object contains a non-JSON value")
    return value


def script_execution_pin(sources: dict[str, bytes], material_path: str, entrypoint: str) -> dict[str, Any]:
    members = [{"path": path, "sha256": hashlib.sha256(data).hexdigest()}
               for path, data in sorted(sources.items())]
    tree_hash = hashlib.sha256(_json_bytes(members)).hexdigest()
    if len(sources) == 1 and entrypoint == "run":
        semantics, digest = "single_source_run_sha256_v1", members[0]["sha256"]
    else:
        semantics = "declared_python_tree_callable_v1"
        digest = hashlib.sha256(_json_bytes({"pin_semantics": semantics,
            "material_path": material_path, "entrypoint": entrypoint, "source_members": members})).hexdigest()
    return {"pin_semantics": semantics, "definition_hash": digest,
            "source_tree_sha256": tree_hash, "source_members": members}


def declared_source_layout(
    sources: dict[str, bytes], material_path: str, entrypoint: str,
) -> tuple[dict[str, tuple[str | None, bool]], tuple[str, ...]]:
    if (not isinstance(entrypoint, str) or not entrypoint.isascii() or not entrypoint.isidentifier()
            or keyword.iskeyword(entrypoint) or len(entrypoint) > 128):
        raise ValueError("Managed SCRIPT entrypoint must be a non-keyword callable identifier")
    if not sources or len(sources) > MAX_SOURCE_FILES or sum(map(len, sources.values())) > MAX_SOURCE_BYTES:
        raise ValueError("Managed SCRIPT declared source tree exceeds its file or UTF8 byte budget")
    layout: dict[str, tuple[str | None, bool]] = {}
    parsed: dict[str, ast.Module] = {}
    seen_paths: set[str] = set()
    runtime_roots = ({name.split('.')[0] for name in BUNDLED_IMPORTS}
                     | set(sys.builtin_module_names) | set(getattr(sys, "stdlib_module_names", ())))
    for path, data in sorted(sources.items()):
        if (not isinstance(path, str) or len(path) > 512 or not path.startswith("materials/")
                or not path.endswith(".py") or not isinstance(data, bytes)):
            raise ValueError("Managed SCRIPT sources require exact materials/**/*.py members")
        parts = path[len("materials/"):-3].split("/")
        if any(not part.isascii() or not part.isidentifier() or keyword.iskeyword(part) for part in parts):
            raise ValueError(f"Managed SCRIPT source path is not a Python module path: {path}")
        if path.casefold() in seen_paths:
            raise ValueError(f"Managed SCRIPT source paths conflict: {path}")
        seen_paths.add(path.casefold())
        package = parts[-1] == "__init__"
        name = ".".join(parts[:-1] if package else parts)
        if not name:
            raise ValueError(f"Managed SCRIPT root __init__.py has no declared package name: {path}")
        if name.split('.')[0] in runtime_roots:
            raise ValueError(f"Managed SCRIPT module conflicts with the fixed runtime: {path} ({name})")
        if name in layout:
            raise ValueError(f"Managed SCRIPT module/package name conflict: {path} ({name})")
        layout[name] = (path, package)
        text = data.decode("utf-8")
        parsed[path] = ast.parse(text, filename=f"managed:{path}")
        compile(parsed[path], f"managed:{path}", "exec")
    for name in tuple(layout):
        parts = name.split(".")
        for index in range(1, len(parts)):
            parent = ".".join(parts[:index])
            if parent in layout and not layout[parent][1]:
                raise ValueError(f"Managed SCRIPT module cannot also contain a package: {layout[parent][0]} ({parent})")
            layout.setdefault(parent, (None, True))
    if material_path not in parsed:
        raise ValueError(f"Managed SCRIPT entry is absent from its declared source tree: {material_path}")
    entrypoints = [node for node in parsed[material_path].body
                   if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == entrypoint]
    if (len(entrypoints) != 1 or not isinstance(entrypoints[0], ast.FunctionDef)
            or len(entrypoints[0].args.posonlyargs) + len(entrypoints[0].args.args) != 1
            or entrypoints[0].args.vararg is not None or entrypoints[0].args.kwonlyargs
            or entrypoints[0].args.kwarg is not None):
        raise ValueError(f"Managed SCRIPT requires synchronous {entrypoint}(JSON object) -> JSON object at {material_path}")
    imports: set[str] = set()
    local_roots = {name.split('.')[0] for name in layout}
    for name, (path, package) in layout.items():
        if path is None:
            continue
        for node in ast.walk(parsed[path]):
            names: list[str] = []
            if isinstance(node, ast.Import):
                names = [item.name for item in node.names]
            elif isinstance(node, ast.ImportFrom):
                if node.level:
                    try:
                        target = importlib.util.resolve_name("." * node.level + (node.module or ""),
                            name if package else name.rpartition(".")[0])
                    except (ImportError, ValueError) as exc:
                        raise ValueError(f"Managed SCRIPT relative import leaves its declared package: {path}") from exc
                    if target not in layout:
                        raise ValueError(f"Managed SCRIPT relative module is undeclared: {path} ({target})")
                    continue
                if node.module:
                    names = [node.module]
            for target in names:
                if target.split('.')[0] in local_roots:
                    if target not in layout:
                        raise ValueError(f"Managed SCRIPT local module is undeclared: {path} ({target})")
                else:
                    imports.add(target)
    if len(imports) > 128:
        raise ValueError("Managed SCRIPT external import declaration budget exceeded")
    return layout, tuple(sorted(imports))


class _DeclaredSourceImporter:
    """Use Python's importer with only the immutable manifest's local modules."""

    def __init__(self, sources: dict[str, bytes], layout: dict[str, tuple[str | None, bool]], identity: str) -> None:
        self.layout, self.identity = layout, identity
        self.local_roots = {name.split('.')[0] for name in layout}
        self.codes = {path: compile(data.decode("utf-8"), f"managed:{identity}/{path}", "exec")
                      for path, data in sources.items()}

    def find_spec(self, fullname: str, path: Any = None, target: Any = None) -> Any:
        member = self.layout.get(fullname)
        if member is None:
            if fullname.split('.')[0] in self.local_roots:
                raise ModuleNotFoundError(f"Local module is not declared in the manifest: {fullname}", name=fullname)
            return None
        source_path, package = member
        spec = importlib.machinery.ModuleSpec(fullname, self if source_path is not None else None,
            origin=f"managed:{self.identity}/{source_path or fullname}", is_package=package)
        if package:
            spec.submodule_search_locations = []
        return spec

    def create_module(self, spec: Any) -> Any:
        return None

    def exec_module(self, module: Any) -> None:
        path = self.layout[module.__name__][0]
        module.__file__ = module.__spec__.origin
        exec(self.codes[path], module.__dict__)


def _worker_error(reason: str, *, started: bool, exception: BaseException | None = None) -> dict[str, Any]:
    result: dict[str, Any] = {
        "protocol": WORKER_PROTOCOL, "status": "failed",
        "reason_code": reason, "user_code_started": started,
    }
    if exception is not None:
        result["exception_type"] = type(exception).__name__
        if not started and isinstance(exception, ValueError):
            result["request_error"] = str(exception)[:1024]
        if isinstance(exception, ModuleNotFoundError) and exception.name:
            result["dependency_ref"] = exception.name
    return result


def windows_operation_pin(cwd: Path, *, create: bool = False) -> str:
    if (not cwd.is_absolute() or ".." in cwd.parts
            or re.fullmatch(r"seqop_[0-9a-f]{32}", cwd.name) is None):
        raise ValueError("Invalid SCRIPT operation directory")
    directory_ids: list[str] = []
    for path in (*reversed(cwd.parents), cwd):
        try:
            info = path.lstat()
        except FileNotFoundError:
            if not create:
                raise
            path.mkdir(exist_ok=True)
            info = path.lstat()
        if (not stat.S_ISDIR(info.st_mode)
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("SCRIPT operation directory must not traverse a link")
        if path in (cwd.parent, cwd):
            if not info.st_ino:
                raise ValueError("SCRIPT operation directory identity is unavailable")
            directory_ids.append(f"{info.st_dev:x}:{info.st_ino:x}")
    return f"{cwd.name}/{'/'.join(directory_ids)}"


def _enter_windows_operation(expected_pin: str) -> None:
    # The owner replaces the environment; material and arguments cannot set this path.
    operation_path = os.environ.get("TEMP")
    if not operation_path or operation_path != os.environ.get("TMP"):
        raise ValueError("Missing SCRIPT owner operation directory")
    cwd = Path(operation_path)
    if windows_operation_pin(cwd) != expected_pin:
        raise ValueError("SCRIPT operation directory identity changed")
    os.chdir(cwd)
    if Path.cwd() != cwd or windows_operation_pin(cwd) != expected_pin:
        raise ValueError("SCRIPT worker did not enter its verified operation directory")


def execute_packet(packet: Any, *, windows_pin: str | None = None) -> tuple[dict[str, Any], int]:
    started = False
    try:
        if not isinstance(packet, dict) or set(packet) != {
            "protocol", "runtime_profile", "ref_id", "version", "sources", "material_path", "entrypoint",
            "definition_hash", "source_tree_sha256", "arguments", "imports",
        }:
            raise ValueError("Invalid worker request fields")
        if packet["protocol"] != WORKER_PROTOCOL or packet["runtime_profile"] != RUNTIME_PROFILE:
            raise ValueError("Invalid worker profile")
        records = packet["sources"]
        if not isinstance(records, list) or not 0 < len(records) <= MAX_SOURCE_FILES:
            raise ValueError("Invalid declared managed source tree")
        sources: dict[str, bytes] = {}
        for record in records:
            if (not isinstance(record, dict) or set(record) != {"path", "source", "sha256"}
                    or not isinstance(record["path"], str) or not isinstance(record["source"], str)):
                raise ValueError("Invalid managed source member")
            path, data = record["path"], record["source"].encode("utf-8")
            if path in sources or hashlib.sha256(data).hexdigest() != record["sha256"]:
                raise ValueError("Managed source member hash or identity mismatch")
            sources[path] = data
        if list(sources) != sorted(sources):
            raise ValueError("Managed source members must be canonically ordered")
        layout, actual_imports = declared_source_layout(sources, packet["material_path"], packet["entrypoint"])
        pin = script_execution_pin(sources, packet["material_path"], packet["entrypoint"])
        if any(packet[key] != pin[key] for key in ("definition_hash", "source_tree_sha256")):
            raise ValueError("Managed source tree or callable pin mismatch")
        for key in ("ref_id", "version"):
            if (not isinstance(packet[key], str) or not packet[key]
                    or len(packet[key]) > 256 or any(ord(c) < 32 for c in packet[key])):
                raise ValueError("Invalid managed identity")
        arguments = _json_object(packet["arguments"], MAX_ARGUMENT_BYTES)
        imports = packet["imports"]
        if (not isinstance(imports, list) or len(imports) > 128
                or tuple(imports) != actual_imports):
            raise ValueError("Invalid dependency declarations")
        inventory = runtime_inventory()
        available = inventory["modules"]
        for name in imports:
            if not available.get(name, {}).get("available", False):
                return _worker_error("script_dependency_unavailable", started=False), 3
        importer = _DeclaredSourceImporter(sources, layout, f"{packet['ref_id']}@{packet['version']}")
        entry_module = next(name for name, (path, _) in layout.items() if path == packet["material_path"])
        occupied = [name for name in layout if name in sys.modules]
        if occupied:
            raise ValueError("Managed source module names are already owned by the runtime: " + ", ".join(occupied))
        if windows_pin is not None:
            _enter_windows_operation(windows_pin)
        sys.meta_path.insert(0, importer)
        with contextlib.redirect_stdout(sys.stderr):
            try:
                started = True
                module = importlib.import_module(entry_module)
                entrypoint = getattr(module, packet["entrypoint"], None)
                if not callable(entrypoint):
                    raise TypeError("Managed script declared callable is unavailable")
                output = _json_object(entrypoint(arguments), MAX_RESULT_BYTES)
            finally:
                sys.meta_path.remove(importer)
                for name in layout:
                    sys.modules.pop(name, None)
        return {
            "protocol": WORKER_PROTOCOL, "status": "completed",
            "user_code_started": True, "output": output,
        }, 0
    except (Exception, SystemExit) as exc:
        reason = "script_execution_failed" if started else "script_request_invalid"
        return _worker_error(reason, started=started, exception=exc), 4 if started else 2


def main(argv: list[str] | None = None) -> int:
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")
    arguments = list(sys.argv[1:] if argv is None else argv)
    windows_operation = os.name == "nt" and len(arguments) == 2 and arguments[0] == WINDOWS_OPERATION_SWITCH
    if arguments == ["--inventory"]:
        result, exit_code = runtime_inventory(), 0
    elif arguments and not windows_operation:
        result, exit_code = _worker_error("script_request_invalid", started=False), 2
    else:
        try:
            data = sys.stdin.buffer.read(MAX_INPUT_BYTES + 1)
            if len(data) > MAX_INPUT_BYTES:
                raise ValueError("Worker input byte budget exceeded")
            packet = json.loads(data)
        except (ValueError, UnicodeError) as exc:
            result, exit_code = _worker_error("script_request_invalid", started=False, exception=exc), 2
        else:
            result, exit_code = execute_packet(packet, windows_pin=arguments[1] if windows_operation else None)
    sys.stdout.buffer.write(_json_bytes(result) + b"\n")
    sys.stdout.buffer.flush()
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
