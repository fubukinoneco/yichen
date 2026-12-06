"""The canonical Beichen channel owner's normal-generation write fence."""

from __future__ import annotations

import secrets
import threading
from contextlib import contextmanager

from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.config_store import ConfigStoreError


CHANNEL_AUTHORITY_PARENT = "beichen-native-channel-authority"
CHANNEL_PAUSE_OPERATION = "host.beichen.channels.pause"
CHANNEL_READY_OPERATION = "host.beichen.channels.ready"
_HOST_ACK_SECONDS = 3.0


class ChannelRuntimeActivationError(ValueError):
    """The live runtime did not confirm activation of the staged catalog."""

    def __init__(self, message: str, *, restored: bool) -> None:
        super().__init__(message)
        self.restored = restored


class BeichenChannelMutations:
    """Serializes all canonical model and search writes, including rollback.

    The supervisor fences Workbench before boot/recovery, not through this
    normal-generation path. Its pause ACK means the current Workbench has
    acknowledged the gate or has been isolated. Neither side waits for an
    already admitted provider response.
    """

    def __init__(self, gateway, model_store, search_owner, *, publish_model_catalog=None) -> None:
        self._gateway = gateway
        self._model_store = model_store
        self._search_owner = search_owner
        self._publish_model_catalog = publish_model_catalog
        self._lock = threading.RLock()
        self._depth = 0
        self._paused_id: str | None = None
        self._publication_pending = False
        self._recovery_unconfirmed = False

    @contextmanager
    def mutation(self):
        with self._lock:
            self._depth += 1
            try:
                yield
            finally:
                self._depth -= 1
                if self._depth == 0 and self._paused_id is not None:
                    mutation_id, self._paused_id = self._paused_id, None
                    if not self._recovery_unconfirmed:
                        self._publish_readback(mutation_id)

    def keep_fenced_for_recovery(self) -> None:
        with self._lock:
            if self._paused_id is None:
                raise ConfigStoreError("channel recovery requires an existing fence")
            self._recovery_unconfirmed = True

    def before_write(self) -> None:
        with self._lock:
            if self._depth == 0:
                raise ConfigStoreError("channel write requires the canonical owner")
            if self._recovery_unconfirmed:
                raise ConfigStoreError("channel runtime recovery is unconfirmed")
            if self._paused_id is not None:
                return
            mutation_id = secrets.token_hex(16)
            try:
                ack = self._gateway.request(
                    parent_request_id=CHANNEL_AUTHORITY_PARENT, operation=CHANNEL_PAUSE_OPERATION,
                    payload={"mutation_id": mutation_id}, timeout_seconds=_HOST_ACK_SECONDS,
                )
            except Exception:
                raise ConfigStoreError("channel authority pause not confirmed; no change was written") from None
            if ack != {"mutation_id": mutation_id, "paused": True} or ack["paused"] is not True:
                raise ConfigStoreError("channel authority pause not confirmed; no change was written")
            self._paused_id = mutation_id

    def _readback(self) -> dict:
        return {
            **channel_safety_projection(self._model_store.load_registered_channels()),
            **self._search_owner.safety_projection(self._search_owner.read_configuration()),
        }

    def current_publication(self) -> dict:
        if not self._lock.acquire(blocking=False):
            raise ConfigStoreError("the channel authority is committing a change")
        try:
            if self._depth or self._publication_pending or self._recovery_unconfirmed:
                raise ConfigStoreError("channel authority publication is pending")
            return self._readback()
        finally:
            self._lock.release()

    def require_publication_confirmed(self) -> None:
        with self._lock:
            if self._depth or self._publication_pending or self._recovery_unconfirmed:
                raise ConfigStoreError("channel authority publication is pending")

    def _publish_readback(self, mutation_id: str) -> None:
        self._publication_pending = True
        try:
            if self._publish_model_catalog is not None:
                self._publish_model_catalog()
            ack = self._gateway.request(
                parent_request_id=CHANNEL_AUTHORITY_PARENT, operation=CHANNEL_READY_OPERATION,
                payload={"mutation_id": mutation_id, **self._readback()}, timeout_seconds=_HOST_ACK_SECONDS,
            )
            if ack == {"mutation_id": mutation_id, "accepted": True} and ack["accepted"] is True:
                self._publication_pending = False
        except Exception:
            # The write may already be durable. Never report that it was
            # rolled back or automatically replay it; the host stays fenced.
            return
