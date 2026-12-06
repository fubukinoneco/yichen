from __future__ import annotations

import ast
import importlib.machinery
import os
from pathlib import Path
import stat
import sys
from types import SimpleNamespace

import pytest

from core.llm_core.local_deploy import sovits_worker as worker


pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows managed import path contract")


def extended(path):
    return "\\\\?\\" + str(path)


VENDOR_SOURCES = ("minimal/run_inference.py", "minimal/GPT_SoVITS/sv.py",
                  "minimal/GPT_SoVITS/eres2net/ERes2NetV2.py", "minimal/GPT_SoVITS/eres2net/pooling_layers.py",
                  "minimal/GPT_SoVITS/eres2net/fusion.py", "minimal/GPT_SoVITS/eres2net/kaldi.py")


def managed_vendor(root):
    for relative in VENDOR_SOURCES:
        file = Path(extended(root / relative))
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(b"raise AssertionError('source resolution must not execute a vendor module')\n")
    return root


@pytest.mark.parametrize("long_root", [False, True])
@pytest.mark.parametrize("verbatim_argument", [False, True])
def test_managed_vendor_search_roots_resolve_the_whole_sv_group_without_executing_or_rewriting_it(tmp_path, long_root, verbatim_argument):
    root = managed_vendor(tmp_path / ("managed" * (35 if long_root else 1)))
    before_paths = list(sys.path)
    before_bytes = {name: Path(extended(root / name)).read_bytes() for name in VENDOR_SOURCES}
    argument = Path(extended(root)) if verbatim_argument else root
    paths = worker.managed_frontend_import_paths(argument)
    assert paths == [extended(root / "minimal"), extended(root / "minimal/GPT_SoVITS"),
                     extended(root / "minimal/GPT_SoVITS/eres2net")]
    assert all("/" not in path for path in paths)
    mixed_vendor_path = paths[1] + "/eres2net"
    assert importlib.machinery.PathFinder.find_spec("ERes2NetV2", [mixed_vendor_path]) is None
    for module in ("ERes2NetV2", "pooling_layers", "fusion", "kaldi"):
        spec = importlib.machinery.PathFinder.find_spec(module, paths)
        assert spec is not None and spec.origin == str(Path(paths[-1]) / (module + ".py"))
    assert sys.path == before_paths
    assert {name: Path(extended(root / name)).read_bytes() for name in VENDOR_SOURCES} == before_bytes


@pytest.mark.parametrize("missing", VENDOR_SOURCES)
def test_managed_vendor_requires_each_actual_owned_source_not_a_system_fallback(tmp_path, missing):
    root = managed_vendor(tmp_path / "managed")
    Path(extended(root / missing)).unlink()
    before = list(sys.path)
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        worker.managed_frontend_import_paths(root)
    assert sys.path == before


@pytest.mark.parametrize("relative", ["minimal", "minimal/GPT_SoVITS", "minimal/GPT_SoVITS/eres2net"])
def test_managed_vendor_rejects_redirected_search_directories(tmp_path, monkeypatch, relative):
    root = managed_vendor(tmp_path / "managed")
    redirected = Path(extended(root / relative))
    actual_lstat, actual_stat = os.lstat, os.stat
    def redirected_info():
        return SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT, st_nlink=1)
    def lstat(path, *args, **kwargs):
        if Path(path) == redirected:
            return redirected_info()
        return actual_lstat(path, *args, **kwargs)
    def stat_path(path, *args, **kwargs):
        # pathlib.lstat uses stat(follow_symlinks=False) on newer CPython.
        if kwargs.get("follow_symlinks") is False and Path(path) == redirected:
            return redirected_info()
        return actual_stat(path, *args, **kwargs)
    monkeypatch.setattr(os, "lstat", lstat)
    monkeypatch.setattr(os, "stat", stat_path)
    before = list(sys.path)
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        worker.managed_frontend_import_paths(root)
    assert sys.path == before


def test_managed_vendor_rejects_source_hardlinks(tmp_path):
    root = managed_vendor(tmp_path / "managed")
    os.link(root / "minimal/GPT_SoVITS/eres2net/fusion.py", root / "alias.py")
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        worker.managed_frontend_import_paths(root)


@pytest.mark.parametrize("root", ["relative", "\\\\.\\pipe\\unreviewed", "I:/managed/../outside"])
def test_managed_vendor_rejects_relative_device_and_traversal_roots(root):
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        worker.managed_frontend_import_paths(Path(root))


def test_managed_vendor_non_windows_behavior_and_load_engine_wiring(tmp_path, monkeypatch):
    tree = ast.parse(Path(worker.__file__).read_text(encoding="utf-8"))
    load = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "load_engine")
    wire = next(node for node in load.body if isinstance(node, ast.For)
                and "managed_frontend_import_paths(runtime_root)" in ast.unparse(node.iter))
    assert ast.unparse(wire.body[0]) == "sys.path.insert(0, search_root)"
    assert load.body.index(wire) < next(index for index, node in enumerate(load.body)
                                       if isinstance(node, ast.ImportFrom) and node.module == "text.g2pw")
    monkeypatch.setattr(worker, "os", SimpleNamespace(name="posix"))
    assert worker.managed_frontend_import_paths(tmp_path) == [str(tmp_path / "minimal"), str(tmp_path / "minimal/GPT_SoVITS")]


def managed_runtime(root, monkeypatch, *, archive=False):
    runtime = root / "runtime"
    home = runtime / "python-runtime"
    for relative in ("DLLs", "Lib/site-packages"):
        Path(extended(home / relative)).mkdir(parents=True, exist_ok=True)
    executable = home / "python.exe"
    Path(extended(executable)).write_bytes(b"synthetic interpreter is never executed")
    zip_file = home / f"python{sys.version_info.major}{sys.version_info.minor}.zip"
    if archive:
        Path(extended(zip_file)).write_bytes(b"synthetic import location is never imported")
    paths = [str(zip_file), str(home / "DLLs"), str(home / "Lib"), str(home), str(home / "Lib/site-packages")]
    monkeypatch.setattr(sys, "path", paths)
    monkeypatch.setattr(sys, "executable", str(executable))
    return SimpleNamespace(runtime=runtime, home=home, executable=executable, zip_file=zip_file, paths=paths)


def test_short_runtime_extends_only_import_paths_and_does_not_create_default_zip(tmp_path, monkeypatch):
    fixture = managed_runtime(tmp_path, monkeypatch)
    original = list(fixture.paths)
    arguments = ["managed-worker.py", str(fixture.runtime)]
    monkeypatch.setattr(sys, "argv", arguments)
    monkeypatch.setenv("NLTK_DATA", str(fixture.runtime / "nltk_data"))
    worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path is fixture.paths
    assert sys.path == [extended(path) for path in original]
    assert sys.argv == ["managed-worker.py", str(fixture.runtime)]
    assert os.environ["NLTK_DATA"] == str(fixture.runtime / "nltk_data")
    assert not fixture.zip_file.exists()


def test_long_runtime_and_existing_zip_are_supported_and_bootstrap_is_idempotent(tmp_path, monkeypatch):
    fixture = managed_runtime(tmp_path / ("owned" * 18) / ("managed" * 15), monkeypatch, archive=True)
    original = list(fixture.paths)
    assert len(original[-1]) > 260
    worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == [extended(path) for path in original]
    worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == [extended(path) for path in original]


@pytest.mark.parametrize("invalid", ["relative", "empty", "drive-relative", "outside", "unknown-inside", "traversal", "device", "duplicate", "non-text"])
def test_unknown_relative_and_ambiguous_locations_fail_without_partial_path_changes(tmp_path, monkeypatch, invalid):
    fixture = managed_runtime(tmp_path, monkeypatch)
    replacement = {
        "relative": "Lib", "empty": "", "drive-relative": fixture.home.drive + "Lib",
        "outside": str(tmp_path / "other-runtime/Lib"), "unknown-inside": str(fixture.home / "unreviewed"),
        "traversal": str(fixture.home / "Lib/../DLLs"), "device": "\\\\.\\pipe\\unreviewed",
        "duplicate": fixture.paths[0], "non-text": 123,
    }[invalid]
    fixture.paths[-1] = replacement
    original = list(fixture.paths)
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == original


def test_external_interpreter_and_relative_runtime_fail_before_import_path_changes(tmp_path, monkeypatch):
    fixture = managed_runtime(tmp_path, monkeypatch)
    original = list(fixture.paths)
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(Path("relative-runtime"))
    monkeypatch.setattr(sys, "executable", str(tmp_path / "system-python.exe"))
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == original


@pytest.mark.parametrize("part", ["fixture-parent", "runtime", "python-home", "lib", "site-packages", "archive"])
def test_reparse_attribute_at_any_managed_ancestor_or_entry_is_rejected(tmp_path, monkeypatch, part):
    fixture = managed_runtime(tmp_path, monkeypatch)
    target = {"fixture-parent": tmp_path, "runtime": fixture.runtime, "python-home": fixture.home,
              "lib": fixture.home / "Lib", "site-packages": fixture.home / "Lib/site-packages", "archive": fixture.zip_file}[part]
    original = list(fixture.paths)
    real_lstat = os.lstat
    def lstat(path, *args, **kwargs):
        if os.path.normcase(os.fspath(path)) == os.path.normcase(extended(target)):
            return SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT, st_nlink=1)
        return real_lstat(path, *args, **kwargs)
    monkeypatch.setattr(os, "lstat", lstat)
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == original


@pytest.mark.parametrize("kind", ["symlink", "directory", "hardlink"])
def test_interpreter_must_be_a_single_plain_regular_file(tmp_path, monkeypatch, kind):
    fixture = managed_runtime(tmp_path, monkeypatch)
    original = list(fixture.paths)
    real_lstat = os.lstat
    def lstat(path, *args, **kwargs):
        if os.path.normcase(os.fspath(path)) == os.path.normcase(extended(fixture.executable)):
            return SimpleNamespace(st_mode={"symlink": stat.S_IFLNK, "directory": stat.S_IFDIR, "hardlink": stat.S_IFREG}[kind],
                                   st_file_attributes=0, st_nlink=2 if kind == "hardlink" else 1)
        return real_lstat(path, *args, **kwargs)
    monkeypatch.setattr(os, "lstat", lstat)
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == original


@pytest.mark.parametrize("kind", ["missing-directory", "directory-as-file", "archive-as-directory", "archive-hardlink"])
def test_only_conventional_zip_may_be_missing_and_all_entries_keep_their_types(tmp_path, monkeypatch, kind):
    fixture = managed_runtime(tmp_path, monkeypatch, archive=True)
    original = list(fixture.paths)
    if kind in {"missing-directory", "directory-as-file"}:
        directory = fixture.home / "DLLs"
        directory.rmdir()
        if kind == "directory-as-file":
            directory.write_bytes(b"wrong type")
    elif kind == "archive-as-directory":
        fixture.zip_file.unlink()
        fixture.zip_file.mkdir()
    else:
        os.link(fixture.zip_file, fixture.home / "owned-test-alias.zip")
    with pytest.raises(RuntimeError, match="^runtime_version_mismatch$"):
        worker.configure_managed_windows_import_paths(fixture.runtime)
    assert sys.path == original


def test_g2p_loader_accepts_only_the_same_managed_package_with_or_without_extended_prefix(tmp_path):
    package = tmp_path / "python-runtime/Lib/site-packages/g2p_en"
    package.mkdir(parents=True)
    (package / "g2p.py").write_bytes(b"synthetic source is never executed")
    loader = worker.SafeFrontendLoader(tmp_path / "minimal")
    for path in ([str(package)], [extended(package)]):
        assert loader.find_spec("g2p_en.g2p", path).loader is loader
    for path in ([extended(tmp_path / "outside")], [extended(package), str(package)], ["relative-package"], None):
        with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
            loader.find_spec("g2p_en.g2p", path)


def test_cli_bootstrap_runs_before_remaining_imports_without_changing_runtime_argument(tmp_path, monkeypatch):
    fixture = managed_runtime(tmp_path, monkeypatch)
    original = list(fixture.paths)
    monkeypatch.setattr(sys, "argv", [str(worker.__file__), str(fixture.runtime)])
    source = ast.parse(Path(worker.__file__).read_text(encoding="utf-8"))
    first_remaining_import = next(index for index, node in enumerate(source.body)
                                  if isinstance(node, ast.Import) and node.names[0].name == "contextlib")
    prefix = ast.Module(body=source.body[:first_remaining_import], type_ignores=[])
    exec(compile(prefix, str(worker.__file__), "exec"), {"__name__": "__main__"})
    assert sys.path == [extended(path) for path in original]
    assert sys.argv[1] == str(fixture.runtime)


def test_importing_worker_as_a_module_does_not_bootstrap_the_host(tmp_path, monkeypatch):
    fixture = managed_runtime(tmp_path, monkeypatch)
    original = list(fixture.paths)
    source = ast.parse(Path(worker.__file__).read_text(encoding="utf-8"))
    first_remaining_import = next(index for index, node in enumerate(source.body)
                                  if isinstance(node, ast.Import) and node.names[0].name == "contextlib")
    exec(compile(ast.Module(body=source.body[:first_remaining_import], type_ignores=[]), str(worker.__file__), "exec"),
         {"__name__": "synthetic_imported_worker"})
    assert sys.path == original


def test_non_windows_keeps_the_existing_import_search_paths(tmp_path, monkeypatch):
    original = list(sys.path)
    with monkeypatch.context() as patch:
        patch.setattr(os, "name", "posix")
        worker.configure_managed_windows_import_paths(tmp_path)
    assert sys.path == original
