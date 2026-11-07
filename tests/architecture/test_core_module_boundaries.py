from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]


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
