from __future__ import annotations

import sys
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PROJECT_ROOT))

from tools.architecture.check_paths import (  # noqa: E402
    check_layout,
    load_config,
)


def _config() -> dict:
    return {
        "source_roots": ["core", "tools"],
        "generated_roots": ["var", "dist"],
        "required_gitignore_entries": ["var/", "dist/"],
        "new_source_roots_forbidden_literals": {},
    }


def test_current_repository_satisfies_path_layout() -> None:
    config = load_config(PROJECT_ROOT / "architecture" / "path_layout.json")
    assert all(
        (PROJECT_ROOT / source_root).is_dir()
        for source_root in config["source_roots"]
    )
    assert check_layout(PROJECT_ROOT, config) == []


def test_versioned_generated_file_is_rejected(tmp_path: Path) -> None:
    (tmp_path / ".gitignore").write_text("var/\ndist/\n", encoding="utf-8")

    issues = check_layout(tmp_path, _config(), files=["var/state.db"])

    assert [issue.code for issue in issues] == [
        "architecture.generated_file_versioned"
    ]


def test_source_local_generated_file_is_rejected(tmp_path: Path) -> None:
    (tmp_path / ".gitignore").write_text("var/\ndist/\n", encoding="utf-8")
    config = _config()
    config["source_local_generated_roots"] = ["apps/example/gen"]

    issues = check_layout(
        tmp_path,
        config,
        files=["apps/example/gen/schema.json"],
    )

    assert [issue.code for issue in issues] == [
        "architecture.generated_file_versioned"
    ]


def test_source_and_generated_overlap_is_rejected(tmp_path: Path) -> None:
    (tmp_path / ".gitignore").write_text("var/\ndist/\n", encoding="utf-8")
    config = _config()
    config["generated_roots"] = ["core/generated"]

    issues = check_layout(tmp_path, config, files=[])

    assert [issue.code for issue in issues] == [
        "architecture.path_classification_overlap"
    ]
