"""Current Xingshi cognition and active-notebook runtime."""

from .config import (
    XingshiConfig,
    XingshiConfigError,
    XingshiConfigStore,
)
from .capabilities import XingshiCapabilityProvider
from .context_provider import (
    CognitionHostBridge,
    FormalMemoryContextProvider,
    HostFormalMemoryContextProvider,
    HostNotebookActiveStatusProvider,
    HostCognitionContextProvider,
    SQLiteNotebookV3ContextProvider,
)
from .design_store import XingshiDesignWorkspace
from .execution import (
    BeichenNodeCapabilityExecutionAdapter,
    XingshiNodeExecutionRequest,
    XingshiNodeExecutionResult,
    XingshiNodeExecutionService,
)
from .notebook_capabilities import NotebookV3CapabilityProvider
from .notebook_v3 import ActiveStatusSnapshot
from .thread_ledger_adapter import NotebookThreadLedgerAdapter
from .prompt_snapshot_repository import SQLitePromptSnapshotRepository
from .recorder import XingshiRecorder
from .service import XingshiGraphService
from .trace_repository import SQLiteTraceRepository
from .formal_analysis import (
    XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
    XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS,
    XINGSHI_FORMAL_RUNTIME_BINDING_ID,
    XINGSHI_FORMAL_RUNTIME_NODE_IDS,
)
from .formal_task_capabilities import XingshiFormalTaskCapabilityProvider

__all__ = [
    "CognitionHostBridge",
    "FormalMemoryContextProvider",
    "HostFormalMemoryContextProvider",
    "HostNotebookActiveStatusProvider",
    "ActiveStatusSnapshot",
    "HostCognitionContextProvider",
    "SQLiteNotebookV3ContextProvider",
    "NotebookV3CapabilityProvider",
    "NotebookThreadLedgerAdapter",
    "SQLitePromptSnapshotRepository",
    "SQLiteTraceRepository",
    "XingshiCapabilityProvider",
    "XingshiFormalTaskCapabilityProvider",
    "XingshiConfig",
    "XingshiConfigError",
    "XingshiConfigStore",
    "XingshiDesignWorkspace",
    "BeichenNodeCapabilityExecutionAdapter",
    "XingshiNodeExecutionRequest",
    "XingshiNodeExecutionResult",
    "XingshiNodeExecutionService",
    "XingshiGraphService",
    "XingshiRecorder",
    "XINGSHI_FORMAL_DEFAULT_DESIGN_ID",
    "XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS",
    "XINGSHI_FORMAL_RUNTIME_BINDING_ID",
    "XINGSHI_FORMAL_RUNTIME_NODE_IDS",
]
