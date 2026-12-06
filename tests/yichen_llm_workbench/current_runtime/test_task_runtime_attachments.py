"""Real current-kernel tool loans; physical provider HTTP alone is replaced."""
from dataclasses import FrozenInstanceError
import json
import threading

import pytest

from core.yichen_llm_workbench.v2 import standard_port_contracts as ports
from core.yichen_llm_workbench.v2.budget import ToolAttemptReservationProfile
from core.yichen_llm_workbench.v2.business_journal import BusinessJournal
from core.yichen_llm_workbench.v2.contracts import TaskOriginKind, ToolAttemptState, canonical_sha256, _thaw_json_containers
from core.yichen_llm_workbench.v2.production_config import ManagedNonWebToolBundle
from core.yichen_llm_workbench.v2.task_runtime_admission import read_root_admission, root_admission_from_event, root_admission_identity
from core.yichen_llm_workbench.v2.task_runtime_attachments import TrustedTaskToolAttachment, task_submission_sha256
from core.yichen_llm_workbench.v2.tools.descriptors import ToolHealthSnapshot, UnifiedToolDescriptor
from tests.yichen_llm_workbench.v2.test_production_host import _package_attempt_profile
from tests.yichen_llm_workbench.v2.test_unified_tools import _common_descriptor, _outcome
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_task_runtime_admission import setup as admission_fixture


TOOL_REF = "tool:caller:document-write-v1"
CAPABILITY = "caller.document.write"


def descriptor(ref=TOOL_REF, capability=CAPABILITY):
    original = _common_descriptor(descriptor_ref=ref, display_name="Caller document edit")
    return replace_descriptor(original, required_capability_refs=(capability,))


def replace_descriptor(original, **changes):
    values = {name: getattr(original, name) for name in type(original).model_fields
        if name != "descriptor_sha256"}
    values.update(input_schema=_thaw_json_containers(original.input_schema),
        output_schema=_thaw_json_containers(original.output_schema))
    return UnifiedToolDescriptor.create(**{**values, **changes})


class FileBackend:
    def __init__(self, item, directory, label, *, finish=None, unknown=False):
        self.descriptor_ref = item.descriptor_ref
        self.item, self.directory, self.label = item, directory, label
        self.finish, self.unknown = finish, unknown
        self.entered, self.allow_result = threading.Event(), threading.Event()
        self.requests, self.queries = [], []

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    def execute(self, request, *, context):
        context.assert_request(request)
        context.execution_control().assert_current_authority()
        self.requests.append(request)
        self.entered.set()
        if self.finish is not None:
            assert self.finish.wait(15), "synthetic backend gate did not open"
        self.directory.mkdir(parents=True, exist_ok=True)
        (self.directory / "result.txt").write_text(self.label + ":" + request.arguments["message"], encoding="utf-8")
        return _outcome(attempt_ref=request.attempt_ref, payload=self.label,
            state=ToolAttemptState.OUTCOME_UNKNOWN if self.unknown else ToolAttemptState.SUCCEEDED)

    def reconcile(self, request, *, context):
        context.assert_request(request)
        self.queries.append(request.attempt_ref)
        return (_outcome(attempt_ref=request.attempt_ref, payload=self.label)
            if self.allow_result.is_set() else None)


class ExactAuthority:
    def __init__(self, item, backend):
        self.authority_ref = item.origin.execution_authority_ref
        self.item, self.backend, self.checked = item, backend, []

    def verify_backend_identity(self, *, descriptor, backend):
        self.checked.append(backend)
        return descriptor == self.item and backend is self.backend


def bundle_for(item, backend, *, cost=1):
    base = _package_attempt_profile(item)
    profile = ToolAttemptReservationProfile.create(**{
        name: getattr(base, name) for name in type(base).model_fields
        if name not in {"profile_sha256", "reservation"}
    }, reservation=base.reservation.model_copy(update={"tool_cost_units": cost}))
    authority = ExactAuthority(item, backend)
    bundle = ManagedNonWebToolBundle(descriptors=(item,), attempt_reservation_profiles=(profile,),
        backends={item.descriptor_ref: backend}, backend_identity_authorities={authority.authority_ref: authority})
    return bundle, authority


def payload(key="one", goal=None):
    return {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": key,
        "task_port_ref": "port:current-kernel-fixture", "goal": goal or key,
        "acceptance_contract": {"summary": "Use the caller tool", "criteria": ["Complete once"]}}


def attachment(fixture, key, bundle, released, *, declaration=None):
    return TrustedTaskToolAttachment.create(caller=fixture.task_grant,
        task_port_ref="port:current-kernel-fixture", caller_idempotency_key=key,
        declaration_sha256=declaration or canonical_sha256({"caller_loan": key}),
        bundle=bundle, release=lambda: released.append(key))


def dispatch(fixture, request, loan=None):
    return fixture.host.dispatch_trusted_host_task(caller=fixture.task_grant,
        payload=request, **({"tool_attachment": loan} if loan is not None else {}))


def root_for(fixture, key):
    execution = root_admission_identity(fixture.task_grant,
        task_port_ref="port:current-kernel-fixture", caller_idempotency_key=key)
    return fixture.kernel.coordinator.get(execution)


def tool_reply(request):
    state = task_state(request)
    if not state["history"]:
        assert TOOL_REF in {item["descriptor_ref"] for item in state["tools"]}
        return proposal_response({"kind": "progress", "proposal": {"summary": "Use the caller's tool.",
            "tool_call": {"descriptor_ref": TOOL_REF, "arguments": {"message": state["goal"]}}}})
    return response(state["goal"] + " completed")


@pytest.mark.parametrize("cancel_first", [False, True])
def test_same_ref_roots_keep_distinct_backends_authorities_profiles_and_release(tmp_path, monkeypatch, cancel_first):
    item, finish = descriptor(), threading.Event()
    a = FileBackend(item, tmp_path / "caller-a", "A", finish=finish)
    b = FileBackend(item, tmp_path / "caller-b", "B")
    bundle_a, authority_a = bundle_for(item, a, cost=1)
    bundle_b, authority_b = bundle_for(item, b, cost=2)
    released = []
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, tool_reply, runtime_concurrency=2) as f:
        common = f.kernel.configuration.tool_registry.management_snapshot
        original_policy = f.kernel.configuration.budget_policy
        lookup = f.kernel._current_task_tool_bundle
        def lookup_without_tools_lock(execution_id):
            assert not f.kernel._current_tool_runtime._lock._is_owned()
            return lookup(execution_id)
        monkeypatch.setattr(f.kernel, "_current_task_tool_bundle", lookup_without_tools_lock)
        first = attachment(f, "A", bundle_a, released)
        second = attachment(f, "B", bundle_b, released)
        try:
            admitted_a = dispatch(f, payload("A"), first)
            assert a.entered.wait(10), [
                (event.location.kind, event.payload) for event in f.kernel.journal.read(root_for(f, "A").execution_id).events
                if event.location.kind in {"tool_result", "task_terminal", "model_response"}]
            root_a = root_for(f, "A")
            assert first.host_execution_binding(root_a.execution_id) == {
                "root_execution_id": root_a.execution_id,
                "public_execution_ref": admitted_a.execution_ref,
                "external_task_ref": None,
            }
            with pytest.raises(ValueError, match="another root"):
                first.host_execution_binding("unrelated-execution")
            with pytest.raises(ValueError, match="another root"):
                first.release_unadopted()
            assert root_a.spec.budget_policy.tool_attempt_profile(TOOL_REF).reservation.tool_cost_units == 1
            admitted_b = dispatch(f, payload("B"), second)
            root_b = root_for(f, "B")
            assert root_b.done.wait(15)
            root_b.future.result(timeout=5)
            assert released == ["B"] and second.released and not first.released
            assert not root_a.done.is_set()
            assert root_a.execution_id in f.kernel._current_tool_runtime._task_bundles
            assert root_b.execution_id not in f.kernel._current_tool_runtime._task_bundles
            assert root_a.execution_id in f.kernel._task_tool_overlays
            assert root_b.execution_id not in f.kernel._task_tool_overlays
            duplicate = attachment(f, "A", bundle_b, [], declaration=first.declaration_sha256)
            with pytest.raises(ports.StandardPortProtocolError) as conflict:
                dispatch(f, payload("A"), duplicate)
            assert conflict.value.error.code == "task_idempotency_conflict"
            assert not duplicate.adopted
            # A successful idempotent read cannot adopt/revoke a second loan.
            duplicate_released = []
            same = attachment(f, "A", bundle_a, duplicate_released)
            assert dispatch(f, payload("A"), same).execution_ref == admitted_a.execution_ref
            assert not same.adopted and duplicate_released == []
            health = item.health
            refreshed = ToolHealthSnapshot.create(state=health.state, health_revision=health.health_revision,
                checked_at_unix_ms=health.checked_at_unix_ms + 1, reason_code=health.reason_code)
            refreshed_item = replace_descriptor(item, health=refreshed)
            assert refreshed_item.descriptor_sha256 != item.descriptor_sha256
            refreshed_backend = FileBackend(refreshed_item, tmp_path / "unused-refreshed", "not-installed")
            refreshed_bundle, _ = bundle_for(refreshed_item, refreshed_backend)
            refreshed_loan = attachment(f, "A", refreshed_bundle, duplicate_released)
            assert refreshed_loan.metadata == first.metadata
            assert dispatch(f, payload("A"), refreshed_loan).execution_ref == admitted_a.execution_ref
            assert not refreshed_loan.adopted and not refreshed_backend.requests and not duplicate_released
            assert same.release_unadopted()
            assert duplicate_released == ["A"] and not first.released
            if cancel_first:
                assert f.kernel.coordinator.cancel(root_a)
                assert not first.released and released == ["B"]
            finish.set()
            assert root_a.done.wait(15)
            root_a.future.result(timeout=5)
            assert released == ["B", "A"] and first.released
            assert root_a.terminal_disposition.value == ("cancelled" if cancel_first else "completed")
            assert root_b.terminal_disposition.value == "completed"
            assert admitted_a.execution_ref != admitted_b.execution_ref
            assert f.kernel.configuration.tool_registry.management_snapshot is common
            assert f.kernel.configuration.budget_policy is original_policy
            assert TOOL_REF not in f.kernel._current_tool_runtime._backends
            assert all(value is a for value in authority_a.checked)
            assert all(value is b for value in authority_b.checked)
            assert len(a.requests) == len(b.requests) == 1
            assert (a.directory / "result.txt").read_text() == "A:A"
            assert (b.directory / "result.txt").read_text() == "B:B"
            events = f.kernel.journal.read(root_a.execution_id).events
            head = events[0]
            assert head.payload["tool_attachment"] == dict(first.metadata)
            assert str(a.directory) not in json.dumps(head.payload)
            historical = root_admission_from_event(head, f.task_grant,
                task_port_ref=first.task_port_ref, caller_idempotency_key="A")
            assert historical.submission_sha256 == root_a.submission_sha256
        finally:
            finish.set()


def test_no_attachment_keeps_original_digest_and_admission_shape(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        request = payload("legacy-compatible")
        dispatch(f, request)
        root = root_for(f, "legacy-compatible")
        assert root.done.wait(15)
        root.future.result(timeout=5)
        parsed = ports.StandardTaskSubmitRequest.model_validate(request, strict=False)
        assert root.submission_sha256 == task_submission_sha256(parsed) == canonical_sha256(parsed)
        head = f.kernel.journal.read(root.execution_id, limit=1, scan_limit=1).events[0]
        assert set(head.payload) == {"request", "display", "origin", "created_at", "origin_kind", "caller_ref"}
        assert not f.kernel._task_tool_overlays and not f.kernel._task_tool_attachments
        assert root_admission_from_event(head, f.task_grant, task_port_ref=parsed.task_port_ref,
            caller_idempotency_key=parsed.caller_idempotency_key).submission_sha256 == canonical_sha256(parsed)


def test_attachment_history_blocks_replay_and_changes_conflict(tmp_path, monkeypatch):
    item, released = descriptor(), []
    backend = FileBackend(item, tmp_path / "caller", "history")
    bundle, _ = bundle_for(item, backend)
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, tool_reply) as f:
        loan = attachment(f, "history", bundle, released)
        dispatch(f, payload("history"), loan)
        root = root_for(f, "history")
        assert root.done.wait(15)
        root.future.result(timeout=5)
        grant, directory, expected_sha = f.task_grant, f.kernel.journal.directory, root.submission_sha256
    with BusinessJournal(directory) as journal:
        fixture = admission_fixture(journal, monkeypatch, caller=grant)
        assert read_root_admission(journal, grant, task_port_ref=loan.task_port_ref,
            caller_idempotency_key="history").submission_sha256 == expected_sha
        with pytest.raises(ports.StandardPortProtocolError) as historical:
            fixture.port.dispatch(payload("history"), caller=grant, tool_attachment=loan)
        assert historical.value.error.code == "task_admission_historical"
        for changed in (None, TrustedTaskToolAttachment.create(caller=grant, task_port_ref=loan.task_port_ref,
                caller_idempotency_key="history", declaration_sha256="e" * 64, bundle=bundle, release=lambda: None)):
            with pytest.raises(ports.StandardPortProtocolError) as conflict:
                fixture.port.dispatch(payload("history"), caller=grant, tool_attachment=changed)
            assert conflict.value.error.code == "task_idempotency_conflict"
        assert not fixture.builds and not fixture.coordinator._main_workers.submitted
        assert len(backend.requests) == 1 and released == ["history"]


def test_trusted_scope_required_and_model_context_cannot_install_tools(tmp_path, monkeypatch):
    item, released = descriptor(), []
    backend = FileBackend(item, tmp_path / "caller", "scope")
    bundle, _ = bundle_for(item, backend)
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, lambda request: response()) as f:
        loan = attachment(f, "scope", bundle, released)
        assert not loan.adopted
        with pytest.raises(FrozenInstanceError):
            loan.declaration_sha256 = "a" * 64
        with pytest.raises(TypeError):
            loan.metadata["declaration_sha256"] = "a" * 64
        with pytest.raises(ValueError, match="authenticated submission"):
            dispatch(f, payload("other"), loan)
        other = f.task_grant.model_copy(update={"origin": f.task_grant.origin.model_copy(
            update={"caller_ref": "caller:other-person"})})
        with pytest.raises(ValueError, match="authenticated submission"):
            loan.validate_submission(other, ports.StandardTaskSubmitRequest.model_validate(payload("scope"), strict=False))
        with pytest.raises(ports.StandardPortAuthorizationError):
            f.kernel.task_port_service.dispatch({"schema_version": "2.0", "operation": "llm.task.list"},
                caller=f.task_grant, tool_attachment=loan)
        with pytest.raises(ValueError):
            ports.StandardTaskSubmitRequest.model_validate({**payload("scope"), "tool_attachment": dict(loan.metadata)}, strict=False)
        for bad in (ManagedNonWebToolBundle.empty(),):
            with pytest.raises(ValueError, match="materialized host loan"):
                attachment(f, "empty", bad, released)
        with pytest.raises(ValueError, match="materialized host loan"):
            TrustedTaskToolAttachment.create(caller=f.task_grant.model_copy(update={
                "origin": f.task_grant.origin.model_copy(update={"origin_kind": TaskOriginKind.BEICHEN})}),
                task_port_ref=loan.task_port_ref, caller_idempotency_key="beichen", declaration_sha256="b" * 64,
                bundle=bundle, release=lambda: None)
        # Prompt/context declarations remain reference data, never authority.
        request = {**payload("plain"), "context": {"tool_attachment": dict(loan.metadata), "tool_ref": TOOL_REF}}
        dispatch(f, request)
        root = root_for(f, "plain")
        assert root.done.wait(15)
        root.future.result(timeout=5)
        assert not backend.requests and not loan.adopted and not released
        assert TOOL_REF not in {row["descriptor_ref"] for row in task_state(f.calls[0])["tools"]}


def test_proven_unadmitted_build_failure_releases_only_its_loan(tmp_path, monkeypatch):
    item, released = descriptor(), []
    backend = FileBackend(item, tmp_path / "caller", "failed")
    bundle, _ = bundle_for(item, backend)
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, lambda request: response()) as f:
        loan = attachment(f, "build-failure", bundle, released)
        def fail(*args, **kwargs):
            raise RuntimeError("injected materialization failure before admission")
        with monkeypatch.context() as fault:
            fault.setattr(f.kernel, "_build_spec", fail)
            with pytest.raises(RuntimeError, match="injected materialization"):
                dispatch(f, payload("build-failure"), loan)
        assert released == ["build-failure"] and loan.released
        assert root_for(f, "build-failure") is None and not backend.requests
        assert not f.kernel._task_tool_overlays and not f.kernel._task_tool_attachments
        assert not f.kernel._current_tasks.snapshots()


@pytest.mark.parametrize("delegated", [False, True])
def test_unknown_holds_root_loan_after_cancel_and_ack_until_real_retirement(tmp_path, monkeypatch, delegated):
    item, released = descriptor(), []
    backend = FileBackend(item, tmp_path / "caller", "unknown", unknown=True)
    bundle, _ = bundle_for(item, backend)
    def respond(request):
        state = task_state(request)
        if delegated and state["goal"] == "parent":
            if not state["history"]:
                guidance = state["child_guidance"]
                return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate the same loan subset.",
                    "child_allocations": [{"candidate_ref": "child-one", "objective": "child",
                        "completion_contract": {"summary": "Use the loan", "criteria": ["Use once"]},
                        "proposed_model_option_ref": guidance["model_options"][0],
                        "selection_reason": "Scoped independent use.", "capability_subset": [CAPABILITY]}]}})
            return response()
        return tool_reply(request)
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond) as f:
        if delegated:
            settings = f.kernel.configuration.settings_store.load()
            applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
                "caller_idempotency_key": "children", "expected_settings_revision": settings.revision,
                "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}})
            assert applied.error is None
        loan = attachment(f, "unknown", bundle, released)
        try:
            admitted = dispatch(f, payload("unknown", "parent" if delegated else "unknown"), loan)
            root = root_for(f, "unknown")
            assert root.done.wait(20)
            root.future.result(timeout=5)
            assert root.owner.snapshot().open_attempt_count > 0
            assert not f.kernel.release_retired_root_inputs(root)
            assert not f.kernel.coordinator.cancel(root)
            pulled = f.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
                "execution_ref": admitted.execution_ref, "limit": 1})
            original = pulled.reports[0]
            ack = f.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                "caller_idempotency_key": "unknown-ack", "report_ref": original.report_ref, "disposition": "accepted"})
            assert ack.error is None and not released and not loan.released
            assert dispatch(f, payload("unknown", "parent" if delegated else "unknown"), loan).execution_ref == admitted.execution_ref
            assert len(backend.requests) == 1
            backend.allow_result.set()
            with root.changed:
                assert root.changed.wait_for(lambda: root.owner.snapshot().status.value == "retired", timeout=15)
            # Original reconciliation finishes root cleanup before its notifier exits.
            f.kernel.release_retired_root_inputs(root)
            assert loan.released and released == ["unknown"]
            assert len(backend.requests) == 1 and backend.queries
            assert root.report == original
            assert (backend.directory / "result.txt").exists()
        finally:
            backend.allow_result.set()


def test_children_inherit_only_parent_tool_subset_and_cannot_expand_it(tmp_path, monkeypatch):
    permitted, denied = descriptor(), descriptor("tool:caller:other-v1", "caller.other.write")
    first = FileBackend(permitted, tmp_path / "caller-a", "subset")
    second = FileBackend(denied, tmp_path / "caller-b", "forbidden")
    bundles = [bundle_for(item, backend)[0] for item, backend in ((permitted, first), (denied, second))]
    bundle = ManagedNonWebToolBundle(
        descriptors=tuple(sorted((permitted, denied), key=lambda item: item.descriptor_ref)),
        attempt_reservation_profiles=tuple(sorted((b.attempt_reservation_profiles[0] for b in bundles), key=lambda item: item.descriptor_ref)),
        backends={**bundles[0].backends, **bundles[1].backends},
        # These two exact descriptors share one authority ref, so one verifier
        # must cover both backends rather than silently overwriting either.
        backend_identity_authorities={permitted.origin.execution_authority_ref: type("PairAuthority", (), {
            "authority_ref": permitted.origin.execution_authority_ref,
            "verify_backend_identity": lambda self, *, descriptor, backend: (
                (descriptor == permitted and backend is first) or (descriptor == denied and backend is second)),
        })()})
    released, children = [], []
    def respond(request):
        state = task_state(request)
        if state["goal"] == "child":
            child = next(row for row in f.kernel.coordinator.sessions() if row.spec.parent_execution_id is not None)
            children.append((child.spec.envelope.descriptor_refs,
                tuple(item.descriptor_ref for item in child.spec.budget_policy.tool_attempt_profiles)))
            assert denied.descriptor_ref not in {row["descriptor_ref"] for row in state["tools"]}
            return tool_reply(request)
        if not state["history"]:
            guidance = state["child_guidance"]
            return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate only one capability.",
                "child_allocations": [{"candidate_ref": "subset", "objective": "child",
                    "completion_contract": {"summary": "Use the allowed tool", "criteria": ["Use once"]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "Only the caller-granted subset.", "capability_subset": [CAPABILITY]}]}})
        return response()
    with current_kernel_fixture(tmp_path / "kernel", monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        assert f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "subset-settings", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}}).error is None
        loan = attachment(f, "subset", bundle, released)
        dispatch(f, payload("subset", "parent"), loan)
        root = root_for(f, "subset")
        assert root.done.wait(20)
        root.future.result(timeout=5)
        assert root.terminal_disposition.value == "completed", root.summary
        assert children and all(TOOL_REF in envelope and denied.descriptor_ref not in envelope
            and denied.descriptor_ref not in profiles for envelope, profiles in children)
        assert len(first.requests) == 1 and not second.requests
        assert loan.released and released == ["subset"]
