from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import stat
import sys
from types import SimpleNamespace
import zipfile

import pytest

from core.llm_core.local_deploy import sovits_worker as worker


G2P_FIXTURE = b"""try:
    nltk.data.find('taggers/averaged_perceptron_tagger.zip')
except LookupError:
    nltk.download('averaged_perceptron_tagger')
try:
    nltk.data.find('corpora/cmudict.zip')
except LookupError:
    nltk.download('cmudict')
"""


def test_g2p_guard_replacement_uses_real_new_names_and_never_downloads(monkeypatch):
    monkeypatch.setattr(worker, "G2P_SOURCE_SHA256", hashlib.sha256(G2P_FIXTURE).hexdigest())
    calls = []
    fake = SimpleNamespace(data=SimpleNamespace(find=lambda name: calls.append(name)),
                           download=lambda *args: pytest.fail("download must not execute"))
    code = worker.safe_g2p_code(G2P_FIXTURE, "synthetic.py")
    exec(code, {"nltk": fake})
    assert calls == ["taggers/averaged_perceptron_tagger_eng/", "corpora/cmudict.zip"]
    def missing(name):
        raise LookupError(name)
    fake.data.find = missing
    with pytest.raises(LookupError, match="tagger_eng"):
        exec(code, {"nltk": fake})
    with pytest.raises(RuntimeError, match="unreviewed_frontend"):
        worker.safe_g2p_code(G2P_FIXTURE + b"# changed", "synthetic.py")
    changed_shape = G2P_FIXTURE.replace(b"except LookupError:", b"except Exception:")
    monkeypatch.setattr(worker, "G2P_SOURCE_SHA256", hashlib.sha256(changed_shape).hexdigest())
    with pytest.raises(RuntimeError, match="unreviewed_frontend"):
        worker.safe_g2p_code(changed_shape, "synthetic.py")


def test_g2p_loader_is_limited_to_managed_module_and_canonical_path(tmp_path):
    package = tmp_path / "python-runtime/Lib/site-packages/g2p_en"
    package.mkdir(parents=True)
    (package / "g2p.py").write_bytes(G2P_FIXTURE)
    loader = worker.SafeFrontendLoader(tmp_path / "minimal")
    assert loader.find_spec("g2p_en.g2p", [str(package)]).loader is loader
    assert loader.find_spec("unrelated.g2p", [str(package)]) is None
    with pytest.raises(RuntimeError, match="unreviewed_frontend"):
        loader.find_spec("g2p_en.g2p", [str(tmp_path / "external")])
    (package / "g2p.py").unlink()
    with pytest.raises(RuntimeError, match="unreviewed_frontend"):
        loader.find_spec("g2p_en.g2p", [str(package)])


def test_resource_failure_precedes_optional_model_imports(tmp_path, monkeypatch):
    (tmp_path / "minimal").mkdir()
    (tmp_path / "minimal/run_inference.py").write_text("# synthetic runner")
    monkeypatch.setattr(worker, "native_runner_code", lambda *args: compile("", "fixture", "exec"))
    (tmp_path / "runtime.json").write_text(json.dumps({"schema_version": 2, "backend": "minimal_native",
                                                    "runner_sha256": worker.RUNNER_SHA256}))
    def invalid_resources(root):
        assert root == tmp_path
        raise RuntimeError("nltk_resources_invalid")
    monkeypatch.setattr(worker, "nltk_preflight", invalid_resources)
    monkeypatch.setitem(sys.modules, "torch", None)
    monkeypatch.setitem(sys.modules, "onnxruntime", None)
    with pytest.raises(RuntimeError, match="nltk_resources_invalid"):
        worker.load_engine({}, {"num_threads": 4}, tmp_path)


def make_nltk_tree(root, *, extra_archive_entry=None):
    data = root / "nltk_data"
    tagger = data / "taggers/averaged_perceptron_tagger_eng"
    tagger.mkdir(parents=True)
    for suffix, value in (("classes", ["NN"]), ("tagdict", {"test": "NN"}), ("weights", {"test": {"NN": 1}})):
        (tagger / ("averaged_perceptron_tagger_eng." + suffix + ".json")).write_text(json.dumps(value))
    (data / "corpora").mkdir()
    with zipfile.ZipFile(data / "corpora/cmudict.zip", "w") as archive:
        archive.writestr("cmudict/", "")
        archive.writestr("cmudict/cmudict", "TEST 1 T EH1 S T\n")
        archive.writestr("cmudict/README", "synthetic test data")
        if extra_archive_entry:
            archive.writestr(extra_archive_entry, "must never load")
    return data


def fake_nltk(monkeypatch, root, *, pronunciation=True):
    calls = []
    class ZipPointer:
        zipfile = SimpleNamespace(filename=str(root / "corpora/cmudict.zip"))
    corpus = SimpleNamespace(cmudict=SimpleNamespace(root=ZipPointer(),
                             dict=lambda: {"test": [["T", "EH1", "S", "T"]]} if pronunciation else {}))
    nltk = SimpleNamespace(
        data=SimpleNamespace(path=["unmanaged"], clear_cache=lambda: calls.append("clear_data"), ZipFilePathPointer=ZipPointer),
        tag=SimpleNamespace(_get_tagger=SimpleNamespace(cache_clear=lambda: calls.append("clear_tagger"))),
        pos_tag=lambda tokens, lang: calls.append((tokens, lang)) or [(token, "NN") for token in tokens],
        download=lambda *args: pytest.fail("no downloads"),
    )
    monkeypatch.setitem(sys.modules, "nltk", nltk)
    monkeypatch.setitem(sys.modules, "nltk.corpus", corpus)
    return nltk, calls


def test_nltk_preflight_requires_owned_resources_and_actual_probe_results(tmp_path, monkeypatch):
    root = make_nltk_tree(tmp_path)
    nltk, calls = fake_nltk(monkeypatch, root)
    worker.nltk_preflight(tmp_path)
    assert nltk.data.path == [str(root)]
    assert calls == ["clear_data", "clear_tagger", (["local", "test"], "eng")]
    fake_nltk(monkeypatch, root, pronunciation=False)
    with pytest.raises(RuntimeError, match="nltk_resources_invalid"):
        worker.nltk_preflight(tmp_path)


@pytest.mark.parametrize("bad_entry", ["cmudict/legacy.pickle", "../escape", "cmudict/cmudict"])
def test_nltk_preflight_rejects_pickle_escape_and_duplicate_before_import(tmp_path, monkeypatch, bad_entry):
    make_nltk_tree(tmp_path, extra_archive_entry=bad_entry)
    monkeypatch.setitem(sys.modules, "nltk", None)
    with pytest.raises(RuntimeError, match="nltk_resources_invalid") as error:
        worker.nltk_preflight(tmp_path)
    assert isinstance(error.value.__cause__, ValueError)


@pytest.mark.parametrize("failure", ["missing", "malformed", "old_resource"])
def test_nltk_preflight_missing_bad_or_old_resources_fail_closed(tmp_path, monkeypatch, failure):
    root = make_nltk_tree(tmp_path)
    resource = root / "taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.weights.json"
    if failure == "missing":
        resource.unlink()
    elif failure == "malformed":
        resource.write_text('{"broken"')
    else:
        (root / "taggers/averaged_perceptron_tagger.zip").write_bytes(b"legacy")
    monkeypatch.setitem(sys.modules, "nltk", None)
    with pytest.raises(RuntimeError, match="nltk_resources_invalid"):
        worker.nltk_preflight(tmp_path)


@pytest.mark.skipif(os.name != "nt", reason="Windows resource pointer representation")
@pytest.mark.parametrize("extended", [False, True])
def test_nltk_uses_only_plain_managed_data_pointer_without_changing_runtime_or_environment(tmp_path, monkeypatch, extended):
    root = make_nltk_tree(tmp_path)
    nltk, calls = fake_nltk(monkeypatch, root)
    supplied = Path("\\\\?\\" + str(tmp_path)) if extended else tmp_path
    original = str(supplied)
    monkeypatch.setenv("NLTK_DATA", "\\\\?\\" + str(root))
    monkeypatch.setenv("HF_HOME", "\\\\?\\" + str(tmp_path / "private-cache"))
    observed = worker.nltk_preflight(supplied)
    assert observed["data_root"] == str(root)
    assert nltk.data.path == [str(root)]
    assert str(supplied) == original
    assert os.environ["NLTK_DATA"] == "\\\\?\\" + str(root)
    assert os.environ["HF_HOME"] == "\\\\?\\" + str(tmp_path / "private-cache")
    assert calls == ["clear_data", "clear_tagger", (["local", "test"], "eng")]


@pytest.mark.skipif(os.name != "nt", reason="Windows resource root boundary")
@pytest.mark.parametrize("invalid", ["relative", "device", "ancestor-link"])
def test_nltk_path_conversion_cannot_admit_relative_device_or_linked_ancestors(tmp_path, monkeypatch, invalid):
    root = make_nltk_tree(tmp_path)
    fake_nltk(monkeypatch, root)
    supplied = Path("\\\\?\\" + str(tmp_path))
    if invalid == "relative":
        supplied = Path("relative-runtime")
    elif invalid == "device":
        supplied = Path("\\\\?\\GLOBALROOT\\Device\\unmanaged")
    else:
        real_lstat = os.lstat
        def lstat(path, *args, **kwargs):
            if os.fspath(path) == "\\\\?\\" + str(tmp_path):
                return SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
            return real_lstat(path, *args, **kwargs)
        monkeypatch.setattr(os, "lstat", lstat)
    with pytest.raises(RuntimeError, match="^nltk_resources_invalid$") as error:
        worker.nltk_preflight(supplied)
    assert isinstance(error.value.__cause__, ValueError)


@pytest.mark.skipif(os.name != "nt", reason="Windows g2p source representations")
@pytest.mark.parametrize("source_extended", [False, True])
@pytest.mark.parametrize("package_extended", [False, True])
def test_g2p_managed_origin_and_parent_may_use_either_representation_without_widening_source(tmp_path, monkeypatch, source_extended, package_extended):
    package = tmp_path / "python-runtime/Lib/site-packages/g2p_en"
    package.mkdir(parents=True)
    (package / "g2p.py").write_bytes(G2P_FIXTURE)
    source_root = tmp_path / "minimal"
    if source_extended:
        source_root = Path("\\\\?\\" + str(source_root))
    loader = worker.SafeFrontendLoader(source_root)
    parent = "\\\\?\\" + str(package) if package_extended else str(package)
    spec = loader.find_spec("g2p_en.g2p", [parent])
    monkeypatch.setattr(worker, "G2P_SOURCE_SHA256", hashlib.sha256(G2P_FIXTURE).hexdigest())
    fake = SimpleNamespace(data=SimpleNamespace(find=lambda name: name))
    monkeypatch.setitem(sys.modules, "nltk", fake)
    module = SimpleNamespace(__name__="g2p_en.g2p", __file__=str(package / "g2p.py"), nltk=fake)
    loader.exec_module(module)
    assert spec.loader is loader
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        loader.find_spec("g2p_en.g2p", ["\\\\?\\" + str(tmp_path / "outside")])
