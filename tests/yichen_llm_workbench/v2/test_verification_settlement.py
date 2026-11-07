from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.yichen_llm_workbench.v2.verification_settlement import (
    LaneEvidence,
    VerificationSettlementError,
    settle_verification_evidence,
)


_LAYERS = ("semantic", "durable", "recovery", "native_serial")
_INFRA_NODE = "test_verification_architecture.py::test_catalog"


def _node(layer: str, suffix: str = "") -> dict[str, object]:
    file_stem = layer + suffix
    invariant_id = f"inv_{file_stem}"
    return {
        "nodeid": f"test_{file_stem}.py::test_{file_stem}",
        "module_file": f"test_{file_stem}.py",
        "module_kind": "product",
        "infrastructure": False,
        "module_primary_layer": layer,
        "effective_layer": layer,
        "invariant_ids": [invariant_id],
        "matrix_role": "authority",
        "risk_areas": ["G1"],
        "concurrency": "serial_process_global" if layer == "native_serial" else "isolated_root",
        "static_skip_reasons": [],
        "static_xfail_reasons": [],
        "shard_selected": None,
        "selected": True,
    }


def _all_nodes() -> list[dict[str, object]]:
    nodes = [_node(layer) for layer in _LAYERS]
    nodes.append(_node("recovery", "_extra"))
    nodes.append(_node("native_serial", "_extra"))
    nodes.append(
        {
            "nodeid": _INFRA_NODE,
            "module_file": "test_verification_architecture.py",
            "module_kind": "infrastructure",
            "infrastructure": True,
            "module_primary_layer": "semantic",
            "effective_layer": "semantic",
            "invariant_ids": [],
            "matrix_role": "characterization",
            "risk_areas": ["G1"],
            "concurrency": "parallel_safe",
            "static_skip_reasons": [],
            "static_xfail_reasons": [],
            "shard_selected": None,
            "selected": True,
        }
    )
    return nodes


def _write_json(path: Path, payload: object) -> None:
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def _write_jsonl(path: Path, events: list[dict[str, object]]) -> None:
    path.write_text(
        "".join(json.dumps(event, sort_keys=True) + "\n" for event in events),
        encoding="utf-8",
    )


def _read_jsonl(path: Path) -> list[dict[str, object]]:
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def _lane_nodes(layer: str) -> list[str]:
    nodeids = [f"test_{layer}.py::test_{layer}"]
    if layer in {"recovery", "native_serial"}:
        nodeids.append(f"test_{layer}_extra.py::test_{layer}_extra")
    if layer == "semantic":
        nodeids.append(_INFRA_NODE)
    return nodeids


def _fresh_events(
    *,
    parent_pid: int = 104,
    worker_pid: int = 801,
    base: int = 300,
    run_id: str = "fresh-1",
) -> list[dict[str, object]]:
    common = {
        "schema_version": "workbench-v2-fresh-process-evidence.v1",
        "run_id": run_id,
        "label": "synthetic fresh recovery",
        "parent_pid": parent_pid,
        "worker_pid": worker_pid,
    }
    return [
        {
            **common,
            "event": "fresh_process_start",
            "role": "parent",
            "expected_stages": ["started", "complete"],
            "time_ns": base + 1,
        },
        {
            **common,
            "event": "fresh_process_protocol",
            "role": "worker",
            "protocol_event": "stage",
            "stage": "started",
            "time_ns": base + 2,
        },
        {
            **common,
            "event": "fresh_process_protocol",
            "role": "worker",
            "protocol_event": "result",
            "stage": "complete",
            "time_ns": base + 3,
        },
        {
            **common,
            "event": "fresh_process_end",
            "role": "parent",
            "outcome": "passed",
            "exit_code": 0,
            "timeout": None,
            "failure": None,
            "last_stage": "complete",
            "ordered_stages": ["started", "complete"],
            "time_ns": base + 4,
        },
    ]


def _evidence(tmp_path: Path) -> tuple[Path, list[LaneEvidence]]:
    nodes = _all_nodes()
    core_invariants = [
        {
            "invariant_id": str(node["invariant_ids"][0]),
            "batch": "G1",
            "mechanism": "synthetic settlement authority",
            "authority_nodeids": [str(node["nodeid"])],
        }
        for node in nodes
        if not bool(node["infrastructure"])
    ]
    full_manifest = tmp_path / "full.json"
    _write_json(
        full_manifest,
        {
            "schema_version": "workbench-v2-verification-node-manifest.v1",
            "pytest_root": r"I:\v0\inventory\pytest",
            "temp_env": r"I:\v0\inventory\temp",
            "tmp_env": r"I:\v0\inventory\tmp",
            "deselected_layers": [],
            "allowed_product_skip_reasons": ["requires native Windows handles"],
            "allowed_product_skip_reason_prefixes": [
                "directory symlinks are unavailable:"
            ],
            "product_xfail_allowed": False,
            "core_invariants": core_invariants,
            "shard": None,
            "nodes": nodes,
        },
    )

    lanes: list[LaneEvidence] = []
    for lane_index, layer in enumerate(_LAYERS, start=1):
        base = 300 if layer == "native_serial" else 100
        root = rf"I:\v0\{layer}\pytest"
        temp_env = rf"I:\v0\{layer}\temp"
        tmp_env = rf"I:\v0\{layer}\tmp"
        manifest_path = tmp_path / f"{layer}-manifest.json"
        lane_manifest_nodes = [
            {**node, "selected": node["effective_layer"] == layer} for node in nodes
        ]
        _write_json(
            manifest_path,
            {
                "schema_version": "workbench-v2-verification-node-manifest.v1",
                "pytest_root": root,
                "lane_id": layer,
                "temp_env": temp_env,
                "tmp_env": tmp_env,
                "isolated_lane_required": True,
                "deselected_layers": sorted(set(_LAYERS).difference({layer})),
                "core_invariants": core_invariants,
                "shard": None,
                "nodes": lane_manifest_nodes,
            },
        )
        progress_path = tmp_path / f"{layer}-progress.jsonl"
        pid = 100 + lane_index
        events: list[dict[str, object]] = [
            {
                "event": "session_start",
                "pid": pid,
                "root": root,
                "lane_id": layer,
                "temp_env": temp_env,
                "tmp_env": tmp_env,
                "isolated_lane_required": True,
                "shard": None,
                "time_ns": base,
            }
        ]
        for node_index, nodeid in enumerate(_lane_nodes(layer), start=1):
            module_file = nodeid.split("::", 1)[0]
            node_metadata = next(
                node for node in nodes if node["nodeid"] == nodeid
            )
            events.extend(
                [
                    {
                        "event": "node_start",
                        "nodeid": nodeid,
                        "module_file": module_file,
                        "module_primary_layer": layer,
                        "effective_layer": layer,
                        "invariant_ids": node_metadata["invariant_ids"],
                        "matrix_role": node_metadata["matrix_role"],
                        "pid": pid,
                        "root": root,
                        "lane_id": layer,
                        "temp_env": temp_env,
                        "tmp_env": tmp_env,
                        "shard": None,
                        "time_ns": base + node_index * 10,
                    },
                    {
                        "event": "node_end",
                        "nodeid": nodeid,
                        "module_file": module_file,
                        "module_primary_layer": layer,
                        "effective_layer": layer,
                        "invariant_ids": node_metadata["invariant_ids"],
                        "matrix_role": node_metadata["matrix_role"],
                        "pid": pid,
                        "root": root + rf"\case-{node_index}",
                        "lane_id": layer,
                        "temp_env": temp_env,
                        "tmp_env": tmp_env,
                        "shard": None,
                        "duration_ns": 2,
                        "outcome": "passed",
                        "phase_outcomes": {
                            "setup": "passed",
                            "call": "passed",
                            "teardown": "passed",
                        },
                        "phase_duration_ns": {
                            "setup": 1,
                            "call": 1,
                            "teardown": 1,
                        },
                        "skip_reasons": {},
                        "xfail_reasons": {},
                        "phase_failure_summaries": {},
                        "time_ns": base + node_index * 10 + 2,
                    },
                ]
            )
        events.append(
            {
                "event": "session_end",
                "pid": pid,
                "root": root,
                "lane_id": layer,
                "temp_env": temp_env,
                "tmp_env": tmp_env,
                "isolated_lane_required": True,
                "exitstatus": 0,
                "shard": None,
                "time_ns": base + 80,
            }
        )
        _write_jsonl(progress_path, events)
        fresh_path = None
        if layer == "native_serial":
            fresh_path = tmp_path / "native-fresh.jsonl"
            _write_jsonl(fresh_path, _fresh_events(parent_pid=pid, base=base))
        lanes.append(
            LaneEvidence(
                layer=layer,
                node_manifest=manifest_path,
                progress_jsonl=progress_path,
                fresh_process_jsonl=fresh_path,
            )
        )
    return full_manifest, lanes


def _shard_layer(
    tmp_path: Path,
    lanes: list[LaneEvidence],
    *,
    layer: str,
) -> list[LaneEvidence]:
    original = next(lane for lane in lanes if lane.layer == layer)
    source_manifest = json.loads(original.node_manifest.read_text(encoding="utf-8"))
    source_events = _read_jsonl(original.progress_jsonl)
    layer_nodes = sorted(
        str(node["nodeid"])
        for node in source_manifest["nodes"]
        if node["effective_layer"] == layer
    )
    shards: list[LaneEvidence] = []
    for index in range(2):
        shard = {
            "strategy": "sorted_nodeid_round_robin_v1",
            "layer": layer,
            "count": 2,
            "index": index,
        }
        selected = {
            nodeid
            for position, nodeid in enumerate(layer_nodes)
            if position % 2 == index
        }
        lane_id = f"{layer}-{index}"
        root = rf"I:\v0\{lane_id}\pytest"
        temp_env = rf"I:\v0\{lane_id}\temp"
        tmp_env = rf"I:\v0\{lane_id}\tmp"
        manifest = json.loads(json.dumps(source_manifest))
        manifest.update(
            {
                "lane_id": lane_id,
                "pytest_root": root,
                "temp_env": temp_env,
                "tmp_env": tmp_env,
                "shard": shard,
            }
        )
        for node in manifest["nodes"]:
            node["shard_selected"] = node["nodeid"] in selected
            node["selected"] = node["nodeid"] in selected
        manifest_path = tmp_path / f"{lane_id}-manifest.json"
        _write_json(manifest_path, manifest)

        events: list[dict[str, object]] = []
        time_shift = index * 100 if layer == "native_serial" else 0
        pid = (310 if layer == "native_serial" else 210) + index
        for source in source_events:
            nodeid = source.get("nodeid")
            if nodeid is not None and nodeid not in selected:
                continue
            event = dict(source)
            event.update(
                {
                    "pid": pid,
                    "lane_id": lane_id,
                    "temp_env": temp_env,
                    "tmp_env": tmp_env,
                    "shard": shard,
                }
            )
            if isinstance(event.get("time_ns"), int):
                event["time_ns"] = int(event["time_ns"]) + time_shift
            event["root"] = (
                root + rf"\case-{index}"
                if event.get("event") == "node_end"
                else root
            )
            events.append(event)
        progress_path = tmp_path / f"{lane_id}-progress.jsonl"
        _write_jsonl(progress_path, events)
        fresh_path = None
        if layer == "native_serial":
            fresh_path = tmp_path / f"{lane_id}-fresh.jsonl"
            session_start = next(
                event for event in events if event.get("event") == "session_start"
            )
            _write_jsonl(
                fresh_path,
                _fresh_events(
                    parent_pid=pid,
                    worker_pid=810 + index,
                    base=int(session_start["time_ns"]),
                    run_id=f"fresh-{lane_id}",
                ),
            )
        shards.append(
            LaneEvidence(
                layer=layer,
                node_manifest=manifest_path,
                progress_jsonl=progress_path,
                fresh_process_jsonl=fresh_path,
            )
        )
    return [lane for lane in lanes if lane.layer != layer] + shards


def _settle(full_manifest: Path, lanes: list[LaneEvidence]):
    return settle_verification_evidence(
        full_node_manifest=full_manifest,
        lanes=lanes,
        approved_infrastructure_nodeids=(_INFRA_NODE,),
    )


def test_settlement_accepts_one_exact_isolated_partition(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)

    result = _settle(full_manifest, lanes)

    assert result.expected_product_nodes == 6
    assert result.approved_infrastructure_nodes == 1
    assert result.completed_nodes == 7
    assert result.completed_authority_nodes == 6
    assert len(result.covered_invariants) == 6
    assert result.skipped_nodes == ()
    assert result.fresh_process_runs == 1


def test_settlement_accepts_optional_immediate_phase_events(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = _read_jsonl(durable.progress_jsonl)
    node_start = next(event for event in events if event.get("event") == "node_start")
    node_end_index = next(
        index for index, event in enumerate(events) if event.get("event") == "node_end"
    )
    node_end = events[node_end_index]
    phase_events = []
    for phase in ("setup", "call", "teardown"):
        phase_event = dict(node_start)
        phase_event.update(
            {
                "event": "phase_end",
                "phase": phase,
                "outcome": node_end["phase_outcomes"][phase],
                "duration_ns": node_end["phase_duration_ns"][phase],
                "skip_reason": None,
                "xfail_reason": None,
                "failure_traceback": None,
                "time_ns": node_end["time_ns"],
            }
        )
        phase_events.append(phase_event)
    events[node_end_index:node_end_index] = phase_events
    _write_jsonl(durable.progress_jsonl, events)

    result = _settle(full_manifest, lanes)

    assert result.completed_nodes == 7


def test_settlement_rejects_phase_event_that_disagrees_with_node_end(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = _read_jsonl(durable.progress_jsonl)
    node_start = next(event for event in events if event.get("event") == "node_start")
    node_end_index = next(
        index for index, event in enumerate(events) if event.get("event") == "node_end"
    )
    phase_event = dict(node_start)
    phase_event.update(
        {
            "event": "phase_end",
            "phase": "call",
            "outcome": "passed",
            "duration_ns": 999,
            "skip_reason": None,
            "xfail_reason": None,
            "failure_traceback": None,
            "time_ns": events[node_end_index]["time_ns"],
        }
    )
    events.insert(node_end_index, phase_event)
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(
        VerificationSettlementError,
        match="phase_end duration for call differs from node_end",
    ):
        _settle(full_manifest, lanes)


def test_settlement_accepts_complete_deterministic_same_layer_shards(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    lanes = _shard_layer(tmp_path, lanes, layer="recovery")

    result = _settle(full_manifest, lanes)

    assert result.completed_nodes == 7
    assert {key for key in result.lane_intervals_ns if key.startswith("recovery-")} == {
        "recovery-0",
        "recovery-1",
    }

    native_root = tmp_path / "native-shards"
    native_root.mkdir()
    native_manifest, native_lanes = _evidence(native_root)
    native_lanes = _shard_layer(
        native_root,
        native_lanes,
        layer="native_serial",
    )

    native_result = _settle(native_manifest, native_lanes)

    assert native_result.completed_nodes == 7
    assert native_result.fresh_process_runs == 2
    assert {
        key
        for key in native_result.lane_intervals_ns
        if key.startswith("native_serial-")
    } == {"native_serial-0", "native_serial-1"}


def test_settlement_rejects_incomplete_shard_index_set(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    lanes = _shard_layer(tmp_path, lanes, layer="recovery")
    lanes = [
        lane
        for lane in lanes
        if lane.layer != "recovery"
        or lane.node_manifest.name.endswith("0-manifest.json")
    ]

    with pytest.raises(VerificationSettlementError, match="shard indexes/count are incomplete"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_same_layer_shard_node_intersection(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    lanes = _shard_layer(tmp_path, lanes, layer="recovery")
    recovery_zero = next(
        lane for lane in lanes if lane.node_manifest.name.endswith("0-manifest.json")
    )
    recovery_one = next(
        lane for lane in lanes if lane.node_manifest.name.endswith("1-manifest.json")
    )
    zero_manifest = json.loads(recovery_zero.node_manifest.read_text(encoding="utf-8"))
    duplicate_nodeid = next(
        str(node["nodeid"]) for node in zero_manifest["nodes"] if node["selected"]
    )
    one_manifest = json.loads(recovery_one.node_manifest.read_text(encoding="utf-8"))
    duplicate_node = next(
        node for node in one_manifest["nodes"] if node["nodeid"] == duplicate_nodeid
    )
    duplicate_node["selected"] = True
    duplicate_node["shard_selected"] = True
    _write_json(recovery_one.node_manifest, one_manifest)

    with pytest.raises(VerificationSettlementError, match="shard node intersections"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_a_missing_node(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = [
        event
        for event in _read_jsonl(durable.progress_jsonl)
        if event.get("nodeid") != "test_durable.py::test_durable"
    ]
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="completed node set is wrong"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_a_duplicate_node_end(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    recovery = next(lane for lane in lanes if lane.layer == "recovery")
    events = _read_jsonl(recovery.progress_jsonl)
    duplicate = next(event for event in events if event.get("event") == "node_end")
    events.insert(-1, duplicate)
    _write_jsonl(recovery.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="node_end count"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_passed_node_without_teardown_phase(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = _read_jsonl(durable.progress_jsonl)
    node_end = next(event for event in events if event.get("event") == "node_end")
    node_end["phase_outcomes"].pop("teardown")
    node_end["phase_duration_ns"].pop("teardown")
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="complete phase closure"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_authority_metadata_drift(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = _read_jsonl(durable.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_durable.py::test_durable":
            event["matrix_role"] = "complementary"
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="matrix role changed"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_lane_without_isolation_guard(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    manifest = json.loads(durable.node_manifest.read_text(encoding="utf-8"))
    manifest["isolated_lane_required"] = False
    _write_json(durable.node_manifest, manifest)

    with pytest.raises(VerificationSettlementError, match="isolated-lane"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_node_intersection_between_lanes(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    recovery = next(lane for lane in lanes if lane.layer == "recovery")
    events = _read_jsonl(recovery.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_recovery.py::test_recovery":
            event["nodeid"] = "test_durable.py::test_durable"
            event["module_file"] = "test_durable.py"
    _write_jsonl(recovery.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="lane node intersections"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_overlapping_lane_roots(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    durable = next(lane for lane in lanes if lane.layer == "durable")
    semantic_manifest = json.loads(semantic.node_manifest.read_text(encoding="utf-8"))
    durable_manifest = json.loads(durable.node_manifest.read_text(encoding="utf-8"))
    for key in ("pytest_root", "temp_env", "tmp_env"):
        durable_manifest[key] = semantic_manifest[key]
    _write_json(durable.node_manifest, durable_manifest)
    events = _read_jsonl(durable.progress_jsonl)
    for event in events:
        if "root" in event:
            event["root"] = semantic_manifest["pytest_root"]
        if "temp_env" in event:
            event["temp_env"] = semantic_manifest["temp_env"]
        if "tmp_env" in event:
            event["tmp_env"] = semantic_manifest["tmp_env"]
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="identifiers overlap"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_native_session_time_overlap(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    native = next(lane for lane in lanes if lane.layer == "native_serial")
    events = _read_jsonl(native.progress_jsonl)
    for event in events:
        if event.get("event") == "session_start":
            event["time_ns"] = 150
        elif event.get("event") == "session_end":
            event["time_ns"] = 250
    _write_jsonl(native.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="native_serial.*overlaps"):
        _settle(full_manifest, lanes)

    shard_root = tmp_path / "native-shard-overlap"
    shard_root.mkdir()
    shard_manifest, shard_lanes = _evidence(shard_root)
    shard_lanes = _shard_layer(
        shard_root,
        shard_lanes,
        layer="native_serial",
    )
    native_shards = sorted(
        (lane for lane in shard_lanes if lane.layer == "native_serial"),
        key=lambda lane: lane.node_manifest.name,
    )
    second = native_shards[1]
    progress_events = _read_jsonl(second.progress_jsonl)
    for event in progress_events:
        event["time_ns"] = int(event["time_ns"]) - 100
    _write_jsonl(second.progress_jsonl, progress_events)
    assert second.fresh_process_jsonl is not None
    fresh_events = _read_jsonl(second.fresh_process_jsonl)
    for event in fresh_events:
        event["time_ns"] = int(event["time_ns"]) - 100
    _write_jsonl(second.fresh_process_jsonl, fresh_events)

    with pytest.raises(VerificationSettlementError, match="native_serial.*overlaps"):
        _settle(shard_manifest, shard_lanes)


def test_settlement_locates_a_session_without_end(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    recovery = next(lane for lane in lanes if lane.layer == "recovery")
    events = [
        event
        for event in _read_jsonl(recovery.progress_jsonl)
        if event.get("event") != "session_end"
    ]
    _write_jsonl(recovery.progress_jsonl, events)

    with pytest.raises(
        VerificationSettlementError,
        match="lane recovery must have exactly one session_end.*last_node",
    ):
        _settle(full_manifest, lanes)


def test_settlement_rejects_skip_without_reason(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    events = _read_jsonl(semantic.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_semantic.py::test_semantic" and event.get(
            "event"
        ) == "node_end":
            event["outcome"] = "skipped"
            event["phase_outcomes"] = {
                "setup": "passed",
                "call": "skipped",
                "teardown": "passed",
            }
            event["skip_reasons"] = {}
    _write_jsonl(semantic.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="has no recorded reason"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_unapproved_skip_reason(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    events = _read_jsonl(semantic.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_semantic.py::test_semantic" and event.get(
            "event"
        ) == "node_end":
            event["outcome"] = "skipped"
            event["phase_outcomes"] = {
                "setup": "passed",
                "call": "skipped",
                "teardown": "passed",
            }
            event["skip_reasons"] = {"call": "Skipped: arbitrary local excuse"}
    _write_jsonl(semantic.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="reason is not approved"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_allowed_skip_text_embedded_in_another_reason(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    events = _read_jsonl(semantic.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_semantic.py::test_semantic" and event.get(
            "event"
        ) == "node_end":
            event["outcome"] = "skipped"
            event["phase_outcomes"] = {
                "setup": "passed",
                "call": "skipped",
                "teardown": "passed",
            }
            event["skip_reasons"] = {
                "call": "Skipped: arbitrary excuse containing requires native Windows handles"
            }
    _write_jsonl(semantic.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="reason is not approved"):
        _settle(full_manifest, lanes)


def test_settlement_rejects_skip_reason_bound_to_the_wrong_phase(
    tmp_path: Path,
) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    events = _read_jsonl(semantic.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_semantic.py::test_semantic" and event.get(
            "event"
        ) == "node_end":
            event["outcome"] = "skipped"
            event["phase_outcomes"] = {
                "setup": "passed",
                "call": "skipped",
                "teardown": "passed",
            }
            event["skip_reasons"] = {
                "setup": "Skipped: requires native Windows handles"
            }
    _write_jsonl(semantic.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="wrong phase|do not match"):
        _settle(full_manifest, lanes)


def test_settlement_locates_node_failure_summary(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    durable = next(lane for lane in lanes if lane.layer == "durable")
    events = _read_jsonl(durable.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_durable.py::test_durable" and event.get(
            "event"
        ) == "node_end":
            event["outcome"] = "failed"
            event["phase_outcomes"] = {
                "setup": "passed",
                "call": "failed",
                "teardown": "passed",
            }
            event["phase_failure_summaries"] = {
                "call": "durable settlement mismatch"
            }
    _write_jsonl(durable.progress_jsonl, events)

    with pytest.raises(
        VerificationSettlementError,
        match="test_durable.*durable settlement mismatch",
    ):
        _settle(full_manifest, lanes)


def test_settlement_rejects_any_xfail_or_xpass_evidence(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    semantic = next(lane for lane in lanes if lane.layer == "semantic")
    events = _read_jsonl(semantic.progress_jsonl)
    for event in events:
        if event.get("nodeid") == "test_semantic.py::test_semantic" and event.get(
            "event"
        ) == "node_end":
            event["xfail_reasons"] = {"call": "not implemented"}
    _write_jsonl(semantic.progress_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="forbidden xfail/XPASS"):
        _settle(full_manifest, lanes)


def test_settlement_locates_fresh_worker_nonzero_exit(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    native = next(lane for lane in lanes if lane.layer == "native_serial")
    assert native.fresh_process_jsonl is not None
    events = _read_jsonl(native.fresh_process_jsonl)
    end = next(event for event in events if event.get("event") == "fresh_process_end")
    end["outcome"] = "nonzero_exit"
    end["exit_code"] = -1_073_741_819
    _write_jsonl(native.fresh_process_jsonl, events)

    with pytest.raises(
        VerificationSettlementError,
        match="fresh run fresh-1.*exit_code=-1073741819.*last_stage='complete'",
    ):
        _settle(full_manifest, lanes)


def test_settlement_rejects_fresh_worker_without_end_evidence(tmp_path: Path) -> None:
    full_manifest, lanes = _evidence(tmp_path)
    native = next(lane for lane in lanes if lane.layer == "native_serial")
    assert native.fresh_process_jsonl is not None
    events = [
        event
        for event in _read_jsonl(native.fresh_process_jsonl)
        if event.get("event") != "fresh_process_end"
    ]
    _write_jsonl(native.fresh_process_jsonl, events)

    with pytest.raises(VerificationSettlementError, match="fresh run fresh-1 is incomplete"):
        _settle(full_manifest, lanes)
