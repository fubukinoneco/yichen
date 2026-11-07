from __future__ import annotations

import errno
import json
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenApplication
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.sidecar_application import _speech_output_error_text
from core.beichen_hub.sovits_importer import CHUNK_BYTES, MAX_REFERENCE_BYTES, MAX_WEIGHT_BYTES, SovitsVoiceImporter
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelsConfig
from core.llm_core.local_deploy.sovits_contract import SovitsPaths, resolve_package, scan_voices
from core.llm_core.remote_call.base import ProviderError
from tests.beichen_hub.test_local_model_management import _package, _paths
from tests.test_sovits_channel import adapter, channel, make_shared, request


ROOT = Path(__file__).resolve().parents[2]
TOKEN = "a" * 64


@pytest.fixture
def upload_frontend(tmp_path, monkeypatch):
    paths = _paths(tmp_path)
    importer = SovitsVoiceImporter(paths, activate_voice=lambda *_: pytest.fail("upload must not select a voice"))
    # Only environment discovery is a fixture; HTTP parsing and every upload write are production code.
    monkeypatch.setattr(importer, "capabilities", lambda: {
        "native_pair": {"available": True}, "chunk_bytes": CHUNK_BYTES,
        "max_weight_bytes": MAX_WEIGHT_BYTES, "max_reference_bytes": MAX_REFERENCE_BYTES,
    })
    application = SimpleNamespace(project_root=tmp_path, sovits_importer=importer,
                                  sovits_dependency_settings=SimpleNamespace(read=lambda: None),
                                  available_model_routes=lambda: [], activate_model_routes=lambda _: False,
                                  model_role_settings=None)
    frontend = NativePseudoFrontend(application, port=0, access_token=TOKEN)
    frontend.start()
    try:
        yield frontend, importer
    finally:
        frontend.stop()
        importer.stop()


def _node(frontend, body):
    source = """
import assert from 'node:assert/strict';
import { jsonRequest } from './tools/verify/internal-release-owner-readback.mjs';
const journal = [], base = process.argv[1];
const api = (path, body) => jsonRequest(new URL(path, base), {
  method: body === undefined ? 'GET' : 'POST', headers: { 'X-Yichen-Embed-Token': 'a'.repeat(64) }, body, journal,
});
const begin = () => api('/api/llm/sovits/imports', { kind: 'native_pair', files: [
  { slot: 'gpt', file_name: 'synthetic.ckpt', size_bytes: 149 },
  { slot: 'sovits', file_name: 'synthetic.pth', size_bytes: 135 },
] });
const chunk = (task, slot, offset) => api('/api/llm/sovits/imports/chunk', {
  task_id: task.task_id, slot, offset, content_base64: 'eA==',
});
""" + body
    result = subprocess.run([shutil.which("node"), "--input-type=module", "-e", source, frontend.url],
                            cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=30,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def test_real_http_284th_tiny_chunk_is_accepted_and_out_of_order_is_a_known_rejection(upload_frontend):
    frontend, importer = upload_frontend
    result = _node(frontend, """
const task = await begin();
for (let index = 0; index < 284; index++) await chunk(task, index < 149 ? 'gpt' : 'sovits', index < 149 ? index : index - 149);
assert.equal(journal.length, 285);
assert.equal(journal.at(-1).http_status, 200); assert.equal(journal.at(-1).outcome, 'succeeded');
await assert.rejects(chunk(task, 'sovits', 134), error => {
  assert.equal(error.httpObservation.outcome, 'rejected'); assert.equal(error.httpObservation.http_status, 400);
  assert.equal(error.httpObservation.code, 'model.upload_offset_invalid'); return true;
});
const status = await api('/api/llm/sovits/imports');
assert.equal(status.tasks[0].state, 'uploading');
assert.deepEqual(status.tasks[0].files.map(row => row.received_bytes), [149, 135]);
await api('/api/llm/sovits/imports/cancel', { task_id: task.task_id });
console.log(JSON.stringify({ tiny_chunks_accepted: 284, synthetic_weight_bytes: 284,
  last_chunk_http_status: 200, duplicate_offset_http_status: 400, complete_calls: 0, syntheses: 0 }));
""")
    assert result["tiny_chunks_accepted"] == 284
    assert result["duplicate_offset_http_status"] == 400
    assert importer.status()["tasks"][0]["state"] == "cancelled"
    assert not list(importer.paths.model_root.iterdir())


def test_real_http_storage_error_is_500_and_received_bytes_do_not_advance(upload_frontend, monkeypatch):
    frontend, importer = upload_frontend
    original_open = Path.open

    def failed_open(path, *args, **kwargs):
        if path.name == "SoVITS.pth" and args and args[0] == "xb":
            raise OSError(errno.EIO, "not-retained-storage-error")
        return original_open(path, *args, **kwargs)

    monkeypatch.setattr(Path, "open", failed_open)
    result = _node(frontend, """
const task = await begin();
await assert.rejects(chunk(task, 'sovits', 0), error => {
  assert.equal(error.message, 'owner_readback.request_rejected');
  assert.equal(error.httpObservation.http_status, 500); assert.equal(error.httpObservation.code, 'internal_error'); return true;
});
const status = await api('/api/llm/sovits/imports');
assert.deepEqual(status.tasks[0].files.map(row => row.received_bytes), [0, 0]);
assert.equal(journal.filter(row => row.path.endsWith('/chunk')).length, 1);
assert.ok(!JSON.stringify(journal).includes('not-retained'));
await api('/api/llm/sovits/imports/cancel', { task_id: task.task_id });
console.log(JSON.stringify({ upload_calls: 1, http_status: 500, outcome: 'rejected', received_bytes: 0 }));
""")
    assert result == {"upload_calls": 1, "http_status": 500, "outcome": "rejected", "received_bytes": 0}
    assert importer.status()["tasks"][0]["state"] == "cancelled"


def test_selection_persistence_and_resource_slot_change_keep_local_pair_and_reference(tmp_path):
    paths = _paths(tmp_path)
    package = _package(paths)
    make_shared(paths.shared_root)
    references = {"own-voice": {"audio": "reference.wav", "text": "Synthetic reference", "language": "en"}}
    native = channel(voice="official-base", mode="cpu_fp32", references=references, speed=1.25)
    other = native.model_copy(update={"channel_id": "unrelated_tts", "options": {"voice": "unrelated"}})
    store = ConfigStore(tmp_path / "configuration")
    store.replace_channels(ChannelsConfig(channels=[native, other]))
    application = BeichenApplication.__new__(BeichenApplication)
    application.llm_core_runtime = SimpleNamespace(config_store=store)
    application._reload_llm_core_or_rollback = lambda previous: {"fixture": "no runtime started"}
    application.llm_channel_management_payload = lambda: {}
    removed = []
    application._clear_removed_llm_route_references = removed.append
    application._select_imported_sovits_voice("own-voice", native.channel_id)
    selected = store.load_channels().channels[0]
    assert selected.model_dump() == native.model_copy(update={"options": {**native.options, "voice": "own-voice"}}).model_dump()
    assert store.load_channels().channels[1] == other
    assert removed == [set()]
    reopened = ConfigStore(store.config_dir).load_channels().channels[0]
    assert reopened == selected
    new_slot_paths = SovitsPaths(paths.data_root, tmp_path / "next-resource-slot")
    make_shared(new_slot_paths.shared_root)
    assert scan_voices(new_slot_paths) == scan_voices(paths)
    before = resolve_package(paths, reopened.options["voice"], "cpu_fp32", references["own-voice"])
    after = resolve_package(new_slot_paths, reopened.options["voice"], "cpu_fp32", references["own-voice"])
    for name in ("voice", "directory", "gpt", "sovits", "reference_audio", "reference_text", "reference_language"):
        assert before[name] == after[name]
    assert before["directory"] == str(package)
    assert before["shared_root"] != after["shared_root"]


@pytest.mark.parametrize("missing", ["manifest_reference", "reference_audio", "override_audio", "override_text"])
def test_missing_reference_is_actionable_before_any_worker_or_audio(tmp_path, monkeypatch, missing):
    options = {}
    if missing.startswith("override"):
        options["references"] = {"official-base": {"audio": "missing.wav" if missing == "override_audio" else "reference.wav",
                                                  "text": "   " if missing == "override_text" else "Synthetic", "language": "en"}}
    instance, workers = adapter(tmp_path, monkeypatch, **options)
    directory = instance.paths.model_root / "official"
    if missing == "manifest_reference":
        path = directory / "voice.json"
        manifest = json.loads(path.read_text(encoding="utf-8"))
        del manifest["reference"]
        path.write_text(json.dumps(manifest), encoding="utf-8")
    elif missing == "reference_audio":
        (directory / "reference.wav").unlink()
    try:
        with pytest.raises(ProviderError) as failure:
            instance.execute(request())
        assert failure.value.error.code == "SOVITS-REFERENCE-MISSING"
        assert "参考音频及对应文本" in _speech_output_error_text(failure.value.error.code)
        assert workers == []
        assert not list(instance.artifacts.artifact_dir.glob("*.wav"))
    finally:
        instance.close()
