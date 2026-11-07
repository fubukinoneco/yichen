from __future__ import annotations

import base64
import io
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
import threading
import zipfile

import pytest
from PIL import Image

from core.beichen_hub import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind,
    AttachmentMediaType, AttachmentReference, CapabilityPolicyOutcome,
    CapabilitySideEffect, PayloadPart, PayloadPartType, StandardOutputAction,
    StandardTarget, StandardTargetKind, OutputType, HubRunStatus,
    CurrentContentAdapter,
)
from core.beichen_hub.capabilities.memes import MemeCapabilityProvider, PACKAGE_ID
from core.beichen_hub.capabilities.packages import metadata_for_capability, package_id_for_capability
from core.beichen_hub.connectors import NapCatQQConnector, NapCatSettingsStore
from core.beichen_hub.connectors.framework import FrameworkSettingsStore
from core.beichen_hub.conversation_history import ConversationHistoryStore, history_attachment
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.memes.images import PreparedImage
from core.beichen_hub.memes.service import MemeLibraryError, MemeLibraryService
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, _emit_response_item

from .runtime_factories import message_event


def _image(color="red", *, kind="PNG", size=(24, 24)):
    output = io.BytesIO()
    Image.new("RGBA" if kind == "PNG" else "RGB", size, color).save(output, format=kind)
    return output.getvalue()


@pytest.fixture
def library(tmp_path):
    return MemeLibraryService(tmp_path, channel_enabled=lambda event: True)


@pytest.fixture(scope="session")
def native_meme_store_binary():
    root = Path(__file__).resolve().parents[2]
    configured = os.environ.get("YICHEN_MEME_SNAPSHOT_STORE_FIXTURE")
    if configured:
        return Path(configured)
    subprocess.run(["cargo", "build", "-p", "yichen-transfer", "--example", "meme_snapshot_store_fixture"], cwd=root, check=True, capture_output=True)
    return root / "target" / "debug" / "examples" / ("meme_snapshot_store_fixture.exe" if sys.platform == "win32" else "meme_snapshot_store_fixture")


class NativeMemeStore:
    def __init__(self, executable, root):
        self.process = subprocess.Popen([str(executable), str(root)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE, text=True, encoding="utf-8")

    def request(self, **value):
        self.process.stdin.write(json.dumps(value, ensure_ascii=False) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("native fixture exited: " + self.process.stderr.read())
        result = json.loads(line)
        if "error" in result:
            raise RuntimeError(result["error"])
        return result["result"]

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=10)
        assert self.process.returncode == 0, self.process.stderr.read()
        self.process.stdout.close()
        self.process.stderr.close()


@pytest.fixture
def native_library(tmp_path, native_meme_store_binary):
    person = "1" * 64
    library = MemeLibraryService(tmp_path / "beichen" / person, channel_enabled=lambda event: True)
    store = NativeMemeStore(native_meme_store_binary, library.root.parent.parent)
    library.bind_native_snapshot_materializer(lambda request: store.request(operation="freeze", person=person, request=request, now=100))
    try:
        yield library, store
    finally:
        store.close()


def _native_context(event, *, run_id="run_" + "1" * 32):
    from core.beichen_hub.contracts import HubRunState
    from core.beichen_hub.processor import RunContext
    state = HubRunState(run_id=run_id, inbound_event_id=event.event_id)
    return RunContext(run_state=state, root_event=event, trigger_event=event, generation=0,
                      _advance_phase=lambda *args: state, _publish=lambda *args: None, _is_cancelled=lambda: False)


def _import(library, color="red", **kwargs):
    catalog = library.catalog()
    return library.import_bytes(
        _image(color), kwargs.get("name", "sample"),
        kwargs.get("category_id", catalog["categories"][0]["id"]),
        kwargs.get("tag_ids", [catalog["tags"][0]["id"]]), catalog["revision"],
    )["item"]


def _mutate(library, operation, **payload):
    return library.mutate(operation, {"expected_revision": library.catalog()["revision"], **payload})


def _select(library, item, *, key="selection", event=None, variant="small"):
    return library.select(
        {"mode": "id", "values": [item["id"]]}, selection_key=key,
        event=event or message_event("meme-library"), variant=variant,
    ).attachment


def test_import_retains_original_and_reuses_prepared_small_on_reopen(library, monkeypatch):
    item = _import(library)
    attachment = _select(library, item)
    assert library.image_bytes(item["id"], "original")[0] == _image()
    assert attachment.metadata["meme"] == {
        "id": item["id"], "category": item["category"],
        "tags": item["tags"], "variant": "small",
    }
    assert attachment.mime_type == "image/png"
    assert attachment.metadata["width"] == 24
    assert attachment.metadata["animated"] is False
    monkeypatch.setattr("core.beichen_hub.memes.images.prepare_image", lambda _data: pytest.fail("re-encoded"))
    duplicate = library.import_bytes(_image(), "duplicate", item["category_id"], item["tag_ids"], library.catalog()["revision"])
    assert duplicate["deduplicated"] is True
    assert duplicate["item"]["id"] == item["id"]
    reopened = MemeLibraryService(library.root.parent, channel_enabled=lambda event: True)
    assert _select(reopened, item).model_dump() == attachment.model_dump()
    assert reopened.read_outgoing(attachment) == _image()


def test_tags_must_preexist_and_revision_conflicts_do_not_mutate(library):
    catalog = library.catalog()
    with pytest.raises(MemeLibraryError) as error:
        library.import_bytes(_image(), "sample", catalog["categories"][0]["id"], ["missing"], catalog["revision"])
    assert error.value.code == "unknown_tag"
    _mutate(library, "tag.create", name="custom")
    with pytest.raises(MemeLibraryError) as error:
        library.mutate("tag.create", {"name": "stale", "expected_revision": catalog["revision"]})
    assert error.value.code == "revision_conflict"
    assert not library.snapshot()["items"]
    assert "stale" not in [tag["name"] for tag in library.catalog()["tags"]]


def test_tag_and_category_selection_is_exact_without_fallback(library):
    catalog = library.catalog()
    first, second = catalog["tags"][:2]
    a = _import(library, tag_ids=[first["id"], second["id"]])
    _import(library, "blue", tag_ids=[first["id"]])
    selected = library.select({"mode": "tags", "values": [first["name"], second["name"]]}, selection_key="both", event=message_event("tags"))
    assert selected.attachment.metadata["meme"]["id"] == a["id"]
    with pytest.raises(MemeLibraryError) as error:
        library.select({"mode": "category", "values": ["unknown"]}, selection_key="unknown", event=message_event("unknown"))
    assert error.value.code == "unknown_category"
    _mutate(library, "tag.update", id=second["id"], enabled=False)
    with pytest.raises(MemeLibraryError) as error:
        library.select({"mode": "tags", "values": [second["name"]]}, selection_key="disabled", event=message_event("disabled"))
    assert error.value.code == "unknown_tag"


def test_tag_selection_accepts_supersets_and_randomizes_only_complete_matches(library, monkeypatch):
    first, second, extra = library.catalog()["tags"][:3]
    matching = [
        _import(library, "red", tag_ids=[first["id"], second["id"]]),
        _import(library, "blue", tag_ids=[first["id"], second["id"], extra["id"]]),
    ]
    _import(library, "green", tag_ids=[first["id"]])
    _import(library, "yellow", tag_ids=[second["id"], extra["id"]])
    expected = sorted(item["id"] for item in matching)
    calls = []

    def choose(count):
        calls.append(count)
        return len(calls) - 1

    monkeypatch.setattr("core.beichen_hub.memes.service.secrets.randbelow", choose)
    event = message_event("all-requested-tags")
    selector = {"mode": "tags", "values": [first["name"], second["name"]]}
    for offset in range(2):
        selected = library.select(selector, selection_key=f"complete-{offset}", event=event)
        assert selected.attachment.metadata["meme"]["id"] == expected[offset]
    assert calls == [2, 2]
    replayed = library.select(selector, selection_key="complete-0", event=event)
    assert replayed.attachment.metadata["meme"]["id"] == expected[0]
    assert calls == [2, 2]

    monkeypatch.setattr("core.beichen_hub.memes.service.secrets.randbelow", lambda count: count - 1)
    single = library.select({"mode": "tags", "values": [extra["name"]]}, selection_key="single-tag", event=event)
    assert extra["name"] in single.attachment.metadata["meme"]["tags"]
    assert len(single.attachment.metadata["meme"]["tags"]) > 1
    assert library.query(tag_ids=[first["id"], second["id"]])["total"] == 2
    with pytest.raises(MemeLibraryError) as error:
        library.select({"mode": "tags", "values": [first["name"], second["name"], extra["name"], "unknown"]}, selection_key="unknown-tag", event=event)
    assert error.value.code == "unknown_tag"
    with pytest.raises(MemeLibraryError) as error:
        library.select({"mode": "tags", "values": [first["name"], second["name"], extra["name"], library.catalog()["tags"][3]["name"]]}, selection_key="no-complete-match", event=event)
    assert error.value.code == "no_match"


def test_delete_keeps_frozen_outgoing_history_and_selection(library):
    item = _import(library)
    attachment = _select(library, item)
    _mutate(library, "category.update", id=item["category_id"], name="renamed")
    _mutate(library, "item.trash", id=item["id"])
    with pytest.raises(MemeLibraryError) as error:
        library.mutate("item.delete", {"expected_revision": library.catalog()["revision"], "id": item["id"]})
    assert error.value.code == "confirmation_required"
    _mutate(library, "item.delete", id=item["id"], confirm=True)
    assert library.query()["items"] == []
    assert not list((library.root / "originals").iterdir())
    assert library.read_outgoing(attachment) == _image()
    assert _select(library, item).metadata["meme"]["category"] == item["category"]
    with pytest.raises(MemeLibraryError) as error:
        _select(library, item, key="new-selection")
    assert error.value.code == "no_match"


def test_selection_and_send_keys_cannot_change_target_or_picture(library):
    first, second = _import(library), _import(library, "blue")
    event = message_event("send")
    sent = library.send_attachment(first["id"], event=event, variant="small", idempotency_key="one", execution_id="exec-1")
    assert sent["state"] == "prepared"
    assert len(sent["_response_attachments"]) == 1
    repeated = library.send_attachment(first["id"], event=event, variant="small", idempotency_key="one", execution_id="exec-2")
    assert repeated["replayed"] is True
    assert "_response_attachments" not in repeated
    with pytest.raises(MemeLibraryError, match="选图条件"):
        library.send_attachment(second["id"], event=event, variant="small", idempotency_key="one", execution_id="exec-3")
    other_target = event.model_copy(update={"reply_target": event.reply_target.model_copy(update={"address": {"target": "other"}})})
    with pytest.raises(MemeLibraryError, match="选图条件"):
        library.send_attachment(first["id"], event=other_target, variant="small", idempotency_key="one", execution_id="exec-4")


def test_small_failure_keeps_original_and_requires_explicit_original(library, monkeypatch):
    metadata = {"mime_type": "image/png", "size_bytes": len(_image()), "width": 24, "height": 24, "frames": 1}
    monkeypatch.setattr("core.beichen_hub.memes.images.prepare_image", lambda data: PreparedImage(data, metadata, None, None, "small_encode_failed"))
    item = _import(library)
    assert item["small_ready"] is False
    assert item["small_error"] == "small_encode_failed"
    with pytest.raises(MemeLibraryError) as error:
        _select(library, item)
    assert error.value.code == "no_match"
    attachment = _select(library, item, key="original", variant="original")
    assert library.read_outgoing(attachment) == _image()


def test_bmp_original_is_retained_but_not_mislabeled_as_wire_image(library):
    catalog = library.catalog()
    data = _image(kind="BMP", size=(640, 400))
    item = library.import_bytes(data, "bitmap", catalog["categories"][0]["id"], [], catalog["revision"])["item"]
    assert library.image_bytes(item["id"], "original") == (data, "image/bmp")
    small = library.prepare_attachment(item["id"])
    assert small.mime_type == "image/jpeg"
    assert small.metadata["width"] == 512
    with pytest.raises(MemeLibraryError) as error:
        library.prepare_attachment(item["id"], "original")
    assert error.value.code == "unsupported_original_format"


def test_channel_switch_and_nonconversation_events_cannot_send(library):
    item = _import(library)
    disabled = MemeLibraryService(library.root.parent, channel_enabled=lambda event: False)
    event = message_event("disabled")
    assert disabled.prompt_for(event) == ""
    with pytest.raises(MemeLibraryError) as error:
        _select(disabled, item)
    assert error.value.code == "channel_disabled"
    assert library.prompt_for(event.model_copy(update={"reply_target": None})) == ""


def test_prompt_uses_indexed_vocabulary_not_snapshot_and_cache_tracks_revision(library, monkeypatch):
    item = _import(library)
    monkeypatch.setattr(library, "snapshot", lambda: pytest.fail("whole library scan"))
    text = library.prompt_for(message_event("prompt"))
    usage_guidance = "日常对话中可自然使用贴切的表情包；需要配表情时优先使用表情包，只有没有合适表情包时才使用普通 emoji。"
    output_limit = "每次正文输出最多1个表情包；动态指令和发送工具合计遵守此限制。"
    assert text.startswith(usage_guidance)
    assert output_limit in text
    assert "不必每次回复都发送，也不为配图打断正常表达" in text
    assert "不是外部工具调用" in text
    assert "无须先调用 catalog、query 或 send" in text
    assert "请求的标签必须全部包含于候选标签" in text
    assert item["category"] in text and item["tags"][0] in text
    assert item["id"] not in text and "sha256" not in text
    cache = library._vocabulary_cache
    assert library.prompt_for(message_event("prompt-again")) == text
    assert library._vocabulary_cache is cache
    reopened = MemeLibraryService(library.root.parent, channel_enabled=lambda event: True)
    _mutate(reopened, "category.update", id=item["category_id"], name="renamed")
    assert "renamed" in library.prompt_for(message_event("prompt-changed"))
    revision = library._vocabulary_cache[0]
    categories = [f"情绪分类{index:03d}" for index in range(100)]
    tags = [f"场景标签{index:03d}" for index in range(100)]
    library._vocabulary_cache = (revision, categories, tags)
    complete = library.prompt_for(message_event("prompt-large"))
    assert complete.startswith(usage_guidance)
    assert output_limit in complete
    assert "未展开" not in complete
    assert json.dumps(categories, ensure_ascii=False) in complete
    assert json.dumps(tags, ensure_ascii=False) in complete
    assert "无须先调用 catalog、query 或 send" in complete
    for key in ("category", "tags", "id"):
        assert f"/表情 {library.freeze_profile()[key]}：" in complete


@pytest.mark.parametrize("large_catalog", [False, True])
def test_runner_uses_actual_vocabulary_without_tool_rounds_and_refreshes_next_prompt(library, tmp_path, large_catalog):
    from .test_agent_runner import build_runtime, final_output, wait_until

    item = _import(library)
    tag = item["tags"][0]
    vocabulary_names = []
    if large_catalog:
        for index in range(20):
            category_name = f"完整分类{index:02d}" + "动态" * 12
            tag_name = f"完整标签{index:02d}" + "场景" * 12
            _mutate(library, "category.create", name=category_name)
            _mutate(library, "tag.create", name=tag_name)
            catalog = library.catalog()
            category_id = next(value["id"] for value in catalog["categories"] if value["name"] == category_name)
            tag_id = next(value["id"] for value in catalog["tags"] if value["name"] == tag_name)
            _import(library, color=(index, 40, 180), category_id=category_id, tag_ids=[tag_id])
            vocabulary_names.extend((category_name, tag_name))
        assert len(json.dumps(vocabulary_names, ensure_ascii=False).encode("utf-8")) > 2048
    profile = {"prefix": "/mood", "category": "kind", "tags": "with", "id": "key", "separator": ";"}
    runtime, gateway, recorder, runner, _ = build_runtime(tmp_path / "runtime", [
        final_output(f"before\n/表情 标签：{tag}\nafter"),
        final_output("before\n/mood with：fresh-tag\nafter"),
    ])
    runner._meme_library = library
    runner._prompt_manager._meme_library = library
    runtime.start()
    try:
        for index in range(2):
            if index:
                _mutate(library, "tag.update", id=item["tag_ids"][0], name="fresh-tag")
                _mutate(library, "command.update", profile=profile)
            submitted = runtime.submit_event(message_event(f"actual-meme-{index}"))
            wait_until(lambda: runtime.get_run(submitted.run_id).status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED})
            run = runtime.get_run(submitted.run_id)
            assert run.status == HubRunStatus.COMPLETED, (run.failure_code, run.failure_message)
            response = runtime.get_response(timeout=1)
            assert [part.kind for part in response.items] == ["text", "attachment", "text"]
            assert response.items[0].text == "before\n" and response.items[2].text == "after"
            assert response.items[1].attachment.metadata["meme"]["id"] == item["id"]
        assert len(gateway.requests) == 2
        first_prompt, fresh_prompt = [request.input.messages[0].content[0].text for request in gateway.requests]
        assert tag in first_prompt and "/表情 标签：" in first_prompt
        assert "fresh-tag" not in first_prompt and "/mood with：" not in first_prompt
        assert "fresh-tag" in fresh_prompt and "/mood with：" in fresh_prompt
        assert all(name in first_prompt and name in fresh_prompt for name in vocabulary_names)
        assert "不是外部工具调用" in first_prompt
        assert recorder.requests == recorder.results == []
        assert all(not any(part.kind == "tool_call" for part in output.items) for _, _, output, _ in recorder.model_outputs)
    finally:
        runtime.stop()


def test_catalog_mutations_merge_controlled_tags_and_export_original_mapping(library):
    catalog = library.catalog()
    first, second = catalog["tags"][:2]
    item = _import(library, tag_ids=[first["id"], second["id"]])
    _mutate(library, "tag.merge", id=first["id"], target_id=second["id"])
    assert library.query(meme_id=item["id"])["items"][0]["tag_ids"] == [second["id"]]
    with zipfile.ZipFile(io.BytesIO(library.export_archive())) as archive:
        manifest = json.loads(archive.read("catalog.json"))
        assert archive.read(manifest["items"][0]["original_file"]) == _image()


def test_tools_have_formal_package_and_read_tools_never_publish(library):
    item = _import(library)
    registrations = MemeCapabilityProvider(library).load()
    assert {entry.definition.capability_id for entry in registrations} == {f"beichen.memes.{name}" for name in ("catalog", "query", "inspect", "import", "manage", "send")}
    for entry in registrations:
        definition = entry.definition
        assert package_id_for_capability(definition.capability_id) == PACKAGE_ID
        assert metadata_for_capability(definition)["package_id"] == PACKAGE_ID
        assert definition.llm_name == definition.capability_id.replace(".", "_")
        assert definition.input_schema["additionalProperties"] is False
        if definition.side_effect == CapabilitySideEffect.READ:
            result = entry.handler.execute({"meme_id": item["id"]} if definition.llm_name.endswith("inspect") else {}, SimpleNamespace())
            assert "_response_attachments" not in result
            if definition.llm_name.endswith("inspect"):
                assert result["status"] == "preview_unavailable"
    manage = next(entry for entry in registrations if entry.definition.llm_name.endswith("manage"))
    decision = manage.guard.evaluate(SimpleNamespace(arguments={"operation": "item.delete", "confirm": True}), manage.definition, SimpleNamespace())
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    send = next(entry.definition for entry in registrations if entry.definition.llm_name.endswith("send"))
    assert "每次正文输出最多1个表情包；动态指令和发送工具合计遵守此限制。" in send.description
    assert "默认小版本" in send.description and "仅明确需要原图时选original" in send.description
    assert "prepared不代表已送达" in send.description


@pytest.mark.parametrize("projected", [False, True])
@pytest.mark.parametrize("locator_kind", [AttachmentLocatorKind.BASE64, AttachmentLocatorKind.LOCAL_PATH])
def test_import_tool_only_accepts_current_managed_attachment_and_send_current_target(library, tmp_path, projected, locator_kind):
    from .test_prompt_source_provenance import _projection

    registrations = {entry.definition.llm_name: entry for entry in MemeCapabilityProvider(library).load()}
    source = tmp_path / "current-image.png"
    source.write_bytes(_image())
    attachment = AttachmentReference(
        media_type=AttachmentMediaType.IMAGE, mime_type="image/png", size_bytes=len(_image()),
        locators=[AttachmentLocator(kind=locator_kind, value=str(source) if locator_kind == AttachmentLocatorKind.LOCAL_PATH else base64.b64encode(_image()).decode())],
    )
    event = message_event("attachment")
    event = event.model_copy(update={"payload": event.payload.model_copy(update={"content": [AttachmentContentPart(attachment=attachment)]})})
    context = SimpleNamespace(trigger_event=event, reply_target=event.reply_target, current_execution_id="execution-one")
    catalog = library.catalog()
    adapter = CurrentContentAdapter()
    message = adapter.to_projected_user_message(_projection(event), source_event=event) if projected else adapter.to_user_message(event)
    manifest = json.loads(message.content[-1].text.removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
    visible_attachment = manifest["attachments"][0]
    arguments = {"attachment_id": visible_attachment["attachment_id"], "name": "current", "category_id": catalog["categories"][0]["id"], "expected_revision": catalog["revision"]}
    with pytest.raises(HubRuntimeError, match="只能导入当前消息"):
        registrations["beichen_memes_import"].handler.execute({**arguments, "attachment_id": visible_attachment["part_id"]}, context)
    item = registrations["beichen_memes_import"].handler.execute(arguments, context)["item"]
    context.trigger_event = None
    with pytest.raises(HubRuntimeError):
        registrations["beichen_memes_import"].handler.execute(arguments, context)
    with pytest.raises(HubRuntimeError):
        registrations["beichen_memes_send"].handler.execute({"meme_id": item["id"], "idempotency_key": "send"}, context)
    context.trigger_event = event
    result = registrations["beichen_memes_send"].handler.execute({"meme_id": item["id"], "idempotency_key": "send"}, context)
    assert len(result["_response_attachments"]) == 1


class _Responder:
    def __init__(self):
        self.result = None
        self.failure = None
        self.events = []

    def complete(self, value):
        self.result = value

    def fail(self, code, **_kwargs):
        self.failure = code

    def event(self, name, value):
        self.events.append((name, value))


def _picker(library, operation, payload):
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = SimpleNamespace(meme_library=library)
    responder = _Responder()
    runtime._handle_meme_picker(SimpleNamespace(operation=f"meme_library.{operation}", payload=payload, request_id="native-picker-request"), responder)
    return responder


def test_picker_is_read_only_filtered_and_only_prepare_contains_private_source(library):
    first, second = _import(library), _import(library, "blue")
    _mutate(library, "item.update", id=second["id"], enabled=False)
    result = _picker(library, "query", {}).result
    assert [item["id"] for item in result["items"]] == [first["id"]]
    assert "local_path" not in json.dumps(result)
    assert result["items"][0]["small"]["animated"] is False
    prepared = _picker(library, "prepare", {"id": first["id"]}).result
    assert prepared["attachment"]["locators"][0]["kind"] == "local_path"
    assert "_response_attachments" not in prepared
    assert _picker(library, "prepare", {"id": second["id"]}).failure == "beichen.memes.not_available"
    with library._db() as db:
        assert db.execute("SELECT count(*) FROM selections").fetchone()[0] == 0


@pytest.mark.parametrize("operation,payload", [
    ("query", {"limit": True}), ("query", {"limit": 31}),
    ("query", {"query": {}}), ("query", {"include_deleted": True}),
    ("prepare", {"id": []}), ("prepare", {"id": "missing", "path": "C:/secret"}),
])
def test_picker_rejects_untrusted_parameters(library, operation, payload):
    assert _picker(library, operation, payload).failure.startswith("beichen.memes.")


def test_napcat_only_marks_managed_memes_and_keeps_text_image_text(library):
    item = _import(library)
    attachment = _select(library, item)
    connector = NapCatQQConnector()
    connector.meme_asset_reader = library.read_outgoing
    action = StandardOutputAction(
        case_id="run_00000000000000000000000000000000", connector_id="napcat.qq.main",
        target=StandardTarget(kind=StandardTargetKind.GROUP_SESSION, target_id="10001", address={"group_id": "10001"}),
        output_type=OutputType.SEND_MULTIMODAL,
        payload_parts=[PayloadPart(part_type=PayloadPartType.TEXT, content="before"), PayloadPart(part_type=PayloadPartType.IMAGE, attachment=attachment), PayloadPart(part_type=PayloadPartType.TEXT, content="after")],
    )
    message = connector.onebot_actions_from_output(action)[0]["params"]["message"]
    assert [part["type"] for part in message] == ["text", "image", "text"]
    assert message[1]["data"]["sub_type"] == 1
    assert base64.b64decode(message[1]["data"]["file"].removeprefix("base64://")) == _image()
    assert "base64://" not in action.model_dump_json()
    connector.meme_enabled = lambda: False
    with pytest.raises(ValueError, match="channel_disabled"):
        connector.onebot_actions_from_output(action)
    ordinary = attachment.model_copy(update={"metadata": {}})
    assert "sub_type" not in connector._output_part_segments(PayloadPart(part_type=PayloadPartType.IMAGE, attachment=ordinary))[0]["data"]


def test_framework_and_qq_switches_default_on_and_persist_independently(tmp_path):
    framework = FrameworkSettingsStore(tmp_path / "framework.json")
    qq = NapCatSettingsStore(tmp_path / "qq.json", route_provider=lambda: [])
    assert framework.load().meme_enabled is True
    assert qq.load().reply.meme_enabled is True
    current = framework.load()
    framework.update({"expected_revision": current.revision, "group_require_trigger": current.group_require_trigger, "group_regex_triggers": current.group_regex_triggers, "meme_enabled": False})
    assert FrameworkSettingsStore(tmp_path / "framework.json").load().meme_enabled is False
    assert qq.load().reply.meme_enabled is True
    qq.update({"reply": {"meme_enabled": False}})
    assert NapCatSettingsStore(tmp_path / "qq.json", route_provider=lambda: []).load().reply.meme_enabled is False


def test_native_attachment_stable_id_and_history_blocks_roundtrip(library, tmp_path):
    attachment = _select(library, _import(library))
    responder = _Responder()
    emitted = _emit_response_item(responder, {"kind": "attachment", "attachment": attachment.model_dump(mode="json")})
    assert emitted["attachment"]["attachment_id"] == attachment.attachment_id
    public = history_attachment(emitted["attachment"])
    assert "locators" not in public
    store = ConversationHistoryStore(tmp_path / "history")
    blocks = [{"kind": "text", "text": "before"}, {"kind": "attachment", "attachment_id": attachment.attachment_id}, {"kind": "text", "text": "after"}]
    store.record_message(workspace_id="workspace", actor_id="actor", session_id="session", message_id="request:assistant", request_id="request", role="assistant", text="beforeafter", attachments=[public], blocks=blocks, created_at_unix_ms=1000)
    assert store.list_messages(workspace_id="workspace", actor_id="actor", session_id="session")["messages"][0]["blocks"] == blocks


def test_per_image_tag_limit_matches_memory_and_tool_schema(library):
    tags = [_mutate(library, "tag.create", name=f"controlled-{index}")["id"] for index in range(65)]
    item = _import(library, tag_ids=tags[:64])
    assert len(item["tags"]) == 64
    with pytest.raises(MemeLibraryError) as error:
        _import(library, "blue", tag_ids=tags)
    assert error.value.code == "too_many_tags"
    with pytest.raises(MemeLibraryError) as error:
        _mutate(library, "item.update", id=item["id"], tag_ids=tags)
    assert error.value.code == "too_many_tags"
    assert len(library.query(meme_id=item["id"])["items"][0]["tags"]) == 64
    definitions = {entry.definition.llm_name: entry.definition for entry in MemeCapabilityProvider(library).load()}
    for name in ("import", "manage"):
        assert definitions[f"beichen_memes_{name}"].input_schema["properties"]["tag_ids"]["maxItems"] == 64
    assert "maxItems" not in definitions["beichen_memes_query"].input_schema["properties"]["tag_ids"]


def test_native_meme_bypasses_only_generic_model_roots_not_snapshot_ownership(library, tmp_path):
    from core.llm_core.artifacts import ArtifactError, ArtifactManager
    from core.llm_core.contracts import MediaSettings

    uploads = tmp_path / "uploads"
    uploads.mkdir()
    manager = ArtifactManager(MediaSettings(allowed_local_roots=[str(uploads)], artifact_dir=str(tmp_path / "artifacts")))
    attachment = _select(library, _import(library))
    value = {"kind": "attachment", "attachment": attachment.model_dump(mode="json")}
    with pytest.raises(ArtifactError, match="outside allowed roots"):
        _emit_response_item(_Responder(), value, artifact_manager=manager)
    emitted = _emit_response_item(_Responder(), value, artifact_manager=manager, meme_library=library)
    assert emitted["attachment"]["locators"][0]["temporary"] is False
    assert emitted["attachment"]["locators"][0]["value"] == str(library.outgoing_path(attachment))
    forged = attachment.model_copy(update={"locators": [AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(uploads / "not-a-meme.png"), temporary=False)]})
    with pytest.raises(MemeLibraryError) as error:
        _emit_response_item(_Responder(), {"kind": "attachment", "attachment": forged.model_dump(mode="json")}, artifact_manager=manager, meme_library=library)
    assert error.value.code == "invalid_asset"
    assert manager.allowed_roots == [uploads.resolve()]


def test_native_conversation_real_artifact_roots_preserve_order_and_frozen_history(tmp_path, monkeypatch, native_meme_store_binary):
    from core.beichen_hub.agent import runner as runner_module
    from core.beichen_hub.contracts import AssistantMessageItem, ModelNextAction, ModelOutput
    from core.beichen_hub.sidecar import SidecarRoots
    from .test_sidecar_application import (
        CaptureResponder, _pin_test_primary_chat, _TrustedActivityHostGateway,
        conversation_request, resource_fixture,
    )

    person = "1" * 64
    roots = SidecarRoots.resolve(str(tmp_path / "beichen" / person), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    store = NativeMemeStore(native_meme_store_binary, roots.data_root.parent)
    class Host(_TrustedActivityHostGateway):
        def request(self, **values):
            if values["operation"] == "beichen.memes.snapshot.query":
                result = store.request(operation="resume", person=person, request=values["payload"], now=100)
                if result is None:
                    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
                    raise SidecarHostGatewayError("beichen.memes.snapshot_not_found")
                return result
            if values["operation"] == "beichen.memes.snapshot.freeze":
                return store.request(operation="freeze", person=person, request=values["payload"], now=100)
            return super().request(**values)
    runtime.start(host_gateway=Host())
    try:
        library = runtime.application.meme_library
        item = _import(library)
        monkeypatch.setattr(runner_module, "adapt_chat_invocation", lambda invocation: ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[AssistantMessageItem(content=f"before\n/表情 编号：{item['id']}\nafter")],
            next_action=ModelNextAction.FINAL,
        ))
        original_roots = list(runtime.application.llm_core_runtime.artifacts.allowed_roots)
        assert library.root / "outgoing" not in original_roots
        for index in range(2):
            responder = CaptureResponder()
            runtime.handle(conversation_request(f"native-meme-{index}"), responder, threading.Event())
            assert responder.failure is None
            assert responder.result["status"] == "completed"
            visible = [value for name, value in responder.events if name == "delta" and value.get("kind") in {"text", "attachment"}]
            assert [value["kind"] for value in visible] == ["text", "attachment", "text"]
            assert visible[1]["attachment"]["locators"][0]["temporary"] is True
            assert not list((library.root / "outgoing").iterdir())
            if index == 0:
                _mutate(library, "category.update", id=item["category_id"], name="renamed-after-send")
        messages = runtime.conversation_history.list_messages(workspace_id="workspace-01", actor_id="person-01", session_id="session-01")["messages"]
        replies = [message for message in messages if message["role"] == "assistant"]
        assert len(replies) == 2
        assert replies[0]["attachments"][0]["attachment_id"] != replies[1]["attachments"][0]["attachment_id"]
        assert replies[0]["attachments"][0]["metadata"]["meme"]["category"] == item["category"]
        assert replies[1]["attachments"][0]["metadata"]["meme"]["category"] == "renamed-after-send"
        assert [block["kind"] for block in replies[0]["blocks"] if block["kind"] != "progress"] == ["text", "attachment", "text"]
        assert runtime.application.llm_core_runtime.artifacts.allowed_roots == original_roots
    finally:
        runtime.stop()
        store.close()


def test_attachment_identity_freezes_public_metadata_without_duplicating_blob(library):
    item = _import(library)
    original = _select(library, item, key="frozen-send")
    variants = [original]
    assert _select(library, item, key="unchanged-send") == original
    changes = [
        ("category.update", {"id": item["category_id"], "name": "new-category"}),
        ("tag.update", {"id": item["tag_ids"][0], "name": "new-tag"}),
        ("item.update", {"id": item["id"], "name": "new-name"}),
    ]
    for index, (operation, payload) in enumerate(changes):
        _mutate(library, operation, **payload)
        changed = _select(library, item, key=f"changed-send-{index}")
        assert changed.attachment_id not in {value.attachment_id for value in variants}
        assert changed.metadata["sha256"] == original.metadata["sha256"]
        assert changed.locators == original.locators
        assert _select(library, item, key="frozen-send") == original
        variants.append(changed)
    assert len(list((library.root / "outgoing").iterdir())) == 1
    _mutate(library, "item.trash", id=item["id"])
    _mutate(library, "item.delete", id=item["id"], confirm=True)
    for attachment in variants:
        assert library.read_outgoing(attachment) == _image()
    assert _select(library, item, key="frozen-send") == original


def test_native_prepare_uses_real_submitted_store_and_desktop_qq_reader_after_library_delete(native_library):
    library, store = native_library
    item = _import(library)
    attachment = library.prepare_attachment(item["id"], native_request_id="native-draft-1")
    assert attachment.locators[0].temporary is True
    assert "submitted-media" in attachment.locators[0].value
    assert not list((library.root / "outgoing").iterdir())
    assert store.request(operation="holds", person=library.root.parent.name, now=101) == []
    _mutate(library, "item.trash", ids=[item["id"]])
    _mutate(library, "item.delete", ids=[item["id"]], confirm=True)
    assert not list((library.root / "originals").iterdir())
    assert not list((library.root / "small").iterdir())
    assert library.read_outgoing(attachment) == _image()
    connector = NapCatQQConnector()
    connector.meme_asset_reader = library.read_outgoing
    segment = connector._output_part_segments(PayloadPart(part_type=PayloadPartType.IMAGE, attachment=attachment))[0]
    assert base64.b64decode(segment["data"]["file"].removeprefix("base64://")) == _image()
    assert segment["data"]["sub_type"] == 1
    forged = attachment.model_copy(update={"locators": [AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(library.root / "originals" / attachment.metadata["sha256"]), temporary=True)]})
    with pytest.raises(MemeLibraryError, match="原生签发"):
        library.read_outgoing(forged)
    assert library.prepare_attachment(item["id"], native_request_id="native-draft-1") == attachment
    with pytest.raises(RuntimeError, match="ReferenceRejected"):
        store.request(operation="resolve", person=library.root.parent.name, snapshot=attachment.metadata["_native_snapshot_v2"], now=1_800_100)


def test_native_lost_ack_replays_original_selection_and_snapshot_not_a_new_candidate(native_library, monkeypatch):
    library, store = native_library
    original = _import(library)
    event = message_event("lost-snapshot-ack")
    context = _native_context(event)
    materializer = library._snapshot_materializer
    issued = []
    def lose_ack(request):
        result = materializer(request)
        issued.append(result)
        if len(issued) == 1:
            raise RuntimeError("synthetic lost ACK")
        return result
    monkeypatch.setattr(library, "_snapshot_materializer", lose_ack)
    selector = {"mode": "category", "values": [original["category"]]}
    with pytest.raises(RuntimeError, match="lost ACK"):
        library.select(selector, selection_key="original-selection", event=event, producer_context=context)
    with library._db() as db:
        pending = json.loads(db.execute("SELECT attachment_json FROM selections WHERE selection_key='original-selection'").fetchone()[0])
    assert pending["metadata"]["_native_snapshot_request_v2"]["request_id"] == issued[0]["snapshot_ref"]["request_id"]
    _import(library, "blue")
    _mutate(library, "item.trash", ids=[original["id"]])
    _mutate(library, "item.delete", ids=[original["id"]], confirm=True)
    replay = library.select(selector, selection_key="original-selection", event=event, producer_context=context).attachment
    assert replay.metadata["meme"]["id"] == original["id"]
    assert replay.metadata["_native_snapshot_v2"] == issued[0]["snapshot_ref"] == issued[1]["snapshot_ref"]
    assert library.read_outgoing(replay) == _image()
    assert not list((library.root / "outgoing").iterdir())
    holds = store.request(operation="holds", person=library.root.parent.name, now=99_999_999)
    assert len(holds) == 1 and holds[0]["run_id"] == str(context.run_state.run_id)


def test_native_context_and_unavailable_materializer_never_fall_back_to_permanent_outgoing(native_library, monkeypatch):
    library, _store = native_library
    item = _import(library)
    event = message_event("native-context")
    selector = {"mode": "id", "values": [item["id"]]}
    for forged in (None, {"run_id": "forged"}, SimpleNamespace(run_id="forged", trigger_event=event)):
        with pytest.raises(MemeLibraryError, match="真实任务上下文"):
            library.select(selector, selection_key="forged", event=event, producer_context=forged)
    def unavailable(request):
        raise RuntimeError("native owner offline")
    monkeypatch.setattr(library, "_snapshot_materializer", unavailable)
    with pytest.raises(RuntimeError, match="owner offline"):
        library.select(selector, selection_key="native-offline", event=event, producer_context=_native_context(event))
    assert not list((library.root / "outgoing").iterdir())
    with library._db() as db:
        assert db.execute("SELECT count(*) FROM selections").fetchone()[0] == 1


def test_library_delete_cannot_cross_the_native_freeze_lock(native_library, monkeypatch):
    library, _store = native_library
    item = _import(library)
    entered, release, delete_entered, deleted = (threading.Event() for _ in range(4))
    original = library._snapshot_materializer
    attachments, errors = [], []
    def freeze(request):
        entered.set()
        assert release.wait(5)
        return original(request)
    monkeypatch.setattr(library, "_snapshot_materializer", freeze)
    def prepare():
        try:
            attachments.append(library.prepare_attachment(item["id"], native_request_id="locked-native-draft"))
        except BaseException as error:
            errors.append(error)
    def delete():
        try:
            delete_entered.set()
            _mutate(library, "item.trash", id=item["id"])
            _mutate(library, "item.delete", id=item["id"], confirm=True)
            deleted.set()
        except BaseException as error:
            errors.append(error)
    preparing = threading.Thread(target=prepare)
    deleting = threading.Thread(target=delete)
    preparing.start()
    assert entered.wait(5)
    deleting.start()
    assert delete_entered.wait(5)
    try:
        assert not deleted.wait(0.05), "library mutation must wait for native durable freeze"
    finally:
        release.set()
        preparing.join(10)
        deleting.join(10)
    assert not errors and not preparing.is_alive() and not deleting.is_alive()
    assert deleted.is_set() and len(attachments) == 1
    assert library.read_outgoing(attachments[0]) == _image()


def test_cold_native_query_uses_authenticated_parent_and_original_marker_without_restarting_run(native_library, monkeypatch):
    from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
    library, store = native_library
    item = _import(library)
    event = message_event("cold-native-query")
    requests = []
    original = library._snapshot_materializer
    def freeze(request):
        requests.append(request)
        return original(request)
    monkeypatch.setattr(library, "_snapshot_materializer", freeze)
    attachment = library.select({"mode": "id", "values": [item["id"]]}, selection_key="original-cold-selection",
                                event=event, producer_context=_native_context(event)).attachment
    original_holds = store.request(operation="holds", person=library.root.parent.name, now=101)
    calls = []
    class NativeQueryGateway:
        def request(self, **values):
            calls.append(values)
            assert values["parent_request_id"] == "authenticated-native-parent"
            assert values["operation"] == "beichen.memes.snapshot.query"
            result = store.request(operation="resume", person=library.root.parent.name, request=values["payload"], now=102)
            if result is None:
                raise SidecarHostGatewayError("beichen.memes.snapshot_not_found")
            return result
    bridge = _SidecarYichenHostBridge(NativeQueryGateway())
    waits = []
    def native_ready(*, timeout):
        waits.append(timeout)
        bridge.install_connector_ingress("authenticated-native-parent")
        return True
    monkeypatch.setattr(bridge._connector_ready, "wait", native_ready)
    result = bridge.query_meme_snapshot(str(_native_context(event).run_state.run_id), requests[0])
    assert result["snapshot_ref"] == attachment.metadata["_native_snapshot_v2"]
    assert bridge._run_parents == {} and bridge._connector_run_authorities == {}
    assert waits == [30]
    assert store.request(operation="holds", person=library.root.parent.name, now=103) == original_holds
    missing = {**requests[0], "attachment_id": "att_" + "e" * 32}
    with pytest.raises(SidecarHostGatewayError, match="snapshot_not_found"):
        bridge.query_meme_snapshot(str(_native_context(event).run_state.run_id), missing)
    assert len(calls) == 2 and store.request(operation="holds", person=library.root.parent.name, now=104) == original_holds


def test_outgoing_native_retention_requires_original_run_session_and_tool_roots(native_library):
    from core.beichen_hub.contracts import HubRunStatus
    from core.beichen_hub.framework_media_retention import read_media_retention
    from .test_framework_media_retention import fixture
    library, store = native_library
    item = _import(library)
    event = message_event("outgoing-retention")
    library.select({"mode": "id", "values": [item["id"]]}, selection_key="retention", event=event, producer_context=_native_context(event))
    request = store.request(operation="holds", person=library.root.parent.name, now=101)[0]
    service, _ = fixture(HubRunStatus.COMPLETED)
    service.application.meme_library = library
    record = service.application.runtime.get_run_record("run-original")
    record.state.run_id = request["run_id"]
    service.application.runtime.get_run_record = lambda run: record if run == request["run_id"] else (_ for _ in ()).throw(KeyError(run))
    session = {"exists": True, "leased": False, "payload_bytes": 10, "pending": False,
               "pending_tool_deliveries": False, "model_result_recovery_required": False,
               "pending_formal_delivery": False, "formal_material_checkpoint_required": False}
    state = service.application.runtime_state
    state.agent_sessions.formal_artifact_recovery_metadata = lambda run, **kwargs: session
    assert read_media_retention(service, request)["releasable"] is True
    for root in ("pending", "pending_tool_deliveries", "model_result_recovery_required", "pending_formal_delivery", "formal_material_checkpoint_required"):
        session[root] = True
        assert read_media_retention(service, request)["releasable"] is False
        session[root] = False
    state.tool_executions.release_blockers_for_runs = lambda runs: ("original-tool-unsettled",)
    assert read_media_retention(service, request)["releasable"] is False
    assert store.request(operation="holds", person=library.root.parent.name, now=99_999_999) == [request]
    for field in ("run_id", "tool_execution_id", "snapshot_id", "request_id", "attachment_id", "sha256"):
        with pytest.raises((ValueError, KeyError)):
            read_media_retention(service, {**request, field: "a" * (32 if field == "snapshot_id" else 64)})
    state.tool_executions.release_blockers_for_runs = lambda runs: ()
    evidence = read_media_retention(service, request)
    assert evidence["version"] == 2 and evidence["releasable"] is True
    store.request(operation="release", person=library.root.parent.name, hold=request, now=99_999_999)
    assert store.request(operation="holds", person=library.root.parent.name, now=100_000_000) == []
