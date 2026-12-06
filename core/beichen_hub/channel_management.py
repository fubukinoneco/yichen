"""Private desktop DTOs implemented by the live Beichen channel owner."""

from __future__ import annotations

from threading import Event

from core.llm_core.channel_registry import CHANNEL_OPERATIONS, ChannelRegistry, ChannelRegistryError
from core.llm_core.config_store import ConfigStoreError

from .channel_mutations import ChannelRuntimeActivationError


CHANNEL_MANAGEMENT_OPERATIONS = CHANNEL_OPERATIONS | {
    "beichen.search.channels.snapshot", "beichen.search.channels.apply",
}


class BeichenChannelManagement:
    def __init__(self, application, frontend, mutations, effects_gate) -> None:
        self._application = application
        self._frontend = frontend
        self._mutations = mutations
        self._effects_gate = effects_gate
        self._runtime = application.llm_core_runtime
        self._store = self._runtime.config_store
        self._registry = ChannelRegistry(self._store, ocr_channels=application.ocr_channel_rows)
        self._search = application.search_channels

    def dispatch(self, operation: str, payload: dict, cancelled: Event) -> dict:
        self._require_current(cancelled)
        if operation == "beichen.channels.test":
            return self._frontend.test_registered_model_connection(payload)

        with self._mutations.mutation():
            self._require_current(cancelled)
            if operation == "beichen.channels.apply":
                result = self._apply_model(payload)
            elif operation == "beichen.search.channels.apply":
                result = self._search.apply(payload)
            elif operation == "beichen.channels.snapshot" and not payload:
                return self._registry.snapshot()
            elif operation == "beichen.search.channels.snapshot" and not payload:
                return self._search.snapshot()
            else:
                raise ChannelRegistryError("request_invalid")

        # The persisted catalog is not a successful publication. A lost ACK
        # must not trigger a second write or a claim that the write rolled back.
        try:
            self._mutations.require_publication_confirmed()
        except ConfigStoreError:
            raise ChannelRegistryError("result_unknown") from None
        return result

    def _require_current(self, cancelled: Event) -> None:
        if cancelled.is_set():
            raise ChannelRegistryError("result_unknown")
        self._effects_gate.require_open()

    def _apply_model(self, payload: dict) -> dict:
        before = self._store.load_registered_channels()
        result = self._registry.apply(payload)
        expected = result["catalog"]["snapshot"]["catalog_revision"]
        changed = result["catalog"]["disposition"] == "applied"
        if changed:
            try:
                self._application._reload_llm_core_or_rollback(before, staged_management_revision=expected)
            except ChannelRuntimeActivationError as error:
                if error.restored:
                    # The original CAS is stale after the confirmed rollback.
                    raise ChannelRegistryError("configuration_unavailable") from None
                self._mutations.keep_fenced_for_recovery()
                raise ChannelRegistryError("result_unknown") from None
            except Exception:
                self._mutations.keep_fenced_for_recovery()
                raise ChannelRegistryError("result_unknown") from None

        try:
            active = self._store.load_channels()
            confirmed = (active.catalog_revision == expected
                         and self._runtime.channels_config.channels == active.channels)
        except Exception:
            confirmed = False
        if not confirmed:
            if changed:
                self._mutations.keep_fenced_for_recovery()
            raise ChannelRegistryError("result_unknown")
        if changed and (removed := self._routes(before) - self._routes(active)):
            try:
                self._application._clear_removed_llm_route_references(removed)
            except Exception:
                # Do not acknowledge the retained receipt as complete until
                # the original owner has reconciled the other settings store.
                self._mutations.keep_fenced_for_recovery()
                raise ChannelRegistryError("result_unknown") from None
        return result

    @staticmethod
    def _routes(config) -> set[tuple[str, str]]:
        return {(channel.channel_id, model.model_id) for channel in config.channels for model in channel.models}
