from __future__ import annotations

import base64
import json
from pathlib import Path
import shutil
import subprocess
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub import sovits_importer as importer
from core.llm_core.local_deploy.sovits_contract import read_package, scan_voices
from tests.beichen_hub.test_local_model_management import _paths, _wave


def _begin(owner, *, reference=False):
    files = [{"slot": "gpt", "file_name": "Personal GPT.ckpt", "size_bytes": 4},
             {"slot": "sovits", "file_name": "Personal SoVITS.pth", "size_bytes": 4}]
    payload = {"kind": "native_pair", "files": files, "channel_id": "gpt_sovits_minimal"}
    if reference:
        files.append({"slot": "reference", "file_name": "reference.wav", "size_bytes": len(_wave())})
        payload["reference"] = {"text": "Synthetic reference", "language": "en"}
    return owner.begin(payload)


def _upload(owner, task, slot, content, offset=0):
    return owner.upload({"task_id": task["task_id"], "slot": slot, "offset": offset,
                         "content_base64": base64.b64encode(content).decode("ascii")})


@pytest.fixture
def owned(tmp_path, monkeypatch):
    paths = _paths(tmp_path)
    (paths.runtime_root / "python-runtime").mkdir(parents=True)
    (paths.runtime_root / "python-runtime/python.exe").write_bytes(b"never executed")
    (paths.runtime_root / "minimal").mkdir()
    (paths.runtime_root / "minimal/run_inference.py").write_bytes(b"never executed")
    (paths.runtime_root / "runtime.json").write_text(json.dumps({
        "schema_version": 2, "backend": "minimal_native", "torch_version": "2.10.0+cpu",
    }), encoding="utf-8")
    selections = []
    owner = importer.SovitsVoiceImporter(paths, activate_voice=lambda voice, channel: selections.append((voice, channel)))
    owner.selections = selections
    monkeypatch.setattr(owner, "capabilities", lambda: {"native_pair": {"available": True}})
    return owner


@pytest.mark.parametrize("kind", ["prepared_package", "weight_pair", [], None])
def test_only_native_dual_weight_import_is_accepted_before_creating_cache(tmp_path, kind):
    paths = _paths(tmp_path)
    owner = importer.SovitsVoiceImporter(paths)
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owner.begin({"kind": kind, "files": []})
    assert failure.value.code == "model.import_request_invalid"
    assert not paths.data_directory("cache").exists()


@pytest.mark.parametrize("problem", ["one_weight", "wrong_suffix", "oversized", "duplicate_slot", "host_path"])
def test_native_files_are_bounded_separate_slots_and_cannot_name_host_paths(owned, problem):
    files = [{"slot": "gpt", "file_name": "GPT.ckpt", "size_bytes": 4},
             {"slot": "sovits", "file_name": "SoVITS.pth", "size_bytes": 4}]
    if problem == "one_weight":
        files.pop()
    elif problem == "wrong_suffix":
        files[1]["file_name"] = "voice.zip"
    elif problem == "oversized":
        files[0]["size_bytes"] = importer.MAX_WEIGHT_BYTES + 1
    elif problem == "duplicate_slot":
        files[1]["slot"] = "gpt"
    else:
        files[0]["file_name"] = "../outside.ckpt"
    with pytest.raises(importer.LocalModelManagementError):
        owned.begin({"kind": "native_pair", "files": files})
    assert not owned.paths.data_directory("cache").exists()


def test_optional_reference_requires_matching_text_but_not_every_pair_requires_reference(owned):
    task = _begin(owned)
    assert task["state"] == "uploading" and task["selected"] is False
    owned.cancel(task["task_id"])
    payload = {"kind": "native_pair", "files": [
        {"slot": "gpt", "file_name": "GPT.ckpt", "size_bytes": 4},
        {"slot": "sovits", "file_name": "SoVITS.pth", "size_bytes": 4},
        {"slot": "reference", "file_name": "ref.wav", "size_bytes": len(_wave())}]}
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.begin(payload)
    assert failure.value.code == "model.reference_text_required"


def test_upload_offsets_each_slot_single_owner_and_cancel_cleanup(owned):
    task = _begin(owned)
    _upload(owned, task, "gpt", b"12")
    _upload(owned, task, "sovits", b"ab")
    directory = owned._tasks[task["task_id"]].directory
    assert (directory / "GPT.ckpt").read_bytes() == b"12"
    assert (directory / "SoVITS.pth").read_bytes() == b"ab"
    for offset in (0, 3):
        with pytest.raises(importer.LocalModelManagementError) as failure:
            _upload(owned, task, "gpt", b"34", offset)
        assert failure.value.code == "model.upload_offset_invalid"
    with pytest.raises(importer.LocalModelManagementError) as failure:
        _begin(owned)
    assert failure.value.code == "model.prepare_busy"
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.complete(task["task_id"])
    assert failure.value.code == "model.upload_incomplete"
    assert owned.cancel(task["task_id"])["state"] == "cancelled"
    assert not directory.exists()
    assert owned.selections == []


def test_oversized_chunk_is_refused_before_decoding_and_invalid_slot_is_typed(owned, monkeypatch):
    task = _begin(owned)
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.upload({"task_id": task["task_id"], "slot": {}, "offset": 0, "content_base64": "eA=="})
    assert failure.value.code == "model.upload_state_invalid"
    monkeypatch.setattr(importer.base64, "b64decode", lambda *a, **k: pytest.fail("oversized decode"))
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.upload({"task_id": task["task_id"], "slot": "gpt", "offset": 0,
                      "content_base64": "A" * (4 * ((importer.CHUNK_BYTES + 2) // 3) + 1)})
    assert failure.value.code == "model.upload_size_invalid"
    owned.stop()


def _validator(monkeypatch, *, ok=True):
    calls = []
    class Process:
        def __init__(self, args, **kwargs):
            calls.append((args, kwargs))
            job = Path(args[-1])
            (job / "result.json").write_text(json.dumps({"ok": ok, "code": "model.native_pair_incompatible"}))
            self.returncode = 0 if ok else 1
        def poll(self):
            return self.returncode
        def wait(self, timeout=None):
            return self.returncode
    monkeypatch.setattr(importer.subprocess, "Popen", Process)
    return calls


def _complete(owned, task):
    _upload(owned, task, "gpt", b"1234")
    _upload(owned, task, "sovits", b"abcd")
    if len(task["files"]) == 3:
        _upload(owned, task, "reference", _wave())
    owned.complete(task["task_id"])
    owned._tasks[task["task_id"]].thread.join(timeout=5)
    assert not owned._tasks[task["task_id"]].thread.is_alive()
    return owned.status()["tasks"][-1]


_LOCAL_SCOPE = "a" * 32


def _local_pair(owner, directory, *, reference=False):
    directory.mkdir()
    content = {"gpt": b"synthetic checkpoint", "sovits": b"synthetic SoVITS"}
    if reference:
        content["reference"] = _wave()
    paths = {slot: directory / importer.UPLOAD_NAMES[slot] for slot in content}
    selections = {}
    for slot, path in paths.items():
        path.write_bytes(content[slot])
        selected = owner.select_local(_LOCAL_SCOPE, slot, str(path))
        assert set(selected) == {"slot", "file_name", "size_bytes", "selection_ref"}
        assert selected["file_name"] == path.name and selected["size_bytes"] == len(content[slot])
        selections[slot] = selected["selection_ref"]
    return paths, selections, content


def _finish_local(owner, task):
    assert task["state"] == "copying" and task["phase"] == "copying"
    local = owner._tasks[task["task_id"]]
    local.thread.join(timeout=5)
    assert not local.thread.is_alive()
    result = owner.status()["tasks"][-1]
    assert not local.directory.exists()
    return result


@pytest.mark.parametrize("reference", [False, True])
def test_native_selection_copies_sources_before_existing_validation_and_publish(owned, tmp_path, monkeypatch, reference):
    paths, refs, content = _local_pair(owned, tmp_path / "user-chosen", reference=reference)
    calls = _validator(monkeypatch)
    monkeypatch.setattr(importer, "COPY_BUFFER_BYTES", 8)
    monkeypatch.setattr(owned, "upload", lambda *_: pytest.fail("native import must not upload chunks"))
    transcript = {"text": "Synthetic reference", "language": "en"} if reference else None
    result = _finish_local(owned, owned.begin_local(_LOCAL_SCOPE, refs, "gpt_sovits_minimal", transcript))
    assert result["state"] == "succeeded" and result["selected"] is True and result["inference_verified"] is False, result
    target = owned.paths.model_root / result["voice_id"]
    for slot, source in paths.items():
        assert source.read_bytes() == (target / importer.UPLOAD_NAMES[slot]).read_bytes() == content[slot]
    assert read_package(target).get("reference") == ({"audio": "reference.wav", **transcript} if transcript else None)
    assert all(file["received_bytes"] == file["size_bytes"] for file in result["files"])
    assert owned.selections == [(result["voice_id"], "gpt_sovits_minimal")]
    assert len(calls) == 1


def test_native_selection_is_bound_to_owner_slot_and_expiry(owned, tmp_path, monkeypatch):
    paths, refs, _ = _local_pair(owned, tmp_path / "user-chosen", reference=True)
    for scope, input_refs in [("b" * 32, refs), (_LOCAL_SCOPE, {**refs, "gpt": refs["sovits"]}),
                              (_LOCAL_SCOPE, {**refs, "gpt": str(paths["gpt"])})]:
        with pytest.raises(importer.LocalModelManagementError) as failure:
            owned.begin_local(scope, input_refs, "gpt_sovits_minimal")
        assert failure.value.code == "model.import_selection_expired"
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.begin_local(_LOCAL_SCOPE, refs, "gpt_sovits_minimal")
    assert failure.value.code == "model.reference_text_required"
    now = importer.time.monotonic()
    monkeypatch.setattr(importer.time, "monotonic", lambda: now + importer.LOCAL_SELECTION_TIMEOUT + 1)
    with pytest.raises(importer.LocalModelManagementError) as failure:
        owned.begin_local(_LOCAL_SCOPE, refs, "gpt_sovits_minimal")
    assert failure.value.code == "model.import_selection_expired"
    assert not owned.paths.data_directory("cache").exists()


def test_changed_native_source_cannot_publish_or_replace_prior_selection(owned, tmp_path, monkeypatch):
    paths, refs, content = _local_pair(owned, tmp_path / "user-chosen")
    replacement = paths["sovits"].with_suffix(".new")
    replacement.write_bytes(content["sovits"])
    replacement.replace(paths["sovits"])
    monkeypatch.setattr(importer.subprocess, "Popen", lambda *_a, **_k: pytest.fail("changed source reached validator"))
    result = _finish_local(owned, owned.begin_local(_LOCAL_SCOPE, refs, "gpt_sovits_minimal"))
    assert result["state"] == "failed" and result["error"] == "model.import_source_changed"
    assert not result["selected"] and owned.selections == []
    assert not list(owned.paths.model_root.iterdir())
    assert paths["gpt"].read_bytes() == content["gpt"] and paths["sovits"].read_bytes() == content["sovits"]


def test_native_selection_rejects_linked_file_and_directory(owned, tmp_path):
    paths, _, _ = _local_pair(owned, tmp_path / "user-chosen")
    linked_file, linked_directory = tmp_path / "linked.ckpt", tmp_path / "linked"
    try:
        linked_file.symlink_to(paths["gpt"])
        linked_directory.symlink_to(paths["gpt"].parent, target_is_directory=True)
    except OSError as error:
        pytest.skip(f"symbolic links unavailable for this test: {error.winerror if hasattr(error, 'winerror') else error.errno}")
    for path in [linked_file, linked_directory / paths["gpt"].name]:
        with pytest.raises(importer.LocalModelManagementError) as failure:
            owned.select_local(_LOCAL_SCOPE, "gpt", str(path))
        assert failure.value.code == "model.import_source_invalid"
    assert not owned.paths.data_directory("cache").exists()


def test_cancel_during_copy_cleans_partial_staging_and_never_calls_validator(owned, tmp_path, monkeypatch):
    paths, refs, content = _local_pair(owned, tmp_path / "user-chosen")
    next_source = threading.Event()
    resume_copy = threading.Event()
    source_info = importer._source_info

    def pause_second_source(path):
        if path == paths["sovits"]:
            next_source.set()
            assert resume_copy.wait(timeout=5)
        return source_info(path)

    monkeypatch.setattr(importer, "_source_info", pause_second_source)
    monkeypatch.setattr(importer.subprocess, "Popen", lambda *_a, **_k: pytest.fail("cancelled copy reached validator"))
    task = owned.begin_local(_LOCAL_SCOPE, refs, "gpt_sovits_minimal")
    try:
        assert next_source.wait(timeout=5)
        status = owned.status()["tasks"][-1]
        assert status["state"] == "copying"
        assert [file["received_bytes"] for file in status["files"]] == [len(content["gpt"]), 0]
        assert owned.cancel(task["task_id"])["state"] == "stopping"
    finally:
        resume_copy.set()
    result = _finish_local(owned, task)
    assert result["state"] == "cancelled" and result["error"] == "model.prepare_cancelled"
    assert not result["selected"] and owned.selections == []
    assert {slot: path.read_bytes() for slot, path in paths.items()} == content


@pytest.mark.parametrize("reference", [False, True])
def test_publish_preserves_two_original_files_selects_channel_and_embedded_reference(owned, monkeypatch, reference):
    calls = _validator(monkeypatch)
    task = _begin(owned, reference=reference)
    result = _complete(owned, task)
    assert result["state"] == "succeeded" and result["selected"] is True
    assert result["inference_verified"] is False
    target = owned.paths.model_root / result["voice_id"]
    assert (target / "GPT.ckpt").read_bytes() == b"1234"
    assert (target / "SoVITS.pth").read_bytes() == b"abcd"
    manifest = read_package(target)
    assert bool(manifest.get("reference")) is reference
    assert owned.selections == [(result["voice_id"], "gpt_sovits_minimal")]
    assert len(calls) == 1 and calls[0][0][1:5] == ["-I", "-B", "-X", "utf8=1"]
    assert calls[0][0][-3] == "validate"
    assert calls[0][1]["env"]["HF_HUB_OFFLINE"] == "1"
    assert calls[0][1]["env"]["OMP_NUM_THREADS"] == "4"
    assert calls[0][1]["creationflags"] == getattr(subprocess, "CREATE_NO_WINDOW", 0)
    assert not owned._tasks[task["task_id"]].directory.exists()
    assert scan_voices(owned.paths)[0]["weights"] == {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}


def test_bad_pair_never_publishes_or_changes_channel(owned, monkeypatch):
    _validator(monkeypatch, ok=False)
    result = _complete(owned, _begin(owned))
    assert result["state"] == "failed" and result["error"] == "model.native_pair_incompatible"
    assert result["selected"] is False and owned.selections == []
    assert list(owned.paths.model_root.iterdir()) == []


def test_selection_failure_retains_installed_pair_but_is_not_reported_as_success(owned, monkeypatch):
    _validator(monkeypatch)
    def fail(*args):
        raise importer.LocalModelManagementError("model.selection_readback_failed", "readback failed")
    owned._activate_voice = fail
    result = _complete(owned, _begin(owned))
    assert result["state"] == "failed" and result["error"] == "model.selection_readback_failed"
    assert result["selected"] is False
    assert read_package(owned.paths.model_root / result["voice_id"])["voice_id"] == result["voice_id"]


def test_missing_runtime_cannot_fall_back_to_host_or_former_converter(tmp_path):
    paths = _paths(tmp_path)
    (paths.resource_root / "runtime/gpt-sovits-prepare").mkdir(parents=True)
    owner = importer.SovitsVoiceImporter(paths)
    capability = owner.capabilities()["native_pair"]
    assert capability["available"] is False and capability["code"] == "model.inference_runtime_missing"
    with pytest.raises(importer.LocalModelManagementError) as failure:
        _begin(owner)
    assert failure.value.code == "model.inference_runtime_missing"
    assert not paths.data_directory("cache").exists()


def test_upload_expiry_and_orphan_recovery_preserve_owner_boundary(owned, monkeypatch):
    task = _begin(owned)
    model_task = owned._tasks[task["task_id"]]
    monkeypatch.setattr(importer.time, "monotonic", lambda: model_task.touched + importer.UPLOAD_TIMEOUT + 1)
    assert owned.status()["tasks"][-1]["error"] == "model.upload_expired"
    root = owned.paths.data_directory("cache") / "imports"
    orphan = root / "import-" / "not-owned"
    orphan.mkdir(parents=True)
    with pytest.raises(importer.LocalModelManagementError) as failure:
        _begin(owned)
    assert failure.value.code == "model.prepare_recovery_required"
    assert orphan.is_dir()


def test_application_activation_persists_selected_voice_and_keeps_other_channel_settings(tmp_path):
    source_config = Path(__file__).resolve().parents[2] / "core/llm_core/config"
    isolated_config = tmp_path / "core-config"
    shutil.copytree(source_config, isolated_config)
    application = BeichenApplication(project_root=tmp_path, core_config_dir=isolated_config,
                                     maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    try:
        before = next(channel for channel in application.llm_core_runtime.config_store.load_channels().channels
                      if channel.channel_id == "gpt_sovits_minimal")
        application._select_imported_sovits_voice("voice-native-contract", "gpt_sovits_minimal")
        after = next(channel for channel in application.llm_core_runtime.config_store.load_channels().channels
                     if channel.channel_id == "gpt_sovits_minimal")
        assert after.options == {**before.options, "voice": "voice-native-contract"}
        expected = before.model_dump()
        expected["options"] = after.options
        assert after.model_dump() == expected
        with pytest.raises(importer.LocalModelManagementError):
            application._select_imported_sovits_voice("voice-native-contract", "local_tts")
    finally:
        application.stop()


def test_native_route_has_no_converter_or_runtime_bundle_hook_and_keeps_standalone_helpers():
    root = Path(__file__).resolve().parents[2]
    spec = (root / "tools/sidecar/beichen-sidecar.spec").read_text(encoding="utf-8")
    build = (root / "tools/sidecar/build-beichen-sidecar.ps1").read_text(encoding="utf-8")
    assert '"core/beichen_hub/sovits_importer_worker.py"' in spec
    assert '"core/llm_core/local_deploy/sovits_native_weights.py"' in spec
    assert "SovitsConverterSourceRoot" not in build and "SovitsRuntimeSourceRoot" not in build
    assert "stage-windows-sovits-runtime" not in build and "stage-windows-sovits-converter" not in build
    for relative in ("core/llm_core/local_deploy/sovits_prepare_worker.py",
                     "tools/release/stage-windows-sovits-converter.ps1"):
        assert not (root / relative).exists()


def test_sovits_b17_review_matches_native_production_contract():
    from core.beichen_hub.sequence_protocol.guidance_materials.beichen import MATERIALS
    root = Path(__file__).resolve().parents[2]
    review = (root / "nascabos-research-20261003/guide-consolidation-20261009/drafts/02-BEICHEN-GUIDE.md").read_text(encoding="utf-8")
    nodes = [instruction for node_id, sections, title, instruction in MATERIALS if "B-17" in sections]
    assert len(nodes) == 1
    production = nodes[0].strip()
    reviewed = review[review.index("### B-17"):review.index("### B-18")].strip()
    assert production == reviewed
    assert "GPT.ckpt" in production and "SoVITS.pth" in production
    assert "INT8" not in production and "INT4" not in production
    assert "推理环境" in production and "转换" in production
