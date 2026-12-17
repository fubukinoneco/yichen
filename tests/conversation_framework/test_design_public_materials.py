from base64 import b64decode
from contextlib import closing
from dataclasses import replace
from io import BytesIO
from types import SimpleNamespace
import sqlite3

from PIL import Image
import pytest

from core.conversation_framework import FrameworkError, design_materials as materials
from core.conversation_framework.design_documents import DESIGN_REFS
from tests.conversation_framework.test_design_documents import _create, _target, _view
from tests.conversation_framework.test_design_materials import _Picker, _list, _read, _sample, _select
from tests.conversation_framework.test_design_sessions import _session_create
from tests.fixtures.rel022_conversation_sources import READ, opened, scope, sha, uid
from tests.yichen_llm_workbench.test_conversation_framework import MODEL, start


def _png(color="red"):
    wire = BytesIO()
    Image.new("RGB", (3, 2), color).save(wire, format="PNG")
    return wire.getvalue()


def _media(url="https://static.example.com/chart.png", *, color="red"):
    from core.web_search.public_media import PublicMedia

    return PublicMedia(url=url, mime_type="image/png", name="diagram.png", content=_png(color))


def _turn(lane, entry):
    host = lane.host
    host._model_options = lambda: (MODEL,)
    host._tool_options = lambda: tuple(DESIGN_REFS)
    target = scope(entry["session"])
    with host.invocation(lane.wire(READ, target)):
        binding = host.issue_binding(**target)
        result = start(binding)
    keys = {name: result[name] for name in ("turn_id", "turn_epoch")}

    def import_material(media, *, current=lambda: True, **turn_override):
        return host._design_documents.import_public_material(binding, media, current=current, **{**keys, **turn_override})

    def inspect():
        return host._execute_design_tool(binding, "inspect", {}, operation_id=uid(), fresh=lambda: True, **keys)["materials"]

    return import_material, inspect


def test_legacy_video_stays_readable_and_public_materials_share_exact_design(tmp_path, monkeypatch):
    old_video = tmp_path / "old-selected.mp4"
    old_video.write_bytes(_sample())
    gateway = _Picker(tmp_path, old_video)
    with opened(tmp_path, gateway=gateway) as lane:
        original = _create(lane)
        local = _select(lane, original)["material"]
        assert local["mime_type"] == "video/mp4" and "source_url" not in local
        store = lane.host._design_documents._store
        with closing(sqlite3.connect(store.path)) as db:
            assert len(db.execute("PRAGMA table_info(design_materials)").fetchall()) == 8
            old_row = db.execute("SELECT * FROM design_materials").fetchone()
    before = store.path.read_bytes()
    with opened(tmp_path, gateway=gateway) as lane:
        assert _list(lane, original) == [local]
        assert b64decode(_read(lane, original, local["ref"])["bytes_base64"]) == _sample()
        assert store.path.read_bytes() == before

        sibling = _session_create(lane, original)
        authorise, inspect = _turn(lane, sibling)
        material = _media()
        acquired = authorise(material)
        assert {name: acquired[name] for name in ("mime_type", "source_url", "size_bytes")} == {
            "mime_type": "image/png", "source_url": material.url, "size_bytes": len(material.content),
        }
        assert inspect() == _list(lane, sibling) == _list(lane, original) == [local, acquired]
        assert _view(lane, original)["file"] is None
        with monkeypatch.context() as limit:
            limit.setattr(materials, "MATERIAL_COUNT", 2)
            assert authorise(replace(material, name="renamed.png")) == acquired
            with pytest.raises(FrameworkError, match="design_material_limit"):
                authorise(_media(color="blue"))

        same_source_new_bytes = authorise(_media(color="blue"))
        same_bytes_new_source = authorise(_media("https://static.example.com/other.png"))
        assert len({row["ref"] for row in (same_source_new_bytes, same_bytes_new_source, acquired)}) == 3
        another = _create(lane, "Different design")
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _read(lane, another, acquired["ref"])
        retained = _read(lane, original, acquired["ref"])
        assert {key: retained[key] for key in acquired} == acquired
        assert retained["sha256"] == sha(material.content)
        assert b64decode(retained["bytes_base64"]) == material.content
        with closing(sqlite3.connect(store.path)) as db:
            upgraded = db.execute("SELECT * FROM design_materials WHERE ref=?", (local["ref"],)).fetchone()
            assert upgraded == (*old_row, "video/mp4", None)
            assert db.execute("PRAGMA application_id").fetchone() == (0x59434444,)
            assert db.execute("PRAGMA user_version").fetchone() == (1,)
    with opened(tmp_path) as lane:
        assert _list(lane, original) == [local, acquired, same_source_new_bytes, same_bytes_new_source]
        assert _list(lane, sibling) == _list(lane, original)
        assert old_video.read_bytes() == _sample()


def test_public_video_keeps_chunk_receipts_and_long_source_out_of_model_inspect(tmp_path):
    from core.web_search.public_media import PublicMedia

    data = _sample(materials.VIDEO_CHUNK + 37)
    source = "https://static.example.com/" + "a" * 600 + ".mp4"
    media = PublicMedia(url=source, mime_type="video/mp4", name="approved-video.mp4", content=data)
    with opened(tmp_path) as lane:
        entry = _create(lane)
        authorise, inspect = _turn(lane, entry)
        receipt = authorise(media)
        assert receipt["source_url"] == source
        assert inspect() == [{key: receipt[key] for key in receipt if key != "source_url"}]
        assert _list(lane, entry) == [receipt]
        first = _read(lane, entry, receipt["ref"])
        final = _read(lane, entry, receipt["ref"], materials.VIDEO_CHUNK)
        assert first["source_url"] == final["source_url"] == source
        assert first["sha256"] == final["sha256"] == sha(data)
        assert b64decode(first["bytes_base64"]) + b64decode(final["bytes_base64"]) == data


def test_public_material_requires_live_design_turn_and_rolls_back_retracted_write(tmp_path):
    with opened(tmp_path) as lane:
        entry = _create(lane)
        authorise, inspect = _turn(lane, entry)
        material = _media()
        with pytest.raises(FrameworkError, match="design_denied"):
            authorise(material, turn_epoch=uid())
        with pytest.raises(FrameworkError, match="design_denied"):
            authorise(material, turn_id=uid())
        with pytest.raises(FrameworkError, match="design_denied"):
            authorise(material, current=lambda: False)
        counterfeit = SimpleNamespace(url=material.url, name=material.name, content=material.content, mime_type=material.mime_type)
        for invalid in ("C:/owner/private.png", counterfeit, replace(material, content=b"invalid signature"),
                        replace(material, url=material.url + "?private=token"), replace(material, url="https://127.0.0.1/chart.png"),
                        replace(material, name="../x.png"), replace(material, mime_type="image/svg+xml")):
            with pytest.raises(FrameworkError, match="design_material_invalid"):
                authorise(invalid)
        assert not lane.host._design_documents._store.path.exists()
        ordinary = {"session": lane.cf("session.create", project_id=None, mutation_id=uid(), title="Ordinary")["session"]}
        ordinary_authorise, _ = _turn(lane, ordinary)
        with pytest.raises(FrameworkError, match="design_denied"):
            ordinary_authorise(material)
        readiness = iter((True, False))
        with pytest.raises(FrameworkError, match="design_denied"):
            authorise(material, current=lambda: next(readiness))
        assert inspect() == _list(lane, entry) == []
        with closing(sqlite3.connect(lane.host._design_documents._store.path)) as db:
            assert db.execute("SELECT name FROM sqlite_master WHERE name='design_materials'").fetchone() is None
        assert authorise(material)["ref"]


def test_public_material_dedupe_never_reuses_a_corrupt_snapshot(tmp_path):
    with opened(tmp_path) as lane:
        entry = _create(lane)
        authorise, _ = _turn(lane, entry)
        material = _media()
        receipt = authorise(material)
        with closing(sqlite3.connect(lane.host._design_documents._store.path)) as db, db:
            db.execute("UPDATE design_materials SET content=zeroblob(length(content)) WHERE ref=?", (receipt["ref"],))
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            authorise(material)
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _read(lane, entry, receipt["ref"])
        assert lane.call(materials.MATERIAL_REMOVE, {**_target(entry), "ref": receipt["ref"]})["removed"] is True
        assert _list(lane, entry) == []
