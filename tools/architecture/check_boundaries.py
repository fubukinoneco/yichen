from __future__ import annotations

import argparse
import ast
import importlib.util
import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence


@dataclass(frozen=True)
class BoundaryIssue:
    code: str
    file: str
    line: int
    message: str

    def render(self) -> str:
        return f"{self.file}:{self.line}: {self.code}: {self.message}"


def _normalized_relative(path: Path, root: Path) -> str:
    return path.relative_to(root).as_posix()


def _module_name(path: Path, root: Path) -> str:
    relative = path.relative_to(root).with_suffix("")
    parts = list(relative.parts)
    if parts[-1] == "__init__":
        parts.pop()
    return ".".join(parts)


def _owner_for(module_name: str, owners: Sequence[str]) -> str | None:
    candidates = [
        owner
        for owner in owners
        if module_name == owner or module_name.startswith(owner + ".")
    ]
    return max(candidates, key=len) if candidates else None


def _dotted_name(node: ast.AST) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        parent = _dotted_name(node.value)
        return f"{parent}.{node.attr}" if parent else node.attr
    return None


def _imported_modules(
    node: ast.Import | ast.ImportFrom,
    *,
    module_name: str,
    is_package: bool,
    owners: Sequence[str],
) -> list[str]:
    if isinstance(node, ast.Import):
        return [alias.name for alias in node.names]
    base = node.module
    if node.level:
        package = (
            module_name
            if is_package
            else module_name.rpartition(".")[0]
        )
        relative_name = "." * node.level + (node.module or "")
        base = importlib.util.resolve_name(relative_name, package)
    if base is None:
        return []
    if node.module is None or (
        base == "core" and _owner_for(base, owners) is None
    ):
        imported = [
            f"{base}.{alias.name}"
            for alias in node.names
            if alias.name != "*"
        ]
        return imported or [base]
    return [base]


def _private_import_module(
    node: ast.ImportFrom,
    alias_name: str,
    *,
    base_module: str | None,
    owners: Sequence[str],
) -> str | None:
    if base_module is None:
        return None
    # With ``from package import name``, the alias can itself be a module.
    # Resolve ownership per alias instead of borrowing the first sibling's owner.
    if node.module is None or (
        base_module == "core" and _owner_for(base_module, owners) is None
    ):
        return f"{base_module}.{alias_name}"
    return base_module


def _matches_import(imported: str, forbidden: str) -> bool:
    return imported == forbidden or imported.startswith(forbidden + ".")


def check_repository(
    root: Path,
    config: Mapping[str, Any],
) -> list[BoundaryIssue]:
    root = root.resolve()
    owners = tuple(config["python_owners"].keys())
    dynamic_allowlist = {
        path: set(names)
        for path, names in config.get("dynamic_import_allowlist", {}).items()
    }
    private_allowlist = {
        (item["file"], item["module"], item["name"])
        for item in config.get("private_import_allowlist", [])
    }
    cross_owner_allowlist = {
        (item["file"], item["module"])
        for item in config.get("cross_owner_import_allowlist", [])
    }
    frontend_config = config.get("native_frontend_application_attributes", {})
    frontend_file = frontend_config.get("file")
    frontend_allowed = set(frontend_config.get("allowed", []))
    dangerous_dynamic_names = {
        "__import__",
        "eval",
        "exec",
        "importlib.import_module",
        "importlib.util.module_from_spec",
        "importlib.util.spec_from_file_location",
    }

    issues: list[BoundaryIssue] = []
    for path in sorted((root / "core").rglob("*.py")):
        if "__pycache__" in path.parts:
            continue
        relative = _normalized_relative(path, root)
        module_name = _module_name(path, root)
        is_package = path.name == "__init__.py"
        source_owner = _owner_for(module_name, owners)
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=relative)
        except (OSError, SyntaxError) as exc:
            issues.append(
                BoundaryIssue(
                    code="architecture.parse_failed",
                    file=relative,
                    line=getattr(exc, "lineno", 1) or 1,
                    message=str(exc),
                )
            )
            continue

        for node in ast.walk(tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                try:
                    imported_modules = _imported_modules(
                        node,
                        module_name=module_name,
                        is_package=is_package,
                        owners=owners,
                    )
                except (ImportError, ValueError) as exc:
                    issues.append(
                        BoundaryIssue(
                            code="architecture.parse_failed",
                            file=relative,
                            line=node.lineno,
                            message=f"relative import resolution failed: {exc}",
                        )
                    )
                    continue
                for imported in imported_modules:
                    target_owner = _owner_for(imported, owners)
                    if (
                        source_owner
                        and target_owner
                        and target_owner != source_owner
                    ):
                        allowed = set(
                            config["python_owners"][source_owner].get(
                                "allowed_core_dependencies", []
                            )
                        )
                        if (
                            target_owner not in allowed
                            and (relative, imported) not in cross_owner_allowlist
                        ):
                            issues.append(
                                BoundaryIssue(
                                    code="architecture.cross_owner_import",
                                    file=relative,
                                    line=node.lineno,
                                    message=(
                                        f"{source_owner} cannot import {target_owner} "
                                        f"through {imported}"
                                    ),
                                )
                            )
                    if source_owner:
                        forbidden = config.get(
                            "forbidden_imports_by_owner", {}
                        ).get(source_owner, [])
                        for name in forbidden:
                            if _matches_import(imported, name):
                                issues.append(
                                    BoundaryIssue(
                                        code="architecture.forbidden_import",
                                        file=relative,
                                        line=node.lineno,
                                        message=(
                                            f"{source_owner} cannot import {imported}"
                                        ),
                                    )
                                )
                if isinstance(node, ast.ImportFrom):
                    try:
                        base_module = _imported_modules(
                            ast.ImportFrom(
                                module=node.module,
                                names=[],
                                level=node.level,
                            ),
                            module_name=module_name,
                            is_package=is_package,
                            owners=owners,
                        )[0]
                    except (ImportError, ValueError) as exc:
                        issues.append(
                            BoundaryIssue(
                                code="architecture.parse_failed",
                                file=relative,
                                line=node.lineno,
                                message=f"relative import resolution failed: {exc}",
                            )
                        )
                        continue
                    for alias in node.names:
                        if alias.name.startswith("_"):
                            imported = _private_import_module(
                                node,
                                alias.name,
                                base_module=base_module,
                                owners=owners,
                            )
                            target_owner = _owner_for(imported, owners) if imported else None
                            key = (relative, imported or "", alias.name)
                            # Private names are internal to an owner, not each file.
                            same_owner_private = (
                                source_owner is not None
                                and source_owner == target_owner
                            )
                            if not same_owner_private and key not in private_allowlist:
                                issues.append(
                                    BoundaryIssue(
                                        code="architecture.private_import",
                                        file=relative,
                                        line=node.lineno,
                                        message=(
                                            f"private symbol {alias.name} imported "
                                            f"from {node.module or '<relative>'}"
                                        ),
                                    )
                                )

            if isinstance(node, ast.Call):
                call_name = _dotted_name(node.func)
                is_dynamic = bool(
                    call_name in dangerous_dynamic_names
                    or (call_name and call_name.endswith(".exec_module"))
                )
                if is_dynamic and call_name not in dynamic_allowlist.get(
                    relative, set()
                ):
                    issues.append(
                        BoundaryIssue(
                            code="architecture.dynamic_code_loading",
                            file=relative,
                            line=node.lineno,
                            message=f"dynamic call {call_name} is not allowlisted",
                        )
                    )

            if relative == frontend_file and isinstance(node, ast.Attribute):
                value = node.value
                if (
                    isinstance(value, ast.Attribute)
                    and value.attr == "application"
                    and isinstance(value.value, ast.Name)
                    and value.value.id == "self"
                    and node.attr not in frontend_allowed
                ):
                    issues.append(
                        BoundaryIssue(
                            code="architecture.frontend_internal_access",
                            file=relative,
                            line=node.lineno,
                            message=(
                                f"new self.application access is not frozen: "
                                f"{node.attr}"
                            ),
                        )
                    )

    return sorted(issues, key=lambda item: (item.file, item.line, item.code))


def load_config(path: Path) -> Mapping[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check repository boundaries")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument(
        "--config",
        type=Path,
        default=Path("architecture/boundaries.json"),
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    config_path = (
        args.config
        if args.config.is_absolute()
        else root / args.config
    )
    issues = check_repository(root, load_config(config_path))
    for issue in issues:
        print(issue.render())
    if issues:
        print(f"architecture boundary check failed: {len(issues)} issue(s)")
        return 1
    print("architecture boundary check passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
