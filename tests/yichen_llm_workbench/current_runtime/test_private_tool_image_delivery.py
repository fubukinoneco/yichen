"""Native attempt image -> current Task -> actual provider wire -> native receipt."""

import base64
import hashlib
from io import BytesIO
import json

import httpx
from PIL import Image
import pytest

from core.yichen_llm_workbench.v2.business_journal import TOOL_IMAGE_RECEIPT_SCHEMA
from core.yichen_llm_workbench.v2.provider_media import MaterializedProviderInputs
from core.yichen_llm_workbench.v2.task_runtime_admission import root_admission_identity
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2.task_tool_images import BoundToolImage, prepare_tool_image_followup
from core.yichen_llm_workbench.v2 import task_tool_transport as image_transport
from core.yichen_llm_workbench.v2.task_tool_transport import NativeImageDeliveryBinding, NativeTaskToolLoan, SidecarTaskToolTransport
from core.yichen_llm_workbench.v2.tools.generic_package_host import GenericPackageTransportRequest
from tests.yichen_llm_workbench.v2.test_managed_runtime import _package_result
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call
from tests.yichen_llm_workbench.v2.test_task_tool_prepare import declaration
from tests.yichen_llm_workbench.v2.test_task_tool_transport import Gateway, ROOT, _control, request, submit

from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state


_REFERENCE = "fixture-image:page-2"
_SCOPE = {"person_id": "person-a", "component_id": "component.test", "instance_id": "instance-a"}


def image_bytes(fmt="PNG", color=(19, 200, 77)):
    with BytesIO() as out:
        Image.new("RGB", (3, 2), color).save(out, fmt)
        return out.getvalue()


def image_reply(data, media_type="image/png", *, ref=_REFERENCE):
    return {"attachment_ref": ref, "media_type": media_type, "sha256": hashlib.sha256(data).hexdigest(),
            "data_base64": base64.b64encode(data).decode("ascii")}


class NativePeer:
    def __init__(self, loan, image, *, verify_cache=None):
        self.loan = loan
        self.images = iter(image) if type(image) is tuple else iter((image,))
        self.attempts = []
        self.attempt_images = {}
        self.receipts = []
        self.released = False
        self.verify_cache = verify_cache

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == "llm-workbench-private-tools:" + self.loan.loan_id
        assert operation == "llm.workbench.private_tools.call" and payload["loan_id"] == self.loan.loan_id
        if payload["kind"] == "release":
            self.released = True
            return {"released": True, "loan_id": self.loan.loan_id}
        if payload["kind"] == "vision_input_receipts":
            [receipt] = payload["receipts"]
            assert payload["execution_id"] == receipt["execution_id"]
            image = self.attempt_images.pop((receipt["execution_id"], receipt["tool_attempt_ref"]))
            assert all(receipt[key] == image[key] for key in ("attachment_ref", "sha256", "media_type"))
            if self.verify_cache is not None:
                self.verify_cache()
            self.receipts.append((payload["root"], receipt))
            return {"accepted": True, "loan_id": self.loan.loan_id}
        request = payload["request"]
        if request["operation"] != "execute":
            return {"state": "absent"}
        image = next(self.images)
        self.attempts.append(request)
        self.attempt_images[(request["execution_id"], request["attempt_ref"])] = image
        result = _package_result(attempt_ref=request["attempt_ref"],
            authority_ref=self.loan.packages[0].binding.host_authority_ref).model_copy(update={
                "effect": False, "effect_ref": None,
                "result": {"page": 2, "transcript": "Known lines beside the image",
                           "inline_attachment_refs": [image["attachment_ref"]]}})
        return {"state": "completed", "response": result.model_dump(mode="json"),
                "attachments": [image]}


def prepare_image_loan(fixture):
    prepared = _call(fixture.sidecar, "component.llm_workbench.private_tools.prepare",
        {"caller_scope": _SCOPE, "declaration": declaration()})
    assert prepared.failure is None
    return NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": "image-loan",
        "declaration_sha256": prepared.completed["declaration_sha256"],
        "packages": prepared.completed["packages"], "image_delivery_bindings": prepared.completed["bindings"]}))


def run_task(fixture, peer, key):
    fixture.sidecar._host_gateway = peer
    caller = fixture.sidecar._component_origin_authority.grant(_SCOPE)
    task = submit(caller, key=key).model_dump(mode="json")
    admitted = _call(fixture.sidecar, "component.llm_workbench.task.submit",
        {"caller_scope": _SCOPE, "task": task, "tool_loan": peer.loan.model_dump(mode="json")})
    assert admitted.failure is None and admitted.completed["admitted"]
    execution_id = root_admission_identity(caller, task_port_ref=task["task_port_ref"], caller_idempotency_key=key)
    root = fixture.kernel.coordinator.get(execution_id)
    assert root.done.wait(10)
    root.future.result(timeout=5)
    return root, admitted.completed


@pytest.mark.parametrize("case", ["success", "continued_task", "unsupported", "provider_rejected", "provider_omits_image"])
def test_tool_image_is_only_receipted_after_actual_matching_provider_success(tmp_path, monkeypatch, case):
    data = image_bytes()
    image = image_reply(data)
    descriptor = None
    retained_observation = f"The image field is green (source {_REFERENCE})."
    if case == "provider_omits_image":
        monkeypatch.setattr(ProviderClient, "_asset_message_part", lambda *_args, **_kw: {
            "type": "text", "text": "A text-only substitute, not proof of image delivery."})

    def respond(request):
        history = task_state(request)["history"]
        if not history:
            assert image["data_base64"] not in request.content.decode("utf-8")
            return proposal_response({"kind": "progress", "proposal": {"summary": "Read the image",
                "tool_call": {"descriptor_ref": descriptor, "arguments": {"value": "page 2"}}}})
        if case == "continued_task" and retained_observation in json.dumps(history):
            assert image["data_base64"] not in request.content.decode("utf-8")
            return response(retained_observation)
        assert case != "unsupported", "a non-vision CHAT route must not receive the input"
        body = json.loads(request.content)
        if case == "provider_omits_image":
            assert image["data_base64"] not in json.dumps(body)
            return response("This textual assertion cannot count as image evidence.")
        [message] = body["messages"][-1:]
        assert message["role"] == "user"
        assert any("findings and image reference" in part.get("text", "") for part in message["content"])
        blocks = [part for part in message["content"] if part["type"] == "image_url"]
        assert blocks == [{"type": "image_url", "image_url": {
            "url": "data:image/png;base64," + image["data_base64"]}}]
        decoded = base64.b64decode(blocks[0]["image_url"]["url"].split(",", 1)[1])
        assert decoded == data and Image.open(BytesIO(decoded)).getpixel((1, 1)) == (19, 200, 77)
        assert "Known lines beside the image" in json.dumps(body["messages"][:-1])
        assert image["data_base64"] not in json.dumps(body["messages"][:-1])
        if case == "provider_rejected":
            return httpx.Response(400, json={"error": {"message": "provider rejected image"}})
        if case == "continued_task":
            return proposal_response({"kind": "progress", "proposal": {"summary": retained_observation}})
        return response("Reviewed the actual pixels.")

    capabilities = ("structured_output", "tool_calling") + (() if case == "unsupported" else ("vision_input",))
    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True, capabilities=capabilities) as fixture:
        loan = prepare_image_loan(fixture)
        descriptor = loan.packages[0].profiles[0].descriptor_ref
        peer = NativePeer(loan, image)
        root, admitted = run_task(fixture, peer, "native-image")
        journal = fixture.kernel.journal
        events = journal.read(root.execution_id).events
        receipts = journal.read(root.execution_id, schema=TOOL_IMAGE_RECEIPT_SCHEMA).events
        assert all(event.location.kind != "tool_image_delivered" for event in events)
        assert all(event.location.kind == "tool_image_delivered" for event in receipts)
        assert image["data_base64"] not in json.dumps([event.payload for event in (*events, *receipts)])
        assert len(peer.attempts) == 1 and peer.released
        if case in {"success", "continued_task"}:
            assert len(fixture.calls) == (3 if case == "continued_task" else 2), root.summary
            assert root.terminal_disposition.value == "completed", root.summary
            [(native_root, wire_receipt)] = peer.receipts
            [delivered] = receipts
            assert native_root["public_execution_ref"] == admitted["execution_ref"]
            assert delivered.payload == wire_receipt and delivered.location.attempt_id == wire_receipt["provider_attempt_ref"]
            assert wire_receipt["transport_call_id"].startswith("model-wire:")
            assert wire_receipt["provider_attempt_ref"] != wire_receipt["tool_attempt_ref"]
        else:
            assert root.terminal_disposition.value == "failed", root.summary
            assert len(fixture.calls) == (1 if case == "unsupported" else 2)
            assert not receipts and not peer.receipts
            if case == "provider_omits_image":
                assert "no matching provider image delivery" in root.summary


def test_many_images_in_one_task_recycle_the_peak_budget_without_reusing_receipts(tmp_path, monkeypatch):
    first = image_bytes()
    second = image_bytes(color=(4, 25, 240))
    third = image_bytes(color=(30, 40, 50))
    images = (image_reply(first), image_reply(second, ref="fixture-image:page-3"), image_reply(first),
              image_reply(third, ref="fixture-image:page-4"))
    # Only a single image can be kept, but this Task reads multiple distinct images.
    monkeypatch.setattr(image_transport, "_MAX_LOAN_IMAGE_BYTES", max(map(len, (first, second, third))))
    copies = descriptor = None
    sent = []

    def respond(request):
        count = len(sent)
        if task_state(request)["history"]:
            message = json.loads(request.content)["messages"][-1]
            [block] = [item for item in message["content"] if item["type"] == "image_url"]
            expected = images[count]
            assert block["image_url"]["url"] == "data:image/png;base64," + expected["data_base64"]
            assert len(list(copies.glob("*/*.asset"))) == 1
            sent.append(expected)
            count += 1
        if count == len(images):
            return response("I checked the visible evidence across the selected images.")
        return proposal_response({"kind": "progress", "proposal": {"summary": f"Process image {count + 1}",
            "tool_call": {"descriptor_ref": descriptor, "arguments": {"value": f"page {count + 1}"}}}})

    def verify_cleared():
        assert not list(copies.glob("*/*.asset"))

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True,
            capabilities=("structured_output", "tool_calling", "vision_input")) as fixture:
        loan = prepare_image_loan(fixture)
        descriptor = loan.packages[0].profiles[0].descriptor_ref
        copies = fixture.kernel.coordinator.provider._host._asset_manager.input_root
        peer = NativePeer(loan, images, verify_cache=verify_cleared)
        root, _ = run_task(fixture, peer, "native-image-series")
        assert root.terminal_disposition.value == "completed", root.summary
        assert sent == list(images) and peer.released and not peer.attempt_images
        receipts = [receipt for _, receipt in peer.receipts]
        assert [item["attachment_ref"] for item in receipts] == [image["attachment_ref"] for image in images]
        assert len({item["tool_attempt_ref"] for item in receipts}) == len(images)
        assert len({item["transport_call_id"] for item in receipts}) == len(images)
        assert len({item["execution_id"] for item in receipts}) == 1


@pytest.mark.parametrize("case", ["exact", "other_module", "other_declaration", "other_task", "other_read"])
def test_page_transcription_requires_original_native_ocr_scope_and_exact_read_grant(case):
    module = "yichen.resource_manager.database"
    task_type = "yichen.resource_database.ocr"
    declaration_ref = "declaration:resource-database-ocr:v1"
    registration = {"module_id": "test.other" if case == "other_module" else module,
                    "declaration_ref": "test.other" if case == "other_declaration" else declaration_ref}
    scope = image_transport.is_native_database_ocr_scope(registration,
        "yichen.resource_database.slice" if case == "other_task" else task_type)
    call = GenericPackageTransportRequest.create(**{
        **request().model_dump(mode="json", exclude={"request_sha256"}),
        "package_id": module, "handler_ref": "db_slice_read" if case == "other_read" else "db_ocr_read",
        "host_operation": "llm.workbench.task_draft.v1", "arguments": {"image_block": 2, "mode": "image"},
    })
    grant = NativeImageDeliveryBinding(package_id=call.package_id, package_version=call.package_version,
        package_digest=call.package_digest, handler_ref=call.handler_ref, host_operation=call.host_operation,
        max_result_bytes=1_024)
    result = _package_result(attempt_ref=call.attempt_ref, authority_ref="host:exact").model_copy(update={
        "result": {"inline_attachment_refs": [_REFERENCE], "operation": "db_ocr_read", "ocr_transcription": True}})
    gateway = Gateway({"state": "completed", "response": result.model_dump(mode="json"),
                       "attachments": [image_reply(image_bytes())]})
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT,
        image_bindings=(grant,), resource_database_ocr=scope)
    transport.invoke(call, control=_control(call))
    bound = transport.take_image(call.execution_id, call.attempt_ref)
    _, followup = prepare_tool_image_followup(image=bound, goal="Sentinel caller instructions",
        result=result.result, related_result={"prior": "Prior page sentinel"}, baseline=None,
        materialize=lambda _: MaterializedProviderInputs(asset_ids=("fixture-asset",),
                                                        required_capabilities=("vision_input",)))
    assert followup.ocr_transcription is (case == "exact")
    if case == "exact":
        assert "Transcribe this single scanned document page completely" in followup.prompt
        assert "Sentinel caller instructions" not in followup.prompt and "Prior page sentinel" not in followup.prompt
    else:
        assert "Do not merely caption the image or only transcribe its text." in followup.prompt
        assert "Sentinel caller instructions" in followup.prompt


def test_peak_reservation_and_receipted_replay_never_stage_a_second_image(monkeypatch):
    from core.yichen_llm_workbench.v2.tool_artifacts import GenericPackageHostError

    data = image_bytes()
    image = image_reply(data)
    monkeypatch.setattr(image_transport, "_MAX_LOAN_IMAGE_BYTES", len(data))
    one, two = request(), request(execution_id="execution-b")
    grant = NativeImageDeliveryBinding(package_id=one.package_id, package_version=one.package_version,
        package_digest=one.package_digest, handler_ref=one.handler_ref, host_operation=one.host_operation,
        max_result_bytes=1_024)
    result = _package_result(attempt_ref=one.attempt_ref, authority_ref="host:exact").model_copy(update={
        "result": {"inline_attachment_refs": [_REFERENCE]}})
    reply = {"state": "completed", "response": result.model_dump(mode="json"), "attachments": [image]}
    replay = {**reply, "attachments": [], "image_delivery_state": "receipted"}
    gateway = Gateway(reply)
    transport = SidecarTaskToolTransport(gateway, loan_id="loan-a", execution_binding=lambda _: ROOT,
                                         image_bindings=(grant,))
    assert transport.invoke(one, control=_control(one)).result == result
    assert transport.take_image(one.execution_id, one.attempt_ref).data == data
    assert transport.invoke(one, control=_control(one)).result == result  # Already consumed, still in flight.
    assert transport.take_image(one.execution_id, one.attempt_ref) is None
    receipt = {"execution_id": one.execution_id, "tool_attempt_ref": one.attempt_ref,
        "attachment_ref": _REFERENCE, "sha256": image["sha256"], "media_type": image["media_type"],
        "provider_attempt_ref": "provider-a", "transport_call_id": "model-wire:" + "b" * 32}
    gateway.response = {"accepted": False, "loan_id": "loan-a"}
    with pytest.raises(GenericPackageHostError, match="did not confirm"):
        transport.record_image_receipt(receipt)
    gateway.response = reply
    with pytest.raises(GenericPackageHostError, match="outstanding image bytes"):
        transport.invoke(two, control=_control(two))
    gateway.response = {"accepted": True, "loan_id": "loan-a"}
    transport.record_image_receipt(receipt)
    with pytest.raises(GenericPackageHostError, match="conflicts with the original"):
        transport.record_image_receipt({**receipt, "provider_attempt_ref": "other-provider"})
    gateway.response = replay
    assert transport.invoke(one, control=_control(one)).result == result
    assert transport.take_image(one.execution_id, one.attempt_ref) is None
    observed = request("reconcile")
    assert transport.invoke(observed, control=_control(observed)).result == result
    assert transport.take_image(observed.execution_id, observed.attempt_ref) is None
    gateway.response = {**replay, "response": {**replay["response"], "result_ref": "changed"}}
    with pytest.raises(GenericPackageHostError, match="differs from its original result"):
        transport.invoke(observed, control=_control(observed))
    gateway.response = replay
    with pytest.raises(GenericPackageHostError, match="missing from the original execution"):
        transport.invoke(two, control=_control(two))
    gateway.response = {**reply, "attachments": []}
    with pytest.raises(GenericPackageHostError, match="bytes are unavailable"):
        transport.invoke(two, control=_control(two))
    gateway.response = reply
    assert transport.invoke(two, control=_control(two)).result == result
    assert transport.take_image(two.execution_id, two.attempt_ref).data == data


@pytest.mark.parametrize("fmt,mime", [("PNG", "image/png"), ("JPEG", "image/jpeg"), ("WEBP", "image/webp"), ("GIF", "image/gif")])
def test_native_pixels_require_matching_container_mime_and_digest(fmt, mime):
    from types import SimpleNamespace

    from core.yichen_llm_workbench.v2.tool_artifacts import GenericPackageHostError

    request = SimpleNamespace(execution_id="test-execution", attempt_ref="test-attempt")
    validated = image_reply(image_bytes(fmt), mime)
    image = BoundToolImage.from_host(validated, request)
    assert image.sha256 == validated["sha256"] and image.execution_id == request.execution_id
    for override in ({"sha256": "f" * 64}, {"media_type": "image/gif" if mime != "image/gif" else "image/png"},
                     {"attachment_ref": "../foreign-file"}, {"data_base64": "A" * 1_747_632}):
        with pytest.raises(GenericPackageHostError):
            BoundToolImage.from_host({**validated, **override}, request)


def test_json_only_tool_cannot_stage_a_returned_image_even_with_a_real_file_ref():
    from core.yichen_llm_workbench.v2.tool_artifacts import GenericPackageHostError

    call = request()
    result = _package_result(attempt_ref=call.attempt_ref, authority_ref="host:exact").model_copy(update={
        "result": {"inline_attachment_refs": [_REFERENCE]}})
    reply = {"state": "completed", "response": result.model_dump(mode="json"),
             "attachments": [image_reply(image_bytes())]}
    transport = SidecarTaskToolTransport(Gateway(reply), loan_id="loan-a", execution_binding=lambda _: ROOT)
    with pytest.raises(GenericPackageHostError, match="no native image delivery grant"):
        transport.invoke(call, control=_control(call))
    assert transport.take_image(call.execution_id, call.attempt_ref) is None
