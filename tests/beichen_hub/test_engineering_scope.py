from __future__ import annotations

import pytest

from core.beichen_hub import (
    ControlMode,
    EngineeringConfig,
    EngineeringScopeResolver,
)
from core.beichen_hub.errors import (
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_MANAGED_STATE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HubRuntimeError,
)


def _resolver(tmp_path) -> EngineeringScopeResolver:
    project = tmp_path / "project"
    project.mkdir()
    return EngineeringScopeResolver(
        EngineeringConfig(),
        project_root=project,
        workspace_root=(
            project / "runtime_state" / "beichen_hub" / "workspace"
        ),
    )


@pytest.mark.parametrize(
    "path",
    [
        "../outside.txt",
        "folder/../../outside.txt",
        "C:\\Windows\\system.ini",
        "\\\\server\\share\\file.txt",
        "/absolute/path",
    ],
)
def test_rejects_unauthorized_absolute_and_parent_paths(tmp_path, path) -> None:
    resolver = _resolver(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        resolver.resolve(path, ControlMode.PROJECT)
    assert captured.value.code in {HUB_ENGINEERING_PATH_INVALID, "HUB-ENGINEERING-PATH-OUTSIDE-ROOT"}


def test_windows_backslashes_resolve_inside_project(tmp_path) -> None:
    resolver = _resolver(tmp_path)
    target = resolver.project_root / "Folder" / "file.txt"
    target.parent.mkdir()
    target.write_text("content", encoding="utf-8")
    resolved = resolver.resolve(
        "Folder\\file.txt",
        ControlMode.PROJECT,
    )
    assert resolved.path == target.resolve()
    assert resolved.relative_path == "Folder/file.txt"


def test_git_is_read_only_and_managed_state_is_protected(tmp_path) -> None:
    resolver = _resolver(tmp_path)
    git_file = resolver.project_root / ".git" / "config"
    git_file.parent.mkdir()
    git_file.write_text("[core]", encoding="utf-8")
    assert resolver.resolve(
        ".git/config",
        ControlMode.PROJECT,
    ).path == git_file.resolve()
    with pytest.raises(HubRuntimeError) as captured:
        resolver.resolve(
            ".git/config",
            ControlMode.PROJECT,
            for_write=True,
        )
    assert captured.value.code == HUB_ENGINEERING_MANAGED_STATE_DENIED

    trace = (
        resolver.project_root
        / "runtime_state"
        / "beichen_hub"
        / "trace.jsonl"
    )
    trace.parent.mkdir(parents=True)
    trace.write_text("trace", encoding="utf-8")
    with pytest.raises(HubRuntimeError) as captured:
        resolver.resolve(
            "runtime_state/beichen_hub/trace.jsonl",
            ControlMode.PROJECT,
            for_write=True,
        )
    assert captured.value.code == HUB_ENGINEERING_MANAGED_STATE_DENIED


def test_sqlite_runtime_state_is_not_text_readable(tmp_path) -> None:
    resolver = _resolver(tmp_path)
    database = (
        resolver.project_root
        / "runtime_state"
        / "beichen_hub"
        / "full_trace.sqlite3"
    )
    database.parent.mkdir(parents=True)
    database.write_bytes(b"SQLite format 3\x00")
    with pytest.raises(HubRuntimeError) as captured:
        resolver.resolve(
            "runtime_state/beichen_hub/full_trace.sqlite3",
            ControlMode.PROJECT,
        )
    assert captured.value.code == HUB_ENGINEERING_BINARY_FILE_DENIED


def test_reparse_point_is_not_traversed(tmp_path, monkeypatch) -> None:
    resolver = _resolver(tmp_path)
    folder = resolver.project_root / "linked"
    folder.mkdir()
    monkeypatch.setattr(
        EngineeringScopeResolver,
        "_is_reparse_point",
        staticmethod(lambda path: path.name == "linked"),
    )
    with pytest.raises(HubRuntimeError) as captured:
        resolver.resolve("linked/file.txt", ControlMode.PROJECT)
    assert captured.value.code == HUB_ENGINEERING_REPARSE_POINT_DENIED
