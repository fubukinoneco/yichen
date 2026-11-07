from __future__ import annotations

from ..contracts import LLMRequest
from ..remote_call.base import ProviderAdapter, ProviderResult
from .speech import LocalSpeechAdapter


class LocalPlaceholderAdapter(ProviderAdapter):
    """Compatibility channel ID backed only by the managed speech runtime."""

    provider_id = "local"

    def __init__(self, channel, runtime, artifacts) -> None:
        super().__init__(channel, runtime, artifacts)
        self.speech = LocalSpeechAdapter(channel, runtime, artifacts)

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        return self.speech.execute(request, progress, resume_state)

    def reconnect(self) -> None:
        self.speech.reconnect()

    def close(self) -> None:
        self.speech.close()

    def health(self) -> dict:
        health = self.speech.health()
        health["provider_id"] = self.provider_id
        return health
