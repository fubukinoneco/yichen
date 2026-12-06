"""Beichen's existing Git and test profiles on the shared native command backend."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import stat

from core.shared.controlled_process import ProcessResult
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown, MxcScope
from core.shared.windows_mxc_installation import MxcHost, compact_protected_roots
from core.shared.windows_mxc_paths import pinned_directory

from ...errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED, HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_FAILED, HUB_ENGINEERING_PROCESS_TIMEOUT, HubRuntimeError,
)
from .commands import EngineeringCommandService
from .scope import EngineeringScopeResolver
from .test_profiles import EngineeringTestService


def profile_workspace(workspace_root: Path, data_root: Path) -> Path:
    profile_owner = hashlib.sha256(os.path.normcase(str(data_root.resolve(strict=True))).encode("utf-8")).hexdigest()[:32]
    return workspace_root / "beichen" / profile_owner


def profile_executable(workspace: Path, system: Path, *, test_profiles: bool) -> Path:
    return (workspace / ".venv" / "Scripts" / "python.exe" if test_profiles
            else Path(system.anchor) / "Program Files" / "Git" / "bin" / "git.exe")


class MxcProfileService:
    def __init__(self, config, *, data_root: Path, resource_root: Path | None,
                 protected_roots: tuple[Path, ...], test_profiles: bool):
        self.config = config
        self.data_root = data_root
        self.resource_root = resource_root
        self.protected_roots = protected_roots
        self.test_profiles = test_profiles

    def run(self, profile, parameters, context, *, authorize_workspace_write=lambda: False):
        try:
            host = MxcHost.discover(self.resource_root, self.data_root, "beichen")
            if host is None:
                raise MxcNotStarted("sandbox_runtime_unavailable")
            workspace = profile_workspace(host.workspace_root, self.data_root)
            protected = compact_protected_roots((host.app_data, host.installation.slot.parent, *self.protected_roots))
            if any(workspace.is_relative_to(path) or path.is_relative_to(workspace) for path in protected):
                raise MxcNotStarted("sandbox_workspace_conflicts_with_protected_path")
            runner = _ProfileRunner(host, workspace, protected, context, test_profiles=self.test_profiles,
                output_limit=self.config.max_process_output_bytes,
                git_write_check=authorize_workspace_write if not self.test_profiles and authorize_workspace_write() else None)
            runner.assert_current()
            with pinned_directory(workspace, create=True) as verify_workspace:
                runner.verify_workspace = verify_workspace
                resolver = EngineeringScopeResolver(self.config, project_root=workspace, workspace_root=workspace)
                service = EngineeringTestService if self.test_profiles else EngineeringCommandService
                # Resolve profile path parameters against the exact cwd used by
                # the process, not the separate private file/tool data root.
                with resolver.operation(context, process=True):
                    return service(resolver, runner, self.config).run(profile, parameters, context)
        except MxcNotStarted as error:
            cancelled = str(error) == "cancelled_before_dispatch"
            raise HubRuntimeError(HUB_ENGINEERING_PROCESS_CANCELLED if cancelled else HUB_ENGINEERING_PROCESS_FAILED,
                "The command stopped before it was dispatched." if cancelled else "The configured Windows command profile is unavailable.",
                details={"outcome": "not_started", "reason": str(error), "disposition": "no_effect"}) from error
        except MxcResultUnknown as error:
            raise HubRuntimeError(HUB_ENGINEERING_PROCESS_FAILED,
                "The command result is unknown. Do not replay the command.", details={"outcome": "unknown"}) from error
        except (OSError, ValueError) as error:
            # Pin/scope errors cannot be mistaken for an ordinary command escape.
            raise HubRuntimeError(HUB_ENGINEERING_PROCESS_FAILED,
                "The Windows command workspace could not be verified.", details={"outcome": "unavailable"}) from error


class _ProfileRunner:
    def __init__(self, host, workspace, protected, context, *, test_profiles, output_limit, git_write_check):
        self.host = host
        self.workspace = workspace
        self.protected = protected
        self.context = context
        self.output_limit = output_limit
        self.test_profiles = test_profiles
        self.git_write_check = git_write_check
        self.access = "write" if test_profiles or git_write_check is not None else "read"
        self.executable = profile_executable(workspace, host.system, test_profiles=test_profiles)
        self.verify_workspace = lambda: None

    def check_executable(self):
        executable = self.executable
        if not executable.is_file() or executable.resolve(strict=True) != executable:
            reason = "sandbox_project_python_unavailable" if self.test_profiles else "sandbox_git_unavailable"
            raise MxcNotStarted(reason)
        info = executable.lstat()
        if info.st_nlink != 1 or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise MxcNotStarted("sandbox_tool_runtime_unverified")

    def assert_current(self):
        if self.context.is_cancelled() or self.context.begin_effect() is not None:
            raise MxcNotStarted("cancelled_before_dispatch")
        if self.git_write_check is not None and not self.git_write_check():
            raise MxcNotStarted("sandbox_workspace_write_revoked")
        self.verify_workspace()

    def run(self, argv, *, cwd, timeout_seconds, cancellation_check, environment=None, output_limit_bytes=None):
        if cwd != self.workspace:
            raise MxcNotStarted("sandbox_workspace_changed")
        bundled_python = None
        if self.test_profiles and tuple(argv[1:3]) == ("-m", "compileall"):
            try:
                self.executable.lstat()
            except FileNotFoundError:
                bundled_python = self.host.bundled_python()
        if bundled_python is None:
            self.check_executable()
        executable = bundled_python or self.executable
        paths = (self.host.system, self.executable.parent) if bundled_python is None else (self.host.system,)
        env = {**(environment or {}), "PATH": ";".join(map(str, paths))}
        if not self.test_profiles:
            env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="NUL", GIT_TERMINAL_PROMPT="0")
        # Keep the original profile's argv, but the host alone locates its
        # executable. A frozen Python sidecar is not a test interpreter.
        command = (str(executable), *argv[1:])
        peer = self.host.workspace_root / "workbench"
        protected = self.protected + ((peer,) if peer.parent.is_dir() else ())
        result = self.host.run(MxcScope(self.workspace, cwd, self.access, protected), command,
            timeout_ms=max(1, min(600_000, int(timeout_seconds * 1000))),
            output_limit=self.output_limit if output_limit_bytes is None else min(output_limit_bytes, self.output_limit),
            is_cancelled=cancellation_check, assert_current=self.assert_current, use_base_tools=True, environment=env)
        codes = {"cancelled": HUB_ENGINEERING_PROCESS_CANCELLED, "timed_out": HUB_ENGINEERING_PROCESS_TIMEOUT}
        if result.status in codes or result.output_limited:
            code = codes.get(result.status, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED)
            raise HubRuntimeError(code, "The sandboxed command reached its execution limit.", details={
                "outcome": result.status if result.status in codes else "output_limit_exceeded",
                "exit_code": result.exit_code, "stdout": result.stdout, "stderr": result.stderr,
                "duration_seconds": result.duration_seconds,
            })
        return ProcessResult("completed", result.exit_code, result.stdout, result.stderr, result.duration_seconds)

