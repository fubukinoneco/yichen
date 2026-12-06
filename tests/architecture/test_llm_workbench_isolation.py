from __future__ import annotations

import ast
import importlib.util
import json
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parents[2]
WORKBENCH_ROOT = PROJECT_ROOT / "core" / "yichen_llm_workbench"


def _source_between(source: str, start: str, end: str) -> str:
    return source.split(start, 1)[1].split(end, 1)[0]


def test_workbench_desktop_commands_offload_blocking_sidecar_exchange() -> None:
    component = (
        PROJECT_ROOT / "apps/yichen-desktop/src-tauri/src/component_llm_workbench.rs"
    ).read_text(encoding="utf-8")
    main = (
        PROJECT_ROOT / "apps/yichen-desktop/src-tauri/src/main.rs"
    ).read_text(encoding="utf-8")

    component_commands = (
        "component_llm_workbench_task_submit",
        "component_llm_workbench_task_get",
        "component_llm_workbench_task_list",
        "component_llm_workbench_task_cancel",
        "component_llm_workbench_terminal_report_pull",
        "component_llm_workbench_terminal_report_ack",
    )
    for command in component_commands:
        wrapper = _source_between(
            component,
            f"pub(crate) async fn {command}(",
            "\n}",
        )
        spawn_index = wrapper.index("tauri::async_runtime::spawn_blocking(move || {")
        assert spawn_index < wrapper.index("app.state::<DesktopIdentityState>()")
        assert spawn_index < wrapper.index(f"{command}_blocking(")
        assert ".await" in wrapper
        blocking = _source_between(component, f"\nfn {command}_blocking(", "\n}")
        if command == "component_llm_workbench_task_submit":
            assert "component_llm_workbench_task_submit_with_private_blocking(" in blocking
            assert blocking.count("None,") == 2
            blocking = _source_between(component, "\nfn component_llm_workbench_task_submit_with_private_blocking(", "\n}")
        assert "validate_request(" in blocking
        assert "&request" in blocking
        if command == "component_llm_workbench_task_submit":
            assert "(None, None) => identity" in blocking
            assert ".authenticated_native_identity_context()?" in blocking
            assert '.ok_or("identity.authentication_required")?' in blocking
            assert "identity.with_current_interconnect_scope(&private.scope, |_| Ok(()))?" in blocking
            assert "identity.check_interconnect_scope(inspiration.scope)?" in blocking
            assert "(Some(private), None) => private.scope.native.clone()" in blocking
            assert "(None, Some(inspiration)) => inspiration.scope.native.clone()" in blocking
            assert "let person_id = native.owner_person_id;" in blocking
            assert "let workspace_id = native.personal_workspace_id;" in blocking
            assert "components.with_authorized_standard_task_scope(" in blocking
            assert "&native.native_principal_id" in blocking
            assert blocking.index("authenticated_native_identity_context()?") < blocking.index(
                "with_authorized_standard_task_scope("
            )
        else:
            assert "authenticated_person_id(identity)?" in blocking

    desktop_commands = (
        "llm_workbench_control_snapshot",
        "llm_workbench_control_apply",
        "llm_workbench_task_list",
        "llm_workbench_task_get",
    )
    for command in desktop_commands:
        wrapper = _source_between(
            main,
            f"async fn {command}(",
            "\n#[tauri::command]",
        )
        spawn_index = wrapper.index("tauri::async_runtime::spawn_blocking(move || {")
        assert spawn_index < wrapper.index("app.state::<DesktopIdentityState>()")
        assert spawn_index < wrapper.index(".validate()")
        assert spawn_index < wrapper.index("authenticated_person_id()?")
        assert "app.state::<DesktopLlmWorkbenchState>()" in wrapper
        assert ".await" in wrapper


def test_component_terminal_ipc_names_are_separate_from_sidecar_operations() -> None:
    desktop = (
        PROJECT_ROOT / "apps/yichen-desktop/src-tauri/src/component_llm_workbench.rs"
    ).read_text(encoding="utf-8")
    frontend = (
        PROJECT_ROOT / "apps/yichen-desktop-ui/src/platform/component-llm-workbench-runtime.ts"
    ).read_text(encoding="utf-8")
    sidecar = (WORKBENCH_ROOT / "v2/sidecar_runtime.py").read_text(encoding="utf-8")
    for action in ("pull", "ack"):
        command = f'"component.llm_workbench.task.terminal_report.{action}"'
        operation = f'"component.llm_workbench.task.terminal-report.{action}"'
        assert command in desktop
        assert command in frontend
        assert operation not in frontend
        assert operation in desktop
        assert operation in sidecar


def test_workbench_imports_only_approved_shared_channel_and_wire_modules() -> None:
    forbidden = ("core.beichen_hub", "core.llm_core")
    shared_modules = {
        "core.llm_core.channel_registry", "core.llm_core.channel_permit",
        "core.llm_core.search_channels", "core.llm_core.config_store", "core.llm_core.contracts",
        "core.llm_core.ocr", "core.llm_core.remote_call.base",
        "core.llm_core.remote_call.providers.openai.adapter",
        "core.llm_core.remote_call.providers.glm.adapter",
    }
    violations: list[str] = []
    for path in sorted(WORKBENCH_ROOT.rglob("*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                names = [node.module or ""]
            else:
                continue
            for name in names:
                if name == "core.llm_core.bundled_local_channel":
                    assert isinstance(node, ast.ImportFrom)
                    assert [(alias.name, alias.asname) for alias in node.names] == [("is_bundled_reviewer", None)]
                    continue
                if name in shared_modules:
                    if name == "core.llm_core.ocr" and isinstance(node, ast.ImportFrom):
                        assert all(alias.name in {"registry", "credentials", "worker"} for alias in node.names)
                    continue
                if any(
                    name == item or name.startswith(f"{item}.") for item in forbidden
                ):
                    violations.append(
                        f"{path.relative_to(PROJECT_ROOT)} imports {name}"
                    )
    assert violations == []


def test_workbench_packaged_catalog_contains_no_local_forge_channels() -> None:
    catalog = (WORKBENCH_ROOT / "config" / "channels.json").read_text(encoding="utf-8")
    for forbidden in ("local_placeholder", "local_speech", "local_qwen"):
        assert forbidden not in catalog


def test_desktop_workbench_uses_only_the_neutral_sidecar_manager() -> None:
    source = (
        PROJECT_ROOT / "apps/yichen-desktop/src-tauri/src/llm_workbench.rs"
    ).read_text(encoding="utf-8")

    assert "yichen_beichen_sidecar" not in source
    assert "BeichenSidecarConfig" not in source
    assert "BeichenSidecarManager" not in source
    assert "ManagedSidecarProfile::new" in source
    # Staged startup and the legacy retry mode have process-level regressions in
    # crates/yichen-managed-sidecar/tests/legacy_startup_retry_real_process.rs.
    assert "with_staged_runtime_startup(MANAGED_SIDECAR_REQUEST_TIMEOUT)" in source
    assert "with_legacy_startup_retry_limit(3)" in source
    assert "with_supervised_bootstrap" not in source
    assert '"llm.workbench.sidecar"' in source
    assert '"YICHEN_LLM_WORKBENCH_SESSION_TOKEN"' in source
    assert '"yichen.llm-workbench-sidecar.v2"' in source
    assert '"--legacy-channels-path"' not in source
    assert '"llm.workbench.frontend_embed"' not in source


def test_sidecar_bundles_are_named_and_collected_independently() -> None:
    workbench_spec = (
        PROJECT_ROOT / "tools/sidecar/llm-workbench-sidecar.spec"
    ).read_text(encoding="utf-8")
    beichen_spec = (PROJECT_ROOT / "tools/sidecar/beichen-sidecar.spec").read_text(
        encoding="utf-8"
    )
    build = (PROJECT_ROOT / "tools/sidecar/build-llm-workbench-sidecar.ps1").read_text(
        encoding="utf-8"
    )
    verify = (
        PROJECT_ROOT / "tools/sidecar/verify-llm-workbench-sidecar.ps1"
    ).read_text(encoding="utf-8")

    def spec_calls(tree, function):
        return [node for node in ast.walk(tree)
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                and node.func.id == function]

    def collected(tree, function):
        calls = spec_calls(tree, function)
        packages = {ast.literal_eval(call.args[0]): call for call in calls}
        assert len(packages) == len(calls)
        return packages

    def assert_filter(call, excluded_module):
        assert len(call.args) == 1
        [(key, predicate)] = [(keyword.arg, keyword.value) for keyword in call.keywords]
        assert key == "filter"
        expected = ast.parse(f"lambda name: name != {excluded_module!r}", mode="eval").body
        assert ast.dump(predicate) == ast.dump(expected)

    def exclusions(tree):
        [analysis] = spec_calls(tree, "Analysis")
        [excluded] = [keyword.value for keyword in analysis.keywords if keyword.arg == "excludes"]
        return set(ast.literal_eval(excluded))

    wb = ast.parse(workbench_spec)
    hub = ast.parse(beichen_spec)
    wb_submodules = collected(wb, "collect_submodules")
    hub_submodules = collected(hub, "collect_submodules")
    wb_data = collected(wb, "collect_data_files")
    assert set(wb_submodules) == {
        "core.yichen_llm_workbench.v2", "core.conversation_framework", "core.llm_core.ocr", "core.web_search",
    }
    assert set(hub_submodules) == {"core.beichen_hub", "core.llm_core", "core.web_search", "websockets"}
    assert_filter(wb_submodules["core.yichen_llm_workbench.v2"], "core.yichen_llm_workbench.v2.reconfiguration")
    assert_filter(hub_submodules["core.beichen_hub"], "core.beichen_hub.sovits_importer_worker")
    assert_filter(hub_submodules["core.llm_core"], "core.llm_core.local_deploy.sovits_worker")

    assert set(wb_data) == {"core.yichen_llm_workbench", "core.browser_security", "core.shared"}
    assert set(collected(hub, "collect_data_files")) == {"core.beichen_hub", "core.llm_core", "core.browser_security", "core.shared"}
    [workbench_datas] = [
        node.value for node in wb.body if isinstance(node, ast.Assign) and
        any(isinstance(target, ast.Name) and target.id == "workbench_datas" for target in node.targets)
    ]
    assert isinstance(workbench_datas, ast.ListComp)
    [generator] = workbench_datas.generators
    assert generator.iter is wb_data["core.yichen_llm_workbench"]
    [condition] = generator.ifs
    expected = ast.parse('not Path(data[0]).is_relative_to(local_deploy_root) and "frontend" not in Path(data[0]).parts',
                         mode="eval").body
    assert ast.dump(condition) == ast.dump(expected)

    assert '"core.yichen_llm_workbench.material_worker"' in workbench_spec
    assert 'stdlib_helper.collect_windows_stdlib_modules()' in workbench_spec
    assert 'spec_from_file_location(' in workbench_spec
    wb_excludes = exclusions(wb)
    assert {"core.beichen_hub", "core.llm_core.runtime", "core.llm_core.connectivity_test",
            "setuptools", "pkg_resources"} <= wb_excludes
    assert "core.llm_core" not in wb_excludes
    assert {"core.yichen_llm_workbench", "core.llm_core.local_deploy.sovits_worker",
            "core.beichen_hub.sovits_importer_worker"} <= exclusions(hub)
    for tree, name in ((wb, "llm-workbench-sidecar"), (hub, "beichen-sidecar")):
        for constructor in ("EXE", "COLLECT"):
            [call] = spec_calls(tree, constructor)
            [label] = [keyword.value for keyword in call.keywords if keyword.arg == "name"]
            assert ast.literal_eval(label) == name
    for package_id in (
        "browser.service",
        "beichen.target",
        "resource_index.structure",
    ):
        assert f'"{package_id}"' in workbench_spec
        assert f"tool_packages\\{package_id}\\manifest.json" in verify
    assert '"build\\runtime\\llm-workbench-sidecar"' in verify
    assert 'runtime_id = "llm-workbench-sidecar"' in build
    assert "--cache-dir $pipCache" in build
    assert "--only-binary=:all:" in build
    assert '"llm-workbench-sidecar.exe"' in verify
    assert '$sidecarStart.Environment["YICHEN_LLM_WORKBENCH_SESSION_TOKEN"]' in verify
    for operation in (
        "system.health",
        "llm.control.snapshot",
        "llm.control.apply",
        "llm.ocr.catalog",
        "llm.task.submit",
        "llm.task.list",
    ):
        assert f'-Operation "{operation}"' in verify
    assert ('Assert-SidecarFailure -Operation "llm.task.submit" -Frame $submit '
            '-Code "llm.workbench.chat_unconfigured" -RejectAdoption') in verify
    assert ('Assert-SidecarFailure -Operation "llm.task.list" -Frame $injected '
            '-Code "llm.workbench.runtime_not_started"') in verify
    assert "base_library.zip" in verify
    assert "python313.dll" in verify


def test_frozen_workbench_collects_a_bounded_windows_stdlib_surface() -> None:
    helper_path = PROJECT_ROOT / "tools/sidecar/pyinstaller_stdlib_modules.py"
    spec = importlib.util.spec_from_file_location("stdlib_collector_test", helper_path)
    assert spec is not None and spec.loader is not None
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)

    modules = helper.collect_windows_stdlib_modules()

    for required in (
        "ctypes.util",
        "http.cookies",
        "logging.handlers",
        "pdb",
        "platform",
        "timeit",
        "unittest",
    ):
        assert required in modules
    for forbidden in (
        "idlelib",
        "test",
        "tkinter",
        "curses",
        "pty",
        "resource",
    ):
        assert forbidden not in modules
        assert not any(name.startswith(forbidden + ".") for name in modules)
    assert len(modules) == len(set(modules))
    assert all(
        module and "/" not in module and "\\" not in module and ":" not in module
        for module in modules
    )


def test_release_candidate_stages_both_sidecars() -> None:
    build = (PROJECT_ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(
        encoding="utf-8"
    )
    verify = (
        PROJECT_ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    local = (PROJECT_ROOT / "tools/dev/start-local-desktop.ps1").read_text(
        encoding="utf-8"
    )

    for source in (build, verify, local):
        assert "runtime\\beichen-sidecar" in source
        assert "runtime\\llm-workbench-sidecar" in source
        assert "beichen-sidecar-manifest.json" in source
        assert "llm-workbench-sidecar-manifest.json" in source
    assert "build-llm-workbench-sidecar.ps1" in build
    assert "verify-llm-workbench-sidecar.ps1" in verify
    assert "verify-windows-test-candidate.ps1" in local


def test_local_candidate_rebuild_preserves_only_reused_model_bundles() -> None:
    local = (PROJECT_ROOT / "tools/dev/start-local-desktop.ps1").read_text(
        encoding="utf-8"
    )

    assert '"runtime\\model-assets\\models"' in local
    assert '".yichen-model-preserve-"' in local
    assert "[System.IO.FileAttributes]::ReparsePoint" in local
    assert "Move-Item -LiteralPath $existingModels" in local
    assert "Move-Item -LiteralPath $preservedModels" in local
    assert '"runtime\\model-assets"' in local
    assert '$candidateManifest.model_assets -eq "not-staged"' in local
    assert 'model_assets -notin @("not-staged", "embedded")' in local
    assert "preserved models remain at: $preservedModels" in local
    assert "Remove-Item -LiteralPath $preservedModels" not in local
    install = local.split("function Install-LocalCandidate", 1)[1].split(
        "function Install-FromSource", 1
    )[0]
    preserve_block = install.split("$existingModels =", 1)[1].split(
        "$installCompleted =", 1
    )[0]
    assert "ocr-runtime" not in preserve_block


def test_temporary_auth_cleanup_entry_runs_the_candidate_cleanup_mode() -> None:
    package = json.loads((PROJECT_ROOT / "package.json").read_text(encoding="utf-8"))
    command = package["scripts"]["desktop:local:temporary-auth:cleanup"]

    assert "-TemporaryAuthBypass" in command
    assert "-ClearTemporaryAuthCredential" in command
    assert "-IsolatedRuntimeState" in command
    assert "-NoLaunch" not in command


def test_web_search_provider_choice_stays_inside_the_workbench() -> None:
    contract = (
        PROJECT_ROOT / "crates/yichen-contracts/src/llm_web_search.rs"
    ).read_text(encoding="utf-8")
    request_body = contract.split("pub struct LlmWebSearchRequest", 1)[1].split(
        "pub struct LlmWebSearchEntry", 1
    )[0]
    resource_client = (
        PROJECT_ROOT / "apps/yichen-desktop/src-tauri/src/resource_index_executor.rs"
    ).read_text(encoding="utf-8")

    assert "pub query: String" in request_body
    assert "pub backend:" not in request_body
    assert "pub provider:" not in request_body
    assert "api_key" not in request_body
    for workbench_internal in (
        "search.json",
        "so360_html",
        "baidu_html",
        "duckduckgo_html",
        "brave_api",
        "deepseek_api",
        "X-Subscription-Token",
    ):
        assert workbench_internal not in resource_client


def test_workbench_sidecar_packaging_excludes_legacy_frontend_assets() -> None:
    workbench_spec = (
        PROJECT_ROOT / "tools/sidecar/llm-workbench-sidecar.spec"
    ).read_text(encoding="utf-8")
    verify = (
        PROJECT_ROOT / "tools/sidecar/verify-llm-workbench-sidecar.ps1"
    ).read_text(encoding="utf-8")
    packaged_smoke = (
        PROJECT_ROOT / "crates/yichen-managed-sidecar/tests/packaged_workbench.rs"
    ).read_text(encoding="utf-8")

    assert '"frontend" not in Path(data[0]).parts' in workbench_spec
    assert r'"core\yichen_llm_workbench\frontend"' in verify
    for asset in (
        "frontend/index.html",
        "frontend/app.js",
        "frontend/styles.css",
    ):
        assert asset not in verify
    assert "$frontendRelativePaths" not in verify
    for retired_surface in (
        "--legacy-channels-path",
        "llm.workbench.frontend_embed",
        '"llm.channels"',
    ):
        assert retired_surface not in packaged_smoke
    for operation in (
        "llm.task.list",
        "llm.control.snapshot",
        "llm.ocr.catalog",
    ):
        assert operation in packaged_smoke
