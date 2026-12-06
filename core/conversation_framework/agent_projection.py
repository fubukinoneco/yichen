"""Read-only agent state from the current graph and exact durable turn evidence."""

from dataclasses import dataclass

from core.yichen_llm_workbench.v2.conversations.agents import ACTIVE, AgentRecord, AgentState
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, TerminalTurn

from .storage import STORAGE_FAILURES


@dataclass(frozen=True, slots=True)
class AgentHistorySource:
    record: AgentRecord
    history_id: str
    root_uid: str
    session_owner_epoch: int


def read_agent_outcomes(history: ConversationHistory, sources: tuple[AgentHistorySource, ...], *,
                        reply_uid: str | None = None, reply_bytes: int = 0) -> dict:
    """Read only the selected, previously authorized sources, outside the framework lock."""
    observed = {}
    for source in sources:
        record = source.record
        try:
            terminal = history.latest_terminal_turn(source.history_id, record.last_turn_id,
                reply_bytes=reply_bytes if record.uid == reply_uid else 0)
        except STORAGE_FAILURES:
            continue  # Lack of proof is an unknown result, not a graph state change.
        if terminal is not None:
            observed[record.uid] = source, terminal
    return observed


def current_agent_outcomes(observed: dict, sources: tuple[AgentHistorySource, ...]) -> dict[str, TerminalTurn]:
    current = {}
    for source in sources:
        prior = observed.get(source.record.uid)
        if prior is not None and prior[0] == source:
            current[source.record.uid] = prior[1]
    return current


def projected_agent_state(record: AgentRecord, outcomes: dict[str, TerminalTurn]) -> str:
    if record.state in ACTIVE or record.state is AgentState.IDLE:
        return record.state.value
    terminal = outcomes.get(record.uid)
    return terminal.state if terminal is not None else "unknown"
