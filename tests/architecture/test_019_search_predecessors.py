"""Exact prior owner code on synthetic settings; never opens a user's installation."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sys

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.llm_core import search_channels
from core.llm_core.search_channels import BeichenSearchChannels, SearchChannelError
from core.yichen_llm_workbench.v2.web_management import SharedWorkbenchWebConfiguration


ROOT = Path(__file__).resolve().parents[2]
OWNER_PATH = "core/beichen_hub/search_channels.py"
OWNER_SHA256 = "ea858bc4019fee622f2d7b6f22455e5f6478b9f844e004fde525919864f5d87a"
RELEASES = {
    "regular": ROOT / "build/p23-a03/build/program-a03",
    "special": ROOT / "build/p24s/build/program-a04",
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


@pytest.fixture(scope="module")
def old_owner():
    path = ROOT / ".validation/rel23-source-export-a03/tree" / OWNER_PATH
    raw = path.read_bytes()
    assert digest(raw) == OWNER_SHA256
    name = "core.beichen_hub._sealed_018_search_fixture"
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        exec(compile(raw, str(path), "exec"), vars(module))
        yield module.BeichenSearchChannels
    finally:
        del sys.modules[name]


@pytest.mark.parametrize("case", ["regular", "special"])
@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_sealed_018_owner_round_trip_has_an_explicit_forward_boundary(tmp_path, old_owner, case, backend, monkeypatch):
    registry = json.loads((ROOT / "architecture/reviewed_browser_module_v2_upgrade_sources.json").read_bytes())
    expected = registry["sources"][list(RELEASES).index(case)]
    release = RELEASES[case]
    raw_manifest = (release / "yichen-release-manifest.json").read_bytes()
    assert digest(raw_manifest) == expected["manifest_sha256"]
    manifest = json.loads(raw_manifest)
    assert (manifest["version"], manifest["build_id"]) == ("0.1.8", expected["build_id"])
    raw_sources = (release / "release-source-inputs.json").read_bytes()
    source_list = next(row for row in manifest["program_files"] if row["path"] == "release-source-inputs.json")
    assert digest(raw_sources) == source_list["sha256"]
    sources = json.loads(raw_sources)["files"]
    assert [row["sha256"] for row in sources if row["path"] == OWNER_PATH] == [OWNER_SHA256]

    path = tmp_path / "search_channels.json"
    old = old_owner(path)
    old_view = old.apply({"mutation_kind": "replace_policy", "expected_revision": 0,
                          "backend": backend, "default_limit": 8, "request_timeout_seconds": 19.0})
    if backend == "deepseek_api":
        old_view = old.apply({"mutation_kind": "set_credential", "expected_revision": old_view["revision"],
                              "credential_value": "synthetic-old-search-value"})
    original = path.read_bytes()
    current = BeichenSearchChannels(path)
    projection = SharedWorkbenchWebConfiguration(path)
    projection.publish(projection.capture())
    before = projection.freeze_snapshot()
    assert before.backend == backend and before.default_limit == 8 and before.request_timeout_seconds == 19.0
    assert before.credential_present == (backend == "deepseek_api")
    assert "synthetic-old-search-value" not in before.model_dump_json()
    assert current.snapshot()["primary"] == {"beichen": backend, "workbench": backend}
    assert path.read_bytes() == original
    assert old_owner(path).snapshot() == old_view

    edit = {"mutation_kind": "update_channel", "expected_revision": old_view["revision"],
            "channel_id": backend, "enabled": True, "default_limit": 9, "request_timeout_seconds": 19.0}

    def unavailable(*_):
        raise PermissionError("synthetic read-only fixture")

    with monkeypatch.context() as patch:
        patch.setattr(search_channels.os, "replace", unavailable)
        with pytest.raises(SearchChannelError) as failure:
            current.apply(edit)
    assert failure.value.code == "hub.search.configuration_write_failed"
    assert path.read_bytes() == original and old_owner(path).snapshot() == old_view

    current.apply(edit)
    changed = path.read_bytes()
    assert json.loads(changed)["schema_version"] == "2.0"
    assert projection.freeze_snapshot().default_limit == 8, "publishing a refresh remains a separate action"
    projection.publish(projection.capture())
    assert projection.freeze_snapshot().default_limit == 9
    with pytest.raises(HubRuntimeError) as refused:
        old_owner(path).snapshot()
    assert refused.value.code == "hub.search.configuration_invalid"
    assert path.read_bytes() == changed

    # Demonstrate the old bytes still work in a separate recovery copy only.
    copy = tmp_path / "original-copy.json"
    copy.write_bytes(original)
    assert old_owner(copy).snapshot() == old_view
    assert path.read_bytes() == changed

    # Keeping the nominal schema label on the legacy writer is not a
    # downgrade path: the successor can add fields forbidden by 0.1.8.
    BeichenSearchChannels(copy).apply({"mutation_kind": "replace_policy", "expected_revision": old_view["revision"],
                                       "backend": backend, "default_limit": 9, "request_timeout_seconds": 19.0})
    assert json.loads(copy.read_bytes())["schema_version"] == "1.0"
    with pytest.raises(HubRuntimeError) as refused:
        old_owner(copy).snapshot()
    assert refused.value.code == "hub.search.configuration_invalid"
