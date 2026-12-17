from base64 import b64decode

import pytest

from core.conversation_framework import FrameworkError, design_documents as design, design_materials as materials
from core.conversation_framework.storage import Catalog, design_create_key, design_session_create_key
from tests.conversation_framework.test_design_documents import _create, _edit, _new, _page, _select, _target, _turn, _view
from tests.conversation_framework.test_design_materials import _Picker, _sample
from tests.fixtures.rel022_conversation_sources import IDENTITY, READ, opened, scope, uid


def _session_create(lane, entry, title="Fresh discussion", mutation_id=None):
    return lane.call(design.SESSIONS_CREATE, {**_target(entry), "title": title, "mutation_id": mutation_id or uid()})


def _delete(lane, entry, mutation_id=None):
    row = entry["session"]
    return lane.cf("session.delete", **scope(row), mutation_id=mutation_id or uid(), expected_revision=row["revision"],
                   expected_owner_epoch=row["owner_epoch"])


def _draft(lane, entry, *, text=None):
    host = lane.host
    target = scope(entry["session"])
    with host.invocation(lane.wire(READ, target)), host._guard:
        _, row = host._session(host._actor(), **target, right="send")
        if text is not None:
            host.control_drafts.apply(row, "draft_edit", uid(), expected_revision=0, text=text)
        return host.control_drafts.apply(row, "draft_read", None, include_text=True)


def _events(lane, entry):
    return lane.call(READ, scope(entry["session"]))["events"]


def test_old_design_reopens_with_independent_sessions_and_one_shared_document(tmp_path):
    root_request = uid()
    root_key = design_create_key(IDENTITY["workspace_id"], IDENTITY["subject_id"], root_request)
    with opened(tmp_path) as lane:
        original = _create(lane, mutation_id=root_request)
        original_receipt = lane.host._catalog.state.mutations[root_key].model_dump(mode="json")
        run = _turn(lane, original)
        manuscript = _new(run, "Original page", format="docx")
        alternate = _new(run, "Prior alternate", format="pptx")
        _draft(lane, original, text="Original unsent text")

    with opened(tmp_path) as lane:
        assert lane.call(design.SESSIONS_LIST, _target(original)) == {"sessions": [original["session"]]}
        old_history = _events(lane, original)
        sibling = _session_create(lane, original, mutation_id=root_request)
        assert sibling == _session_create(lane, original, mutation_id=root_request)
        assert _target(original)["project_id"] == _target(sibling)["project_id"]
        assert _target(original)["conversation_id"] != _target(sibling)["conversation_id"]
        assert lane.call(design.SESSION, _target(sibling)) == sibling["session"]
        assert lane.host._catalog.state.mutations[root_key].model_dump(mode="json") == original_receipt
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            _session_create(lane, original, title="Different request", mutation_id=root_request)

        assert _events(lane, sibling) == [] and _draft(lane, sibling)["text"] == ""
        assert _draft(lane, sibling, text="Sibling unsent text")["text"] == "Sibling unsent text"
        assert _draft(lane, original)["text"] == "Original unsent text"
        assert _view(lane, sibling) == _view(lane, original)
        assert _events(lane, original) == old_history
        sibling_run, root_run = _turn(lane, sibling), _turn(lane, original)
        old_edit = _edit(manuscript, 1, 1, "Discard stale change")
        saved = sibling_run("write_pages", _edit(manuscript, 1, 1, "New shared page"))
        assert saved["file"]["revision"] == 2
        with pytest.raises(FrameworkError, match="design_revision_conflict"):
            root_run("write_pages", old_edit)
        shared = _select(lane, sibling, alternate["file"]["file_id"])
        assert shared == _view(lane, original)
        assert len(lane.call(design.LIST)["entries"]) == 1
        assert root_run("inspect", {})["files"] == sibling_run("inspect", {})["files"]

    with opened(tmp_path) as lane:
        assert _view(lane, original) == _view(lane, sibling) == shared
        assert lane.call(design.SESSIONS_LIST, _target(original))["sessions"] == [original["session"], sibling["session"]]
        assert _draft(lane, original)["text"] == "Original unsent text"
        assert _draft(lane, sibling)["text"] == "Sibling unsent text"
        assert len(_events(lane, original)) > len(_events(lane, sibling)) > 0


def test_pending_design_session_recovers_original_number_and_blocks_anchor_retirement(tmp_path, monkeypatch):
    mutation = uid()
    with opened(tmp_path) as lane:
        original = _create(lane)
        target = _target(original)
        key = design_session_create_key(IDENTITY["workspace_id"], IDENTITY["subject_id"], target["project_id"],
                                        target["conversation_id"], mutation)

        def unavailable(_):
            raise OSError("synthetic interruption before publishing conversation history")

        with monkeypatch.context() as fault:
            fault.setattr(lane.host._history, "ensure_empty", unavailable)
            with pytest.raises(FrameworkError, match="session_create_unknown"):
                _session_create(lane, original, mutation_id=mutation)
        pending = lane.host._catalog.state.mutations[key]
        assert pending.state == "preparing" and pending.response == {"mutation_id": mutation}
        assert lane.call(design.SESSIONS_LIST, target) == {"sessions": [original["session"]]}
        with pytest.raises(FrameworkError, match="session_busy"):
            _delete(lane, original)

    with opened(tmp_path) as lane:
        monkeypatch.setattr(design, "MAX_DESIGN_SESSIONS", 2)
        with pytest.raises(FrameworkError, match="design_session_limit"):
            _session_create(lane, original)
        recovered = _session_create(lane, original, mutation_id=mutation)
        assert _target(recovered)["conversation_id"] == pending.conversation_id
        assert recovered == _session_create(lane, original, mutation_id=mutation)
        assert lane.call(design.SESSIONS_LIST, target)["sessions"] == [original["session"], recovered["session"]]


def test_design_session_scope_never_admits_ordinary_or_cross_owner_targets(tmp_path):
    with opened(tmp_path) as lane:
        original, other = _create(lane), _create(lane)
        ordinary = {"session": lane.cf("session.create", mutation_id=uid(), project_id=None, title="Ordinary")["session"]}
        sibling = _session_create(lane, original)
        anchored = _target(original)
        target = _target(sibling)
        for not_anchor in (_target(ordinary), target, {**anchored, "owner_epoch": 1},
                           {**anchored, "project_id": _target(other)["project_id"]}):
            with pytest.raises(FrameworkError, match="session_denied"):
                lane.call(design.SESSIONS_LIST, not_anchor)
            with pytest.raises(FrameworkError, match="session_denied"):
                lane.call(design.SESSIONS_CREATE, {**not_anchor, "title": "Denied", "mutation_id": uid()})
        with pytest.raises(FrameworkError, match="project_denied"):
            lane.cf("session.create", mutation_id=uid(), project_id=anchored["project_id"], title="Denied")
        assert lane.cf("session.list")["sessions"] == [ordinary["session"]]
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.host.issue_binding(**scope(sibling["session"]), _beichen_cards=True)
        for op in (design.SESSION, design.SESSIONS_LIST, design.SESSIONS_CREATE):
            with pytest.raises(FrameworkError, match="native_operation_denied"):
                with lane.host.invocation(lane.wire(op, anchored), _control_only=True):
                    pytest.fail("Control-only callers cannot access private design conversations")
        invalid = lane.host._catalog.state.model_dump(mode="json")
        key = next(key for key, record in invalid["mutations"].items() if record["conversation_id"] == target["conversation_id"])
        receipt = invalid["mutations"].pop(key)
        invalid["mutations"]["e" * 64] = receipt
        with pytest.raises(ValueError, match="invalid logical project"):
            Catalog.model_validate(invalid)

    for identity in ({**IDENTITY, "subject_id": "different-user"}, {**IDENTITY, "workspace_id": "different-workspace"}):
        with opened(tmp_path, identity=identity) as lane:
            with pytest.raises(FrameworkError, match="session_denied"):
                lane.call(design.SESSIONS_LIST, anchored)
            with pytest.raises(FrameworkError, match="session_denied"):
                lane.call(design.SESSION, target)


def test_retiring_sibling_removes_only_its_history_and_keeps_shared_manuscript_and_video(tmp_path):
    sample = tmp_path / "video.mp4"
    sample.write_bytes(_sample())
    gateway = _Picker(tmp_path, sample)
    with opened(tmp_path, gateway=gateway) as lane:
        original = _create(lane)
        sibling = _session_create(lane, original)
        root_run = _turn(lane, original)
        _new(root_run, "Keep this page")
        _draft(lane, original, text="Keep original draft")
        _draft(lane, sibling, text="Retire sibling draft")
        chosen = lane.call(materials.MATERIAL_SELECT, _target(sibling))["material"]
        call = {**_target(original), "ref": chosen["ref"], "offset": 0}
        assert b64decode(lane.call(materials.MATERIAL_READ, call)["bytes_base64"]) == _sample()
        assert _turn(lane, sibling)("inspect", {})["materials"] == [chosen]
        assert root_run("inspect", {})["materials"] == [chosen]

    with opened(tmp_path, gateway=gateway) as lane:
        with pytest.raises(FrameworkError, match="session_busy"):
            _delete(lane, original)
        assert _delete(lane, sibling)["session"]["state"] == "closed"
        assert lane.call(design.SESSIONS_LIST, _target(original)) == {"sessions": [original["session"]]}
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(design.SESSION, _target(sibling))
        assert _view(lane, original)["file"]["pages"] == [_page("Keep this page")]
        assert lane.call(materials.MATERIAL_LIST, _target(original)) == {"materials": [chosen]}
        assert _draft(lane, original)["text"] == "Keep original draft"
        assert _events(lane, original)
        assert _delete(lane, original)["session"]["state"] == "closed"
        assert lane.call(design.LIST)["entries"] == [] and sample.read_bytes() == _sample()
