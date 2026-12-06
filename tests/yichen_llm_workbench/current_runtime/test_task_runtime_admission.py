"""Admission failures retain the original key/ref without dispatching again."""
from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import business_journal as journal_module
from core.yichen_llm_workbench.v2 import standard_port_contracts as p
from core.yichen_llm_workbench.v2.business_journal import BusinessJournal
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.task_runtime_admission import root_admission_identity
from core.yichen_llm_workbench.v2.task_runtime_coordinator import CurrentTaskCoordinator, CurrentTaskSpec
from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry
from tests.yichen_llm_workbench.v2.test_standard_port_runtime import _origin
from tests.yichen_llm_workbench.v2.test_standard_port_contracts import _submit_payload


NOW = datetime(2026, 10, 8, tzinfo=timezone.utc)


class Workers:
    def __init__(self, failure=None):
        self.submitted, self.failure = [], failure

    def submit(self, callback, session):
        if self.failure == "before":
            raise RuntimeError("submit failed before acceptance")
        self.submitted.append(session)
        if self.failure == "after":
            raise RuntimeError("submit returned no receipt after acceptance")
        return SimpleNamespace()

    def shutdown(self, **options):
        pass


def setup(journal, monkeypatch, *, worker_failure=None, caller=None):
    caller = caller or p.StandardTaskCallerGrant(origin=_origin("test"), allowed_task_port_refs=("port:test",))
    builds, discards, binds = [], [], []

    def spec_factory(grant, request, execution_id):
        builds.append(execution_id)
        return CurrentTaskSpec(execution_id=execution_id, root_execution_id=execution_id,
            parent_execution_id=None, caller=grant, request=request,
            display=p.StandardTaskDisplaySnapshot(display_locale=DisplayLanguage.EN,
                display_name="Orion", display_title="Admission fixture"),
            state=(), route={}, parameters={}, budget_policy=(), envelope=(),
            agent_owner=(), context_limit_tokens=1)

    monkeypatch.setattr("core.yichen_llm_workbench.v2.task_runtime_coordinator.RuntimeBudgetState.initial",
        lambda policy: ())
    coordinator = CurrentTaskCoordinator(kernel=SimpleNamespace(discard_unadmitted_task_spec=discards.append),
        registry=RuntimeTaskRegistry(), provider=None,
        tools=SimpleNamespace(bind_task=lambda **values: binds.append(values)), journal=journal,
        spec_factory=spec_factory, child_spec_factory=None, clock=lambda: NOW)
    coordinator._main_workers.shutdown(wait=True)
    coordinator._child_workers.shutdown(wait=True)
    coordinator._main_workers = Workers(worker_failure)
    coordinator._child_workers = Workers()
    port = CurrentTaskPortService(coordinator=coordinator, authenticate_origin=lambda origin: origin)
    return SimpleNamespace(caller=caller, coordinator=coordinator, port=port,
        builds=builds, discards=discards, binds=binds)


def status(fixture, key="test-key"):
    return fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.admission-status",
        "task_port_ref": "port:test", "caller_idempotency_key": key}, caller=fixture.caller)


def request(key="test-key"):
    return {**_submit_payload(), "caller_idempotency_key": key}


@pytest.mark.parametrize("failure", ["before-write", "zero-write", "partial-write", "after-write", "fsync", "after-append"])
def test_journal_failure_is_same_key_unavailable_and_restart_never_redispatches(tmp_path, monkeypatch, failure):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        real_write = journal_module.os.write
        real_append = journal_module.RootJournalWriter.append
        writes = []

        def fail_write(fd, data):
            if failure == "before-write":
                raise OSError("injected pre-write")
            if failure == "zero-write":
                return 0
            if failure == "partial-write":
                if not writes:
                    writes.append(True)
                    return real_write(fd, data[:19])
                raise OSError("injected after partial write")
            real_write(fd, data)
            raise OSError("injected after full write")

        def fail_fsync(fd):
            raise OSError("injected fsync")

        def fail_append(writer, **values):
            real_append(writer, **values)
            raise RuntimeError("injected after durable append")

        with monkeypatch.context() as faults:
            if failure in {"before-write", "zero-write", "partial-write", "after-write"}:
                faults.setattr(journal_module.os, "write", fail_write)
            elif failure == "fsync":
                faults.setattr(journal_module.os, "fsync", fail_fsync)
            else:
                faults.setattr(journal_module.RootJournalWriter, "append", fail_append)
            with pytest.raises(p.StandardPortProtocolError) as caught:
                fixture.port.dispatch(request(), caller=fixture.caller)
            assert caught.value.error.code == "task_admission_unavailable"
        original = status(fixture)
        assert original.state == "unavailable" and original.worker_submitted is False
        assert original.dispatch_phase == "not_attempted"
        assert fixture.coordinator.registry.snapshots() == ()
        assert fixture.coordinator.sessions() == ()
        assert fixture.binds == [] and fixture.coordinator._main_workers.submitted == []
        assert fixture.discards == fixture.builds
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        assert status(fixture).execution_ref == original.execution_ref
        assert len(fixture.builds) == 1
        with pytest.raises(p.StandardPortProtocolError) as conflict:
            fixture.port.dispatch({**request(), "goal": "Changed payload"}, caller=fixture.caller)
        assert conflict.value.error.code == "task_idempotency_conflict"
        assert fixture.port.dispatch(request("different-key"), caller=fixture.caller).admitted
        assert len(fixture.coordinator._main_workers.submitted) == 1
        # No failed admission became a fake terminal task on shutdown.
        fixture.coordinator.stop()

    with BusinessJournal(tmp_path / "journal") as restarted:
        fixture = setup(restarted, monkeypatch)
        observed = status(fixture)
        assert observed.execution_ref == original.execution_ref
        assert observed.state in {"unknown", "historical"}
        assert observed.dispatch_phase == "unknown"
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        assert fixture.builds == [] and fixture.binds == []
        assert fixture.coordinator.registry.snapshots() == ()
        assert fixture.coordinator._main_workers.submitted == []


@pytest.mark.parametrize("failure", ["before", "after"])
def test_submit_uncertainty_retains_ref_and_does_not_requeue(tmp_path, monkeypatch, failure):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch, worker_failure=failure)
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        first = status(fixture)
        assert first.worker_submitted is None
        assert first.dispatch_phase == "attempted"
        for _ in range(2):
            with pytest.raises(p.StandardPortProtocolError):
                fixture.port.dispatch(request(), caller=fixture.caller)
        assert len(fixture.builds) == 1
        assert len(fixture.coordinator._main_workers.submitted) == (1 if failure == "after" else 0)
    with BusinessJournal(tmp_path / "journal") as restarted:
        fixture = setup(restarted, monkeypatch)
        assert status(fixture).execution_ref == first.execution_ref
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        assert fixture.coordinator._main_workers.submitted == []


def test_scope_authentication_precedes_same_key_status_or_replay_and_request_sha_is_unchanged(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        payload = request()
        expected_sha = canonical_sha256(p.StandardTaskSubmitRequest.model_validate(payload, strict=False))
        first = fixture.port.dispatch(payload, caller=fixture.caller)
        assert first.execution_ref == fixture.port.dispatch(payload, caller=fixture.caller).execution_ref
        session = fixture.coordinator.sessions()[0]
        assert len(session.execution_id) == len("task-") + 64
        assert session.submission_sha256 == expected_sha
        assert session.execution_id == root_admission_identity(fixture.caller,
            task_port_ref="port:test", caller_idempotency_key="test-key")
        fixture.port.authenticate_origin = lambda origin: None
        for payload in [request(), {"schema_version": "2.0", "operation": "llm.task.admission-status",
            "task_port_ref": "port:test", "caller_idempotency_key": "test-key"}]:
            with pytest.raises(p.StandardPortAuthorizationError):
                fixture.port.dispatch(payload, caller=fixture.caller)
        assert len(fixture.coordinator._main_workers.submitted) == 1


@pytest.mark.parametrize("failure", ["registry-before", "registry-after", "publish", "tools"])
def test_after_append_owner_setup_failure_preserves_same_key_without_dispatch(tmp_path, monkeypatch, failure):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        real_admit = fixture.coordinator.registry.admit

        def fail_registry(**values):
            if failure == "registry-after":
                real_admit(**values)
            raise RuntimeError("injected registry failure")

        def fail_setup(*args, **values):
            raise RuntimeError("injected owner setup failure")

        with monkeypatch.context() as faults:
            if failure.startswith("registry"):
                faults.setattr(fixture.coordinator.registry, "admit", fail_registry)
            elif failure == "publish":
                faults.setattr("core.yichen_llm_workbench.v2.task_runtime_state.RuntimeTaskOwner.publish", fail_setup)
            else:
                faults.setattr(fixture.coordinator.tools, "bind_task", fail_setup)
            with pytest.raises(p.StandardPortProtocolError):
                fixture.port.dispatch(request(), caller=fixture.caller)
        first = status(fixture)
        assert first.state == "unavailable" and first.dispatch_phase == "not_attempted"
        assert first.worker_submitted is False and fixture.coordinator._main_workers.submitted == []
        assert len(journal.read(fixture.builds[0], limit=1, scan_limit=1).events) == 1
        assert len(fixture.discards) == (1 if failure == "registry-before" else 0)
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        assert status(fixture).execution_ref == first.execution_ref and len(fixture.builds) == 1
        assert fixture.port.dispatch(request("independent"), caller=fixture.caller).admitted
        assert len(fixture.coordinator._main_workers.submitted) == 1
        fixture.coordinator.stop()
    with BusinessJournal(tmp_path / "journal") as restarted:
        fixture = setup(restarted, monkeypatch)
        assert status(fixture).execution_ref == first.execution_ref
        with pytest.raises(p.StandardPortProtocolError):
            fixture.port.dispatch(request(), caller=fixture.caller)
        assert fixture.builds == [] and fixture.coordinator._main_workers.submitted == []


def test_shutdown_never_writes_to_poisoned_root_and_continues_other_roots(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        fixture.port.dispatch(request(), caller=fixture.caller)
        fixture.port.dispatch(request("independent"), caller=fixture.caller)
        first, other = fixture.coordinator.sessions()
        with monkeypatch.context() as faults:
            faults.setattr(journal_module.os, "write", lambda *args: 0)
            with pytest.raises(journal_module.JournalWriteUncertain):
                fixture.coordinator.cancel(first, "injected uncertain cancellation")
        assert not fixture.coordinator._writers[first.execution_id].can_append
        fixture.coordinator.stop()
        assert first.release_error == "task_journal_unavailable"
        assert first.lifecycle.value == "queued" and not first.done.is_set()
        assert first.owner.snapshot().cancel_ref is None
        assert other.lifecycle.value == "cancelling"
        assert other.owner.snapshot().cancel_ref is not None


def test_shutdown_handles_writer_becoming_uncertain_after_precheck(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        fixture.port.dispatch(request(), caller=fixture.caller)
        fixture.port.dispatch(request("independent"), caller=fixture.caller)
        first, other = fixture.coordinator.sessions()
        real_write = journal_module.os.write
        writes = []

        def fail_first_write(fd, data):
            writes.append(fd)
            return 0 if len(writes) == 1 else real_write(fd, data)

        with monkeypatch.context() as faults:
            faults.setattr(journal_module.os, "write", fail_first_write)
            fixture.coordinator.stop()
        assert first.release_error == "task_journal_unavailable"
        assert first.owner.snapshot().cancel_ref is None and not first.done.is_set()
        assert other.lifecycle.value == "cancelling"
