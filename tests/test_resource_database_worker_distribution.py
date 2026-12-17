from pathlib import Path
import runpy
import sys
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[1]
ENTRY = ROOT / "tools/sidecar/llm-workbench-sidecar-entry.py"
SWITCH = "--resource-database-worker-stdio"


def run_entry(monkeypatch, *args):
    monkeypatch.setattr(sys, "argv", [str(ENTRY), *args])
    with pytest.raises(SystemExit) as result:
        runpy.run_path(str(ENTRY), run_name="__main__")
    return result.value.code


@pytest.fixture
def installed_worker(monkeypatch, tmp_path):
    runtime = tmp_path / "program" / "runtime"
    executable = runtime / "llm-workbench-sidecar" / "llm-workbench-sidecar.exe"
    executable.parent.mkdir(parents=True)
    executable.touch()
    monkeypatch.setattr(sys, "executable", str(executable))
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(sys, "path", sys.path.copy())
    return runtime / "ocr-runtime" / "python-runtime"


def test_frozen_database_worker_loads_only_adjacent_runtime(monkeypatch, installed_worker):
    installed_worker.mkdir(parents=True)
    calls = []
    monkeypatch.setitem(sys.modules, "core.yichen_llm_workbench.sidecar", None)
    monkeypatch.setitem(
        sys.modules,
        "core.resource_database.desktop_worker",
        SimpleNamespace(main=lambda: calls.append(Path(sys.path[0])) or 17),
    )

    assert run_entry(monkeypatch, SWITCH) == 17
    assert len(calls) == 1 and calls[0].samefile(installed_worker)


def test_missing_adjacent_runtime_does_not_use_current_directory(monkeypatch, installed_worker, capsys):
    (Path.cwd() / "ocr-runtime" / "python-runtime").mkdir(parents=True)
    monkeypatch.setitem(sys.modules, "core.resource_database.desktop_worker", None)

    assert run_entry(monkeypatch, SWITCH) == 2
    assert capsys.readouterr().err == "resource.database.ocr_runtime_unavailable\n"


def test_database_runtime_refuses_reparse_directory(monkeypatch, installed_worker, capsys):
    installed_worker.mkdir(parents=True)
    real_lstat = Path.lstat

    def lstat(path, *args, **kwargs):
        info = real_lstat(path, *args, **kwargs)
        if path.name == "python-runtime":
            return SimpleNamespace(st_mode=info.st_mode, st_file_attributes=0x400)
        return info

    monkeypatch.setattr(Path, "lstat", lstat)
    monkeypatch.setitem(sys.modules, "core.resource_database.desktop_worker", None)

    assert run_entry(monkeypatch, SWITCH) == 2
    assert capsys.readouterr().err == "resource.database.ocr_runtime_unavailable\n"


def test_unfrozen_entry_cannot_claim_packaged_worker(monkeypatch, capsys):
    monkeypatch.setattr(sys, "frozen", False, raising=False)
    monkeypatch.setitem(sys.modules, "core.resource_database.desktop_worker", None)

    assert run_entry(monkeypatch, SWITCH) == 2
    assert capsys.readouterr().err == "resource.database.worker_bundle_required\n"


@pytest.mark.parametrize("arguments", [("--staged-stdio",), ("--material-worker",), (SWITCH, "extra")])
def test_other_argv_reaches_unchanged_workbench_entry(monkeypatch, arguments):
    calls = []
    monkeypatch.setitem(sys.modules, "core.resource_database.desktop_worker", None)
    monkeypatch.setitem(
        sys.modules,
        "core.yichen_llm_workbench.sidecar",
        SimpleNamespace(main=lambda: calls.append(tuple(sys.argv[1:])) or 19),
    )

    assert run_entry(monkeypatch, *arguments) == 19
    assert calls == [arguments]


def test_release_selectors_use_formal_resource_sources_not_shell_or_user_state():
    release_tools = ROOT / "tools/release"
    selected = runpy.run_path(str(release_tools / "release_source_inputs.py"))["selected"]
    classify = runpy.run_path(str(release_tools / "prepare-private-source-snapshot.py"))["classify"]
    for source in (
        "tools/sidecar/llm-workbench-sidecar-entry.py",
        "core/resource_database/desktop_worker.py",
        "core/resource_knowledge/tasks.py",
        "crates/yichen-resource/content/\u5b57\u6bb5\u8868.json",
        "tool_packages/modules/system.resource_manager/frontend/tool-workers.json",
    ):
        assert selected(source)
        assert classify(source)[0] == "text"

    for path in (
        "tools/resource-shell/start.py",
        "tools/resource-shell/catalog-review/results.json",
        ".work/resource-shell-example/resource-content/pending.json",
        "core/resource_database/resource-data/index.json",
        "core/resource_database/index.sqlite3",
    ):
        assert not selected(path)
        assert classify(path)[0] == "excluded"
