from __future__ import annotations

from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.llm_core.bundled_local_channel import bootstrap_bundled_local_channel
from core.llm_core.channel_registry import ChannelRegistry
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig, ChannelsConfig, ModelSpec, Operation
from tests.release.fixtures.furnace_reviewer import put
from tools.dev import restore_bundled_reviewer as repair
from tools.release import furnace_release_assets as furnace


pytestmark = pytest.mark.skipif(os.name != "nt", reason="uses the real Win32 cold-stop boundaries")
PERSON = "1" * 64
PRIVATE_SENTINEL = "fixture-private-key-not-for-output"


def _stage_assets(root, program, monkeypatch):
    """Use the real LLVM inventory builder with inert, test-only pinned bytes."""
    original = json.loads((repair.ROOT / furnace.ASSET_SOURCE).read_bytes())
    runtime = original["runtime"]
    runtime["files"] = []
    for name in (runtime["executable"], furnace.OPENMP_NAME):
        content = f"fixture image {name}".encode()
        entry = put(program, f"{furnace.FURNACE_ROOT}/{runtime['directory']}/{name}", content)
        runtime["files"].append({"path": name, "size": entry["size_bytes"], "sha256": entry["sha256"]})
    for row in original["notices"]:
        entry = put(program, f"{furnace.FURNACE_ROOT}/{row['path']}", b"fixture notice")
        row.update(size=entry["size_bytes"], sha256=entry["sha256"])
    weight = put(program, furnace.MODEL_PATH, b"GGUF inert fixture model")
    original["models"][0]["file"].update(size=weight["size_bytes"], sha256=weight["sha256"])
    stock = (json.dumps(original, indent=2) + "\n").encode("utf-8")
    put(root, furnace.ASSET_SOURCE, stock)
    monkeypatch.setattr(repair, "ROOT", root)
    monkeypatch.setattr(furnace, "_STOCK_MANIFEST_SHA256", hashlib.sha256(stock).hexdigest())
    llvm = b"inert fixture LLVM OpenMP"
    row = put(program, furnace.OPENMP_OUTER, llvm)
    put(program, furnace.OPENMP_INNER, llvm)
    monkeypatch.setattr(furnace, "openmp_pin", lambda directory: {"library": row})
    _, manifest, _ = furnace._reviewer(root, True)
    put(program, furnace.FURNACE_MANIFEST, manifest)


@pytest.fixture
def case(tmp_path, monkeypatch):
    program, data = tmp_path / "program", tmp_path / "data"
    for name in repair.STARTUP_IMAGES:
        put(program, name, b"inert synthetic program")
    put(data, "system/data-root-writer.lock", b"")
    scope = repair.Scope.open(str(program), str(data), PERSON)
    remote = ChannelConfig(channel_id="fixture_remote", provider_id="fixture_remote", adapter="openai",
                           enabled=True, activation_explicit=True, auth_kind="bearer",
                           api_key=PRIVATE_SENTINEL, base_url="https://fixture.invalid/v1",
                           options={"unknown_transport_extension": {"ordered": [3, 1, 2]}},
                           models=[ModelSpec(model_id="unrelated", provider_model="unrelated",
                                             operations={Operation.CHAT}, capabilities={"other", "tools"})])
    store = ConfigStore(scope.config, channel_permit_root=scope.permits)
    store.initialize_channels(seed=ChannelsConfig(channels=[remote], catalog_revision=10,
                                                credential_generations={remote.channel_id: 4},
                                                management_receipts={"unrelated": {"sequence": [1, 2]}}))
    info = bootstrap_bundled_local_channel(ChannelRegistry(store), resource_root=program)
    assert info["status"] == "seeded" and info["assets_available"] is False
    _stage_assets(tmp_path / "authority", program, monkeypatch)
    unrelated = scope.config / "runtime.json"
    unrelated.write_bytes(b"do not read this unrelated file")
    return SimpleNamespace(scope=scope, store=store, original=store.channels_path.read_bytes(), unrelated=unrelated)


def _dry(case):
    return repair.run(case.scope, commit=False, expected_scope=None, expected_revision=None)


def _commit(case, report, **override):
    return repair.run(case.scope, commit=True, **{"expected_scope": report["scope"],
                                                  "expected_revision": report["catalog_revision"], **override})


def test_cli_dry_run_commit_and_repeat_preserve_other_data(case, monkeypatch, capsys):
    store, scope = case.store, case.scope
    real_open = Path.open

    def refuse_unrelated_open(path, *args, **kwargs):
        assert path != case.unrelated
        return real_open(path, *args, **kwargs)

    with monkeypatch.context() as m:
        m.setattr(Path, "open", refuse_unrelated_open)
        common = ["--program-root", str(scope.program), "--data-root", str(scope.data), "--person-id", scope.person]
        assert repair.main([*common, "--dry-run"]) == 0
        dry = capsys.readouterr().out
        plan = json.loads(dry)
        assert PRIVATE_SENTINEL not in dry
        assert plan["status"] == "repairable" and plan["catalog_revision"] == 11 and plan["planned_revision"] == 12
        assert store.channels_path.read_bytes() == case.original
        assert repair.main([*common, "--commit", "--expected-scope", plan["scope"], "--expected-revision", "11"]) == 0
        done = capsys.readouterr().out
        assert PRIVATE_SENTINEL not in done
        assert json.loads(done)["status"] == "restored"
        after = store.channels_path.read_bytes()
        assert after != case.original
        with pytest.raises(repair.Refused, match="revision_conflict"):
            _commit(case, plan)
        assert _commit(case, _dry(case))["status"] == "already_available"
        assert store.channels_path.read_bytes() == after

    before, saved = json.loads(case.original), json.loads(after)
    assert saved["catalog_revision"] == 12
    assert saved["channel_generations"] == {**before["channel_generations"], repair.CHANNEL: 2}
    assert repair._channel_material(saved["channels"][0]) == repair._channel_material(before["channels"][0])
    assert repair._channel_material(saved["channels"][1]) == repair._channel_material(
        {**before["channels"][1], "enabled": True, "options": {}})
    projected = next(row for row in ChannelRegistry(store).snapshot()["channels"]
                     if row["channel"]["channel_id"] == repair.CHANNEL)
    assert projected["channel"]["system_managed"] and projected["routable"]
    assert case.unrelated.read_bytes() == b"do not read this unrelated file"
    assert {k: v for k, v in saved.items() if k not in {"channels", "catalog_revision", "channel_generations"}} == (
        {k: v for k, v in before.items() if k not in {"channels", "catalog_revision", "channel_generations"}})


@pytest.mark.parametrize("edit,reason", [
    (lambda raw: raw["channels"][1].update(activation_explicit=True), "not_original_seed"),
    (lambda raw: raw["channels"][1]["models"][0]["default_parameters"].update(temperature=0.4), "not_original_seed"),
    (lambda raw: raw["channels"][1]["options"].update(extra=4), "not_original_seed"),
    (lambda raw: raw["channels"][1].update(activation_explicit=0), "catalog_roundtrip_would_change_data"),
    (lambda raw: raw["channels"][0].update(new_schema_extension={"keep": True}), "catalog_roundtrip_would_change_data"),
    (lambda raw: raw["channels"][1]["models"][0].update(new_schema_extension="value"), "catalog_roundtrip_would_change_data"),
    (lambda raw: raw["channel_generations"].update(yichen_local=2), "not_original_seed"),
])
def test_changed_seed_or_lossy_catalog_refuses_without_write(case, edit, reason, capsys):
    raw = json.loads(case.original)
    edit(raw)
    saved = json.dumps(raw).encode("utf-8")
    case.store.channels_path.write_bytes(saved)
    with pytest.raises(repair.Refused, match=reason):
        _dry(case)
    assert case.store.channels_path.read_bytes() == saved
    assert capsys.readouterr().out == ""


@pytest.mark.parametrize("extension,reason", [
    (b'"ordered": [3, 1, 2], "ordered": []', "duplicate_catalog_field"),
    (b'"ordered": [0.123456789123456789]', "catalog_roundtrip_would_change_data"),
    (rb'"ordered": ["\ud800"]', "catalog_schema_invalid"),
])
def test_ambiguous_or_unrepresentable_json_is_not_rewritten(case, extension, reason):
    original = json.dumps(json.loads(case.original)).encode("utf-8").replace(b'"ordered": [3, 1, 2]', extension)
    assert original != case.original
    case.store.channels_path.write_bytes(original)
    with pytest.raises(repair.Refused, match=reason):
        _dry(case)
    assert case.store.channels_path.read_bytes() == original


@pytest.mark.parametrize("relative", [furnace.FURNACE_MANIFEST, furnace.OPENMP_INNER, furnace.OPENMP_OUTER, furnace.MODEL_PATH])
def test_commit_revalidates_canonical_llvm_bytes(case, relative):
    before = _dry(case)
    path = case.scope.program / relative
    payload = path.read_bytes()
    path.write_bytes(b"!" + payload[1:])
    with pytest.raises(repair.Refused, match="reviewer_assets_not_locked"):
        _commit(case, before)
    assert case.store.channels_path.read_bytes() == case.original


@pytest.mark.parametrize("blocking", ["mutex", "data_writer", "sidecar", "pending", "postgres"])
def test_real_kernel_fences_or_pending_proof_block_repair(case, blocking):
    scope = case.scope
    leases = repair.WindowsLeases()
    if blocking == "mutex":
        guard, reason = leases.installation(scope), "installation_in_use"
    elif blocking == "data_writer":
        guard, reason = leases.file(scope.data / "system/data-root-writer.lock"), "cold_stop_not_proved"
    elif blocking == "sidecar":
        guard, reason = leases.file(scope.program / repair.STARTUP_IMAGES[1]), "cold_stop_not_proved"
    elif blocking == "pending":
        put(scope.data, "system/maintenance-pending.json", b"in progress")
        guard, reason = nullcontext(), "maintenance_pending"
    else:
        put(scope.data, "postgres/cluster/postmaster.pid", b"in use")
        guard, reason = nullcontext(), "postgres_not_cold"
    with guard, pytest.raises(repair.Refused, match=reason):
        _dry(case)
    assert case.store.channels_path.read_bytes() == case.original


def test_commit_is_bound_to_one_person_catalog(case):
    plan = _dry(case)
    other = repair.Scope.open(str(case.scope.program), str(case.scope.data), "2" * 64)
    other_store = ConfigStore(other.config, channel_permit_root=other.permits)
    other_store.initialize_channels(seed=case.store.load_registered_channels())
    original = other_store.channels_path.read_bytes()
    with pytest.raises(repair.Refused, match="scope_conflict"):
        repair.run(other, commit=True, expected_scope=plan["scope"], expected_revision=plan["catalog_revision"])
    assert other_store.channels_path.read_bytes() == original


def test_dry_run_never_initializes_a_missing_channel_permit(case):
    permit = case.scope.permits / ".channel-catalog.lock"
    permit.unlink()
    with pytest.raises(repair.Refused, match="catalog_permit_missing"):
        _dry(case)
    assert not permit.exists()
    assert case.store.channels_path.read_bytes() == case.original


def test_hard_linked_catalog_is_refused(case):
    alias = case.scope.config / "fixture-alias.json"
    os.link(case.store.channels_path, alias)
    with pytest.raises(repair.Refused, match="ordinary_file_required"):
        _dry(case)
    assert alias.read_bytes() == case.original
