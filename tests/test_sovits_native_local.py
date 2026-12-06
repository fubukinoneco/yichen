from __future__ import annotations

import csv
import hashlib
import importlib.util
import json
import os
from pathlib import Path
from types import SimpleNamespace
import time

import pytest


@pytest.fixture
def producer(tmp_path, monkeypatch):
    script = Path(__file__).resolve().parents[1] / "tools/sidecar/prepare-sovits-native-local.py"
    spec = importlib.util.spec_from_file_location("sovits_native_local_test", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    for name, relative in (("REPO", "repo"), ("OWNED", "owned")):
        monkeypatch.setattr(module, name, tmp_path / relative)
        getattr(module, name).mkdir()
    module.sources = module.SourcePaths(*(tmp_path / name for name in ("base", "safe", "text", "native", "official", "nltk", "license.html")))
    for root in module.sources[:-1]:
        root.mkdir()
    module.sources.language_license.write_bytes(b"synthetic license")
    return module


def distribution(root, name, version, requirements=(), files=None):
    directory = root / (name.replace("-", "_") + "-" + version + ".dist-info")
    directory.mkdir()
    metadata = "Metadata-Version: 2.1\nName: " + name + "\nVersion: " + version + "\nRequires-Python: >=3.10\n"
    metadata += "".join("Requires-Dist: " + value + "\n" for value in requirements)
    (directory / "METADATA").write_text(metadata + "\n", encoding="utf-8")
    rows = [(directory.name + "/METADATA", "", str((directory / "METADATA").stat().st_size))]
    for relative, data in (files or {}).items():
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        rows.append((relative, "", str(len(data))))
    with (directory / "RECORD").open("w", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerows(rows)
    return directory


def test_native_declarations_keep_fixed_schema_reference_free_voice_and_cpu_only(producer):
    inventory = {"capabilities": {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False}, "packages": []}
    runtime = producer.runtime_declaration(inventory)
    assert runtime["schema_version"] == 2 and runtime["backend"] == "minimal_native"
    assert runtime["profile"] == "torch-2.10.0-cpu-native"
    assert runtime["python_version"] == "3.10.16"
    assert runtime["torch_version"] == runtime["torchaudio_version"] == "2.10.0+cpu"
    assert runtime["runner_sha256"] == producer.RUNNER_SHA
    voice = producer.voice_declaration()
    assert voice["schema_version"] == 2 and voice["backend"] == "minimal_native"
    assert voice["weights"] == {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}
    assert "reference" not in voice and "modes" not in voice


@pytest.mark.parametrize("relative", ["../outside", "/absolute", "C:/outside", "two\\parts", "a/./b", "a//b", "a/"])
def test_record_path_parser_rejects_traversal_and_windows_aliases(producer, relative):
    with pytest.raises(ValueError):
        producer.relative_path(relative)


def test_record_projects_only_contained_listed_files_and_skips_exact_console_scripts(producer):
    directory = distribution(producer.sources.safe_site, "sample", "1", files={"sample/value.py": b"plain source"})
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow(("../../Scripts/sample.exe", "", ""))
    package = producer.distribution_index(producer.sources.safe_site)["sample"]
    rows, skipped = [], []
    producer.record_files(package, rows, skipped)
    assert {row["source"] for row in rows} == {str(directory / "METADATA"), str(producer.sources.safe_site / "sample/value.py")}
    assert all(row["target"].startswith(producer.RUNTIME_REL + "/python-runtime/Lib/site-packages/") for row in rows)
    assert skipped == [{"package": "sample", "version": "1", "record_path": "../../Scripts/sample.exe",
                        "normalized_record_path": "../../Scripts/sample.exe", "reason": "console_script_not_projected", "kind": "console_script"}]


@pytest.mark.parametrize("original,normalized,kind", [
    (r"..\..\Scripts\numba", "../../Scripts/numba", "console_script"),
    (r"..\..\share\man\man1\isympy.1", "../../share/man/man1/isympy.1", "optional_documentation"),
    ("../../share/man/man3/example.3.gz", "../../share/man/man3/example.3.gz", "optional_documentation"),
])
def test_record_classifies_standard_installed_prefix_windows_scripts_and_man_data_without_copy(producer, original, normalized, kind):
    directory = distribution(producer.sources.safe_site, "sample", "1")
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((original, "", ""))
    rows, skipped = [], []
    producer.record_files(producer.distribution_index(producer.sources.safe_site)["sample"], rows, skipped)
    assert len(rows) == 1 and all(row["source"].startswith(str(producer.sources.safe_site)) for row in rows)
    assert len(skipped) == 1
    assert skipped[0]["record_path"] == original and skipped[0]["normalized_record_path"] == normalized
    assert skipped[0]["package"] == "sample" and skipped[0]["version"] == "1" and skipped[0]["kind"] == kind
    assert not (producer.OWNED / "resource").exists()


def test_record_normalizes_internal_windows_data_to_contained_source_and_posix_target(producer):
    directory = distribution(producer.sources.safe_site, "sample", "1", files={"sample/data/value.bin": b"plain runtime data"})
    with (directory / "RECORD").open(newline="", encoding="utf-8") as stream:
        records = list(csv.reader(stream))
    with (directory / "RECORD").open("w", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerows([(row[0].replace("/", "\\"), *row[1:]) for row in records])
    rows, skipped = [], []
    producer.record_files(producer.distribution_index(producer.sources.safe_site)["sample"], rows, skipped)
    data = next(row for row in rows if row["target"].endswith("sample/data/value.bin"))
    assert Path(data["source"]).is_relative_to(producer.sources.safe_site)
    assert data["target"] == producer.RUNTIME_REL + "/python-runtime/Lib/site-packages/sample/data/value.bin"
    assert data["record_path"] == r"sample\data\value.bin"
    assert all("\\" not in row["target"] for row in rows) and skipped == []
    with pytest.raises(ValueError):
        producer.relative_path(r"sample\data\value.bin")


@pytest.mark.parametrize("original", [
    r"..\..\private.bin", r"..\..\share\weights.bin", r"..\..\share\man\man1\hidden.bin",
    r"..\..\Scripts\..\outside.bin", r"..\..\share\man\..\outside.bin",
    r"..\..\share\man\private\weights.1", r"C:\external\file.bin", r"\\server\share\file.bin",
])
def test_record_normalization_never_authorizes_unknown_share_escape_drive_or_unc(producer, original):
    directory = distribution(producer.sources.safe_site, "sample", "1")
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((original, "", ""))
    with pytest.raises(ValueError) as failure:
        producer.record_files(producer.distribution_index(producer.sources.safe_site)["sample"], [], [])
    assert "sample==1 RECORD " + original in str(failure.value)
    assert not (producer.OWNED / "resource").exists()


@pytest.mark.parametrize("bad_record", ["../../private.bin", "../../../Scripts/sample.exe", "../sample.py", "sample.pth"])
def test_record_rejects_non_script_escape_and_startup_hooks_before_copy(producer, bad_record):
    directory = distribution(producer.sources.safe_site, "sample", "1")
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((bad_record, "", ""))
    package = producer.distribution_index(producer.sources.safe_site)["sample"]
    with pytest.raises(ValueError):
        producer.record_files(package, [], [])
    assert not (producer.OWNED / "resource").exists()


@pytest.mark.parametrize("key", [
    ("coloredlogs", "15.0.1", "coloredlogs.pth"),
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/alex.pth"),
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/squeeze.pth"),
    ("torchmetrics", "1.5.0", "torchmetrics/functional/image/lpips_models/vgg.pth"),
])
def test_record_omits_only_four_reviewed_optional_entries_and_labels_their_actual_kind(producer, key):
    name, version, relative = key
    omission = producer.OMITTED_RECORD_ENTRIES[key]
    directory = distribution(producer.sources.safe_site, name, version)
    source = producer.sources.safe_site / relative
    source.parent.mkdir(parents=True, exist_ok=True)
    data = (producer.COLOREDLOGS_BOOTSTRAP + "\n").encode("utf-8") if name == "coloredlogs" else b"\0" * omission["length"]
    assert len(data) == omission["length"]
    source.write_bytes(data)
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((relative, omission["record_hash"], str(omission["length"])))
    rows, skipped = [], []
    producer.record_files(producer.distribution_index(producer.sources.safe_site)[name], rows, skipped)
    assert all(row["source"] != str(source) for row in rows)
    assert skipped == [{"package": name, "version": version, "record_path": relative,
                        "reason": omission["reason"], "kind": omission["kind"]}]
    assert omission["kind"] == ("startup_hook" if name == "coloredlogs" else "optional_model_weights")
    declaration = producer.runtime_declaration({"packages": [], "capabilities": {}, "skipped_record_entries": skipped})
    assert declaration["omitted_optional_package_entries"] == skipped


@pytest.mark.parametrize("relative,expected_kind", [
    ("unknown.pth", "startup hook"),
    ("unknown.PTH", "startup hook"),
    ("torchmetrics/functional/image/lpips_models/unknown.pth", "model/data .pth file"),
    ("_virtualenv.py", "interpreter redirector"),
])
def test_unknown_hook_or_nested_weight_is_rejected_with_exact_distribution_and_record_path(producer, relative, expected_kind):
    directory = distribution(producer.sources.safe_site, "torchmetrics", "1.5.0")
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((relative, "", ""))
    with pytest.raises(ValueError) as failure:
        producer.record_files(producer.distribution_index(producer.sources.safe_site)["torchmetrics"], [], [])
    assert expected_kind in str(failure.value)
    assert "torchmetrics==1.5.0 RECORD " + relative in str(failure.value)


def test_reviewed_coloredlogs_omission_still_rejects_changed_bootstrap_code(producer):
    relative = "coloredlogs.pth"
    omission = producer.OMITTED_RECORD_ENTRIES[("coloredlogs", "15.0.1", relative)]
    directory = distribution(producer.sources.safe_site, "coloredlogs", "15.0.1")
    changed = (producer.COLOREDLOGS_BOOTSTRAP.replace("auto_install", "unknown_call") + "\n").encode("utf-8")
    assert len(changed) == omission["length"]
    (producer.sources.safe_site / relative).write_bytes(changed)
    with (directory / "RECORD").open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream).writerow((relative, omission["record_hash"], str(omission["length"])))
    with pytest.raises(ValueError, match="bootstrap content changed.*coloredlogs==15.0.1 RECORD coloredlogs.pth"):
        producer.record_files(producer.distribution_index(producer.sources.safe_site)["coloredlogs"], [], [])


def test_dependency_closure_prefers_safe_native_and_evaluates_cp310_windows_extras(producer, monkeypatch):
    monkeypatch.setattr(producer, "ROOT_REQUIREMENTS", ("torch==2.10.0+cpu", "jieba", "fs[http]"))
    safe, text = producer.sources.safe_site, producer.sources.text_site
    distribution(safe, "torch", "2.10.0+cpu", ("sympy>=1.13.3", 'win-helper; sys_platform == "win32"', 'missing-modern; python_version >= "3.11"'))
    distribution(safe, "sympy", "1.13.3")
    distribution(safe, "win-helper", "1")
    distribution(safe, "fs", "1", ('http-helper; extra == "http"', 'missing-dev; extra == "dev"'))
    distribution(safe, "http-helper", "1")
    distribution(text, "torch", "2.5.1+cpu")
    distribution(text, "sympy", "1.13.1")
    distribution(text, "jieba", "0.42.1")
    selected = producer.dependency_closure(producer.sources)
    assert set(selected) == {"torch", "sympy", "win-helper", "fs", "http-helper", "jieba"}
    assert selected["torch"]["root"] == selected["sympy"]["root"] == safe
    assert selected["jieba"]["root"] == text


def test_dependency_closure_refuses_old_torch_and_nonallowlisted_fallback(producer, monkeypatch):
    monkeypatch.setattr(producer, "ROOT_REQUIREMENTS", ("torch==2.10.0+cpu",))
    distribution(producer.sources.text_site, "torch", "2.5.1+cpu")
    with pytest.raises(ValueError, match="allowlist"):
        producer.dependency_closure(producer.sources)


def test_scheduler_transform_is_exact_demo_import_only_and_does_not_mutate_source(producer):
    data = b'import torch\nfrom matplotlib import pyplot as plt\n\ndef schedule():\n    return 3\n\nif __name__ == "__main__":\n    plt.plot([])\n'
    result = producer.transformed(data, "matplotlib_import_to_main_only")
    assert b'if __name__ == "__main__":\n    from matplotlib import pyplot as plt\n' in result
    assert result.count(b"from matplotlib import pyplot as plt") == 1
    assert b"def schedule():\n    return 3" in result
    assert data.startswith(b"import torch\nfrom matplotlib")
    with pytest.raises(ValueError, match="reviewed transform"):
        producer.transformed(b"source drift", "matplotlib_import_to_main_only")


def test_copy_records_one_stream_digest_and_rejects_changed_source_or_overwrite(producer):
    source = producer.sources.native_root / "tiny.py"
    source.write_bytes(b"finite synthetic source")
    rows = []
    producer.add_file(rows, "synthetic", source, "resource/tiny.py")
    result = producer.copy_row(rows[0], time.monotonic() + 5)
    assert result["sha256"] == result["source_sha256"] == hashlib.sha256(source.read_bytes()).hexdigest()
    assert (producer.OWNED / "resource/tiny.py").read_bytes() == source.read_bytes()
    with pytest.raises(FileExistsError):
        producer.copy_row(rows[0], time.monotonic() + 5)
    rows[0]["target"] = "resource/changed.py"
    os.utime(source, ns=(source.stat().st_atime_ns, rows[0]["mtime_ns"] + 1_000_000_000))
    with pytest.raises(ValueError, match="identity changed"):
        producer.copy_row(rows[0], time.monotonic() + 5)
    assert not (producer.OWNED / "resource/changed.py").exists()


def test_stage_denies_unapproved_and_preexisting_attempt_before_source_copy(producer, monkeypatch):
    with pytest.raises(ValueError, match="approval|approved"):
        producer.stage(False, producer.sources)
    (producer.OWNED / "plan.json").write_text('{}', encoding="utf-8")
    (producer.OWNED / "stage-start.json").write_text('{}', encoding="utf-8")
    monkeypatch.setattr(producer, "copy_row", lambda *args: pytest.fail("never recopy an existing attempt"))
    with pytest.raises(ValueError, match="already attempted"):
        producer.stage(True, producer.sources)


def test_source_configuration_accepts_only_bounded_explicit_local_paths(producer, tmp_path):
    config = tmp_path / "sources.json"
    value = {"schema_version": 1, **producer.source_binding(producer.sources)}
    config.write_text(json.dumps(value), encoding="utf-8-sig")
    assert producer.load_sources(config) == producer.sources
    for change, message in [({"schema_version": True}, "schema"), ({"unknown": "unused"}, "schema"),
                            ({"python_root": "relative"}, "absolute"), ({"safe_site": "//invalid/share"}, "ordinary"),
                            ({"language_license": str(producer.sources.nltk_root)}, "wrong path type")]:
        config.write_text(json.dumps({**value, **change}), encoding="utf-8")
        with pytest.raises(ValueError, match=message):
            producer.load_sources(config)
    config.write_bytes(b" " * (32 * 1024 + 1))
    with pytest.raises(ValueError, match="finite bound"):
        producer.load_sources(config)


def test_projection_cli_has_no_default_roots_and_imports_only_uses_completed_output(producer, monkeypatch, capsys):
    root = producer.REPO / ".validation/r4-20261012/synthetic-projection"
    owned_args = ["--owned-root", str(root)]
    source_args = ["--sources", str(producer.REPO / "unused.json")]
    monkeypatch.setattr(producer, "load_sources", lambda *_: pytest.fail("unapproved path inputs must not be read"))
    for args, message in [(["plan"], "--owned-root"), (["plan", *owned_args], "--sources"),
                          (["stage", *owned_args, *source_args], "--approved-local-assets"),
                          (["imports", *owned_args, *source_args], "completed projection")]:
        with pytest.raises(SystemExit) as error:
            producer.main(args)
        assert error.value.code == 2 and message in capsys.readouterr().err
    with pytest.raises(ValueError, match="strictly inside this r4 validation root"):
        producer.main(["imports", "--owned-root", str(producer.REPO / "other")])
    received = []
    monkeypatch.setattr(producer, "imports", lambda attempt: received.append((producer.OWNED, attempt)))
    producer.main(["imports", *owned_args, "--imports-attempt", "a02"])
    assert received == [(root, "a02")]


def test_plan_and_stage_are_bound_to_the_same_selected_sources_and_exact_official_rows(producer, monkeypatch, tmp_path):
    sources = producer.sources

    def seed(root, names):
        for name in names:
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"x")

    seed(sources.python_root, producer.PYTHON_FILES)
    for name in ("DLLs", "Lib", "tcl"):
        (sources.python_root / name).mkdir()
    seed(sources.native_root, [*producer.NATIVE_FILES, *["GPT_SoVITS/text/" + name for name in producer.TEXT_FILES]])
    seed(sources.official_root, [*[name for _, name, _ in producer.OFFICIAL_ROWS], "LICENSE"])
    seed(sources.nltk_root, producer.NLTK_FILES)
    monkeypatch.setattr(producer, "OFFICIAL_BYTES", len(producer.OFFICIAL_ROWS))
    monkeypatch.setattr(producer, "ROOT_REQUIREMENTS", ("torch==2.10.0+cpu",))
    distribution(sources.safe_site, "torch", "2.10.0+cpu", ("sympy>=1.13.3",))
    distribution(sources.safe_site, "sympy", "1.13.3")

    inventory = producer.build_plan(sources)
    assert inventory["source_roots"] == producer.source_binding(sources)
    assert inventory["redistribution_review"]["status"] == "blocked"
    producer.validate_plan(inventory, sources)
    (producer.OWNED / "plan.json").write_bytes(producer.json_bytes(inventory))
    monkeypatch.setattr(producer, "copy_row", lambda *_: pytest.fail("mismatched sources must not copy"))
    with pytest.raises(ValueError, match="different source contract"):
        producer.stage(True, sources._replace(official_root=tmp_path))
    assert not (producer.OWNED / "stage-start.json").exists()
    row = next(row for row in inventory["files"] if row["group"].startswith("official_"))
    row["source"] = str(sources.official_root / "LICENSE")
    with pytest.raises(ValueError, match="nonapproved/private path"):
        producer.validate_plan(inventory, sources)


def test_import_environment_has_explicit_owned_inductor_cache_without_username_or_global_cache(producer, monkeypatch):
    for name in ("USERNAME", "USER", "LOGNAME", "LNAME"):
        monkeypatch.delenv(name, raising=False)
    for name in ("TORCHINDUCTOR_CACHE_DIR", "PYTHONPATH", "PYTHONHOME", "COLOREDLOGS_AUTO_INSTALL", "HF_TOKEN"):
        monkeypatch.setenv(name, "must-not-leak")
    cache = producer.OWNED / "imports-attempts/a02/import-check-cache"
    runtime = producer.OWNED / producer.RUNTIME_REL
    env = producer.import_environment(cache, runtime)
    assert env["TORCHINDUCTOR_CACHE_DIR"] == str(cache / "torch-inductor")
    assert Path(env["TORCHINDUCTOR_CACHE_DIR"]).is_relative_to(cache)
    assert not {"USERNAME", "USER", "LOGNAME", "LNAME", "PYTHONPATH", "PYTHONHOME", "COLOREDLOGS_AUTO_INSTALL", "HF_TOKEN"} & env.keys()
    for key in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HF_HOME", "TORCH_HOME", "NUMBA_CACHE_DIR", "MPLCONFIGDIR"):
        assert Path(env[key]) == cache


def staged_import_fixture(producer):
    runtime = producer.OWNED / producer.RUNTIME_REL
    (runtime / "minimal").mkdir(parents=True)
    (producer.OWNED / "stage-complete.json").write_text(json.dumps({"runtime": str(runtime)}), encoding="utf-8")
    prior = {}
    for name in ("imports-start.json", "imports.stdout.txt", "imports.stderr.txt", "imports-receipt.json"):
        path = producer.OWNED / name
        prior[path] = b"original failed import evidence"
        path.write_bytes(prior[path])
    return runtime, prior


def test_named_import_successor_reuses_runtime_preserves_old_evidence_and_stays_bounded(producer, monkeypatch):
    runtime, prior = staged_import_fixture(producer)
    calls = []
    def run(argv, **kwargs):
        calls.append((argv, kwargs))
        assert argv[0] == str(runtime / "python-runtime/python.exe")
        assert kwargs["timeout"] == 180 and kwargs["cwd"] == runtime / "minimal"
        assert "TORCHINDUCTOR_CACHE_DIR" in kwargs["env"]
        assert "cache_dir_utils import cache_dir" in argv[-1]
        return SimpleNamespace(returncode=0, stdout='{"purpose":"synthetic_library_import_only"}\n', stderr="")
    monkeypatch.setattr(producer.subprocess, "run", run)
    monkeypatch.setattr(producer, "copy_row", lambda *args: pytest.fail("import successor must not recopy runtime"))
    monkeypatch.setattr(producer.hashlib, "sha256", lambda *args: pytest.fail("import successor must not rehash staged files"))
    producer.imports("a02")
    evidence = producer.OWNED / "imports-attempts/a02"
    receipt = json.loads((evidence / "imports-receipt.json").read_text(encoding="utf-8"))
    assert receipt["runtime"] == str(runtime) and receipt["exit_code"] == 0
    assert receipt["torch_inductor_cache_dir"] == str(evidence / "import-check-cache/torch-inductor")
    assert all(path.read_bytes() == data for path, data in prior.items())
    assert len(calls) == 1
    with pytest.raises(ValueError, match="evidence already exists"):
        producer.imports("a02")
    with pytest.raises(ValueError, match="named successor"):
        producer.imports()
    assert len(calls) == 1


@pytest.mark.parametrize("attempt", ["../outside", "a/b", "C:outside", "UPPER", "-label", "", "a" * 33])
def test_named_import_successor_rejects_unsafe_or_unbounded_label_without_execution(producer, monkeypatch, attempt):
    staged_import_fixture(producer)
    monkeypatch.setattr(producer.subprocess, "run", lambda *args, **kwargs: pytest.fail("invalid label must not launch"))
    with pytest.raises(ValueError, match="bounded lowercase ASCII"):
        producer.imports(attempt)
    assert not (producer.OWNED / "imports-attempts").exists()


def test_official_asset_selection_is_exact_public_paths_and_has_distinct_license_scopes(producer):
    assert len(producer.OFFICIAL_ROWS) == 16
    targets = {target for _, _, target in producer.OFFICIAL_ROWS}
    assert len(targets) == 16
    assert sum(target.endswith(".onnx") for target in targets) == 1
    assert "official-base/GPT.ckpt" in targets and "official-base/SoVITS.pth" in targets
    assert all("GPT_SoVITS/" in source for _, source, _ in producer.OFFICIAL_ROWS)
    assert producer.ASSET_NOTICES["language"]["license"] == "CC-BY-SA-3.0"
    assert "unknown" in producer.ASSET_NOTICES["g2pw"]["exact_weights_redistribution"]
    assert "not CAM++" in producer.ASSET_NOTICES["sv"]["scope"]


def test_active_tools_have_one_native_route_and_release_gate_stays_explicit():
    repo = Path(__file__).resolve().parents[1]
    for name in ("prepare-sovits-cpu-local.py", "prepare-sovits-cpu-runtime.py", "prepare-sovits-cpu-runtime.ps1",
                 "prepare-sovits-cpu-wheels.py", "prepare-sovits-cpu-wheels.ps1", "validate-sovits-cpu-local.py"):
        assert not (repo / "tools/sidecar" / name).exists()
    stage = (repo / "tools/release/stage-windows-sovits-native-files.ps1").read_text(encoding="utf-8")
    assert "-not $LocalOnly" in stage and "redistribution_review.status -ne 'approved'" in stage
    assert "LocalOnly" in stage and "run_inference.py" in stage and "torch-2.10.0+cpu" in stage
    assert "CreateNew" in stage and "copy_bytes" not in stage
