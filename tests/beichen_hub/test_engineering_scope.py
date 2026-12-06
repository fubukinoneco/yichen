from __future__ import annotations

import os
from pathlib import Path
from types import SimpleNamespace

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
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HubRuntimeError,
)


def _resolver(tmp_path, *, verbatim: bool = False) -> EngineeringScopeResolver:
    project = tmp_path / "project"
    project.mkdir()
    if verbatim:
        project = Path("\\\\?\\" + str(project))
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


@pytest.mark.skipif(os.name != "nt", reason="requires real Windows drive paths")
def test_ordinary_absolute_path_under_managed_verbatim_root(tmp_path) -> None:
    resolver = _resolver(tmp_path, verbatim=True)
    project = tmp_path / "project"
    target = project / "Folder" / "file.txt"
    target.parent.mkdir()
    target.write_bytes(b"managed input")
    sibling = tmp_path / "project-other" / "Folder" / target.name
    sibling.parent.mkdir(parents=True)
    sibling.write_bytes(b"not managed")

    resolved = resolver.resolve(str(target), ControlMode.PROJECT)
    assert resolved.root_kind == "managed"
    assert resolved.root == Path("\\\\?\\" + str(project))
    assert resolved.relative_path == "Folder/file.txt"
    assert resolved.path == resolved.root / "Folder" / target.name
    assert resolved.path.samefile(target)

    with pytest.raises(HubRuntimeError) as denied:
        resolver.resolve(str(sibling), ControlMode.PROJECT)
    assert denied.value.code == HUB_ENGINEERING_PATH_OUTSIDE_ROOT

    for spelling in (str(target) + " ", f"{target.parent}\\.\\{target.name}"):
        with pytest.raises(HubRuntimeError) as denied:
            resolver.resolve(spelling, ControlMode.PROJECT)
        assert denied.value.code == HUB_ENGINEERING_PATH_OUTSIDE_ROOT

    for spelling in (
        str(resolved.path),
        str(target) + ":stream",
        str(project / "Folder." / target.name),
        str(target.parent / ".." / "Folder" / target.name),
        target.drive + "Folder\\file.txt",
    ):
        with pytest.raises(HubRuntimeError) as denied:
            resolver.resolve(spelling, ControlMode.PROJECT)
        assert denied.value.code == HUB_ENGINEERING_PATH_INVALID


@pytest.mark.skipif(os.name != "nt", reason="requires a native junction and verbatim root")
def test_ordinary_absolute_path_under_verbatim_root_does_not_follow_junction(tmp_path) -> None:
    import _winapi

    resolver = _resolver(tmp_path, verbatim=True)
    project = tmp_path / "project"
    folder = project / "Folder"
    folder.mkdir()
    (folder / "file.txt").write_bytes(b"managed input")
    junction = project / "redirect"
    _winapi.CreateJunction(str(folder), str(junction))
    try:
        with pytest.raises(HubRuntimeError) as denied:
            resolver.resolve(str(junction / "file.txt"), ControlMode.PROJECT)
        assert denied.value.code == HUB_ENGINEERING_REPARSE_POINT_DENIED
    finally:
        junction.rmdir()


@pytest.mark.skipif(os.name != "nt", reason="requires real Windows drive paths")
def test_materialize_ordinary_path_with_verbatim_managed_root(tmp_path) -> None:
    from core.beichen_hub.multimedia_toolkit.runtime import MediaRuntime
    from core.beichen_hub.multimedia_toolkit.sources import MediaSources

    resolver = _resolver(tmp_path, verbatim=True)
    target = tmp_path / "project" / "source.mkv"
    data = b"authorized media bytes"
    target.write_bytes(data)
    sources = MediaSources(resolver, MediaRuntime(tmp_path / "unused-runtime"), tmp_path)
    context = SimpleNamespace(
        control_mode=ControlMode.PROJECT,
        is_cancelled=lambda: False,
        runtime_generation=1,
        actor=SimpleNamespace(kind=SimpleNamespace(value="person"), external_id="test-person"),
        session=SimpleNamespace(scope=SimpleNamespace(value="direct"), session_id="test-session"),
        execution_caller_binding=lambda: SimpleNamespace(
            origin_kind=SimpleNamespace(value="ui"), source_adapter="test", source_instance_id="local",
        ),
    )
    destination = tmp_path / "staged.mkv"
    assert sources.materialize({"path": str(target)}, destination, context) == {
        "kind": "authorized_file", "display_name": target.name,
    }
    assert destination.read_bytes() == data

    outside = tmp_path / "project-other" / target.name
    outside.parent.mkdir()
    outside.write_bytes(b"unauthorized media bytes")
    rejected_destination = tmp_path / "not-staged.mkv"
    for spelling, code in (
        (outside, "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"),
        (resolver.project_root / target.name, HUB_ENGINEERING_PATH_INVALID),
    ):
        with pytest.raises(HubRuntimeError) as denied:
            sources.materialize({"path": str(spelling)}, rejected_destination, context)
        assert denied.value.code == code
        assert not rejected_destination.exists()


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
