from __future__ import annotations

from dataclasses import dataclass

from .dispatcher import ProtocolNodeDispatchRequest, ProtocolNodeDispatchResult, ProtocolNodeOwnerPort


@dataclass(frozen=True, slots=True)
class ManagedScriptSelector:
    managed: ProtocolNodeOwnerPort
    published: ProtocolNodeOwnerPort

    def dispatch(self, request: ProtocolNodeDispatchRequest) -> ProtocolNodeDispatchResult:
        # A declared dynamic binding never falls back to static manifest trust.
        port = self.managed if "owner_binding" in request.node.metadata else self.published
        return port.dispatch(request)
