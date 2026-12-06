from __future__ import annotations

from contextlib import nullcontext
from types import SimpleNamespace

import pytest

import core.yichen_llm_workbench.v2.provider_runtime as provider_runtime_module
from core.yichen_llm_workbench.v2.leases import LeaseConflictError


class _FakeClock:
    def __init__(self) -> None:
        self.now = 0.0

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


def _fake_executor(
    monkeypatch: pytest.MonkeyPatch,
    *,
    terminal_at: float | None = None,
    cancelling_at: float | None = None,
    deadline_seconds: float = 120.0,
    cancel_on_timeout: bool = False,
    cancel_terminal: dict[str, str] | None = None,
    fail_checkpoint_at: float | None = None,
    use_real_cancel_after_physical: bool = False,
):
    clock = _FakeClock()
    events: list[tuple[str, float]] = []
    cancel_calls: list[dict[str, object]] = []
    unknown_calls: list[dict[str, object]] = []
    materialized = object()
    unknown = object()

    def checkpoint(_execution_id: str) -> None:
        events.append(("checkpoint", clock.now))
        if fail_checkpoint_at == clock.now:
            raise LeaseConflictError("forced idle-wait checkpoint conflict")

    def poll(_job_id: str, _step_id: str) -> dict[str, str]:
        if terminal_at is not None and clock.now >= terminal_at:
            return {"state": "succeeded"}
        return {"state": "running"}

    def materialize(**_kwargs: object) -> object:
        events.append(("materialize", clock.now))
        return materialized

    def finish_unknown(**kwargs: object) -> object:
        events.append(("unknown", clock.now))
        unknown_calls.append(dict(kwargs))
        return unknown

    def cancel_and_drain(**kwargs: object) -> dict[str, str] | None:
        events.append(("cancel", clock.now))
        cancel_calls.append(dict(kwargs))
        return cancel_terminal

    fake = SimpleNamespace(
        _monotonic=clock.monotonic,
        _policy=SimpleNamespace(
            terminal_wait_seconds=deadline_seconds,
            poll_interval_seconds=1.0,
            cancel_on_timeout=cancel_on_timeout,
        ),
        _sleep=clock.sleep,
        _task_is_cancelling=lambda _execution_id: (
            cancelling_at is not None and clock.now >= cancelling_at
        ),
        _runtime_poll=poll,
        _materialize_terminal=materialize,
        _unknown_terminal=finish_unknown,
        _cancel_and_drain_attempt_transport=cancel_and_drain,
    )
    setattr(
        fake,
        "_WorkbenchRuntimeProviderAtomicExecutor__runtime_operation_scope",
        lambda **_kwargs: nullcontext(),
    )
    if use_real_cancel_after_physical:
        fake._cancel_after_physical = lambda **kwargs: (
            provider_runtime_module.WorkbenchRuntimeProviderAtomicExecutor
            ._cancel_after_physical(fake, **kwargs)
        )

    monkeypatch.setattr(provider_runtime_module, "_main_session_checkpoint", checkpoint)
    identity = SimpleNamespace(execution_id="task:idle-maintenance")
    prepared = SimpleNamespace()
    state = SimpleNamespace(
        claimed=SimpleNamespace(job_id="job:idle-maintenance", job_step_id="step:idle-maintenance"),
        physical_start=object(),
        correction_physical_starts=(),
    )
    request = SimpleNamespace(job_id="job:idle-maintenance", step_id="step:idle-maintenance")
    return (
        fake,
        clock,
        events,
        cancel_calls,
        unknown_calls,
        materialized,
        unknown,
        prepared,
        identity,
        state,
        request,
    )


def _invoke_wait(fake, *, mode: str, prepared, identity, state, request):
    executor = provider_runtime_module.WorkbenchRuntimeProviderAtomicExecutor
    if mode == "normal":
        wait = executor._wait_for_terminal.__wrapped__
        return wait(
            fake,
            prepared=prepared,
            identity=identity,
            state=state,
            job_request=request,
        )
    wait = executor._wait_for_correction_terminal
    return wait(
        fake,
        prepared=prepared,
        identity=identity,
        state=state,
        request=request,
        correction_ordinal=1,
    )


@pytest.mark.parametrize("mode", ["normal", "correction"])
def test_idle_wait_checkpoints_at_cadence_and_before_terminal_materialization(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    (
        fake,
        _clock,
        events,
        _cancel_calls,
        _unknown_calls,
        materialized,
        _unknown,
        prepared,
        identity,
        state,
        request,
    ) = _fake_executor(monkeypatch, terminal_at=61.0)

    result = _invoke_wait(
        fake,
        mode=mode,
        prepared=prepared,
        identity=identity,
        state=state,
        request=request,
    )

    assert result is materialized
    assert [at for event, at in events if event == "checkpoint"] == [0.0, 30.0, 60.0, 61.0]
    assert events[-2:] == [("checkpoint", 61.0), ("materialize", 61.0)]


@pytest.mark.parametrize("mode", ["normal", "correction"])
def test_terminal_checkpoint_conflict_prevents_materialization(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    (
        fake,
        _clock,
        events,
        _cancel_calls,
        _unknown_calls,
        _materialized,
        _unknown,
        prepared,
        identity,
        state,
        request,
    ) = _fake_executor(
        monkeypatch,
        terminal_at=61.0,
        fail_checkpoint_at=61.0,
    )

    with pytest.raises(LeaseConflictError):
        _invoke_wait(
            fake,
            mode=mode,
            prepared=prepared,
            identity=identity,
            state=state,
            request=request,
        )

    assert [at for event, at in events if event == "checkpoint"] == [0.0, 30.0, 60.0, 61.0]
    assert not any(event == "materialize" for event, _at in events)


def test_cancelled_wait_uses_forced_checkpoints_around_cancel_drain(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    (
        fake,
        _clock,
        events,
        cancel_calls,
        _unknown_calls,
        materialized,
        _unknown,
        prepared,
        identity,
        state,
        request,
    ) = _fake_executor(
        monkeypatch,
        cancelling_at=61.0,
        cancel_terminal={"state": "cancelled"},
        use_real_cancel_after_physical=True,
    )

    result = _invoke_wait(
        fake,
        mode="normal",
        prepared=prepared,
        identity=identity,
        state=state,
        request=request,
    )

    assert result is materialized
    assert events[-4:] == [
        ("checkpoint", 61.0),
        ("cancel", 61.0),
        ("checkpoint", 61.0),
        ("materialize", 61.0),
    ]
    assert len(cancel_calls) == 1
    assert cancel_calls[0]["job_id"] == state.claimed.job_id
    assert cancel_calls[0]["step_id"] == state.claimed.job_step_id


@pytest.mark.parametrize("mode", ["normal", "correction"])
def test_idle_wait_timeout_checkpoints_before_timeout_resolution(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    is_normal = mode == "normal"
    (
        fake,
        _clock,
        events,
        cancel_calls,
        unknown_calls,
        materialized,
        unknown,
        prepared,
        identity,
        state,
        request,
    ) = _fake_executor(
        monkeypatch,
        deadline_seconds=121.0,
        cancel_on_timeout=is_normal,
        cancel_terminal={"state": "cancelled"} if is_normal else None,
    )

    result = _invoke_wait(
        fake,
        mode=mode,
        prepared=prepared,
        identity=identity,
        state=state,
        request=request,
    )

    if is_normal:
        assert result is materialized
        cancel_index = next(i for i, (event, _at) in enumerate(events) if event == "cancel")
        assert events[cancel_index - 1] == ("checkpoint", 121.0)
        assert events[cancel_index + 1 : cancel_index + 3] == [
            ("checkpoint", 121.0),
            ("materialize", 121.0),
        ]
        assert len(cancel_calls) == 1
    else:
        assert result is unknown
        assert events[-2:] == [("checkpoint", 121.0), ("unknown", 121.0)]
        assert unknown_calls[0]["source"] == "correction-timeout"
        assert not cancel_calls
