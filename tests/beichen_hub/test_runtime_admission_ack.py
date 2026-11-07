from __future__ import annotations

import pytest

from core.beichen_hub.run_repository import (
    AdmissionAckClassification,
    AdmissionAckConfirmation,
    AdmissionAckKey,
    AdmissionAckPage,
)
from core.beichen_hub.runtime import BeichenHubRuntime
from core.beichen_hub.runtime_config import HubRuntimeConfig


class AckRepositoryPort:
    """Explicit port double; persistence is covered by the SQLite owner tests."""

    def __init__(self):
        self.calls = []
        self.classification = AdmissionAckClassification(2, True)
        self.page = AdmissionAckPage((), "next")
        self.confirmed = ("original-run",)

    def configure_admission_acknowledgements(self, resolver):
        self.calls.append(("configure", resolver))

    def classify_legacy_admission_acknowledgements(self, *, limit):
        self.calls.append(("classify", limit))
        return self.classification

    def list_pending_admission_acknowledgements(self, *, scope_key, limit, cursor):
        self.calls.append(("pending", scope_key, limit, cursor))
        return self.page

    def confirm_admission_acknowledgements(self, *, scope_key, confirmations):
        self.calls.append(("confirm", scope_key, confirmations))
        return self.confirmed


def runtime(repository=None):
    hub = BeichenHubRuntime(
        processor=object(), config=HubRuntimeConfig(), repository=repository,
    )

    def unexpected_expiry():
        raise AssertionError("input ACK reconciliation must not mutate run lifecycle")

    hub._expire_waiting_interactions_if_running = unexpected_expiry
    return hub


def test_runtime_ack_port_preserves_frozen_arguments_and_owner_outcomes():
    repository = AckRepositoryPort()
    hub = runtime(repository)
    resolver = lambda event: None
    scope = "a" * 64
    confirmation = AdmissionAckConfirmation(
        "original-run", AdmissionAckKey(scope, "original-event", "b" * 64),
    )
    hub.configure_admission_acknowledgements(resolver)
    assert hub.classify_legacy_admission_acknowledgements(limit=7) is repository.classification
    assert hub.list_pending_admission_acknowledgements(
        scope_key=scope, limit=3, cursor="original-cursor",
    ) is repository.page
    assert hub.confirm_admission_acknowledgements(
        scope_key=scope, confirmations=(confirmation,),
    ) is repository.confirmed
    assert repository.calls == [
        ("configure", resolver), ("classify", 7),
        ("pending", scope, 3, "original-cursor"),
        ("confirm", scope, (confirmation,)),
    ]


@pytest.mark.parametrize("operation", ["configure", "classify", "pending", "confirm"])
def test_runtime_ack_missing_durable_owner_is_not_an_empty_success(operation):
    hub = runtime()
    with pytest.raises(RuntimeError, match="acknowledgement repository unavailable"):
        if operation == "configure":
            hub.configure_admission_acknowledgements(lambda event: None)
        elif operation == "classify":
            hub.classify_legacy_admission_acknowledgements()
        elif operation == "pending":
            hub.list_pending_admission_acknowledgements(scope_key="a" * 64)
        else:
            hub.confirm_admission_acknowledgements(scope_key="a" * 64, confirmations=())


def test_runtime_ack_owner_failure_propagates_without_recording_confirmation():
    repository = AckRepositoryPort()
    hub = runtime(repository)

    def unavailable(**kwargs):
        raise RuntimeError("admission_ack.legacy_unclassified")

    repository.list_pending_admission_acknowledgements = unavailable
    with pytest.raises(RuntimeError, match="legacy_unclassified"):
        hub.list_pending_admission_acknowledgements(scope_key="a" * 64)
    assert repository.calls == []
