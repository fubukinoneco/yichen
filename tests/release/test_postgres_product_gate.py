"""Keep opt-in TCP collection separate from the unchanged PostgreSQL acceptance gate."""

import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
PWSH = shutil.which("pwsh")
COLLECTION_SELECTORS = {
    "same_process_tcp_diagnostic::postgres_same_process_tcp_listener_calibration",
    "same_process_tcp_diagnostic::postgres_same_process_tcp_table2_calibration",
}


@pytest.mark.skipif(not PWSH, reason="PowerShell 7 is required")
def test_postgres_product_gate_excludes_only_independently_opted_in_collectors():
    command = r"""
$ErrorActionPreference = 'Stop'
$tokens = $null; $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($env:YICHEN_PG_VERIFIER_SOURCE, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw 'PostgreSQL verifier AST invalid' }
$commands = @($ast.FindAll({ param($node)
    $node -is [Management.Automation.Language.CommandAst] -and
    $node.GetCommandName() -eq 'cargo' -and
    @($node.CommandElements.Extent.Text) -contains 'yichen-postgres-runtime' -and
    @($node.CommandElements.Extent.Text) -contains 'real_process'
}, $true))
if ($commands.Count -ne 1) { throw 'PostgreSQL product command ambiguous' }
ConvertTo-Json -InputObject @($commands[0].CommandElements.Extent.Text) -Compress
"""
    result = subprocess.run(
        [PWSH, "-NoProfile", "-NonInteractive", "-Command", command],
        env={**os.environ, "YICHEN_PG_VERIFIER_SOURCE": str(
            ROOT / "tools/release/verify-windows-test-candidate.ps1"
        )},
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False,
    )
    assert result.returncode == 0, result.stderr
    arguments = json.loads(result.stdout)
    values_after = lambda flag: [arguments[index + 1] for index, value in enumerate(arguments) if value == flag]
    assert values_after("--test") == [
        "real_cluster", "real_process", "real_database", "real_migration", "real_backup", "real_diagnostics",
    ]
    assert values_after("--features") == ["tcp-table-diagnostics"]
    assert set(values_after("--skip")) == COLLECTION_SELECTORS | {"postgres_native_tcp_table_probe_child"}
    assert len(values_after("--skip")) == 3
    assert arguments[arguments.index("--") + 1:4 + arguments.index("--")] == [
        "--ignored", "--nocapture", "--test-threads=1",
    ]
    assert "--locked" in arguments and "--offline" in arguments


def test_collection_contract_and_strict_listener_checks_remain_distinct():
    source = (ROOT / "crates/yichen-postgres-runtime/tests/real_process.rs").read_text(encoding="utf-8")
    assert '#[ignore = "collection-only fresh same-process TCP calibration; no PostgreSQL startup or strict-gate replacement"]' in source
    assert '#[ignore = "opt-in table2 collection only; no PostgreSQL startup, strict PASS, or observer replacement"]' in source
    assert "fresh_diagnostic_root(if include_table2 { TABLE2_ROOT_ENV } else { ROOT_ENV })" in source
    assert "fn starts_authenticates_on_loopback_and_stops_normally()" in source
    assert 'fields[3] != "LISTENING"' in source
    assert "if !(1..=12).contains(&row.state)" in source
    assert "if row.state != 2" in source
    assert "raw state {state} must not be reclassified" in source
