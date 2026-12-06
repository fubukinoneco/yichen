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


def test_shared_readiness_proof_requires_an_open_gate_and_is_revoked_on_cancel() -> None:
    gate = BootstrapEffectsGate(7)
    with pytest.raises(BootstrapEffectsGateError):
        gate.publish_shared_services_ready()

    gate.grant(RECEIPT)
    assert not gate.snapshot().shared_services_ready
    gate.publish_shared_services_ready()
    ready = gate.snapshot()
    assert (ready.state, ready.worker_generation, ready.shared_services_ready) == ("open", 7, True)

    gate.cancel()
    with pytest.raises(BootstrapEffectsGateError):
        gate.publish_shared_services_ready()
    revoked = gate.snapshot()
    assert (revoked.state, revoked.worker_generation, revoked.shared_services_ready) == ("cancelled", 7, False)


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
