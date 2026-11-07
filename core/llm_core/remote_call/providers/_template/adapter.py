from __future__ import annotations

from ....contracts import ErrorInfo
from ...base import ProviderAdapter, ProviderError


class NewProviderAdapter(ProviderAdapter):
    provider_id = "new_provider"

    def execute(self, request, progress=None):
        raise ProviderError(
            ErrorInfo(
                code="MSG-002",
                module="MSG",
                message="implement the provider operation in this adapter",
            )
        )

    def reconnect(self) -> None:
        return None

    def close(self) -> None:
        return None
