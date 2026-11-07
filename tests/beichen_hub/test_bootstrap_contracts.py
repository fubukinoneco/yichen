from __future__ import annotations

import pytest

from core.beichen_hub.bootstrap_contracts import (
    BootstrapEffectsGate,
    BootstrapEffectsGateError,
    BootstrapProgressSink,
)


RECEIPT = "a" * 64


def test_effects_gate_binds_one_idempotent_receipt_and_can_be_cancelled() -> None:
    gate = BootstrapEffectsGate(7)

    gate.require_closed()
    gate.grant(RECEIPT)
    gate.grant(RECEIPT)

    assert gate.wait_until_open_or_cancelled(timeout=0) == "open"
    assert gate.snapshot().receipt_sha256 == RECEIPT
    with pytest.raises(BootstrapEffectsGateError):
        gate.grant("b" * 64)

    gate.cancel()
    gate.cancel()
    assert gate.wait_until_open_or_cancelled(timeout=0) == "cancelled"
    with pytest.raises(BootstrapEffectsGateError):
        gate.require_open()


def test_progress_snapshot_is_memory_only_and_advances_only_on_causal_update() -> None:
    monotonic_value = [10.0]
    wall_value = [20.0]
    progress = BootstrapProgressSink(
        monotonic=lambda: monotonic_value[0],
        wall_time=lambda: wall_value[0],
    )

    initial = progress.snapshot()
    assert initial.sequence == 0
    assert progress.snapshot().sequence == 0

    monotonic_value[0] = 14.0
    wall_value[0] = 24.0
    current = progress.advance(
        "bootstrap.runtime_prepare",
        component="SidecarApplicationRuntime",
        detail={"completed_units": 1, "total_units": 2},
    )

    assert current.sequence == 1
    assert current.last_causal_progress_at_unix_ms == 24_000
    monotonic_value[0] = 19.0
    assert progress.seconds_since_last_progress() == 5.0
    assert progress.snapshot().sequence == 1
