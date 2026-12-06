"""Native Beichen error adapter for the shared search registration."""

import os

from core.llm_core.search_channels import BeichenSearchChannels as _SharedSearchChannels
from core.web_search import search_web

from .errors import HubRuntimeError


class BeichenSearchChannels(_SharedSearchChannels):
    def __init__(self, path, *, channel_permit_root=None):
        super().__init__(path, error_type=HubRuntimeError,
                         search_provider=lambda *args, **kwargs: search_web(*args, **kwargs),
                         channel_permit_root=channel_permit_root)
