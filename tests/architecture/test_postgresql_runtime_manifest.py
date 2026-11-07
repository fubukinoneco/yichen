from __future__ import annotations

import hashlib
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
MANIFEST_PATH = ROOT / "third_party/postgresql/windows-x86_64.json"


def _manifest() -> dict:
    return json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))


def test_postgresql_runtime_version_and_archive_are_locked() -> None:
    manifest = _manifest()

    assert manifest["schema_version"] == 1
    assert manifest["version"] == "17.10"
    assert manifest["major_version"] == 17
    assert manifest["platform"] == "windows-x86_64"
    assert manifest["source_url"].startswith("https://sbp.enterprisedb.com/")
    assert manifest["archive_size_bytes"] > 0
    assert len(manifest["archive_sha256"]) == 64
    int(manifest["archive_sha256"], 16)

    archive = ROOT / ".tmp/vendor-downloads" / manifest["archive_file"]
    if archive.exists():
        assert archive.stat().st_size == manifest["archive_size_bytes"]


def test_postgresql_runtime_excludes_management_applications() -> None:
    manifest = _manifest()
    included = set(manifest["included_paths"])

    assert included == {
        "bin/",
        "lib/",
        "share/",
        "server_license.txt",
        "commandlinetools_3rd_party_licenses.txt",
    }
    assert not any("pgAdmin" in path for path in included)
    assert not any("StackBuilder/" in path for path in included)
    assert set(manifest["excluded_paths"]) == {
        "bin/stackbuilder.exe",
        "bin/wx*.dll",
    }


def test_postgresql_runtime_has_server_tools_and_license_requirements() -> None:
    required = set(_manifest()["required_files"])

    assert {
        "bin/postgres.exe",
        "bin/initdb.exe",
        "bin/pg_ctl.exe",
        "bin/pg_isready.exe",
        "bin/psql.exe",
        "share/postgres.bki",
        "share/postgresql.conf.sample",
        "server_license.txt",
        "commandlinetools_3rd_party_licenses.txt",
    } <= required


def test_checked_in_postgresql_license_matches_vendor_archive_copy() -> None:
    license_text = (ROOT / "third_party/postgresql/POSTGRESQL_LICENSE.txt").read_text(
        encoding="utf-8"
    )

    assert "PostgreSQL License" in license_text
    assert "Permission to use, copy, modify, and distribute" in license_text
    assert hashlib.sha256(license_text.encode("utf-8")).hexdigest() == (
        "ac88cac0eb0468132c55a92b3556e6b6bc6bd5439b8a803c10527f867aaa61f2"
    )


def test_prepare_script_limits_output_to_generated_vendor_root() -> None:
    source = (ROOT / "tools/runtime/prepare-postgresql.ps1").read_text(
        encoding="utf-8"
    )

    assert "Assert-GeneratedTarget" in source
    assert "var\\vendor" in source
    assert "file-hash.ps1" in source
    assert "Get-Sha256Hex -LiteralPath $archivePath" in source
    assert "download_locked_file.py" in source
    assert "'--expected-size', [string]$manifest.archive_size_bytes" in source
    assert "'--expected-sha256', [string]$manifest.archive_sha256" in source
    assert "Invoke-WebRequest" not in source
    assert "Archive entry escapes PostgreSQL staging root" in source
    assert "Test-PreparedRuntime" in source


def test_release_stage_is_limited_to_build_or_dist() -> None:
    source = (ROOT / "tools/runtime/stage-postgresql.ps1").read_text(
        encoding="utf-8"
    )

    assert "prepare-postgresql.ps1') -VerifyOnly" in source
    assert "build" in source
    assert "dist" in source
    assert "release staging root must be inside build/ or dist/" in source
    assert "release-target-safety.ps1" in source
    assert "AllowEmbeddedDependencyData" in source
    assert "version probe failed" in source


def test_package_exposes_prepare_verify_and_stage_commands() -> None:
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    scripts = package["scripts"]

    assert "prepare-postgresql.ps1" in scripts["runtime:postgresql:prepare"]
    assert scripts["runtime:postgresql:verify"].endswith("-VerifyOnly")
    assert "stage-postgresql.ps1" in scripts["runtime:postgresql:stage"]
