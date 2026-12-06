from __future__ import annotations

import sys

import pytest

from core.beichen_hub import ControlMode, EngineeringConfig
from core.beichen_hub.capabilities.engineering.commands import (
    EngineeringCommandService,
)
from core.beichen_hub.capabilities.engineering.process import (
    ControlledProcessRunner,
    ProcessResult,
)
from core.beichen_hub.capabilities.engineering.scope import (
    EngineeringScopeResolver,
)
from core.beichen_hub.capabilities.engineering.test_profiles import (
    EngineeringTestService,
)
from core.beichen_hub.errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
    HUB_ENGINEERING_PROCESS_TIMEOUT,
    HUB_ENGINEERING_PROFILE_INVALID,
    HubRuntimeError,
)


class FakeContext:
    control_mode = ControlMode.PROJECT

    @staticmethod
    def is_cancelled() -> bool:
        return False


class RecordingRunner:
    def __init__(self, exit_codes=None) -> None:
        self.commands = []
        self.exit_codes = list(exit_codes or [0])

    def run(self, command, **kwargs):
        self.commands.append((command, kwargs))
        exit_code = self.exit_codes.pop(0)
        return ProcessResult(
            outcome="completed",
            exit_code=exit_code,
            stdout="output",
            stderr="",
            duration_seconds=0.01,
        )


def test_controlled_process_reports_timeout_and_output_limit(tmp_path) -> None:
    timeout_runner = ControlledProcessRunner(
        EngineeringConfig(process_poll_seconds=0.005)
    )
    with pytest.raises(HubRuntimeError) as captured:
        timeout_runner.run(
            [sys.executable, "-c", "import time; time.sleep(2)"],
            cwd=tmp_path,
            timeout_seconds=0.02,
            cancellation_check=lambda: False,
        )
    assert captured.value.code == HUB_ENGINEERING_PROCESS_TIMEOUT
    assert captured.value.details["outcome"] == "timed_out"

    output_runner = ControlledProcessRunner(
        EngineeringConfig(
            max_process_output_bytes=1024,
            process_poll_seconds=0.005,
        )
    )
    with pytest.raises(HubRuntimeError) as captured:
        output_runner.run(
            [sys.executable, "-c", "print('x' * 5000)"],
            cwd=tmp_path,
            timeout_seconds=2,
            cancellation_check=lambda: False,
        )
    assert captured.value.code == HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED
    assert captured.value.details["outcome"] == "output_limit_exceeded"


def test_git_profiles_construct_only_fixed_read_commands(tmp_path) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (project / "file.txt").write_text("x", encoding="utf-8")
    config = EngineeringConfig()
    resolver = EngineeringScopeResolver(
        config,
        project_root=project,
        workspace_root=(
            project / "runtime_state" / "beichen_hub" / "workspace"
        ),
    )
    runner = RecordingRunner()
    service = EngineeringCommandService(resolver, runner, config)
    service.run(
        "git_diff",
        {
            "staged": True,
            "context_lines": 5,
            "paths": ["file.txt"],
        },
        FakeContext(),
    )
    command = runner.commands[0][0]
    assert command[:4] == ["git", "--no-pager", "diff", "--no-ext-diff"]
    assert "--cached" in command
    assert "--" in command
    assert "-c" not in command
    assert "--config-env" not in command
    assert "--exec-path" not in command

    with pytest.raises(HubRuntimeError) as captured:
        service.run(
            "git_status",
            {"extra_args": ["push"]},
            FakeContext(),
        )
    assert captured.value.code == HUB_ENGINEERING_PROFILE_INVALID


def test_test_failure_is_structured_and_full_stops(tmp_path) -> None:
    project = tmp_path / "project"
    (project / "core").mkdir(parents=True)
    (project / "tests").mkdir()
    config = EngineeringConfig()
    resolver = EngineeringScopeResolver(
        config,
        project_root=project,
        workspace_root=(
            project / "runtime_state" / "beichen_hub" / "workspace"
        ),
    )
    runner = RecordingRunner(exit_codes=[1])
    service = EngineeringTestService(resolver, runner, config)
    result = service.run("pytest", {}, FakeContext())
    assert result["outcome"] == "test_failed"
    assert result["passed"] is False

    runner = RecordingRunner(exit_codes=[0, 1])
    service = EngineeringTestService(resolver, runner, config)
    full = service.run("full", {}, FakeContext())
    assert full["outcome"] == "test_failed"
    assert full["stopped_early"] is True
    assert [item["test_profile"] for item in full["results"]] == [
        "pytest",
        "ruff",
    ]
    assert all("--fix" not in command for command, _ in runner.commands)
