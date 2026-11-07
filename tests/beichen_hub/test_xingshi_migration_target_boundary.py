from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import canonical_json_hash
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.native_target import NativeMigrationTarget, TARGET_CHECK_OPERATION


# Synthetic transport checks prove the passive port contract, not native/core authority.
_ACTIONS = (
    ("receipt", {"candidate_sha256": "a" * 64}),
    ("read_page", {"cursor": 0}),
    ("read_fragment", {"entry_id": "synthetic", "sequence": 1, "content_hash": "a" * 64,
        "payload_sha256": "b" * 64, "payload_version": "experience.envelope.canonical_json.v1", "offset": 0, "max_bytes": 262144}),
    ("persona_readback", {"command": {}, "owner_receipt_sha256": "a" * 64, "target_static_sha256": "b" * 64}),
    ("discard_preparation", {}),
    ("begin", {"package_id": "b" * 64, "workspace_id": "synthetic-target",
               "prepared_at_unix_ms": 1, "maximum_bytes": 4096,
               "material_sha256": "a" * 64, "material_kind": "m01_journal_sqlite"}),
    ("chunk", {"offset": 0, "content_hex": "00"}),
    ("finish", {}),
    ("finish_persona", {}),
    ("bindings", {"offset": 0}),
    ("append", {"offset": 0, "end": 1, "complete": True, "candidate_sha256": "a" * 64}),
    ("release", {}),
)


def _payload(action, arguments):
    return {"action": action, "arguments": arguments,
            "proof": {"operation_id": "c" * 64, "run_id": "synthetic-bound-run",
                      "captured_scope_sha256": "d" * 64,
                      "request_sha256": canonical_json_hash({"action": action, "arguments": arguments})}}


class _RejectingNativeCallback:
    def __init__(self, expected):
        self.expected = expected
        self.calls = 0

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == "synthetic-exact-trusted-parent"
        assert operation == TARGET_CHECK_OPERATION
        assert payload == self.expected
        assert timeout_seconds == 1.0
        self.calls += 1
        return {"allowed": False}


class _UnreachableJournal:
    def __getattr__(self, name):
        raise AssertionError("a rejected native callback must precede every journal action")


@pytest.mark.parametrize("action,arguments", _ACTIONS)
def test_historical_reads_recheck_scope_and_retired_writes_never_reach_an_owner(action, arguments):
    payload = _payload(action, arguments)
    gateway = _RejectingNativeCallback(payload["proof"])
    port = NativeMigrationTarget()
    historical = action in {"receipt", "read_page", "read_fragment", "persona_readback", "discard_preparation"}
    code = "xingshi.migration.scope_changed" if historical else "xingshi.migration.automatic_import_retired"
    with pytest.raises(SidecarHostGatewayError, match=code):
        port.handle(application=SimpleNamespace(experience_journal=_UnreachableJournal()), gateway=gateway,
                    request_id="synthetic-exact-trusted-parent", payload=payload)
    assert gateway.calls == (1 if historical else 0)
    assert not hasattr(port, "_buffers") and not hasattr(port, "_prepared")


@pytest.mark.parametrize("action,arguments", _ACTIONS)
def test_changed_private_target_action_or_arguments_cannot_reuse_original_proof(action, arguments):
    payload = _payload(action, arguments)
    payload["arguments"] = {**arguments, "forged_extra": True}
    gateway = _RejectingNativeCallback(payload["proof"])
    port = NativeMigrationTarget()
    with pytest.raises(ValueError, match="changed native target request"):
        port.handle(application=SimpleNamespace(experience_journal=_UnreachableJournal()), gateway=gateway,
                    request_id="synthetic-exact-trusted-parent", payload=payload)
    assert gateway.calls == 0
    assert not hasattr(port, "_buffers") and not hasattr(port, "_prepared")


@pytest.mark.parametrize("field", ("payload", "proof"))
def test_private_target_envelopes_do_not_accept_extra_authority_fields(field):
    payload = _payload("receipt", {"candidate_sha256": "a" * 64})
    (payload if field == "payload" else payload["proof"])["core_admin"] = True
    gateway = _RejectingNativeCallback(payload["proof"])
    with pytest.raises(ValueError, match="invalid native target"):
        NativeMigrationTarget().handle(application=SimpleNamespace(experience_journal=_UnreachableJournal()),
                                      gateway=gateway, request_id="synthetic-exact-trusted-parent", payload=payload)
    assert gateway.calls == 0
