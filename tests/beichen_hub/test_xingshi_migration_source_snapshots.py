from __future__ import annotations

import hashlib
import json
import threading

import pytest

from core.beichen_hub.contracts import CapabilityKind, WorkModeSelectionSource
from core.beichen_hub.errors import HUB_XINGSHI_DESIGN_WORKSPACE_NOT_RUNNING, HubRuntimeError
from core.beichen_hub.prompting.persona_store import JsonPersonaStateStore
from core.beichen_hub.xingshi_graph.design_models import xsy_canonical_hash
from core.beichen_hub.xingshi_graph.design_store import XingshiDesignWorkspace


def test_design_capture_keeps_complete_history_without_mutating_source(tmp_path) -> None:
    source = tmp_path / "design.json"
    workspace = XingshiDesignWorkspace(source)
    workspace.start()
    try:
        with workspace._lock:
            current = workspace._state.published_graphs[-1]
            historical = current.model_copy(update={"graph_id": "xpub_" + "a" * 32, "version": 2})
            workspace._state = workspace._state.model_copy(update={
                "published_graphs": [historical, current],
                "revision": workspace._state.revision + 1,
            })
        workspace.register_runtime_binding(
            design_id="synthetic-design", binding_id="not-export-material",
            node_ids=[], runtime_ready=True,
        )
        before = source.read_bytes()
        snapshot = workspace.migration_snapshot()
        assert len(snapshot["state"]["published_graphs"]) == 2
        assert len(workspace.snapshot()["state"]["published_graphs"]) == 1
        assert snapshot["sha256"] == xsy_canonical_hash(snapshot["state"])
        assert snapshot["revision"] == snapshot["state"]["revision"]
        assert "not-export-material" not in json.dumps(snapshot)
        assert source.read_bytes() == before
        snapshot["state"]["published_graphs"].clear()
        assert len(workspace.migration_snapshot()["state"]["published_graphs"]) == 2
        assert workspace.health()["status"] == "healthy"
    finally:
        workspace.stop()
    with pytest.raises(HubRuntimeError) as stopped:
        workspace.migration_snapshot()
    assert stopped.value.code == HUB_XINGSHI_DESIGN_WORKSPACE_NOT_RUNNING


def test_persona_capture_is_static_and_normal_runtime_writes_continue(tmp_path) -> None:
    source = tmp_path / "persona.json"
    store = JsonPersonaStateStore(source)
    mode_id = store.list_work_modes()[0].mode_id
    store.switch_work_mode("synthetic-session", mode_id, source=WorkModeSelectionSource.USER_ACTION)
    store.set_capability_enabled(mode_id, CapabilityKind.TOOL, "synthetic.grant", False)
    before = source.read_bytes()
    payload, revision = store.migration_static_snapshot()
    assert "active_work_modes" not in payload
    assert all(set(mode) == {"mode_id", "title", "prompt"} for mode in payload["work_modes"])
    assert revision == hashlib.sha256(json.dumps(
        payload, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode()).hexdigest()
    assert revision == store.static_revision()
    assert source.read_bytes() == before

    errors: list[Exception] = []
    wrote = threading.Event()

    def write_runtime_state() -> None:
        try:
            for index in range(12):
                store.switch_work_mode(f"normal-{index}", mode_id, source=WorkModeSelectionSource.USER_ACTION)
            wrote.set()
        except Exception as error:
            errors.append(error)

    writer = threading.Thread(target=write_runtime_state, daemon=True)
    writer.start()
    for _ in range(12):
        captured, captured_revision = store.migration_static_snapshot()
        assert captured == payload
        assert captured_revision == revision
    writer.join(timeout=5)
    assert wrote.is_set() and not writer.is_alive() and not errors
    assert "normal-11" in store.snapshot().active_work_modes
    assert source.read_bytes() != before
