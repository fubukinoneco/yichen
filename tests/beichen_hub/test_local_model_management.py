from __future__ import annotations

import base64
import io
import json
from pathlib import Path, PureWindowsPath
from types import SimpleNamespace
from urllib.error import HTTPError
import wave

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub import local_model_management as management
from core.llm_core.local_deploy.sovits_contract import ChannelOptions, SovitsPaths, contained_file
from core.llm_core.local_deploy.speech import _speaker_id
from tests.beichen_hub.test_native_frontend import TEST_ACCESS_TOKEN, request_json


def _wave() -> bytes:
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as writer:
        writer.setnchannels(1)
        writer.setsampwidth(2)
        writer.setframerate(16000)
        writer.writeframes(b"\0\0" * 160)
    return buffer.getvalue()


def _paths(tmp_path: Path) -> SovitsPaths:
    root = tmp_path / "data"
    root.mkdir(parents=True)
    paths = SovitsPaths(root, tmp_path / "resources")
    paths.data_directory("models", create=True)
    return paths


def _package(paths: SovitsPaths, *, directory: str = "own-voice", voice_id: str = "own-voice") -> Path:
    paths.data_directory("models", create=True)
    package = paths.model_root / directory
    package.mkdir()
    (package / "GPT.ckpt").write_bytes(b"synthetic metadata-only native checkpoint fixture")
    (package / "SoVITS.pth").write_bytes(b"synthetic metadata-only native weight fixture")
    (package / "reference.wav").write_bytes(_wave())
    (package / "voice.json").write_text(json.dumps({
        "schema_version": 2, "backend": "minimal_native", "voice_id": voice_id, "model_version": "v2ProPlus",
        "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"},
        "reference": {"audio": "reference.wav", "text": "Synthetic reference", "language": "en"},
    }), encoding="utf-8")
    return package


def _upload(**changes):
    return {"voice_id": "own-voice", "file_name": "reference.wav",
            "content_base64": base64.b64encode(_wave()).decode("ascii"), **changes}


def _vits_channel():
    return {"channel_id": "local_tts", "provider_id": "local", "adapter": "local_speech", "channel_role": "tts",
            "models": [{"model_id": "vits_aishell3_zh_int8", "operations": ["text_to_speech"]}]}


@pytest.mark.parametrize(("source", "expected"), [
    (r"\\?\I:\candidate\data\models", r"I:\candidate\data\models"),
    (r"\\?\UNC\server\share\models", r"\\server\share\models"),
    (r"I:\candidate\data\models", r"I:\candidate\data\models"),
])
def test_windows_model_shell_path_preserves_directory_and_removes_only_verbatim_prefix(source, expected):
    assert management.windows_shell_directory(source) == expected


@pytest.mark.parametrize("source", [
    r"\\?\GLOBALROOT\Device\HarddiskVolume1\models", r"\\.\C:\models", r"\??\C:\models",
    r"relative\models", r"\\?\C:models", "C:\\models\0private", "",
])
def test_windows_model_shell_path_rejects_non_directory_namespaces(source):
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.windows_shell_directory(source)
    assert failure.value.code == "model.directory_path_invalid"


def test_sovits_directory_opener_uses_shell_path_and_has_actionable_failure(monkeypatch):
    calls = []
    paths = SimpleNamespace(data_directory=lambda kind, create: PureWindowsPath(r"\\?\I:\isolated\data\models"))
    monkeypatch.setattr(management.sys, "platform", "win32")
    monkeypatch.setattr(management.os, "startfile", calls.append, raising=False)
    assert management.open_sovits_model_directory(paths) == {"opened": True}
    assert calls == [r"I:\isolated\data\models"]
    def fail(path):
        raise OSError("not disclosed")
    monkeypatch.setattr(management.os, "startfile", fail)
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.open_sovits_model_directory(paths)
    assert failure.value.code == "model.directory_open_failed"
    assert "not disclosed" not in str(failure.value)


def test_vits_catalog_pages_the_actual_speaker_id_domain_without_inference_or_invented_categories():
    channel = _vits_channel()
    pages = [management.vits_speaker_page(channel, page=index, page_size=20) for index in range(1, 10)]
    voices = [voice for page in pages for voice in page["voices"]]
    assert [voice["speaker_id"] for voice in voices] == list(range(174))
    assert all(_speaker_id(voice["voice_id"]) == voice["speaker_id"] for voice in voices)
    assert all(page["categories"] == [] and page["total"] == 174 for page in pages)
    with pytest.raises(ValueError):
        _speaker_id("speaker-174")
    assert management.vits_speaker_page(channel, page=99, page_size=20)["page"] == 9
    with pytest.raises(management.LocalModelManagementError):
        management.vits_speaker_page({**channel, "provider_id": "external"}, page=1, page_size=20)
    for page, size in [(0, 20), (1, 100), (True, 20)]:
        with pytest.raises(management.LocalModelManagementError):
            management.vits_speaker_page(channel, page=page, page_size=size)


def test_reference_import_persists_unique_relative_files_and_never_changes_embedded_reference(tmp_path):
    paths = _paths(tmp_path)
    package = _package(paths)
    manifest = (package / "voice.json").read_bytes()
    original = (package / "reference.wav").read_bytes()
    first, second = [management.import_sovits_reference(paths, _upload()) for _ in range(2)]
    assert first["audio"] != second["audio"]
    for result in (first, second):
        assert result["audio"].startswith("references/reference-")
        assert contained_file(paths.reference_root("own-voice"), Path(result["audio"]).name).read_bytes() == _wave()
        assert result["size_bytes"] == len(_wave())
        assert not Path(result["audio"]).is_absolute()
        assert str(tmp_path) not in json.dumps(result)
    assert (package / "voice.json").read_bytes() == manifest
    assert (package / "reference.wav").read_bytes() == original
    options = ChannelOptions.model_validate({"voice": "own-voice", "references": {
        "own-voice": {"audio": first["audio"], "text": "Synthetic reference", "language": "en"},
    }})
    assert options.references["own-voice"].audio == first["audio"]
    assert not list(paths.reference_root("own-voice").glob(".reference-*.tmp"))


@pytest.mark.parametrize("changes", [
    {"file_name": "../reference.wav"}, {"file_name": "reference.mp3"}, {"host_path": "C:/private/reference.wav"},
    {"voice_id": "../other"}, {"content_base64": "?"},
    {"content_base64": base64.b64encode(b"not audio").decode()},
    {"content_base64": base64.b64encode(_wave()[:-2]).decode()},
])
def test_invalid_reference_import_never_creates_artifact_or_directory(tmp_path, changes):
    paths = _paths(tmp_path)
    package = _package(paths)
    with pytest.raises(management.LocalModelManagementError):
        management.import_sovits_reference(paths, _upload(**changes))
    assert not paths.reference_root("own-voice").exists()


def test_reference_size_is_bounded_before_base64_decode(tmp_path, monkeypatch):
    paths = _paths(tmp_path)
    package = _package(paths)
    def forbidden_decode(*args, **kwargs):
        raise AssertionError("oversized input must not reach the decoder")
    monkeypatch.setattr(management.base64, "b64decode", forbidden_decode)
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.import_sovits_reference(paths, _upload(content_base64="A" * (4 * ((management.MAX_REFERENCE_BYTES + 2) // 3) + 1)))
    assert failure.value.code == "model.reference_size_invalid"
    assert not paths.reference_root("own-voice").exists()


def test_duplicate_voice_or_link_reference_directory_cannot_receive_import(tmp_path, monkeypatch):
    paths = _paths(tmp_path)
    package = _package(paths)
    _package(paths, directory="duplicate")
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.import_sovits_reference(paths, _upload())
    assert failure.value.code == "model.voice_duplicate"
    assert not paths.reference_root("own-voice").exists()
    single = _paths(tmp_path / "single")
    package = _package(single)
    references = single.reference_root("own-voice", create=True)
    real = management._is_link
    monkeypatch.setattr(management, "_is_link", lambda path: path == references or real(path))
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.import_sovits_reference(single, _upload())
    assert failure.value.code == "model.reference_directory_invalid"
    assert list(references.iterdir()) == []


def test_reference_atomic_publication_refuses_existing_target_and_cleans_own_temporary(tmp_path, monkeypatch):
    paths = _paths(tmp_path)
    package = _package(paths)
    references = paths.reference_root("own-voice", create=True)
    fixed = "1" * 32
    target = references / f"reference-{fixed}.wav"
    target.write_bytes(b"existing reference")
    monkeypatch.setattr(management, "uuid4", lambda: SimpleNamespace(hex=fixed))
    with pytest.raises(management.LocalModelManagementError) as failure:
        management.import_sovits_reference(paths, _upload())
    assert failure.value.code == "model.reference_save_failed"
    assert target.read_bytes() == b"existing reference"
    assert list(references.iterdir()) == [target]


def test_model_endpoints_use_existing_local_auth_and_persist_no_host_paths(tmp_path, monkeypatch):
    application = BeichenApplication(project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    frontend = application.create_native_frontend(port=0, access_token=TEST_ACCESS_TOKEN)
    package = _package(application.sovits_paths)
    # The frontend imports this function at module load, so patch its actual consumer.
    monkeypatch.setattr("core.beichen_hub.native_frontend.open_sovits_model_directory", lambda paths: {"opened": True})
    frontend.start()
    try:
        prefix = frontend.url
        _, page = request_json(prefix + "/api/llm/local-speech/voices?channel_id=local_tts&model_id=vits_aishell3_zh_int8&page=9&page_size=20")
        assert page["voices"][0]["voice_id"] == "speaker-160" and len(page["voices"]) == 14
        _, imported = request_json(prefix + "/api/llm/sovits/references/import", method="POST", payload=_upload())
        references = application.sovits_paths.reference_root("own-voice")
        assert contained_file(references, Path(imported["audio"]).name).read_bytes() == _wave()
        before = list(references.iterdir())
        for headers in [{"X-Yichen-Embed-Token": "wrong"}, {"Forwarded": "for=remote"}, {"Origin": "https://foreign.invalid"}]:
            with pytest.raises(HTTPError) as denied:
                request_json(prefix + "/api/llm/sovits/references/import", method="POST", payload=_upload(), headers=headers)
            assert denied.value.code in {401, 403}
        assert list(references.iterdir()) == before
        with pytest.raises(HTTPError) as denied:
            request_json(prefix + "/api/llm/local-speech/voices?channel_id=local_tts&model_id=vits_aishell3_zh_int8", headers={"X-Forwarded-For": "remote"})
        assert denied.value.code == 403
        with pytest.raises(HTTPError) as failed:
            request_json(prefix + "/api/llm/sovits/open-model-directory", method="POST", payload={"path": "C:/private"})
        assert json.loads(failed.value.read())["error"] == "model.directory_request_invalid"
    finally:
        frontend.stop()
        application.stop()
