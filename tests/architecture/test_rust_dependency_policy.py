from __future__ import annotations

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys

import pytest

from tools.architecture import check_rust_dependencies as checker


ROOT = Path(__file__).resolve().parents[2]


def test_rust_dependency_policy_is_current_and_acyclic() -> None:
    result = subprocess.run(
        [sys.executable, "tools/architecture/check_rust_dependencies.py"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr or result.stdout
    assert "Rust dependency policy passed" in result.stdout


def test_maintenance_review_does_not_allow_unrelated_business_dependencies(tmp_path: Path) -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    allowed = policy["internal_dependencies"]["yichen-maintenance"]
    assert set(allowed) == {
        "yichen-file-native", "yichen-webview-native", "yichen-identity",
        "yichen-platform-credentials", "yichen-sqlite-native", "yichen-runtime", "yichen-process-native",
    }
    manifests = {name: "" for name in [*allowed, "yichen-resource"]}
    manifests["yichen-maintenance"] = (
        "[target.'cfg(windows)'.dependencies]\n"
        'yichen-file-native = { path = "../yichen-file-native" }\n'
        'yichen-process-native = { path = "../yichen-process-native", features = ["atomic-owned-process"] }\n'
        "[dependencies]\n" + "\n".join(f'{name} = {{ path = "../{name}" }}' for name in allowed
                                      if name not in {"yichen-process-native", "yichen-file-native"})
    )
    root = make_workspace(tmp_path, manifests)
    bounded = make_policy({name: allowed if name == "yichen-maintenance" else []
                           for name in manifests},
                          [e for e in policy["dependency_edges"] if e["source"] == "yichen-maintenance"],
                          composition=["yichen-maintenance", "yichen-resource"])
    assert checker.check_policy(root, bounded)[0] == []
    manifest = root / "yichen-maintenance/Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8") +
                        '\nyichen-resource = { path = "../yichen-resource" }', encoding="utf-8")
    assert any("unreviewed internal dependency edge" in failure
               for failure in checker.check_policy(root, bounded)[0])


def test_server_transfer_fixture_edge_does_not_authorize_a_production_dependency(tmp_path: Path) -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    edges = [edge for edge in policy["dependency_edges"]
             if edge["source"] == "yichen-server" and edge["package"] == "yichen-transfer"]
    assert edges == [{"source": "yichen-server", "package": "yichen-transfer", "kind": "dev"}]
    assert "yichen-transfer" not in policy["internal_dependencies"]["yichen-server"]
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nyichen-server = { path = "../yichen-server" }\nyichen-transfer = { path = "../yichen-transfer" }',
        "yichen-server": '[dev-dependencies]\nyichen-transfer = { path = "../yichen-transfer" }',
        "yichen-transfer": "",
    })
    bounded_policy = make_policy({
        "app": ["yichen-server", "yichen-transfer"], "yichen-server": [], "yichen-transfer": [],
    }, edges)
    assert checker.check_policy(root, bounded_policy)[0] == []

    source = root / "yichen-server/Cargo.toml"
    source.write_text(source.read_text(encoding="utf-8").replace("[dev-dependencies]", "[dependencies]"), encoding="utf-8")
    failures = checker.check_policy(root, bounded_policy)[0]
    assert any("unreviewed internal dependency edge" in failure for failure in failures)


@pytest.mark.parametrize("mutation", [
    "desktop_default", "adapter_default", "credentials_default", "another_feature", "unconditional_native",
])
def test_f14_diagnostic_edges_remain_explicit_and_the_native_loan_optional(
    tmp_path: Path, mutation: str,
) -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    feature = "f14-real-thread-diagnostics"
    desktop = "yichen-desktop"
    adapter = "yichen-platform-windows"
    credentials = "yichen-platform-credentials"
    native = "yichen-process-native"
    dependencies = {desktop: [adapter], adapter: [credentials], credentials: [native], native: []}
    edges = [edge for edge in policy["dependency_edges"]
             if edge["source"] in dependencies and edge["package"] in dependencies]
    assert len(edges) == 3
    assert next(edge for edge in edges if edge["source"] == credentials) == {
        "source": credentials, "package": native, "optional": True,
        "activated_by": [feature], "feature_requests": {feature: [feature]},
    }
    manifests = {
        desktop: f'[features]\n{feature} = ["{adapter}/{feature}"]\n[dependencies]\n{adapter} = {{ path = "../{adapter}" }}',
        adapter: f'[features]\n{feature} = ["{credentials}/{feature}"]\n[dependencies]\n{credentials} = {{ path = "../{credentials}" }}',
        credentials: f'[features]\n{feature} = ["dep:{native}", "{native}/{feature}"]\n[dependencies]\n{native} = {{ path = "../{native}", optional = true }}',
        native: f'[features]\n{feature} = []',
    }
    root = make_workspace(tmp_path, manifests)
    bounded_policy = make_policy(dependencies, edges, composition=[desktop])
    assert checker.check_policy(root, bounded_policy)[0] == []
    source = {
        "desktop_default": desktop, "adapter_default": adapter, "credentials_default": credentials,
        "another_feature": credentials, "unconditional_native": credentials,
    }[mutation]
    changed = manifests[source]
    if mutation.endswith("_default"):
        changed = changed.replace("[features]", f'[features]\ndefault = ["{feature}"]')
    elif mutation == "another_feature":
        changed = changed.replace("[features]", f'[features]\nanother = ["{feature}"]')
    else:
        changed = changed.replace(f'"dep:{native}", ', "").replace(", optional = true", "")
    manifest = root / source / "Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8").replace(manifests[source], changed), encoding="utf-8")
    failures = checker.check_policy(root, bounded_policy)[0]
    assert any("unreviewed internal dependency edge" in failure for failure in failures), failures


@pytest.mark.parametrize("mutation", [
    "notebook_to_files", "files_to_notebook", "contracts_to_notebook",
    "fixture_in_production", "extra_fixture_feature", "native_feature",
])
def test_mainline_module_edges_keep_exact_dependency_and_feature_boundaries(
    tmp_path: Path, mutation: str,
) -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    names = {
        "yichen-desktop", "yichen-components", "yichen-contracts",
        "yichen-notebook", "yichen-files", "yichen-file-native",
    }
    dependencies = {
        name: [dependency for dependency in policy["internal_dependencies"][name] if dependency in names]
        for name in names
    }
    edges = [edge for edge in policy["dependency_edges"]
             if edge["source"] in names and edge["package"] in names]
    assert dependencies["yichen-notebook"] == ["yichen-contracts"]
    assert dependencies["yichen-files"] == ["yichen-contracts", "yichen-file-native"]
    assert edges == [{
        "source": "yichen-desktop", "package": "yichen-components",
        "kind": "dev", "features": ["legacy-test-fixtures"],
    }]
    manifests = {
        name: "[dependencies]\n" + "\n".join(
            f'{dependency} = {{ path = "../{dependency}" }}' for dependency in dependencies[name]
        )
        for name in names
    }
    manifests["yichen-desktop"] += (
        '\n[dev-dependencies]\nyichen-components = { path = "../yichen-components", '
        'features = ["legacy-test-fixtures"] }'
    )
    root = make_workspace(tmp_path, manifests)
    bounded_policy = make_policy(dependencies, edges, composition=["yichen-desktop"])
    assert checker.check_policy(root, bounded_policy)[0] == []

    if mutation in {"notebook_to_files", "files_to_notebook", "contracts_to_notebook"}:
        source, target = {
            "notebook_to_files": ("yichen-notebook", "yichen-files"),
            "files_to_notebook": ("yichen-files", "yichen-notebook"),
            "contracts_to_notebook": ("yichen-contracts", "yichen-notebook"),
        }[mutation]
        changed = manifests[source] + f'\n{target} = {{ path = "../{target}" }}'
    else:
        source = "yichen-files" if mutation == "native_feature" else "yichen-desktop"
        changed = manifests[source]
        if mutation == "fixture_in_production":
            changed = changed.replace(
                'yichen-components = { path = "../yichen-components" }',
                'yichen-components = { path = "../yichen-components", features = ["legacy-test-fixtures"] }',
            )
        elif mutation == "extra_fixture_feature":
            changed = changed.replace('["legacy-test-fixtures"]', '["legacy-test-fixtures", "unreviewed"]')
        else:
            changed = changed.replace(
                'yichen-file-native = { path = "../yichen-file-native" }',
                'yichen-file-native = { path = "../yichen-file-native", features = ["unreviewed"] }',
            )
    manifest_path = root / source / "Cargo.toml"
    original = manifest_path.read_text(encoding="utf-8")
    manifest_path.write_text(original.replace(manifests[source], changed), encoding="utf-8")
    failures = checker.check_policy(root, bounded_policy)[0]
    assert any("unreviewed internal dependency edge" in failure for failure in failures), failures


def test_resource_document_material_consumers_use_the_shared_tool() -> None:
    resource_stage3 = ROOT / "crates/yichen-resource/src/stage3"
    source = (resource_stage3 / "mod.rs").read_text(encoding="utf-8")
    assert not (resource_stage3 / "material.rs").exists()
    assert "mod material;" not in source
    assert "pub use material::" not in source
    assert "Stage3Material" not in source
    desktop = ROOT / "apps/yichen-desktop/src-tauri/src"
    runtime = (desktop / "resource_stage3_knowledge_runtime.rs").read_text(encoding="utf-8")
    assert "use yichen_document_native::{" in runtime
    assert "Stage3Material" not in runtime
    checkpoint = (desktop / "resource_stage3_ocr_checkpoint.rs").read_text(encoding="utf-8")
    assert "use yichen_document_native::MATERIAL_WORKER_MAX_PAGES;" in checkpoint
    tool = (ROOT / "crates/yichen-document-native/src/lib.rs").read_text(encoding="utf-8")
    assert "../../yichen-resource/" not in tool
    assert "../../../apps/" not in tool


@pytest.mark.parametrize("mutation", ["tool_to_resource", "tool_to_desktop", "extra_tool_feature"])
def test_shared_document_tool_remains_below_business_modules(tmp_path: Path, mutation: str) -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    desktop, resource, tool = "yichen-desktop", "yichen-resource", "yichen-document-native"
    names = {desktop, resource, tool}
    dependencies = {
        name: [dependency for dependency in policy["internal_dependencies"][name] if dependency in names]
        for name in names
    }
    assert dependencies == {desktop: [tool, resource], resource: [], tool: []}
    manifests = {
        name: "[dependencies]\n" + "\n".join(
            f'{dependency} = {{ path = "../{dependency}" }}' for dependency in dependencies[name]
        )
        for name in names
    }
    root = make_workspace(tmp_path, manifests)
    bounded_policy = make_policy(dependencies, composition=[desktop])
    assert checker.check_policy(root, bounded_policy)[0] == []
    if mutation == "extra_tool_feature":
        source = desktop
        changed = manifests[source].replace(
            f'{tool} = {{ path = "../{tool}" }}',
            f'{tool} = {{ path = "../{tool}", features = ["unreviewed"] }}',
        )
    else:
        source = tool
        target = resource if mutation == "tool_to_resource" else desktop
        changed = manifests[source] + f'\n{target} = {{ path = "../{target}" }}'
    manifest = root / source / "Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8").replace(manifests[source], changed), encoding="utf-8")
    failures = checker.check_policy(root, bounded_policy)[0]
    assert any("unreviewed internal dependency edge" in failure for failure in failures), failures


def test_u97_native_renderer_registration_is_exact() -> None:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    renderer = "yichen-data-chart-renderer"
    assert policy["composition_packages"] == ["yichen-desktop", "yichen-remote-client", renderer]
    assert policy["internal_dependencies"][renderer] == [
        "yichen-file-native", "yichen-process-native", "yichen-webview-native",
    ]
    reviewed = checker.reviewed_edges(policy)
    assert {edge for edge in reviewed if edge.source == renderer or (
        edge.source == "yichen-desktop" and edge.package == "yichen-component-realm"
    )} == {
        checker.DependencyEdge("yichen-desktop", "yichen-component-realm", "yichen-component-realm"),
        checker.DependencyEdge(renderer, "yichen-file-native", "yichen-file-native", target="cfg(windows)"),
        checker.DependencyEdge(renderer, "yichen-process-native", "yichen-process-native", target="cfg(windows)"),
        checker.DependencyEdge(
            renderer, "yichen-webview-native", "yichen-webview-native", target="cfg(windows)",
            feature_requests=(("exit-diagnostics", ("browser-exit-diagnostics",)),),
        ),
    }


@pytest.fixture
def u97_workspace(tmp_path: Path) -> tuple[Path, dict]:
    policy = json.loads((ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8"))
    manifests = {
        "yichen-desktop": (
            '[features]\nbrowser-service-real-e2e = ["yichen-webview-native/browser-profile-e2e"]\n'
            '[dependencies]\n'
            'yichen-component-realm = { path = "../yichen-component-realm" }\n'
            'yichen-file-native = { path = "../yichen-file-native" }\n'
            'yichen-process-native = { path = "../yichen-process-native" }\n'
            'yichen-webview-native = { path = "../yichen-webview-native" }\n'
        ),
        "yichen-data-chart-renderer": (
            '[features]\nexit-diagnostics = ["yichen-webview-native/browser-exit-diagnostics"]\n'
            '[target.\'cfg(windows)\'.dependencies]\n'
            'yichen-file-native = { path = "../yichen-file-native" }\n'
            'yichen-process-native = { path = "../yichen-process-native" }\n'
            'yichen-webview-native = { path = "../yichen-webview-native" }\n'
        ),
        "yichen-component-realm": (
            '[target.\'cfg(windows)\'.dependencies]\n'
            'yichen-file-native = { path = "../yichen-file-native" }\n'
            'yichen-webview-native = { path = "../yichen-webview-native" }\n'
        ),
        "yichen-file-native": "",
        "yichen-webview-native": (
            '[dependencies]\nyichen-process-native = { path = "../yichen-process-native" }\n'
        ),
        "yichen-process-native": "",
    }
    dependencies = {
        name: [dependency for dependency in policy["internal_dependencies"][name] if dependency in manifests]
        for name in manifests
    }
    edges = [edge for edge in policy["dependency_edges"]
             if edge["source"] in manifests and edge["package"] in manifests]
    composition = [name for name in policy["composition_packages"] if name in manifests]
    return make_workspace(tmp_path, manifests), make_policy(dependencies, edges, composition)


def test_u97_standalone_renderer_only_uses_the_explicit_composition_exemption(
    u97_workspace: tuple[Path, dict],
) -> None:
    root, policy = u97_workspace
    assert checker.check_policy(root, policy) == ([], 6, 10)
    policy["composition_packages"].remove("yichen-data-chart-renderer")
    assert checker.check_policy(root, policy)[0] == [
        "workspace package has no reviewed runtime consumer: yichen-data-chart-renderer",
    ]


def assert_u97_edge_drift_is_rejected(root: Path, policy: dict, source: str, package: str) -> None:
    actual = next(edge for edge in parsed_edges(root) if edge.source == source and edge.package == package)
    reviewed = next(edge for edge in checker.reviewed_edges(policy)
                    if edge.source == source and edge.package == package)
    assert actual != reviewed
    failures = checker.check_policy(root, policy)[0]
    assert f"unreviewed internal dependency edge: {actual.describe()}" in failures, failures
    assert f"missing reviewed internal dependency edge: {reviewed.describe()}" in failures, failures


def test_desktop_browser_test_profile_cannot_become_default(u97_workspace: tuple[Path, dict]) -> None:
    root, policy = u97_workspace
    manifest = root / "yichen-desktop/Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8").replace(
        "[features]", '[features]\ndefault = ["browser-service-real-e2e"]'), encoding="utf-8")
    assert_u97_edge_drift_is_rejected(root, policy, "yichen-desktop", "yichen-webview-native")


@pytest.mark.parametrize("source,package", [
    ("yichen-desktop", "yichen-component-realm"),
    ("yichen-desktop", "yichen-process-native"),
    ("yichen-desktop", "yichen-webview-native"),
    ("yichen-data-chart-renderer", "yichen-file-native"),
    ("yichen-data-chart-renderer", "yichen-process-native"),
    ("yichen-data-chart-renderer", "yichen-webview-native"),
])
@pytest.mark.parametrize("mutation", ["target", "other_target", "build", "dev", "optional", "feature", "defaults"])
def test_u97_reviewed_dependency_shapes_cannot_drift(
    u97_workspace: tuple[Path, dict], source: str, package: str, mutation: str,
) -> None:
    root, policy = u97_workspace
    manifest = root / source / "Cargo.toml"
    original = manifest.read_text(encoding="utf-8")
    specification = f'{package} = {{ path = "../{package}" }}'
    assert original.count(specification) == 1
    original_table = "dependencies" if source == "yichen-desktop" else "target.'cfg(windows)'.dependencies"
    table = original_table
    options = ""
    if mutation == "target":
        table = "target.'cfg(windows)'.dependencies" if source == "yichen-desktop" else "dependencies"
    elif mutation == "other_target":
        table = "target.'cfg(unix)'.dependencies"
    elif mutation in {"build", "dev"}:
        table = original_table.removesuffix("dependencies") + f"{mutation}-dependencies"
    elif mutation == "optional":
        options = ", optional = true"
    elif mutation == "defaults":
        options = ", default-features = false"
    else:
        feature = {
            "yichen-component-realm": "connection-policy-diagnostic",
            "yichen-file-native": "read-diagnostics",
            "yichen-process-native": "f14-real-thread-diagnostics",
            "yichen-webview-native": "browser-exit-diagnostics",
        }[package]
        options = f', features = ["{feature}"]'
    replacement = f'{package} = {{ path = "../{package}"{options} }}'
    if table == original_table:
        changed = original.replace(specification, replacement)
    else:
        changed = original.replace(specification, "") + f"\n[{table}]\n{replacement}\n"
    manifest.write_text(changed, encoding="utf-8")
    assert_u97_edge_drift_is_rejected(root, policy, source, package)


@pytest.mark.parametrize("mutation", ["default", "another_feature", "rename", "request", "extra", "missing"])
def test_u97_exit_diagnostics_feature_request_stays_exact_and_opt_in(
    u97_workspace: tuple[Path, dict], mutation: str,
) -> None:
    root, policy = u97_workspace
    manifest = root / "yichen-data-chart-renderer/Cargo.toml"
    original = manifest.read_text(encoding="utf-8")
    feature = 'exit-diagnostics = ["yichen-webview-native/browser-exit-diagnostics"]'
    replacement = {
        "default": feature + '\ndefault = ["exit-diagnostics"]',
        "another_feature": feature + '\nanother = ["exit-diagnostics"]',
        "rename": feature.replace("exit-diagnostics =", "unreviewed ="),
        "request": feature.replace("/browser-exit-diagnostics", "/unreviewed"),
        "extra": feature.replace('"]', '", "yichen-webview-native/unreviewed"]'),
        "missing": "exit-diagnostics = []",
    }[mutation]
    manifest.write_text(original.replace(feature, replacement), encoding="utf-8")
    assert_u97_edge_drift_is_rejected(root, policy, "yichen-data-chart-renderer", "yichen-webview-native")


@pytest.mark.parametrize("source,package", [
    ("yichen-desktop", "yichen-data-chart-renderer"),
    ("yichen-data-chart-renderer", "yichen-component-realm"),
    ("yichen-data-chart-renderer", "yichen-desktop"),
])
def test_u97_composition_entry_does_not_authorize_extra_dependencies(
    u97_workspace: tuple[Path, dict], source: str, package: str,
) -> None:
    root, policy = u97_workspace
    manifest = root / source / "Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf-8") + f'{package} = {{ path = "../{package}" }}\n',
                        encoding="utf-8")
    actual = next(edge for edge in parsed_edges(root) if edge.source == source and edge.package == package)
    failures = checker.check_policy(root, policy)[0]
    assert f"unreviewed internal dependency edge: {actual.describe()}" in failures, failures


@pytest.mark.parametrize("source", ["yichen-component-realm", "yichen-file-native"])
@pytest.mark.parametrize("kind", ["normal", "build"])
def test_u97_non_composition_crates_cannot_consume_the_renderer_or_bypass_cycles(
    u97_workspace: tuple[Path, dict], source: str, kind: str,
) -> None:
    root, policy = u97_workspace
    renderer = "yichen-data-chart-renderer"
    table = "dependencies" if kind == "normal" else "build-dependencies"
    manifest = root / source / "Cargo.toml"
    manifest.write_text(
        manifest.read_text(encoding="utf-8") + f'\n[{table}]\n{renderer} = {{ path = "../{renderer}" }}\n',
        encoding="utf-8",
    )
    # Even reviewing an incoming edge cannot turn a module into an assembly root.
    if kind == "normal":
        policy["internal_dependencies"][source].append(renderer)
    else:
        policy["dependency_edges"].append({"source": source, "package": renderer, "kind": kind})
    failures = checker.check_policy(root, policy)[0]
    actual = checker.DependencyEdge(source, renderer, renderer, kind=kind)
    assert not any("unreviewed internal dependency edge" in failure for failure in failures), failures
    assert f"non-composition package depends on a composition root: {actual.describe()}" in failures, failures
    if source == "yichen-file-native":
        cycle_kind = "runtime" if kind == "normal" else "build"
        assert any(f"possible {cycle_kind} dependency cycle" in failure for failure in failures), failures


def make_workspace(tmp_path: Path, manifests: dict[str, str], workspace: str = "") -> Path:
    root = tmp_path / "workspace"
    root.mkdir()
    members = ", ".join(f'"{name}"' for name in manifests)
    (root / "Cargo.toml").write_text(f"[workspace]\nmembers = [{members}]\n{workspace}", encoding="utf-8")
    for name, body in manifests.items():
        directory = root / name
        directory.mkdir()
        (directory / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\n{body}', encoding="utf-8",
        )
    return root


def make_policy(dependencies: dict[str, list[str]], details: list[dict] | None = None,
                composition: list[str] | None = None) -> dict:
    return {
        "schema_version": 2,
        "composition_packages": composition if composition is not None else ["app"],
        "forbidden_package_name_fragments": ["common", "utils"],
        "internal_dependencies": dependencies,
        "dependency_edges": details or [],
    }


def parsed_edges(root: Path) -> list[checker.DependencyEdge]:
    return checker.internal_dependencies(root, checker.workspace_packages(root))


def test_plain_reviewed_runtime_edge_is_compatible(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nbase = { path = "../base" }', "base": ""})
    assert checker.check_policy(root, make_policy({"app": ["base"], "base": []})) == ([], 2, 1)


@pytest.mark.parametrize("table,kind,target", [
    ("dependencies", "normal", None),
    ("build-dependencies", "build", None),
    ("dev-dependencies", "dev", None),
    ("target.'cfg(windows)'.dependencies", "normal", "cfg(windows)"),
    ("target.'cfg(windows)'.build-dependencies", "build", "cfg(windows)"),
    ("target.'cfg(windows)'.dev-dependencies", "dev", "cfg(windows)"),
])
def test_all_dependency_domains_require_exact_review(tmp_path: Path, table: str, kind: str,
                                                     target: str | None) -> None:
    root = make_workspace(tmp_path, {"app": f'[{table}]\nbase = {{ path = "../base" }}', "base": ""})
    policy = make_policy({"app": [], "base": []})
    failures, _, _ = checker.check_policy(root, policy)
    assert any("unreviewed internal dependency edge" in failure for failure in failures)
    edge = parsed_edges(root)[0]
    assert (edge.package, edge.kind, edge.target) == ("base", kind, target)
    if kind == "normal":
        policy["internal_dependencies"]["app"] = ["base"]
    if kind != "normal" or target is not None:
        policy["dependency_edges"] = [{"source": "app", "package": "base", "kind": kind, "target": target}]
    if kind != "normal":
        policy["composition_packages"].append("base")
    assert checker.check_policy(root, policy)[0] == []


def test_moving_a_reviewed_edge_under_windows_does_not_inherit_unconditional_approval(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[target.\'cfg(windows)\'.dependencies]\nbase = { path = "../base" }', "base": "",
    })
    failures, _, _ = checker.check_policy(root, make_policy({"app": ["base"], "base": []}))
    assert any("unreviewed internal dependency edge" in failure for failure in failures)
    assert any("missing reviewed internal dependency edge" in failure for failure in failures)


@pytest.mark.parametrize("table,kind,target", [
    ("dependencies", "normal", None),
    ("build-dependencies", "build", None),
    ("dev-dependencies", "dev", None),
    ("target.'cfg(windows)'.dependencies", "normal", "cfg(windows)"),
    ("target.'cfg(windows)'.build-dependencies", "build", "cfg(windows)"),
    ("target.'cfg(windows)'.dev-dependencies", "dev", "cfg(windows)"),
])
def test_workspace_inheritance_uses_workspace_relative_alias_and_additive_features(
    tmp_path: Path, table: str, kind: str, target: str | None,
) -> None:
    root = make_workspace(tmp_path, {
        "app": f'[{table}]\nrenamed = {{ workspace = true, features = ["member"] }}', "base": "",
    }, '[workspace.dependencies]\nrenamed = { package = "base", path = "base", default-features = false, features = ["shared"] }')
    edge = parsed_edges(root)[0]
    assert edge == checker.DependencyEdge(
        "app", "base", "renamed", kind, target, default_features=False,
        features=("member", "shared"), inherited=True,
    )
    policy = make_policy({"app": ["base"] if kind == "normal" else [], "base": []}, [{
        "source": "app", "package": "base", "alias": "renamed", "kind": kind, "target": target,
        "default_features": False, "features": ["shared", "member"], "inherited": True,
    }], composition=["app", "base"])
    assert checker.check_policy(root, policy)[0] == []
    policy["dependency_edges"] = []
    assert any("unreviewed internal dependency edge" in failure for failure in checker.check_policy(root, policy)[0])


def test_inherited_default_features_cannot_appear_disabled_against_reviewed_msrv(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nbase = { workspace = true, default-features = false }', "base": "",
    }, '[workspace.dependencies]\nbase = { path = "base" }')
    with pytest.raises(checker.DependencyPolicyError, match="workspace owner for the reviewed MSRV"):
        parsed_edges(root)


@pytest.mark.parametrize("table", [
    "dependencies", "dev-dependencies", "build-dependencies",
    "target.'cfg(windows)'.dependencies", "target.'cfg(unix)'.dev-dependencies",
    "target.'cfg(unix)'.build-dependencies",
])
def test_unmanaged_paths_cannot_hide_in_any_dependency_domain(tmp_path: Path, table: str) -> None:
    root = make_workspace(tmp_path, {"app": f'[{table}]\nunmanaged = {{ path = "../unmanaged" }}'})
    with pytest.raises(checker.DependencyPolicyError, match="unmanaged path dependency"):
        parsed_edges(root)


def test_unused_workspace_path_definitions_are_managed_too(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": ""},
                          '[workspace.dependencies]\nunmanaged = { path = "unmanaged" }')
    with pytest.raises(checker.DependencyPolicyError, match="unmanaged path dependency"):
        parsed_edges(root)


@pytest.mark.parametrize("override", [
    '[patch.crates-io]\nexternal = { path = "unmanaged" }',
    '[replace]\n"external:0.1.0" = { path = "unmanaged" }',
])
def test_path_source_overrides_fail_closed_instead_of_omitting_edges(tmp_path: Path, override: str) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nexternal = "0.1"'}, override)
    with pytest.raises(checker.DependencyPolicyError, match="resolved-source review"):
        parsed_edges(root)


@pytest.mark.parametrize("location,configuration", [
    (".cargo/config.toml", 'paths = ["../unmanaged"]'),
    (".cargo/config", '[patch.crates-io]\nexternal = { path = "../unmanaged" }'),
    ("app/.cargo/config.toml", 'paths = ["../../unmanaged"]'),
])
def test_repository_cargo_configuration_cannot_redirect_unreviewed_local_code(
    tmp_path: Path, location: str, configuration: str,
) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nexternal = "0.1"'})
    config = root / location
    config.parent.mkdir(parents=True)
    config.write_text(configuration, encoding="utf-8")
    with pytest.raises(checker.DependencyPolicyError, match="resolved-source review"):
        parsed_edges(root)


def test_alias_resolves_package_identity_not_the_dependency_key(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nrenamed = { package = "base", path = "../base" }', "base": "",
    })
    edge = parsed_edges(root)[0]
    assert (edge.package, edge.alias) == ("base", "renamed")
    failures, _, _ = checker.check_policy(root, make_policy({"app": ["base"], "base": []}))
    assert any("unreviewed internal dependency edge" in failure for failure in failures)


def test_package_name_cannot_lie_about_managed_path_identity(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nwrong = { path = "../base" }', "base": ""})
    with pytest.raises(checker.DependencyPolicyError, match="managed path contains base"):
        parsed_edges(root)


def test_registry_reference_cannot_impersonate_reviewed_workspace_package(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nbase = "0.1"', "base": ""})
    with pytest.raises(checker.DependencyPolicyError, match="must use its managed path"):
        parsed_edges(root)


def test_optional_host_feature_is_reviewed_even_with_no_default_features(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[features]\ndefault = []\nhost = ["dep:base"]\n'
               '[dependencies]\nbase = { path = "../base", optional = true }', "base": "",
    })
    edge = parsed_edges(root)[0]
    assert edge.optional and edge.activated_by == ("host",)
    policy = make_policy({"app": ["base"], "base": []})
    assert any("unreviewed internal dependency edge" in failure for failure in checker.check_policy(root, policy)[0])
    policy["dependency_edges"] = [{"source": "app", "package": "base", "optional": True, "activated_by": ["host"]}]
    assert checker.check_policy(root, policy)[0] == []


def test_feature_closure_distinguishes_strong_and_weak_dependency_requests(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[features]\ndefault = ["indirect"]\nindirect = ["host"]\nhost = ["dep:renamed"]\n'
               'weak = ["renamed?/diagnostic"]\nstrong = ["renamed/extra"]\n'
               '[dependencies]\nrenamed = { package = "base", path = "../base", optional = true }', "base": "",
    })
    edge = parsed_edges(root)[0]
    assert edge.activated_by == ("default", "host", "indirect", "strong")
    assert edge.feature_requests == (("strong", ("extra",)), ("weak", ("diagnostic",)))


def test_optional_alias_has_implicit_feature_until_dep_syntax_hides_it(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[features]\ndefault = ["renamed"]\n'
               '[dependencies]\nrenamed = { package = "base", path = "../base", optional = true }', "base": "",
    })
    assert parsed_edges(root)[0].activated_by == ("default", "renamed")


def test_explicit_dev_backedge_is_not_a_runtime_cycle(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nbase = { path = "../base" }',
        "base": '[dev-dependencies]\napp = { path = "../app" }',
    })
    policy = make_policy({"app": ["base"], "base": []}, [{"source": "base", "package": "app", "kind": "dev"}])
    assert checker.check_policy(root, policy)[0] == []
    policy["dependency_edges"] = []
    assert any("unreviewed internal dependency edge" in failure for failure in checker.check_policy(root, policy)[0])


@pytest.mark.parametrize("table,cycle_kind", [("dependencies", "runtime"), ("build-dependencies", "build")])
def test_production_cycles_are_not_exempted_by_policy(tmp_path: Path, table: str, cycle_kind: str) -> None:
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nbase = { path = "../base" }',
        "base": f'[{table}]\napp = {{ path = "../app" }}',
    })
    policy = make_policy({"app": ["base"], "base": ["app"] if table == "dependencies" else []},
                         [] if table == "dependencies" else [{"source": "base", "package": "app", "kind": "build"}])
    failures, _, _ = checker.check_policy(root, policy)
    assert any(f"{cycle_kind} dependency cycle" in failure for failure in failures)
    assert any("non-composition package depends on a composition root" in failure for failure in failures)


@pytest.mark.parametrize("kind", ["dev", "build"])
def test_dev_or_build_consumer_cannot_satisfy_runtime_consumer_invariant(tmp_path: Path, kind: str) -> None:
    root = make_workspace(tmp_path, {"app": f'[{kind}-dependencies]\nbase = {{ path = "../base" }}', "base": ""})
    policy = make_policy({"app": [], "base": []}, [{"source": "app", "package": "base", "kind": kind}])
    failures, _, _ = checker.check_policy(root, policy)
    assert failures == ["workspace package has no reviewed runtime consumer: base"]


@pytest.mark.parametrize("forward,backward", [
    ("cfg(windows)", "cfg(unix)"),
    ("cfg(windows)", "cfg(not(windows))"),
    ('cfg(target_os = "windows")', 'cfg(target_os = "linux")'),
    ('cfg(any(target_os = "windows", target_os = "macos"))', 'cfg(all(unix, target_os = "linux"))'),
    ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"),
    ("cfg(any())", "cfg(all())"),
])
def test_mutually_exclusive_target_edges_do_not_make_one_build_cycle(
    tmp_path: Path, forward: str, backward: str,
) -> None:
    root = make_workspace(tmp_path, {
        "app": f'[target.\'{forward}\'.dependencies]\nbase = {{ path = "../base" }}',
        "base": f'[target.\'{backward}\'.dependencies]\napp = {{ path = "../app" }}',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages) == []


def test_overlapping_nested_targets_still_report_runtime_cycle(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[target.\'cfg(any(windows, unix))\'.dependencies]\nbase = { path = "../base" }',
        "base": '[target.\'cfg(all(windows, not(target_arch = "aarch64")))\'.dependencies]\napp = { path = "../app" }',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages)


def test_optional_runtime_cycle_is_checked_across_selectable_features(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[dependencies]\nbase = { path = "../base", optional = true }',
        "base": '[dependencies]\napp = { path = "../app", optional = true }',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages)


def test_host_build_units_do_not_merge_mutually_exclusive_host_conditions(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[target.\'cfg(windows)\'.build-dependencies]\nbase = { path = "../base" }',
        "base": '[target.\'cfg(unix)\'.dependencies]\napp = { path = "../app" }',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages) == []


def test_proc_macro_dependency_switches_to_host_units(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[target.\'cfg(windows)\'.dependencies]\nbase = { path = "../base" }',
        "base": '[lib]\nproc-macro = true\n[target.\'cfg(unix)\'.dependencies]\napp = { path = "../app" }',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages) == []


def test_multi_valued_target_family_is_not_mistaken_for_a_single_value(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {
        "app": '[target.\'cfg(target_family = "wasm")\'.dependencies]\nbase = { path = "../base" }',
        "base": '[target.\'cfg(unix)\'.dependencies]\napp = { path = "../app" }',
    })
    packages = checker.workspace_packages(root)
    assert checker.dependency_cycles(checker.internal_dependencies(root, packages), packages)


@pytest.mark.parametrize("target", ["cfg(some(windows))", "cfg(not(windows, unix))", "cfg(windows) extra", "cfg(all("])
def test_unparsed_target_conditions_fail_closed(target: str) -> None:
    with pytest.raises(checker.DependencyPolicyError):
        checker.target_conditions(target)


def test_workspace_root_package_globs_and_excludes_are_not_omitted(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": "", "base": ""})
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["?pp", "b*"]\nexclude = ["base"]\n'
        '[package]\nname = "root"\nversion = "0.1.0"\n', encoding="utf-8",
    )
    assert set(checker.workspace_packages(root)) == {"app", "root"}


def test_duplicate_workspace_package_identity_is_rejected(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": "", "base": ""})
    (root / "base/Cargo.toml").write_text('[package]\nname = "app"\nversion = "0.1.0"', encoding="utf-8")
    with pytest.raises(checker.DependencyPolicyError, match="duplicate workspace package"):
        checker.workspace_packages(root)


def test_policy_detail_cannot_add_an_unreviewed_normal_direction() -> None:
    policy = make_policy({"app": [], "base": []}, [{"source": "app", "package": "base", "optional": True}])
    with pytest.raises(checker.DependencyPolicyError, match="lacks a reviewed consumer direction"):
        checker.reviewed_edges(policy)


def test_stale_detailed_policy_edges_do_not_silently_pass(tmp_path: Path) -> None:
    root = make_workspace(tmp_path, {"app": '[dependencies]\nbase = { path = "../base" }', "base": ""})
    policy = make_policy({"app": ["base"], "base": []}, [{"source": "base", "package": "app", "kind": "dev"}])
    assert any("missing reviewed internal dependency edge" in failure for failure in checker.check_policy(root, policy)[0])


def test_old_untyped_schema_cannot_claim_complete_audit() -> None:
    policy = make_policy({"app": []})
    policy["schema_version"] = 1
    with pytest.raises(checker.DependencyPolicyError, match="typed schema_version 2"):
        checker.reviewed_edges(policy)


def test_policy_duplicate_or_unknown_edge_fields_fail_closed() -> None:
    policy = make_policy({"app": ["base"], "base": []}, [{"source": "app", "package": "base", "optional": True}])
    duplicate = deepcopy(policy)
    duplicate["dependency_edges"] *= 2
    with pytest.raises(checker.DependencyPolicyError, match="duplicate reviewed policy edge"):
        checker.reviewed_edges(duplicate)
    policy["dependency_edges"][0]["allow_any_target"] = True
    with pytest.raises(checker.DependencyPolicyError, match="unknown policy edge fields"):
        checker.reviewed_edges(policy)
