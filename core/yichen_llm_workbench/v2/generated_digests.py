"""Compatibility exports for runtime-owned digest creation."""

from core.shared.generated_digests import _DigestCreation, create_with_digests, set_or_check_digest

__all__ = ["create_with_digests", "set_or_check_digest"]
