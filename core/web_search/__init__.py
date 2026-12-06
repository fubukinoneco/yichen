"""Shared, provider-only web search used by independently owned callers."""

from .providers import (
    DEEPSEEK_SEARCH_ENDPOINT,
    SO360_SEARCH_ENDPOINT,
    ProviderSearchResult,
    SearchProviderError,
    normalize_search_results,
    search_web,
)

__all__ = [
    "DEEPSEEK_SEARCH_ENDPOINT",
    "SO360_SEARCH_ENDPOINT",
    "ProviderSearchResult",
    "SearchProviderError",
    "normalize_search_results",
    "search_web",
]
