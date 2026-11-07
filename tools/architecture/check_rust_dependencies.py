from __future__ import annotations

from dataclasses import dataclass, fields
import json
from pathlib import Path
import re
import sys
import tomllib
from typing import Any


ROOT = Path(__file__).resolve().parents[2]
POLICY_PATH = ROOT / "architecture/rust_dependency_policy.json"
DEPENDENCY_KINDS = {
    "dependencies": "normal",
    "build-dependencies": "build",
    "dev-dependencies": "dev",
}


class DependencyPolicyError(ValueError):
    pass


@dataclass(frozen=True)
class Package:
    manifest: Path
    document: dict[str, Any]


@dataclass(frozen=True)
class DependencyEdge:
    source: str
    package: str
    alias: str
    kind: str = "normal"
    target: str | None = None
    optional: bool = False
    default_features: bool = True
    features: tuple[str, ...] = ()
    activated_by: tuple[str, ...] = ()
    feature_requests: tuple[tuple[str, tuple[str, ...]], ...] = ()
    inherited: bool = False

    def describe(self) -> str:
        details = {field.name: getattr(self, field.name) for field in fields(self)}
        return json.dumps(details, sort_keys=True)


def read_manifest(path: Path) -> dict[str, Any]:
    return tomllib.loads(path.read_text(encoding="utf-8"))


def workspace_packages(root: Path = ROOT) -> dict[str, Package]:
    root = root.resolve()
    document = read_manifest(root / "Cargo.toml")
    workspace = document["workspace"]
    excluded = {
        path.resolve()
        for pattern in workspace.get("exclude", [])
        for path in root.glob(pattern)
    }
    manifests = {root / "Cargo.toml"} if "package" in document else set()
    for member in workspace.get("members", []):
        members = list(root.glob(member))
        if not members:
            raise DependencyPolicyError(f"workspace member has no matches: {member}")
        manifests.update(path.resolve() / "Cargo.toml" for path in members if path.resolve() not in excluded)
    packages: dict[str, Package] = {}
    for manifest in sorted(manifests):
        if not manifest.is_relative_to(root):
            raise DependencyPolicyError(f"workspace member is outside the managed root: {manifest}")
        package_document = read_manifest(manifest)
        name = package_document["package"]["name"]
        if name in packages:
            raise DependencyPolicyError(f"duplicate workspace package name: {name}")
        packages[name] = Package(manifest, package_document)
    return packages


def _strings(value: Any, label: str) -> tuple[str, ...]:
    if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
        raise DependencyPolicyError(f"{label} must be an array of strings")
    return tuple(sorted(set(value)))


def _boolean(specification: dict[str, Any], key: str, default: bool) -> bool:
    value = specification.get(key, default)
    if not isinstance(value, bool):
        raise DependencyPolicyError(f"dependency {key} must be a boolean")
    return value


def _path_package(
    alias: str,
    specification: dict[str, Any],
    base: Path,
    package_roots: dict[Path, str],
) -> str:
    target = (base / specification["path"]).resolve()
    name = package_roots.get(target)
    if name is None:
        raise DependencyPolicyError(f"{base / 'Cargo.toml'} uses an unmanaged path dependency: {alias} -> {target}")
    declared_name = specification.get("package", alias)
    if declared_name != name:
        raise DependencyPolicyError(f"{alias} declares package {declared_name}, but its managed path contains {name}")
    return name


def _resolved_specification(
    alias: str,
    value: Any,
    workspace_dependencies: dict[str, Any],
    manifest: Path,
    root: Path,
) -> tuple[dict[str, Any], Path, bool]:
    if isinstance(value, str):
        return {"version": value}, manifest.parent, False
    if not isinstance(value, dict):
        raise DependencyPolicyError(f"invalid dependency specification: {manifest}: {alias}")
    if "workspace" not in value:
        return value, manifest.parent, False
    if value["workspace"] is not True:
        raise DependencyPolicyError(f"workspace inheritance must be true: {manifest}: {alias}")
    if set(value) - {"workspace", "optional", "features", "default-features"}:
        raise DependencyPolicyError(f"inherited dependency cannot override its source/package: {manifest}: {alias}")
    if alias not in workspace_dependencies:
        raise DependencyPolicyError(f"workspace dependency is not declared: {manifest}: {alias}")
    base = workspace_dependencies[alias]
    specification = {"version": base} if isinstance(base, str) else dict(base)
    if value.get("default-features") is False and _boolean(specification, "default-features", True):
        raise DependencyPolicyError(
            f"disable inherited default features at the workspace owner for the reviewed MSRV: {alias}"
        )
    specification.update({key: item for key, item in value.items() if key not in {"workspace", "features"}})
    specification["features"] = sorted(set(
        _strings(base.get("features", []) if isinstance(base, dict) else [], "workspace dependency features")
        + _strings(value.get("features", []), "inherited dependency features")
    ))
    return specification, root, True


def _feature_effects(
    document: dict[str, Any], alias: str, optional: bool,
) -> tuple[tuple[str, ...], tuple[tuple[str, tuple[str, ...]], ...]]:
    features = {
        name: _strings(values, f"feature {name}")
        for name, values in document.get("features", {}).items()
    }
    implicit = optional and not any(f"dep:{alias}" in values for values in features.values())
    names = set(features) | ({alias} if implicit else set())
    activators: list[str] = []
    requests: list[tuple[str, tuple[str, ...]]] = []
    for feature in sorted(names):
        pending = [feature]
        visited: set[str] = set()
        activated = False
        requested: set[str] = set()
        while pending:
            item = pending.pop()
            if item in visited:
                continue
            visited.add(item)
            if item == f"dep:{alias}" or implicit and item == alias:
                activated = True
            dependency, separator, dependency_feature = item.partition("/")
            if separator and dependency in {alias, f"{alias}?"}:
                requested.add(dependency_feature)
                activated |= dependency == alias
            pending.extend(features.get(item, ()))
        if optional and activated:
            activators.append(feature)
        if requested:
            requests.append((feature, tuple(sorted(requested))))
    return tuple(activators), tuple(requests)


def _reject_source_overrides(document: dict[str, Any], location: Path) -> None:
    # Overrides can redirect otherwise external declarations into local code. Until
    # resolved metadata is reviewed, reject these rather than silently omit edges.
    overrides = list(document.get("replace", {}).values())
    overrides += [value for table in document.get("patch", {}).values() for value in table.values()]
    if document.get("paths") or any(isinstance(value, dict) and "path" in value for value in overrides):
        raise DependencyPolicyError(f"path source overrides require an explicit resolved-source review: {location}")


def internal_dependencies(root: Path, packages: dict[str, Package]) -> list[DependencyEdge]:
    root = root.resolve()
    workspace_document = read_manifest(root / "Cargo.toml")
    workspace_dependencies = workspace_document["workspace"].get("dependencies", {})
    package_roots = {package.manifest.parent.resolve(): name for name, package in packages.items()}
    _reject_source_overrides(workspace_document, root / "Cargo.toml")
    config_directories = {root}
    for package in packages.values():
        config_directories.update(parent for parent in package.manifest.parents if parent.is_relative_to(root))
    for directory in sorted(config_directories):
        for filename in ("config", "config.toml"):
            config = directory / ".cargo" / filename
            if config.is_file():
                _reject_source_overrides(read_manifest(config), config)
    for alias, value in workspace_dependencies.items():
        if isinstance(value, dict):
            if "optional" in value or "workspace" in value:
                raise DependencyPolicyError(f"invalid workspace dependency definition: {alias}")
            if "path" in value:
                _path_package(alias, value, root, package_roots)
    edges: list[DependencyEdge] = []
    for name, package in packages.items():
        scopes = [(None, package.document)]
        scopes.extend(package.document.get("target", {}).items())
        for target, scope in scopes:
            if target is not None:
                target_conditions(target)
            for table, kind in DEPENDENCY_KINDS.items():
                for alias, value in scope.get(table, {}).items():
                    specification, base, inherited = _resolved_specification(
                        alias, value, workspace_dependencies, package.manifest, root,
                    )
                    if "path" not in specification:
                        if specification.get("package", alias) in packages:
                            raise DependencyPolicyError(f"workspace package must use its managed path: {name}: {alias}")
                        continue
                    dependency = _path_package(alias, specification, base, package_roots)
                    optional = _boolean(specification, "optional", False)
                    activated_by, feature_requests = _feature_effects(package.document, alias, optional)
                    edges.append(DependencyEdge(
                        name, dependency, alias, kind, target, optional,
                        _boolean(specification, "default-features", True),
                        _strings(specification.get("features", []), "dependency features"),
                        activated_by, feature_requests, inherited,
                    ))
    return edges


# A clause is a conjunction of cfg literals; a condition is a disjunction of
# clauses. Unknown cfg keys stay symbolic. Never infer cfg values from a triple.
Literal = tuple[str, str | None, bool]
Conditions = tuple[frozenset[Literal], ...]
TRUE: Conditions = (frozenset(),)
FALSE: Conditions = ()
SINGLE_VALUE_CFG = {
    "$target", "target_os", "target_arch", "target_env", "target_vendor",
    "target_endian", "target_pointer_width", "target_abi", "panic",
}


def _consistent(literals: frozenset[Literal]) -> bool:
    positive: dict[str, str | None] = {}
    for key, value, enabled in literals:
        if (key, value, not enabled) in literals:
            return False
        if enabled and key in SINGLE_VALUE_CFG:
            if key in positive and positive[key] != value:
                return False
            positive[key] = value
    return not ({("target_family", "windows", True), ("target_family", "unix", True)} <= literals)


def _and(left: Conditions, right: Conditions) -> Conditions:
    clauses = {a | b for a in left for b in right if _consistent(a | b)}
    if len(clauses) > 1024:
        raise DependencyPolicyError("target condition exceeds the reviewed complexity limit")
    return tuple(clauses)


def _not(conditions: Conditions) -> Conditions:
    result = TRUE
    for clause in conditions:
        result = _and(result, tuple(frozenset({(key, value, not enabled)}) for key, value, enabled in clause))
    return result


class _CfgParser:
    token = re.compile(r'\s*("(?:[^"\\]|\\.)*"|[A-Za-z_][A-Za-z_0-9]*|[(),=])')

    def __init__(self, text: str):
        self.tokens: list[str] = []
        position = 0
        while position < len(text):
            match = self.token.match(text, position)
            if match is None:
                if not text[position:].strip():
                    break
                raise DependencyPolicyError(f"unsupported target condition: {text}")
            self.tokens.append(match[1])
            position = match.end()
        self.position = 0

    def take(self, expected: str | None = None) -> str:
        if self.position == len(self.tokens):
            raise DependencyPolicyError("incomplete target condition")
        value = self.tokens[self.position]
        self.position += 1
        if expected is not None and value != expected:
            raise DependencyPolicyError(f"expected {expected} in target condition, got {value}")
        return value

    def peek(self, token: str) -> bool:
        return self.position < len(self.tokens) and self.tokens[self.position] == token

    def expression(self) -> Conditions:
        name = self.take()
        if not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", name):
            raise DependencyPolicyError(f"invalid cfg identifier: {name}")
        if self.peek("("):
            self.take("(")
            children = []
            while not self.peek(")"):
                children.append(self.expression())
                if not self.peek(","):
                    break
                self.take(",")
            self.take(")")
            if name == "not" and len(children) == 1:
                return _not(children[0])
            if name == "any":
                return tuple(set(clause for child in children for clause in child))
            if name == "all":
                result = TRUE
                for child in children:
                    result = _and(result, child)
                return result
            raise DependencyPolicyError(f"unsupported cfg predicate: {name}")
        if self.peek("="):
            self.take("=")
            raw = self.take()
            if not raw.startswith('"'):
                raise DependencyPolicyError("cfg values must be quoted strings")
            return (frozenset({(name, json.loads(raw), True)}),)
        if name in {"true", "false"}:
            return TRUE if name == "true" else FALSE
        if name in {"windows", "unix"}:
            return (frozenset({("target_family", name, True)}),)
        return (frozenset({(name, None, True)}),)


def target_conditions(target: str | None) -> Conditions:
    if target is None:
        return TRUE
    if not re.match(r"^\s*cfg\s*\(", target):
        return (frozenset({("$target", target, True)}),)
    parser = _CfgParser(target)
    parser.take("cfg")
    parser.take("(")
    result = parser.expression()
    if parser.peek(","):
        parser.take(",")
    parser.take(")")
    if parser.position != len(parser.tokens):
        raise DependencyPolicyError(f"unexpected tokens in target condition: {target}")
    return result


def dependency_cycles(edges: list[DependencyEdge], packages: dict[str, Package]) -> list[str]:
    graph: dict[tuple[str, str], list[tuple[tuple[str, str], DependencyEdge, str]]] = {}
    for name in packages:
        for role in ("target", "host"):
            graph[name, role] = []
    for edge in edges:
        if edge.kind == "dev":
            continue
        proc_macro = packages[edge.package].document.get("lib", {}).get("proc-macro", False)
        for role in ("target", "host"):
            destination_role = "host" if edge.kind == "build" or proc_macro else role
            condition_role = "host" if edge.kind == "build" else role
            graph[edge.source, role].append(((edge.package, destination_role), edge, condition_role))
    cycles: set[str] = set()

    def visit(start: tuple[str, str], node: tuple[str, str], seen: set[tuple[str, str]],
              route: list[DependencyEdge], conditions: dict[str, Conditions]) -> None:
        for destination, edge, condition_role in graph[node]:
            combined = _and(conditions[condition_role], target_conditions(edge.target))
            if not combined:
                continue
            if destination == start:
                path = [*route, edge]
                kind = "build" if any(
                    item.kind == "build" or packages[item.package].document.get("lib", {}).get("proc-macro", False)
                    for item in path
                ) else "runtime"
                labels = [f"{item.source} -[{item.kind}, {item.target or 'all targets'}]-> " for item in path]
                cycles.add(f"possible {kind} dependency cycle ({start[1]} units): {''.join(labels)}{start[0]}")
            elif destination > start and destination not in seen:
                visit(start, destination, seen | {destination}, [*route, edge],
                      {**conditions, condition_role: combined})

    for start in sorted(graph):
        visit(start, start, {start}, [], {"target": TRUE, "host": TRUE})
    return sorted(cycles)


def reviewed_edges(policy: dict[str, Any]) -> set[DependencyEdge]:
    if policy.get("schema_version") != 2:
        raise DependencyPolicyError("Rust dependency policy must use typed schema_version 2")
    expected = {
        DependencyEdge(source, package, package)
        for source, dependencies in policy["internal_dependencies"].items()
        for package in _strings(dependencies, f"{source} reviewed dependencies")
    }
    records = policy.get("dependency_edges", [])
    overrides: set[tuple[str, str]] = set()
    detailed: set[DependencyEdge] = set()
    keys = {field.name for field in fields(DependencyEdge)}
    for record in records:
        if set(record) - keys:
            raise DependencyPolicyError(f"unknown policy edge fields: {sorted(set(record) - keys)}")
        source, package = record["source"], record["package"]
        if source not in policy["internal_dependencies"] or package not in policy["internal_dependencies"]:
            raise DependencyPolicyError(f"policy edge uses an unmanaged package: {source} -> {package}")
        kind = record.get("kind", "normal")
        if kind not in DEPENDENCY_KINDS.values():
            raise DependencyPolicyError(f"unknown policy dependency kind: {kind}")
        if kind == "normal":
            if package not in policy["internal_dependencies"][source]:
                raise DependencyPolicyError(f"normal policy edge lacks a reviewed consumer direction: {source} -> {package}")
            overrides.add((source, package))
        target = record.get("target")
        target_conditions(target)
        edge = DependencyEdge(
            source, package, record.get("alias", package), kind, target,
            _boolean(record, "optional", False), _boolean(record, "default_features", True),
            _strings(record.get("features", []), "policy dependency features"),
            _strings(record.get("activated_by", []), "policy feature activators"),
            tuple((name, _strings(values, "policy feature requests"))
                  for name, values in sorted(record.get("feature_requests", {}).items())),
            _boolean(record, "inherited", False),
        )
        if edge in detailed:
            raise DependencyPolicyError(f"duplicate reviewed policy edge: {edge.describe()}")
        detailed.add(edge)
    return {edge for edge in expected if (edge.source, edge.package) not in overrides} | detailed


def check_policy(root: Path, policy: dict[str, Any]) -> tuple[list[str], int, int]:
    packages = workspace_packages(root)
    expected = reviewed_edges(policy)
    edges = internal_dependencies(root, packages)
    failures: list[str] = []
    actual_names = set(packages)
    expected_names = set(policy["internal_dependencies"])
    if actual_names != expected_names:
        failures.append("workspace package set differs from the reviewed dependency policy: "
                        f"missing={sorted(expected_names - actual_names)}, "
                        f"unreviewed={sorted(actual_names - expected_names)}")
    for name in sorted(actual_names):
        if any(fragment in name for fragment in policy["forbidden_package_name_fragments"]):
            failures.append(f"forbidden catch-all package name: {name}")
    for label, difference in (("unreviewed", set(edges) - expected), ("missing reviewed", expected - set(edges))):
        failures.extend(f"{label} internal dependency edge: {edge.describe()}"
                        for edge in sorted(difference, key=DependencyEdge.describe))
    failures.extend(dependency_cycles(edges, packages))
    composition = set(policy["composition_packages"])
    if not composition <= actual_names:
        failures.append(f"composition roots are not workspace packages: {sorted(composition - actual_names)}")
    for edge in edges:
        if edge.kind != "dev" and edge.source not in composition and edge.package in composition:
            failures.append(f"non-composition package depends on a composition root: {edge.describe()}")
    runtime_consumers = {edge.package for edge in edges if edge.kind == "normal"}
    unused = sorted((actual_names - composition) - runtime_consumers)
    if unused:
        failures.append("workspace package has no reviewed runtime consumer: " + ", ".join(unused))
    return failures, len(packages), len(edges)


def main() -> int:
    try:
        policy = json.loads(POLICY_PATH.read_text(encoding="utf-8"))
        failures, package_count, edge_count = check_policy(ROOT, policy)
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"FAIL: Rust dependency policy could not be evaluated: {error}", file=sys.stderr)
        return 1
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"Rust dependency policy passed for {package_count} workspace packages and {edge_count} typed internal edges.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
