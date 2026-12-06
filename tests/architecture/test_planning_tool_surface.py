from __future__ import annotations

import json
import re
from pathlib import Path

from tools.architecture.check_desktop_ipc_callers import DesktopCallers


ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps/yichen-desktop/src-tauri/src"
TOOLS = (DESKTOP / "planning/tools.rs").read_text(encoding="utf-8")
STRING = r'"(?:\\.|[^"\\])*"'
CALENDAR_LEAVES = {
    "inspect",
    "calendar.list",
    "items.list",
    "item.get",
    "operation.get",
    "recurrence.list",
    "calendar.write",
}
FINANCE_LEAVES = {
    "finance.records.list",
    "finance.budgets.list",
    "finance.purchases.list",
}
REMOVED_FINANCE = {
    "finance.settings.get": "planning_finance_settings_get",
    "finance.get": "planning_finance_get",
    "finance.statistics": "planning_finance_statistics",
}


def section(source: str, start: str, end: str) -> str:
    return source.split(start, 1)[1].split(end, 1)[0]


def literal_specs() -> dict[str, dict[str, str]]:
    source = section(TOOLS, "fn specs()", "fn catalog_branch(")
    pattern = re.compile(
        rf"ToolSpec\s*\{{\s*leaf:\s*({STRING}),\s*branch:\s*({STRING}),"
        rf"\s*label:\s*({STRING}),\s*summary:\s*({STRING}),"
    )
    # These are source-shape gates, not a substitute for executing the Rust tests.
    entries = [tuple(json.loads(value) for value in match.groups()) for match in pattern.finditer(source)]
    assert len({entry[0] for entry in entries}) == len(entries)
    return {
        leaf: {"branch": branch, "label": label, "summary": summary}
        for leaf, branch, label, summary in entries
    }


def test_planning_public_surface_keeps_calendar_and_exactly_three_finance_reads() -> None:
    specs = literal_specs()
    assert set(specs) == CALENDAR_LEAVES | FINANCE_LEAVES | {"catalog.expand"}
    assert len(specs) == 11
    assert {leaf for leaf, spec in specs.items() if spec["branch"] == "calendar"} == CALENDAR_LEAVES
    assert {leaf for leaf, spec in specs.items() if spec["branch"] == "finance"} == FINANCE_LEAVES
    assert specs["catalog.expand"]["branch"] == "root"
    assert set(specs).isdisjoint(REMOVED_FINANCE)


def test_planning_package_catalog_and_handlers_keep_one_spec_source() -> None:
    sources = (
        section(TOOLS, "fn catalog_branch(", "fn route_call("),
        section(TOOLS, "pub(crate) fn package()", "pub(crate) fn handlers("),
        section(TOOLS, "pub(crate) fn handlers(", "struct Handler {"),
    )
    for source in sources:
        compact = re.sub(r"\s+", "", source)
        assert "specs().into_iter()" in compact
        assert 'format!("{PACKAGE_ID}.{}",spec.leaf)' in compact
    assert 'spec.branch == branch && branch != "root"' in sources[0]
    assert '"branches":["calendar","finance"]' in sources[0]
    assert "result.retain(|spec| !spec.write);" in TOOLS
    assert 'if self.leaf == "catalog.expand"' in TOOLS
    assert "Succeeded(catalog_branch(branch))" in TOOLS


def test_finance_descriptions_distinguish_actual_budget_and_planned_amounts() -> None:
    specs = literal_specs()
    for leaf in FINANCE_LEAVES:
        assert "next_cursor" in specs[leaf]["summary"]
    records = specs["finance.records.list"]["summary"]
    assert "\u5df2\u53d1\u751f" in records  # Actual records.
    assert "\u5f53\u524d\u9875\u4e0d\u7b49\u4e8e\u5b8c\u6574\u533a\u95f4\u603b\u989d" in records
    budgets = specs["finance.budgets.list"]["summary"]
    assert "\u9884\u7b97\u989d\u5ea6" in budgets  # Budget caps.
    assert "\u81ea\u8eab\u5b8c\u6574\u5468\u671f" in budgets
    assert "\u5b9e\u9645\u652f\u51fa" in budgets
    assert "\u4e0d\u7d2f\u52a0" in budgets
    purchases = specs["finance.purchases.list"]["summary"]
    assert "\u9884\u8ba1\u91d1\u989d" in purchases  # Planned amounts.
    assert "\u4e0d\u662f\u5df2\u53d1\u751f\u7684\u5b9e\u9645\u652f\u51fa" in purchases
    assert "\u4e0d\u6267\u884c\u7ed3\u7b97" in purchases


def test_calendar_descriptions_separate_overview_range_and_task_tree_queries() -> None:
    specs = literal_specs()
    overview = specs["inspect"]
    assert overview["label"] == "\u65e5\u5386\u6982\u89c8"
    assert "\u4e0d\u662f\u7a77\u5c3d\u67e5\u8be2" in overview["summary"]
    assert "calendar.list" in overview["summary"]
    assert "items.list" in overview["summary"]
    assert "\u534a\u5f00\u65e5\u671f\u8303\u56f4" in specs["calendar.list"]["summary"]
    assert "\u4e0d\u8bbe\u65e5\u671f\u8303\u56f4" in specs["items.list"]["summary"]
    assert "\u76f4\u5c5e\u5b50\u9879" in specs["items.list"]["summary"]
    for leaf in ("inspect", "calendar.list", "items.list"):
        assert "next_cursor" in specs[leaf]["summary"]
        assert "item.get" in specs[leaf]["summary"]
    assert "revision" in specs["item.get"]["summary"]
    assert "notes_preview" in specs["item.get"]["summary"]
    assert "mutation_id" in specs["operation.get"]["summary"]


def test_removed_ai_finance_tools_remain_native_and_gui_commands() -> None:
    native = (DESKTOP / "planning/mod.rs").read_text(encoding="utf-8")
    operations = section(native, "const COMMAND_OPERATIONS:", "pub(crate) async fn native_command(")
    bindings = {
        operation: binding
        for binding, operation in re.findall(r'command!\(\s*(\w+),\s*"([^"]+)"\s*\)', native)
    }
    dispatch = (DESKTOP / "planning/extended_dispatch.rs").read_text(encoding="utf-8")
    dispatch_operations = set(re.findall(r'#\[serde\(rename = "([^"]+)"\)\]', dispatch))
    main_handlers = {entry.path for entry in DesktopCallers(DESKTOP).registrations(require_bounded_dispatch=True)}
    frontend = (ROOT / "apps/yichen-desktop-ui/src/modules/planning/api.ts").read_text(encoding="utf-8")
    frontend_bindings = {
        protocol: binding
        for binding, protocol in re.findall(r'tauri:\s*"([^"]+)",\s*protocol:\s*"([^"]+)"', frontend)
    }
    for leaf, binding in REMOVED_FINANCE.items():
        operation = f"planning.{leaf}"
        assert f'"{operation}"' in operations
        assert bindings[operation] == binding
        assert operation in dispatch_operations
        assert ("planning", binding) in main_handlers
        assert frontend_bindings[operation] == binding
    for method in ("finance_settings_get", "finance_get", "finance_statistics"):
        assert f"service.{method}(" in dispatch


def test_planning_quick_command_is_nonempty_and_does_not_grant_direct_invocation() -> None:
    registry = (DESKTOP / "capability_registry.rs").read_text(encoding="utf-8")
    quick_commands = section(registry, "fn quick_commands(", "pub(crate) fn apply_person_snapshot(")
    branch = re.search(r'"system\.planning"\s*=>\s*&\[(.*?)\],', quick_commands, re.DOTALL)
    assert branch is not None, "planning must provide a module query command"
    commands = [json.loads(value) for value in re.findall(STRING, branch.group(1))]
    assert len(commands) == 1 and commands[0].strip()
    assert "yichen.planning.inspect" in commands[0]
    assert "yichen.planning.catalog.expand" in commands[0]
    assert "\u641c\u7d22\u5e76\u63cf\u8ff0" in commands[0]  # Search and describe.
    assert "\u53ea\u67e5\u8be2\uff0c\u4e0d\u4fee\u6539\u8ba1\u5212" in commands[0]
    assert "yichen_invoke_tool" not in commands[0]
    assert "shortcuts.status=ready" not in commands[0]
