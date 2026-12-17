from __future__ import annotations

import os
import sqlite3
from itertools import count
from pathlib import Path

import pytest

from core.conversation_framework import FrameworkError, design_document_store, design_documents as design, design_settings
from core.conversation_framework import owner as framework_owner
from tests.fixtures.rel022_conversation_sources import IDENTITY, READ, opened, scope, uid
from tests.yichen_llm_workbench.test_conversation_framework import MODEL, start


def _create(lane, title="Study notes", mutation_id=None):
    return lane.call(design.CREATE, {"mutation_id": mutation_id or uid(), "title": title})["entry"]


def _target(entry):
    return {**scope(entry["session"]), "owner_epoch": entry["session"]["owner_epoch"]}


def _view(lane, entry, **known):
    return lane.call(design.VIEW, {**_target(entry), **known})


def _select(lane, entry, file_id):
    return lane.call(design.SELECT, {**_target(entry), "file_id": file_id})


def _turn(lane, entry):
    lane.host._model_options = lambda: (MODEL,)
    lane.host._tool_options = lambda: tuple(design.DESIGN_REFS)
    target = scope(entry["session"])
    with lane.host.invocation(lane.wire(READ, target)):
        binding = lane.host.issue_binding(**target)
        turn = start(binding)

    def invoke(action, arguments, *, operation_id=None, fresh=lambda: True):
        return lane.host._design_documents.execute(binding, action, arguments, turn_id=turn["turn_id"],
            operation_id=operation_id or uid(), fresh=fresh)

    return invoke


def _page(body):
    return {"title": "", "body": body}


def _new(run, *pages, format="chat"):
    return run("create_file", {"selection_ref": run("inspect", {})["selection_ref"], "title": "Class plan",
                               "format": format, "pages": [_page(body) for body in pages]})


def _edit(result, start_page, delete_count, *pages):
    return {"file_id": result["file"]["file_id"], "expected_revision": result["file"]["revision"],
            "write_token": result["write_token"], "start_page": start_page, "delete_count": delete_count,
            "pages": [_page(body) for body in pages]}


def _update_settings(lane, current, **changes):
    settings = current["settings"]
    return lane.call(design_settings.SETTINGS_SAVE, {
        **{key: value for key, value in settings.items() if key != "revision"},
        "expected_revision": settings["revision"], **changes,
    })


def test_design_settings_are_local_versioned_and_compatible_with_existing_manuscripts(tmp_path):
    with opened(tmp_path) as lane:
        defaults = lane.call(design_settings.SETTINGS_GET)
        builtin = defaults["default_template"]
        assert defaults["settings"] == {"revision": 0, "active_template_id": design_settings.DEFAULT_TEMPLATE_ID,
            "templates": [builtin], "view": {"right_width_percent": 30, "default_zoom_percent": 100}}
        assert builtin["name"] == "课堂教案" and builtin["prompt"]
        assert not lane.host._design_documents._store.root.exists()

        entry = _create(lane)
        _new(_turn(lane, entry), "Ancient manuscript", format="docx")
        original = _view(lane, entry)
        assert lane.call(design_settings.SETTINGS_GET) == defaults

        custom = {"id": uid(), "name": "My template", "prompt": "Open with one verified detail.\nThen compare."}
        updated_builtin = {**builtin, "name": "My lesson", "prompt": "My classroom."}
        first = _update_settings(lane, defaults, templates=[updated_builtin, custom], active_template_id=custom["id"],
                                 view={"right_width_percent": 42, "default_zoom_percent": 125})
        assert first["settings"]["revision"] == 1 and first["default_template"] == builtin
        assert _update_settings(lane, first) == first
        with pytest.raises(FrameworkError, match="settings_conflict"):
            _update_settings(lane, defaults, templates=[updated_builtin])
        assert lane.call(design_settings.SETTINGS_GET) == first
        assert _view(lane, entry) == original

        with pytest.raises(FrameworkError, match="actor_denied"):
            lane.host.dispatch(design_settings.SETTINGS_GET, {})
        for operation in (design_settings.SETTINGS_GET, design_settings.SETTINGS_SAVE):
            with pytest.raises(FrameworkError, match="native_operation_denied"):
                with lane.host.invocation(lane.wire(operation, {}), _control_only=True):
                    pytest.fail("Control-only callers cannot access private design settings")

    for identity in ({**IDENTITY, "subject_id": "other-local-account"}, {**IDENTITY, "workspace_id": "other-workspace"}):
        with opened(tmp_path, identity=identity) as lane:
            assert lane.call(design_settings.SETTINGS_GET) == defaults

    with opened(tmp_path) as lane:
        assert lane.call(design_settings.SETTINGS_GET) == first
        assert _view(lane, entry) == original
        restored = _update_settings(lane, first, templates=[builtin], active_template_id=builtin["id"])
        assert restored["settings"] == {**first["settings"], "revision": 2, "templates": [builtin],
                                        "active_template_id": builtin["id"]}


def test_design_settings_reject_unbounded_and_cross_scope_input(tmp_path):
    with opened(tmp_path) as lane:
        defaults = lane.call(design_settings.SETTINGS_GET)
        base = defaults["default_template"]
        for override in (
            {"subject_id": "other-account"}, {"active_template_id": uid()},
            {"templates": [{**base, "id": uid()}]}, {"templates": [base, base]},
            {"templates": [base, *({**base, "id": uid()} for _ in range(design_settings.MAX_TEMPLATES))]},
            {"templates": [{**base, "name": "   "}]}, {"templates": [{**base, "name": "x" * 61}]},
            {"templates": [{**base, "prompt": "\u4e2d" * (design_settings.MAX_PROMPT_BYTES // 3 + 1)}]},
            {"view": {"right_width_percent": 55, "default_zoom_percent": 100}},
            {"view": {"right_width_percent": 30, "default_zoom_percent": 120}},
        ):
            with pytest.raises(FrameworkError, match="request_invalid"):
                _update_settings(lane, defaults, **override)
        assert lane.call(design_settings.SETTINGS_GET) == defaults
        assert not lane.host._design_documents._store.root.exists()


def test_native_design_uses_a_distinct_exact_logical_create_receipt(tmp_path):
    client_id = uid()
    with opened(tmp_path) as lane:
        ordinary = lane.cf("session.create", mutation_id=client_id, project_id=None, title="Study notes")["session"]
        entry = _create(lane, mutation_id=client_id)
        assert entry["session"]["logical_project"] is True and entry["session"]["state"] == "open"
        assert scope(entry["session"]) != scope(ordinary)
        assert _create(lane, mutation_id=client_id) == entry
        with pytest.raises(FrameworkError, match="mutation_conflict"):
            _create(lane, title="Different", mutation_id=client_id)
        assert _view(lane, entry) == {"entry": entry, "file": None, "unchanged": False}
        with pytest.raises(FrameworkError, match="session_denied"):
            _view(lane, {"session": ordinary})
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(design.SESSION, _target({"session": ordinary}))
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(design.SESSION, {**_target(entry), "owner_epoch": entry["session"]["owner_epoch"] + 1})
        assert lane.call(design.SESSION, _target(entry)) == entry["session"]
        with pytest.raises(FrameworkError, match="session_denied"):
            lane.call(design.VIEW, {**_target(entry), "owner_epoch": entry["session"]["owner_epoch"] + 1})
        with pytest.raises(FrameworkError, match="request_invalid"):
            lane.call(design.CREATE, {"mutation_id": uid(), "project_id": ordinary["project_id"], "title": "Not allowed"})
        assert not lane.host._design_documents._store.root.exists()
    with opened(tmp_path) as lane:
        assert lane.call(design.LIST) == {"entries": [entry], "next_cursor": None}
        assert _create(lane, mutation_id=client_id) == entry


@pytest.mark.skipif(os.name != "nt", reason="Windows native verbatim drive path")
@pytest.mark.parametrize("prior_blank", [False, True], ids=["first-write", "after-failed-first-write"])
def test_native_verbatim_owner_can_initialize_and_reopen_design_database(tmp_path, prior_blank):
    ordinary = tmp_path / "owner # \u96e8%"
    ordinary.mkdir()
    native = Path("\\\\?\\" + str(ordinary))
    with opened(native) as lane:
        entry = _create(lane)
        store = lane.host._design_documents._store
        assert not store.path.exists()
        previous_identity = None
        if prior_blank:
            # The failed URI open was after exclusive creation, before any SQLite write.
            store.root.mkdir()
            store.path.touch(exist_ok=False)
            previous_identity = store._identity()
        assert _view(lane, entry)["file"] is None
        assert lane.call(design.LIST)["entries"] == [entry]
        run = _turn(lane, entry)
        assert run("inspect", {})["files"] == []
        created = _new(run, "First section", "Second section")
        file = created["file"]
        if previous_identity is not None:
            assert store._identity() == previous_identity and store.path.stat().st_size > 0
        assert _view(lane, entry)["file"] == {**file, "pages": [_page("First section"), _page("Second section")]}
        assert lane.call(design.LIST)["entries"][0]["files"] == [file]
    with opened(native) as lane:
        assert _view(lane, entry)["file"]["pages"] == [_page("First section"), _page("Second section")]
        assert lane.call(design.LIST)["entries"][0]["files"] == [file]


def test_cas_splice_and_format_change_preserve_original_and_cold_selection(tmp_path):
    with opened(tmp_path) as lane:
        entry = _create(lane)
        run = _turn(lane, entry)
        source = _new(run, "# Opening", "Second", "Third", format="docx")
        source_id = source["file"]["file_id"]
        assert source["active_file_id"] == source_id and _view(lane, entry)["file"]["pages"][-1] == _page("Third")
        snapshot = run("inspect", {})
        assert snapshot["files"] == [source["file"]]

        presentation = _new(run, "Slide one", format="pptx")
        presentation_id = presentation["file"]["file_id"]
        assert presentation_id != source_id and presentation["active_file_id"] == source_id
        append_slide = _edit(presentation, 2, 0, "Slide two")
        receipt_id = uid()
        saved = run("write_pages", append_slide, operation_id=receipt_id)
        assert saved["file"]["revision"] == 2 and saved["active_file_id"] == source_id
        assert run("write_pages", append_slide, operation_id=receipt_id) == saved
        with pytest.raises(FrameworkError, match="design_mutation_conflict"):
            run("write_pages", {**append_slide, "pages": [_page("Different")]}, operation_id=receipt_id)
        with pytest.raises(FrameworkError, match="design_revision_conflict"):
            run("write_pages", append_slide)

        edited = run("write_pages", _edit(source, 2, 1, "New second", "New third"))
        assert _view(lane, entry)["file"]["pages"] == [_page(body) for body in ("# Opening", "New second", "New third", "Third")]
        edited = run("write_pages", _edit(edited, 3, 1))
        assert _view(lane, entry)["file"]["pages"] == [_page(body) for body in ("# Opening", "New second", "Third")]
        with pytest.raises(FrameworkError, match="design_range_invalid"):
            run("write_pages", _edit(edited, 1, 3))

        stale = _edit(edited, 1, 1, "Must not overwrite")
        copy_view = _select(lane, entry, presentation_id)
        assert copy_view["file"]["format"] == "pptx" and [page["body"] for page in copy_view["file"]["pages"]] == ["Slide one", "Slide two"]
        _select(lane, entry, source_id)
        with pytest.raises(FrameworkError, match="design_selection_changed"):
            run("write_pages", stale)
        with pytest.raises(FrameworkError, match="design_selection_changed"):
            run("create_file", {"format": "chat", "title": "Stale", "pages": [_page("lost")],
                                "selection_ref": snapshot["selection_ref"]})
        wanted = _select(lane, entry, presentation_id)
        assert "Slide two" not in repr(lane.call(design.LIST))
    with opened(tmp_path) as lane:
        assert _view(lane, entry) == wanted
        file = wanted["file"]
        unchanged = _view(lane, entry, known_file_id=file["file_id"], known_revision=file["revision"])
        assert unchanged == {"entry": wanted["entry"], "file": None, "unchanged": True}
        assert _view(lane, entry, known_file_id=source_id, known_revision=file["revision"]) == wanted


def test_read_never_truncates_a_page_and_owner_refuses_paths_and_foreign_files(tmp_path):
    dense = '\\' * 6900 + '\nA page end'
    with opened(tmp_path) as lane:
        entry = _create(lane)
        run = _turn(lane, entry)
        file = _new(run, dense, dense + " 2", "Small third")["file"]
        args = {"file_id": file["file_id"], "expected_revision": 1, "start_page": 1, "page_count": 4}
        first = run("read_pages", args)
        assert first["pages"] == [_page(dense)] and first["next_page"] == 2
        second = run("read_pages", {**args, "start_page": 2})
        assert second["pages"] == [_page(dense + " 2"), _page("Small third")] and second["next_page"] is None
        assert design._wire_size(first) < design.MAX_READ_BYTES
        with pytest.raises(FrameworkError, match="design_arguments_invalid"):
            run("read_pages", {**args, "path": "C:/owner/private.txt"})
        with pytest.raises(FrameworkError, match="design_arguments_invalid"):
            _new(run, '\\' * 8000)
        with pytest.raises(FrameworkError, match="design_arguments_invalid"):
            _new(run, " \r\n ")
        with pytest.raises(FrameworkError, match="design_file_not_found"):
            _turn(lane, _create(lane, "Other design"))("read_pages", args)
        assert _view(lane, entry)["file"]["pages"][0] == _page(dense)


def test_cancelled_write_rolls_back_and_unknown_commit_has_an_exact_durable_receipt(tmp_path, monkeypatch):
    with opened(tmp_path) as lane:
        entry = _create(lane)
        run = _turn(lane, entry)
        created = _new(run, "Prior page")
        once = _edit(created, 1, 1, "New page")
        readiness = iter((True, True, False))
        with pytest.raises(FrameworkError, match="design_denied"):
            run("write_pages", once, fresh=lambda: next(readiness))
        assert _view(lane, entry)["file"]["pages"] == [_page("Prior page")]

        connection = sqlite3.connect

        class LostAcknowledgement(sqlite3.Connection):
            def commit(self):
                super().commit()
                raise sqlite3.OperationalError("simulated failure after durable commit")

        attempted = uid()
        with monkeypatch.context() as fault:
            fault.setattr(design_document_store.sqlite3, "connect",
                          lambda *args, **kwargs: connection(*args, **kwargs, factory=LostAcknowledgement))
            with pytest.raises(FrameworkError, match="design_result_unknown"):
                run("write_pages", once, operation_id=attempted)
    with opened(tmp_path) as lane:
        current = _view(lane, entry)["file"]
        assert current["revision"] == 2 and current["pages"] == [_page("New page")]
        recovered = _turn(lane, entry)("write_pages", once, operation_id=attempted)
        assert recovered["file"]["revision"] == 2
        assert _view(lane, entry)["file"] == current


def test_directory_cursor_keeps_order_across_new_designs_and_skips_retired_scope(tmp_path, monkeypatch):
    clock = count(10_000)
    monkeypatch.setattr(framework_owner, "_now", lambda: next(clock))
    monkeypatch.setattr(design, "_LIST_SIZE", 2)
    with opened(tmp_path) as lane:
        first, retired, third, newest = [_create(lane, title) for title in ("First", "Retired", "Third", "Newest")]
        before = lane.call(design.LIST)
        assert before["entries"] == [newest, third]
        added = _create(lane, "Added later")
        row = retired["session"]
        lane.cf("session.delete", **scope(row), mutation_id=uid(), expected_revision=row["revision"],
                expected_owner_epoch=row["owner_epoch"])
        assert lane.call(design.LIST, {"cursor": before["next_cursor"]}) == {"entries": [first], "next_cursor": None}
        assert lane.call(design.LIST)["entries"] == [added, newest]
    with opened(tmp_path, identity={**IDENTITY, "subject_id": "different-owner", "identity_epoch": "new-epoch"}) as lane:
        assert lane.call(design.LIST) == {"entries": [], "next_cursor": None}
        with pytest.raises(FrameworkError, match="session_denied"):
            _view(lane, newest)
        with pytest.raises(FrameworkError, match="cursor_invalid"):
            lane.call(design.LIST, {"cursor": before["next_cursor"]})
