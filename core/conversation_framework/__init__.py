"""Host-owned projects, persistent conversations, and interactive permissions."""

from .contracts import ApprovalReview, ConversationScope, DirectoryGrant, FrameworkActor, FrameworkError, ToolCapability
from .owner import ConversationFramework
from .wire import FRAMEWORK_OPERATIONS

__all__ = [
    "ApprovalReview", "ConversationFramework", "ConversationScope", "DirectoryGrant", "FRAMEWORK_OPERATIONS",
    "FrameworkActor", "FrameworkError", "ToolCapability",
]
