from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys

from tools.architecture.check_core_module_boundaries import without_rust_test_items


ROOT = Path(__file__).resolve().parents[2]


def test_rust_test_items_do_not_hide_following_production() -> None:
    source = '''struct Host {
    #[cfg(test)]
    field: Option<std::fs::File>,
    live: bool,
}
#[cfg(test)] use std::fs::{File, read};
#[cfg(all(test, windows))]
mod tests { fn fixture() { let _ = "}"; /* { nested /* } */ */ } }
fn production() { std::fs::read("actual"); }
'''
    actual = without_rust_test_items(source)
    assert "field:" not in actual
    assert "mod tests" not in actual
    assert "use std::fs" not in actual
    assert 'fn production() { std::fs::read("actual"); }' in actual
    assert actual.count("\n") == source.count("\n")
    assert actual.index("fn production") == source.index("fn production")


def test_rust_cfg_text_in_literals_comments_and_production_cfg_is_not_an_item() -> None:
    source = '''// #[cfg(test)]
const TEXT: &str = r###"#[cfg(test)] mod tests { }"###;
#[cfg(not(test))] fn production() { std::fs::read("actual"); }
#[cfg(any(test, windows))] fn platform() { std::fs::read("actual"); }
#[cfg(test)] fn fixture() { std::fs::read("fixture"); }
#[cfg(test)] const fn const_fixture() -> bool { true }
fn after() { std::process::id(); }
'''
    actual = without_rust_test_items(source)
    assert "fn fixture" not in actual
    assert "const_fixture" not in actual
    assert "fn production" in actual and "fn platform" in actual
    assert 'r###"#[cfg(test)] mod tests { }"###' in actual
    assert "fn after" in actual


def test_rust_test_macros_and_extern_blocks_do_not_hide_following_production() -> None:
    source = '''#[cfg(test)] make_fixture! { std::fs::read("fixture"); }
fn after_macro() { std::fs::read("actual"); }
#[cfg(test)] unsafe extern "C" { fn fixture_foreign(); }
fn after_extern() { std::process::id(); }
#[cfg(test)] unknown_form { value }
fn after_unknown() { std::fs::read("actual"); }
'''
    actual = without_rust_test_items(source)
    assert "make_fixture" not in actual and "fixture_foreign" not in actual
    assert "unknown_form" in actual
    for name in ("after_macro", "after_extern", "after_unknown"):
        assert actual.index(name) == source.index(name)


def test_core_module_boundary_policy_prevents_cross_owner_shortcuts() -> None:
    result = subprocess.run(
        [sys.executable, "tools/architecture/check_core_module_boundaries.py"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr or result.stdout
    assert "Core module boundary policy passed." in result.stdout


def test_core_module_boundary_policy_covers_the_v0_1_ownership_seams() -> None:
    policy = json.loads(
        (ROOT / "architecture/core_module_boundary_policy.json").read_text(
            encoding="utf-8"
        )
    )
    rules = {
        rule["path"]: set(rule["forbidden_patterns"])
        for rule in policy["production_source_rules"]
    }

    assert policy["schema_version"] == 1
    assert {
        "apps/yichen-desktop/src-tauri/src/main.rs",
        "apps/yichen-desktop/src-tauri/src/component_host.rs",
        "crates/yichen-components/src",
        "crates/yichen-standard-tools/src",
        "crates/yichen-resource/src",
        "crates/yichen-xingshi-bridge/src",
        "apps/yichen-desktop-ui/src",
        "apps/yichen-desktop-ui/src/components",
    } == set(rules)

    component_patterns = rules["crates/yichen-components/src"]
    assert "yichen_resource::" in component_patterns
    assert "yichen_xingshi_bridge::" in component_patterns
    assert "std::fs" in component_patterns
    assert "std::process" in component_patterns

    standard_tool_patterns = rules["crates/yichen-standard-tools/src"]
    assert component_patterns == standard_tool_patterns
    assert "yichen_xingshi\\." in rules["crates/yichen-resource/src"]
    assert "yichen_resource\\." in rules["crates/yichen-xingshi-bridge/src"]
    assert "\\bfetch\\s*\\(" in rules["apps/yichen-desktop-ui/src"]
    assert any(
        "standard-tool-registry" not in pattern and "tools/(?:collection" in pattern
        for pattern in rules["apps/yichen-desktop-ui/src/components"]
    )
