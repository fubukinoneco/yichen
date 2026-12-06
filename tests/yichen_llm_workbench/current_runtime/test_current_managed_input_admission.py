"""Real host input binding before admission, without creating an executable stub."""
import hashlib
import json

import httpx
import pytest

from .current_kernel_fixture import current_kernel_fixture
from core.yichen_llm_workbench.v2.contracts import OwnerRef, TaskOriginEnvelope, TaskOriginKind
from core.yichen_llm_workbench.v2.managed_input_transport import (
    SidecarManagedInputResolver, ManagedInputHostBinding, BEICHEN_INPUT_HOST_OPERATION, BEICHEN_INPUT_HOST_ROUTE,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import StandardTaskCallerGrant
from core.yichen_llm_workbench.v2.standard_task_refs import public_task_ref


SOURCE = b"authoritative-input"


def grant():
    return StandardTaskCallerGrant(origin=TaskOriginEnvelope(envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.BEICHEN, owner=OwnerRef(owner_namespace="desktop.beichen", owner_id="scope:test"),
        caller_ref="caller:beichen:test", authenticated=True, authentication_context_ref="auth:input-admission",
        beichen_consultation_allowed=False), allowed_task_port_refs=("port:current-kernel-fixture",))


def payload(key):
    return {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": key,
        "task_port_ref": "port:current-kernel-fixture", "external_task_ref": key,
        "goal": "Read the bound source and report completion.",
        "acceptance_contract": {"summary": "Read the source", "criteria": ["The source was read"]},
        "task_files": [{"file_ref": "file:source", "display_name": "source.txt", "media_type": "text/plain",
                        "size_bytes": len(SOURCE), "sha256": hashlib.sha256(SOURCE).hexdigest()}]}


def response(_request):
    content = json.dumps({"kind": "terminal", "proposal": {"disposition": "completed", "summary": "Source read.",
        "acceptance_review": [{"review_note": "The bound source was read."}], "self_review": "Verified."}})
    return httpx.Response(200, json={"choices": [{"message": {"role": "assistant", "content": content},
        "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}})


def configure_resolver(tmp_path, context, *, reject=False):
    source = tmp_path / "source.txt"
    source.write_bytes(SOURCE)

    def configure(host):
        def binding(execution_id):
            origin, task_port_ref, external = host.trusted_task_binding(execution_id)
            context["execution_id"] = execution_id
            assert origin.origin_kind is TaskOriginKind.BEICHEN
            assert external == "managed-input"
            assert context["kernel"]._current_tasks.get(execution_id) is None
            with pytest.raises(ValueError, match="no current or scoped"):
                host.trusted_task_binding("foreign-execution")
            return ManagedInputHostBinding(BEICHEN_INPUT_HOST_ROUTE, BEICHEN_INPUT_HOST_OPERATION,
                public_task_ref(origin=origin, task_port_ref=task_port_ref, execution_id=execution_id),
                {"external_task_ref": external})

        class Gateway:
            def request(self, *, parent_request_id, operation, payload):
                assert operation == BEICHEN_INPUT_HOST_OPERATION
                assert payload["external_task_ref"] == "managed-input"
                if reject:
                    raise ValueError("host rejected the source")
                return {"public_ref": payload["public_ref"], "kind": payload["expected_kind"],
                    "media_type": payload["expected_media_type"], "size_bytes": payload["expected_size_bytes"],
                    "sha256": payload["expected_sha256"], "display_name": "source.txt", "source_path": str(source)}

        host.bind_managed_input_resolver(SidecarManagedInputResolver(Gateway(), execution_binding=binding))
    return configure


def test_beichen_materialization_uses_exact_temporary_input_binding(tmp_path, monkeypatch):
    context = {}
    caller = grant()
    with current_kernel_fixture(tmp_path, monkeypatch, response, task_grant=caller,
            configure=configure_resolver(tmp_path, context)) as f:
        context["kernel"] = f.kernel
        result = f.host.dispatch_trusted_host_task(caller=caller, payload=payload("managed-input"))
        assert result.admitted
        session = f.kernel.coordinator.get(context["execution_id"])
        assert session.done.wait(10)
        assert session.terminal_disposition.value == "completed", session.summary
        assert SOURCE.decode() in f.calls[0].content.decode()
        assert getattr(f.kernel._input_admission, "binding", None) is None


def test_failed_materialization_revokes_pending_identity_without_admission(tmp_path, monkeypatch):
    context = {}
    caller = grant()
    with current_kernel_fixture(tmp_path, monkeypatch, response, task_grant=caller,
            configure=configure_resolver(tmp_path, context, reject=True)) as f:
        context["kernel"] = f.kernel
        with pytest.raises(ValueError, match="resolver rejected"):
            f.host.dispatch_trusted_host_task(caller=caller, payload=payload("managed-input"))
        assert not f.calls and not f.kernel.coordinator.sessions()
        with pytest.raises(ValueError, match="no current or scoped"):
            f.host.trusted_task_binding(context["execution_id"])
        assert getattr(f.kernel._input_admission, "binding", None) is None
