from base64 import urlsafe_b64decode
from contextlib import closing
from dataclasses import replace
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework.contracts import FrameworkActor, FrameworkError
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.owner import ConversationFramework
from core.conversation_framework.project_archive import BASE
from core.conversation_framework.project_archive_codec import encode, navigation
from core.conversation_framework.session_history import READ_SESSION_HISTORY
from core.conversation_framework.session_links import (
    COPY_SESSION_LINK, MAX_SESSION_LINK_LENGTH, RESOLVE_SESSION_LINK, SessionLinks,
)
from core.conversation_framework.storage import canonical
from core.shared.workbench_control_wire import workbench_conversation_link
from core.yichen_llm_workbench.sidecar_protocol import SidecarRequest
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


def test_legacy_control_link_keeps_its_format_without_a_live_turn_or_grant():
    project, conversation, agent = (f"{n:032x}" for n in (1, 7, 107))
    assert workbench_conversation_link("QA 空间/一", project, conversation, agent) == (
        "yichen://workbench/QA%20%E7%A9%BA%E9%97%B4%2F%E4%B8%80/"
        "00000000000000000000000000000001/00000000000000000000000000000007?"
        "agent_uid=0000000000000000000000000000006b")
    for args in [("", project, conversation, agent), ("a\nb", project, conversation, agent),
                 ("QA", project, conversation, agent + "&other=1")]:
        with pytest.raises(ValueError):
            workbench_conversation_link(*args)


def _create(host, title="Conversation", project_id=None):
    return host.dispatch("conversation.framework.session.create", {
        "project_id": project_id, "title": title, "mutation_id": uuid4().hex,
    })["session"]


def _scope(row):
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"],
            "owner_epoch": row["owner_epoch"]}


def test_short_links_preserve_full_identity_and_recheck_grants_roots_and_deletion(tmp_path, monkeypatch):
    owner = FrameworkActor("owner", "QA \u7a7a\u95f4/\u4e00", core_admin=True)
    visitor = FrameworkActor("visitor", owner.workspace_id, features=frozenset({"session.read", "agent.read"}))
    active = [owner]
    auth = {(actor.subject_id, actor.workspace_id): actor for actor in (owner, visitor)}

    def open_host():
        return closing(ConversationFramework(tmp_path, resolve_actor=lambda: active[0], model_options=lambda: (),
                                             resolve_bound_actor=lambda *scope: auth.get(scope)))

    # Force two legitimate session IDs that would collide under a prefix truncation.
    cid1, cid2 = "1" * 30 + "01", "1" * 30 + "02"
    ids = iter([cid1, "a" * 32, cid2, "b" * 32])
    with open_host() as host:
        with monkeypatch.context() as patch:
            patch.setattr("core.conversation_framework.owner.uuid4", lambda: SimpleNamespace(hex=next(ids)))
            first, second = _create(host, "Same title"), _create(host, "Same title")
        links = SessionLinks(host)
        first_scope, second_scope = _scope(first), _scope(second)
        generation = host._catalog.state.generation
        url = links.dispatch(COPY_SESSION_LINK, first_scope)["link"]
        url2 = links.dispatch(COPY_SESSION_LINK, second_scope)["link"]
        assert len(url) == len(url2) == 51 and url != url2
        short, stamp = url.removeprefix("yichen://wb/").split(".")
        short2, stamp2 = url2.removeprefix("yichen://wb/").split(".")
        assert len(short) == len(short2) == 22 and len(stamp) == len(stamp2) == 16
        assert urlsafe_b64decode(short + "==").hex() == cid1 and urlsafe_b64decode(short2 + "==").hex() == cid2
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url})["session"] == first
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url2})["session"] == second
        assert host._catalog.state.generation == generation
        legacy = workbench_conversation_link(owner.workspace_id, first_scope["project_id"], cid1, "a" * 32)
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": legacy})["session"] == first
        for malformed in (url + "\n", url + "?grant=1", "yichen://wb/" + "A" * MAX_SESSION_LINK_LENGTH, url.replace(short, short[:-1] + "B")):
            with pytest.raises(FrameworkError, match="session_link_invalid"):
                links.dispatch(RESOLVE_SESSION_LINK, {"link": malformed})
        for stale in (legacy[:-32] + "b" * 32, url.replace(stamp, stamp2)):
            with pytest.raises(FrameworkError, match="session_link_unavailable"):
                links.dispatch(RESOLVE_SESSION_LINK, {"link": stale})

        active[0] = visitor
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            links.dispatch(RESOLVE_SESSION_LINK, {"link": url})
        active[0] = owner
        host.set_grant(**{k: first_scope[k] for k in ("project_id", "conversation_id")}, subject_id=visitor.subject_id,
                       rights=frozenset({"read"}), expected_revision=1, registered_actor=visitor)
        active[0] = visitor
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url})["session"]["capabilities"]["send"] is False
        # A replaced registration cannot use an already captured actor snapshot.
        auth[(visitor.subject_id, visitor.workspace_id)] = replace(visitor, permission_revision=1)
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            links.dispatch(RESOLVE_SESSION_LINK, {"link": url})
        active[0] = auth[(visitor.subject_id, visitor.workspace_id)]
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url})["session"]["session"]["conversation_id"] == cid1
        active[0] = owner
        host.set_grant(**{k: first_scope[k] for k in ("project_id", "conversation_id")}, subject_id=visitor.subject_id,
                       rights=frozenset(), expected_revision=2)
        active[0] = auth[(visitor.subject_id, visitor.workspace_id)]
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            links.dispatch(RESOLVE_SESSION_LINK, {"link": url})
        other_workspace = replace(owner, workspace_id="other")
        auth[(owner.subject_id, "other")] = active[0] = other_workspace
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            links.dispatch(RESOLVE_SESSION_LINK, {"link": url})
        active[0] = owner

        root = host._agents.owner_record("a" * 32)
        with monkeypatch.context() as patch:
            actual = host._agents.owner_record
            patch.setattr(host._agents, "owner_record", lambda uid: replace(root, subject_id="unrelated") if uid == root.uid else actual(uid))
            with pytest.raises(FrameworkError, match="session_link_unavailable"):
                links.dispatch(RESOLVE_SESSION_LINK, {"link": url})
            assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url2})["session"] == second

    with open_host() as host:
        links = SessionLinks(host)
        assert links.dispatch(COPY_SESSION_LINK, first_scope)["link"] == url
        assert _scope(links.dispatch(RESOLVE_SESSION_LINK, {"link": url})["session"]) == first_scope
        host.dispatch("conversation.framework.session.delete", {"mutation_id": uuid4().hex,
            "project_id": first_scope["project_id"], "conversation_id": cid1,
            "expected_owner_epoch": first_scope["owner_epoch"], "expected_revision": 3})
        for address in (url, legacy):
            with pytest.raises(FrameworkError, match="session_link_unavailable"):
                links.dispatch(RESOLVE_SESSION_LINK, {"link": address})
        assert links.dispatch(RESOLVE_SESSION_LINK, {"link": url2})["session"] == second


def test_long_import_history_failure_does_not_poison_link_directory_or_new_session(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    bound = tmp_path / "bound"
    bound.mkdir()
    archive = tmp_path / "long-text-project.zip"
    messages = [{"role": "assistant", "channel": "final_answer", "text": f"Imported row {i} " + "x" * 420,
                 "turn": i, "confirmed": True} for i in range(1800)]
    chats = canonical({"format": "yichen.project-chat-text.v1", "children": [], "sessions": [
        {"project": 0, "title": "Long imported chat", "messages": messages},
        {"project": 0, "title": "Healthy sibling", "messages": []},
    ]})
    archive.write_bytes(encode(navigation("Project", "Read", 1, False), {"chats.json": chats}))

    def open_host():
        return closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                              gateway=None, enable_plugin_mcp=False))

    def frame(operation, payload):
        return {"owner_person_id": "local", "subject_id": "person", "workspace_id": "space", "identity_epoch": "epoch",
                "operation": operation, "payload": payload}

    def call(host, operation, **payload):
        runtime = WorkbenchV2SidecarRuntime.__new__(WorkbenchV2SidecarRuntime)
        runtime._interactive_framework = host
        results, failures = [], []
        responder = SimpleNamespace(complete=results.append, fail=failures.append)
        runtime.handle(SidecarRequest(uuid4().hex, NATIVE_INVOKE, {}, frame(operation, payload), 1024 * 1024), responder, None)
        return (results[0], None) if results else (None, failures[0])

    with open_host() as host:
        monkeypatch.setattr(host._project_archive, "native", lambda action, **payload: {
            "open": {"path": str(archive)}, "bind": {"path": str(bound)},
            "confirm": {"approved": True}, "current": {"current": True},
        }[action])
        preview, error = call(host, BASE + "preview_import")
        assert error is None
        receipt, error = call(host, BASE + "import", preview_ref=preview["preview_ref"], destination="bind")
        assert error is None
        listing, error = call(host, "conversation.framework.session.list", project_id=receipt["project_id"])
        assert error is None
        by_title = {row["title"]: _scope(row) for row in listing["sessions"]}
        long, sibling = by_title["Long imported chat"], by_title["Healthy sibling"]
        preview, error = call(host, READ_SESSION_HISTORY, **long, mode="preview")
        assert error is None and preview["next_sequence"] == 3600 and 0 < len(preview["events"]) <= 50
        current, error = call(host, READ_SESSION_HISTORY, **long, mode="current")
        assert error is None and current["next_sequence"] == 3600 and current["window_state"]
        link, error = call(host, COPY_SESSION_LINK, **long)
        assert error is None and len(link["link"]) == 51
        log = host._history.root / long["conversation_id"] / "events.jsonl"

    original = log.read_bytes()
    log.write_bytes(b"!" + original[1:])  # Corrupt one complete record outside the bounded tail preview.
    with open_host() as host:
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            with host.invocation(frame(RESOLVE_SESSION_LINK, link), _control_only=True):
                pytest.fail("a desktop navigation read must not enter shared Control")
        resolved, error = call(host, RESOLVE_SESSION_LINK, **link)
        assert error is None and _scope(resolved["session"]) == long
        preview, error = call(host, READ_SESSION_HISTORY, **long, mode="preview")
        assert error is None and preview["next_sequence"] == 3600
        failed, error = call(host, READ_SESSION_HISTORY, **long, mode="current")
        assert failed is None and error == "conversation.framework.history_unavailable"
        current, error = call(host, READ_SESSION_HISTORY, **sibling, mode="current")
        assert error is None and current["next_sequence"] == 0 and not current["events"]
        new, error = call(host, "conversation.framework.session.create", project_id=None, title="Local recovery", mutation_id=uuid4().hex)
        assert error is None and new["session"]["title"] == "Local recovery"
        copied, error = call(host, COPY_SESSION_LINK, **_scope(new["session"]))
        assert error is None and len(copied["link"]) == 51 and copied != link
        assert log.read_bytes() == b"!" + original[1:]
