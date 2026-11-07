from __future__ import annotations

from typing import Any, Protocol

from ..contracts import ContextFragment, ContextQuery


class WaitingAgentTaskReader(Protocol):
    """The M06 read-only local waiting-task projection."""

    def list_waiting_tasks(self, *, limit: int = 128) -> tuple[Any, ...]:
        ...


class HostActiveSubagentContextProvider:
    """Compatibility-named provider for local Beichen task waits only.

    The old host callback projection intentionally disappeared.  A local task
    merely means Beichen sent a standard task request and is waiting for its
    feedback; it must never be presented as a real Workbench agent status.
    """

    provider_id = "beichen.local_waiting_agent_tasks"

    def __init__(self, reader: WaitingAgentTaskReader) -> None:
        self._reader = reader

    def query(self, query: ContextQuery) -> list[ContextFragment]:
        try:
            tasks = self._reader.list_waiting_tasks(limit=64)
            lines: list[str] = []
            for task in tasks[:64]:
                name = getattr(task, "task_name", None)
                state = getattr(task, "status", None)
                state = getattr(state, "value", state)
                if (
                    not isinstance(name, str)
                    or not 1 <= len(name) <= 10
                    or state != "waiting"
                ):
                    continue
                lines.append(f"- {name}（等待回复）")
        except Exception:
            return []
        if not lines:
            return []
        return [
            ContextFragment(
                fragment_id=f"active-subagents:{query.run_id}",
                provider_id=self.provider_id,
                category="active_subagents",
                content="\n".join(lines),
                priority=1_900,
                relevance=1.0,
                provenance="beichen:local_agent_task_waiting_projection",
                metadata={"count": len(lines)},
            )
        ]
