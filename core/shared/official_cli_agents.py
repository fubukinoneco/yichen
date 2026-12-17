"""Owner-local official CLI launcher. Interactive authorization is never captured."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
import ctypes
from ctypes import wintypes
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import subprocess
import tempfile
from threading import RLock
import time
from typing import Callable
from uuid import UUID

from core.shared.windows_host_command import assert_windows_host_available, run_windows_host_command
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown
from core.shared.windows_mxc_installation import _existing_plain, _pinned_file, windows_system_directory
from core.shared.windows_mxc_paths import comparison_path, pinned_directory
from .official_cli_files import read_cli_file, write_cli_file


_SETTINGS_BYTES = 4096
_PROMPT_BYTES = 64 * 1024
_FINAL_BYTES = 128 * 1024
_TIMEOUT_MS = 240_000
_MAX_REVISION = 2**53 - 1
_MODEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9_./:@-]{0,95}\Z", re.ASCII)
_LOCK = RLock()
_ACTIVE: set[str] = set()
_LOGIN: dict[str, subprocess.Popen] = {}
_REPO_ROOT = Path(__file__).absolute().parents[2]
_CODEX_AUTH = 'cli_auth_credentials_store="keyring"'


@dataclass(frozen=True, slots=True)
class _Vendor:
    label: str
    executable: str
    login: tuple[str, ...]
    efforts: tuple[str, ...]


_VENDORS = {
    "codex": _Vendor("Codex", "codex.exe", ("-c", _CODEX_AUTH,
                     "--disable", "gateway_setup_wizard", "login"),
                     ("minimal", "low", "medium", "high", "xhigh")),
    "antigravity": _Vendor("Antigravity", "agy.exe", ("login",), ("low", "medium", "high", "xhigh", "max")),
    "claude_code": _Vendor("Claude Code", "claude.exe", ("auth", "login"),
                           ("low", "medium", "high", "xhigh", "max")),
}
_AGY_POLICY = json.dumps({"toolPermission": "strict", "agentMode": "plan",
                          "permissions": {"allow": [], "ask": [], "deny": [
    f"{action}(*)" for action in (
        "read_file", "write_file", "read_url", "execute_url", "command", "unsandboxed", "mcp",
    )
]}}, separators=(",", ":")).encode("ascii")


class OfficialCliError(RuntimeError):
    """Public failures are codes only; do not include child output or paths."""

    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(code)


def _vendor(cli_id: str) -> _Vendor:
    if type(cli_id) is not str or cli_id not in _VENDORS:
        raise OfficialCliError("external_cli_unknown")
    return _VENDORS[cli_id]


def _setting(cli_id: str, value: object) -> dict:
    if (type(value) is not dict or value.keys() != {"enabled", "model", "effort"}
            or type(value["enabled"]) is not bool or type(value["model"]) is not str
            or (value["model"] and not _MODEL.fullmatch(value["model"]))
            or type(value["effort"]) is not str or value["effort"] not in ("", *_vendor(cli_id).efforts)):
        raise OfficialCliError("external_cli_invalid_settings")
    return dict(value)


def _default_settings() -> dict:
    return {"revision": 0, "agents": {cli_id: {"enabled": False, "model": "", "effort": ""}
                                      for cli_id in _VENDORS}}


def _local_path(value: str) -> Path | None:
    if not value or "\0" in value:
        return None
    path = Path(value)
    drive = path.drive
    if (not path.is_absolute() or len(drive) != 2 or not drive[0].isascii() or not drive[0].isalpha()
            or drive[1] != ":" or ".." in path.parts or any(":" in part for part in path.parts[1:])):
        return None
    return path


def _native_locations(cli_id: str) -> list[Path]:
    home = _local_path(os.environ.get("USERPROFILE", ""))
    local = _local_path(os.environ.get("LOCALAPPDATA", ""))
    roaming = _local_path(os.environ.get("APPDATA", ""))
    vendor = _vendor(cli_id)
    dirs = []
    if cli_id == "antigravity" and local:
        dirs.append(local / "agy" / "bin")
    if home:
        dirs.append(home / ".local" / "bin")
    if cli_id == "codex" and roaming:
        arch = "arm64" if platform.machine().casefold() in {"arm64", "aarch64"} else "x64"
        triple = "aarch64-pc-windows-msvc" if arch == "arm64" else "x86_64-pc-windows-msvc"
        package = roaming / "npm" / "node_modules" / "@openai" / "codex"
        for vendor_root in (package, package / "node_modules" / "@openai" / f"codex-win32-{arch}",
                            package.parent / f"codex-win32-{arch}"):
            dirs.extend((vendor_root / "vendor" / triple / "codex", vendor_root / "vendor" / triple / "bin"))
    dirs.extend(path for value in os.environ.get("PATH", "").split(os.pathsep)
                if (path := _local_path(value.strip('"'))) is not None)
    # Do not search the current directory, launch wrappers, or follow junctions.
    return [directory / vendor.executable for directory in dict.fromkeys(dirs)]


def _resolve_executable(cli_id: str, data_root: Path) -> Path | None:
    if os.name != "nt":
        return None
    for path in _native_locations(cli_id):
        if path.is_relative_to(_REPO_ROOT) or path.is_relative_to(data_root):
            continue
        try:
            info = _existing_plain(path)
            if stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and _native_binary(path):
                return path
        except (OSError, MxcNotStarted):
            continue
    return None


def _native_binary(path: Path) -> bool:
    binary_type = ctypes.WinDLL("kernel32", use_last_error=True).GetBinaryTypeW
    binary_type.argtypes = (wintypes.LPCWSTR, ctypes.POINTER(wintypes.DWORD))
    binary_type.restype = wintypes.BOOL
    output = wintypes.DWORD()
    return bool(binary_type(str(path), ctypes.byref(output))) and output.value in {0, 6}  # Win32 / Win64 PE


def _agent_argv(cli_id: str, executable: Path, settings: dict, *, drawing: bool = False) -> tuple[str, ...]:
    model, effort = settings["model"], settings["effort"]
    if cli_id == "codex":
        args = ["-a", "never", "--disable", "shell_tool", "--disable", "apps", "--disable", "plugins",
                "--disable", "hooks", "--disable", "memories", "--disable", "request_permissions_tool",
                "--disable", "view_image", "--disable", "multi_agent", "--disable", "goals", "--disable", "code_mode",
                "-c", _CODEX_AUTH, "-c", 'web_search="disabled"',
                "-c", "check_for_update_on_startup=false", "-c", "sandbox_workspace_write.network_access=false",
                "--enable" if drawing else "--disable", "image_generation"]
        if effort:
            args.extend(("-c", f'model_reasoning_effort="{effort}"'))
        args.extend(("exec", "--json", "--color", "never", "--ephemeral", "--ignore-user-config", "--skip-git-repo-check",
                     "--sandbox", "read-only"))
        if model:
            args.extend(("--model", model))
        args.append("-")
    elif cli_id == "antigravity":
        # Stream input itself selects headless mode. -p would discard the prompt field.
        args = ["--input-format", "stream-json", "--output-format", "stream-json", "--mode", "plan",
                "--sandbox", "--disable-slash-commands", "--print-timeout", "220s"]
        if model:
            args.extend(("--model", model))
        if effort:
            args.extend(("--effort", effort))
    else:
        args = ["-p", "--output-format", "json", "--tools", "", "--disallowedTools", "*",
                "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}', "--disable-slash-commands",
                "--permission-mode", "plan", "--permission-prompts", "none", "--no-chrome",
                "--setting-sources", "user", "--settings", '{"disableAllHooks":true}',
                "--no-session-persistence", "--max-turns", "1"]
        if model:
            args.extend(("--model", model))
        if effort:
            args.extend(("--effort", effort))
    return (str(executable), *args)


def _prompt_bytes(cli_id: str, prompt: str) -> bytes:
    if type(prompt) is not str or not prompt.strip() or "\0" in prompt:
        raise OfficialCliError("external_cli_invalid_prompt")
    try:
        raw = prompt.encode("utf-8")
    except UnicodeError:
        raise OfficialCliError("external_cli_invalid_prompt") from None
    if len(raw) > _PROMPT_BYTES:
        raise OfficialCliError("external_cli_invalid_prompt")
    if cli_id == "antigravity":
        return (json.dumps({"event": "user", "message": {"content": prompt}}, ensure_ascii=False,
                           separators=(",", ":")) + "\n").encode("utf-8")
    return raw


def _vendor_denied(stderr: str) -> bool:
    return any(marker in stderr.casefold() for marker in (
        "permission denied", "permission request", "approval required", "login required", "please log in",
        "not logged in", "authentication required", "failed to initialize sandbox", "sandbox unavailable",
    ))


def _parse_final(cli_id: str, stdout: str, *, drawing: bool = False) -> str:
    """Extract final text or the single verified Codex drawing thread, never raw events."""
    try:
        if drawing and cli_id != "codex":
            raise ValueError
        if cli_id == "claude_code":
            value = json.loads(stdout)
            if (type(value) is not dict or value.get("type") != "result" or value.get("subtype") != "success"
                    or value.get("is_error") is not False or value.get("permission_denials")):
                raise ValueError
            final = value.get("result")
        else:
            # JSON Lines uses LF, not the Unicode line separators allowed inside strings.
            events = [json.loads(line) for line in stdout.split("\n") if line.strip()]
            if not events or any(type(event) is not dict for event in events):
                raise ValueError
            if cli_id == "antigravity":
                results = [event.get("result") for event in events if event.get("event") == "result"]
                if (events[0].get("event") != "init" or events[-1].get("event") != "result" or len(results) != 1
                        or type(results[0]) is not dict or results[0].get("status") != "SUCCESS"
                        or results[0].get("num_turns") != 1):
                    raise ValueError
                for event in events[1:-1]:
                    step = event.get("step_update")
                    if (event.get("event") != "step_update" or type(step) is not dict
                            or step.get("step_type") == "tool" or any(step.get(key) for key in (
                                "tool_name", "tool_info", "subagent_info",
                            ))):
                        raise ValueError
                final = results[0].get("response")
            else:
                if (events[-1].get("type") != "turn.completed"
                        or sum(event.get("type") == "turn.completed" for event in events) != 1
                        or any(event.get("type") in {"error", "turn.failed"} for event in events)):
                    raise ValueError
                allowed_items = {"agent_message", "reasoning", "todo_list"}
                messages = []
                image_calls = 0
                for event in events:
                    kind = event.get("type")
                    if kind in {"item.started", "item.updated", "item.completed"}:
                        item = event.get("item")
                        if type(item) is not dict:
                            raise ValueError
                        if drawing and item.get("type") == "tool_call" and item.get("tool") == "image_generation":
                            if kind == "item.completed":
                                image_calls += 1
                            continue
                        if item.get("type") not in allowed_items:
                            raise ValueError
                        if kind == "item.completed" and item.get("type") == "agent_message":
                            messages.append(item.get("text"))
                final = messages[-1] if messages else ""
                if drawing:
                    thread = events[0].get("thread_id")
                    if (events[0].get("type") != "thread.started"
                            or sum(event.get("type") == "thread.started" for event in events) != 1
                            or not isinstance(thread, str) or str(UUID(thread)) != thread or image_calls != 1
                            or type(final) is not str or len(final.encode("utf-8")) > _FINAL_BYTES):
                        raise ValueError
                    return thread
        if type(final) is not str or not final.strip() or len(final.encode("utf-8")) > _FINAL_BYTES:
            raise ValueError
    except (TypeError, UnicodeError, ValueError, RecursionError):
        raise OfficialCliError("external_cli_image_unverified" if drawing else "external_cli_no_final_result") from None
    return final.strip()


class OfficialCliAgents:
    def __init__(self, data_root: Path) -> None:
        self._data_root = Path(os.path.abspath(data_root))
        self._desktop_data_root: Path | None = None
        self._state = self._data_root / "runtime_state" / "official_cli_agents"
        self._settings_path = self._state / "settings.v1.json"
        identity = os.path.normcase(str(self._data_root))
        self._owner_key = hashlib.sha256(identity.encode("utf-8")).hexdigest()

    @classmethod
    def for_native_owner(cls, data_root: Path, *, person_id: str | None,
                         project_catalog: Path | None) -> OfficialCliAgents:
        owner = cls(data_root)
        # The native bootstrap binds both paths to the same authenticated person.
        if (not isinstance(person_id, str) or person_id in {".", ".."}
                or re.fullmatch(r"[A-Za-z0-9._-]{1,128}", person_id) is None
                or project_catalog is None):
            return owner
        catalog = comparison_path(project_catalog)
        profile = comparison_path(data_root)
        if not catalog.is_absolute() or not profile.is_absolute() or len(catalog.parents) < 4:
            return owner
        desktop_data = catalog.parents[3]
        if (catalog == desktop_data / "sidecars" / "llm-workbench" / person_id / "conversation_framework"
                and profile == desktop_data / "sidecars" / "beichen" / person_id):
            owner._desktop_data_root = desktop_data
        return owner

    def _read(self) -> dict:
        try:
            self._settings_path.lstat()
            value = json.loads(read_cli_file(self._settings_path, max_bytes=_SETTINGS_BYTES))
            if (type(value) is not dict or value.keys() != {"revision", "agents"}
                    or type(value["revision"]) is not int or not 1 <= value["revision"] <= _MAX_REVISION
                    or type(value["agents"]) is not dict or value["agents"].keys() != _VENDORS.keys()):
                raise ValueError
            return {"revision": value["revision"], "agents": {
                cli_id: _setting(cli_id, setting) for cli_id, setting in value["agents"].items()
            }}
        except FileNotFoundError:
            return _default_settings()
        except (OSError, RuntimeError, ValueError, RecursionError):
            raise OfficialCliError("external_cli_settings_unavailable") from None

    def snapshot(self) -> dict:
        with _LOCK:
            current = self._read()
        return {"revision": current["revision"], "agents": [
            {"id": cli_id, "label": vendor.label, "installed": _resolve_executable(cli_id, self._data_root) is not None,
             "efforts": list(vendor.efforts), **current["agents"][cli_id]}
            for cli_id, vendor in _VENDORS.items()
        ]}

    def save(self, request: dict) -> dict:
        if (type(request) is not dict or request.keys() != {"cli_id", "expected_revision", "settings"}
                or type(request["expected_revision"]) is not int
                or not 0 <= request["expected_revision"] <= _MAX_REVISION):
            raise OfficialCliError("external_cli_invalid_settings")
        cli_id = request["cli_id"]
        _vendor(cli_id)
        desired = _setting(cli_id, request["settings"])
        try:
            with _LOCK, pinned_directory(self._state, create=True):
                current = self._read()
                revision = current["revision"]
                if request["expected_revision"] != revision:
                    raise OfficialCliError("external_cli_settings_conflict")
                if desired != current["agents"][cli_id]:
                    if revision == _MAX_REVISION:
                        raise OfficialCliError("external_cli_settings_unavailable")
                    if (desired["enabled"] and not current["agents"][cli_id]["enabled"]
                            and _resolve_executable(cli_id, self._data_root) is None):
                        raise OfficialCliError("external_cli_not_installed")
                    if desired["enabled"]:
                        self._profile_base()
                    current["revision"] += 1
                    current["agents"][cli_id] = desired
                    write_cli_file(self._settings_path, json.dumps(current, separators=(",", ":"))
                                   .encode("ascii"), create_only=revision == 0)
        except OfficialCliError:
            raise
        except (OSError, RuntimeError, ValueError):
            raise OfficialCliError("external_cli_settings_unavailable") from None
        return self.snapshot()

    def enabled_options(self) -> dict[str, str]:
        """Installed, enabled, and in scope; this does not attest vendor login."""
        try:
            rows = [row for row in self.snapshot()["agents"] if row["enabled"] and row["installed"]]
            if rows:
                self._profile_base()
        except OfficialCliError:
            return {}
        return {row["id"]: " / ".join(value for value in (row["label"], row["model"], row["effort"]) if value)
                for row in rows}

    def _profile_base(self) -> Path:
        local = _local_path(os.environ.get("LOCALAPPDATA", ""))
        if local is None or self._desktop_data_root is None:
            raise OfficialCliError("external_cli_isolation_unavailable")
        parts = ("YiChen", "OfficialCliAgents")
        try:
            external = comparison_path(local.resolve(strict=False)).joinpath(*parts)
        except (OSError, RuntimeError, ValueError):
            raise OfficialCliError("external_cli_isolation_unavailable") from None
        protected = (_REPO_ROOT, self._data_root, self._desktop_data_root)
        if any(external.is_relative_to(path) or path.is_relative_to(external)
               for path in map(comparison_path, protected)):
            raise OfficialCliError("external_cli_isolation_unavailable")
        return local.joinpath(*parts)

    def _profile(self, cli_id: str) -> Path:
        return self._profile_base() / self._owner_key / cli_id

    @contextmanager
    def _seat(self, cli_id: str):
        slot = self._owner_key + ":" + cli_id
        with _LOCK:
            login = _LOGIN.get(slot)
            if login is not None and login.poll() is not None:
                del _LOGIN[slot]
            if slot in _ACTIVE or slot in _LOGIN:
                raise OfficialCliError("external_cli_busy")
            _ACTIVE.add(slot)
        try:
            yield slot
        finally:
            with _LOCK:
                _ACTIVE.discard(slot)

    @contextmanager
    def _environment(self, cli_id: str):
        profile = self._profile(cli_id)
        home, config, temp, work = (profile / segment for segment in ("home", "config", "tmp", "work"))
        roaming, local = home / "Roaming", home / "Local"
        with ExitStack() as stack:
            verify = tuple(stack.enter_context(pinned_directory(path, create=True))
                           for path in (config, temp, work, roaming, local))
            if cli_id == "antigravity":
                policy = home / ".gemini" / "antigravity-cli" / "settings.json"
                stack.enter_context(pinned_directory(policy.parent, create=True))
                try:
                    previous = read_cli_file(policy, max_bytes=_SETTINGS_BYTES)
                except FileNotFoundError:
                    previous = None
                if previous != _AGY_POLICY:
                    write_cli_file(policy, _AGY_POLICY, create_only=previous is None)
                stack.enter_context(_pinned_file(policy))
            env = {"HOME": str(home), "USERPROFILE": str(home), "HOMEDRIVE": home.drive,
                   "HOMEPATH": str(home)[len(home.drive):], "APPDATA": str(roaming), "LOCALAPPDATA": str(local),
                   "TEMP": str(temp), "TMP": str(temp), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
                   "AGY_CLI_DISABLE_AUTO_UPDATE": "true", "DISABLE_AUTOUPDATER": "1"}
            if cli_id == "codex":
                env["CODEX_HOME"] = str(config)
            elif cli_id == "claude_code":
                env["CLAUDE_CONFIG_DIR"] = str(config)
            yield env, config, work, verify

    def launch_login(self, cli_id: str) -> None:
        """Open the vendor's interactive login in a native console, without pipes."""
        vendor = _vendor(cli_id)
        executable = _resolve_executable(cli_id, self._data_root)
        if executable is None:
            raise OfficialCliError("external_cli_not_installed")
        launched = False
        try:
            assert_windows_host_available()
            with self._seat(cli_id) as slot, self._environment(cli_id) as (env, _, work, verify):
                system = windows_system_directory()
                env.update(PATH=str(system), SYSTEMROOT=str(system.parent), WINDIR=str(system.parent),
                           SYSTEMDRIVE=system.drive, COMSPEC=str(system / "cmd.exe"))
                with pinned_directory(executable.parent), _pinned_file(executable):
                    for check in verify:
                        check()
                    process = subprocess.Popen((str(executable), *vendor.login), executable=str(executable),
                                               cwd=work, env=env, shell=False, close_fds=True,
                                               creationflags=subprocess.CREATE_NEW_CONSOLE)
                    launched = True
                    with _LOCK:
                        _LOGIN[slot] = process
        except OfficialCliError:
            raise
        except (OSError, RuntimeError, ValueError):
            raise OfficialCliError("external_cli_login_result_unknown" if launched else "external_cli_login_not_started") from None

    def _execute(self, cli_id: str, prompt: str, cancelled: Callable[[], bool] | None,
                 *, drawing: bool = False) -> tuple[str, Path, int]:
        _vendor(cli_id)
        body = _prompt_bytes(cli_id, prompt)
        is_cancelled = cancelled if cancelled is not None else lambda: False
        if is_cancelled():
            raise OfficialCliError("external_cli_cancelled")
        with _LOCK:
            settings = self._read()["agents"][cli_id]
        if not settings["enabled"]:
            raise OfficialCliError("external_cli_disabled")
        executable = _resolve_executable(cli_id, self._data_root)
        if executable is None:
            raise OfficialCliError("external_cli_not_installed")
        issued = False
        try:
            assert_windows_host_available()
            with self._seat(cli_id), self._environment(cli_id) as (env, config, work, verify):
                with tempfile.TemporaryDirectory(prefix="r-", dir=work) as scratch:
                    cwd = Path(scratch)
                    with pinned_directory(cwd) as verify_cwd, pinned_directory(executable.parent) as verify_exe, \
                            _pinned_file(executable):
                        def assert_current() -> None:
                            with _LOCK:
                                if self._read()["agents"][cli_id] != settings:
                                    raise OfficialCliError("external_cli_settings_changed")
                            for check in (*verify, verify_cwd, verify_exe):
                                check()

                        start_ns = time.time_ns()
                        result = run_windows_host_command(
                            _agent_argv(cli_id, executable, settings, drawing=drawing), cwd=cwd,
                            timeout_ms=_TIMEOUT_MS, output_limit=512 * 1024, is_cancelled=is_cancelled,
                            assert_current=assert_current, environment=env, input_bytes=body,
                        )
                        issued = True
                if is_cancelled() or result.status == "cancelled":
                    raise OfficialCliError("external_cli_cancelled")
                if result.status == "timed_out":
                    raise OfficialCliError("external_cli_timed_out")
                if result.output_limited:
                    raise OfficialCliError("external_cli_output_limit")
                if result.status != "exited" or result.exit_code != 0 or _vendor_denied(result.stderr):
                    raise OfficialCliError("external_cli_vendor_failed")
                final = _parse_final(cli_id, result.stdout, drawing=drawing)
                return final, config, start_ns
        except OfficialCliError:
            raise
        except MxcResultUnknown:
            raise OfficialCliError("external_cli_result_unknown") from None
        except MxcNotStarted:
            code = "external_cli_cancelled" if is_cancelled() else "external_cli_not_started"
            raise OfficialCliError(code) from None
        except (OSError, RuntimeError, ValueError):
            raise OfficialCliError("external_cli_result_unknown" if issued else "external_cli_not_started") from None

    def run(self, cli_id: str, prompt: str, *, cancelled: Callable[[], bool] | None = None) -> str:
        """Return only the final text, not events, process metadata, or transcripts."""
        return self._execute(cli_id, prompt, cancelled)[0]

    def run_codex_drawing(self, prompt: str, *, cancelled: Callable[[], bool] | None = None) -> tuple[str, Path, int]:
        """The private image reader still has to verify the new, thread-bound PNG."""
        return self._execute("codex", prompt, cancelled, drawing=True)
