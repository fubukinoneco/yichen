"""Explicit current-user shell execution for the native Workbench owner."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import stat

from core.shared.windows_host_command import (
    WINDOWS_HOST_COMMAND_BACKEND, assert_windows_host_available, run_windows_host_command,
)
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown
from core.shared.windows_mxc_installation import windows_system_directory
from core.shared.windows_mxc_paths import comparison_path
from core.shared.windows_powershell import IDENTITY, PowerShellRuntime, powershell_argv, powershell_environment

from .contracts import FrameworkError
from .engineering_files import pinned_root
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES, digest


_OUTPUT_LIMIT = 8 * 1024
_FIXED_DIAGNOSTICS = {
    "$PSVersionTable.PSVersion.ToString()": "powershell_version",
    "$PWD.Path": "working_directory_metadata",
}


@dataclass(frozen=True, slots=True)
class HostCommandLaunch:
    argv: tuple[str, ...]
    cwd: Path
    timeout_ms: int
    shell_identity: tuple[int, ...]
    environment: tuple[tuple[str, str], ...]
    diagnostic: str | None = None

    def revision(self):
        return digest([WINDOWS_HOST_COMMAND_BACKEND, IDENTITY, self.argv, str(self.cwd), self.timeout_ms,
                       self.shell_identity, self.environment, _OUTPUT_LIMIT, self.diagnostic])


class HostCommands:
    def __init__(self, system, protected_roots, *, runtime):
        self.system = system
        self.runtime = runtime
        self.shell = runtime.executable
        self.protected = tuple(map(comparison_path, protected_roots))

    @classmethod
    def discover(cls, *, resource_root, protected_roots):
        try:
            assert_windows_host_available()
            runtime = PowerShellRuntime.discover(resource_root)
            return None if runtime is None else cls(windows_system_directory(), protected_roots, runtime=runtime)
        except (MxcNotStarted, FrameworkError, *STORAGE_FAILURES):
            return None

    def _shell_identity(self):
        info = self.shell.lstat()
        if (not self.shell.is_absolute() or not stat.S_ISREG(info.st_mode)
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise EngineeringUnavailable("engineering_host_command_unavailable")
        return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns

    def plan(self, root, cwd, other_projects, arguments):
        command = arguments["command"]
        try:
            argv = powershell_argv(self.shell, command)
        except ValueError as error:
            raise EngineeringUnavailable("engineering_arguments_invalid") from error
        path, current = comparison_path(root.path), comparison_path(cwd)
        if not current.is_relative_to(path) or path.parent == path:
            raise EngineeringUnavailable("engineering_path_outside_grant")
        if any(path.is_relative_to(item) or item.is_relative_to(path) for item in self.protected):
            raise EngineeringUnavailable("engineering_protected_path")
        if any(path.is_relative_to(comparison_path(item)) for item in other_projects):
            raise EngineeringUnavailable("engineering_path_outside_grant")
        try:
            self.runtime.prepare()
        except (MxcNotStarted, OSError) as error:
            raise EngineeringUnavailable("engineering_host_command_unavailable") from error
        environment = powershell_environment(self.shell, self.system)
        git = Path(self.system.anchor) / "Program Files" / "Git" / "bin"
        if (git / "git.exe").is_file():
            environment["PATH"] += ";" + str(git)
        environment.update(PATHEXT=".EXE", GIT_TERMINAL_PROMPT="0", GIT_PAGER="cat")
        return HostCommandLaunch(argv, current, int(arguments.get("timeout_ms", 30_000)),
                                 self._shell_identity(), tuple(environment.items()), _FIXED_DIAGNOSTICS.get(command))

    @staticmethod
    def preview(root, launch, arguments):
        return {"operation": "run_unsandboxed_command", "backend": WINDOWS_HOST_COMMAND_BACKEND,
                "project_root": str(comparison_path(root.path)), "working_directory": str(launch.cwd),
                "shell": launch.argv[0], "command": arguments["command"], "timeout_ms": launch.timeout_ms,
                "network": "current_windows_user", "filesystem": "current_windows_user", "admin_elevation": False,
                "command_writes_have_no_text_backup": True}

    def run(self, plan, *, effect_id, assert_current, is_cancelled):
        from .engineering import EngineeringResult

        launch = plan.host_command
        if (type(launch) is not HostCommandLaunch or launch.revision() != plan.command_revision
                or launch.argv[0] != str(self.shell)):
            raise EngineeringUnavailable("engineering_denied")
        completed = False
        try:
            with (pinned_root(plan.root.path, plan.root.identity) as (root_hold, _),
                  pinned_root(plan.path, plan.parent_identity) as (cwd_hold, _),
                  self.runtime.verified()):
                def before_resume():
                    root_hold.verify_live_epoch_hold()
                    cwd_hold.verify_live_epoch_hold()
                    if self._shell_identity() != launch.shell_identity:
                        raise EngineeringUnavailable("engineering_path_changed")
                    assert_current()

                result = run_windows_host_command(launch.argv, cwd=launch.cwd, timeout_ms=launch.timeout_ms,
                    output_limit=_OUTPUT_LIMIT, environment=dict(launch.environment),
                    assert_current=before_resume, is_cancelled=is_cancelled)
                completed = True
        except MxcNotStarted as error:
            reason = ("engineering_cancelled" if str(error) == "cancelled_before_dispatch"
                      else "engineering_host_command_unavailable")
            raise EngineeringUnavailable(reason) from error
        except MxcResultUnknown as error:
            raise FrameworkError("engineering_command_result_unknown") from error
        except STORAGE_FAILURES as error:
            if completed:
                raise FrameworkError("engineering_command_result_unknown") from error
            raise EngineeringUnavailable("engineering_host_command_unavailable") from error
        status = "output_limited" if result.status == "exited" and result.output_limited else result.status
        return EngineeringResult({"status": status, "exit_code": result.exit_code, "stdout": result.stdout,
            "stderr": result.stderr, "backend": WINDOWS_HOST_COMMAND_BACKEND, "sandbox": "none",
            "possible_project_changes": True}, "engineering-command:" + digest([effect_id, status, result.exit_code]))
