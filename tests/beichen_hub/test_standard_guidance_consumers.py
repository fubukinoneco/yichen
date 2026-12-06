from __future__ import annotations

import io
import json
import threading
from http import HTTPStatus
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.recovery.guide_context import repair_guide_context, repair_guide_context_text
from core.beichen_hub.sequence_protocol.guidance import (
    BEICHEN_OPERATING_GUIDE_ID,
    STANDARD_GUIDE_IDS,
    YICHEN_OPERATING_GUIDE_ID,
    StandardGuidanceProvider,
)
from core.beichen_hub.sequence_protocol.guidance_consumers import (
    dispatch_standard_guidance_request,
    main,
    standard_guidance_catalog,
    standard_guidance_http_response,
    standard_guidance_protocol_projection,
)
from core.beichen_hub.sequence_protocol.guidance_reader import (
    GuidanceReadError,
    StandardGuidanceReader,
    guidance_output_size_bytes,
)


def test_catalog_uses_only_three_same_source_navigation_roots_without_book_content():
    catalog = standard_guidance_catalog()
    protocols = StandardGuidanceProvider().load()
    assert tuple(root["guide_id"] for root in catalog["roots"]) == STANDARD_GUIDE_IDS
    assert catalog["navigation_kind"] == "guide_navigation" and catalog["read_only"] is True
    assert guidance_output_size_bytes(catalog) <= 24 * 1024
    for root, protocol in zip(catalog["roots"], protocols, strict=True):
        assert root["guide_name"] == protocol.protocol_name
        assert root["purposes"] == protocol.metadata["standard_guidance"]["purposes"]
    encoded = json.dumps(catalog)
    assert '"instruction"' not in encoded and '"content"' not in encoded and '"bindings"' not in encoded


@pytest.mark.parametrize(("locator", "purpose"), [
    (YICHEN_OPERATING_GUIDE_ID, "pixel_character"),
    (YICHEN_OPERATING_GUIDE_ID, "pixel_furniture"),
    (BEICHEN_OPERATING_GUIDE_ID, "xingshi_change"),
    ("beichen.xingshi.operating_guide", None),
    ("handbooks/component_install.md", None),
    ("beichen.sequence_protocol.recovery", None),
    ("manual.yichen.workbench.task_submit", None),
    (YICHEN_OPERATING_GUIDE_ID, "unknown_task"),
])
def test_consumer_delivers_the_real_whole_reader_result_without_rewriting_references(locator, purpose):
    payload = {"operation": "read", "guide_id": locator}
    if purpose is not None:
        payload["purpose"] = purpose
    output = dispatch_standard_guidance_request(payload)
    assert output == StandardGuidanceReader().read(locator, purpose)
    assert output["requested_locator"] == locator
    assert output["complete"] is True and output["read_only"] is True
    assert "content_pin" not in output and "disclosure_receipt" not in output
    assert guidance_output_size_bytes(output) <= 24 * 1024


@pytest.mark.parametrize("payload", [
    {"operation": "run", "guide_id": YICHEN_OPERATING_GUIDE_ID},
    {"operation": "catalog", "purpose": "index"},
    {"operation": "read", "guide_id": YICHEN_OPERATING_GUIDE_ID, "path": "private"},
    {"operation": "read", "guide_id": "C:/private/guide.md"},
    {"operation": "read", "guide_id": "manual.custom_unknown"},
])
def test_unknown_actions_paths_and_references_do_not_fall_back_to_workspace_reading(payload, monkeypatch):
    monkeypatch.setattr(Path, "read_text", lambda *args, **kwargs: pytest.fail("workspace text read"))
    with pytest.raises(GuidanceReadError):
        dispatch_standard_guidance_request(payload)


def test_http_is_finite_single_parameter_reading_with_explicit_failure():
    status, output = standard_guidance_http_response({"operation": ["catalog"]})
    assert status == HTTPStatus.OK and output == standard_guidance_catalog()
    for query in [
        {"operation": ["read"], "guide_id": [YICHEN_OPERATING_GUIDE_ID, STANDARD_GUIDE_IDS[0]]},
        {"operation": ["execute"]},
        {"operation": ["read"], "guide_id": ["unknown"]},
        {"operation": ["catalog"], "path": ["secret"]},
    ]:
        status, output = standard_guidance_http_response(query)
        assert status == HTTPStatus.BAD_REQUEST
        assert output["error"].startswith("guidance_") and "content" not in output


def test_native_http_guide_route_keeps_auth_and_compact_whole_output_without_application_reads():
    from core.beichen_hub.native_frontend import NativePseudoFrontend

    class Application:
        def __getattr__(self, name):
            pytest.fail(f"guide route accessed application.{name}")

    frontend = object.__new__(NativePseudoFrontend)
    frontend.application = Application()
    frontend.access_token = "guide-route-token"
    frontend.embedded = False
    cases = [
        ("operation=catalog", True, HTTPStatus.OK),
        (f"operation=read&guide_id={YICHEN_OPERATING_GUIDE_ID}&purpose=pixel_character", True, HTTPStatus.OK),
        ("operation=catalog", False, HTTPStatus.UNAUTHORIZED),
        ("operation=catalog&path=private", True, HTTPStatus.BAD_REQUEST),
        (f"operation=read&guide_id={YICHEN_OPERATING_GUIDE_ID}&purpose=", True, HTTPStatus.BAD_REQUEST),
        (f"operation=read&guide_id={YICHEN_OPERATING_GUIDE_ID}&guide_id=unknown", True, HTTPStatus.BAD_REQUEST),
    ]
    for query, authorized, status in cases:
        statuses = []
        headers = {}
        handler = SimpleNamespace(
            path=f"/api/standard-guidance?{query}",
            headers={"X-Yichen-Embed-Token": "guide-route-token" if authorized else "invalid"},
            wfile=io.BytesIO(),
            send_response=statuses.append,
            send_header=lambda name, value: headers.__setitem__(name, value),
            end_headers=lambda: None,
        )
        frontend._dispatch(handler, "GET")
        assert statuses == [status]
        raw = handler.wfile.getvalue()
        output = json.loads(raw)
        assert len(raw) <= 24 * 1024
        assert headers["Content-Length"] == str(len(raw))
        if status == HTTPStatus.OK:
            assert len(raw) == guidance_output_size_bytes(output)
            if "purpose=pixel_character" in query:
                assert output == StandardGuidanceReader().read(YICHEN_OPERATING_GUIDE_ID, "pixel_character")
                assert "C-PC06" in output["content"]
        else:
            assert "content" not in output


def test_native_guide_docs_are_navigation_summaries_while_ordinary_docs_are_unchanged():
    from core.beichen_hub.native_frontend import NativePseudoFrontend

    frontend = object.__new__(NativePseudoFrontend)
    guide = StandardGuidanceProvider().load()[0]
    ordinary = guide.model_copy(update={
        "protocol_id": "user.ordinary_protocol",
        "metadata": {"protocol_markdown": "Ordinary complete document", "registration_prompt": "Original prompt"},
    })
    docs = frontend._sequence_protocol_docs((guide, ordinary))
    assert docs[guide.protocol_id]["content"] == guide.description
    assert docs[guide.protocol_id]["registration_prompt"] == ""
    assert docs[ordinary.protocol_id]["content"] == "Ordinary complete document"
    assert docs[ordinary.protocol_id]["registration_prompt"] == "Original prompt"


def test_native_template_loads_guide_styles_and_script_before_sequence_hooks():
    from core.beichen_hub.native_frontend import _load_page_template

    page = _load_page_template()
    assert ".standardGuidanceLayout" in page
    assert page.index("function createStandardGuidanceCanvasController") < page.index("async function loadSequence()")


def test_protocol_projection_changes_only_standard_guide_ui_cards_not_execution_definitions():
    root = StandardGuidanceProvider().load()[0]
    original = root.model_dump(mode="json")
    projected = standard_guidance_protocol_projection(root)
    assert projected["standard_guidance"] is True
    assert projected["nodes"] == [] and projected["bindings"] == []
    assert root.model_dump(mode="json") == original
    ordinary = root.model_copy(update={"protocol_id": "user.ordinary_protocol"})
    assert standard_guidance_protocol_projection(ordinary) == ordinary.model_dump(mode="json")


def test_cli_utf8_final_output_and_failure_are_whole_json_objects():
    stdout = io.StringIO()
    assert main(["read", "--guide-id", YICHEN_OPERATING_GUIDE_ID, "--purpose", "pixel_character"], stdout=stdout, stderr=io.StringIO()) == 0
    output = json.loads(stdout.getvalue())
    assert output == StandardGuidanceReader().read(YICHEN_OPERATING_GUIDE_ID, "pixel_character")
    assert "C-P04" in output["content"] and "C-PC06" in output["content"]
    assert len(stdout.getvalue().encode("utf-8")) == guidance_output_size_bytes(output) + 1
    failure = io.StringIO()
    assert main(["read", "--guide-id", "private.file"], stdout=failure, stderr=io.StringIO()) == 2
    assert json.loads(failure.getvalue())["error"] == "guidance_locator_unknown"


def test_repair_context_is_same_source_documentation_not_incident_data_or_authority():
    incident = {"diagnostic_code": "beichen.llm_gateway_failed", "component": "llm_gateway", "incident_id": "private-incident", "api_key": "secret-never-attach"}
    context = repair_guide_context(incident)
    assert context["guidance"] == StandardGuidanceReader().read(BEICHEN_OPERATING_GUIDE_ID, "diagnostics")
    assert context["incident_facts"] is False and context["grants_authority"] is False
    text = repair_guide_context_text(incident)
    assert "private-incident" not in text and "secret-never-attach" not in text
    assert guidance_output_size_bytes(context) <= 24 * 1024
    xingshi = repair_guide_context({"diagnostic_code": "xingshi.formal_quarantined"})
    assert xingshi["guidance"]["purpose"] == "xingshi_recovery"
    assert "xingshi_recovery" in xingshi["guidance"]["included_nodes"]


def test_wrapped_repair_context_rechecks_actual_final_utf8_json_budget(monkeypatch):
    from core.beichen_hub.sequence_protocol import guidance_reader
    read_bytes = guidance_output_size_bytes(StandardGuidanceReader().read(BEICHEN_OPERATING_GUIDE_ID, "diagnostics"))
    monkeypatch.setattr(guidance_reader, "GUIDANCE_OUTPUT_MAX_BYTES", read_bytes)
    with pytest.raises(GuidanceReadError) as error:
        repair_guide_context({})
    assert error.value.code == "guidance_output_too_large"


def test_shared_cold_sidecar_hook_precedes_roots_health_application_and_runtime(monkeypatch, capsys):
    from core.beichen_hub import sidecar
    def forbidden(*args, **kwargs):
        pytest.fail("cold guide entry constructed normal sidecar services")
    monkeypatch.setattr(sidecar.SidecarRoots, "resolve", forbidden)
    monkeypatch.setattr(sidecar.SidecarRoots, "resolve_syntax", forbidden)
    monkeypatch.setattr(sidecar, "health_check", forbidden)
    monkeypatch.setattr(sidecar, "_run_supervised_stdio", forbidden)
    assert sidecar.main(["--standard-guidance", "read", "--guide-id", YICHEN_OPERATING_GUIDE_ID, "--purpose", "pixel_furniture"]) == 0
    output = json.loads(capsys.readouterr().out)
    assert output["complete"] is True and "C-PF06" in output["content"]


def test_repair_packaged_guide_preserves_authority_boundary_and_actual_tool_availability(tmp_path):
    from core.beichen_hub.recovery.repair_channel import RepairChannelService
    service = RepairChannelService(repair_root=tmp_path, resource_root=tmp_path / "resources", incident_id="incident-guide-test")
    context = repair_guide_context_text({"diagnostic_code": "xingshi.formal.storage_integrity"})
    prompt = service._system_prompt() + "\n" + context
    assert "host_attached_readonly_guide" in context and "grants_authority" in context
    assert "没有工具" not in context
    assert "CAS" in prompt and "unknown" in prompt and "Tombstone" in prompt


def test_shared_repair_rejects_missing_whole_guide_before_harness_or_model_submission(tmp_path, monkeypatch):
    from core.beichen_hub.recovery import repair_channel
    from core.beichen_hub.sidecar_protocol import SidecarRequest
    def unavailable(*args, **kwargs):
        raise GuidanceReadError("guidance_source_invalid", "Whole guide unavailable")
    monkeypatch.setattr(repair_channel, "repair_guide_context_text", unavailable)
    service = repair_channel.RepairChannelService(repair_root=tmp_path, resource_root=tmp_path / "resources", incident_id="incident-guide-test")
    monkeypatch.setattr(service, "_require_runtime", lambda **kwargs: SimpleNamespace(channels_config=object()))
    monkeypatch.setattr(service, "_selected_route", lambda config: {"channel_id": "test", "model_id": "test"})
    service._host_bridge = object()
    request = SidecarRequest("guide-test", "conversation.send", {}, {
        "text": "Please diagnose", "session_id": "session", "actor_id": "owner", "actor_name": "Owner",
        "workspace_id": "workspace", "activity_context": {},
    }, 4096)
    with pytest.raises(repair_channel.RepairChannelError) as error:
        service._send_guidance(request, object(), threading.Event())
    assert error.value.code == "beichen.repair_guide_unavailable"
    assert service._harness is None
