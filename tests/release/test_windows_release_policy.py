from __future__ import annotations

import json
from pathlib import Path
import shutil
import subprocess

import pytest

from tools.release.release_source_inputs import selected
from tools.release.windows_release_policy import requires_windows_11_x64, uses_bundled_windows_delivery


ROOT = Path(__file__).resolve().parents[2]
PWSH = shutil.which("pwsh") or shutil.which("powershell.exe")
CASES = (
    ("0.1.19", False, False),
    ("0.2.0", False, False),
    ("0.2.0-rc.1", False, False),
    ("0.2.1", True, True),
    ("0.2.2", True, True),
    ("0.2.2-rc.1", True, False),
    ("0.2.2+build.1", True, False),
    ("0.10.0", True, True),
    ("1.0.0", True, True),
)


@pytest.mark.parametrize("version,win11,bundled", CASES)
def test_platform_and_stable_delivery_are_separate_version_boundaries(version, win11, bundled):
    assert requires_windows_11_x64(version) is win11
    assert uses_bundled_windows_delivery(version) is bundled


@pytest.mark.parametrize("version", [None, "", "0.2", "0.02.1", "0.2.1+not..valid"])
def test_unknown_versions_do_not_allow_an_older_host_or_a_bundled_release(version):
    assert requires_windows_11_x64(version)
    assert not uses_bundled_windows_delivery(version)


def test_helpers_are_sealed_into_build_sources():
    assert selected("tools/release/windows_release_policy.py")
    assert selected("tools/release/windows-release-policy.ps1")


@pytest.mark.skipif(PWSH is None, reason="PowerShell is not available")
def test_windows_build_entrypoints_share_the_release_boundary():
    policy = ROOT / "tools/release/windows-release-policy.ps1"
    literal = str(policy).replace("'", "''")
    entries = ",".join(f"'{version}'" for version, _, _ in CASES)
    code = (f"$ErrorActionPreference = 'Stop'; . '{literal}';"
            f"$results = foreach ($version in @({entries})) {{"
            "@{win11 = (Test-Windows11Release $version); bundled = (Test-BundledWindowsRelease $version)}"
            "}; ConvertTo-Json -InputObject @($results) -Compress")
    process = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", code], check=True,
                             text=True, capture_output=True, timeout=15)
    assert json.loads(process.stdout) == [{"win11": win11, "bundled": bundled} for _, win11, bundled in CASES]
