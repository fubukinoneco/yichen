"""Explicit ordinary-user Windows execution for existing engineering profiles."""

from __future__ import annotations

from contextlib import nullcontext
from pathlib import Path
import stat

from core.shared.controlled_process import ProcessResult
from core.shared.windows_host_command import (
    WINDOWS_HOST_COMMAND_BACKEND, assert_windows_host_available, run_windows_host_command,
)
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown, MxcScope
from core.shared.windows_mxc_installation import (
    MxcHost, _existing_plain, _pinned_file, application_data_root, compact_protected_roots,
    default_command_workspace_root, packaged_slot,
    windows_local_appdata, windows_system_directory,
)
from core.shared.windows_mxc_paths import pinned_directory
from core.shared.windows_powershell import IDENTITY, PowerShellRuntime, powershell_argv, powershell_environment

from ...contracts import CapabilityPolicyDecision, CapabilityPolicyOutcome, canonical_json_hash, utc_now
from ...contracts.capability import HostCommandPlan
from ...errors import (
    HUB_CAPABILITY_EXECUTION_UNCERTAIN, HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED,
    HUB_ENGINEERING_HOST_LOCAL_REQUIRED, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
    HUB_ENGINEERING_PROCESS_CANCELLED, HUB_ENGINEERING_PROCESS_FAILED,
    HUB_ENGINEERING_PROCESS_TIMEOUT, HubRuntimeError,
)
from ..execution_evidence import ToolEffectReceipt
from ..host_command_approval import TERMINAL_APPROVAL_SCOPE, local_host_command_scope
from ..provider import CapabilityHandlerResult
from .commands import EngineeringCommandService
from .directory_access import validate_path_spelling
from .mxc_profiles import profile_executable, profile_workspace
from .scope import EngineeringScopeResolver
from .test_profiles import EngineeringTestService


TERMINAL_TIMEOUT_SECONDS = 60.0
POWERSHELL_PROFILE = "powershell7"


class WindowsHostProfileService:
    execution = "unsandboxed"

    def __init__(self, config, *, data_root: Path, resource_root: Path | None,
                 protected_roots: tuple[Path, ...], test_profiles: bool) -> None:
        self.config, self.data_root, self.resource_root = config, data_root, resource_root
        self.protected_roots, self.test_profiles = protected_roots, test_profiles

    def evaluate(self, request, definition, context) -> CapabilityPolicyDecision:
        if not request.is_host_command():
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        if local_host_command_scope(context) is None:
            return CapabilityPolicyDecision(
                outcome=CapabilityPolicyOutcome.DENY, code=HUB_ENGINEERING_HOST_LOCAL_REQUIRED,
                message="Native command profiles require a verified local desktop conversation.",
            )
        try:
            self._assert_available()
            plan = self._plan(request.arguments, context)
        except MxcNotStarted as error:
            raise _not_started(str(error), self.execution) from error
        except (OSError, ValueError) as error:
            raise _not_started("host_command_workspace_or_tool_unavailable", self.execution) from error
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code=HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED,
            message="Native Windows command execution requires local approval.",
            confirmation_subject=f"{'沙盒' if plan.execution == 'sandboxed' else '非沙盒'} Windows 命令：{plan.profile}",
            host_command_plan=plan,
        )

    def _assert_available(self) -> None:
        assert_windows_host_available()

    def _runtime_hold(self):
        return nullcontext()

    def _paths(self) -> tuple[Path, Path, Path]:
        app_data = application_data_root(self.data_root, "beichen")
        slot = packaged_slot(self.resource_root)
        protected = (app_data, *self.protected_roots)
        if slot is not None:
            protected += (slot.parent.parent,)
        base = default_command_workspace_root(local_appdata=windows_local_appdata(),
            data_root=app_data, protected=protected)
        cwd = profile_workspace(base, self.data_root)
        system = windows_system_directory()
        return cwd, profile_executable(cwd, system, test_profiles=self.test_profiles), system

    def _environment(self, executable: Path, system: Path) -> dict[str, str]:
        environment = {"PATH": f"{system};{executable.parent}"}
        if not self.test_profiles:
            environment.update(EngineeringCommandService._git_environment(), GIT_CONFIG_NOSYSTEM="1",
                               GIT_CONFIG_GLOBAL="NUL", GIT_TERMINAL_PROMPT="0")
        return environment

    def _command_timeout(self) -> float:
        return self.config.command_timeout_seconds

    def _plan(self, arguments, context) -> HostCommandPlan:
        cwd, executable, system = self._paths()
        directory_info, file_info = cwd.lstat(), executable.lstat()
        if (
            not stat.S_ISDIR(directory_info.st_mode) or not stat.S_ISREG(file_info.st_mode)
            or file_info.st_nlink != 1 or cwd.resolve(strict=True) != cwd or executable.resolve(strict=True) != executable
            or any(getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                   for info in (directory_info, file_info))
        ):
            raise MxcNotStarted("host_command_workspace_or_tool_unverified")
        resolver = EngineeringScopeResolver(self.config, project_root=cwd, workspace_root=cwd)
        profile = arguments["test_profile" if self.test_profiles else "command_profile"]
        parameters = arguments.get("parameters", {})
        with resolver.operation(context, process=True):
            if self.test_profiles:
                commands, stop_on_failure = EngineeringTestService(resolver, None, self.config).command_plan(
                    profile, parameters, context)
            else:
                commands = (EngineeringCommandService(resolver, None, self.config).command(profile, parameters, context),)
                stop_on_failure = True
        runtime_sha256 = canonical_json_hash({
            "cwd": (directory_info.st_dev, directory_info.st_ino),
            "executable": (file_info.st_dev, file_info.st_ino, file_info.st_size,
                           file_info.st_mtime_ns, file_info.st_ctime_ns),
            "environment": self._environment(executable, system),
        })
        return HostCommandPlan(profile=profile, cwd=str(cwd),
            argv=tuple((str(executable), *command[1:]) for command in commands),
            stop_on_failure=stop_on_failure, runtime_sha256=runtime_sha256)

    def _approved(self, arguments, context):
        plan, assert_authorized = context.approved_host_command, context.assert_host_command_authorized
        request = context.current_execution_request
        if (plan is None or plan.execution != self.execution or assert_authorized is None
                or request is None or not request.is_host_command()
                or request.execution_id != context.current_execution_id or request.arguments != arguments):
            raise _not_started("host_command_approval_missing", self.execution)
        return plan, assert_authorized, request

    def execute(self, arguments, context) -> CapabilityHandlerResult:
        plan, assert_authorized, request = self._approved(arguments, context)
        runner = None
        cwd, executable = Path(plan.cwd), Path(plan.argv[0][0])
        try:
            with (self._runtime_hold(), pinned_directory(cwd) as verify_cwd,
                  pinned_directory(executable.parent) as verify_executable_parent,
                  _pinned_file(executable)):
                def assert_current() -> None:
                    verify_cwd()
                    verify_executable_parent()
                    try:
                        current_plan = self._plan(arguments, context)
                    except (OSError, ValueError, HubRuntimeError, MxcNotStarted) as error:
                        raise MxcNotStarted("host_command_plan_changed") from error
                    if current_plan != plan:
                        raise MxcNotStarted("host_command_plan_changed")
                    assert_authorized()

                # Check before creating even the suspended process; the backend
                # checks again at the irreversible thread-resume boundary.
                assert_current()
                runner = _HostProfileRunner(self.config, assert_current,
                    self._environment(executable, windows_system_directory()))
                if self.test_profiles:
                    resolver = EngineeringScopeResolver(self.config, project_root=cwd, workspace_root=cwd)
                    output = EngineeringTestService(resolver, runner, self.config).run_plan(
                        plan.profile, plan.argv, plan.stop_on_failure, context)
                else:
                    result = runner.run(plan.argv[0], cwd=cwd, timeout_seconds=self._command_timeout(),
                        cancellation_check=context.is_cancelled)
                    output = {"command_profile": plan.profile, **result.to_dict()}
        except MxcNotStarted as error:
            if runner is not None and runner.completed:
                raise HubRuntimeError(HUB_ENGINEERING_PROCESS_FAILED,
                    "An earlier command ran before this Windows profile was stopped. Do not replay it.",
                    details={"execution": "unsandboxed", "outcome": "partial", "reason": str(error),
                             "effect_started": True}) from error
            raise _not_started(str(error)) from error
        except MxcResultUnknown as error:
            raise _unknown() from error
        except (OSError, ValueError) as error:
            if runner is not None and runner.completed:
                raise _unknown() from error
            raise _not_started("host_command_workspace_or_tool_unverified") from error
        output.update(execution="unsandboxed", execution_backend=WINDOWS_HOST_COMMAND_BACKEND,
                      command_preview_sha256=plan.digest)
        execution_id = request.execution_id
        return CapabilityHandlerResult(output=output, effect_receipt=ToolEffectReceipt(
            receipt_id=f"{execution_id}:windows-host", owner_id="beichen.engineering", effect_identity=plan.digest,
            committed_at=utc_now(), result_hash=canonical_json_hash(output),
        ))


class WindowsTerminalService(WindowsHostProfileService):
    def __init__(self, config, resource_root: Path | None) -> None:
        self.config = config
        self.test_profiles = False
        self.resource_root = resource_root
        self._runtime = None

    def _bundled(self):
        if self._runtime is None:
            self._runtime = PowerShellRuntime.discover(self.resource_root)
        if self._runtime is None:
            raise MxcNotStarted("terminal_powershell_7_runtime_missing")
        return self._runtime

    def _runtime_hold(self):
        return self._bundled().verified()

    def _environment(self, executable: Path, system: Path) -> dict[str, str]:
        return powershell_environment(executable, system)

    def _command_timeout(self) -> float:
        return TERMINAL_TIMEOUT_SECONDS

    def _plan(self, arguments, context) -> HostCommandPlan:
        return self._plan_for(validate_path_spelling(arguments["cwd"]), arguments["command"])

    def _plan_for(self, cwd: Path, script: str, *, sandbox_access=None, sandbox_revision=None) -> HostCommandPlan:
        if cwd == cwd.parent:
            raise MxcNotStarted("terminal_invalid_command_or_directory")
        try:
            executable = self._bundled().prepare()
            file_info = _existing_plain(executable)
        except FileNotFoundError as error:
            raise MxcNotStarted("terminal_powershell_7_runtime_missing") from error
        try:
            argv = powershell_argv(executable, script)
        except ValueError as error:
            raise MxcNotStarted(str(error)) from error
        directory_info = _existing_plain(cwd)
        if (not stat.S_ISDIR(directory_info.st_mode) or not stat.S_ISREG(file_info.st_mode)
                or file_info.st_nlink != 1 or not executable.is_absolute()
                or cwd.resolve(strict=True) != cwd or executable.resolve(strict=True) != executable):
            raise MxcNotStarted("terminal_directory_or_powershell_unverified")
        system = windows_system_directory()
        runtime_sha256 = canonical_json_hash({
            "release": IDENTITY, "sandbox": sandbox_revision,
            "cwd": (directory_info.st_dev, directory_info.st_ino),
            "executable": (file_info.st_dev, file_info.st_ino, file_info.st_size,
                           file_info.st_mtime_ns, file_info.st_ctime_ns),
            "environment": self._environment(executable, system),
        })
        return HostCommandPlan(profile=POWERSHELL_PROFILE, cwd=str(cwd), stop_on_failure=True, argv=(argv,),
            runtime_sha256=runtime_sha256, approval_scope=TERMINAL_APPROVAL_SCOPE,
            execution=self.execution, sandbox_access=sandbox_access)


class WindowsSandboxTerminalService(WindowsTerminalService):
    execution = "sandboxed"

    def __init__(self, config, *, data_root, resource_root, protected_roots):
        super().__init__(config, resource_root)
        self.data_root, self.protected_roots = data_root, protected_roots

    def _assert_available(self) -> None:
        # The sandbox has its own launcher and must not use the host launcher.
        pass

    def _scope(self, arguments) -> tuple[MxcHost, MxcScope]:
        host = MxcHost.discover(self.resource_root, self.data_root, "beichen")
        if host is None:
            raise MxcNotStarted("sandbox_runtime_unavailable")
        profile = profile_workspace(host.workspace_root, self.data_root)
        workspace = profile.parent / ("terminal-" + profile.name)
        protected = compact_protected_roots((host.app_data, host.program, *self.protected_roots,
                                            host.workspace_root / "workbench", profile))
        if any(workspace.is_relative_to(path) or path.is_relative_to(workspace) for path in protected):
            raise MxcNotStarted("sandbox_workspace_conflicts_with_protected_path")
        relative = EngineeringScopeResolver._normalize_relative(arguments.get("cwd", "."))
        with pinned_directory(workspace, create=True):
            cwd = workspace / relative
            with pinned_directory(cwd):
                return host, MxcScope(workspace, cwd, arguments.get("access", "read"), protected)

    def _plan(self, arguments, context) -> HostCommandPlan:
        host, scope = self._scope(arguments)
        return self._plan_for(scope.cwd, arguments["command"], sandbox_access=scope.access,
                              sandbox_revision=(host.installation.digest, str(scope.workspace), host.base_tools_identity))

    def execute(self, arguments, context) -> CapabilityHandlerResult:
        plan, assert_authorized, request = self._approved(arguments, context)
        result = None
        try:
            host, scope = self._scope(arguments)
            with pinned_directory(scope.workspace) as verify_root, pinned_directory(scope.cwd) as verify_cwd:
                def assert_current():
                    verify_root()
                    verify_cwd()
                    if self._plan_for(scope.cwd, arguments["command"], sandbox_access=scope.access,
                                      sandbox_revision=(host.installation.digest, str(scope.workspace), host.base_tools_identity)) != plan:
                        raise MxcNotStarted("host_command_plan_changed")
                    assert_authorized()

                result = host.run_powershell(self._bundled(), scope, arguments["command"],
                    timeout_ms=int(TERMINAL_TIMEOUT_SECONDS * 1000), output_limit=self.config.max_process_output_bytes,
                    assert_current=assert_current, is_cancelled=context.is_cancelled, use_base_tools=True)
        except MxcResultUnknown as error:
            raise _unknown(self.execution) from error
        except (MxcNotStarted, OSError, ValueError) as error:
            if result is not None:
                raise _unknown(self.execution) from error
            reason = str(error) if isinstance(error, MxcNotStarted) else "sandbox_workspace_or_tool_unverified"
            raise _not_started(reason, self.execution) from error
        codes = {"cancelled": HUB_ENGINEERING_PROCESS_CANCELLED, "timed_out": HUB_ENGINEERING_PROCESS_TIMEOUT}
        if result.status in codes or result.output_limited:
            code = codes.get(result.status, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED)
            raise HubRuntimeError(code, "The sandboxed command reached its execution limit.",
                details={"execution": self.execution, "effect_started": True,
                         "outcome": result.status if result.status in codes else "output_limit_exceeded",
                         "exit_code": result.exit_code, "stdout": result.stdout, "stderr": result.stderr,
                         "duration_seconds": result.duration_seconds})
        output = {"command_profile": plan.profile, "execution": self.execution, "execution_backend": "codex_mxc",
                  "sandbox_access": scope.access, "command_preview_sha256": plan.digest,
                  **ProcessResult("completed", result.exit_code, result.stdout, result.stderr, result.duration_seconds).to_dict()}
        return CapabilityHandlerResult(output=output, effect_receipt=ToolEffectReceipt(
            receipt_id=f"{request.execution_id}:windows-sandbox", owner_id="beichen.engineering",
            effect_identity=plan.digest, committed_at=utc_now(), result_hash=canonical_json_hash(output)))


class _HostProfileRunner:
    def __init__(self, config, assert_current, environment):
        self.config, self.assert_current, self.environment = config, assert_current, environment
        self.completed = 0

    def run(self, argv, *, cwd, timeout_seconds, cancellation_check, output_limit_bytes=None):
        limit = self.config.max_process_output_bytes
        result = run_windows_host_command(argv, cwd=cwd,
            timeout_ms=max(1, min(600_000, int(timeout_seconds * 1000))),
            output_limit=limit if output_limit_bytes is None else min(output_limit_bytes, limit),
            is_cancelled=cancellation_check, assert_current=self.assert_current, environment=self.environment)
        self.completed += 1
        codes = {"cancelled": HUB_ENGINEERING_PROCESS_CANCELLED, "timed_out": HUB_ENGINEERING_PROCESS_TIMEOUT}
        if result.status in codes or result.output_limited:
            code = codes.get(result.status, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED)
            raise HubRuntimeError(code, "The unsandboxed command reached its execution limit. Effects are not undone.",
                details={"execution": "unsandboxed", "effect_started": True,
                         "outcome": result.status if result.status in codes else "output_limit_exceeded",
                         "exit_code": result.exit_code, "stdout": result.stdout, "stderr": result.stderr,
                         "duration_seconds": result.duration_seconds})
        return ProcessResult("completed", result.exit_code, result.stdout, result.stderr, result.duration_seconds)


def _not_started(reason: str, execution: str = "unsandboxed") -> HubRuntimeError:
    code = HUB_ENGINEERING_PROCESS_CANCELLED if reason == "cancelled_before_dispatch" else HUB_ENGINEERING_PROCESS_FAILED
    return HubRuntimeError(code, f"The {execution} Windows command was not started.",
        details={"execution": execution, "outcome": "not_started", "reason": reason, "disposition": "no_effect"})


def _unknown(execution: str = "unsandboxed") -> HubRuntimeError:
    return HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
        f"The {execution} Windows command result is unknown. Do not replay it.",
        details={"execution": execution, "outcome": "unknown"})
