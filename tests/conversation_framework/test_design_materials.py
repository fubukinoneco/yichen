from base64 import b64decode
from contextlib import closing
import json
import sqlite3

import pytest

from core.conversation_framework import FrameworkError, design_materials as materials
from core.conversation_framework.attachments import AttachmentError
from core.yichen_llm_workbench.sidecar_protocol import SIDECAR_MAX_HOST_PAYLOAD_BYTES, SidecarHostGatewayError
from tests.conversation_framework.test_design_documents import _create, _new, _target, _turn, _view
from tests.fixtures.rel022_conversation_sources import Gateway, IDENTITY, opened, scope, sha, uid


class _Picker(Gateway):
    def __init__(self, root, path=None):
        super().__init__(root)
        self.path = path
        self.current = True
        self.error = None
        self.picks = 0

    def request(self, **request):
        envelope = request["payload"]
        action = envelope["action"]
        if action == materials.PICK_VIDEO:
            assert request["parent_request_id"] == "conversation-attachment-picker"
            assert request["operation"] == "conversation.framework.native"
            assert envelope == {**IDENTITY, "action": materials.PICK_VIDEO, "payload": {}}
            self.picks += 1
            if self.error is not None:
                raise SidecarHostGatewayError(self.error)
            return {"path": None if self.path is None else str(self.path)}
        if action == materials.CHECK_PICKER_OWNER:
            assert request["parent_request_id"] == "conversation-framework-native"
            assert envelope == {**IDENTITY, "action": materials.CHECK_PICKER_OWNER, "payload": {}}
            return {"current": self.current}
        return super().request(**request)


def _sample(size=64):
    # A synthetic MP4 signature and box bytes exercise storage, not codecs.
    ftyp = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isommp41"
    remaining = size - len(ftyp)
    return ftyp + remaining.to_bytes(4, "big") + b"free" + b"D" * (remaining - 8)


def _select(lane, entry):
    return lane.call(materials.MATERIAL_SELECT, _target(entry))


def _list(lane, entry):
    return lane.call(materials.MATERIAL_LIST, _target(entry))["materials"]


def _read(lane, entry, ref, offset=0):
    return lane.call(materials.MATERIAL_READ, {**_target(entry), "ref": ref, "offset": offset})


def test_native_design_material_roundtrip_cold_revocation_and_model_metadata(tmp_path):
    parent = tmp_path / "native-choice"
    parent.mkdir()
    source = parent / "lesson.mp4"
    original = _sample(materials.VIDEO_CHUNK + 37)
    source.write_bytes(original)
    gateway = _Picker(tmp_path)
    with opened(tmp_path, gateway=gateway) as lane:
        entry = _create(lane)
        store = lane.host._design_documents._store
        assert _list(lane, entry) == [] and not store.path.exists()
        assert _select(lane, entry) == {"status": "cancelled", "material": None}
        assert not store.path.exists()

        # A preexisting design database without the optional material table is still readable.
        run = _turn(lane, entry)
        _new(run, "Original manuscript")
        prior = _view(lane, entry)
        assert run("inspect", {})["materials"] == []
        with closing(sqlite3.connect(store.path)) as db:
            assert db.execute("SELECT name FROM sqlite_master WHERE name='design_materials'").fetchone() is None

        gateway.path = source
        chosen = _select(lane, entry)
        assert chosen["status"] == "selected" and gateway.picks == 2
        row = chosen["material"]
        ref = row["ref"]
        assert ref.startswith("att_") and len(ref) == 36
        assert row == {"ref": ref, "name": "lesson.mp4", "mime_type": "video/mp4", "size_bytes": len(original)}
        assert _list(lane, entry) == run("inspect", {})["materials"] == [row]
        assert _view(lane, entry) == prior
        with pytest.raises(FrameworkError, match="design_arguments_invalid"):
            run("inspect", {"ref": ref, "read_bytes": True})
        with pytest.raises(FrameworkError, match="design_arguments_invalid"):
            run("read_material", {"ref": ref})
        assert lane.cf("attachment.list", **scope(entry["session"])) == {"attachments": [], "next_cursor": None}
        with pytest.raises(AttachmentError, match="attachment_unavailable"):
            lane.cf("attachment.visual_preview", **scope(entry["session"]), attachment_id=ref[4:], offset=0)

        first = _read(lane, entry, ref)
        assert {**row, "offset": 0, "sha256": sha(original)} == {key: value for key, value in first.items() if key != "bytes_base64"}
        assert b64decode(first["bytes_base64"], validate=True) == original[:materials.VIDEO_CHUNK]
        assert len(json.dumps(first)) < SIDECAR_MAX_HOST_PAYLOAD_BYTES
        assert source.read_bytes() == original
        assert str(parent).encode() not in store.path.read_bytes()

    source.write_bytes(_sample(128))
    with opened(tmp_path) as lane:
        assert _list(lane, entry) == [row]
        second = _read(lane, entry, ref, materials.VIDEO_CHUNK)
        assert second["offset"] == materials.VIDEO_CHUNK and second["sha256"] == sha(original)
        assert b64decode(second["bytes_base64"], validate=True) == original[materials.VIDEO_CHUNK:]
        for offset in (1, materials.VIDEO_CHUNK * 2, True, materials.VIDEO_LIMIT):
            with pytest.raises(FrameworkError, match="request_invalid"):
                _read(lane, entry, ref, offset)
        assert lane.call(materials.MATERIAL_REMOVE, {**_target(entry), "ref": ref}) == {"ref": ref, "removed": True}
        assert _list(lane, entry) == []
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _read(lane, entry, ref)
        assert source.read_bytes() == _sample(128)
    with opened(tmp_path) as lane:
        assert _list(lane, entry) == []


def test_design_materials_require_live_native_owner_and_exact_private_design(tmp_path):
    source = tmp_path / "picker.mp4"
    source.write_bytes(_sample())
    gateway = _Picker(tmp_path, source)
    with opened(tmp_path, gateway=gateway) as lane:
        entry = _create(lane, "Design owner")
        peer = _create(lane, "Another design")
        ordinary = lane.cf("session.create", project_id=None, mutation_id=uid(), title="Ordinary")["session"]
        ref = _select(lane, entry)["material"]["ref"]
        for operation in materials.MATERIAL_OPERATIONS:
            with pytest.raises(FrameworkError, match="native_operation_denied"):
                with lane.host.invocation(lane.wire(operation, _target(entry)), _control_only=True):
                    pytest.fail("Control-only callers must not access private design video")
        with pytest.raises(FrameworkError, match="actor_denied"):
            lane.host.dispatch(materials.MATERIAL_SELECT, _target(entry))
        for forged in ({**_target(entry), "path": str(source)}, {**_target(entry), "url": "https://example.invalid/clip.mp4"}):
            with pytest.raises(FrameworkError, match="request_invalid"):
                lane.call(materials.MATERIAL_SELECT, forged)
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(materials.MATERIAL_SELECT, {**_target(entry), "owner_epoch": _target(entry)["owner_epoch"] + 1})
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(materials.MATERIAL_SELECT, _target({"session": ordinary}))
        assert gateway.picks == 1
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _read(lane, peer, ref)
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            lane.call(materials.MATERIAL_REMOVE, {**_target(peer), "ref": ref})
        assert _turn(lane, peer)("inspect", {})["materials"] == []
        peer_ref = _select(lane, peer)["material"]["ref"]
        assert ref != peer_ref

    for identity in ({**IDENTITY, "subject_id": "foreign-account"}, {**IDENTITY, "workspace_id": "foreign-workspace"}):
        with opened(tmp_path, identity=identity) as lane:
            with pytest.raises(FrameworkError, match="session_denied"):
                _read(lane, entry, ref)

    with opened(tmp_path) as lane:
        row = entry["session"]
        lane.cf("session.delete", **scope(row), mutation_id=uid(), expected_revision=row["revision"],
                expected_owner_epoch=row["owner_epoch"])
        with pytest.raises(FrameworkError, match="session_denied"):
            _read(lane, entry, ref)
        with closing(sqlite3.connect(lane.host._design_documents._store.path)) as db:
            assert db.execute("SELECT ref FROM design_materials").fetchall() == [(peer_ref,)]
        assert _list(lane, peer)[0]["ref"] == peer_ref and source.read_bytes() == _sample()


def test_unconfirmed_picker_invalid_sources_limits_and_damaged_copy_fail_closed(tmp_path, monkeypatch):
    source = tmp_path / "candidate.mp4"
    renamed = tmp_path / "wrong.mov"
    renamed.write_bytes(_sample())
    gateway = _Picker(tmp_path, source)
    with opened(tmp_path, gateway=gateway) as lane:
        entry = _create(lane)
        store = lane.host._design_documents._store
        for code, projected in (("sidecar.host_request_timed_out", "design_material_picker_timed_out"),
                                ("conversation.framework.design_material_picker_busy", "design_material_picker_busy")):
            gateway.error = code
            with pytest.raises(FrameworkError, match=projected):
                _select(lane, entry)
        gateway.error = None

        for path in ("relative.mp4", "https://example.invalid/video.mp4", renamed):
            gateway.path = path
            with pytest.raises(FrameworkError, match="design_material_invalid"):
                _select(lane, entry)
        gateway.path = source
        for invalid in (b"actual nonvideo", _sample().replace(b"mp41", b"avif"), b"\x00\x00\x01\x00" + _sample()[4:]):
            source.write_bytes(invalid)
            with pytest.raises(FrameworkError, match="design_material_invalid"):
                _select(lane, entry)
        with source.open("wb") as out:
            out.write(_sample())
            out.truncate(materials.VIDEO_LIMIT + 1)
        with pytest.raises(FrameworkError, match="design_material_limit"):
            _select(lane, entry)
        assert not store.path.exists()

        with source.open("wb") as out:
            out.write(_sample())
            out.truncate(materials.VIDEO_LIMIT)
        gateway.current = False
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _select(lane, entry)
        assert not store.path.exists()

        gateway.current = True
        ref = _select(lane, entry)["material"]["ref"]
        assert _list(lane, entry)[0]["size_bytes"] == materials.VIDEO_LIMIT
        picks = gateway.picks
        monkeypatch.setattr(materials, "MATERIAL_COUNT", 1)
        with pytest.raises(FrameworkError, match="design_material_limit"):
            _select(lane, entry)
        assert gateway.picks == picks

        # A damaged per-chunk trust record is not replaced by a fresh path read.
        with closing(sqlite3.connect(store.path)) as db, db:
            db.execute("UPDATE design_materials SET chunk_hashes=zeroblob(length(chunk_hashes)) WHERE ref=?", (ref,))
        with pytest.raises(FrameworkError, match="design_material_unavailable"):
            _read(lane, entry, ref)


def test_picker_symlink_does_not_authorize_target(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(_sample())
    link = tmp_path / "selected.mp4"
    try:
        link.symlink_to(source)
    except OSError as error:
        pytest.skip(f"sandbox cannot create a synthetic file link: {error.errno}")
    with opened(tmp_path, gateway=_Picker(tmp_path, link)) as lane:
        with pytest.raises(FrameworkError, match="design_material_invalid"):
            _select(lane, _create(lane))
        assert not lane.host._design_documents._store.path.exists()
