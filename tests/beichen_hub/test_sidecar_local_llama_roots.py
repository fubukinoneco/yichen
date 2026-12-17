from __future__ import annotations

import ast
import json
import stat
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core.beichen_hub import sidecar


@pytest.fixture
def roots(tmp_path: Path) -> sidecar.SidecarRoots:
    base = tmp_path.resolve()
    data = base / "data" / "live"
    resources = base / "resources"
    permits = base / "permits" / "live"
    for path in (data, resources, permits):
        path.mkdir(parents=True)
    return sidecar.SidecarRoots.resolve_syntax(
        str(data), str(resources)
    ).with_channel_permit_root(str(permits))


@pytest.fixture
def model_root(roots: sidecar.SidecarRoots) -> Path:
    path = roots.resource_root.parent / "assets" / "models"
    path.mkdir(parents=True)
    return path


@pytest.fixture
def supervised_calls(monkeypatch: pytest.MonkeyPatch) -> list[sidecar.SidecarRoots]:
    calls: list[sidecar.SidecarRoots] = []
    monkeypatch.setattr(
        sidecar, "_run_supervised_stdio",
        lambda roots, arguments: calls.append(roots),
    )
    return calls


def _argv(roots: sidecar.SidecarRoots, *options: str) -> list[str]:
    return [
        *options,
        "--data-root", str(roots.data_root),
        "--resource-root", str(roots.resource_root),
    ]


def _assert_error(
    capsys: pytest.CaptureFixture[str],
    status: int,
    code: str,
    protocol: str = sidecar.SIDECAR_SUPERVISED_BOOTSTRAP_PROTOCOL,
) -> None:
    output = capsys.readouterr()
    assert status == 2
    assert output.out == ""
    assert json.loads(output.err) == {"protocol": protocol, "error": code}


def test_optional_fourth_root_preserves_positional_api(roots, model_root):
    legacy = sidecar.SidecarRoots(
        roots.data_root, roots.resource_root, roots.channel_permit_root
    )
    assert legacy.model_asset_root is None
    assert legacy.with_model_asset_root(None) is legacy
    expected = sidecar.SidecarRoots(
        roots.data_root, roots.resource_root, roots.channel_permit_root, model_root
    )
    assert legacy.with_model_asset_root(str(model_root)) == expected
    assert legacy.model_asset_root is None
    late = sidecar.SidecarRoots(
        roots.data_root, roots.resource_root
    ).with_model_asset_root(str(model_root))
    assert late.with_channel_permit_root(str(roots.channel_permit_root)) == expected


def test_missing_installed_model_bank_remains_the_selected_root(roots):
    bank = roots.resource_root.parent / "model-assets"
    assert not bank.exists()
    assert roots.with_model_asset_root(str(bank)).model_asset_root == bank
    assert not bank.exists()
    with pytest.raises(sidecar.SidecarBootstrapError, match="sidecar.model_asset_root_invalid"):
        roots.with_model_asset_root(str(roots.data_root / "model-assets"))


@pytest.mark.parametrize("location", ("external", "packaged", "resources"))
def test_supervised_normal_forwards_valid_root(
    roots, model_root, supervised_calls, capsys, location
):
    candidate = model_root
    if location != "external":
        candidate = roots.resource_root
        if location == "packaged":
            candidate /= "models"
            candidate.mkdir()
    status = sidecar.main(_argv(
        roots, "--supervised-stdio",
        "--channel-permit-root", str(roots.channel_permit_root),
        "--model-asset-root", str(candidate),
    ))
    assert status == 0
    assert supervised_calls == [sidecar.SidecarRoots(
        roots.data_root, roots.resource_root, roots.channel_permit_root, candidate
    )]
    output = capsys.readouterr()
    assert output.out == output.err == ""


@pytest.mark.parametrize("mode", ("normal", "repair"))
def test_absent_root_keeps_legacy_dispatch(
    roots, model_root, supervised_calls, monkeypatch, mode
):
    (roots.data_root / "models").mkdir()
    monkeypatch.chdir(model_root)
    options = [
        "--supervised-stdio", "--worker-mode", mode,
        "--channel-permit-root", str(roots.channel_permit_root),
    ]
    if mode == "repair":
        options += ["--incident-id", "repair-test"]
    assert sidecar.main(_argv(roots, *options)) == 0
    assert supervised_calls == [roots]
    assert supervised_calls[0].model_asset_root is None


def test_project_skill_catalog_can_be_absent_and_leaves_ocr_and_model_roots_intact(
    roots, model_root, supervised_calls,
):
    ocr = roots.resource_root.parent / "ocr-runtime"
    ocr.mkdir()
    catalog = roots.resource_root.parent / "workbench" / "conversation_framework"
    assert sidecar.main(_argv(
        roots, "--supervised-stdio", "--channel-permit-root", str(roots.channel_permit_root),
        "--model-asset-root", str(model_root), "--ocr-runtime-root", str(ocr),
        "--project-skill-catalog", str(catalog),
    )) == 0
    assert len(supervised_calls) == 1
    forwarded = supervised_calls[0]
    assert forwarded.project_skill_catalog == catalog
    assert forwarded.model_asset_root == model_root
    assert forwarded.ocr_runtime_root == ocr
    assert not catalog.parent.exists()


@pytest.mark.parametrize("mode", ("standalone", "repair", "data", "resources"))
def test_project_skill_catalog_never_borrows_the_writable_data_root_or_repair_port(
    roots, supervised_calls, capsys, mode,
):
    disallowed = {"data": roots.data_root, "resources": roots.resource_root}
    root = disallowed.get(mode, roots.resource_root.parent / "workbench")
    options = ["--health-check"] if mode == "standalone" else ["--supervised-stdio"]
    if mode == "repair":
        options.extend(["--worker-mode", "repair", "--incident-id", "repair-test"])
    status = sidecar.main(_argv(
        roots, *options, "--project-skill-catalog", str(root / "conversation_framework"),
    ))
    _assert_error(capsys, status, "sidecar.project_skill_catalog_invalid",
        (sidecar.SIDECAR_BOOTSTRAP_PROTOCOL if mode == "standalone" else sidecar.SIDECAR_SUPERVISED_BOOTSTRAP_PROTOCOL))
    assert supervised_calls == []


@pytest.mark.parametrize("action", (
    "--health-check", "--verify-packaged-scripts",
    "--restore-xingshi-notebook", "--stdio",
))
def test_unsupervised_option_requires_supervisor(
    roots, model_root, supervised_calls, capsys, action
):
    status = sidecar.main(_argv(
        roots, action, "--model-asset-root", str(model_root)
    ))
    _assert_error(
        capsys, status, "sidecar.model_asset_root_requires_supervisor",
        sidecar.SIDECAR_BOOTSTRAP_PROTOCOL,
    )
    assert supervised_calls == []


def test_repair_rejects_model_root_option(
    roots, model_root, supervised_calls, capsys
):
    status = sidecar.main(_argv(
        roots, "--supervised-stdio", "--worker-mode", "repair",
        "--incident-id", "repair-test", "--model-asset-root", str(model_root),
    ))
    _assert_error(capsys, status, "sidecar.model_asset_root_invalid")
    assert supervised_calls == []


@pytest.mark.parametrize("kind", (
    "relative", "empty", "nul", "dot", "parent", "missing", "file",
))
def test_invalid_model_roots_are_static_and_do_not_create_paths(
    roots, model_root, supervised_calls, capsys, kind
):
    model_file = model_root.parent / "model-file"
    model_file.write_bytes(b"not a directory")
    raw = {
        "relative": "models",
        "empty": "",
        "nul": str(model_root) + "\x00",
        "dot": f"{model_root}/.",
        "parent": f"{model_root}/../{model_root.name}",
        "missing": str(model_root.parent / "missing"),
        "file": str(model_file),
    }[kind]
    before = set(model_root.parent.iterdir())
    status = sidecar.main(_argv(
        roots, "--supervised-stdio", "--model-asset-root", raw
    ))
    _assert_error(capsys, status, "sidecar.model_asset_root_invalid")
    assert supervised_calls == []
    assert set(model_root.parent.iterdir()) == before
    assert not (model_root.parent / "missing").exists()


@pytest.mark.parametrize("anchor", ("data", "permit"))
@pytest.mark.parametrize("relation", ("same", "child", "parent"))
def test_model_root_cannot_overlap_writable_roots(
    roots, supervised_calls, capsys, anchor, relation
):
    target = roots.data_root if anchor == "data" else roots.channel_permit_root
    assert target is not None
    candidate = {
        "same": target, "child": target / "models", "parent": target.parent,
    }[relation]
    if relation == "child":
        candidate.mkdir()
    status = sidecar.main(_argv(
        roots, "--supervised-stdio",
        "--channel-permit-root", str(roots.channel_permit_root),
        "--model-asset-root", str(candidate),
    ))
    _assert_error(capsys, status, "sidecar.model_asset_root_invalid")
    assert supervised_calls == []


@pytest.mark.parametrize("relation", ("same", "child", "parent"))
def test_channel_permit_added_later_rechecks_model_overlap(
    roots, model_root, relation
):
    configured = sidecar.SidecarRoots(
        roots.data_root, roots.resource_root
    ).with_model_asset_root(str(model_root))
    candidate = {
        "same": model_root,
        "child": model_root / "permits",
        "parent": model_root.parent,
    }[relation]
    if relation == "child":
        candidate.mkdir()
    with pytest.raises(sidecar.SidecarBootstrapError) as error:
        configured.with_channel_permit_root(str(candidate))
    assert error.value.code == "sidecar.model_asset_root_invalid"


@pytest.mark.parametrize("redirect", ("symlink", "reparse"))
@pytest.mark.parametrize("at_leaf", (False, True))
def test_redirects_are_rejected_before_resolution(
    roots, model_root, supervised_calls, capsys, monkeypatch, redirect, at_leaf
):
    blocked = model_root if at_leaf else model_root.parent
    candidate = model_root
    if redirect == "symlink":
        link = roots.resource_root.parent / "linked-models"
        try:
            link.symlink_to(blocked, target_is_directory=True)
        except (OSError, NotImplementedError):
            pytest.skip("directory symlinks are unavailable")
        candidate = link if at_leaf else link / model_root.name
    else:
        # Real directories, with the Windows reparse attribute simulated.
        original_lstat = Path.lstat

        def lstat(path, *args, **kwargs):
            info = original_lstat(path, *args, **kwargs)
            if path == blocked:
                return SimpleNamespace(
                    st_mode=info.st_mode,
                    st_file_attributes=(
                        getattr(info, "st_file_attributes", 0)
                        | stat.FILE_ATTRIBUTE_REPARSE_POINT
                    ),
                )
            return info

        monkeypatch.setattr(Path, "lstat", lstat)
    original_resolve = Path.resolve

    def resolve(path, *args, **kwargs):
        if path == candidate:
            pytest.fail("redirected model path must not be resolved")
        return original_resolve(path, *args, **kwargs)

    monkeypatch.setattr(Path, "resolve", resolve)
    status = sidecar.main(_argv(
        roots, "--supervised-stdio", "--model-asset-root", str(candidate)
    ))
    _assert_error(capsys, status, "sidecar.model_asset_root_invalid")
    assert supervised_calls == []


def _source(name: str) -> ast.Module:
    path = Path(__file__).resolve().parents[2] / "core" / "beichen_hub" / name
    return ast.parse(path.read_text(encoding="utf-8"))


def test_sidecar_application_forwards_model_root():
    calls = [
        node for node in ast.walk(_source("sidecar_application.py"))
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "BeichenApplication"
    ]
    assert calls
    for call in calls:
        keywords = {keyword.arg: keyword.value for keyword in call.keywords}
        assert ast.unparse(keywords["model_asset_root"]) == "self.roots.model_asset_root"


@pytest.mark.parametrize("configured", (False, True))
@pytest.mark.parametrize(
    "injected", (None, object(), []), ids=("new", "injected", "falsey-injected")
)
def test_application_runtime_construction_slice(
    roots, model_root, configured, injected
):
    from core.llm_core.local_deploy.llama_cpp import LocalLlamaPaths
    from core.llm_core.local_deploy.sovits_contract import SovitsPaths

    application_class = next(
        node for node in _source("application.py").body
        if isinstance(node, ast.ClassDef) and node.name == "BeichenApplication"
    )
    constructor = next(
        node for node in application_class.body
        if isinstance(node, ast.FunctionDef) and node.name == "__init__"
    )
    defaults = dict(zip(
        (argument.arg for argument in constructor.args.kwonlyargs),
        constructor.args.kw_defaults,
    ))
    default = defaults["model_asset_root"]
    assert isinstance(default, ast.Constant) and default.value is None
    statement = next(
        statement for statement in constructor.body
        if any(
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "LLMCoreRuntime"
            for node in ast.walk(statement)
        )
    )
    # Deliberately exercise only this real constructor block, not full startup.
    calls = []
    built = object()

    def build_runtime(*args, **kwargs):
        calls.append((args, kwargs))
        return built

    observer = lambda *args: None
    application = SimpleNamespace(
        sovits_paths=SovitsPaths(roots.data_root, roots.resource_root),
        runtime_evidence=SimpleNamespace(record_core_observation=observer),
        _prepare_ocr_owner=lambda *_: None,
    )
    namespace = {
        "Any": Any,
        "self": application,
        "core_runtime": injected,
        "LLMCoreRuntime": build_runtime,
        "core_config_dir": None,
        "channel_permit_root": roots.channel_permit_root,
        "model_asset_root": model_root if configured else None,
        "ocr_runtime_root": None,
    }
    block = ast.Module(body=[statement], type_ignores=[])
    exec(compile(block, "<application runtime slice>", "exec"), namespace)
    if injected is not None:
        assert application.llm_core_runtime is injected
        assert calls == []
        return
    assert application.llm_core_runtime is built
    assert len(calls) == 1
    args, kwargs = calls[0]
    assert args == (None,)
    assert kwargs["sovits_paths"] is application.sovits_paths
    assert kwargs["channels_default_available"] is True
    assert kwargs["process_observer"] is observer
    assert kwargs["channel_permit_root"] == roots.channel_permit_root
    if configured:
        paths = kwargs["local_llama_paths"]
        assert isinstance(paths, LocalLlamaPaths)
        assert paths.resource_root == application.sovits_paths.resource_root
        assert paths.model_asset_root == model_root
    else:
        assert "local_llama_paths" not in kwargs
