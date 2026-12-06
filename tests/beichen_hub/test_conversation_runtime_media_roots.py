"""Directory read policy only; native admission still owns individual refs."""
import json
from pathlib import Path

import pytest

from core.llm_core.artifacts import ArtifactError, ArtifactManager
from core.llm_core.contracts import MediaSettings
from core.beichen_hub.multimedia_toolkit.cache import MATERIAL_CACHE_PATH
from core.beichen_hub.sidecar_application import _configure_llm_runtime, _validate_conversation_attachments


def configure(tmp_path):
    person = tmp_path / ("1" * 64)
    config = person / "config/llm_core"
    config.mkdir(parents=True)
    (config / "runtime.json").write_text(json.dumps({"media": {"allowed_local_roots": [str(tmp_path)]}}), encoding="utf-8")
    (config / "debug.json").write_text('{"jsonl_path": null}', encoding="utf-8")
    _configure_llm_runtime(config, person)
    value = json.loads((config / "runtime.json").read_text(encoding="utf-8"))
    return person, config, ArtifactManager(MediaSettings.model_validate(value["media"]))


@pytest.mark.parametrize("name", ["conversation-receive-cache", "submitted-media"])
def test_only_current_person_exact_native_cache_directories_are_readable(tmp_path, name):
    person, _, manager = configure(tmp_path)
    owned = person / name / "image.png"
    owned.parent.mkdir()
    owned.write_bytes(b"synthetic pixels owned by native admission")
    assert manager.validate_local_path(str(owned)) == owned.resolve()
    for forbidden in [tmp_path / ("2" * 64) / name / "image.png", person / f"{name}-forged" / "image.png",
                      person / "private.png"]:
        forbidden.parent.mkdir(parents=True, exist_ok=True)
        forbidden.write_bytes(b"not granted")
        with pytest.raises(ArtifactError, match="outside allowed roots"):
            manager.validate_local_path(str(forbidden))
    assert manager.allowed_roots == [person / "uploads", person / "artifacts", person / "favorites",
                                     person / "conversation-receive-cache", person / "submitted-media",
                                     person / MATERIAL_CACHE_PATH]


def test_only_this_users_exact_multimedia_cache_is_a_model_media_root(tmp_path):
    person, _, manager = configure(tmp_path)
    owned = person / MATERIAL_CACHE_PATH / "media_fixture" / "frame.png"
    owned.parent.mkdir(parents=True)
    owned.write_bytes(b"frame evidence")
    assert manager.validate_local_path(str(owned)) == owned.resolve()
    for forbidden in [tmp_path / ("2" * 64) / MATERIAL_CACHE_PATH / "image.png",
                      person / MATERIAL_CACHE_PATH.parent / "unrelated.png"]:
        forbidden.parent.mkdir(parents=True, exist_ok=True)
        forbidden.write_bytes(b"not granted")
        with pytest.raises(ArtifactError, match="outside allowed roots"):
            manager.validate_local_path(str(forbidden))


@pytest.mark.parametrize("component_count", [1, 2, 3])
def test_multimedia_media_root_refuses_redirects_or_files_at_each_level(tmp_path, monkeypatch, component_count):
    person, config, _ = configure(tmp_path)
    expected = person.joinpath(*MATERIAL_CACHE_PATH.parts[:component_count])
    expected.parent.mkdir(parents=True, exist_ok=True)
    expected.write_text("not a directory", encoding="utf-8")
    before = (config / "runtime.json").read_bytes()
    with pytest.raises(ValueError, match="beichen.multimedia_cache_root_invalid"):
        _configure_llm_runtime(config, person)
    assert (config / "runtime.json").read_bytes() == before
    expected.unlink()
    resolve = Path.resolve

    def redirected(path, *args, **kwargs):
        return tmp_path / ("2" * 64) if path == expected else resolve(path, *args, **kwargs)

    monkeypatch.setattr(Path, "resolve", redirected)
    with pytest.raises(ValueError, match="beichen.multimedia_cache_root_invalid"):
        _configure_llm_runtime(config, person)
    assert (config / "runtime.json").read_bytes() == before


def test_new_cache_roots_do_not_make_a_forged_cross_person_native_attachment_acceptable(tmp_path):
    person, _, _ = configure(tmp_path)
    foreign = tmp_path / ("2" * 64) / "submitted-media" / "image.png"
    foreign.parent.mkdir(parents=True)
    foreign.write_bytes(b"foreign")
    attachment = {"attachment_id": "att_" + "a" * 32, "transfer_id": "b" * 32, "display_name": "image.png",
        "media_kind": "image", "mime_type": "image/png", "size_bytes": 7, "temporary": True, "local_path": str(foreign)}
    with pytest.raises(ValueError, match="beichen.attachment_unavailable"):
        _validate_conversation_attachments([attachment], allowed_root=person)


@pytest.mark.parametrize("name", ["conversation-receive-cache", "submitted-media"])
def test_a_new_cache_root_cannot_be_a_file_or_resolve_to_another_person(tmp_path, monkeypatch, name):
    person, config, _ = configure(tmp_path)
    expected = person / name
    expected.write_text("not a directory", encoding="utf-8")
    before = (config / "runtime.json").read_bytes()
    with pytest.raises(ValueError, match="beichen.conversation_cache_root_invalid"):
        _configure_llm_runtime(config, person)
    assert (config / "runtime.json").read_bytes() == before
    expected.unlink()
    resolve = Path.resolve
    def redirected(path, *args, **kwargs):
        return tmp_path / ("2" * 64) / name if path == expected else resolve(path, *args, **kwargs)
    monkeypatch.setattr(Path, "resolve", redirected)
    with pytest.raises(ValueError, match="beichen.conversation_cache_root_invalid"):
        _configure_llm_runtime(config, person)
    assert (config / "runtime.json").read_bytes() == before
