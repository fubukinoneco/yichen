"""Automation and maintenance adapters for core components."""

from .registry import (
    AutomationExecutionMode,
    AutomationFailureTracker,
    AutomationRegistry,
    AutomationTaskRegistration,
)

__all__ = [
    "AutomationExecutionMode",
    "AutomationFailureTracker",
    "AutomationRegistry",
    "AutomationTaskRegistration",
]
