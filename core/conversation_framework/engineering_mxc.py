"""Workbench command-policy adapter; the existing framework owns every grant and approval."""

from __future__ import annotations

from pathlib import Path

from core.shared.windows_command_tools import TOOLSET_ID
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown, MxcScope
from core.shared.windows_mxc_installation import (
    MXC_PROTOCOL, MXC_SOURCE, MxcHost, compact_protected_roots, load_packaged_mxc, packaged_slot,
)
from core.shared.windows_mxc_paths import comparison_path
from core.shared.windows_powershell import IDENTITY, PowerShellRuntime, powershell_argv

from .contracts import FrameworkError
from .engineering_files import pinned_root
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES, digest


_BACKEND = "windows_codex_mxc"
_OUT_BYTES = 8 * 1024
_PROJECT_DENIES = (".agents", ".aws", ".codex", ".ssh", ".env", "runtime_state", "runtime_traces",
    "channels.json", "search_channels.json", "credentials.json", "core/llm_core/config",
    "core/beichen_hub/sequence_protocol", "core/yichen_llm_workbench/config")
_UNAVAILABLE = (MxcNotStarted, MxcResultUnknown, *STORAGE_FAILURES, ValueError, TypeError, RuntimeError)


def managed_workspace_parent(roots) -> Path | None:
    try:
        host = MxcHost.discover(getattr(roots, "resource_root", None), roots.data_root, "llm-workbench")
        return None if host is None else host.workspace_root / "workbench"
    except _UNAVAILABLE:
        return None


class MxcCommands:
    def __init__(self, host: MxcHost, protected_roots: tuple[Path, ...], runtime: PowerShellRuntime):
        self.host = host
        self.runtime = runtime
        self.shell = runtime.executable
        self.protected = compact_protected_roots(tuple(comparison_path(path) for path in protected_roots))

    @classmethod
    def discover(cls, *, resource_root, data_root, protected_roots):
        try:
            host = MxcHost.discover(resource_root, data_root, "llm-workbench")
            runtime = PowerShellRuntime.discover(resource_root) if host is not None else None
            if host is not None and runtime is not None:
                commands = cls(host, protected_roots, runtime)
                host.probe(commands.protected)
                return commands
        except _UNAVAILABLE:
            return None
        return None

    @classmethod
    def installed_status(cls, *, resource_root, active):
        slot = packaged_slot(resource_root)
        if slot is None or not slot.exists():
            return None
        state, reason = "failed", "codex_mxc_unavailable"
        try:
            installation = load_packaged_mxc(resource_root)
            if (installation is not None and isinstance(active, cls)
                    and active.host.installation.digest == installation.digest):
                active.host.probe(active.protected)
                state, reason = "available", "codex_mxc_ready"
        except MxcNotStarted as error:
            reason = {
                "sandbox_platform_unsupported": "unsupported_platform",
                "sandbox_artifact_unverified": "command_helper_unverified",
            }.get(str(error), reason)
        except _UNAVAILABLE:
            pass
        return {"protocol": MXC_PROTOCOL, "codex_commit": MXC_SOURCE, "state": state, "reason": reason}

    def plan(self, context, root, cwd, other_projects, arguments):
        del context
        command = arguments["command"]
        try:
            powershell_argv(self.shell, command)
        except ValueError as error:
            raise EngineeringUnavailable("engineering_arguments_invalid") from error
        path, current = comparison_path(root.path), comparison_path(cwd)
        if not current.is_relative_to(path) or path.parent == path:
            raise EngineeringUnavailable("engineering_path_outside_grant")
        if any(path.is_relative_to(item) or item.is_relative_to(path) for item in self.protected):
            raise EngineeringUnavailable("engineering_protected_path")
        if any(path.is_relative_to(comparison_path(item)) for item in other_projects):
            raise EngineeringUnavailable("engineering_path_outside_grant")

    def revision(self):
        return digest([MXC_PROTOCOL, MXC_SOURCE, self.host.installation.digest, TOOLSET_ID,
                       IDENTITY, str(self.shell), list(map(str, self.protected))])

    def preview(self, root, cwd, arguments):
        return {"operation": "run_sandboxed_command", "project_root": str(root.path), "working_directory": str(cwd),
                "shell": str(self.shell), "command": arguments["command"], "network": "codex_profile_disabled",
                "ordinary_reads": "workspace_and_runtime", "protected_reads": "denied",
                "access": arguments.get("access", "read"), "timeout_ms": int(arguments.get("timeout_ms", 30_000)),
                "command_writes_have_no_text_backup": True, "backend": _BACKEND}

    def run(self, context, plan, arguments, *, effect_id, assert_current, is_cancelled):
        from .engineering import EngineeringResult

        root, cwd = comparison_path(plan.root.path), comparison_path(plan.path)
        project_denies = tuple(root / name for name in _PROJECT_DENIES if (root / name).parent.is_dir())
        git_metadata = root / ".git"
        if git_metadata.is_file():
            project_denies += (git_metadata,)
        access = arguments.get("access", "read")
        peer = self.host.workspace_root / "beichen"
        protected = self.protected + ((peer,) if peer.parent.is_dir() else ())
        scope = MxcScope(root, cwd, access, protected,
                         tuple(comparison_path(path) for path in plan.other_projects) + project_denies)
        environment = {"COMSPEC": str(self.host.system / "cmd.exe"),
                       "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL", "GIT_OPTIONAL_LOCKS": "0",
                       "GIT_TERMINAL_PROMPT": "0", "GIT_PAGER": "cat"}
        completed = False
        try:
            with pinned_root(plan.root.path, plan.root.identity) as (root_hold, _), pinned_root(plan.path, plan.parent_identity) as (cwd_hold, _):
                def before_dispatch():
                    assert_current()
                    root_hold.verify_live_epoch_hold()
                    cwd_hold.verify_live_epoch_hold()

                result = self.host.run_powershell(self.runtime, scope, arguments["command"],
                                       use_base_tools=True, environment=environment,
                                       timeout_ms=int(arguments.get("timeout_ms", 30_000)),
                                       output_limit=_OUT_BYTES, assert_current=before_dispatch, is_cancelled=is_cancelled)
                completed = True
        except MxcNotStarted as error:
            reason = "engineering_cancelled" if str(error) == "cancelled_before_dispatch" else "engineering_sandbox_unavailable"
            raise EngineeringUnavailable(reason) from error
        except MxcResultUnknown as error:
            raise FrameworkError("engineering_command_result_unknown") from error
        except STORAGE_FAILURES as error:
            if completed:
                raise FrameworkError("engineering_command_result_unknown") from error
            raise EngineeringUnavailable("engineering_sandbox_unavailable") from error
        status = "output_limited" if result.status == "exited" and result.output_limited else result.status
        return EngineeringResult({"status": status, "exit_code": result.exit_code, "stdout": result.stdout,
            "stderr": result.stderr, "sandbox": _BACKEND, "possible_project_changes": access == "write"},
            "engineering-command:" + digest([effect_id, status, result.exit_code]))
