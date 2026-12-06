"""Compatibility exports for shared native-process utilities."""

from core.shared.local_llm.windows_process import (
    ProcessMemory,
    WindowsKillOnCloseJob,
    available_physical_memory,
    process_exists,
    process_memory,
)

__all__ = [
    "ProcessMemory",
    "WindowsKillOnCloseJob",
    "available_physical_memory",
    "process_exists",
    "process_memory",
]
