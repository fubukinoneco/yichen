from __future__ import annotations

import json
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[2]
POLICY_PATH = ROOT / "architecture/core_module_boundary_policy.json"
SOURCE_SUFFIXES = {".rs", ".ts", ".tsx"}


def main() -> int:
    policy = json.loads(POLICY_PATH.read_text(encoding="utf-8"))
    failures: list[str] = []
    if policy.get("schema_version") != 1:
        failures.append("core module boundary policy must use schema_version 1")

    for rule in policy.get("production_source_rules", []):
        relative = rule.get("path")
        patterns = rule.get("forbidden_patterns")
        if not isinstance(relative, str) or not isinstance(patterns, list):
            failures.append(f"invalid core boundary rule: {rule!r}")
            continue
        source_paths = source_paths_for(relative)
        if not source_paths:
            failures.append(f"core boundary path has no source files: {relative}")
            continue
        for path in source_paths:
            source = production_source(path)
            for pattern in patterns:
                match = re.search(pattern, source, flags=re.MULTILINE)
                if match:
                    line = source.count("\n", 0, match.start()) + 1
                    failures.append(
                        f"{path.relative_to(ROOT).as_posix()}:{line} violates forbidden pattern {pattern!r}"
                    )

    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print("Core module boundary policy passed.")
    return 0


def source_paths_for(relative: str) -> list[Path]:
    target = ROOT / relative
    if target.is_file():
        return [target]
    if not target.is_dir():
        return []
    return sorted(path for path in target.rglob("*") if path.suffix in SOURCE_SUFFIXES)


def production_source(path: Path) -> str:
    source = path.read_text(encoding="utf-8")
    if path.suffix == ".rs":
        return source.split("#[cfg(test)]", 1)[0]
    return source


if __name__ == "__main__":
    raise SystemExit(main())
