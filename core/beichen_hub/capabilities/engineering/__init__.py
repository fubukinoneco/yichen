"""Controlled project and workspace engineering capabilities."""

from .config import (
    EngineeringConfig,
    EngineeringConfigStore,
    default_project_root,
)
from .provider import EngineeringCapabilityProvider
from .scope import (
    EngineeringScopeResolver,
    ResolvedEngineeringPath,
)

__all__ = [
    "EngineeringCapabilityProvider",
    "EngineeringConfig",
    "EngineeringConfigStore",
    "EngineeringScopeResolver",
    "ResolvedEngineeringPath",
    "default_project_root",
]
