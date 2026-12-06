"""Current kernel plus the private sidecar adapter; native peer is synthetic."""
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_tool_transport import PRIVATE_TOOL_HOST_ROUTE_PREFIX
from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter
from tests.yichen_llm_workbench.v2.test_managed_runtime import _package_result
from tests.yichen_llm_workbench.v2.test_task_tool_transport import native_loan
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_task_runtime_attachments import payload, root_for


def test_current_root_uses_caller_package_and_returns_real_result_before_retired_release(tmp_path, monkeypatch):
    declaration = native_loan()
    package = declaration.packages[0]
    descriptor = ToolPackageDescriptorAdapter().adapt(package.manifest, package.binding.descriptor_binding())[0]
    caller_files = tmp_path / "caller-files"
    calls = []

    class NativePeer:
        def request(self, *, parent_request_id, operation, payload, timeout_seconds):
            assert parent_request_id == PRIVATE_TOOL_HOST_ROUTE_PREFIX + declaration.loan_id
            calls.append(payload)
            if payload["kind"] == "release":
                assert payload["reason"] == "retired"
                assert payload["root"] == next(item["root"] for item in calls if item["kind"] == "attempt")
                return {"released": True, "loan_id": declaration.loan_id}
            call = payload["request"]
            assert payload["root"]["root_execution_id"] == call["execution_id"]
            if call["operation"] == "query":
                return {"state": "absent"}
            assert call["operation"] == "execute"
            caller_files.mkdir()
            (caller_files / "result.txt").write_text(call["arguments"]["action"]["value"], encoding="utf-8")
            result = _package_result(attempt_ref=call["attempt_ref"], authority_ref=package.binding.host_authority_ref)
            return {"state": "completed", "response": result.model_dump(mode="json"), "attachments": []}

    def provider(request):
        state = task_state(request)
        if not state["history"]:
            tool = next(item for item in state["tools"] if item["descriptor_ref"] == descriptor.descriptor_ref)
            return proposal_response({"kind": "progress", "proposal": {"summary": "Call the borrowed tool",
                "tool_call": {"descriptor_ref": tool["descriptor_ref"],
                    "arguments": {"base_revision": 1, "action": {"value": "caller-owned-output"}}}}})
        return response("The caller's tool finished")

    with current_kernel_fixture(tmp_path / "workbench", monkeypatch, provider) as fixture:
        runtime = object.__new__(WorkbenchV2SidecarRuntime)
        runtime._host_gateway = NativePeer()
        runtime._managed_input_resolver = None
        result = runtime._dispatch_task_with_managed_inputs(
            fixture.host, fixture.task_grant, payload("docking"), native_loan=declaration)
        root = root_for(fixture, "docking")
        assert result.admitted
        assert root.done.wait(15)
        root.future.result(timeout=5)
        assert root.terminal_disposition.value == "completed"
        assert (caller_files / "result.txt").read_text(encoding="utf-8") == "caller-owned-output"
        assert calls[-1]["kind"] == "release"
        assert len([call for call in calls if call["kind"] == "attempt" and call["request"]["operation"] == "execute"]) == 1
        assert not fixture.kernel._task_tool_attachments
        assert not fixture.kernel._task_tool_overlays
