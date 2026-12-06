"""Local waiting-task prompt projection for delegated work.

Workbench V2 submission and delivery live in ``capabilities.yichen_gateway``
and ``agent_tasks``. Beichen intentionally has no Workbench lifecycle mirror,
run/job poller, or callback ledger.
"""

from .context_provider import HostActiveSubagentContextProvider

__all__ = ["HostActiveSubagentContextProvider"]
