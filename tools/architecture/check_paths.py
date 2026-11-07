from __future__ import annotations

import argparse
import json
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence


@dataclass(frozen=True)
class PathIssue:
    code: str
    path: str
    message: str

    def render(self) -> str:
        return f"{self.path}: {self.code}: {self.message}"


def _normalize(value: str) -> str:
    return value.replace("\\", "/").strip("/")


def _is_under(path: str, root: str) -> bool:
    path = _normalize(path)
    root = _normalize(root)
    return path == root or path.startswith(root + "/")


def repository_files(root: Path) -> list[str]:
    result = subprocess.run(
        [
            "git",
            "-c",
            f"safe.directory={root.as_posix()}",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
        cwd=root,
        check=True,
        capture_output=True,
    )
    return sorted(
        _normalize(item)
        for item in result.stdout.decode("utf-8").split("\0")
        if item
    )


def check_layout(
    root: Path,
    config: Mapping[str, Any],
    files: Sequence[str] | None = None,
) -> list[PathIssue]:
    root = root.resolve()
    source_roots = [_normalize(item) for item in config["source_roots"]]
    generated_roots = [_normalize(item) for item in config["generated_roots"]]
    source_local_generated_roots = [
        _normalize(item)
        for item in config.get("source_local_generated_roots", [])
    ]
    candidates = list(files) if files is not None else repository_files(root)
    issues: list[PathIssue] = []

    for source in source_roots:
        for generated in generated_roots:
            if _is_under(source, generated) or _is_under(generated, source):
                issues.append(
                    PathIssue(
                        code="architecture.path_classification_overlap",
                        path=source,
                        message=f"source and generated roots overlap: {generated}",
                    )
                )

    version_forbidden_roots = [
        *generated_roots,
        *source_local_generated_roots,
    ]
    for candidate in candidates:
        normalized = _normalize(candidate)
        for generated in version_forbidden_roots:
            if _is_under(normalized, generated):
                issues.append(
                    PathIssue(
                        code="architecture.generated_file_versioned",
                        path=normalized,
                        message=f"file belongs under generated root {generated}",
                    )
                )
                break

    gitignore_path = root / ".gitignore"
    entries = {
        line.strip()
        for line in gitignore_path.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    }
    for required in config.get("required_gitignore_entries", []):
        if required not in entries:
            issues.append(
                PathIssue(
                    code="architecture.missing_gitignore_entry",
                    path=".gitignore",
                    message=f"required entry is missing: {required}",
                )
            )

    for source_root, literals in config.get(
        "new_source_roots_forbidden_literals", {}
    ).items():
        path = root / source_root
        if not path.exists():
            continue
        for source_file in path.rglob("*"):
            if not source_file.is_file():
                continue
            try:
                content = source_file.read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                continue
            for literal in literals:
                if literal in content:
                    issues.append(
                        PathIssue(
                            code="architecture.legacy_runtime_reference",
                            path=source_file.relative_to(root).as_posix(),
                            message=(
                                f"new source root cannot reference legacy path "
                                f"{literal!r}"
                            ),
                        )
                    )

    return sorted(issues, key=lambda item: (item.path, item.code, item.message))


def load_config(path: Path) -> Mapping[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check repository path layout")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument(
        "--config",
        type=Path,
        default=Path("architecture/path_layout.json"),
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    config_path = args.config if args.config.is_absolute() else root / args.config
    issues = check_layout(root, load_config(config_path))
    for issue in issues:
        print(issue.render())
    if issues:
        print(f"path layout check failed: {len(issues)} issue(s)")
        return 1
    print("path layout check passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
