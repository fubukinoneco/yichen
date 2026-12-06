"""Transparent prompt assembly and work-mode state for Beichen Hub."""

from .config import PromptConfigError, PromptConfigStore, PromptingConfig
from .content_adapter import (
    AttachmentMaterializer,
    CurrentContentAdapter,
    DefaultAttachmentMaterializer,
)
from .context import (
    CompositeContextProvider,
    ContextProvider,
    ContextRetriever,
    EmptyContextProvider,
)
from .inspection import PromptCommandParser, PromptInspectionService
from .manager import PromptManager, work_mode_scope_key
from .persona_store import JsonPersonaStateStore, PersonaStateStore
from .snapshot_store import (
    InMemoryPromptSnapshotRepository,
    PromptSnapshotRepository,
)

__all__ = [
    "AttachmentMaterializer",
    "CompositeContextProvider",
    "ContextProvider",
    "ContextRetriever",
    "CurrentContentAdapter",
    "DefaultAttachmentMaterializer",
    "EmptyContextProvider",
    "InMemoryPromptSnapshotRepository",
    "JsonPersonaStateStore",
    "PersonaStateStore",
    "PromptCommandParser",
    "PromptConfigError",
    "PromptConfigStore",
    "PromptInspectionService",
    "PromptManager",
    "PromptSnapshotRepository",
    "PromptingConfig",
    "work_mode_scope_key",
]
