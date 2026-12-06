from .base import ProviderAdapter, ProviderError, ProviderEvent, ProviderResult


def __getattr__(name):
    if name != "ProviderRegistry":
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    from .registry import ProviderRegistry

    globals()[name] = ProviderRegistry
    return ProviderRegistry

__all__ = [
    "ProviderAdapter",
    "ProviderError",
    "ProviderEvent",
    "ProviderRegistry",
    "ProviderResult",
]

