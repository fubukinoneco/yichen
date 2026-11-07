"""Private image copy-out preserves original Task visibility and store integrity."""
import base64

import pytest

from core.yichen_llm_workbench.v2.component_delivered_images import (
    COMPONENT_DELIVERED_IMAGE_OPERATION, MAX_COMPONENT_DELIVERED_IMAGE_BYTES,
    ComponentDeliveredImageError, read_component_delivered_image,
)
from core.yichen_llm_workbench.v2.sidecar_runtime import _SidecarComponentOriginAuthority, _COMPONENT_TASK_OPERATIONS
from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry, RuntimeValueRef
from .test_task_runtime_ports import Coordinator, session, task_port, terminal

PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aZ1cAAAAASUVORK5CYII=")


@pytest.fixture
def image_task(tmp_path):
    authority = _SidecarComponentOriginAuthority("image-test-session")
    scope = {"person_id": "image-person", "component_id": "yichen.research_reader", "instance_id": "reader-one"}
    caller = authority.grant(scope)
    current = terminal(session(caller))
    current.spec.request = current.spec.request.model_copy(update={"task_port_ref": caller.allowed_task_port_refs[0]})
    registry = RuntimeTaskRegistry()
    registry.admit(execution_id=current.spec.execution_id, command_id="admit", admission=RuntimeValueRef("admission", ()))
    store = CurrentTaskArtifactStore(directory=tmp_path / "images", registry=registry)
    current.artifacts = (store.put_artifact(current.spec.execution_id, PNG, media_type="image/png"),)
    port = task_port(Coordinator(current))
    public = port.report(current).artifacts[0]
    request = {"operation": COMPONENT_DELIVERED_IMAGE_OPERATION, "execution_ref": port.execution_ref(current), "artifact_ref": public.artifact_ref}
    try:
        yield current, store, port, caller, scope, authority, request
    finally:
        store.close()


def read(fixture, **overrides):
    _, store, port, caller, _, _, request = fixture
    return read_component_delivered_image(task_port=port, artifact_store=store, caller=caller, request={**request, **overrides})


def test_one_original_store_read_and_ack_does_not_delete_the_original_artifact(image_task, monkeypatch):
    current, store, port, caller, _, _, request = image_task
    original = store.read_artifact
    calls = []
    monkeypatch.setattr(store, "read_artifact", lambda execution, artifact: (calls.append((execution, artifact)), original(execution, artifact))[1])
    result = read(image_task)
    assert base64.b64decode(result.pop("data_base64")) == PNG
    assert result == {"execution_ref": request["execution_ref"], "report_ref": port.report(current).report_ref,
        "artifact_ref": request["artifact_ref"], "sha256": current.artifacts[0].sha256,
        "media_type": "image/png", "size_bytes": len(PNG)}
    assert len(calls) == 1
    current.acknowledgements[port.report(current).report_ref] = (None, 1)
    assert not port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "limit": 1}, caller=caller).reports
    assert base64.b64decode(read(image_task)["data_base64"]) == PNG
    assert COMPONENT_DELIVERED_IMAGE_OPERATION not in _COMPONENT_TASK_OPERATIONS


@pytest.mark.parametrize("field,value", [("component_id", "foreign.component"), ("instance_id", "foreign-instance"), ("person_id", "foreign-person")])
def test_other_component_instance_or_owner_cannot_read(image_task, field, value):
    _, store, port, _, scope, authority, request = image_task
    with pytest.raises(ComponentDeliveredImageError, match="task_not_found"):
        read_component_delivered_image(task_port=port, artifact_store=store,
            caller=authority.grant({**scope, field: value}), request=request)


@pytest.mark.parametrize("replacement", ["C:/private/chart.png", "https://example.test/image.png", "../another-task", "artifact:" + "0" * 64])
def test_no_paths_urls_internal_refs_or_undelivered_public_refs(image_task, replacement):
    with pytest.raises(ComponentDeliveredImageError):
        read(image_task, artifact_ref=replacement)
    with pytest.raises(ComponentDeliveredImageError):
        read(image_task, artifact_ref=image_task[0].artifacts[0].artifact_ref)
    with pytest.raises(ComponentDeliveredImageError):
        read(image_task, execution_ref="task:" + "f" * 64)


def test_active_non_png_oversize_and_store_integrity_fail_closed(image_task):
    current, store, port, _, _, _, _ = image_task
    from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState
    current.lifecycle = TaskLifecycleState.ACTIVE
    with pytest.raises(ComponentDeliveredImageError, match="not_delivered"):
        read(image_task)
    current.lifecycle = TaskLifecycleState.TERMINAL
    for mime, data, code in [("text/plain", b"not an image", "not_png"),
            ("image/png", b"x" * (MAX_COMPONENT_DELIVERED_IMAGE_BYTES + 1), "image_too_large")]:
        current.artifacts = (store.put_artifact(current.spec.execution_id, data, media_type=mime),)
        current.report = None
        with pytest.raises(ComponentDeliveredImageError, match=code):
            read(image_task, artifact_ref=port.report(current).artifacts[0].artifact_ref)
    current.artifacts = (store.put_artifact(current.spec.execution_id, PNG, media_type="image/png"),)
    current.report = None
    store._path(current.spec.execution_id, current.artifacts[0].sha256).write_bytes(b"x" * len(PNG))
    with pytest.raises(Exception, match="integrity"):
        read(image_task, artifact_ref=port.report(current).artifacts[0].artifact_ref)


def test_real_private_application_holder_dispatch_is_current_only_and_not_a_public_task_operation(tmp_path, monkeypatch):
    from .current_kernel_fixture import current_kernel_fixture
    from .test_current_task_flow import response
    from core.yichen_llm_workbench.v2.kernel import KernelDormantError, WorkbenchV2ApplicationPort
    from core.yichen_llm_workbench.v2.standard_task_port import parse_standard_task_request
    authority = _SidecarComponentOriginAuthority("current-private-image-holder")
    caller = authority.grant({"person_id": "holder-person", "component_id": "yichen.research_reader", "instance_id": "holder-instance"})
    with current_kernel_fixture(tmp_path / "current", monkeypatch, lambda _: response(), task_grant=caller) as f:
        submitted = f.task.call({"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": "holder-one",
            "task_port_ref": caller.allowed_task_port_refs[0], "goal": "Finish the deterministic local fixture.",
            "acceptance_contract": {"summary": "Fixture only", "criteria": ["Return the fixed reply"]}})
        current = f.kernel.coordinator.sessions()[0]
        assert current.done.wait(20)
        request = {"operation": COMPONENT_DELIVERED_IMAGE_OPERATION, "execution_ref": submitted.execution_ref, "artifact_ref": "artifact:" + "f" * 64}
        assert type(f.host._application) is WorkbenchV2ApplicationPort
        with pytest.raises(ComponentDeliveredImageError, match="not_delivered"):
            f.host.read_trusted_component_delivered_image(caller=caller, request=request)
        with pytest.raises(Exception):
            parse_standard_task_request({"schema_version": "2.0", **request})
        assert set(_COMPONENT_TASK_OPERATIONS.values()) == {"llm.task.submit", "llm.task.get", "llm.task.list", "llm.task.cancel",
            "llm.task.terminal-report.pull", "llm.task.terminal-report.ack", "llm.task.admission-status"}
    from tests.yichen_llm_workbench.v2.test_kernel import _graph
    graph = _graph(tmp_path / "legacy-data", tmp_path / "legacy-config")
    try:
        legacy = graph.issue()
        assert type(legacy) is WorkbenchV2ApplicationPort
        with pytest.raises(KernelDormantError, match="current task kernel"):
            legacy.read_trusted_component_delivered_image(caller=caller, request=request)
    finally:
        graph.close()
