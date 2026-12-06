from __future__ import annotations

import re
from typing import Any

from ...errors import HUB_ENGINEERING_PROFILE_INVALID, HubRuntimeError
from ..provider import ToolExecutionContext
from .config import EngineeringConfig
from .process import ControlledProcessRunner
from .scope import EngineeringScopeResolver


_REVISION_PATTERN = re.compile(
    r"^[A-Za-z0-9][A-Za-z0-9._/@{}~^:+-]{0,127}$"
)


class EngineeringCommandService:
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
        result = self.runner.run(
            self.command(profile, parameters, context),
            cwd=self.resolver.project_root,
            timeout_seconds=self.config.command_timeout_seconds,
            cancellation_check=context.is_cancelled,
            environment=self._git_environment(),
        )
        return {"command_profile": profile, **result.to_dict()}

    def command(
        self, profile: str, parameters: dict[str, Any], context: ToolExecutionContext,
    ) -> list[str]:
        builders = {
            "git_status": self._git_status,
            "git_diff": self._git_diff,
            "git_log": self._git_log,
            "git_show": self._git_show,
        }
        builder = builders.get(profile)
        if builder is None:
            raise self._invalid("Unknown command_profile.")
        return builder(parameters, context)

    def _git_status(
        self,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        self._only_keys(parameters, {"include_untracked"})
        include_untracked = self._boolean(
            parameters,
            "include_untracked",
            default=True,
        )
        return [
            "git",
            "--no-pager",
            "status",
            "--short",
            "--branch",
            (
                "--untracked-files=all"
                if include_untracked
                else "--untracked-files=no"
            ),
            "--ignore-submodules=all",
        ]

    def _git_diff(
        self,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        self._only_keys(
            parameters,
            {"staged", "context_lines", "revision", "paths"},
        )
        command = [
            "git",
            "--no-pager",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
        ]
        if self._boolean(parameters, "staged", default=False):
            command.append("--cached")
        context_lines = self._integer(
            parameters,
            "context_lines",
            default=3,
            minimum=0,
            maximum=20,
        )
        command.append(f"--unified={context_lines}")
        revision = parameters.get("revision")
        if revision is not None:
            command.append(self._revision(revision))
        paths = self._paths(parameters.get("paths", []), context)
        if paths:
            command.extend(["--", *paths])
        return command

    def _git_log(
        self,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        self._only_keys(parameters, {"max_count", "path"})
        max_count = self._integer(
            parameters,
            "max_count",
            default=20,
            minimum=1,
            maximum=100,
        )
        command = [
            "git",
            "--no-pager",
            "log",
            f"--max-count={max_count}",
            "--date=iso-strict",
            "--format=%H%x09%aI%x09%s",
            "--no-show-signature",
        ]
        path = parameters.get("path")
        if path is not None:
            command.extend(["--", self._path(str(path), context)])
        return command

    def _git_show(
        self,
        parameters: dict[str, Any],
        context: ToolExecutionContext,
    ) -> list[str]:
        self._only_keys(parameters, {"revision", "path"})
        revision = self._revision(parameters.get("revision", "HEAD"))
        command = [
            "git",
            "--no-pager",
            "show",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--format=fuller",
            "--stat",
            "--patch",
            revision,
        ]
        path = parameters.get("path")
        if path is not None:
            command.extend(["--", self._path(str(path), context)])
        return command

    def _paths(
        self,
        values: Any,
        context: ToolExecutionContext,
    ) -> list[str]:
        if not isinstance(values, list) or len(values) > 100:
            raise self._invalid("paths must be a list with at most 100 items.")
        return [self._path(str(item), context) for item in values]

    def _path(self, value: str, context: ToolExecutionContext) -> str:
        return self.resolver.resolve(
            value,
            context.control_mode,
        ).relative_path

    @staticmethod
    def _revision(value: Any) -> str:
        revision = str(value)
        if not _REVISION_PATTERN.fullmatch(revision):
            raise EngineeringCommandService._invalid(
                "The Git revision was invalid."
            )
        return revision

    @staticmethod
    def _only_keys(
        parameters: dict[str, Any],
        allowed: set[str],
    ) -> None:
        if set(parameters) - allowed:
            raise EngineeringCommandService._invalid(
                "The command profile received unsupported parameters."
            )

    @staticmethod
    def _boolean(
        parameters: dict[str, Any],
        key: str,
        *,
        default: bool,
    ) -> bool:
        value = parameters.get(key, default)
        if not isinstance(value, bool):
            raise EngineeringCommandService._invalid(
                f"{key} must be a boolean."
            )
        return value

    @staticmethod
    def _integer(
        parameters: dict[str, Any],
        key: str,
        *,
        default: int,
        minimum: int,
        maximum: int,
    ) -> int:
        value = parameters.get(key, default)
        if (
            not isinstance(value, int)
            or isinstance(value, bool)
            or value < minimum
            or value > maximum
        ):
            raise EngineeringCommandService._invalid(
                f"{key} must be between {minimum} and {maximum}."
            )
        return value

    @staticmethod
    def _git_environment() -> dict[str, str]:
        return {
            "GIT_PAGER": "cat",
            "PAGER": "cat",
            "GIT_EXTERNAL_DIFF": "",
            "GIT_OPTIONAL_LOCKS": "0",
            "GIT_CONFIG_COUNT": "3",
            "GIT_CONFIG_KEY_0": "core.fsmonitor",
            "GIT_CONFIG_VALUE_0": "false",
            "GIT_CONFIG_KEY_1": "diff.external",
            "GIT_CONFIG_VALUE_1": "",
            "GIT_CONFIG_KEY_2": "pager.show",
            "GIT_CONFIG_VALUE_2": "false",
        }

    @staticmethod
    def _invalid(message: str) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PROFILE_INVALID, message)
