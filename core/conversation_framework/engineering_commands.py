"""Private adapter to the separate, qualified Windows elevated command helper."""

from __future__ import annotations

import base64
import binascii
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import os
from pathlib import Path
import sys
import tempfile

from core.shared.controlled_process import ControlledProcessConfig, ControlledProcessError, ControlledProcessRunner
from core.yichen_llm_workbench.v2.conversations.history import _load_json
from core.yichen_llm_workbench.v2.store.store import (
    _open_owned_windows_handle, _read_pinned_regular_file, _windows_handle_information,
)

from .contracts import FrameworkError
from .engineering_files import file_digest, pinned_root, safe_parts
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES, canonical, digest


PROTOCOL = "yichen.windows-command-sandbox.elevated.v1"
HELPER_VERSION = "0.1.0"
HELPER_NAME = "yichen-command-sandbox-elevated.exe"
CODEX_COMMIT = "092d3acd6bec3e3a14bdc7e7a2810ab628ab759d"
_HELPER_SLOT = "yichen-command-sandbox-elevated"
_REJECTED_BACKENDS = frozenset({"6cd3d58f05d3447e67109cfb75e042803b843ca4"})
# Admission is bound to the reviewed backend revision AND executable digest.
# A diagnostic-only review does not grant a command execution capability.
_REVIEWED_RUNTIME_HELPERS: frozenset[tuple[str, str]] = frozenset()
_DIAGNOSTIC_HELPERS: frozenset[str] = frozenset()
EVIDENCE = {"backend": "windows_codex_elevated", "dedicated_account": True, "deny_protected_objects": True,
            "scoped_writes": True, "network_blocked": True, "private_desktop": True, "job_kill_on_close": True}
_STATUS_REASONS = {
    "not_installed": frozenset({"no_machine_installation"}),
    "authorization_required": frozenset({"machine_setup_not_enabled_in_this_artifact"}),
    "available": frozenset({"machine_installation_ready"}),
    "repair_required": frozenset({"machine_installation_not_qualified"}),
    "failed": frozenset({"machine_installation_not_readable", "unsupported_platform"}),
}
_OUT_BYTES = 8 * 1024
_FILE_LIMIT = 64 * 1024 * 1024


@dataclass(frozen=True, slots=True)
class _Installation:
    executable: Path
    sha256: str
    codex_commit: str


def _hex(value, length):
    return type(value) is str and len(value) == length and all(char in "0123456789abcdef" for char in value)


def _load_installation(slot):
    if not slot.is_absolute():
        raise EngineeringUnavailable("engineering_sandbox_unavailable")
    manifest = _load_json(_read_pinned_regular_file(slot / "manifest.json", max_bytes=8192))
    if (type(manifest) is not dict or manifest.keys() != {"protocol", "helper_version", "executable", "sha256", "codex_commit"}
            or manifest["protocol"] != PROTOCOL or manifest["helper_version"] != HELPER_VERSION
            or manifest["executable"] != HELPER_NAME or not _hex(manifest["sha256"], 64)
            or manifest["codex_commit"] != CODEX_COMMIT or manifest["codex_commit"] in _REJECTED_BACKENDS):
        raise EngineeringUnavailable("engineering_sandbox_unavailable")
    return _Installation(slot / HELPER_NAME, manifest["sha256"], manifest["codex_commit"])


def _runtime_reviewed(installation):
    return (installation.codex_commit, installation.sha256) in _REVIEWED_RUNTIME_HELPERS


def _status(state, reason):
    return {"protocol": PROTOCOL, "state": state, "reason": reason, "codex_commit": CODEX_COMMIT}


def _read_helper_status(value):
    if (type(value) is not dict or value.keys() != {"protocol", "state", "reason", "codex_commit"}
            or value["protocol"] != PROTOCOL or value["codex_commit"] != CODEX_COMMIT
            or type(value["state"]) is not str or type(value["reason"]) is not str
            or value["reason"] not in _STATUS_REASONS.get(value["state"], ())):
        raise EngineeringUnavailable("engineering_sandbox_unavailable")
    return _status(value["state"], value["reason"])


@contextmanager
def _pin_file(path):
    owner = _open_owned_windows_handle(path, desired_access=0x80000000,
        share_mode=1, creation_disposition=3, flags_and_attributes=0x80 | 0x00200000)
    try:
        info = _windows_handle_information(owner.value)
        if info.dwFileAttributes & (0x400 | 0x10) or info.nNumberOfLinks != 1:
            raise EngineeringUnavailable("engineering_path_unsafe")
        yield owner, {"volume_serial": int(info.dwVolumeSerialNumber),
                      "file_index": (int(info.nFileIndexHigh) << 32) | int(info.nFileIndexLow)}
    finally:
        owner.close()


def _system_directory():
    import ctypes
    from ctypes import wintypes

    query = ctypes.WinDLL("kernel32", use_last_error=True).GetSystemDirectoryW
    query.argtypes = (wintypes.LPWSTR, wintypes.UINT)
    query.restype = wintypes.UINT
    buffer = ctypes.create_unicode_buffer(32768)
    size = query(buffer, len(buffer))
    if not 0 < size < len(buffer):
        raise EngineeringUnavailable("engineering_sandbox_unavailable")
    return Path(buffer.value)


class SandboxedCommands:
    def __init__(self, *, installation, system, protected_roots, scratch_parent, runner=None):
        self.installation = installation
        self.system = system
        self.shell = system / "WindowsPowerShell" / "v1.0" / "powershell.exe"
        self.protected = tuple(protected_roots)
        self.scratch_parent = scratch_parent
        self.install_epoch = None
        self.policy_sha256 = None
        self._runner = runner or ControlledProcessRunner(ControlledProcessConfig(max_process_output_bytes=64 * 1024))

    @classmethod
    def discover(cls, *, resource_root, protected_roots):
        # An editable source tree or ambient PATH is never a deployment slot.
        if (os.name != "nt" or not getattr(sys, "frozen", False) or resource_root is None
                or not _REVIEWED_RUNTIME_HELPERS):
            return None
        resource_root = Path(resource_root)
        slot = resource_root / _HELPER_SLOT
        try:
            installation = _load_installation(slot)
            if not _runtime_reviewed(installation):
                return None
            system = _system_directory()
            scratch_parent = Path(tempfile.gettempdir())
            if any(scratch_parent.is_relative_to(root) or root.is_relative_to(scratch_parent) for root in protected_roots):
                return None
            command = cls(installation=installation, system=system, protected_roots=protected_roots,
                          scratch_parent=scratch_parent)
            value = command._probe()
            command.install_epoch = value["install_epoch"]
            command.policy_sha256 = value["policy_sha256"]
            return command
        except (FrameworkError, *STORAGE_FAILURES, ValueError, TypeError, RecursionError):
            return None

    @contextmanager
    def _verified_helper(self, *, diagnostic=False):
        expected = self.installation
        executable = expected.executable
        reviewed = expected.sha256 in _DIAGNOSTIC_HELPERS if diagnostic else _runtime_reviewed(expected)
        if not reviewed:
            raise EngineeringUnavailable("engineering_sandbox_unavailable")
        with pinned_root(executable.parent), _pin_file(executable):
            if _load_installation(executable.parent) != expected:
                raise EngineeringUnavailable("engineering_sandbox_unavailable")
            if file_digest(_read_pinned_regular_file(executable, max_bytes=_FILE_LIMIT)) != expected.sha256:
                raise EngineeringUnavailable("engineering_sandbox_unavailable")
            yield

    @staticmethod
    def _evidence(value, phase):
        return value.get("evidence") == {**EVIDENCE, "phase": phase}

    def _probe(self):
        with self._verified_helper():
            value = self._exchange("probe", None, timeout=3, cancellation=lambda: False)
        if (value["status"] != "ready" or not self._evidence(value, "capability_probe")
                or not _hex(value.get("install_epoch"), 64) or not _hex(value.get("policy_sha256"), 64)):
            raise EngineeringUnavailable("engineering_sandbox_unavailable")
        return value

    @classmethod
    def installed_status(cls, *, resource_root, active):
        if os.name != "nt":
            return _status("failed", "unsupported_platform")
        if not getattr(sys, "frozen", False) or resource_root is None:
            return _status("not_installed", "command_helper_not_packaged")
        slot = Path(resource_root) / _HELPER_SLOT
        try:
            slot.lstat()
        except FileNotFoundError:
            return _status("not_installed", "command_helper_not_packaged")
        except OSError:
            return _status("failed", "command_status_unavailable")
        try:
            installation = _load_installation(slot)
            if installation.sha256 not in _DIAGNOSTIC_HELPERS:
                return _status("failed", "command_helper_unverified")
            command = cls(installation=installation, system=_system_directory(), protected_roots=(), scratch_parent=None)
            with command._verified_helper(diagnostic=True):
                result = command._exchange("status", None, timeout=3, cancellation=lambda: False)
            if result["state"] != "available":
                return result
            if not _runtime_reviewed(installation):
                return _status("repair_required", "machine_installation_not_qualified")
            if active is None or active.installation != installation:
                return _status("repair_required", "command_runtime_restart_required")
            probe = active._probe()
            if (probe["install_epoch"], probe["policy_sha256"]) != (active.install_epoch, active.policy_sha256):
                return _status("repair_required", "command_runtime_restart_required")
            return result
        except (FrameworkError, *STORAGE_FAILURES, ValueError, TypeError, RecursionError):
            return _status("failed", "command_status_unavailable")

    def _exchange(self, action, payload, *, timeout, cancellation):
        if not ((action == "run" and type(payload) is dict) or (action in {"status", "probe"} and payload is None)):
            raise EngineeringUnavailable("engineering_sandbox_unavailable")
        executable = self.installation.executable
        try:
            result = self._runner.run([str(executable), action], cwd=executable.parent,
                timeout_seconds=timeout, cancellation_check=cancellation,
                environment={"SystemRoot": str(self.system.parent), "WINDIR": str(self.system.parent)},
                environment_mode="replace", input_bytes=b"" if payload is None else canonical(payload),
                output_limit_bytes=4096 if action == "status" else None)
        except ControlledProcessError as error:
            if action in {"status", "probe"} or error.details.get("outcome") == "launch_failed":
                raise EngineeringUnavailable("engineering_sandbox_unavailable") from error
            # A terminated transport is not proof that the command made no writes.
            raise FrameworkError("engineering_command_result_unknown") from error
        try:
            value = _load_json(result.stdout.encode("utf-8"))
            if action == "status":
                if result.exit_code != 0 or result.stderr:
                    raise ValueError("status failed")
                return _read_helper_status(value)
            if (result.exit_code != 0 or type(value) is not dict or value.get("protocol") != PROTOCOL
                    or value.get("helper_version") != HELPER_VERSION or result.stderr
                    or set(value) - {"protocol", "helper_version", "status", "detail", "exit_code", "stdout_b64", "stderr_b64",
                                     "evidence", "authority_epoch", "install_epoch", "policy_sha256"}
                    or type(value.get("status")) is not str):
                raise ValueError("malformed helper result")
        except (TypeError, ValueError, RecursionError) as error:
            if action in {"status", "probe"}:
                raise EngineeringUnavailable("engineering_sandbox_unavailable") from error
            raise FrameworkError("engineering_command_result_unknown") from error
        return value

    def plan(self, context, root, cwd, other_projects, arguments):
        del context
        command = arguments["command"]
        if not command.strip() or any(ord(char) < 32 and char not in "\r\n\t" for char in command):
            raise EngineeringUnavailable("engineering_arguments_invalid")
        try:
            command.encode("utf-16-le")
        except UnicodeError as error:
            raise EngineeringUnavailable("engineering_arguments_invalid") from error
        if not cwd.is_relative_to(root.path) or root.path == Path(root.path.anchor):
            raise EngineeringUnavailable("engineering_path_outside_grant")
        if any(root.path.is_relative_to(path) or path.is_relative_to(root.path) for path in self.protected):
            raise EngineeringUnavailable("engineering_protected_path")
        if any(root.path.is_relative_to(path) for path in other_projects):
            raise EngineeringUnavailable("engineering_path_outside_grant")

    def revision(self):
        return digest([PROTOCOL, self.installation.sha256, self.installation.codex_commit, str(self.shell),
                       self.install_epoch, self.policy_sha256])

    def preview(self, root, cwd, arguments):
        return {"operation": "run_sandboxed_command", "project_root": str(root.path), "working_directory": str(cwd),
                "shell": str(self.shell), "command": arguments["command"], "network": "denied",
                "ordinary_reads": "windows_sandbox_account", "protected_reads": "denied",
                "access": arguments.get("access", "read"), "timeout_ms": int(arguments.get("timeout_ms", 30_000)),
                "command_writes_have_no_text_backup": True, "backend": "windows_codex_elevated"}

    def _request(self, stack, plan, arguments, scratch, authority_epoch):
        root, cwd = plan.root, plan.path
        read = [self.system]
        write = [scratch]
        if arguments.get("access", "read") == "write":
            write.append(root.path)
        else:
            read.append(root.path)
        git = Path(self.system.anchor) / "Program Files" / "Git"
        path_entries = [self.system, self.shell.parent]
        if (git / "bin" / "git.exe").is_file() and not any(git.is_relative_to(path) or path.is_relative_to(git)
                                                          for path in (*self.protected, root.path, scratch)):
            read.append(git)
            path_entries.append(git / "bin")
        denied = [*plan.other_projects, *(root.path / item for item in (".agents", ".aws", ".codex", ".ssh", ".env",
            "runtime_state", "runtime_traces", "channels.json", "search_channels.json", "credentials.json",
            "core/llm_core/config", "core/beichen_hub/sequence_protocol", "core/yichen_llm_workbench/config"))]
        # A broad write grant may not modify repository metadata. A readonly
        # carveout still permits Git to inspect an ordinary in-project .git.
        git_metadata = root.path / ".git"
        if arguments.get("access", "read") == "write" and git_metadata.is_dir():
            read.append(git_metadata)
        elif not git_metadata.is_dir():
            # No Git worktree indirection file to another grant/volume.
            denied.append(git_metadata)
        identities = {}
        for path in dict.fromkeys((cwd, self.shell.parent, *read, *write, *denied, *self.protected)):
            safe_parts(str(path))
            existing = path
            while not existing.exists() and not existing.is_symlink():
                existing = existing.parent
            if existing.is_dir():
                if str(existing) not in identities:
                    expected = root.identity if existing == root.path else plan.parent_identity if existing == cwd else None
                    pinned, _ = stack.enter_context(pinned_root(existing, expected))
                    identity = pinned.identity_for(existing)
                    identities[str(existing)] = {"volume_serial": identity.volume_or_device, "file_index": identity.file_id}
            elif str(existing) not in identities:
                stack.enter_context(pinned_root(existing.parent))
                _, identity = stack.enter_context(_pin_file(existing))
                identities[str(existing)] = identity
        return {"protocol": PROTOCOL, "host_pid": os.getpid(), "authority_epoch": authority_epoch,
            "install_epoch": self.install_epoch, "policy_sha256": self.policy_sha256,
            "executable": str(self.shell), "cwd": str(cwd),
            "scratch": str(scratch), "read_roots": list(map(str, read)), "write_roots": list(map(str, write)),
            "deny_roots": list(map(str, dict.fromkeys(denied))), "protected_roots": list(map(str, self.protected)),
            "identities": identities,
            "args": ["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand",
                     base64.b64encode(arguments["command"].encode("utf-16-le")).decode("ascii")],
            "env": {"PATH": os.pathsep.join(map(str, path_entries)), "SystemRoot": str(self.system.parent),
                    "WINDIR": str(self.system.parent), "COMSPEC": str(self.system / "cmd.exe"),
                    "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL", "GIT_OPTIONAL_LOCKS": "0",
                    "GIT_TERMINAL_PROMPT": "0", "GIT_PAGER": "cat", "PSModulePath": str(self.shell.parent / "Modules")},
            "timeout_ms": int(arguments.get("timeout_ms", 30_000)), "max_output_bytes": _OUT_BYTES}

    def run(self, context, plan, arguments, *, effect_id, assert_current, is_cancelled):
        from .engineering import EngineeringResult

        authority_epoch = digest([context.permission_revision, plan.revision(), digest(arguments), effect_id])
        launched = False
        try:
            with tempfile.TemporaryDirectory(prefix="yichen-command-", dir=self.scratch_parent) as directory:
                with self._verified_helper(), ExitStack() as stack:
                    payload = self._request(stack, plan, arguments, Path(directory), authority_epoch)
                    assert_current()
                    launched = True
                    value = self._exchange("run", payload, timeout=payload["timeout_ms"] / 1000 + 10,
                                           cancellation=is_cancelled)
        except STORAGE_FAILURES as error:
            # After an accepted launch a helper cleanup or transport loss does
            # not make project changes disappear. The attempt must be fenced.
            if not launched:
                raise EngineeringUnavailable("engineering_sandbox_unavailable") from error
            raise FrameworkError("engineering_command_result_unknown") from error
        status = value["status"]
        if status in {"policy_denied", "sandbox_unavailable"}:
            raise EngineeringUnavailable("engineering_" + status)
        if not self._evidence(value, "executed"):
            if status == "cancelled" and is_cancelled():
                raise EngineeringUnavailable("engineering_cancelled")
            raise FrameworkError("engineering_command_result_unknown")
        if (value.get("authority_epoch") != authority_epoch or value.get("install_epoch") != self.install_epoch
                or value.get("policy_sha256") != self.policy_sha256):
            raise FrameworkError("engineering_command_result_unknown")
        if status not in {"exited", "timed_out", "output_limited", "cancelled"}:
            raise FrameworkError("engineering_command_result_unknown")
        try:
            out = [base64.b64decode(value[key], validate=True) for key in ("stdout_b64", "stderr_b64")]
            if sum(map(len, out)) > _OUT_BYTES or (status == "exited" and type(value.get("exit_code")) is not int):
                raise ValueError("invalid helper output")
        except (KeyError, TypeError, ValueError, binascii.Error) as error:
            raise FrameworkError("engineering_command_result_unknown") from error
        # Windows PowerShell -EncodedCommand may write native stderr as CLIXML.
        # Treat it as bounded data; never interpret or execute that stream.
        result = {"status": status, "exit_code": value.get("exit_code"), "stdout": out[0].decode("utf-8", "replace"),
                  "stderr": out[1].decode("utf-8", "replace"), "sandbox": "windows_codex_elevated",
                  "possible_project_changes": arguments.get("access", "read") == "write"}
        return EngineeringResult(result, "engineering-command:" + digest([effect_id, status, result["exit_code"]]))
