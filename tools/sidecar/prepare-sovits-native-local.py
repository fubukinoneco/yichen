"""Finite offline native SoVITS projection. Plan and stage take explicit local sources.

Imports use only a previously completed projection. No installer, downloader or inference.
"""
from __future__ import annotations

import argparse
import base64
import csv
from email.parser import BytesParser
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import stat
import subprocess
import time
from typing import NamedTuple

REPO = Path(__file__).resolve().parents[2]
OWNED = None
RUNTIME_REL = "resource/runtime/gpt-sovits-minimal"
ASSETS_REL = "resource/core/llm_core/local_deploy/models/sovits-native"
COMMIT = "6916eb2e9c227aeb28468ce6fa86ad5b17ead532"
RUNNER_SHA = "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14"
OFFICIAL_BYTES = 2071839083
PYTHON_FILES = ("python.exe", "pythonw.exe", "python3.dll", "python310.dll", "vcruntime140.dll",
                "vcruntime140_1.dll", "vcruntime140_threads.dll", "LICENSE.txt")
TEXT_FILES = (
    "__init__.py", "cantonese.py", "chinese.py", "chinese2.py", "cleaner.py", "english.py",
    "japanese.py", "korean.py", "symbols.py", "symbols2.py", "tone_sandhi.py",
    "en_normalization/expend.py", "LangSegmenter/__init__.py", "LangSegmenter/langsegmenter.py",
    "g2pw/__init__.py", "g2pw/dataset.py", "g2pw/g2pw.py", "g2pw/onnx_api.py", "g2pw/utils.py",
    "zh_normalization/__init__.py", "zh_normalization/char_convert.py", "zh_normalization/chronology.py",
    "zh_normalization/constants.py", "zh_normalization/num.py", "zh_normalization/phonecode.py",
    "zh_normalization/quantifier.py", "zh_normalization/text_normlization.py",
    "cmudict.rep", "cmudict-fast.rep", "engdict-hot.rep", "g2pw/polyphonic.rep",
    "g2pw/polyphonic-fix.rep", "opencpop-strict.txt",
)
NATIVE_FILES = (
    "run_inference.py", "LICENSE", "GPT_SoVITS/__init__.py", "GPT_SoVITS/utils.py",
    "GPT_SoVITS/process_ckpt.py", "GPT_SoVITS/sv.py",
    "GPT_SoVITS/feature_extractor/__init__.py", "GPT_SoVITS/feature_extractor/cnhubert.py",
    "GPT_SoVITS/feature_extractor/whisper_enc.py",
    "GPT_SoVITS/AR/__init__.py", "GPT_SoVITS/AR/models/__init__.py",
    "GPT_SoVITS/AR/models/t2s_lightning_module.py", "GPT_SoVITS/AR/models/t2s_model.py",
    "GPT_SoVITS/AR/models/utils.py", "GPT_SoVITS/AR/modules/__init__.py",
    "GPT_SoVITS/AR/modules/activation.py", "GPT_SoVITS/AR/modules/embedding.py",
    "GPT_SoVITS/AR/modules/lr_schedulers.py", "GPT_SoVITS/AR/modules/optim.py",
    "GPT_SoVITS/AR/modules/patched_mha_with_cache.py", "GPT_SoVITS/AR/modules/scaling.py",
    "GPT_SoVITS/AR/modules/transformer.py", "GPT_SoVITS/module/__init__.py",
    "GPT_SoVITS/module/attentions.py", "GPT_SoVITS/module/commons.py",
    "GPT_SoVITS/module/core_vq.py", "GPT_SoVITS/module/ddp_utils.py",
    "GPT_SoVITS/module/distrib.py", "GPT_SoVITS/module/mel_processing.py",
    "GPT_SoVITS/module/models.py", "GPT_SoVITS/module/modules.py",
    "GPT_SoVITS/module/mrte_model.py", "GPT_SoVITS/module/quantize.py",
    "GPT_SoVITS/module/transforms.py", "GPT_SoVITS/f5_tts/model/__init__.py",
    "GPT_SoVITS/f5_tts/model/backbones/dit.py", "GPT_SoVITS/f5_tts/model/modules.py",
    "GPT_SoVITS/eres2net/ERes2NetV2.py", "GPT_SoVITS/eres2net/fusion.py",
    "GPT_SoVITS/eres2net/kaldi.py", "GPT_SoVITS/eres2net/pooling_layers.py",
    "tools/i18n/i18n.py", "tools/i18n/locale/en_US.json",
)
NLTK_FILES = ("corpora/cmudict.zip", *[
    "taggers/averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng." + suffix + ".json"
    for suffix in ("classes", "tagdict", "weights")])
ROOT_REQUIREMENTS = (
    "torch==2.10.0+cpu", "torchaudio==2.10.0+cpu", "numpy==1.26.4", "transformers==4.50.0",
    "onnx==1.17.0", "onnxruntime==1.22.0", "pytorch-lightning==2.4.0", "torchmetrics==1.5.0",
    "x-transformers==2.31.7", "librosa==0.10.2", "jieba", "jieba-fast", "fast-langdetect",
    "split-lang", "g2p-en", "nltk", "pypinyin", "cn2an", "wordsegment",
    "opencc-python-reimplemented", "inflect",
)
TEXT_ALLOWLIST = frozenset({
    "jieba", "jieba-fast", "fast-langdetect", "fasttext-predict", "split-lang", "g2p-en",
    "nltk", "pypinyin", "cn2an", "wordsegment", "opencc-python-reimplemented", "inflect",
    "typeguard", "pydantic", "pydantic-core", "annotated-types", "more-itertools", "distance",
    "proces", "budoux", "defusedxml", "robust-downloader", "click", "colorlog",
})
FORBIDDEN_DISTRIBUTIONS = frozenset({"torchvision", "onnxruntime-gpu", "gradio", "fastapi", "uvicorn"})
COLOREDLOGS_BOOTSTRAP = 'import os; exec(\'try: __import__("coloredlogs").auto_install() if os.environ.get("COLOREDLOGS_AUTO_INSTALL") else None\\nexcept ImportError: pass\')'
OMITTED_RECORD_ENTRIES = {
    ("coloredlogs", "15.0.1", "coloredlogs.pth"): {
        "reason": "optional_coloredlogs_auto_install_startup_hook_not_projected", "kind": "startup_hook",
        "length": 147, "record_hash": "sha256=3ag6hVmG76XNh_AkiwGZwAhusOjn_s59Z0GVnFzjlTY"},
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/alex.pth"): {
        "reason": "unused_lpips_image_metric_weights_not_in_native_speech_profile", "kind": "optional_model_weights",
        "length": 6009, "record_hash": "sha256=33MoXjWyI1Wi34fNtrcLNDcTtmft29pz4Zd-DIYINcA"},
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/squeeze.pth"): {
        "reason": "unused_lpips_image_metric_weights_not_in_native_speech_profile", "kind": "optional_model_weights",
        "length": 10811, "record_hash": "sha256=SlNQ8jYAy3mSPOZbsHy_V9ykYTKYlBU-BaE0a9Uxz3Y"},
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/vgg.pth"): {
        "reason": "unused_lpips_image_metric_weights_not_in_native_speech_profile", "kind": "optional_model_weights",
        "length": 7289, "record_hash": "sha256=p4kooK8eXw_LHzuej4w6Klo94kTYMK1cH-3cebhDKGg"},
}
OFFICIAL_ROWS = (
    ("hubert", "GPT_SoVITS/pretrained_models/chinese-hubert-base/config.json", "common/hubert/config.json"),
    ("hubert", "GPT_SoVITS/pretrained_models/chinese-hubert-base/preprocessor_config.json", "common/hubert/preprocessor_config.json"),
    ("hubert", "GPT_SoVITS/pretrained_models/chinese-hubert-base/pytorch_model.bin", "common/hubert/pytorch_model.bin"),
    ("bert", "GPT_SoVITS/pretrained_models/chinese-roberta-wwm-ext-large/config.json", "common/bert/config.json"),
    ("bert", "GPT_SoVITS/pretrained_models/chinese-roberta-wwm-ext-large/tokenizer.json", "common/bert/tokenizer.json"),
    ("bert", "GPT_SoVITS/pretrained_models/chinese-roberta-wwm-ext-large/pytorch_model.bin", "common/bert/pytorch_model.bin"),
    ("sv", "GPT_SoVITS/pretrained_models/sv/pretrained_eres2netv2w24s4ep4.ckpt", "common/sv/pretrained_eres2netv2w24s4ep4.ckpt"),
    *[("g2pw", "GPT_SoVITS/text/G2PWModel/" + name, "common/g2pw/" + name) for name in (
        "g2pW.onnx", "config.py", "bopomofo_to_pinyin_wo_tune_dict.json", "char_bopomofo_dict.json",
        "MONOPHONIC_CHARS.txt", "POLYPHONIC_CHARS.txt")],
    ("language", "GPT_SoVITS/pretrained_models/fast_langdetect/lid.176.bin", "common/language/lid.176.bin"),
    ("gpt", "GPT_SoVITS/pretrained_models/gsv-v2final-pretrained/s1bert25hz-5kh-longer-epoch=12-step=369668.ckpt", "official-base/GPT.ckpt"),
    ("sovits", "GPT_SoVITS/pretrained_models/v2Pro/s2Gv2ProPlus.pth", "official-base/SoVITS.pth"),
)
ASSET_NOTICES = {
    "gpt": {"license": "MIT", "source": "https://huggingface.co/lj1995/GPT-SoVITS", "scope": "official GPT base weights"},
    "sovits": {"license": "MIT", "source": "https://huggingface.co/lj1995/GPT-SoVITS", "scope": "official v2ProPlus base weights"},
    "hubert": {"license": "MIT", "source": "https://huggingface.co/TencentGameMate/chinese-hubert-base", "scope": "CNHubert config and weights", "copyright": "Separate holder statement not established locally; do not substitute the integration-code copyright."},
    "bert": {"license": "Apache-2.0", "source": "https://huggingface.co/hfl/chinese-roberta-wwm-ext-large", "scope": "BERT config, tokenizer and weights"},
    "sv": {"license": "Apache-2.0", "source": "https://www.modelscope.cn/models/iic/speech_eres2netv2w24s4ep4_sv_zh-cn_16k-common", "scope": "ERes2NetV2_w24s4ep4 speaker-verification weights, not CAM++"},
    "language": {"license": "CC-BY-SA-3.0", "source": "https://fasttext.cc/docs/en/language-identification.html", "scope": "lid.176.bin only", "attribution": "fastText language identification model; credit its upstream creators and preserve the linked source and CC BY-SA 3.0 terms", "license_url": "https://creativecommons.org/licenses/by-sa/3.0/"},
    "g2pw": {"license": "Apache-2.0 (project)", "source": "https://github.com/GitYCC/g2pW", "weights_archive": "official project esun-ai/G2PWModel-v2-onnx.zip", "scope": "G2PW project and six official model files", "exact_weights_redistribution": "unknown; separate exact-weight grant not established"},
}


class SourcePaths(NamedTuple):
    python_root: Path
    safe_site: Path
    text_site: Path
    native_root: Path
    official_root: Path
    nltk_root: Path
    language_license: Path


def plain(path: Path, *, exists=True):
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("path must be absolute without traversal")
    for current in reversed((path, *path.parents)):
        if current.exists() or current.is_symlink():
            info = current.lstat()
            if current.is_symlink() or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                raise ValueError("links/reparse points are not permitted: " + str(current))
            if current != path and not current.is_dir():
                raise ValueError("path parent is not a directory")
    if exists and not path.exists():
        raise ValueError("required source is missing: " + str(path))
    return path


def relative_path(value):
    if not isinstance(value, str) or not value or "\\" in value or ":" in value:
        raise ValueError("invalid relative path")
    path = PurePosixPath(value)
    if path.is_absolute() or any(part in {".", ".."} for part in value.split("/")) or "//" in value or value.endswith("/"):
        raise ValueError("relative path traversal is not permitted")
    return path


def normalized_record_path(value):
    if not isinstance(value, str) or not value:
        raise ValueError("RECORD path must be a nonempty string")
    # Installed Windows RECORDs can use either separator; manifests cannot.
    return value.replace("\\", "/")


def omitted_install_prefix_entry(value):
    if value.startswith("../../Scripts/"):
        relative_path(value[len("../../Scripts/"):])
        return {"reason": "console_script_not_projected", "kind": "console_script"}
    if value.startswith("../../share/man/"):
        relative = relative_path(value[len("../../share/man/"):])
        if len(relative.parts) != 2 or relative.parts[0] not in {"man" + str(section) for section in range(1, 10)}:
            raise ValueError("unapproved installed-prefix man documentation shape")
        section = relative.parts[0][3:]
        endings = tuple("." + section + compression for compression in ("", ".gz", ".bz2", ".xz"))
        if not relative.name.endswith(endings):
            raise ValueError("unapproved installed-prefix man documentation filename")
        return {"reason": "optional_installed_manual_documentation_not_projected", "kind": "optional_documentation"}
    return None


def owned(path):
    plain(path, exists=False)
    if OWNED is None or not path.is_relative_to(OWNED):
        raise ValueError("write must stay inside the exact owned output root")
    return path


def json_bytes(value):
    return (json.dumps(value, indent=2, ensure_ascii=True) + "\n").encode("utf-8")


def write_exclusive(path, data):
    owned(path).parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as stream:
        stream.write(data)


def bounded_json(path, limit=32 * 1024 ** 2):
    plain(path)
    if not path.is_file() or path.stat().st_size > limit:
        raise ValueError("JSON input exceeds its finite bound")
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("JSON input exceeds its finite bound")
    return json.loads(data.decode("utf-8-sig"))


def load_sources(path):
    if path.as_posix().startswith("//"):
        raise ValueError("explicit source configuration must be a local file")
    value = bounded_json(path, 32 * 1024)
    if (not isinstance(value, dict) or set(value) != {"schema_version", *SourcePaths._fields}
            or type(value["schema_version"]) is not int or value["schema_version"] != 1):
        raise ValueError("explicit source path schema is invalid")
    selected = []
    for name in SourcePaths._fields:
        text = value[name]
        if not isinstance(text, str) or not text.strip() or text.startswith(("//", "\\\\")):
            raise ValueError("source path must be explicit and ordinary: " + name)
        source = plain(Path(text))
        if not (source.is_file() if name == "language_license" else source.is_dir()):
            raise ValueError("source has the wrong path type: " + name)
        selected.append(source)
    return SourcePaths(*selected)


def source_binding(sources):
    return {name: str(path) for name, path in sources._asdict().items()}


def add_file(rows, group, source, target, **extra):
    source = plain(source)
    relative_path(target)
    if not source.is_file():
        raise ValueError("selected source must be a regular file")
    info = source.stat()
    rows.append({"group": group, "source": str(source), "target": target,
                 "size": info.st_size, "mtime_ns": info.st_mtime_ns, **extra})


def distribution_index(root):
    from packaging.utils import canonicalize_name
    plain(root)
    result = {}
    for directory in sorted(root.glob("*.dist-info")):
        metadata_path = plain(directory / "METADATA")
        if metadata_path.stat().st_size > 2 * 1024 ** 2:
            raise ValueError("package METADATA exceeded bound")
        metadata = BytesParser().parsebytes(metadata_path.read_bytes(), headersonly=True)
        name = canonicalize_name(metadata["Name"])
        if name in result:
            raise ValueError("ambiguous distribution identity: " + name)
        result[name] = {"root": root, "directory": directory, "metadata": metadata, "name": name,
                        "version": metadata["Version"], "requires": metadata.get_all("Requires-Dist", [])}
    return result


def dependency_closure(sources):
    from packaging.markers import default_environment
    from packaging.requirements import Requirement
    from packaging.specifiers import SpecifierSet
    from packaging.utils import canonicalize_name
    safe, text = distribution_index(sources.safe_site), distribution_index(sources.text_site)
    environment = default_environment()
    environment.update(python_version="3.10", python_full_version="3.10.16", os_name="nt",
                       sys_platform="win32", platform_system="Windows", platform_machine="AMD64",
                       implementation_name="cpython", implementation_version="3.10.16",
                       platform_python_implementation="CPython")
    selected, requested_extras, evaluated_extras = {}, {}, {}
    pending = [Requirement(value) for value in ROOT_REQUIREMENTS]
    while pending:
        requirement = pending.pop(0)
        name = canonicalize_name(requirement.name)
        if requirement.url or name in FORBIDDEN_DISTRIBUTIONS or name.startswith("nvidia-"):
            raise ValueError("unsupported inference dependency: " + str(requirement))
        package = safe.get(name)
        if package is None:
            if name not in TEXT_ALLOWLIST or name not in text:
                raise ValueError("required package is absent from safe source / text allowlist: " + name)
            package = text[name]
        if package["version"] not in requirement.specifier:
            raise ValueError("offline version conflicts with metadata: " + str(requirement) + " vs " + package["version"])
        python_constraint = package["metadata"].get("Requires-Python", "")
        if "3.10.16" not in SpecifierSet(python_constraint):
            raise ValueError("offline package does not support CPython 3.10.16: " + name)
        selected[name] = package
        extras = requested_extras.setdefault(name, {""})
        extras.update(requirement.extras)
        if evaluated_extras.get(name) == extras:
            continue
        evaluated_extras[name] = set(extras)
        for value in package["requires"]:
            dependency = Requirement(value)
            if dependency.marker is None or any(dependency.marker.evaluate({**environment, "extra": extra}) for extra in extras):
                pending.append(dependency)
    if selected["sympy"]["root"] != sources.safe_site:
        raise ValueError("SymPy must come only from the safe native source")
    if selected["sympy"]["version"] not in SpecifierSet(">=1.13.3"):
        raise ValueError("native Torch requires safe SymPy >=1.13.3")
    return selected


def record_files(package, rows, skipped):
    root = package["root"]
    record = plain(package["directory"] / "RECORD")
    if record.stat().st_size > 8 * 1024 ** 2:
        raise ValueError("package RECORD exceeds its finite bound")
    metadata_relative = package["directory"].relative_to(root).as_posix() + "/METADATA"
    found_metadata = False
    with record.open(newline="", encoding="utf-8") as stream:
        for entry in csv.reader(stream):
            if len(entry) != 3:
                raise ValueError("malformed package RECORD")
            name, digest, length = entry
            description = package["name"] + "==" + package["version"] + " RECORD " + name
            try:
                normalized = normalized_record_path(name)
                prefix_omission = omitted_install_prefix_entry(normalized)
                relative = None if prefix_omission is not None else relative_path(normalized)
            except ValueError as error:
                raise ValueError(str(error) + ": " + description) from error
            # Console launchers and standard man pages are not native runtime input.
            if prefix_omission is not None:
                skipped.append({"package": package["name"], "version": package["version"], "record_path": name,
                                "normalized_record_path": normalized, **prefix_omission})
                continue
            if "__pycache__" in relative.parts or relative.suffix == ".pyc":
                continue
            source = root.joinpath(*relative.parts)
            if not source.is_relative_to(root):
                raise ValueError("RECORD source escapes its package root: " + description)
            omission = OMITTED_RECORD_ENTRIES.get((package["name"], package["version"], normalized))
            if omission is not None:
                plain(source)
                if (digest != omission["record_hash"] or length != str(omission["length"])
                        or source.stat().st_size != omission["length"]):
                    raise ValueError("approved optional RECORD omission identity changed: " + description)
                if omission["kind"] == "startup_hook" and source.read_text(encoding="utf-8").strip() != COLOREDLOGS_BOOTSTRAP:
                    raise ValueError("approved coloredlogs bootstrap content changed: " + description)
                skipped.append({"package": package["name"], "version": package["version"], "record_path": name,
                                "reason": omission["reason"], "kind": omission["kind"]})
                continue
            if relative.suffix.casefold() == ".pth":
                kind = "startup hook" if len(relative.parts) == 1 else "model/data .pth file"
                raise ValueError("unapproved " + kind + " is not permitted: " + description)
            if relative.name in {"pyvenv.cfg", "_virtualenv.py"}:
                raise ValueError("interpreter redirector is not permitted: " + description)
            extra = {"distribution": package["name"], "distribution_version": package["version"]}
            if normalized != name:
                extra["record_path"] = name
            if digest:
                algorithm, separator, value = digest.partition("=")
                if algorithm != "sha256" or not separator:
                    raise ValueError("RECORD uses an unsupported hash algorithm")
                decoded = base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))
                if len(decoded) != 32:
                    raise ValueError("RECORD SHA256 has invalid length")
                extra["record_sha256"] = decoded.hex()
            add_file(rows, "dependencies", source, RUNTIME_REL + "/python-runtime/Lib/site-packages/" + normalized, **extra)
            if length and int(length) != rows[-1]["size"]:
                raise ValueError("installed package file size differs from RECORD: " + name)
            found_metadata |= normalized == metadata_relative
    if not found_metadata:
        raise ValueError("package RECORD does not cover its METADATA")


def build_plan(sources):
    rows, skipped = [], []
    base = sources.python_root
    for name in PYTHON_FILES:
        add_file(rows, "python", base / name, RUNTIME_REL + "/python-runtime/" + name)
    for name in ("DLLs", "Lib", "tcl"):
        for path in sorted(plain(base / name).rglob("*")):
            relative = path.relative_to(base)
            if "site-packages" in relative.parts or "__pycache__" in relative.parts or path.suffix == ".pyc":
                continue
            plain(path)
            if path.is_file():
                add_file(rows, "python", path, RUNTIME_REL + "/python-runtime/" + relative.as_posix())
    selected = dependency_closure(sources)
    for package in sorted(selected.values(), key=lambda value: value["name"]):
        record_files(package, rows, skipped)
    for name in (*NATIVE_FILES, *["GPT_SoVITS/text/" + name for name in TEXT_FILES]):
        extra = {}
        if name == "run_inference.py":
            extra["expected_sha256"] = RUNNER_SHA
        elif name == "GPT_SoVITS/AR/modules/lr_schedulers.py":
            extra["transform"] = "matplotlib_import_to_main_only"
        add_file(rows, "frozen_native", sources.native_root / name, RUNTIME_REL + "/minimal/" + name, **extra)
    for name in NLTK_FILES:
        add_file(rows, "nltk", sources.nltk_root / name, RUNTIME_REL + "/nltk_data/" + name)
    for group, name, target in OFFICIAL_ROWS:
        add_file(rows, "official_" + group, sources.official_root / name, ASSETS_REL + "/" + target)
    official = [row for row in rows if row["group"].startswith("official_")]
    if len(official) != 16 or sum(row["size"] for row in official) != OFFICIAL_BYTES:
        raise ValueError("official fixed sixteen-file selection changed")
    for group in ("gpt", "sovits"):
        add_file(rows, "asset_licenses", sources.official_root / "LICENSE", ASSETS_REL + "/licenses/" + group + "/LICENSE.txt")
    for group in ("bert", "sv", "g2pw"):
        add_file(rows, "asset_licenses", sources.native_root / "LICENSE", ASSETS_REL + "/licenses/" + group + "/LICENSE.txt")
    add_file(rows, "asset_licenses", sources.language_license, ASSETS_REL + "/licenses/language/LICENSE.txt")
    if sources.language_license.stat().st_size > 1024 ** 2:
        raise ValueError("CC BY-SA legalcode input exceeds its small-license bound")
    unique = {}
    for row in rows:
        key = row["target"].casefold()
        if key in unique:
            if unique[key] != row:
                raise ValueError("source plans conflict at the same destination: " + row["target"])
            continue
        unique[key] = row
    rows = sorted(unique.values(), key=lambda row: row["target"].casefold())
    if len(rows) > 100000:
        raise ValueError("projection file count exceeds finite bound")
    total = sum(row["size"] for row in rows)
    reserve = max(512 * 1024 ** 2, (total + 4) // 5)
    return {"schema_version": 2, "purpose": "finite_offline_native_source_plan_no_install_or_inference",
            "owned_root": str(OWNED), "runtime_relative": RUNTIME_REL, "assets_relative": ASSETS_REL,
            "source_roots": source_binding(sources),
            "backend": "minimal_native", "profile": "torch-2.10.0-cpu-native", "source_commit": COMMIT,
            "runner_sha256": RUNNER_SHA, "copy_bytes": total, "reserve_bytes": reserve,
            "required_free_bytes": total + reserve, "official_file_count": 16, "official_bytes": OFFICIAL_BYTES,
            "file_count": len(rows), "package_count": len(selected),
            "packages": [{"name": package["name"], "version": package["version"], "source_root": str(package["root"]),
                          "metadata_requires": package["requires"]} for package in sorted(selected.values(), key=lambda value: value["name"])],
            "skipped_record_entries": skipped, "files": rows,
            "capabilities": {"binary_modes": ["cpu_fp32"], "text_dependencies": ["en", "zh"], "gpu_binary_available": False},
            "redistribution_review": {"status": "blocked", "evidence": [], "reason": "Local-only preparation is not runtime redistribution approval; G2PW exact-weight grant remains unknown."}}


def plan(sources):
    if OWNED.exists() or OWNED.is_symlink():
        raise ValueError("owned root must be fresh; preserve earlier evidence")
    plain(OWNED, exists=False)
    result = build_plan(sources)
    OWNED.mkdir(parents=True)
    write_exclusive(OWNED / "plan.json", json_bytes(result))
    print(json.dumps({key: result[key] for key in ("owned_root", "file_count", "package_count", "copy_bytes", "reserve_bytes", "required_free_bytes", "official_file_count", "official_bytes", "capabilities")}, indent=2))
    print("PLAN ONLY: no source digest, package import, copy, installation or inference.", flush=True)


def transformed(data, variant):
    if variant != "matplotlib_import_to_main_only":
        raise ValueError("unknown source transformation")
    text = data.decode("utf-8")
    original = "from matplotlib import pyplot as plt\n"
    main = 'if __name__ == "__main__":\n'
    if text.count(original) != 1 or text.count(main) != 1:
        raise ValueError("frozen lr_schedulers source no longer matches the reviewed transform")
    return text.replace(original, "", 1).replace(main, main + "    from matplotlib import pyplot as plt\n", 1).encode("utf-8")


def copy_row(row, deadline):
    source = plain(Path(row["source"]))
    target = owned(OWNED.joinpath(*relative_path(row["target"]).parts))
    before = source.stat()
    if (before.st_size, before.st_mtime_ns) != (row["size"], row["mtime_ns"]):
        raise ValueError("planned source identity changed: " + str(source))
    target.parent.mkdir(parents=True, exist_ok=True)
    source_hash = hashlib.sha256()
    transformed_digest = None
    total = 0
    with source.open("rb") as incoming, target.open("xb") as outgoing:
        if row.get("transform"):
            if row["size"] > 1024 ** 2:
                raise ValueError("source transform exceeded one MiB bound")
            data = incoming.read()
            source_hash.update(data)
            data = transformed(data, row["transform"])
            outgoing.write(data)
            transformed_digest = hashlib.sha256(data).hexdigest()
            total = len(data)
        else:
            while True:
                if time.monotonic() >= deadline:
                    raise TimeoutError("native projection exceeded finite stage deadline")
                chunk = incoming.read(2 * 1024 ** 2)
                if not chunk:
                    break
                outgoing.write(chunk)
                source_hash.update(chunk)
                total += len(chunk)
        after = os.fstat(incoming.fileno())
    if (after.st_size, after.st_mtime_ns) != (row["size"], row["mtime_ns"]):
        raise ValueError("source changed during copy")
    source_digest = source_hash.hexdigest()
    for key in ("record_sha256", "expected_sha256"):
        if key in row and row[key] != source_digest:
            raise ValueError("source digest differs from frozen/RECORD identity: " + str(source))
    if not row.get("transform") and total != row["size"]:
        raise ValueError("streamed copy size differs from plan")
    return {**row, "source_sha256": source_digest, "sha256": transformed_digest or source_digest, "length": total,
            "destination_mtime_ns": target.stat().st_mtime_ns}


def runtime_declaration(inventory):
    return {"schema_version": 2, "backend": "minimal_native", "profile": "torch-2.10.0-cpu-native",
            "python_version": "3.10.16", "torch_version": "2.10.0+cpu", "torchaudio_version": "2.10.0+cpu",
            "source_commit": COMMIT, "runner_sha256": RUNNER_SHA,
            "capabilities": inventory["capabilities"],
            "dependencies": [{"name": row["name"], "version": row["version"]} for row in inventory["packages"]],
            "omitted_optional_package_entries": [row for row in inventory.get("skipped_record_entries", [])
                                                  if row.get("kind") in {"startup_hook", "optional_model_weights", "optional_documentation"}]}


def voice_declaration():
    return {"schema_version": 2, "backend": "minimal_native", "voice_id": "official-base",
            "display_name": "\u5b98\u65b9\u5e95\u6a21", "model_version": "v2ProPlus",
            "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}}


def validate_plan(inventory, sources):
    from packaging.requirements import Requirement
    from packaging.utils import canonicalize_name
    if (inventory.get("schema_version") != 2 or inventory.get("owned_root") != str(OWNED)
            or inventory.get("backend") != "minimal_native" or inventory.get("source_commit") != COMMIT
            or inventory.get("runner_sha256") != RUNNER_SHA or inventory.get("runtime_relative") != RUNTIME_REL
            or inventory.get("assets_relative") != ASSETS_REL or inventory.get("source_roots") != source_binding(sources)):
        raise ValueError("plan belongs to a different source contract")
    packages = {row["name"]: row for row in inventory["packages"]}
    if len(packages) != len(inventory["packages"]):
        raise ValueError("duplicate planned package identity")
    for name, package in packages.items():
        root = Path(package["source_root"])
        if root != sources.safe_site and not (root == sources.text_site and name in TEXT_ALLOWLIST):
            raise ValueError("package plan escapes the safe source / text allowlist")
        if name in FORBIDDEN_DISTRIBUTIONS or name.startswith("nvidia-"):
            raise ValueError("unsupported planned inference package")
    for value in ROOT_REQUIREMENTS:
        requirement = Requirement(value)
        package = packages.get(canonicalize_name(requirement.name))
        if package is None or package["version"] not in requirement.specifier:
            raise ValueError("native plan lacks a required pinned inference dependency")
    if inventory.get("capabilities") != {"binary_modes": ["cpu_fp32"], "text_dependencies": ["en", "zh"], "gpu_binary_available": False}:
        raise ValueError("CPU plan must not claim GPU binaries or a full-language closure")
    official_paths = {ASSETS_REL + "/" + target: sources.official_root / source for _, source, target in OFFICIAL_ROWS}
    license_paths = {ASSETS_REL + "/licenses/" + group + "/LICENSE.txt": sources.official_root / "LICENSE" for group in ("gpt", "sovits")}
    license_paths.update({ASSETS_REL + "/licenses/" + group + "/LICENSE.txt": sources.native_root / "LICENSE" for group in ("bert", "sv", "g2pw")})
    license_paths[ASSETS_REL + "/licenses/language/LICENSE.txt"] = sources.language_license
    native_paths = {RUNTIME_REL + "/minimal/" + name: sources.native_root / name
                    for name in (*NATIVE_FILES, *["GPT_SoVITS/text/" + name for name in TEXT_FILES])}
    targets, total, official_count, official_bytes = set(), 0, 0, 0
    for row in inventory["files"]:
        relative_path(row["target"])
        key = row["target"].casefold()
        if key in targets or not isinstance(row["size"], int) or row["size"] < 0:
            raise ValueError("plan has duplicate destination or invalid file size")
        targets.add(key)
        source = plain(Path(row["source"]))
        target = row["target"]
        if row["group"].startswith("official_"):
            if official_paths.get(target) != source:
                raise ValueError("official source plan selected a nonapproved/private path")
            official_count += 1
            official_bytes += row["size"]
        elif row["group"] == "asset_licenses":
            if license_paths.get(target) != source:
                raise ValueError("asset license source plan changed")
        elif row["group"] == "frozen_native":
            if native_paths.get(target) != source:
                raise ValueError("native frozen source plan changed")
            if target == RUNTIME_REL + "/minimal/run_inference.py" and row.get("expected_sha256") != RUNNER_SHA:
                raise ValueError("native runner plan lost its frozen pin")
        elif row["group"] == "dependencies":
            package = packages.get(row.get("distribution"))
            if package is None or package["version"] != row.get("distribution_version"):
                raise ValueError("dependency file lacks planned distribution identity")
            root = Path(package["source_root"])
            if not source.is_relative_to(root):
                raise ValueError("dependency source escaped its planned site-packages root")
            suffix = source.relative_to(root).as_posix()
            if target != RUNTIME_REL + "/python-runtime/Lib/site-packages/" + suffix:
                raise ValueError("dependency target does not match the contained RECORD path")
            if source.suffix.casefold() in {".pth", ".pyc"} or "__pycache__" in source.parts:
                raise ValueError("dependency plan includes a startup hook or bytecode")
        elif row["group"] == "python":
            if not source.is_relative_to(sources.python_root):
                raise ValueError("standalone Python source escaped the approved base")
            relative = source.relative_to(sources.python_root)
            if ("site-packages" in relative.parts or "__pycache__" in relative.parts
                    or source.suffix == ".pyc" or (relative.as_posix() not in PYTHON_FILES and relative.parts[0] not in {"Lib", "DLLs", "tcl"})):
                raise ValueError("standalone Python plan includes an unapproved interpreter/venv path")
            if target != RUNTIME_REL + "/python-runtime/" + relative.as_posix():
                raise ValueError("standalone Python target changed")
        elif row["group"] == "nltk":
            root = sources.nltk_root
            if (not source.is_relative_to(root) or source.relative_to(root).as_posix() not in NLTK_FILES
                    or target != RUNTIME_REL + "/nltk_data/" + source.relative_to(root).as_posix()):
                raise ValueError("NLTK plan escaped the approved management tree")
        else:
            raise ValueError("unknown native plan file group")
        if row.get("transform") and target != RUNTIME_REL + "/minimal/GPT_SoVITS/AR/modules/lr_schedulers.py":
            raise ValueError("source transformation is restricted to the reviewed scheduler")
        total += row["size"]
    reserve = max(512 * 1024 ** 2, (total + 4) // 5)
    required = {*native_paths, *license_paths, *official_paths,
                *[RUNTIME_REL + "/python-runtime/" + name for name in PYTHON_FILES],
                *[RUNTIME_REL + "/nltk_data/" + name for name in NLTK_FILES]}
    if not {name.casefold() for name in required}.issubset(targets):
        raise ValueError("native plan omitted a required source or managed asset")
    if (not targets or len(targets) > 100000 or total != inventory["copy_bytes"]
            or official_count != 16 or official_bytes != OFFICIAL_BYTES
            or inventory["reserve_bytes"] != reserve or inventory["required_free_bytes"] != total + reserve):
        raise ValueError("plan byte/count/reserve accounting is inconsistent")


def stage(approved, sources):
    if not approved:
        raise ValueError("local source projection requires explicit approved-local-assets")
    inventory = bounded_json(OWNED / "plan.json")
    if any((OWNED / name).exists() for name in ("stage-start.json", "stage-complete.json", "resource")):
        raise ValueError("projection already attempted; no retry, merge or overwrite")
    validate_plan(inventory, sources)
    if shutil.disk_usage(OWNED).free < inventory["required_free_bytes"]:
        raise ValueError("insufficient space for the exact planned bytes plus reserve")
    write_exclusive(OWNED / "stage-start.json", json_bytes({"purpose": "approved_offline_local_native_projection", "plan": str(OWNED / "plan.json")}))
    deadline = time.monotonic() + 1500
    copied = []
    for index, row in enumerate(inventory["files"]):
        copied.append(copy_row(row, deadline))
        if index % 250 == 0:
            print("projected %d/%d files" % (index + 1, len(inventory["files"])), flush=True)
    generated = []

    def generate(relative, data):
        path = owned(OWNED.joinpath(*relative_path(relative).parts))
        write_exclusive(path, data)
        generated.append({"target": relative, "length": len(data), "sha256": hashlib.sha256(data).hexdigest(),
                          "destination_mtime_ns": path.stat().st_mtime_ns, "group": "generated"})

    generate(RUNTIME_REL + "/runtime.json", json_bytes(runtime_declaration(inventory)))
    generate(ASSETS_REL + "/official-base/voice.json", json_bytes(voice_declaration()))
    for name, notice in ASSET_NOTICES.items():
        generate(ASSETS_REL + "/licenses/" + name + "/NOTICE.json", json_bytes(notice))
    generate(ASSETS_REL + "/licenses/README.txt", (
        "These seven notices keep distinct source/model license scopes. They are not a blanket MIT grant.\n"
        "fastText lid.176.bin is CC BY-SA 3.0 and must retain its own attribution and source/license links.\n"
        "G2PW project license is Apache 2.0; a separate grant for the exact official weight archive is not established.\n"
        "This local asset projection is not cleared for public redistribution. No reference audio or private voice library is included.\n"
    ).encode("utf-8"))
    generate(RUNTIME_REL + "/licenses/NOTICE.txt", (
        "Native frozen source: GPT-SoVITS Minimal commit " + COMMIT + ".\n"
        "Source LICENSE is preserved in minimal/LICENSE; Python LICENSE is in python-runtime/LICENSE.txt.\n"
        "Selected package RECORD files preserve their distribution metadata and packaged license/notice files.\n"
        "lr_schedulers.py moves its demonstration-only matplotlib import into __main__; source/output digests are recorded.\n"
        "CPU-only local projection. No pip/download, GPU binary, voice/reference/cache data, or public distribution approval.\n"
    ).encode("utf-8"))
    all_rows = copied + generated
    for kind, root, filename in (("runtime", RUNTIME_REL, "sovits-runtime-manifest.json"),
                                 ("assets", ASSETS_REL, "sovits-native-assets-manifest.json")):
        manifest_rows = [{"path": row["target"][len(root) + 1:], "length": row["length"], "sha256": row["sha256"],
                          "mtime_ns": row["destination_mtime_ns"]} for row in all_rows if row["target"].startswith(root + "/")]
        manifest = {"schema_version": 2, "kind": kind, "runtime_id": "gpt-sovits-minimal",
                    "backend": "minimal_native", "profile": "torch-2.10.0-cpu-native", "platform": "windows-x86_64",
                    "upstream_commit": COMMIT, "runner_sha256": RUNNER_SHA, "files": manifest_rows,
                    "bytes": sum(row["length"] for row in manifest_rows), "redistribution_review": inventory["redistribution_review"]}
        generate(root + "/" + filename, json_bytes(manifest))
    write_exclusive(OWNED / "copy-receipt.json", json_bytes({"purpose": "one_time_stream_hash_local_native_copy_no_inference", "files": copied, "generated": generated}))
    write_exclusive(OWNED / "stage-complete.json", json_bytes({"purpose": "local_native_projection_not_inference_or_redistribution_acceptance",
                    "copied_files": len(copied), "copied_bytes": sum(row["length"] for row in copied), "generated_bytes": sum(row["length"] for row in generated),
                    "runtime": str(OWNED / RUNTIME_REL), "assets": str(OWNED / ASSETS_REL), "redistribution_review": inventory["redistribution_review"]}))
    print("LOCAL NATIVE STAGE COMPLETE; no model loaded or inference run.", flush=True)


def import_environment(cache, runtime):
    owned(cache)
    inherited = {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"}
    env = {key: value for key, value in os.environ.items() if key.upper() in inherited}
    for key in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HF_HOME", "TORCH_HOME", "NUMBA_CACHE_DIR", "MPLCONFIGDIR"):
        env[key] = str(cache)
    env["TORCHINDUCTOR_CACHE_DIR"] = str(owned(cache / "torch-inductor"))
    env.update(PYTHONNOUSERSITE="1", PYTHONDONTWRITEBYTECODE="1", PYTHONUTF8="1", HF_HUB_OFFLINE="1",
               TRANSFORMERS_OFFLINE="1", HF_DATASETS_OFFLINE="1", NLTK_DATA=str(runtime / "nltk_data"),
               OMP_NUM_THREADS="4", MKL_NUM_THREADS="4", OPENBLAS_NUM_THREADS="4")
    return env


def imports(attempt=None):
    completed = bounded_json(OWNED / "stage-complete.json")
    runtime = plain(OWNED / RUNTIME_REL)
    if completed.get("runtime") != str(runtime):
        raise ValueError("import verification must reuse the exact completed runtime")
    evidence = OWNED
    if attempt is not None:
        allowed = "abcdefghijklmnopqrstuvwxyz0123456789-"
        if not 1 <= len(attempt) <= 32 or attempt[0] == "-" or any(char not in allowed for char in attempt):
            raise ValueError("imports-attempt must be a bounded lowercase ASCII label")
        evidence = owned(OWNED / "imports-attempts" / attempt)
        if evidence.exists():
            raise ValueError("named import evidence already exists; preserve it without retry or overwrite")
        evidence.mkdir(parents=True)
    elif (OWNED / "imports-start.json").exists():
        raise ValueError("import verification already attempted; a reviewed named successor is required")
    cache = owned(evidence / "import-check-cache")
    cache.mkdir()
    env = import_environment(cache, runtime)
    write_exclusive(evidence / "imports-start.json", json_bytes({"purpose": "one_bounded_library_import_check_no_runner_or_model",
                    "attempt": attempt, "runtime": str(runtime), "cache_root": str(cache),
                    "torch_inductor_cache_dir": env["TORCHINDUCTOR_CACHE_DIR"]}))
    code = "\n".join((
        "import json,sys,platform,pathlib,os",
        "import torch,torchaudio,numpy,transformers,onnx,onnxruntime,pytorch_lightning,torchmetrics,x_transformers,librosa",
        "root=pathlib.Path(sys.executable).resolve().parent",
        "assert pathlib.Path(sys.prefix).resolve()==root, 'nonrelocatable interpreter prefix'",
        "assert platform.python_version()=='3.10.16'",
        "assert torch.__version__=='2.10.0+cpu' and torchaudio.__version__=='2.10.0+cpu'",
        "assert not torch.cuda.is_available(), 'CPU projection claims no CUDA binary'",
        "modules=(torch,torchaudio,numpy,transformers,onnx,onnxruntime,pytorch_lightning,torchmetrics,x_transformers,librosa)",
        "assert all(pathlib.Path(module.__file__).resolve().is_relative_to(root) for module in modules), 'external package source'",
        "from torch._inductor.runtime.cache_dir_utils import cache_dir",
        "inductor_cache=pathlib.Path(cache_dir()).resolve()",
        "assert inductor_cache==pathlib.Path(os.environ['TORCHINDUCTOR_CACHE_DIR']).resolve()",
        "assert inductor_cache.is_relative_to(pathlib.Path(os.environ['TORCH_HOME']).resolve()), 'unowned TorchInductor cache'",
        "print(json.dumps({'purpose':'library_imports_only_no_model_or_inference','python':platform.python_version(),'torch':torch.__version__,'torchaudio':torchaudio.__version__,'prefix':sys.prefix,'torch_inductor_cache_dir':str(inductor_cache),'module_paths':{module.__name__:module.__file__ for module in modules}}))",
    ))
    result = subprocess.run([str(runtime / "python-runtime/python.exe"), "-I", "-B", "-X", "utf8=1", "-c", code],
                            cwd=runtime / "minimal", env=env, capture_output=True, text=True, encoding="utf-8",
                            timeout=180, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    write_exclusive(evidence / "imports.stdout.txt", result.stdout.encode("utf-8"))
    write_exclusive(evidence / "imports.stderr.txt", result.stderr.encode("utf-8"))
    write_exclusive(evidence / "imports-receipt.json", json_bytes({"purpose": "library_imports_only_no_model_or_inference",
                    "attempt": attempt, "runtime": str(runtime), "torch_inductor_cache_dir": env["TORCHINDUCTOR_CACHE_DIR"],
                    "exit_code": result.returncode}))
    if result.returncode:
        raise RuntimeError("native library import check failed; preserve logs and stop")
    print("NATIVE LIBRARY IMPORTS COMPLETE; runner/models/inference have not been executed.", flush=True)


def main(argv=None):
    global OWNED
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("plan", "stage", "imports"))
    parser.add_argument("--owned-root", type=Path, required=True)
    parser.add_argument("--sources", type=Path, help="absolute source-path JSON; required for plan and stage")
    parser.add_argument("--approved-local-assets", action="store_true")
    parser.add_argument("--imports-attempt", help="fresh bounded successor evidence label; reuses the completed runtime")
    args = parser.parse_args(argv)
    if args.imports_attempt is not None and args.phase != "imports":
        raise ValueError("imports-attempt applies only to library import verification")
    if args.phase == "imports" and args.sources is not None:
        parser.error("imports uses only the completed projection, not --sources")
    if args.phase != "imports" and args.sources is None:
        parser.error("--sources is required for plan and stage")
    if args.phase == "stage" and not args.approved_local_assets:
        parser.error("stage requires explicit --approved-local-assets")
    requested = args.owned_root
    plain(requested, exists=False)
    if not requested.is_relative_to(REPO / ".validation/r4-20261012") or requested == REPO / ".validation/r4-20261012":
        raise ValueError("owned root must be strictly inside this r4 validation root")
    OWNED = requested
    try:
        if args.phase == "plan":
            plan(load_sources(args.sources))
        elif args.phase == "stage":
            stage(args.approved_local_assets, load_sources(args.sources))
        else:
            imports(args.imports_attempt)
    except Exception as error:
        if OWNED.is_dir():
            write_exclusive(OWNED / ("failure-" + args.phase + "-" + str(time.time_ns()) + ".json"),
                            json_bytes({"phase": args.phase, "error_type": type(error).__name__, "message": str(error),
                                        "imports_attempt": args.imports_attempt,
                                        "purpose": "retained_failure_no_retry_or_fallback"}))
        raise


if __name__ == "__main__":
    main()
