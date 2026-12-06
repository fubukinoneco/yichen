"""Private stdio worker, run only in the app-owned isolated inference runtime.

The optional runtime contains the reviewed frozen Minimal source, not source or
Python entry points from imported voice packages. No model preparation runs here.
"""
from __future__ import annotations

import os
from pathlib import Path
import stat
import sys


def ordinary_windows_import_path(value):
    text = os.fspath(value)
    if not isinstance(text, str) or not text or "\0" in text:
        raise ValueError("managed Python import path must be absolute")
    text = text.replace("/", "\\")
    if text.upper().startswith("\\\\?\\UNC\\"):
        text = "\\\\" + text[8:]
    elif text.startswith("\\\\?\\"):
        text = text[4:]
    path = Path(text)
    drive = path.drive
    disk = len(drive) == 2 and drive[0].isascii() and drive[0].isalpha() and drive[1] == ":"
    unc = drive.startswith("\\\\") and drive[2:].split("\\")[0] not in {"", ".", "?"}
    if (not path.is_absolute() or not (disk or unc) or ".." in path.parts
            or any(":" in part or part != part.rstrip(" .") for part in path.parts[1:])):
        raise ValueError("managed Python import path must be ordinary and absolute")
    return path


def managed_runtime_arguments(values):
    if not values:
        return None
    flags = ["--managed-python", "--managed-site-packages", "--managed-base-root", "--managed-torch-version"]
    if len(values) != 8 or values[::2] != flags or any(not isinstance(value, str) or not value or "\0" in value for value in values[1::2]):
        raise RuntimeError("runtime_version_mismatch")
    return dict(zip(("python_executable", "site_packages", "base_root", "torch_version"), values[1::2]))


def worker_arguments(values):
    if values[:1] == ["--check-dependencies"]:
        if len(values) < 2 or not 0 < len(values[1]) <= 16 * 1024:
            raise RuntimeError("runtime_version_mismatch")
        return values[1], managed_runtime_arguments(values[2:])
    return None, managed_runtime_arguments(values)


def configure_managed_windows_import_paths(runtime_root, environment=None):
    """Extend only the isolated interpreter's known import locations, not data paths."""
    if os.name != "nt":
        return
    try:
        key = lambda path: os.path.normcase(str(path))
        executable = ordinary_windows_import_path(sys.executable)
        zip_name = f"python{sys.version_info.major}{sys.version_info.minor}.zip"
        if environment is None:
            home = ordinary_windows_import_path(runtime_root) / "python-runtime"
            expected_python = home / "python.exe"
            locations = {key(home / relative): relative == zip_name
                         for relative in ("", "DLLs", "Lib", "Lib/site-packages", zip_name)}
        else:
            expected_python = ordinary_windows_import_path(environment["python_executable"])
            home = expected_python.parent.parent
            site = ordinary_windows_import_path(environment["site_packages"])
            base_root = ordinary_windows_import_path(environment["base_root"])
            base = ordinary_windows_import_path(sys.base_prefix)
            if (key(expected_python) != key(home / "Scripts/python.exe") or key(site) != key(home / "Lib/site-packages")
                    or key(base) != key(base_root)
                    or key(ordinary_windows_import_path(sys.prefix)) != key(home)
                    or (sys.version_info.major, sys.version_info.minor) != (3, 10)):
                raise ValueError("worker interpreter is outside the pinned venv or base")
            locations = {key(base / relative): relative == zip_name for relative in ("", "DLLs", "Lib", zip_name)}
            locations[key(site)] = False
            locations[key(home)] = False
        if key(executable) != key(expected_python):
            raise ValueError("worker interpreter is outside the managed runtime")

        def extended(path):
            text = str(path)
            return "\\\\?\\UNC\\" + text[2:] if text.startswith("\\\\") else "\\\\?\\" + text

        def plain(path, *, missing=False):
            info = None
            for current in reversed((path, *path.parents)):
                try:
                    info = os.lstat(extended(current))
                except FileNotFoundError:
                    if missing and current == path:
                        return None
                    raise
                if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                    raise ValueError("managed Python import paths must not contain links")
                if current != path and not stat.S_ISDIR(info.st_mode):
                    raise ValueError("managed Python import parent must be a directory")
            return info

        info = plain(executable)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError("managed Python interpreter must be one plain file")
        if environment is not None:
            plain(home)
            plain(site)
            plain(base_root)
            plain(base)
        paths = list(sys.path)
        if not 1 <= len(paths) <= len(locations):
            raise ValueError("managed Python import locations are incomplete or unexpected")
        converted = []
        seen = set()
        for value in paths:
            if not isinstance(value, str):
                raise ValueError("managed Python import path must be text")
            path = ordinary_windows_import_path(value)
            identity = key(path)
            if identity not in locations or identity in seen:
                raise ValueError("unexpected managed Python import location")
            seen.add(identity)
            archive = locations[identity]
            info = plain(path, missing=archive)
            valid = (info is None or stat.S_ISREG(info.st_mode) and info.st_nlink == 1) if archive else stat.S_ISDIR(info.st_mode)
            if not valid:
                raise ValueError("managed Python import location has the wrong type")
            converted.append(extended(path))
    except (OSError, TypeError, ValueError) as error:
        raise RuntimeError("runtime_version_mismatch") from error
    sys.path[:] = converted


# Isolated startup still produces ordinary paths; fix native imports before any
# remaining standard-library module can import a Windows extension.
if __name__ == "__main__":
    _check_packages, _environment = worker_arguments(sys.argv[2:])
    configure_managed_windows_import_paths(sys.argv[1], _environment)

import contextlib
import ast
import hashlib
import importlib.abc
import importlib.metadata
import importlib.util
import json
import re
import traceback
from time import monotonic_ns
from types import SimpleNamespace
import wave
import zipfile

SAFE_FAILURES = {
    "runtime_version_mismatch", "unreviewed_runner_version", "cuda_provider_unavailable",
    "cuda_session_fell_back", "native_precision_mismatch", "native_weights_rejected",
    "native_pair_incompatible", "native_state_incomplete", "native_shared_missing", "external_tensor_escapes_package",
    "custom_operator_domain_rejected", "custom_graph_functions_rejected",
    "empty_or_invalid_audio", "network_disabled_for_local_inference",
    "unreviewed_frontend_version",
    "nltk_resources_invalid", "native_runtime_dependency_missing",
}
WORKER_FAILURE_STAGES = {
    "worker_request", "runtime_validation", "runtime_init", "native_weights", "frontend_setup", "model_load",
    "synthesis", "audio_write", "audio_validation", "worker_response",
}
SAFE_EXCEPTION_TYPES = {
    "AttributeError", "BrokenPipeError", "EOFError", "Error", "FileNotFoundError", "ImportError",
    "IndexError", "JSONDecodeError", "KeyError", "MemoryError", "ModuleNotFoundError", "OSError",
    "OutOfMemoryError", "PermissionError", "RuntimeError", "TimeoutError", "TypeError", "UnicodeDecodeError",
    "UnicodeEncodeError", "ValueError",
}

RUNNER_SHA256 = "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14"
REFERENCE_AUDIO_UTILS_SHA256 = "1fe61949951989b72edef9730fd4de613f4fba49b96c03ba6305068793308639"
CHECK_IMPORTS = (
    ("numpy", "numpy"), ("torch", "torch"), ("torchaudio", "torchaudio"), ("onnx", "onnx"),
    ("onnxruntime", "onnxruntime"), ("soundfile", "soundfile"),
)
CHECK_MODULES = (
    ("transformers", "transformers"), ("librosa", "librosa"), ("fast-langdetect", "fast_langdetect"),
    ("pytorch-lightning", "pytorch_lightning"), ("g2p-en", "g2p_en"), ("jieba-fast", "jieba_fast"), ("nltk", "nltk"),
)


def native_weights_module():
    source = Path(__file__).with_name("sovits_native_weights.py")
    spec = importlib.util.spec_from_file_location("yichen_native_weights", source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

G2P_SOURCE_SHA256 = "fc2548b855e102f774506a6afe4f4bc88424229b69701ab6040aa16710ddff3a"
I18N_SOURCE_SHA256 = "d586d7544abc567f9ee14ab68e501745eeca7eac35fe2f1433a6b6c12d3b3059"
G2P_RESOURCE_CHECKS = (
    ("taggers/averaged_perceptron_tagger.zip", "averaged_perceptron_tagger", "taggers/averaged_perceptron_tagger_eng/"),
    ("corpora/cmudict.zip", "cmudict", "corpora/cmudict.zip"),
)

FRONTEND_SOURCES = {
    "english": ("english.py", "77837d1dfe2a21664d7cc3162e21f623e09cae93f1c96f0fa91ae97718fc0afb"),
    "g2pw.g2pw": ("g2pw/g2pw.py", "255300e1878433b4baac99abd79d5a3bf84d4178b4d330115985879bc0e6f046"),
}


_SHORT_COMPOUND_WORDS = frozenset("a i am an as at be by do go he if in is it me my no of on or so to up us we".split())


def split_english_compound(word, cmu_words, pronunciations):
    # Use the sealed CMU lexicon, not a frequency corpus. Ambiguous/unknown words
    # retain the vendor's neural prediction rather than inventing a split.
    if not 6 <= len(word) <= 64 or not word.isascii() or not word.isalpha():
        return [word]
    best = [None] * (len(word) + 1)
    best[0] = (0, ())
    for end in range(1, len(word) + 1):
        for start in range(max(0, end - 24), end):
            previous = best[start]
            part = word[start:end]
            if (previous is None or previous[0] == 4 or part == word
                    or (len(part) < 3 and part not in _SHORT_COMPOUND_WORDS)
                    or part not in cmu_words or part not in pronunciations):
                continue
            count = previous[0] + 1
            if best[end] is None or count < best[end][0]:
                best[end] = (count, None if previous[1] is None else (*previous[1], part))
            elif count == best[end][0]:
                best[end] = (count, None)
    choice = best[-1]
    return list(choice[1]) if choice is not None and choice[1] is not None else [word]


def replace_english_segmenter(tree):
    # The caller has already matched the entire vendor source digest.
    original_import = ast.dump(ast.parse("import wordsegment").body[0])
    imports = [node for node in tree.body if ast.dump(node) == original_import]
    classes = [node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "en_G2p"]
    if len(imports) != 1 or len(classes) != 1:
        raise RuntimeError("unreviewed_frontend_version")
    tree.body.remove(imports[0])
    for name, original, replacement in (
        ("__init__", "wordsegment.load()", "self._cmu_compound_words = self.cmu"),
        ("qryword", "comps = wordsegment.segment(word.lower())",
         "comps = _yichen_split_english_compound(word, self._cmu_compound_words, self.cmu)"),
    ):
        methods = [node for node in classes[0].body if isinstance(node, ast.FunctionDef) and node.name == name]
        if len(methods) != 1:
            raise RuntimeError("unreviewed_frontend_version")
        original_shape = ast.dump(ast.parse(original).body[0])
        matches = [i for i, node in enumerate(methods[0].body) if ast.dump(node) == original_shape]
        if len(matches) != 1:
            raise RuntimeError("unreviewed_frontend_version")
        i = matches[0]
        methods[0].body[i] = ast.copy_location(ast.parse(replacement).body[0], methods[0].body[i])


def safe_frontend_code(source: bytes, filename: str, name: str, *, managed_english=False):
    """Adapt two frozen modules in memory; never read/write their pickle caches."""
    if hashlib.sha256(source).hexdigest() != FRONTEND_SOURCES[name][1]:
        raise RuntimeError("unreviewed_frontend_version")
    tree = ast.parse(source, filename=filename)
    replacements = {
        "cache_dict": "def cache_dict(*args):\n    return None\n",
        "get_dict": ("def get_dict():\n    return hot_reload_hot(read_dict_new())\n" if name == "english"
                     else "def get_dict():\n    return read_dict()\n"),
    }
    if name == "english":
        replacements["get_namedict"] = "def get_namedict():\n    return {}\n"
        if managed_english:
            replace_english_segmenter(tree)
    found = set()
    for index, node in enumerate(tree.body):
        if isinstance(node, ast.FunctionDef) and node.name in replacements:
            found.add(node.name)
            tree.body[index] = ast.parse(replacements[node.name]).body[0]
    if found != set(replacements):
        raise RuntimeError("unreviewed_frontend_version")
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "eval":
            node.func.id = "_safe_literal_eval"
    tree.body.insert(0, ast.ImportFrom(module="ast", names=[ast.alias(name="literal_eval", asname="_safe_literal_eval")], level=0))
    return compile(ast.fix_missing_locations(tree), filename, "exec")


def safe_g2p_code(source: bytes, filename: str):
    """Replace only the two exact download guards in the pinned official wheel."""
    if hashlib.sha256(source).hexdigest() != G2P_SOURCE_SHA256:
        raise RuntimeError("unreviewed_frontend_version")
    tree = ast.parse(source, filename=filename)
    expected = {}
    for old_path, download, new_path in G2P_RESOURCE_CHECKS:
        original = ast.parse(f"try:\n    nltk.data.find({old_path!r})\nexcept LookupError:\n    nltk.download({download!r})\n").body[0]
        expected[ast.dump(original)] = new_path
    found = set()
    for index, node in enumerate(tree.body):
        shape = ast.dump(node)
        if shape in expected:
            if shape in found:
                raise RuntimeError("unreviewed_frontend_version")
            found.add(shape)
            tree.body[index] = ast.parse(f"nltk.data.find({expected[shape]!r})").body[0]
    if found != set(expected):
        raise RuntimeError("unreviewed_frontend_version")
    return compile(ast.fix_missing_locations(tree), filename, "exec")


def safe_i18n_code(source: bytes, filename: str):
    if hashlib.sha256(source).hexdigest() != I18N_SOURCE_SHA256:
        raise RuntimeError("unreviewed_frontend_version")
    tree = ast.parse(source, filename=filename)
    original = ast.parse('I18N_JSON_DIR: os.PathLike = os.path.join(os.path.dirname(os.path.relpath(__file__)), "locale")').body[0]
    matches = [node for node in tree.body if ast.dump(node) == ast.dump(original)]
    if len(matches) != 1:
        raise RuntimeError("unreviewed_frontend_version")
    # A verbatim Windows import path and an ordinary cwd are different relpath mounts.
    matches[0].value = ast.copy_location(ast.parse('os.path.join(os.path.dirname(__file__), "locale")', mode="eval").body,
                                        matches[0].value)
    return compile(ast.fix_missing_locations(tree), filename, "exec")


def runtime_file(root: Path, relative: str):
    if (not relative or "\\" in relative or ":" in relative
            or Path(relative).is_absolute() or ".." in Path(relative).parts):
        raise ValueError("managed resource path must be relative")
    current = root
    if current.is_symlink() or getattr(current.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError("managed resource root must not be a link")
    for part in Path(relative).parts:
        current /= part
        if current.is_symlink() or (current.exists() and getattr(current.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("managed resource must not be a link")
    if not current.is_file() or not current.resolve().is_relative_to(root.resolve()):
        raise ValueError("managed resource is missing or escapes its root")
    return current


def managed_frontend_import_paths(runtime_root: Path):
    source = runtime_root / "minimal"
    if os.name != "nt":
        return [str(source), str(source / "GPT_SoVITS")]
    try:
        root = ordinary_windows_import_path(runtime_root)
        text = str(root)
        root = Path("\\\\?\\UNC\\" + text[2:] if text.startswith("\\\\") else "\\\\?\\" + text)
        for relative in ("minimal/run_inference.py", "minimal/GPT_SoVITS/sv.py",
                         "minimal/GPT_SoVITS/eres2net/ERes2NetV2.py",
                         "minimal/GPT_SoVITS/eres2net/pooling_layers.py",
                         "minimal/GPT_SoVITS/eres2net/fusion.py", "minimal/GPT_SoVITS/eres2net/kaldi.py"):
            resource = runtime_file(root, relative)
            if resource.stat().st_nlink != 1:
                raise ValueError("managed frontend source must not be a file alias")
        source = root / "minimal"
        # Upstream sv.py appends a '/' to __file__'s directory. That mixed form
        # is invalid beneath a verbatim Windows root; own the complete search
        # directory for its four bare imports instead of rewriting vendor code.
        return [str(source), str(source / "GPT_SoVITS"), str(source / "GPT_SoVITS/eres2net")]
    except (OSError, TypeError, ValueError) as error:
        raise RuntimeError("unreviewed_frontend_version") from error


def nltk_preflight(runtime_root: Path, *, verify_loaded=True):
    """Use only managed JSON tagger data and CMU text; prove both can be read."""
    try:
        root = runtime_root / "nltk_data"
        if os.name == "nt":
            # NLTK's pointer containment check needs ordinary paths. Keep the
            # extended import/model paths unchanged and validate this one root.
            root = ordinary_windows_import_path(root)
            for current in (root, *root.parents):
                text = str(current)
                extended = "\\\\?\\UNC\\" + text[2:] if text.startswith("\\\\") else "\\\\?\\" + text
                info = os.lstat(extended)
                if (not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode)
                        or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
                    raise ValueError("NLTK resource ancestors must be plain directories")
        if root.is_symlink() or (root.exists() and getattr(root.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("NLTK resource root must be plain")
        tagger_directory = root / "taggers/averaged_perceptron_tagger_eng"
        expected_children = {
            root: {"corpora", "taggers"}, root / "corpora": {"cmudict.zip"},
            root / "taggers": {"averaged_perceptron_tagger_eng"},
            tagger_directory: {"averaged_perceptron_tagger_eng." + suffix + ".json"
                               for suffix in ("classes", "tagdict", "weights")},
        }
        for directory, names in expected_children.items():
            if directory.is_symlink() or getattr(directory.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                raise ValueError("NLTK directory must be plain")
            if {child.name for child in directory.iterdir()} != names:
                raise ValueError("NLTK tree contains missing or unreviewed resources")
        for suffix, expected_type in (("classes", list), ("tagdict", dict), ("weights", dict)):
            resource = runtime_file(root, "taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng." + suffix + ".json")
            if resource.stat().st_size > 8 * 1024 * 1024:
                raise ValueError("tagger resource exceeds its bound")
            data = json.loads(resource.read_text(encoding="utf-8"))
            if not isinstance(data, expected_type) or not data:
                raise ValueError("tagger resource is empty or malformed")
        dictionary = runtime_file(root, "corpora/cmudict.zip")
        if dictionary.stat().st_size > 2 * 1024 * 1024:
            raise ValueError("dictionary archive exceeds its bound")
        with zipfile.ZipFile(dictionary) as archive:
            entries = archive.infolist()
            if (len(entries) != 3 or {entry.filename for entry in entries} != {"cmudict/", "cmudict/cmudict", "cmudict/README"}
                    or sum(entry.file_size for entry in entries) > 8 * 1024 * 1024
                    or any(entry.flag_bits & 1 or stat.S_ISLNK(entry.external_attr >> 16) for entry in entries)):
                raise ValueError("dictionary archive must contain only the expected plain text")
        if not verify_loaded:
            return
        import nltk
        from nltk.corpus import cmudict
        nltk.data.path[:] = [str(root)]
        nltk.data.clear_cache()
        nltk.tag._get_tagger.cache_clear()
        tagged = nltk.pos_tag(["local", "test"], lang="eng")
        pronunciations = cmudict.dict().get("test")
        if (not isinstance(cmudict.root, nltk.data.ZipFilePathPointer)
                or Path(cmudict.root.zipfile.filename).resolve() != dictionary.resolve()
                or len(tagged) != 2 or [item[0] for item in tagged] != ["local", "test"]
                or not all(isinstance(item[1], str) and item[1] for item in tagged)
                or not pronunciations or not all(isinstance(phones, list) and phones
                                                 and all(isinstance(phone, str) and phone for phone in phones)
                                                 for phones in pronunciations)):
            raise ValueError("NLTK resources failed the actual tag/dictionary probe")
        return {"data_root": str(root), "tagged": tagged, "test_pronunciations": pronunciations}
    except Exception as error:
        raise RuntimeError("nltk_resources_invalid") from error


class SafeFrontendLoader(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def __init__(self, source_root, site_packages=None, *, program_only=False):
        self.source_root = source_root
        self.site_packages = site_packages or source_root.parent / "python-runtime/Lib/site-packages"
        self.program_only = program_only

    def find_spec(self, fullname, path=None, target=None):
        if fullname == "g2p_en.g2p":
            try:
                filename = runtime_file(self.site_packages, "g2p_en/g2p.py")
                owned_paths = (ordinary_windows_import_path(item).resolve() if os.name == "nt" else Path(item).resolve()
                               for item in path or ())
                expected_parent = ordinary_windows_import_path(filename.parent).resolve() if os.name == "nt" else filename.parent.resolve()
                if tuple(owned_paths) != (expected_parent,):
                    raise ValueError("g2p package is outside the managed runtime")
            except (ValueError, OSError) as error:
                raise RuntimeError("unreviewed_frontend_version") from error
            return importlib.util.spec_from_file_location(fullname, filename, loader=self)
        if self.program_only and fullname == "tools.i18n.i18n":
            try:
                locations = tuple(Path(item) for item in (path or ()))
                expected = self.source_root / "tools/i18n"
                canonical = lambda item: (ordinary_windows_import_path(item) if os.name == "nt" else item).resolve()
                if len(locations) != 1 or canonical(locations[0]) != canonical(expected):
                    raise ValueError("i18n package is outside the managed runtime")
                filename = runtime_file(locations[0], "i18n.py")
            except (OSError, ValueError) as error:
                raise RuntimeError("unreviewed_frontend_version") from error
            return importlib.util.spec_from_file_location(fullname, filename, loader=self)
        short = fullname.removeprefix("GPT_SoVITS.").removeprefix("text.")
        if short not in FRONTEND_SOURCES or fullname not in {"text." + short, "GPT_SoVITS.text." + short}:
            return None
        filename = self.source_root / "GPT_SoVITS/text" / FRONTEND_SOURCES[short][0]
        return importlib.util.spec_from_file_location(fullname, filename, loader=self)

    def create_module(self, spec):
        return None

    def exec_module(self, module):
        if module.__name__ == "g2p_en.g2p":
            source = runtime_file(self.site_packages, "g2p_en/g2p.py")
            actual = ordinary_windows_import_path(module.__file__) if os.name == "nt" else Path(module.__file__)
            expected = ordinary_windows_import_path(source) if os.name == "nt" else source
            if actual.resolve() != expected.resolve():
                raise RuntimeError("unreviewed_frontend_version")
            exec(safe_g2p_code(source.read_bytes(), str(source)), module.__dict__)
            return
        if self.program_only and module.__name__ == "tools.i18n.i18n":
            source = Path(module.__file__)
            exec(safe_i18n_code(source.read_bytes(), str(source)), module.__dict__)
            return
        short = module.__name__.removeprefix("GPT_SoVITS.").removeprefix("text.")
        source = Path(module.__file__)
        if short == "english" and self.program_only:
            module.__dict__["_yichen_split_english_compound"] = split_english_compound
        exec(safe_frontend_code(source.read_bytes(), str(source), short,
                                managed_english=self.program_only), module.__dict__)


class ObservedSession:
    """Preserve the native session API while counting completed execution calls."""

    def __init__(self, session, model_path):
        self.session = session
        self.model_path = str(model_path)
        self.completed_runs = 0

    def __getattr__(self, name):
        return getattr(self.session, name)

    def run(self, *args, **kwargs):
        result = self.session.run(*args, **kwargs)
        self.completed_runs += 1
        return result

    def run_with_iobinding(self, *args, **kwargs):
        result = self.session.run_with_iobinding(*args, **kwargs)
        self.completed_runs += 1
        return result


def strict_session_factory(ort, mode, num_threads, *, observe=False):
    original_session = ort.InferenceSession
    sessions = []
    def create(*args, **kwargs):
        session_options = kwargs.get("sess_options") or ort.SessionOptions()
        session_options.intra_op_num_threads = num_threads
        session_options.inter_op_num_threads = 1
        kwargs["sess_options"] = session_options
        if not mode.startswith("gpu_"):
            # Auxiliary G2PW otherwise chooses CUDA solely from enumeration.
            kwargs["providers"] = ["CPUExecutionProvider"]
        requested = kwargs.get("providers") or []
        expect_cuda = any((provider[0] if isinstance(provider, tuple) else provider) == "CUDAExecutionProvider" for provider in requested)
        session = original_session(*args, **kwargs)
        session.disable_fallback()
        if expect_cuda and "CUDAExecutionProvider" not in session.get_providers():
            raise RuntimeError("cuda_session_fell_back")
        if not mode.startswith("gpu_") and session.get_providers() != ["CPUExecutionProvider"]:
            raise RuntimeError("native_precision_mismatch")
        if observe:
            session = ObservedSession(session, args[0])
        sessions.append((session, expect_cuda))
        return session
    return create, sessions


def graph_file_inventory(root: Path):
    files = set()
    for path in root.rglob("*"):
        if path.is_symlink() or getattr(path.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise RuntimeError("external_tensor_escapes_package")
        if path.is_file():
            files.add(path.relative_to(root).as_posix())
    return files


def validate_graph_file(onnx, root: Path, relative: str, listed_files):
    """Inspect graph metadata without reading external tensors or creating sessions."""
    try:
        filename = runtime_file(root, relative)
        graph = onnx.load(str(filename), load_external_data=False)
        if graph.functions:
            raise RuntimeError("custom_graph_functions_rejected")
        if any(item.domain not in {"", "ai.onnx", "com.microsoft"} for item in graph.opset_import):
            raise RuntimeError("custom_operator_domain_rejected")

        def check_graph(value):
            tensors = list(value.initializer)
            for sparse in value.sparse_initializer:
                tensors.extend((sparse.values, sparse.indices))
            for node in value.node:
                if node.domain not in {"", "ai.onnx", "com.microsoft"}:
                    raise RuntimeError("custom_operator_domain_rejected")
                for attribute in node.attribute:
                    if attribute.HasField("g"):
                        check_graph(attribute.g)
                    for child in attribute.graphs:
                        check_graph(child)
                    if attribute.HasField("t"):
                        tensors.append(attribute.t)
                    tensors.extend(attribute.tensors)
                    if attribute.HasField("sparse_tensor"):
                        tensors.extend((attribute.sparse_tensor.values, attribute.sparse_tensor.indices))
                    for sparse in attribute.sparse_tensors:
                        tensors.extend((sparse.values, sparse.indices))
            for tensor in tensors:
                entries = list(tensor.external_data)
                if not entries and getattr(tensor, "data_location", 0) != 1:
                    continue
                fields = {entry.key: entry.value for entry in entries}
                if len(fields) != len(entries) or not fields.get("location"):
                    raise RuntimeError("external_tensor_escapes_package")
                location = fields["location"]
                if location not in listed_files:
                    raise RuntimeError("external_tensor_escapes_package")
                resource = runtime_file(root, location)
                for name in ("offset", "length"):
                    if name in fields and (not fields[name].isdigit() or int(fields[name]) > resource.stat().st_size):
                        raise RuntimeError("external_tensor_escapes_package")
                if int(fields.get("offset", 0)) + int(fields.get("length", 0)) > resource.stat().st_size:
                    raise RuntimeError("external_tensor_escapes_package")
        check_graph(graph.graph)
        return {node.op_type for node in graph.graph.node}, graph
    except (ValueError, OSError) as error:
        raise RuntimeError("external_tensor_escapes_package") from error


def session_receipts(sessions, before):
    result = []
    for index, (session, expect_cuda) in enumerate(sessions):
        settings = session.get_session_options()
        result.append({"graph": Path(session.model_path).name, "providers": session.get_providers(),
                       "intra_op_num_threads": settings.intra_op_num_threads,
                       "inter_op_num_threads": settings.inter_op_num_threads,
                       "completed_runs": session.completed_runs,
                       "request_runs": session.completed_runs - (before[index] if index < len(before) else 0),
                       "cuda_requested": expect_cuda, "fallback_disabled": True})
    return result


def native_runner_code(source, filename):
    if hashlib.sha256(source).hexdigest() != RUNNER_SHA256:
        raise RuntimeError("unreviewed_runner_version")
    tree = ast.parse(source, filename=filename)
    removed = set()
    for node in list(tree.body):
        if (isinstance(node, ast.Assign) and len(node.targets) == 1
                and isinstance(node.targets[0], ast.Subscript)
                and ast.unparse(node.targets[0].value) == "os.environ"
                and isinstance(node.targets[0].slice, ast.Constant)
                and node.targets[0].slice.value in {"http_proxy", "https_proxy"}):
            removed.add(node.targets[0].slice.value)
            tree.body.remove(node)
    if removed != {"http_proxy", "https_proxy"}:
        raise RuntimeError("unreviewed_runner_version")
    return compile(ast.fix_missing_locations(tree), filename, "exec")


def install_reference_audio_readers(module, package, torch):
    """Avoid core.audio's eager Numba setup only at the two reviewed PCM reads."""
    original_librosa, original_tensor = module.librosa, module.load_audio_equivalent
    reference = package["reference_audio"]

    def pcm_audio(filename):
        if os.fspath(filename) != reference:
            raise RuntimeError("native_pair_incompatible")
        try:
            with wave.open(str(filename), "rb") as audio:
                if audio.getcomptype() != "NONE":
                    return None
        except (OSError, EOFError, wave.Error):
            return None
        import soundfile as sf
        try:
            # Match librosa's float32/channel-first branch, without extra normalization.
            samples, rate = sf.read(filename, dtype="float32", always_2d=False)
        except sf.SoundFileRuntimeError:
            return None
        return samples.T, rate

    def load(filename, *, sr):
        decoded = pcm_audio(filename)
        if decoded is None:
            return original_librosa.load(filename, sr=sr)
        import numpy as np
        samples, native_rate = decoded
        if samples.ndim > 1:
            samples = np.mean(samples, axis=tuple(range(samples.ndim - 1)))
        if native_rate != sr:
            import soxr
            length = int(np.ceil(samples.shape[-1] * (float(sr) / native_rate)))
            samples = soxr.resample(samples, in_rate=native_rate, out_rate=sr, quality="soxr_hq")
            if samples.shape[-1] < length:
                samples = np.pad(samples, (0, length - samples.shape[-1]), mode="constant")
            else:
                samples = samples[:length]
        return np.asarray(samples, dtype=np.float32), sr

    def load_tensor(filename, device):
        decoded = pcm_audio(filename)
        if decoded is None:
            return original_tensor(filename, device)
        samples, rate = decoded
        if samples.ndim == 1:
            samples = samples[None, :]
        return torch.from_numpy(samples).to(device), rate

    # These are runner globals, not mutations of librosa or GPT_SoVITS.utils.
    module.librosa = SimpleNamespace(load=load)
    module.load_audio_equivalent = load_tensor


def install_native_loaders(torch, weights, package):
    """Every actual checkpoint load is scoped and weights-only, including upstream re-reads."""
    original = torch.load
    gpt_path, sovits_path = Path(package["gpt"]).resolve(), Path(package["sovits"]).resolve()
    gpt = weights.checkpoint(weights.read_weights(torch, gpt_path, loader=original), torch)
    sovits = weights.checkpoint(weights.read_weights(torch, sovits_path, sovits=True, loader=original), torch)
    weights.validate_pair(gpt, sovits)
    shared = Path(package["shared_root"])
    allowed = {runtime_file(shared, relative).resolve() for relative in (
        "hubert/pytorch_model.bin", "bert/pytorch_model.bin", "sv/pretrained_eres2netv2w24s4ep4.ckpt")}
    preloaded = {gpt_path: gpt, sovits_path: sovits}

    def restricted_load(filename, *args, **kwargs):
        candidate = filename if isinstance(filename, (str, os.PathLike)) else getattr(filename, "name", None)
        if not isinstance(candidate, (str, os.PathLike)):
            raise RuntimeError("native_weights_rejected")
        path = Path(candidate).resolve()
        if path in preloaded:
            return preloaded[path]
        if path not in allowed:
            raise RuntimeError("native_weights_rejected")
        return weights.checkpoint(weights.read_weights(torch, path, loader=original), torch, paired=False)

    torch.load = restricted_load
    restricted_load.release_pair = preloaded.clear
    return sovits, restricted_load


def native_manifest(runtime_root):
    manifest_file = runtime_file(runtime_root, "runtime.json")
    if manifest_file.stat().st_size > 1024 * 1024:
        raise RuntimeError("runtime_version_mismatch")
    manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
    if (not isinstance(manifest, dict) or manifest.get("schema_version") != 2 or manifest.get("backend") != "minimal_native"
            or manifest.get("runner_sha256") != RUNNER_SHA256):
        raise RuntimeError("runtime_version_mismatch")
    return manifest


def check_reference_helper(source):
    audio_helper = runtime_file(source, "GPT_SoVITS/utils.py")
    if audio_helper.stat().st_size > 1024 * 1024 or hashlib.sha256(audio_helper.read_bytes()).hexdigest() != REFERENCE_AUDIO_UTILS_SHA256:
        raise RuntimeError("unreviewed_frontend_version")


def launch_cuda(mode, expected_torch):
    if mode not in {"cpu_fp32", "gpu_fp32", "gpu_fp16"}:
        raise RuntimeError("native_precision_mismatch")
    if type(expected_torch) is not str or re.fullmatch(r"2\.10\.0\+(?:cpu|cu[0-9]+)", expected_torch) is None:
        raise RuntimeError("runtime_version_mismatch")
    cuda_build = expected_torch != "2.10.0+cpu"
    cuda = mode.startswith("gpu_")
    if (cuda and not cuda_build) or (cuda_build and not cuda and os.environ.get("CUDA_VISIBLE_DEVICES") != "-1"):
        raise RuntimeError("runtime_version_mismatch")
    return cuda


def verify_torch_build(torch, torchaudio, expected_torch):
    if torch.__version__ != expected_torch or torchaudio.__version__ != expected_torch:
        raise RuntimeError("runtime_version_mismatch")


def dependency_probe(runtime_root, environment, packages, *, report_stage=lambda _: None):
    """Inspect the sealed program and locked imports without loading any model."""
    if (type(packages) is not list or len(packages) > 256 or (environment is not None and not packages)
            or any(type(item) is not list or len(item) != 2 or type(item[0]) is not str or type(item[1]) is not str
                   or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", item[0]) is None
                   or re.fullmatch(r"[0-9][A-Za-z0-9_.+-]{0,127}", item[1]) is None for item in packages)
            or len({name.lower().replace("_", "-") for name, _ in packages}) != len(packages)):
        raise ValueError("invalid dependency probe package list")

    def report(code, missing):
        return {"ok": code is None, "error": code, "missing": missing}

    report_stage("program_resources")
    try:
        source_file = runtime_file(runtime_root, "minimal/run_inference.py")
        if source_file.stat().st_size > 1024 * 1024:
            raise RuntimeError("unreviewed_runner_version")
        native_runner_code(source_file.read_bytes(), str(source_file))
        manifest = native_manifest(runtime_root)
        check_reference_helper(runtime_root / "minimal")
        managed_frontend_import_paths(runtime_root)
    except (OSError, ValueError, RuntimeError):
        return report("runtime_program_invalid", ["sovits-program"])

    report_stage("locked_packages")
    missing = []
    for name, expected in packages:
        try:
            if importlib.metadata.version(name) == expected:
                continue
        except importlib.metadata.PackageNotFoundError:
            pass
        missing.append(name)
    if missing:
        return report("runtime_dependency_missing", missing)
    # Do not import training/feature modules just to check they are installed.
    report_stage("module_presence")
    missing = [label for label, module in CHECK_MODULES if importlib.util.find_spec(module) is None]
    if missing:
        return report("runtime_dependency_missing", missing)

    expected_torch = environment["torch_version"] if environment is not None else manifest.get("torch_version")
    launch_cuda("cpu_fp32", expected_torch)
    loaded = {}
    for label, module in CHECK_IMPORTS:
        report_stage("import_" + module)
        try:
            loaded[label] = importlib.import_module(module)
        except (ImportError, OSError, RuntimeError, ValueError, AttributeError):
            # Do not repeat transitive import attempts when a base import fails.
            return report("runtime_dependency_missing", [label])
    report_stage("binary_checks")
    try:
        verify_torch_build(loaded["torch"], loaded["torchaudio"], expected_torch)
    except (AttributeError, RuntimeError):
        return report("runtime_dependency_missing", ["torch", "torchaudio"])
    if "CPUExecutionProvider" not in loaded["onnxruntime"].get_available_providers():
        return report("runtime_dependency_missing", ["onnxruntime"])
    report_stage("text_resources")
    try:
        nltk_preflight(runtime_root, verify_loaded=False)
    except RuntimeError:
        return report("runtime_program_invalid", ["nltk-data"])
    return report(None, [])


def load_engine(package, options, runtime_root, environment=None, *, set_stage=lambda _: None):
    set_stage("runtime_validation")
    source = runtime_root / "minimal"
    source_file = runtime_file(runtime_root, "minimal/run_inference.py")
    code = native_runner_code(source_file.read_bytes(), str(source_file))
    manifest = native_manifest(runtime_root)
    for name in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        os.environ[name] = str(options["num_threads"])
    nltk_preflight(runtime_root)
    check_reference_helper(source)
    expected_torch = environment["torch_version"] if environment is not None else manifest.get("torch_version")
    mode = options["mode"]
    cuda = launch_cuda(mode, expected_torch)
    set_stage("runtime_init")
    import torch
    import torchaudio
    import onnx
    import onnxruntime as ort
    weights = native_weights_module()
    weights.safe_torch_version(torch.__version__)
    verify_torch_build(torch, torchaudio, expected_torch)
    if cuda and not torch.cuda.is_available():
        raise RuntimeError("cuda_provider_unavailable")
    torch.set_num_threads(options["num_threads"])
    set_stage("native_weights")
    sovits, restricted_load = install_native_loaders(torch, weights, package)
    set_stage("frontend_setup")
    shared = Path(package["shared_root"])
    g2pw_root = shared / "g2pw"
    # G2PW remains ONNX; it is a text frontend, not a SoVITS voice route.
    _, graph = validate_graph_file(onnx, g2pw_root, "g2pW.onnx", graph_file_inventory(g2pw_root))
    del graph
    ort.InferenceSession, sessions = strict_session_factory(ort, "cpu_fp32", options["num_threads"], observe=True)
    for search_root in reversed(managed_frontend_import_paths(runtime_root)):
        sys.path.insert(0, search_root)
    sys.meta_path.insert(0, SafeFrontendLoader(source, Path(environment["site_packages"]) if environment is not None else None,
        program_only=environment is not None and (runtime_root / "sovits-source.json").is_file()))
    os.environ["bert_path"] = str(shared / "bert")
    os.environ["SV_MODEL_PATH"] = str(shared / "sv/pretrained_eres2netv2w24s4ep4.ckpt")
    os.chdir(source)
    from transformers import AutoTokenizer, AutoModelForMaskedLM
    for provider in (AutoTokenizer, AutoModelForMaskedLM):
        original = provider.from_pretrained
        def offline_pretrained(*args, _original=original, **kwargs):
            kwargs.update(local_files_only=True, trust_remote_code=False)
            return _original(*args, **kwargs)
        provider.from_pretrained = offline_pretrained
    import fast_langdetect
    original_config = fast_langdetect.infer.LangDetectConfig
    def language_config(*args, **kwargs):
        kwargs.update(cache_dir=str(shared / "language"),
                      custom_model_path=str(runtime_file(shared, "language/lid.176.bin")), model="full")
        return original_config(*args, **kwargs)
    fast_langdetect.infer.LangDetectConfig = language_config
    def no_download(*args, **kwargs):
        raise RuntimeError("native_shared_missing")
    fast_langdetect.infer.ModelDownloader.download = staticmethod(no_download)
    from text.g2pw import G2PWPinyin
    if package.get("detached_models") is True:
        from text.g2pw import onnx_api
        config = runtime_file(runtime_root.parent.parent,
            "core/llm_core/local_deploy/models/sovits-native/common/g2pw/config.py")
        load_config = onnx_api.load_config
        # The vendor expects executable config next to its weights. It belongs
        # to the sealed program, not the replaceable model bank.
        def load_framework_config(config_path, use_default=False):
            return load_config(config_path=str(config), use_default=use_default)
        onnx_api.load_config = load_framework_config
    original_g2pw = G2PWPinyin.__init__
    def local_g2pw(self, *args, **kwargs):
        if args:
            raise RuntimeError("unreviewed_frontend_version")
        kwargs.update(model_dir=str(g2pw_root), model_source=str(shared / "bert"))
        return original_g2pw(self, **kwargs)
    G2PWPinyin.__init__ = local_g2pw
    from GPT_SoVITS import process_ckpt
    def loaded_sovits(filename):
        if Path(filename).resolve() != Path(package["sovits"]).resolve():
            raise RuntimeError("native_weights_rejected")
        return restricted_load(filename)
    process_ckpt.load_sovits_new = loaded_sovits
    process_ckpt.get_sovits_version_from_path_fast = lambda filename: (
        ("v2", "v2ProPlus", False) if Path(filename).resolve() == Path(package["sovits"]).resolve()
        else (_ for _ in ()).throw(RuntimeError("native_weights_rejected")))
    from GPT_SoVITS.module.models import SynthesizerTrn
    original_state = SynthesizerTrn.load_state_dict
    def complete_state(self, state, *args, **kwargs):
        weights.verify_sovits_state(self.state_dict(), state)
        return original_state(self, state, strict=False)
    SynthesizerTrn.load_state_dict = complete_state
    from GPT_SoVITS.AR.models.t2s_lightning_module import Text2SemanticLightningModule
    original_gpt_state = Text2SemanticLightningModule.load_state_dict
    def complete_gpt_state(self, state, *args, **kwargs):
        weights.verify_state(self.state_dict(), state)
        return original_gpt_state(self, state, strict=True)
    Text2SemanticLightningModule.load_state_dict = complete_gpt_state
    spec = importlib.util.spec_from_file_location("yichen_minimal_runner", source_file)
    module = importlib.util.module_from_spec(spec)
    exec(code, module.__dict__)
    install_reference_audio_readers(module, package, torch)
    module.device, module.is_half = ("cuda" if cuda else "cpu"), mode == "gpu_fp16"
    set_stage("model_load")
    engine = module.GPTSoVITSInference(package["gpt"], package["sovits"], str(shared / "hubert"), str(shared / "bert"))
    expected_dtype = torch.float16 if mode == "gpu_fp16" else torch.float32
    for model in (engine.ssl_model, engine.bert_model, engine.t2s_model, engine.vq_model,
                  engine.sv_model.embedding_model):
        parameter = next(model.parameters())
        if parameter.dtype != expected_dtype or parameter.device.type != module.device:
            raise RuntimeError("native_precision_mismatch")
    # Drop source tensors after state loading; subsequent requests reuse only the engine.
    restricted_load.release_pair()
    del sovits
    return engine, sessions


def write_audio(target, audio, sample_rate):
    import numpy as np
    values = np.asarray(audio)
    if (type(sample_rate) is not int or not 8000 <= sample_rate <= 96000 or values.ndim != 1
            or not 0 < values.size <= sample_rate * 600 or not np.isfinite(values).all()
            or not np.any(values != 0)):
        raise RuntimeError("empty_or_invalid_audio")
    encoded = (np.clip(values, -1, 1) * 32767).astype("<i2").tobytes()
    with wave.open(str(target), "wb") as output:
        output.setnchannels(1)
        output.setsampwidth(2)
        output.setframerate(sample_rate)
        output.writeframes(encoded)


def main():
    check_packages, environment = worker_arguments(sys.argv[2:])

    def offline_guard(event, args):
        if event in {"socket.connect", "socket.getaddrinfo"}:
            raise RuntimeError("network_disabled_for_local_inference")
        if check_packages is not None and event in {"subprocess.Popen", "os.system", "os.exec", "os.spawn", "os.startfile", "os.startfile/2"}:
            # stdlib platform falls back to the native version on a denied shell query.
            raise PermissionError("process_disabled_for_dependency_check")
    sys.addaudithook(offline_guard)
    runtime_root = Path(sys.argv[1]).resolve()
    if check_packages is not None:
        protocol = sys.stdout
        show_progress = os.environ.get("YICHEN_SOVITS_DEPENDENCY_PROGRESS") == "1"

        def report_stage(stage):
            if show_progress:
                protocol.write(json.dumps({"stage": stage}) + "\n")
                protocol.flush()

        try:
            with open(os.devnull, "w", encoding="utf-8") as sink, contextlib.redirect_stdout(sink), contextlib.redirect_stderr(sink):
                result = dependency_probe(runtime_root, environment, json.loads(check_packages), report_stage=report_stage)
        except Exception:
            return 14
        print(json.dumps(result, ensure_ascii=True), flush=True)
        return {None: 0, "runtime_dependency_missing": 12, "runtime_program_invalid": 13}[result["error"]]
    engine = None
    sessions = []
    engine_key = None
    request_index = 0
    protocol = sys.stdout

    def set_stage(value):
        nonlocal stage
        if value in WORKER_FAILURE_STAGES:
            stage = value

    for line in sys.stdin:
        started = monotonic_ns()
        stage = "worker_request"
        try:
            request = json.loads(line)
            with open(os.devnull, "w", encoding="utf-8") as sink, contextlib.redirect_stdout(sink), contextlib.redirect_stderr(sink):
                if engine is None:
                    engine, sessions = load_engine(request["package"], request["options"], runtime_root, environment,
                                                   set_stage=set_stage)
                    stage = "worker_request"
                    engine_key = json.dumps([request["package"], request["options"]["mode"], request["options"]["num_threads"]], sort_keys=True)
                package, options = request["package"], request["options"]
                if json.dumps([package, options["mode"], options["num_threads"]], sort_keys=True) != engine_key:
                    raise RuntimeError("native_pair_incompatible")
                before = [session.completed_runs for session, _ in sessions]
                stage = "synthesis"
                samples, sample_rate = engine.infer(
                    package["reference_audio"], package["reference_text"], package["reference_language"],
                    request["text"], options["text_language"], temperature=options["temperature"],
                    top_k=options["top_k"], top_p=options["top_p"], speed=options["speed"],
                    pause_length=options["pause_length"])
                stage = "audio_write"
                write_audio(request["output_path"], samples, sample_rate)
                stage = "audio_validation"
                with wave.open(request["output_path"], "rb") as audio:
                    if audio.getnframes() <= 0 or not 8000 <= audio.getframerate() <= 96000:
                        raise RuntimeError("empty_or_invalid_audio")
                if any(expected and "CUDAExecutionProvider" not in session.get_providers() for session, expected in sessions):
                    raise RuntimeError("cuda_session_fell_back")
            stage = "worker_response"
            request_index += 1
            result = {"ok": True, "voice": package["voice"], "effective_options": options,
                      "effective_mode": options["mode"], "backend": "minimal_native",
                      "worker_pid": os.getpid(), "engine_loads": 1, "request_index": request_index,
                      "engine_reused": request_index > 1, "sessions": session_receipts(sessions, before),
                      "torch_num_threads": sys.modules["torch"].get_num_threads(),
                      "torch_version": sys.modules["torch"].__version__,
                      "onnxruntime_version": sys.modules["onnxruntime"].__version__,
                      "python_utf8_mode": sys.flags.utf8_mode,
                      "detected_precision": "float16" if engine.is_half else "float32"}
        except Exception as exc:
            elapsed_ms = (monotonic_ns() - started) // 1_000_000
            error_type, message = type(exc).__name__, str(exc)
            reason = "native_runtime_dependency_missing" if isinstance(exc, ImportError) else message
            diagnostic = {"stage": stage, "elapsed_ms": elapsed_ms}
            if error_type in SAFE_EXCEPTION_TYPES:
                diagnostic["exception_type"] = error_type
            result = {"ok": False, "error": reason if reason in SAFE_FAILURES else "runtime_or_model_failure",
                      "diagnostic": diagnostic}
            # The production host sends stderr to DEVNULL; only explicit diagnostics retain this traceback.
            try:
                sys.stderr.write(json.dumps({"error_type": error_type, "message": message[:2000],
                                             "python_utf8_mode": sys.flags.utf8_mode,
                                             "traceback": traceback.format_exc()[-12000:]}, ensure_ascii=True) + "\n")
                sys.stderr.flush()
            except (OSError, ValueError):
                pass
        protocol.write(json.dumps(result, ensure_ascii=True) + "\n")
        protocol.flush()
        if not result["ok"]:
            return


if __name__ == "__main__":
    sys.exit(main())
