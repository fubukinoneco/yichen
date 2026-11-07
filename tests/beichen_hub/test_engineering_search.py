from __future__ import annotations

from core.beichen_hub import ControlMode, EngineeringConfig
from core.beichen_hub.capabilities.engineering.scope import (
    EngineeringScopeResolver,
)
from core.beichen_hub.capabilities.engineering.search import (
    EngineeringSearchService,
)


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
