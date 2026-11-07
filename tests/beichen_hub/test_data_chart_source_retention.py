from __future__ import annotations

import base64
from copy import deepcopy
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
import struct
import time
from types import SimpleNamespace
import zlib

from PIL import Image
import pytest

from core.beichen_hub.contracts import AttachmentReference, HubRunStatus, ResponseAttachmentItem
from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.data_chart_toolkit.source_registry import (
    ChartSourceRegistry, DEFAULT_SOURCE_RETENTION_MS, inspect_png,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.framework_channel import FRAMEWORK_OPERATIONS, FrameworkChannelService
from core.beichen_hub.framework_content import content_bundle
from core.beichen_hub.framework_media_retention import read_media_retention


def png_bytes(color=(10, 80, 200, 255)):
    stream = BytesIO()
    Image.new("RGBA", (3, 2), color).save(stream, format="PNG")
    return stream.getvalue()


def registry_at(tmp_path, *, run_id="run-original", legacy=False):
    work = tmp_path / sha256(run_id.encode()).hexdigest()
    work.mkdir()
    if legacy:
        (work / "historical.txt").write_text("unregistered", encoding="utf-8")
    registry = ChartSourceRegistry(work, run_id, now_ms=100, create=True)
    return registry, work


def register_image(registry, *, relative="outputs/session/chart.png", tool="tool-original"):
    path = registry.work / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(png_bytes())
    return registry.image(relative, "chart", inspect_png(path), tool)


def materialize_record(registry, record, relative="outputs/session/chart.png"):
    retention = {"version": 2, "kind": "generated_chart", "run_id": registry.run_id,
                 "tool_execution_id": record["tool_execution_id"], "request_id": record["request_id"],
                 "snapshot_id": "c" * 32, "attachment_id": record["attachment"]["attachment_id"],
                 "sha256": record["attachment"]["metadata"]["sha256"]}
    registry.materialized(relative, record["attachment"], retention)
    return retention


def test_complete_png_metadata_describes_exact_unmodified_bytes(tmp_path):
    source = tmp_path / "chart.png"
    raw = png_bytes()
    source.write_bytes(raw)
    assert inspect_png(source) == {"sha256": sha256(raw).hexdigest(), "width": 3, "height": 2,
                                   "animated": False, "size_bytes": len(raw)}
    assert source.read_bytes() == raw


@pytest.mark.parametrize("raw", [
    b"\x89PNG\r\n\x1a\n",
    png_bytes()[:-12],
    base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVZkAAAAASUVORK5CYII="),
])
def test_png_magic_does_not_substitute_for_complete_decode(tmp_path, raw):
    source = tmp_path / "chart.png"
    source.write_bytes(raw)
    with pytest.raises(HubRuntimeError, match="complete valid PNG"):
        inspect_png(source)


@pytest.mark.parametrize("dimensions", [(16_385, 1), (9000, 8000)])
def test_publication_geometry_limit_is_checked_before_decoding_pixels(tmp_path, dimensions):
    raw = bytearray(png_bytes())
    raw[16:24] = struct.pack(">II", *dimensions)
    raw[29:33] = struct.pack(">I", zlib.crc32(raw[12:29]) & 0xFFFFFFFF)
    source = tmp_path / "chart.png"
    source.write_bytes(raw)
    with pytest.raises(HubRuntimeError) as captured:
        inspect_png(source)
    assert captured.value.code == "data_chart.image_limit"


def test_animation_flag_is_observed_not_fabricated(tmp_path):
    stream = BytesIO()
    first = Image.new("RGBA", (3, 2), "red")
    first.save(stream, format="PNG", save_all=True,
               append_images=[Image.new("RGBA", (3, 2), "green")], duration=100)
    source = tmp_path / "chart.png"
    source.write_bytes(stream.getvalue())
    assert inspect_png(source)["animated"] is True


def test_png_byte_budget_is_bounded_before_decode(tmp_path, monkeypatch):
    from core.beichen_hub.data_chart_toolkit import source_registry
    assert source_registry.MAX_IMAGE_BYTES == 32 * 1024 * 1024
    source = tmp_path / "chart.png"
    source.write_bytes(png_bytes())
    monkeypatch.setattr(source_registry, "MAX_IMAGE_BYTES", source.stat().st_size - 1)
    with pytest.raises(HubRuntimeError) as captured:
        inspect_png(source)
    assert captured.value.code == "data_chart.image_limit"


def test_same_registered_source_keeps_first_attachment_request_and_tool(tmp_path):
    registry, work = registry_at(tmp_path)
    first = register_image(registry)
    second = registry.image("outputs/session/chart.png", "chart",
                            inspect_png(work / "outputs/session/chart.png"), "tool-later")
    assert second == first
    reopened = ChartSourceRegistry(work, "run-original", now_ms=500)
    assert reopened.state["images"]["outputs/session/chart.png"] == first


def test_changed_source_or_chart_identity_is_not_renamed_or_adopted(tmp_path):
    registry, work = registry_at(tmp_path)
    first = register_image(registry)
    source = work / "outputs/session/chart.png"
    with pytest.raises(HubRuntimeError) as captured:
        registry.image("outputs/session/chart.png", "another", inspect_png(source), "tool-later")
    assert captured.value.code == "data_chart.source_conflict"
    source.write_bytes(png_bytes((200, 50, 10, 255)))
    with pytest.raises(HubRuntimeError):
        registry.image("outputs/session/chart.png", "chart", inspect_png(source), "tool-later")
    assert registry.state["images"]["outputs/session/chart.png"] == first


def test_only_confirmed_same_execution_and_input_can_reuse_output(tmp_path):
    registry, _ = registry_at(tmp_path)
    registry.completed("tool-original", "a" * 64, {"status": "completed", "images": []})
    assert registry.resume_completed("tool-original", "a" * 64)["status"] == "completed"
    assert registry.resume_completed("tool-later", "a" * 64) is None
    with pytest.raises(HubRuntimeError):
        registry.resume_completed("tool-original", "b" * 64)


@pytest.mark.parametrize("probe", [lambda run: False, lambda run: None,
                                   lambda run: (_ for _ in ()).throw(OSError("unknown run"))])
def test_active_or_unknown_original_owner_never_starts_source_expiry(tmp_path, probe):
    registry, _ = registry_at(tmp_path)
    record = register_image(registry)
    materialize_record(registry, record)
    assert registry.maintain(probe, now_ms=1000)["status"] == "protected"
    assert registry.state["released_at_unix_ms"] is None


def test_unconfirmed_freeze_and_historical_unregistered_scope_are_protected(tmp_path):
    registry, work = registry_at(tmp_path)
    register_image(registry)
    assert registry.maintain(lambda run: True, now_ms=1000)["status"] == "protected"
    other = tmp_path / "legacy"
    other.mkdir()
    legacy, legacy_work = registry_at(other, legacy=True)
    assert legacy.maintain(lambda run: True, now_ms=1000)["status"] == "protected"
    assert (legacy_work / "historical.txt").exists()
    assert (work / "outputs/session/chart.png").exists()


def test_seven_day_expiry_is_not_renewed_by_repeated_owner_read_or_release(tmp_path):
    registry, work = registry_at(tmp_path)
    record = register_image(registry)
    retention = materialize_record(registry, record)
    registry.completed("tool-original", "a" * 64, {"images": [{"id": "chart"}]})
    assert DEFAULT_SOURCE_RETENTION_MS == 604_800_000
    assert registry.maintain(lambda run: True, now_ms=1000)["status"] == "waiting"
    assert registry.owns_retention(retention) is True
    assert registry.owns_retention({**retention, "tool_execution_id": "another"}) is False
    assert registry.maintain(lambda run: True, now_ms=2000)["status"] == "waiting"
    assert registry.state["released_at_unix_ms"] == 1000
    assert registry.maintain(lambda run: True, now_ms=1000 + DEFAULT_SOURCE_RETENTION_MS)["removed"] == 1
    assert registry.state["operations"] == {}
    assert not (work / "outputs/session/chart.png").exists()
    with pytest.raises(HubRuntimeError) as captured:
        registry.resume_completed("tool-original", "a" * 64)
    assert captured.value.code == "data_chart.source_retired"


def test_no_image_session_and_disclosure_cleanup_leaves_unfamiliar_and_saved_files(tmp_path):
    registry, work = registry_at(tmp_path)
    session = work / "sessions/session.json"
    session.parent.mkdir()
    session.write_text('{"stage":"exited"}', encoding="utf-8")
    disclosure = work / "disclosure.jsonl"
    disclosure.write_text('{"action":"exit"}\n', encoding="utf-8")
    registry.observe_files(["sessions/session.json", "disclosure.jsonl"])
    unfamiliar = work / "not-registered.png"
    unfamiliar.write_bytes(png_bytes())
    saved = tmp_path / "user-saved.png"
    saved.write_bytes(png_bytes())
    registry.maintain(lambda run: True, now_ms=1000, retention_ms=100)
    assert registry.maintain(lambda run: True, now_ms=1100, retention_ms=100)["removed"] == 2
    assert not session.exists() and not disclosure.exists()
    assert unfamiliar.exists() and saved.exists()


@pytest.mark.parametrize("change", ["bytes", "hardlink", "identity"])
def test_changed_registered_file_protects_all_its_sources(tmp_path, change):
    registry, work = registry_at(tmp_path)
    source = work / "disclosure.jsonl"
    source.write_text("registered", encoding="utf-8")
    registry.observe_files(["disclosure.jsonl"])
    registry.maintain(lambda run: True, now_ms=1000, retention_ms=100)
    if change == "bytes":
        source.write_text("unfamiliar", encoding="utf-8")
    elif change == "hardlink":
        os.link(source, tmp_path / "saved-link.jsonl")
    else:
        replacement = work / "replacement"
        replacement.write_bytes(source.read_bytes())
        os.replace(replacement, source)
    assert registry.maintain(lambda run: True, now_ms=1100, retention_ms=100)["status"] == "protected"
    assert source.exists()


class ChartRunner:
    def __init__(self):
        self.calls = []
        self.images = []
        self.action = None
        self.failure = None
        self.output_scope = "session"
        self.partial_failure = False

    def run(self, command, **options):
        self.calls.append(options)
        images = []
        for chart_id in self.images:
            relative = f"outputs/{self.output_scope}/{chart_id}.png"
            source = options["cwd"] / relative
            source.parent.mkdir(parents=True, exist_ok=True)
            if not source.exists():
                source.write_bytes(png_bytes())
            receipt = source.with_suffix(".receipt.json")
            if not receipt.exists():
                receipt.write_text("{}", encoding="utf-8")
            images.append({"id": chart_id, "png": relative, "receipt": relative[:-4] + ".receipt.json"})
        if self.action is not None:
            (options["cwd"] / "sessions").mkdir(exist_ok=True)
            (options["cwd"] / "sessions/session.json").write_text(json.dumps({"stage": self.action}), encoding="utf-8")
            with (options["cwd"] / "disclosure.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"action": self.action}) + "\n")
        if self.failure is not None:
            failure, self.failure = self.failure, None
            raise failure
        if self.partial_failure:
            return SimpleNamespace(exit_code=0, stdout=json.dumps({"status": "failed", "completed": images,
                "error": {"code": "native/schema"}, "recovery": "Repair only the unfinished figure."}))
        return SimpleNamespace(exit_code=0, stdout=json.dumps({"images": images}))


class NativeChartOwner:
    def __init__(self, service):
        self.service = service
        self.calls = []
        self.lose_ack = False

    def __call__(self, request):
        self.calls.append(deepcopy(request))
        root = self.service.root.parent.parent
        media = request["media_ref"]
        transfer = sha256(f"{root.name}:{request['attachment_id']}:{media['sha256']}".encode()).hexdigest()[:32]
        target = root / "submitted-media" / f"{request['attachment_id']}--transfer-{transfer}--generated-chart.png"
        target.parent.mkdir(exist_ok=True)
        if not target.exists():
            source = self.service.root / request["source"]["scope"] / request["source"]["relative_path"]
            target.write_bytes(source.read_bytes())
        identity = ["yichen.conversation.generated-chart.v1", root.name, request["request_id"],
                    request["attachment_id"], media["sha256"]]
        ref = {"version": 1, "owner": identity[0], "person_id": root.name,
               "request_id": request["request_id"], "attachment_id": request["attachment_id"],
               "sha256": media["sha256"],
               "snapshot_id": sha256(json.dumps(identity, separators=(",", ":")).encode()).hexdigest()[:32]}
        if self.lose_ack:
            self.lose_ack = False
            raise OSError("synthetic lost freeze ACK")
        return {"version": 1, "generated_chart_ref": ref, "local_path": str(target)}


@pytest.fixture
def service_at(tmp_path):
    runtime_root = tmp_path / "runtime"
    runtime_root.mkdir()
    node, renderer = runtime_root / "node.exe", runtime_root / "renderer.exe"
    node.write_bytes(b"inert")
    renderer.write_bytes(b"inert")
    runner = ChartRunner()
    service = DataChartService(tmp_path / ("a" * 64) / "artifacts",
                               runtime=ChartRuntime(node, renderer, runtime_root), runner=runner,
                               clock_ms=lambda: 100)
    native = NativeChartOwner(service)
    service.bind_native_materializer(native)
    return service, runner, native


def context(tool="tool-original", run="run-original"):
    return SimpleNamespace(run_id=run, current_execution_id=tool, is_cancelled=lambda: False)


def test_lost_freeze_ack_reuses_confirmed_same_tool_output_without_rerender(service_at):
    service, runner, native = service_at
    runner.images = ["chart"]
    native.lose_ack = True
    with pytest.raises(OSError, match="lost freeze ACK"):
        service.execute("render", {"registration": {}}, context())
    result = service.execute("render", {"registration": {}}, context())
    assert len(runner.calls) == 1
    assert len(native.calls) == 2 and native.calls[0] == native.calls[1]
    attachment = result["_response_attachments"][0]
    assert attachment["attachment_id"] == native.calls[0]["attachment_id"]
    assert attachment["locators"][0]["temporary"] is True
    assert "_native_snapshot_v2" not in attachment["metadata"]
    assert service.outgoing_path(AttachmentReference.model_validate(attachment)).is_file()
    assert "未确认送达" in result["delivery"] and "不另调render或发送工具" in result["delivery"]


@pytest.mark.parametrize("images", [[], ["first"]])
def test_chart_failure_only_guides_delivery_of_verified_completed_images(service_at, images):
    service, runner, native = service_at
    runner.images, runner.partial_failure = images, True
    result = service.execute("design_stage", {"request": {"action": "submit", "session": "session"}}, context())
    assert result["status"] == "failed" and result["error"]["code"] == "native/schema"
    assert len(native.calls) == len(images)
    if images:
        assert len(result["_response_attachments"]) == 1
        assert "仅已完成的图片" in result["delivery"] and "不重画已完成项" in result["delivery"]
    else:
        assert "_response_attachments" not in result and "delivery" not in result


def test_partial_completed_session_reuses_old_source_owner_and_registers_only_new_image(service_at):
    service, runner, native = service_at
    runner.images = ["first"]
    original = service.execute("design_stage", {"request": {"action": "submit", "session": "session"}}, context())
    runner.images = ["first", "second"]
    later = service.execute("design_stage", {"request": {"action": "submit", "session": "session"}}, context("tool-repair"))
    assert original["_response_attachments"][0] == later["_response_attachments"][0]
    assert len(native.calls) == 2
    assert native.calls[0]["producer"]["tool_execution_id"] == "tool-original"
    assert native.calls[1]["producer"]["tool_execution_id"] == "tool-repair"


def test_normal_new_tool_call_is_not_deduplicated_by_registration_content(service_at):
    service, runner, native = service_at
    runner.images, runner.output_scope = ["chart"], "render-first"
    first = service.execute("render", {"registration": {}}, context())["_response_attachments"][0]
    repeated = service.execute("render", {"registration": {}}, context())["_response_attachments"][0]
    assert repeated == first
    runner.output_scope = "render-second"
    second = service.execute("render", {"registration": {}}, context("tool-new"))["_response_attachments"][0]
    assert len(runner.calls) == 2
    assert first["attachment_id"] != second["attachment_id"]
    assert first["filename"] == f"chart-{first['attachment_id'][4:]}.png"
    assert second["filename"] == f"chart-{second['attachment_id'][4:]}.png"
    assert first["filename"] != second["filename"]
    assert first["metadata"]["sha256"] == second["metadata"]["sha256"]
    assert native.calls[0]["source"]["relative_path"] != native.calls[1]["source"]["relative_path"]


@pytest.mark.parametrize("forgery", ["different_file_same_bytes", "prefixed_other_cache"])
def test_native_receipt_rejects_different_physical_file_even_with_matching_bytes_or_prefix(service_at, forgery):
    service, runner, native = service_at
    runner.images = ["chart"]

    def forged(request):
        result = native(request)
        expected = Path(result["local_path"])
        if forgery == "different_file_same_bytes":
            other = expected.with_name("not-the-frozen-chart.png")
        else:
            other = expected.parent.parent / "other-cache" / expected.name
            other.parent.mkdir()
        other.write_bytes(expected.read_bytes())
        result["local_path"] = ("\\\\?\\" + str(other)) if forgery == "prefixed_other_cache" else str(other)
        return result

    service.bind_native_materializer(forged)
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context())
    assert captured.value.code == "data_chart.source_receipt_invalid"
    service.bind_native_materializer(native)
    result = service.execute("render", {"registration": {}}, context())
    assert len(runner.calls) == 1 and native.calls[0] == native.calls[1]
    assert result["_response_attachments"][0]["attachment_id"] == native.calls[0]["attachment_id"]


def test_framework_chart_bundle_uses_private_native_ref_not_absolute_path_or_meme(service_at):
    service, runner, _ = service_at
    runner.images = ["chart"]
    result = service.execute("render", {"registration": {}}, context())
    attachment = AttachmentReference.model_validate(result["_response_attachments"][0])
    content, sources = content_bundle(SimpleNamespace(items=[ResponseAttachmentItem(attachment=attachment)]), "publication")
    assert content["parts"][0]["attachment"]["metadata"] == {}
    assert set(sources[0]) == {"media_ref", "attachment_id", "generated_chart_ref"}
    assert "local_path" not in json.dumps(content) and "meme" not in json.dumps(content)
    assert "I:" not in json.dumps(content)


def test_personal_response_keeps_native_chart_owner_and_never_downloads_a_second_copy(service_at):
    from core.beichen_hub.sidecar_application import _emit_response_item
    service, runner, _ = service_at
    runner.images = ["chart"]
    attachment = service.execute("render", {"registration": {}}, context())["_response_attachments"][0]
    events = []
    responder = SimpleNamespace(event=lambda *value: events.append(value))
    manager = SimpleNamespace(materialize=lambda *args, **kwargs: pytest.fail("must not create a second artifact"))
    emitted = _emit_response_item(responder, {"kind": "attachment", "attachment": attachment},
                                  artifact_manager=manager, data_chart_service=service)
    assert emitted["attachment"] == attachment
    assert events[0][0] == "delta"
    forged = deepcopy(attachment)
    forged["filename"] = "renamed.png"
    with pytest.raises(HubRuntimeError):
        _emit_response_item(responder, {"kind": "attachment", "attachment": forged},
                            artifact_manager=manager, data_chart_service=service)


def test_generated_receipt_query_requires_current_bound_parent_without_restoring_task_authority():
    from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
    calls = []
    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=lambda **value: calls.append(value) or {"ok": True}))
    bridge._restore_owned_internal_authority = lambda run: pytest.fail("receipt lookup must not restore task authority")
    bridge._run_parents["run-original"] = ("expired-parent", time.monotonic() - 1)
    with pytest.raises(SidecarHostGatewayError):
        bridge.query_generated_chart("run-original", {})
    bridge._run_parents["run-original"] = ("current-parent", time.monotonic() + 100)
    assert bridge.query_generated_chart("run-original", {"request_id": "a" * 64}) == {"ok": True}
    assert calls == [{"parent_request_id": "current-parent", "operation": "beichen.data_chart.generated.query",
                      "payload": {"request_id": "a" * 64}}]


@pytest.mark.parametrize("action", ["navigate", "select", "exit"])
def test_no_image_operations_still_register_exact_session_and_disclosure(service_at, action):
    service, runner, _ = service_at
    runner.action = action
    service.execute("design_stage", {"request": {"action": action, "session": "session"}}, context())
    registry = ChartSourceRegistry(runner.calls[0]["cwd"], "run-original", now_ms=200)
    assert set(registry.state["files"]) == {"sessions/session.json", "disclosure.jsonl"}
    assert registry.state["images"] == {}


def retention_service(chart, *, status=HubRunStatus.COMPLETED):
    record = SimpleNamespace(state=SimpleNamespace(run_id="run-original", status=status), terminal_response_intent=None)
    state = SimpleNamespace(
        run_repository=SimpleNamespace(formal_artifact_related_runs=lambda runs: tuple(runs),
            formal_artifact_recovery_metadata=lambda run: {"status": status.value, "leased": False}),
        agent_sessions=SimpleNamespace(formal_artifact_recovery_metadata=lambda run, **kwargs: {"exists": False, "payload_bytes": 0}),
        response_outbox=SimpleNamespace(formal_artifact_recovery_metadata=lambda run: {"protected": False}),
        tool_executions=SimpleNamespace(release_blockers_for_runs=lambda runs: ()))
    application = SimpleNamespace(data_chart_service=chart, runtime_state=state,
        runtime=SimpleNamespace(get_run_record=lambda run: record, inspect_run_responses=lambda run: ()),
        runtime_evidence=SimpleNamespace(trace_repository=SimpleNamespace(
            formal_artifact_recovery_metadata=lambda run: {"protected": False})))
    return SimpleNamespace(application=application)


def test_chart_retention_read_is_owned_read_only_and_maintenance_is_explicit(service_at):
    chart, runner, _ = service_at
    runner.images = ["chart"]
    chart.execute("render", {"registration": {}}, context())
    registry = ChartSourceRegistry(runner.calls[0]["cwd"], "run-original", now_ms=100)
    payload = next(iter(registry.state["images"].values()))["retention"]
    service = retention_service(chart)
    before = registry.path.read_bytes()
    assert read_media_retention(service, payload)["releasable"] is True
    assert registry.path.read_bytes() == before
    with pytest.raises(ValueError):
        read_media_retention(service, {**payload, "tool_execution_id": "unrelated"})
    assert "framework.data_chart.maintain" in FRAMEWORK_OPERATIONS
    result = FrameworkChannelService.handle(service, "framework.data_chart.maintain", {"cursor": None})
    assert set(result) == {"version", "cursor", "examined", "removed", "protected"}
    assert result["examined"] == 1 and result["removed"] == 0
    assert ChartSourceRegistry(runner.calls[0]["cwd"], "run-original", now_ms=200).state["released_at_unix_ms"] == 100


def test_unknown_active_execution_and_legacy_scope_stay_protected_during_maintenance(service_at):
    chart, runner, _ = service_at
    runner.action = "exit"
    chart.execute("design_stage", {"request": {"action": "exit", "session": "session"}}, context())
    work = runner.calls[0]["cwd"]
    lock = work / ".execute.lock"
    lock.write_bytes(b"uncertain existing operation")
    assert chart.maintain_sources(lambda run: True)["protected"] == 1
    assert lock.read_bytes() == b"uncertain existing operation"
    lock.unlink()
    scope = chart.root / sha256(b"legacy-run").hexdigest()
    scope.mkdir()
    historical = scope / "historical.png"
    historical.write_bytes(png_bytes())
    result = chart.maintain_sources(lambda run: False)
    assert result["protected"] == 2
    assert historical.exists() and (work / "sessions/session.json").exists()


def test_unknown_output_is_not_replayed_and_cannot_block_an_independent_new_run(service_at):
    chart, runner, native = service_at
    runner.action, runner.images = "rendering", ["uncertain"]
    runner.failure = HubRuntimeError("hub.engineering_process_timeout", "synthetic unknown process output")
    with pytest.raises(HubRuntimeError):
        chart.execute("design_stage", {"request": {"action": "submit", "session": "session"}}, context())
    original_work = runner.calls[0]["cwd"]
    with pytest.raises(HubRuntimeError) as captured:
        chart.execute("design_stage", {"request": {"action": "submit", "session": "session"}}, context())
    assert captured.value.code == "data_chart.execution_uncertain"
    assert len(runner.calls) == 1 and native.calls == []
    runner.action, runner.images = "completed", ["chart"]
    result = chart.execute("design_stage", {"request": {"action": "submit", "session": "session"}},
                           context("tool-independent", "run-independent"))
    assert len(runner.calls) == 2 and len(native.calls) == 1
    assert result["_response_attachments"][0]["metadata"]["_native_generated_chart_producer_v1"]["run_id"] == "run-independent"
    assert chart.maintain_sources(lambda run: True, now_ms=1000)["protected"] == 1
    chart.maintain_sources(lambda run: True, now_ms=1000 + DEFAULT_SOURCE_RETENTION_MS)
    assert (original_work / "sessions/session.json").exists()
    assert (original_work / "outputs/session/uncertain.png").exists()
    assert not (runner.calls[1]["cwd"] / "sessions/session.json").exists()


def test_owner_registration_is_bounded_without_erasing_the_previous_record(tmp_path, monkeypatch):
    from core.beichen_hub.data_chart_toolkit import source_registry
    registry, _ = registry_at(tmp_path)
    before = registry.path.read_bytes()
    monkeypatch.setattr(source_registry, "_MANIFEST_LIMIT", len(before) + 32)
    with pytest.raises(HubRuntimeError) as captured:
        registry.completed("tool-original", "a" * 64, {"text": "x" * 1000})
    assert captured.value.code == "data_chart.source_limit"
    assert registry.path.read_bytes() == before


@pytest.fixture
def real_native_chart(service_at):
    from .test_meme_library import NativeMemeStore
    configured = os.environ.get("YICHEN_MEME_SNAPSHOT_STORE_FIXTURE")
    if not configured:
        pytest.skip("Set YICHEN_MEME_SNAPSHOT_STORE_FIXTURE to reuse the existing compiled owner fixture")
    binary = Path(configured)
    assert binary.is_absolute() and binary.is_file()
    chart, runner, _ = service_at
    store = NativeMemeStore(binary, chart.root.parent.parent.parent)
    person, now, calls = chart.root.parent.parent.name, [100], []

    def materialize(request):
        calls.append(deepcopy(request))
        result = store.request(operation="chart_resume", person=person, request=request, now=now[0])
        if result is None:
            result = store.request(operation="chart_freeze", person=person, request=request, now=now[0])
        return result

    chart.bind_native_materializer(materialize)
    try:
        yield SimpleNamespace(chart=chart, runner=runner, store=store, person=person,
                              now=now, calls=calls, materialize=materialize)
    finally:
        store.close()


def test_real_native_png_freeze_query_hold_release_and_exact_seven_day_expiry(real_native_chart, tmp_path):
    owner = real_native_chart
    owner.runner.images = ["chart"]
    result = owner.chart.execute("render", {"registration": {}}, context())
    attachment = result["_response_attachments"][0]
    ref = attachment["metadata"]["_native_generated_chart_v1"]
    frozen = Path(attachment["locators"][0]["value"])
    source = owner.runner.calls[0]["cwd"] / "outputs/session/chart.png"
    saved = tmp_path / "formally-saved.png"
    saved.write_bytes(source.read_bytes())
    assert frozen != source and frozen.read_bytes() == source.read_bytes() == saved.read_bytes()
    holds = owner.store.request(operation="holds", person=owner.person, now=100)
    assert len(holds) == 1 and holds[0]["kind"] == "generated_chart"
    assert owner.chart.owns_source_retention(holds[0]) is True
    assert read_media_retention(retention_service(owner.chart), holds[0])["releasable"] is True
    # Producer hold defeats TTL, even long after the source was created.
    held = owner.store.request(operation="chart_resolve", person=owner.person,
                               generated_chart_ref=ref, now=100 + DEFAULT_SOURCE_RETENTION_MS * 2)
    assert held["temporary"] is True
    released_at = 100 + DEFAULT_SOURCE_RETENTION_MS * 2
    owner.store.request(operation="release", person=owner.person, hold=holds[0], now=released_at)
    owner.chart.maintain_sources(lambda run: True, now_ms=released_at)
    # Neither repeated release nor an exact receipt query renews the deadline.
    owner.store.request(operation="release", person=owner.person, hold=holds[0], now=released_at + 100)
    query = owner.store.request(operation="chart_resume", person=owner.person,
                                 request=owner.calls[0], now=released_at + 200)
    assert query["generated_chart_ref"] == ref and os.path.samefile(query["local_path"], frozen)
    owner.store.request(operation="chart_resolve", person=owner.person, generated_chart_ref=ref,
                         now=released_at + DEFAULT_SOURCE_RETENTION_MS - 1)
    with pytest.raises(RuntimeError, match="ReferenceRejected"):
        owner.store.request(operation="chart_resolve", person=owner.person, generated_chart_ref=ref,
                             now=released_at + DEFAULT_SOURCE_RETENTION_MS)
    assert not frozen.exists() and source.exists()
    cleaned = owner.chart.maintain_sources(lambda run: True, now_ms=released_at + DEFAULT_SOURCE_RETENTION_MS)
    assert cleaned["removed"] == 2 and not source.exists()
    assert saved.read_bytes() == png_bytes()


def test_real_native_lost_ack_and_partial_repair_keep_first_source_and_tool_owner(real_native_chart):
    owner = real_native_chart
    owner.runner.images = ["first"]
    fail_once = [True]

    def lost_ack(request):
        result = owner.materialize(request)
        if fail_once[0]:
            fail_once[0] = False
            raise OSError("synthetic native ACK loss")
        return result

    owner.chart.bind_native_materializer(lost_ack)
    arguments = {"request": {"action": "submit", "session": "session"}}
    with pytest.raises(OSError):
        owner.chart.execute("design_stage", arguments, context())
    first_hold = owner.store.request(operation="holds", person=owner.person, now=100)[0]
    owner.runner.images = ["first", "second"]
    repaired = owner.chart.execute("design_stage", arguments, context("tool-repair"))
    holds = owner.store.request(operation="holds", person=owner.person, now=200)
    first_attachment = repaired["_response_attachments"][0]
    assert first_attachment["attachment_id"] == first_hold["attachment_id"]
    assert owner.calls[0] == owner.calls[1]
    assert {item["attachment_id"]: item["tool_execution_id"] for item in holds} == {
        first_attachment["attachment_id"]: "tool-original",
        repaired["_response_attachments"][1]["attachment_id"]: "tool-repair"}


def test_real_native_identity_or_scope_conflict_does_not_adopt_or_replace_original(real_native_chart):
    owner = real_native_chart
    owner.runner.images = ["chart"]
    owner.chart.execute("render", {"registration": {}}, context())
    original = owner.calls[0]
    changed_owner = deepcopy(original)
    changed_owner["producer"]["tool_execution_id"] = "tool-unrelated"
    with pytest.raises(RuntimeError, match="StorageIntegrity"):
        owner.store.request(operation="chart_freeze", person=owner.person, request=changed_owner, now=200)
    outside = deepcopy(original)
    outside["source"]["relative_path"] = "../../outside.png"
    with pytest.raises(RuntimeError):
        owner.store.request(operation="chart_freeze", person=owner.person, request=outside, now=200)
    holds = owner.store.request(operation="holds", person=owner.person, now=200)
    assert len(holds) == 1 and holds[0]["tool_execution_id"] == "tool-original"
