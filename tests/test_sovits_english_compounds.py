from __future__ import annotations

import hashlib
import importlib.util

import pytest

from core.llm_core.local_deploy import sovits_worker as worker


@pytest.mark.parametrize("word,words,expected", [
    ("helloworld", {"hello", "world"}, ["hello", "world"]),
    ("speechtofile", {"speech", "to", "file"}, ["speech", "to", "file"]),
    ("foobarxx", {"foo", "bar", "xx"}, ["foobarxx"]),
    ("abcdefghi", {"abc", "defghi", "abcdef", "ghi"}, ["abcdefghi"]),
    ("xqzvpm", {"hello", "world"}, ["xqzvpm"]),
    ("hello's", {"hello", "s"}, ["hello's"]),
    ("helloworld" * 7, {"hello", "world"}, ["helloworld" * 7]),
])
def test_english_compounds_split_only_when_the_lexicon_has_a_unique_credible_match(word, words, expected):
    assert worker.split_english_compound(word, words, words) == expected
    assert worker.split_english_compound(word, words, set()) == [word]


FRONTEND = b'''import wordsegment
def cache_dict(*args):
    raise AssertionError("unexpected cache")
def get_dict():
    raise AssertionError("unexpected legacy dictionary loader")
def get_namedict():
    return {}
class G2p:
    def __init__(self):
        self.cmu = {"hello", "world"}
class en_G2p(G2p):
    def __init__(self):
        super().__init__()
        wordsegment.load()
        self.cmu = get_dict()
    def qryword(self, word):
        comps = wordsegment.segment(word.lower())
        if len(comps) == 1:
            return ["predict", word]
        return comps
'''


def test_only_managed_english_replaces_the_two_frozen_wordsegment_calls(monkeypatch):
    monkeypatch.setitem(worker.FRONTEND_SOURCES, "english", ("english.py", hashlib.sha256(FRONTEND).hexdigest()))
    scope = {"_yichen_split_english_compound": worker.split_english_compound,
             "read_dict_new": lambda: {"hello", "world"}, "hot_reload_hot": lambda value: value}
    code = worker.safe_frontend_code(FRONTEND, "english.py", "english", managed_english=True)
    assert "wordsegment" not in code.co_names
    exec(code, scope)
    english = scope["en_G2p"]()
    assert english.qryword("helloworld") == ["hello", "world"]
    assert english.qryword("xqzvpm") == ["predict", "xqzvpm"]
    assert "wordsegment" in worker.safe_frontend_code(FRONTEND, "english.py", "english").co_names

    changed = FRONTEND.replace(b"wordsegment.load()", b"wordsegment.load(2)")
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        worker.safe_frontend_code(changed, "english.py", "english", managed_english=True)
    monkeypatch.setitem(worker.FRONTEND_SOURCES, "english", ("english.py", hashlib.sha256(changed).hexdigest()))
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        worker.safe_frontend_code(changed, "english.py", "english", managed_english=True)


def test_program_only_i18n_uses_the_pinned_module_directory_not_cwd(tmp_path, monkeypatch):
    source = b'''import os
I18N_JSON_DIR: os.PathLike = os.path.join(os.path.dirname(os.path.relpath(__file__)), "locale")
'''
    monkeypatch.setattr(worker, "I18N_SOURCE_SHA256", hashlib.sha256(source).hexdigest())
    directory = tmp_path / "tools/i18n"
    directory.mkdir(parents=True)
    (directory / "i18n.py").write_bytes(source)
    monkeypatch.chdir(tmp_path)
    loader = worker.SafeFrontendLoader(tmp_path, program_only=True)
    spec = loader.find_spec("tools.i18n.i18n", [str(directory)])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    assert module.I18N_JSON_DIR == str(directory / "locale")
    assert worker.SafeFrontendLoader(tmp_path).find_spec("tools.i18n.i18n", [str(directory)]) is None
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        loader.find_spec("tools.i18n.i18n", [str(tmp_path)])
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        worker.safe_i18n_code(source + b"# changed", str(directory / "i18n.py"))
