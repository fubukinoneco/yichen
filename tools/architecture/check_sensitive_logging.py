from __future__ import annotations

import argparse
import ast
import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence


@dataclass(frozen=True)
class SensitiveLoggingIssue:
    code: str
    file: str
    line: int
    message: str

    def render(self) -> str:
        return f"{self.file}:{self.line}: {self.code}: {self.message}"


def _call_name(node: ast.AST) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def _identifier_is_sensitive(name: str, config: Mapping[str, Any]) -> bool:
    lowered = name.lower()
    if any(
        lowered.endswith(suffix)
        for suffix in config.get("safe_identifier_suffixes", [])
    ):
        return False
    return any(
        fragment in lowered
        for fragment in config.get("forbidden_identifier_fragments", [])
    )


def _sensitive_identifiers(node: ast.AST, config: Mapping[str, Any]) -> set[str]:
    values: set[str] = set()
    for child in ast.walk(node):
        if isinstance(child, ast.Name) and _identifier_is_sensitive(
            child.id, config
        ):
            values.add(child.id)
        elif isinstance(child, ast.Attribute) and _identifier_is_sensitive(
            child.attr, config
        ):
            values.add(child.attr)
    return values


def check_sensitive_logging(
    root: Path,
    config: Mapping[str, Any],
) -> list[SensitiveLoggingIssue]:
    root = root.resolve()
    call_names = set(config.get("logging_call_names", []))
    issues: list[SensitiveLoggingIssue] = []
    for scan_root in config.get("python_scan_roots", []):
        base = root / scan_root
        if not base.exists():
            continue
        for path in sorted(base.rglob("*.py")):
            if "__pycache__" in path.parts:
                continue
            relative = path.relative_to(root).as_posix()
            try:
                tree = ast.parse(path.read_text(encoding="utf-8"), filename=relative)
            except (OSError, SyntaxError):
                continue
            for node in ast.walk(tree):
                if not isinstance(node, ast.Call):
                    continue
                if _call_name(node.func) not in call_names:
                    continue
                identifiers: set[str] = set()
                for argument in [*node.args, *(item.value for item in node.keywords)]:
                    identifiers.update(_sensitive_identifiers(argument, config))
                if identifiers:
                    issues.append(
                        SensitiveLoggingIssue(
                            code="security.sensitive_value_logged",
                            file=relative,
                            line=node.lineno,
                            message=(
                                "logging call references sensitive identifier(s): "
                                + ", ".join(sorted(identifiers))
                            ),
                        )
                    )
    return sorted(issues, key=lambda item: (item.file, item.line, item.code))


def load_config(path: Path) -> Mapping[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check sensitive logging")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument(
        "--config",
        type=Path,
        default=Path("architecture/sensitive_data.json"),
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    config_path = args.config if args.config.is_absolute() else root / args.config
    issues = check_sensitive_logging(root, load_config(config_path))
    for issue in issues:
        print(issue.render())
    if issues:
        print(f"sensitive logging check failed: {len(issues)} issue(s)")
        return 1
    print("sensitive logging check passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
