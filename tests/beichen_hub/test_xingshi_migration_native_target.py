"""Retired automatic-import ingress; original owner/codec tests live separately."""
from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.native_target import NativeMigrationTarget, TARGET_CHECK_OPERATION
from .test_xingshi_migration_target_boundary import _payload


class NativeChecks:
    def __init__(self):
        self.calls = []
    def request(self, **kwargs):
        self.calls.append(kwargs)
        assert kwargs["operation"] == TARGET_CHECK_OPERATION
        return {"allowed": True}


@pytest.mark.parametrize("action", ("begin", "chunk", "finish", "finish_persona", "bindings", "append", "release"))
def test_automatic_target_writes_are_explicitly_retired_before_owner_or_gateway(action):
    port, gateway = NativeMigrationTarget(), NativeChecks()
    with pytest.raises(SidecarHostGatewayError, match="automatic_import_retired"):
        port.handle(application=object(), gateway=gateway, request_id="native-parent", payload=_payload(action, {}))
    assert gateway.calls == []
    assert not hasattr(port, "_buffers") and not hasattr(port, "_prepared")


def test_historical_receipt_remains_readable_after_cold_restart_without_reapply():
    calls = []
    receipt = {"operation_id": "c" * 64, "candidate_sha256": "a" * 64, "actual_owner_receipt": True}
    def read_receipt(**kwargs):
        calls.append(kwargs)
        return receipt
    application = SimpleNamespace(experience_journal=SimpleNamespace(migration_receipt=read_receipt))
    for _ in range(2):
        result = NativeMigrationTarget().handle(application=application, gateway=NativeChecks(), request_id="native-parent",
            payload=_payload("receipt", {"candidate_sha256": "a" * 64}))
        assert result == {"receipt": receipt}
    assert len(calls) == 2


def test_historical_persona_receipt_is_read_only_and_rechecks_native_scope():
    owner = SimpleNamespace(read_migration_static_receipt=lambda **kwargs: {"original_persona_receipt": True})
    gateway = NativeChecks()
    result = NativeMigrationTarget().handle(application=SimpleNamespace(experience_journal=object()), gateway=gateway,
        request_id="native-parent", payload=_payload("persona_readback", {"candidate_sha256": "a" * 64}), persona_owner=owner)
    assert result == {"original_persona_receipt": True}
    assert len(gateway.calls) == 2


def test_safe_retired_cleanup_does_not_resume_a_candidate_or_claim_completed():
    result = NativeMigrationTarget().handle(application=SimpleNamespace(experience_journal=object()), gateway=NativeChecks(),
        request_id="native-parent", payload=_payload("discard_preparation", {}))
    assert result == {"discarded_preparation": True, "automatic_import_retired": True}
    assert "completed" not in result
