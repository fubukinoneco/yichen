from __future__ import annotations

import json
import os
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path

import pytest

from core.beichen_hub import ControlMode, EngineeringConfig, ToolCallItem
from core.beichen_hub.agent.messages import tool_results_to_messages
from core.beichen_hub.contracts import ToolExecutionStatus
from core.beichen_hub.contracts.capability import TOOL_RESULT_INLINE_MAX_BYTES
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_CANCELLED, HubRuntimeError
from core.beichen_hub.capabilities.engineering.filesystem import EngineeringFileService
from core.beichen_hub.capabilities.engineering.scope import (
    EngineeringScopeResolver,
)
from core.beichen_hub.capabilities.engineering.search import (
    EngineeringSearchService,
    PATH_SEARCH_BUDGET_SECONDS,
)
from .test_tool_approval_directory_access import authority, build, close, grant


def _service(tmp_path, **updates):
    project = tmp_path / "project"
    project.mkdir()
    config = EngineeringConfig(**updates)
    resolver = EngineeringScopeResolver(
        config,
        project_root=project,
        workspace_root=(
            project / "runtime_state" / "beichen_hub" / "workspace"
        ),
    )
    return project, EngineeringSearchService(resolver, config)


def test_literal_search_is_stable_and_skips_defaults(tmp_path) -> None:
    project, service = _service(tmp_path)
    (project / "b.txt").write_text("needle b\n", encoding="utf-8")
    (project / "a.txt").write_text("needle a\n", encoding="utf-8")
    cache = project / "__pycache__"
    cache.mkdir()
    (cache / "hidden.txt").write_text("needle hidden\n", encoding="utf-8")
    runtime = project / "runtime_state"
    runtime.mkdir()
    (runtime / "hidden.log").write_text(
        "needle runtime\n",
        encoding="utf-8",
    )

    result = service.search_text(
        root=".",
        text="needle",
        case_sensitive=True,
        file_globs=["*.txt"],
        limit=20,
        control_mode=ControlMode.PROJECT,
    )
    assert [item["path"] for item in result["matches"]] == [
        "a.txt",
        "b.txt",
    ]

    direct = service.search_text(
        root="runtime_state",
        text="needle",
        case_sensitive=True,
        file_globs=["*.log"],
        limit=20,
        control_mode=ControlMode.PROJECT,
    )
    assert direct["matches"][0]["path"] == "runtime_state/hidden.log"


def test_search_reports_limit_reached(tmp_path) -> None:
    project, service = _service(tmp_path, max_search_matches=2)
    for index in range(4):
        (project / f"{index}.txt").write_text(
            "match\n",
            encoding="utf-8",
        )
    result = service.search_text(
        root=".",
        text="match",
        case_sensitive=True,
        file_globs=["*.txt"],
        limit=10,
        control_mode=ControlMode.PROJECT,
    )
    assert len(result["matches"]) == 2
    assert result["limit_reached"] is True
    assert result["outcome"] == "limit_exceeded"


@pytest.mark.skipif(os.name != "nt", reason="requires a real Windows extended-length path")
def test_managed_directory_queries_keep_trusted_windows_root(tmp_path, monkeypatch) -> None:
    ordinary = tmp_path / "project"
    fixture = ordinary / "data"
    leaf = fixture / "d1" / "d2" / "leaf.txt"
    leaf.parent.mkdir(parents=True)
    leaf.write_bytes(b"synthetic direct read")
    for index in range(520):
        (fixture / f"q{index:03d}.txt").touch()
    project = Path("\\\\?\\" + str(ordinary))
    assert str(project.resolve()).startswith("\\\\?\\")
    config = EngineeringConfig()
    resolver = EngineeringScopeResolver(config, project_root=project, workspace_root=project)
    files = EngineeringFileService(resolver, config)
    search = EngineeringSearchService(resolver, config)
    mode = ControlMode.WORKSPACE

    first = files.list_directory(path="data", offset=0, limit=500, control_mode=mode)
    assert len(first["entries"]) == first["next_offset"] == 500
    assert first["truncation_reason"] == "page_limit"
    second = files.list_directory(path="data", offset=500, limit=500, control_mode=mode)
    assert len(second["entries"]) == 21
    assert second["next_offset"] is None and second["truncation_reason"] is None
    names = [row["name"] for page in (first, second) for row in page["entries"]]
    assert len(names) == len(set(names)) == 521
    assert set(names) == {item.name for item in fixture.iterdir()}

    depth = dict(root="data/d1", pattern="leaf.txt", kind="file", limit=10, control_mode=mode)
    shallow = search.search_paths(**depth, max_depth=1)
    assert shallow["matches"] == [] and shallow["truncation_reason"] == "scan_depth_limit"
    deep = search.search_paths(**depth, max_depth=3)
    assert [hit["path"] for hit in deep["matches"]] == ["data/d1/d2/leaf.txt"]
    assert deep["outcome"] == "complete"
    capped = search.search_paths(root="data", pattern="q*.txt", kind="file", max_depth=1, limit=2, control_mode=mode)
    assert len(capped["matches"]) == 2 and capped["truncation_reason"] == "result_match_limit"
    text = search.search_text(
        root="data/d1", text="synthetic", case_sensitive=True, file_globs=["*.txt"], limit=10,
        control_mode=mode,
    )
    assert [hit["path"] for hit in text["matches"]] == ["data/d1/d2/leaf.txt"]

    with pytest.raises(HubRuntimeError) as error:
        files.list_directory(path=str(project / "data"), offset=0, limit=500, control_mode=mode)
    assert error.value.code == "HUB-ENGINEERING-PATH-INVALID"

    def unexpected_scan(_):
        pytest.fail("direct file read must not enumerate the directory")

    monkeypatch.setattr(os, "scandir", unexpected_scan)
    direct = files.read_text(path="data/d1/d2/leaf.txt", start_line=1, max_lines=5, control_mode=mode)
    assert direct["content"] == "synthetic direct read" and direct["outcome"] == "complete"


@pytest.mark.parametrize("wide", [False, True], ids=["short-names", "wide-unicode-names"])
def test_directory_pages_survive_model_delivery_without_skipping_entries(tmp_path, wide: bool) -> None:
    base, _, _, provider, runtime, _ = build(tmp_path)
    _, executor, _, catalog, context = runtime
    relative = "d" + "x" * 65 if wide else "d"
    suffix = "-" + "\u5b57" * 11 if wide else ""
    directory = base / relative
    directory.mkdir()
    names = {f"f{index:03d}{suffix}.txt" for index in range(521)}
    for name in sorted(names):
        (directory / name).touch()
    offset, received, sizes = 0, [], []
    try:
        raw_first = provider.files.list_directory(path=relative, offset=0, limit=500, control_mode=context.control_mode)
        raw_size = len(json.dumps(raw_first, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
        assert (raw_size > TOOL_RESULT_INLINE_MAX_BYTES) is wide
        for _ in range(10):
            call = ToolCallItem(tool_name="engineering_fs_list_directory", provider_call_id=f"dir-page-{offset}",
                                arguments={"path": relative, "offset": offset, "limit": 500})
            result, = executor.execute_ordered([call], catalog=catalog, context=context).results
            assert result.status == ToolExecutionStatus.SUCCEEDED
            message, = tool_results_to_messages([call], [result])
            assert message.tool_call_id == call.provider_call_id
            output = json.loads(message.content[0].text)["output"]
            assert output == result.output
            assert len(json.dumps(output, ensure_ascii=False, separators=(",", ":")).encode("utf-8")) <= TOOL_RESULT_INLINE_MAX_BYTES
            assert output["path"] == relative and output["offset"] == offset
            entries = output["entries"]
            if offset == 0:
                if wide:
                    assert 0 < len(entries) < len(raw_first["entries"])
                    assert entries == raw_first["entries"][:len(entries)]
                else:
                    assert output == raw_first
            sizes.append(len(entries))
            assert all(row["query_relative_path"] == row["name"] and row["path"] == f"{relative}/{row['name']}"
                       for row in entries)
            received.extend(row["name"] for row in entries)
            next_offset = output["next_offset"]
            if next_offset is None:
                assert output["outcome"] == "complete" and output["truncation_reason"] is None
                break
            assert next_offset == offset + len(entries) > offset
            assert output["truncation_reason"] == ("page_byte_limit" if wide else "page_limit")
            offset = next_offset
        else:
            pytest.fail("directory pagination did not reach EOF")
        assert len(received) == len(names) == len(set(received)) and set(received) == names
        assert 0 < sizes[0] < 500 if wide else sizes == [500, 21]
    finally:
        close(runtime)


def test_leased_search_and_listing_keep_the_known_query_root(tmp_path) -> None:
    base, outside, clock, _, runtime, call = build(tmp_path)
    try:
        for root, content in ((base, "needle default"), (outside, "needle external")):
            (root / "sub").mkdir()
            (root / "sub" / "same.txt").write_text(content, encoding="utf-8")
        (base / "same.txt").write_text("needle wrong root", encoding="utf-8")
        grant(call, outside)
        query_root = outside / "sub"
        path_args = {"root": str(query_root), "pattern": "*.txt"}
        text_args = {"root": str(query_root), "text": "needle"}
        text = call("engineering_fs_search_text", text_args)
        assert text.status == ToolExecutionStatus.SUCCEEDED
        assert [item["line"] for item in text.output["matches"]] == ["needle external"]
        paths = call("engineering_fs_search_paths", path_args)
        directory = call("engineering_fs_list_directory", {"path": str(query_root)})
        for result, field in ((text, "matches"), (paths, "matches"), (directory, "entries")):
            assert result.status == ToolExecutionStatus.SUCCEEDED
            assert result.output["root_kind"] == "directory_lease"
            assert str(outside) not in str(result.output)
            entry, = result.output[field]
            assert entry["path"] == "sub/same.txt"
            assert entry["query_relative_path"] == "same.txt"
            reused = call("engineering_fs_read_text", {
                "path": str(query_root / entry["query_relative_path"]),
            })
            assert reused.output["content"] == "needle external"

        generation = replace(runtime[4], runtime_generation=runtime[4].runtime_generation + 1)
        assert call("engineering_fs_search_text", text_args, generation).error_code == (
            "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"
        )
        clock.now = 600
        assert call("engineering_fs_search_paths", path_args).error_code == (
            "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
        )
    finally:
        close(runtime)


def test_search_revalidates_lease_before_opening_candidate(tmp_path, monkeypatch) -> None:
    facts = authority(None)
    base, outside, clock, provider, runtime, call = build(tmp_path, facts=lambda _: dict(facts))
    try:
        (base / "a.txt").write_text("needle wrong root", encoding="utf-8")
        (outside / "a.txt").write_text("needle external", encoding="utf-8")
        grant(call, outside)
        original = provider.search._walk

        def expire_after_enumeration(*args, **kwargs):
            for candidate in original(*args, **kwargs):
                clock.now = 600
                yield candidate

        monkeypatch.setattr(provider.search, "_walk", expire_after_enumeration)
        result = call("engineering_fs_search_text", {"root": str(outside), "text": "needle"})
        assert result.error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
        facts["read_allowed"] = False
        clock.now = 590
        result = call("engineering_fs_search_paths", {"root": str(outside), "pattern": "*"})
        assert result.error_code == "HUB-ENGINEERING-ROOT-CORE-APPROVAL-REQUIRED"
    finally:
        close(runtime)


@pytest.mark.parametrize("operation", ["paths", "text"])
def test_search_budgets_streaming_entries_before_filtering(tmp_path, monkeypatch, operation) -> None:
    project, service = _service(tmp_path, max_search_entries=3)
    for name in (".git", "logs", "__pycache__", "build", "more"):
        (project / name).mkdir()
    yielded = 0
    original = os.scandir

    @contextmanager
    def counted_scandir(path):
        nonlocal yielded
        with original(path) as entries:
            if Path(path) != project:
                pytest.fail("Excluded directories must not be scanned")

            def counted():
                nonlocal yielded
                for entry in entries:
                    yielded += 1
                    assert yielded <= 3, "Enumeration must stop at the budget, before filtering"
                    yield entry

            yield counted()

    with monkeypatch.context() as patch:
        patch.setattr(os, "scandir", counted_scandir)
        if operation == "paths":
            result = service.search_paths(
                root=".", pattern="*.txt", kind="file", limit=100, control_mode=ControlMode.PROJECT,
            )
        else:
            result = service.search_text(
                root=".", text="needle", case_sensitive=True, file_globs=["*.txt"],
                limit=100, control_mode=ControlMode.PROJECT,
            )
    assert yielded == result["entries_scanned"] == 3
    assert result["matches"] == []
    assert result["limit_reached"] is True
    assert result["outcome"] == "limit_exceeded"
    assert result["truncation_reason"] == "scan_entry_limit"


def test_search_cancellation_is_checked_during_directory_enumeration(tmp_path, monkeypatch) -> None:
    project, service = _service(tmp_path)
    for index in range(4):
        (project / f"{index}.txt").touch()
    yielded = 0
    original = os.scandir

    @contextmanager
    def counted_scandir(path):
        with original(path) as entries:
            def counted():
                nonlocal yielded
                for entry in entries:
                    yielded += 1
                    yield entry

            yield counted()

    with monkeypatch.context() as patch:
        patch.setattr(os, "scandir", counted_scandir)
        with pytest.raises(HubRuntimeError) as caught:
            service.search_paths(
                root=".", pattern="*.txt", kind="any", limit=10, control_mode=ControlMode.PROJECT,
                cancellation_check=lambda: yielded > 0,
            )
    assert caught.value.code == HUB_CAPABILITY_EXECUTION_CANCELLED
    assert yielded == 1


def test_path_search_depth_does_not_open_unrequested_subdirectories(tmp_path, monkeypatch) -> None:
    project, service = _service(tmp_path)
    (project / "a.txt").touch()
    (project / "nested").mkdir()
    (project / "nested/nested.txt").touch()
    original = os.scandir

    def only_root(path):
        assert Path(path) == project
        return original(path)

    with monkeypatch.context() as patch:
        patch.setattr(os, "scandir", only_root)
        result = service.search_paths(root=".", pattern="*.txt", kind="file", limit=20,
                                      control_mode=ControlMode.PROJECT, max_depth=1)
    assert [item["path"] for item in result["matches"]] == ["a.txt"]
    assert result["truncation_reason"] == "scan_depth_limit"


def test_path_search_returns_existing_matches_when_scan_budget_elapses(tmp_path, monkeypatch) -> None:
    project, service = _service(tmp_path)
    (project / "a.txt").touch()
    (project / "b.txt").touch()
    now = 0.0
    match = service._matches

    def slow_after_first_match(pattern, relative, name):
        nonlocal now
        assert name == "a.txt"
        now += PATH_SEARCH_BUDGET_SECONDS
        return match(pattern, relative, name)

    monkeypatch.setattr("core.beichen_hub.capabilities.engineering.search.monotonic", lambda: now)
    monkeypatch.setattr(service, "_matches", slow_after_first_match)
    result = service.search_paths(root=".", pattern="*.txt", kind="file", limit=20,
                                  control_mode=ControlMode.PROJECT)
    assert [item["path"] for item in result["matches"]] == ["a.txt"]
    assert result["limit_reached"] and result["truncation_reason"] == "scan_time_limit"


def test_directory_pages_skip_metadata_for_unselected_entries_and_do_not_scan_the_tail(tmp_path, monkeypatch) -> None:
    project, search = _service(tmp_path)
    service = EngineeringFileService(search.resolver, search.config)
    for index in range(8):
        (project / f"{index}.txt").write_text(str(index), encoding="utf-8")
    with os.scandir(project) as source:
        names = [entry.name for entry in source]
    original = os.scandir
    yielded = []

    @contextmanager
    def count_entries(path):
        assert Path(path) == project
        with original(path) as source:
            def count():
                for entry in source:
                    yielded.append(entry.name)
                    yield entry

            yield count()

    metadata = []
    project_entry = service._directory_entry

    def track_metadata(entry, target):
        metadata.append(entry.name)
        return project_entry(entry, target)

    with monkeypatch.context() as patch:
        patch.setattr(os, "scandir", count_entries)
        patch.setattr(service, "_directory_entry", track_metadata)
        first = service.list_directory(path=".", offset=0, limit=2, control_mode=ControlMode.PROJECT)
        assert yielded == names[:3]
        assert metadata == names[:2]
        assert first["next_offset"] == 2 and first["truncation_reason"] == "page_limit"
        rest = service.list_directory(path=".", offset=first["next_offset"], limit=8, control_mode=ControlMode.PROJECT)
    assert [entry["name"] for entry in first["entries"] + rest["entries"]] == names
    assert rest["next_offset"] is None and rest["outcome"] == "complete"


def test_directory_deadline_reports_partial_or_unavailable_page_not_eof(tmp_path, monkeypatch) -> None:
    project, search = _service(tmp_path)
    service = EngineeringFileService(search.resolver, search.config)
    (project / "a.txt").touch()
    (project / "b.txt").touch()
    now = 0.0
    project_entry = service._directory_entry

    def slow_metadata(entry, target):
        nonlocal now
        now += service._DIRECTORY_PAGE_SECONDS
        return project_entry(entry, target)

    monkeypatch.setattr("core.beichen_hub.capabilities.engineering.filesystem.monotonic", lambda: now)
    monkeypatch.setattr(service, "_directory_entry", slow_metadata)
    result = service.list_directory(path=".", offset=0, limit=10, control_mode=ControlMode.PROJECT)
    assert len(result["entries"]) == 1 and result["next_offset"] == 1
    assert result["truncation_reason"] == "directory_time_limit"

    times = iter((0.0, service._DIRECTORY_PAGE_SECONDS))
    monkeypatch.setattr("core.beichen_hub.capabilities.engineering.filesystem.monotonic", lambda: next(times))
    result = service.list_directory(path=".", offset=1, limit=10, control_mode=ControlMode.PROJECT)
    assert result["entries"] == [] and result["next_offset"] is None
    assert result["limit_reached"] is True and result["outcome"] != "complete"
