from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.errors import (
    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
    HubRuntimeError,
)
from core.beichen_hub.xingshi_graph.capabilities import (
    XingshiCapabilityProvider,
    _DEFAULT_FORMAL_BUSINESS_TABLE_NAMES,
)
FORMAL_TABLES = {
    "formal_memory_records",
    "event_records",
    "cognition_records",
    "cognition_revision_ledger",
    "cognition_fast_map",
    "temporary_knowledge_records",
    "relationship_records",
    "relationship_person_edges",
    "relationship_account_bindings",
    "social_organizations",
    "social_organization_memberships",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
}
PROTECTED_RUNTIME_TABLES = FORMAL_TABLES
KNOWLEDGE_TABLES = {"pending_knowledge", "knowledge_base"}


def _context():
    return SimpleNamespace(
        actor=SimpleNamespace(
            external_id="core-admin",
            display_name="Core Admin",
        )
    )


def _registrations(provider: XingshiCapabilityProvider):
    return {item.definition.llm_name: item for item in provider.load()}


def test_only_current_xingshi_tools_are_registered() -> None:
    tools = _registrations(XingshiCapabilityProvider(SimpleNamespace()))
    assert {
        "xsy_memory_query",
        "xsy_memory_tool_query",
        "xsy_memory_read",
        "xsy_memory_copy_ref",
        "xsy_archive_query",
        "xsy_archive_tool_query",
        "xsy_archive_read",
    }.isdisjoint(tools)


class _FormalTableWorkspace:
    def __init__(self) -> None:
        self.record_tables = {
            f"record:{table_name}": table_name
            for table_name in PROTECTED_RUNTIME_TABLES
        }

    def record_table_name(self, record_id: str) -> str:
        return self.record_tables[record_id]

    def __getattr__(self, name: str):
        raise AssertionError(f"formal table operation reached workspace method: {name}")


@pytest.mark.parametrize("table_name", sorted(PROTECTED_RUNTIME_TABLES))
@pytest.mark.parametrize(
    ("tool_name", "operation", "arguments"),
    [
        ("xsy_table_query", "query", lambda table, record: {"table_name": table}),
        ("xsy_table_read", "read", lambda table, record: {"record_id": record}),
        (
            "xsy_table_copy_ref",
            "copy_ref",
            lambda table, record: {"record_id": record},
        ),
    ],
)
def test_all_generic_table_operations_deny_every_formal_table(
    table_name,
    tool_name,
    operation,
    arguments,
) -> None:
    workspace = _FormalTableWorkspace()
    tools = _registrations(XingshiCapabilityProvider(workspace))
    record_id = f"record:{table_name}"

    with pytest.raises(HubRuntimeError) as captured:
        tools[tool_name].handler.execute(
            arguments(table_name, record_id),
            _context(),
        )

    assert captured.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_DENIED
    assert captured.value.details["table_name"] == table_name
    assert captured.value.details["operation"] == operation


def test_formal_table_guard_does_not_reclassify_external_knowledge_tables() -> None:
    assert _DEFAULT_FORMAL_BUSINESS_TABLE_NAMES == FORMAL_TABLES
    assert _DEFAULT_FORMAL_BUSINESS_TABLE_NAMES.isdisjoint(KNOWLEDGE_TABLES)
    for table_name in KNOWLEDGE_TABLES:
        for operation in (
            "query",
            "read",
            "copy_ref",
            "change_declaration",
            "insert",
            "update",
            "delete",
        ):
            XingshiCapabilityProvider._reject_formal_table_access(
                table_name,
                operation=operation,
            )
