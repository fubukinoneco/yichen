from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys

import pytest

from core.shared import official_cli_agents as cli
from tools.architecture import check_release_schema_matrix as checker


def test_beichen_cli_bootstrap_without_workbench(tmp_path):
    # Match beichen-sidecar.spec in a fresh interpreter, not pytest's populated imports.
    subprocess.run([sys.executable, "-B", "-c", """
import sys
from pathlib import Path
sys.modules['core.yichen_llm_workbench'] = None
sys.modules['core.conversation_framework'] = None
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.capabilities.external_cli import ExternalCliProvider
from core.shared.official_cli_image import generate_codex_image
from core.shared.official_cli_files import read_cli_file, write_cli_file
if sys.platform == 'win32':
    target = Path(sys.argv[1]) / 'test.png'
    write_cli_file(target, b'first', create_only=True)
    try:
        write_cli_file(target, b'second', create_only=True)
    except FileExistsError:
        pass
    else:
        raise AssertionError('overwrote an existing output')
    assert read_cli_file(target, max_bytes=5) == b'first'
""", str(tmp_path)], cwd=checker.ROOT, check=True, timeout=60)


@pytest.fixture
def declarations():
    catalog = json.loads(checker.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))
    roots = {root["root_id"]: root for root in catalog["roots"]}
    settings = next(owner for owner in catalog["owners"] if owner["owner"] == "beichen.settings")
    leaves = {leaf["leaf_id"]: leaf for leaf in settings["leaves"]}
    return catalog, roots, leaves


def test_owner_catalog_covers_exact_settings_and_delegated_profile(declarations):
    catalog, roots, leaves = declarations
    checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))

    settings = leaves["official-cli-settings"]
    assert settings["root_binding"]["root_id"] == "BEICHEN"
    assert roots[settings["root_binding"]["root_id"]]["backup_scope"] == "whole_data"
    assert settings["root_binding"]["paths"] == ["runtime_state/official_cli_agents/settings.v1.json"]
    assert settings["scope_binding"] == "identity_sidecar" and settings["preservation"] == "authoritative"
    assert settings["format_descriptor"] == {"kind": "unversioned_codec"}
    assert settings["dependencies"] == []

    profiles = leaves["official-cli-vendor-profiles"]
    assert roots[profiles["root_binding"]["root_id"]] == {
        "root_id": "OFFICIAL_CLI_PROFILES",
        "backup_scope": "external_preserve",
        "path_template": "os-local-appdata/YiChen/OfficialCliAgents/{hash}",
        "construction_sources": ["s0001", "s0247", "s0573", "s0661", "s0681", "s0687"],
    }
    assert profiles["scope_binding"] == "os_user" and profiles["preservation"] == "opaque_authority"
    assert profiles["root_binding"]["paths"] == [
        "antigravity/home", "claude_code/config", "claude_code/home", "codex/config", "codex/home",
    ]
    assert profiles["format_descriptor"]["kind"] == "external_format"

    policy = leaves["official-cli-antigravity-policy"]
    assert policy["parent"] == profiles["leaf_id"]
    assert policy["root_binding"]["root_id"] == profiles["root_binding"]["root_id"]
    assert policy["root_binding"]["paths"] == ["antigravity/home/.gemini/antigravity-cli/settings.json"]
    assert policy["preservation"] == "derived_with_authority"


def test_official_cli_source_anchors_match_the_new_selected_readers_only(declarations):
    catalog, _, _ = declarations
    expected_ids = {f"s{index:04d}" for index in range(680, 688)}
    bindings = {item["source_id"]: item for item in catalog["source_bindings"] if item["source_id"] in expected_ids}
    assert bindings.keys() == expected_ids
    for item in bindings.values():
        assert checker.source_snapshot(checker.ROOT / item["path"], item["selector"]) == {"sha256": item["sha256"]}


@pytest.mark.parametrize("change", ["whole-data", "move-to-yichen-keyring", "include-work", "include-secret-file"])
def test_catalog_rejects_scope_expansion_for_vendor_profiles(declarations, change):
    catalog, roots, leaves = declarations
    profiles = leaves["official-cli-vendor-profiles"]
    if change == "whole-data":
        roots["OFFICIAL_CLI_PROFILES"]["backup_scope"] = "whole_data"
    elif change == "move-to-yichen-keyring":
        profiles["root_binding"]["root_id"] = "OS_PROTECTED"
    else:
        paths = profiles["root_binding"]["paths"]
        paths.append("codex/work" if change == "include-work" else "codex/config/auth.json")
        paths.sort()
    with pytest.raises(ValueError, match="invalid root or backup scope|owner/leaf/root/codec footprint"):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


def test_declared_settings_leaf_reopens_without_importing_profile(declarations, tmp_path, monkeypatch):
    _, roots, leaves = declarations
    local = tmp_path / "isolated-windows-localappdata"
    monkeypatch.setenv("LOCALAPPDATA", str(local))
    monkeypatch.setattr(cli, "_local_path", lambda value: local if value == str(local) else None)
    monkeypatch.setattr(cli, "_REPO_ROOT", tmp_path / "source")
    monkeypatch.setattr(cli, "_resolve_executable", lambda *args: tmp_path / "stub-only.exe")

    def bound(root):
        return cli.OfficialCliAgents.for_native_owner(
            root / "sidecars" / "beichen" / "person", person_id="person",
            project_catalog=root / "sidecars" / "llm-workbench" / "person" / "conversation_framework",
        )

    original, restored = tmp_path / "original", tmp_path / "restored"
    data = original / "sidecars" / "beichen" / "person"
    replacement = restored / "sidecars" / "beichen" / "person"
    current = bound(original)
    relative, = leaves["official-cli-settings"]["root_binding"]["paths"]
    profile_base = roots["OFFICIAL_CLI_PROFILES"]["path_template"].removeprefix("os-local-appdata/")
    owner_hash = hashlib.sha256(os.path.normcase(str(data)).encode("utf-8")).hexdigest()
    old_profile = current._profile("codex")
    assert old_profile == local / profile_base.format(hash=owner_hash) / "codex"

    request = {"cli_id": "codex", "expected_revision": 0,
               "settings": {"enabled": True, "model": "gpt-5.4", "effort": "high"}}
    assert current.save(request)["revision"] == 1
    assert not local.exists()
    raw = (data / relative).read_bytes()
    wire = json.loads(raw)
    assert set(wire) == {"revision", "agents"}
    assert wire["revision"] == 1
    assert set(wire["agents"]) == {"codex", "antigravity", "claude_code"}
    assert wire["agents"]["codex"] == request["settings"]
    assert bound(original).enabled_options() == {"codex": "Codex / gpt-5.4 / high"}

    # Recovering only the declared setting cannot confer the old CLI profile.
    restored_file = replacement / relative
    restored_file.parent.mkdir(parents=True)
    restored_file.write_bytes(raw)
    reopened = bound(restored)
    assert reopened.snapshot()["revision"] == 1
    assert reopened.enabled_options() == current.enabled_options()
    assert reopened._profile("codex") != old_profile and not local.exists()
    restored_file.write_bytes(b"invalid json")
    with pytest.raises(cli.OfficialCliError, match="external_cli_settings_unavailable"):
        reopened.snapshot()
    assert restored_file.read_bytes() == b"invalid json"
