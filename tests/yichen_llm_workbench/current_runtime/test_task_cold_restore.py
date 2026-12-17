"""Production Task assembly readback using only isolated synthetic data and peers."""

from dataclasses import asdict
import hashlib
import json
import os
from pathlib import Path
from shutil import copytree
import subprocess
import sys

import httpx

from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.business_journal import JournalLocation, TOOL_IMAGE_RECEIPT_SCHEMA, _filename
from core.yichen_llm_workbench.v2.provider_runtime_host import ProviderRuntimeHost
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
from core.yichen_llm_workbench.v2.task_tool_transport import NativeTaskToolLoan, PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
from tests.yichen_llm_workbench.channel_fixture import beichen_roots, publish_fixture_channels
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _OcrTasks
from tests.yichen_llm_workbench.v2.test_task_tool_transport import submit

from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_private_tool_image_delivery import _SCOPE, NativePeer, image_bytes, image_reply, prepare_image_loan, run_task
from .test_task_json_delivery import PrivateJsonPeer


def _task_call(runtime, operation, *, scope=_SCOPE, **fields):
    reply = _call(runtime, "component.llm_workbench.task." + operation,
        {"caller_scope": scope, "task": {"schema_version": "2.0", "operation": "llm.task." + operation, **fields}})
    assert reply.failure is None, reply.failure
    return reply.completed


def _snapshot_logs(directory):
    return {file.name: hashlib.sha256(file.read_bytes()).hexdigest() for file in sorted(directory.glob("*.jsonl"))}


_READ_FROZEN = """
import json
from pathlib import Path
import sys
tree, directory, execution = sys.argv[1:]
sys.path.insert(0, tree)
from core.yichen_llm_workbench.v2 import business_journal as codec
from core.yichen_llm_workbench.v2.task_runtime_history import CurrentTaskHistoryPort
assert Path(codec.__file__).is_relative_to(tree)
with codec.BusinessJournal(Path(directory)) as journal:
    page = journal.read(execution)
    [session] = (row for row in CurrentTaskHistoryPort(journal=journal).sessions() if row.spec.execution_id == execution)
    print(json.dumps({"events": [row.location.kind for row in page.events],
        "diagnostics": [row.code for row in page.diagnostics], "summary": session.summary,
        "report_ref": session.report.report_ref, "acknowledged": list(session.acknowledgements)}))
"""


def _frozen_readback(directory, execution_id):
    tree = Path(__file__).resolve().parents[3] / ".validation/w23t03/public-source-final/tree"
    if not (tree / "core/yichen_llm_workbench/v2/business_journal.py").is_file():
        return None  # The frozen source is an optional local evidence input, not a test dependency.
    completed = subprocess.run([sys.executable, "-B", "-c", _READ_FROZEN, str(tree), str(directory), execution_id],
        cwd=tree, capture_output=True, text=True, timeout=40)
    assert completed.returncode == 0, completed.stderr
    return json.loads(completed.stdout)


def _verify_restored_data(restored, expected, monkeypatch):
    execution_id, execution_ref = expected["execution_id"], expected["execution_ref"]
    failed_id, failed_ref = expected["failed_id"], expected["failed_ref"]
    original_submit = expected["original_submit"]
    roots = beichen_roots(restored, data_root=restored / "data", resource_root=restored / "resources")
    calls, releases, activated_kernels = [], [], []

    def deny_provider(request):
        calls.append(request)
        raise AssertionError("historical Task opened a provider request")

    def release_unused(**values):
        payload = values["payload"]
        assert payload["kind"] == "release", "historical Task replayed a native effect"
        releases.append(payload)
        return {"released": True, "loan_id": payload["loan_id"]}

    activate = CurrentTaskProductionKernel._activate

    def capture_activation(kernel):
        activate(kernel)
        activated_kernels.append(kernel)

    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", capture_activation)
    monkeypatch.setattr(ProviderRuntimeHost, "_create_provider", lambda host, channel, runtime:
        ProviderClient(channel, runtime, transport=httpx.MockTransport(deny_provider), asset_manager=host._asset_manager))
    gateway = SidecarHostGateway()
    monkeypatch.setattr(gateway, "request", release_unused)
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="r" * 64, host_gateway=gateway,
        _ocr_task_manager_factory=_OcrTasks, _isolated_test_provider=True)
    publish_fixture_channels(runtime, before_start=True)
    try:
        runtime.start()
        [kernel] = activated_kernels
        assert not kernel.coordinator.sessions()
        good_readback = _task_call(runtime, "get", execution_ref=execution_ref)
        assert good_readback["disposition"] == "final" and good_readback["task"]["terminal_disposition"] == "completed"
        [good_history] = [item for item in kernel._history_port.sessions() if item.spec.execution_id == execution_id]
        assert good_history.summary == expected["original_result_summary"]
        assert not _task_call(runtime, "terminal-report.pull", execution_ref=execution_ref, limit=1)["reports"]
        repeated_ack = _task_call(runtime, "terminal-report.ack", **expected["ack_arguments"])
        assert repeated_ack["acknowledged"] and repeated_ack["acknowledged_at_unix_ms"] == expected["ack_at"]
        assert not _task_call(runtime, "terminal-report.pull", execution_ref=failed_ref, limit=1)["reports"]
        [unresolved_history] = [item for item in kernel._history_port.sessions() if item.spec.execution_id == failed_id]
        assert kernel.task_port_service.report(unresolved_history).model_dump(mode="json") == expected["failed_report"]
        assert not unresolved_history.acknowledgements
        denied_ack = _task_call(runtime, "terminal-report.ack", report_ref=expected["failed_report"]["report_ref"],
            caller_idempotency_key="must-not-ack-old-unknown", disposition="accepted")
        assert not denied_ack["acknowledged"] and denied_ack["error"]["code"] == "terminal_report_not_found"
        assert _task_call(runtime, "get", scope={**_SCOPE, "instance_id": "other-instance"}, execution_ref=failed_ref)["task"] is None
        assert kernel._history_port.retention_protection().unresolved_root_ids == frozenset({failed_id})
        assert failed_id in kernel._history_port.protected_execution_ids()
        receipt = kernel.journal.read_at(JournalLocation(**expected["receipt_location"]))
        assert receipt.payload == expected["receipt_payload"]
        unknown_admission = _task_call(runtime, "admission-status", task_port_ref=original_submit["task_port_ref"],
                                      caller_idempotency_key=original_submit["caller_idempotency_key"])
        assert unknown_admission["state"] == "historical" and unknown_admission["worker_submitted"] is None
        assert unknown_admission["execution_ref"] == failed_ref and unknown_admission["dispatch_phase"] == "unknown"
        never_admitted = _task_call(runtime, "admission-status", task_port_ref=original_submit["task_port_ref"],
            caller_idempotency_key="round-unrelated-fresh-key")
        assert never_admitted["state"] == "not_found" and never_admitted["worker_submitted"] is False
        fresh_loan = NativeTaskToolLoan.model_validate_json(json.dumps(expected["original_loan"])).model_copy(
            update={"loan_id": "unused-replay-loan"})
        repeated = _call(runtime, "component.llm_workbench.task.submit", {"caller_scope": _SCOPE,
            "task": original_submit, "tool_loan": fresh_loan.model_dump(mode="json")})
        assert repeated.failure[0] == PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
        assert [item["loan_id"] for item in releases] == ["unused-replay-loan"]
        assert releases[0]["root"] is None, "only the newly rejected loan may be returned"
        assert not kernel.coordinator.sessions() and not calls
    finally:
        runtime.stop()
    assert runtime.terminal_zero_active
    return {"pid": os.getpid(), "runtime_instance_ref": runtime._runtime_instance_ref,
            "status": unknown_admission["state"], "worker_submitted": unknown_admission["worker_submitted"],
            "provider_calls": len(calls), "native_calls": len(releases), "returned_loan": releases[0]["loan_id"],
            "historical_ack_minted": denied_ack["acknowledged"], "unknown_report_added_to_delivery": False}


_RESTORE_IN_COLD_PROCESS = """
import json
from pathlib import Path
import sys
import pytest
from tests.yichen_llm_workbench.current_runtime.test_task_cold_restore import _verify_restored_data
with pytest.MonkeyPatch.context() as patch:
    print(json.dumps(_verify_restored_data(Path(sys.argv[1]), json.load(sys.stdin), patch)))
"""


def _read_back_in_new_process(root, expected):
    completed = subprocess.run([sys.executable, "-B", "-c", _RESTORE_IN_COLD_PROCESS, str(root)], input=json.dumps(expected),
        cwd=Path(__file__).resolve().parents[3], capture_output=True, text=True, timeout=55)
    assert completed.returncode == 0, completed.stderr
    return json.loads(completed.stdout)


class UnknownNativePeer(PrivateJsonPeer):
    @property
    def loan(self):
        return self.declaration


def test_completed_and_unknown_tasks_survive_restore_without_new_effects(tmp_path, monkeypatch):
    fresh = tmp_path / "fresh"
    restored = tmp_path / "restored"
    image = image_reply(image_bytes())
    descriptor = None
    unknown = False

    def respond(request):
        if not task_state(request)["history"]:
            return proposal_response({"kind": "progress", "proposal": {"summary": "Read the owned material.",
                "tool_call": {"descriptor_ref": descriptor, "arguments": {"value": "page 2"}}}})
        parts = json.loads(request.content)["messages"][-1]["content"]
        if unknown:
            assert image["data_base64"] not in json.dumps(parts)
            return proposal_response({"kind": "terminal", "proposal": {"disposition": "failed",
                "summary": "The original native attempt is unresolved.", "self_review": "No success claimed.",
                "acceptance_review": [{"review_note": "The original result is unknown."}]}})
        [pixel_block] = [part for part in parts if part["type"] == "image_url"]
        assert pixel_block["image_url"]["url"] == "data:image/png;base64," + image["data_base64"]
        return response("The original pixel result was retained.")

    with current_kernel_fixture(fresh, monkeypatch, respond, sidecar_facade=True,
            capabilities=("structured_output", "tool_calling", "vision_input")) as fixture:
        sidecar, directory = fixture.sidecar, fixture.kernel.journal.directory
        loan = prepare_image_loan(fixture)
        descriptor = loan.packages[0].profiles[0].descriptor_ref
        peer = NativePeer(loan, image)
        good, admitted = run_task(fixture, peer, "round-image-success")
        assert good.terminal_disposition.value == "completed", good.summary
        execution_id, execution_ref = good.execution_id, admitted["execution_ref"]
        [report] = _task_call(sidecar, "terminal-report.pull", execution_ref=execution_ref, limit=1)["reports"]
        assert report["result_summary"] == "The original pixel result was retained."
        ack_arguments = {"report_ref": report["report_ref"], "caller_idempotency_key": "round-receipt-ack", "disposition": "accepted"}
        ack = _task_call(sidecar, "terminal-report.ack", **ack_arguments)
        assert ack["acknowledged"] and peer.released and len(peer.attempts) == len(peer.receipts) == 1
        [receipt] = fixture.kernel.journal.read(execution_id, schema=TOOL_IMAGE_RECEIPT_SCHEMA).events
        assert receipt.payload == peer.receipts[0][1]

        unknown = True
        unknown_peer = UnknownNativePeer(loan.model_copy(update={"loan_id": "native-unknown-loan"}), outcome="business_unknown")
        failed, failed_admission = run_task(fixture, unknown_peer, "round-native-unresolved")
        assert failed.terminal_disposition.value == "failed", failed.summary
        failed_id, failed_ref = failed.execution_id, failed_admission["execution_ref"]
        assert failed.owner.snapshot().open_attempt_count == len(unknown_peer.executions) == 1
        assert not any(row["payload"]["kind"] == "release" for row in unknown_peer.calls)
        [failed_report] = _task_call(sidecar, "terminal-report.pull", execution_ref=failed_ref, limit=1)["reports"]
        assert failed_report["result_summary"] == "The original native attempt is unresolved."
        assert not fixture.kernel.journal.read(failed_id, schema=TOOL_IMAGE_RECEIPT_SCHEMA).events
        caller = sidecar._component_origin_authority.grant(_SCOPE)
        original_submit = submit(caller, key="round-native-unresolved").model_dump(mode="json")

    assert sidecar.terminal_zero_active
    original_hashes = _snapshot_logs(directory)
    assert set(original_hashes) == {_filename(execution_id), _filename(failed_id),
                                  _filename(execution_id, schema=TOOL_IMAGE_RECEIPT_SCHEMA)}
    copytree(fresh, restored)
    restored_logs = restored / directory.relative_to(fresh)
    expected = {"execution_id": execution_id, "execution_ref": execution_ref, "failed_id": failed_id, "failed_ref": failed_ref,
        "original_submit": original_submit, "original_loan": unknown_peer.loan.model_dump(mode="json"),
        "original_result_summary": report["result_summary"], "ack_arguments": ack_arguments, "ack_at": ack["acknowledged_at_unix_ms"],
        "failed_report": failed_report, "receipt_location": asdict(receipt.location), "receipt_payload": receipt.payload}
    reopened = _read_back_in_new_process(fresh, expected)
    restore = _read_back_in_new_process(restored, expected)
    assert len({os.getpid(), reopened["pid"], restore["pid"]}) == 3
    assert len({sidecar._runtime_instance_ref, reopened["runtime_instance_ref"], restore["runtime_instance_ref"]}) == 3
    frozen = _frozen_readback(restored_logs, execution_id)
    if frozen is not None:
        assert frozen == {"events": ["task_admitted", "model_request", "model_response", "tool_request", "tool_result",
                                    "model_request", "model_response", "task_terminal", "terminal_report_ack"],
                          "diagnostics": [], "summary": report["result_summary"],
                          "report_ref": report["report_ref"], "acknowledged": [report["report_ref"]]}
    assert _snapshot_logs(directory) == _snapshot_logs(restored_logs) == original_hashes
    if evidence := os.environ.get("YICHEN_ARTIFACT_EVIDENCE"):
        (Path(evidence) / "task-cold-restore.json").write_text(json.dumps({
            "fresh_source_tasks": 2, "fresh_pid": os.getpid(), "restored_root_is_distinct": fresh != restored,
            "original_journal_sha256": original_hashes, "restored_journals_byte_identical": True,
            "completed": {"execution_ref": execution_ref, "report_ref": report["report_ref"],
                "terminal_ack": ack["acknowledged"], "tool_receipt": receipt.payload,
                "native_loan_returned": peer.released},
            "unresolved": {"execution_ref": failed_ref, "report_ref": failed_report["report_ref"],
                "original_native_executions": len(unknown_peer.executions), "protected": True},
            "fresh_runtime_instance_ref": sidecar._runtime_instance_ref, "reopened": reopened, "restore": restore,
            "frozen_w23t03_business_readback": frozen,
        }, indent=2) + "\n", encoding="utf-8")
