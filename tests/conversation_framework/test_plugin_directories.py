from dataclasses import replace
import os
import subprocess
from threading import RLock

import pytest

from core.conversation_framework.contracts import FrameworkActor, FrameworkError
from core.conversation_framework.plugin_directories import MAX_PLUGIN_DATA_BYTES, PluginDataDirectories
from core.yichen_llm_workbench.v2.plugins.catalog import PluginCatalog, PluginEntry


def _entry(plugin_id="example.files", installation_id="1" * 32):
    return PluginEntry(plugin_id=plugin_id, version="1", package_digest="a" * 64, display_name="Files",
        description="", enabled=False, has_page=installation_id is not None,
        has_interactive_page=installation_id is not None, installation_id=installation_id,
        skill_count=0, tool_package_count=0, mcp_count=0, conversation_contribution_count=0,
        activation_id="c" * 32)


@pytest.fixture
def storage(tmp_path):
    catalog = PluginCatalog(tmp_path / "Data" / "conversation_plugins")
    actor = FrameworkActor("owner", "workspace", core_admin=True)
    row = _entry()
    catalog.commit(workspace_id=actor.workspace_id, revision=1, entries={row.plugin_id: row})
    live_actor = [actor]
    store = PluginDataDirectories(catalog, guard=RLock(), resolve_actor=lambda: live_actor[0])
    try:
        yield catalog, actor, row, store, live_actor
    finally:
        catalog.close()


def _workspace(catalog):
    return next((catalog.root / "workspaces").iterdir())


def test_workspace_explicitly_allocates_persists_and_isolated_from_same_id_reinstall(storage):
    catalog, actor, row, store, _ = storage
    with pytest.raises(FrameworkError, match="plugin_data_not_found"):
        store.write(actor, row, "drafts/report.txt", b"private")
    assert not (catalog.root / "workspaces").exists()
    store.provision(actor, row)
    store.write(actor, row, "drafts/report.txt", b"private")
    store.provision(actor, row)
    assert store.read(actor, row, "drafts/report.txt") == b"private"
    original = _workspace(catalog)

    enabled = row.model_copy(update={"enabled": True, "activation_id": "d" * 32})
    catalog.commit(revision=2, entries={row.plugin_id: enabled})
    with pytest.raises(FrameworkError, match="plugin_data_access_denied"):
        store.read(actor, row, "drafts/report.txt")
    assert store.read(actor, enabled, "drafts/report.txt") == b"private"
    store.write(actor, enabled, "drafts/report.txt", b"latest")

    catalog.commit(revision=3, entries={})
    with pytest.raises(FrameworkError, match="plugin_data_access_denied"):
        store.read(actor, enabled, "drafts/report.txt")
    reinstalled = _entry(installation_id="2" * 32)
    catalog.commit(revision=4, entries={row.plugin_id: reinstalled})
    store.provision(actor, reinstalled)
    with pytest.raises(FrameworkError, match="plugin_data_not_found"):
        store.read(actor, reinstalled, "drafts/report.txt")
    assert (original / "drafts" / "report.txt").read_bytes() == b"latest"


def test_workspace_survives_catalog_restart(storage):
    catalog, actor, row, store, _ = storage
    store.provision(actor, row)
    store.write(actor, row, "draft.txt", b"saved")
    catalog.close()
    reopened = PluginCatalog(catalog.root)
    try:
        reopened_store = PluginDataDirectories(reopened, guard=RLock(), resolve_actor=lambda: actor)
        current = reopened.state.entries[row.plugin_id]
        assert reopened_store.read(actor, current, "draft.txt") == b"saved"
    finally:
        reopened.close()


def test_workspace_rejects_foreign_stale_or_unattested_identity(storage):
    catalog, actor, row, store, live_actor = storage
    headless = _entry("other", installation_id=None)
    catalog.commit(revision=2, entries={row.plugin_id: row, headless.plugin_id: headless})
    with pytest.raises(FrameworkError, match="plugin_data_installation_unavailable"):
        store.provision(actor, headless)
    for supplied in (replace(actor, core_admin=False), replace(actor, registration_revision=1),
                     replace(actor, workspace_id="other")):
        live_actor[0] = supplied
        with pytest.raises(FrameworkError, match="plugin_data_access_denied"):
            store.provision(actor, row)
    with pytest.raises(FrameworkError, match="plugin_data_access_denied"):
        store.provision(live_actor[0], row)
    assert not (catalog.root / "workspaces").exists()


@pytest.mark.parametrize("target", ["", "../outside", "drafts/../outside", "/outside", "C:outside", "drafts\\out",
                                    "drafts//out", "drafts/.", "drafts/CON.txt", "drafts/tail.", "drafts/stream:ads",
                                    "YS~1", ".YICHEN-PLUGIN-WRITE-fake.tmp"])
def test_workspace_rejects_nonportable_or_outside_paths(storage, target):
    catalog, actor, row, store, _ = storage
    store.provision(actor, row)
    with pytest.raises(FrameworkError, match="plugin_data_path_invalid"):
        store.write(actor, row, target, b"private")
    assert list(_workspace(catalog).iterdir()) == []


def test_workspace_rejects_linked_files_and_existing_oversized_data(storage):
    catalog, actor, row, store, _ = storage
    store.provision(actor, row)
    workspace = _workspace(catalog)
    outside = catalog.root.parent / "outside.txt"
    outside.write_bytes(b"untouched")
    os.link(outside, workspace / "alias.txt")
    for operation in (lambda: store.read(actor, row, "alias.txt"),
                      lambda: store.write(actor, row, "alias.txt", b"overwrite")):
        with pytest.raises(FrameworkError, match="plugin_data_unavailable"):
            operation()
    assert outside.read_bytes() == b"untouched"
    large = b"a" * (MAX_PLUGIN_DATA_BYTES + 1)
    with pytest.raises(FrameworkError, match="plugin_data_size_invalid"):
        store.write(actor, row, "large.txt", large)
    (workspace / "large.txt").write_bytes(large)
    with pytest.raises(FrameworkError, match="plugin_data_size_invalid"):
        store.read(actor, row, "large.txt")


def _redirect(link, outside):
    try:
        link.symlink_to(outside, target_is_directory=True)
    except OSError:
        if os.name != "nt" or subprocess.run(
            ["cmd", "/d", "/c", "mklink", "/J", str(link), str(outside)], capture_output=True,
        ).returncode:
            pytest.skip("directory redirect is unavailable")


def test_workspace_rejects_redirected_descendant_and_namespace(storage):
    catalog, actor, row, store, _ = storage
    store.provision(actor, row)
    workspace = _workspace(catalog)
    outside = catalog.root.parent / "outside"
    outside.mkdir()
    (outside / "secret.txt").write_bytes(b"untouched")
    _redirect(workspace / "shortcut", outside)
    with pytest.raises(FrameworkError, match="plugin_data_unavailable"):
        store.read(actor, row, "shortcut/secret.txt")
    with pytest.raises(FrameworkError, match="plugin_data_unavailable"):
        store.write(actor, row, "shortcut/subdir/new.txt", b"overwrite")

    workspace.rename(workspace.with_name("retained"))
    _redirect(workspace, outside)
    with pytest.raises(FrameworkError, match="plugin_data_unavailable"):
        store.provision(actor, row)
    assert [child.name for child in outside.iterdir()] == ["secret.txt"]
    assert (outside / "secret.txt").read_bytes() == b"untouched"


def test_failed_publication_retains_original_data(storage, monkeypatch):
    catalog, actor, row, store, _ = storage
    store.provision(actor, row)
    store.write(actor, row, "draft.txt", b"original")

    def fail(*args, **kwargs):
        raise PermissionError("destination busy")

    with monkeypatch.context() as patch:
        patch.setattr(os, "replace", fail)
        with pytest.raises(FrameworkError, match="plugin_data_unavailable"):
            store.write(actor, row, "draft.txt", b"new")
    assert store.read(actor, row, "draft.txt") == b"original"
    assert [child.name for child in _workspace(catalog).iterdir()] == ["draft.txt"]
