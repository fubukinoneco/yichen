from __future__ import annotations

import sys
import time
from typing import Any

from ...errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
    HUB_ENGINEERING_PROFILE_INVALID,
    HubRuntimeError,
)
from ..provider import ToolExecutionContext
from .config import EngineeringConfig
from .process import ControlledProcessRunner, ProcessResult
from .scope import EngineeringScopeResolver


_FULL_PROFILES = ("pytest", "ruff", "mypy", "compileall")


class EngineeringTestService:
    def __init__(
        self,
        resolver: EngineeringScopeResolver,
        runner: ControlledProcessRunner,
        config: EngineeringConfig,
    ) -> None:
        self.resolver = resolver
        self.runner = runner
        self.config = config

    def run(
        self,
        profile: str,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, Any]:
        commands, stop_on_failure = self.command_plan(profile, parameters, context)
        return self.run_plan(profile, commands, stop_on_failure, context)

    def command_plan(
        self, profile: str, parameters: dict[str, Any], context: ToolExecutionContext,
    ) -> tuple[tuple[tuple[str, ...], ...], bool]:
        if profile != "full":
            return (tuple(self._command(profile, parameters, context)),), True
        self._only_keys(parameters, {"stop_on_failure"})
        stop_on_failure = parameters.get("stop_on_failure", True)
        if not isinstance(stop_on_failure, bool):
            raise self._invalid("stop_on_failure must be a boolean.")
        return tuple(tuple(self._command(item, {}, context)) for item in _FULL_PROFILES), stop_on_failure

    def run_plan(
        self, profile: str, commands: tuple[tuple[str, ...], ...], stop_on_failure: bool,
        context: ToolExecutionContext,
    ) -> dict[str, Any]:
        if profile == "full":
            return self._run_full(commands, stop_on_failure, context)
        result = self.runner.run(
            commands[0],
            cwd=self.resolver.project_root,
            timeout_seconds=self.config.test_timeout_seconds,
            cancellation_check=context.is_cancelled,
        )
        return self._single_result(profile, result)

    def _run_full(
        self,
        commands: tuple[tuple[str, ...], ...],
        stop_on_failure: bool,
        context: ToolExecutionContext,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + self.config.full_test_timeout_seconds
        remaining_output = self.config.max_process_output_bytes
        results: list[dict[str, Any]] = []
        for profile, command in zip(_FULL_PROFILES, commands, strict=True):
            if remaining_output <= 0:
                raise HubRuntimeError(
                    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
                    "No output budget remained for the full test profile.",
                    details={"outcome": "output_limit_exceeded"},
                )
            timeout = min(
                self.config.test_timeout_seconds,
                max(deadline - time.monotonic(), 0.001),
            )
            result = self.runner.run(
                command,
                cwd=self.resolver.project_root,
                timeout_seconds=timeout,
                output_limit_bytes=remaining_output,
                cancellation_check=context.is_cancelled,
            )
            item = self._single_result(profile, result)
            results.append(item)
            remaining_output -= len(
                (result.stdout + result.stderr).encode(
                    "utf-8",
                    errors="replace",
                )
            )
            if item["passed"] is False and stop_on_failure:
                break
        passed = len(results) == len(_FULL_PROFILES) and all(
            bool(item["passed"]) for item in results
        )
        return {
            "test_profile": "full",
            "outcome": "passed" if passed else "test_failed",
            "passed": passed,
            "stopped_early": len(results) < len(_FULL_PROFILES),
            "results": results,
        }

    def _command(
        self,
        profile: str,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        if profile == "pytest":
            self._only_keys(parameters, {"targets", "max_failures"})
            command = [sys.executable, "-m", "pytest", "-W", "error"]
            max_failures = parameters.get("max_failures")
            if max_failures is not None:
                if (
                    not isinstance(max_failures, int)
                    or isinstance(max_failures, bool)
                    or not 1 <= max_failures <= 100
                ):
                    raise self._invalid(
                        "max_failures must be between 1 and 100."
                    )
                command.append(f"--maxfail={max_failures}")
            command.extend(self._targets(parameters, context))
            return command
        if profile == "ruff":
            self._only_keys(parameters, {"targets"})
            return [
                sys.executable,
                "-m",
                "ruff",
                "check",
                *(self._targets(parameters, context) or ["core", "tests"]),
            ]
        if profile == "mypy":
            self._only_keys(parameters, {"targets"})
            return [
                sys.executable,
                "-m",
                "mypy",
                *(self._targets(parameters, context) or ["core"]),
            ]
        if profile == "compileall":
            self._only_keys(parameters, {"targets"})
            return [
                sys.executable,
                "-m",
                "compileall",
                "-q",
                *(self._targets(parameters, context) or ["core", "tests"]),
            ]
        raise self._invalid("Unknown test_profile.")

    def _targets(
        self,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        targets = parameters.get("targets", [])
        if not isinstance(targets, list) or len(targets) > 100:
            raise self._invalid(
                "targets must be a list with at most 100 items."
            )
        resolved = [
            self.resolver.resolve(
                str(target),
                context.control_mode,
            ).relative_path
            for target in targets
        ]
        # Never let a relative path become a flag or a response-file directive.
        return [f"./{target}" if target.startswith(("-", "@")) else target for target in resolved]

    @staticmethod
    def _single_result(
        profile: str,
        result: ProcessResult,
    ) -> dict[str, Any]:
        passed = result.exit_code == 0
        return {
            "test_profile": profile,
            **result.to_dict(),
            "outcome": "passed" if passed else "test_failed",
            "passed": passed,
            "process_outcome": result.outcome,
        }

    @staticmethod
    def _only_keys(
        parameters: dict[str, Any],
        allowed: set[str],
    ) -> None:
        if set(parameters) - allowed:
            raise EngineeringTestService._invalid(
                "The test profile received unsupported parameters."
            )

    @staticmethod
    def _invalid(message: str) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PROFILE_INVALID, message)
