from __future__ import annotations

import json
from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path, PureWindowsPath


_NODE_MANIFEST_SCHEMA = "workbench-v2-verification-node-manifest.v1"
_FRESH_PROCESS_SCHEMA = "workbench-v2-fresh-process-evidence.v1"
_LAYERS = ("semantic", "durable", "recovery", "native_serial")


@dataclass(frozen=True, slots=True)
class LaneEvidence:
    layer: str
    node_manifest: Path
    progress_jsonl: Path
    fresh_process_jsonl: Path | None = None


@dataclass(frozen=True, slots=True)
class VerificationSettlement:
    expected_product_nodes: int
    approved_infrastructure_nodes: int
    completed_nodes: int
    completed_authority_nodes: int
    covered_invariants: tuple[str, ...]
    skipped_nodes: tuple[str, ...]
    fresh_process_runs: int
    lane_intervals_ns: Mapping[str, tuple[int, int]]


class VerificationSettlementError(AssertionError):
    def __init__(self, issues: Sequence[str]) -> None:
        self.issues = tuple(issues)
        numbered = "\n".join(
            f"{index}. {issue}" for index, issue in enumerate(self.issues, start=1)
        )
        super().__init__("Workbench v2 verification evidence did not settle:\n" + numbered)


@dataclass(slots=True)
class _SettledLane:
    layer: str
    lane_id: str
    selected_nodes: set[str]
    completed_nodes: set[str]
    skipped_nodes: set[str]
    identifiers: tuple[str, ...]
    interval_ns: tuple[int, int]
    fresh_process_runs: int
    shard: tuple[str, str, int, int] | None


class _MalformedEvidence(ValueError):
    pass


def settle_verification_evidence(
    *,
    full_node_manifest: Path,
    lanes: Sequence[LaneEvidence],
    approved_infrastructure_nodeids: Sequence[str] = (),
    approved_skip_reasons: Mapping[str, Sequence[str]] | None = None,
) -> VerificationSettlement:
    """Settle already-written lane evidence without starting or controlling pytest."""

    issues: list[str] = []
    approved_skips = approved_skip_reasons or {}
    try:
        full_payload = _read_json_object(full_node_manifest)
        full_nodes = _read_manifest_nodes(full_payload, source=full_node_manifest)
    except _MalformedEvidence as exc:
        raise VerificationSettlementError((str(exc),)) from exc

    if full_payload.get("schema_version") != _NODE_MANIFEST_SCHEMA:
        issues.append(
            f"full manifest has unsupported schema: {full_payload.get('schema_version')!r}"
        )
    if any(not bool(node.get("selected")) for node in full_nodes.values()):
        issues.append("full manifest is not complete: at least one v2 node is deselected")
    try:
        allowed_product_skip_reasons = _string_tuple(
            full_payload.get("allowed_product_skip_reasons"),
            "full manifest allowed_product_skip_reasons",
        )
        allowed_product_skip_prefixes = _string_tuple(
            full_payload.get("allowed_product_skip_reason_prefixes"),
            "full manifest allowed_product_skip_reason_prefixes",
        )
    except _MalformedEvidence as exc:
        raise VerificationSettlementError((str(exc),)) from exc
    if full_payload.get("product_xfail_allowed") is not False:
        issues.append("full manifest must explicitly prohibit product xfail")
    for nodeid, node in full_nodes.items():
        static_xfails = node.get("static_xfail_reasons")
        if static_xfails:
            issues.append(f"full manifest node {nodeid} declares xfail: {static_xfails!r}")

    product_nodes = {
        nodeid
        for nodeid, node in full_nodes.items()
        if not bool(node.get("infrastructure"))
    }
    infrastructure_nodes = set(full_nodes).difference(product_nodes)
    approved_infrastructure = set(approved_infrastructure_nodeids)
    unknown_infrastructure = approved_infrastructure.difference(infrastructure_nodes)
    if unknown_infrastructure:
        issues.append(
            "approved infrastructure nodeids are absent or not infrastructure: "
            + _display_nodes(unknown_infrastructure)
        )
    expected_nodes = product_nodes.union(
        approved_infrastructure.intersection(infrastructure_nodes)
    )
    authority_node_to_invariant = _core_authority_map(
        payload=full_payload,
        nodes=full_nodes,
        issues=issues,
    )
    unapproved_skip_nodes = set(approved_skips).difference(expected_nodes)
    if unapproved_skip_nodes:
        issues.append(
            "skip approvals reference nodes outside the settled set: "
            + _display_nodes(unapproved_skip_nodes)
        )

    lanes_by_layer: dict[str, list[LaneEvidence]] = defaultdict(list)
    seen_lane_objects: set[tuple[str, Path, Path]] = set()
    for lane in lanes:
        if lane.layer not in _LAYERS:
            issues.append(f"unknown verification lane: {lane.layer!r}")
            continue
        lane_key = (lane.layer, lane.node_manifest.resolve(), lane.progress_jsonl.resolve())
        if lane_key in seen_lane_objects:
            issues.append(f"duplicate lane evidence input: {lane.layer} {lane.progress_jsonl}")
            continue
        seen_lane_objects.add(lane_key)
        lanes_by_layer[lane.layer].append(lane)
    expected_layers = {
        str(full_nodes[nodeid].get("effective_layer")) for nodeid in expected_nodes
    }
    missing_layers = expected_layers.difference(lanes_by_layer)
    extra_layers = set(lanes_by_layer).difference(expected_layers)
    if missing_layers:
        issues.append("missing lanes: " + ", ".join(sorted(missing_layers)))
    if extra_layers:
        issues.append("unexpected lanes: " + ", ".join(sorted(extra_layers)))

    settled_lanes: list[_SettledLane] = []
    for layer in sorted(expected_layers.intersection(lanes_by_layer)):
        layer_expected = {
            nodeid
            for nodeid in expected_nodes
            if full_nodes[nodeid].get("effective_layer") == layer
        }
        settled_layer: list[_SettledLane] = []
        for lane in lanes_by_layer[layer]:
            try:
                settled_layer.append(
                    _settle_lane(
                        lane=lane,
                        full_nodes=full_nodes,
                        layer_expected_nodes=layer_expected,
                        approved_skip_reasons=approved_skips,
                        allowed_product_skip_reasons=allowed_product_skip_reasons,
                        allowed_product_skip_prefixes=allowed_product_skip_prefixes,
                        authority_node_to_invariant=authority_node_to_invariant,
                        expected_core_invariants=full_payload.get("core_invariants"),
                        issues=issues,
                    )
                )
            except _MalformedEvidence as exc:
                issues.append(str(exc))
        _check_layer_shards(
            layer=layer,
            lanes=settled_layer,
            expected_nodes=layer_expected,
            issues=issues,
        )
        settled_lanes.extend(settled_layer)

    _check_lane_node_partition(
        settled_lanes=settled_lanes,
        expected_nodes=expected_nodes,
        issues=issues,
    )
    _check_lane_identifier_isolation(settled_lanes=settled_lanes, issues=issues)
    _check_native_serial_interval(settled_lanes=settled_lanes, issues=issues)

    if issues:
        raise VerificationSettlementError(issues)

    return VerificationSettlement(
        expected_product_nodes=len(product_nodes),
        approved_infrastructure_nodes=len(approved_infrastructure),
        completed_nodes=sum(len(lane.completed_nodes) for lane in settled_lanes),
        completed_authority_nodes=len(authority_node_to_invariant),
        covered_invariants=tuple(sorted(set(authority_node_to_invariant.values()))),
        skipped_nodes=tuple(
            sorted(nodeid for lane in settled_lanes for nodeid in lane.skipped_nodes)
        ),
        fresh_process_runs=sum(lane.fresh_process_runs for lane in settled_lanes),
        lane_intervals_ns={lane.lane_id: lane.interval_ns for lane in settled_lanes},
    )


def _core_authority_map(
    *,
    payload: Mapping[str, object],
    nodes: Mapping[str, Mapping[str, object]],
    issues: list[str],
) -> dict[str, str]:
    raw_invariants = payload.get("core_invariants")
    if not isinstance(raw_invariants, list) or not raw_invariants:
        issues.append("full manifest has no core invariant catalog")
        return {}
    authority_node_to_invariant: dict[str, str] = {}
    seen_invariants: set[str] = set()
    for index, raw_invariant in enumerate(raw_invariants):
        if not isinstance(raw_invariant, dict):
            issues.append(f"core_invariants[{index}] must be an object")
            continue
        invariant_id = raw_invariant.get("invariant_id")
        authority_nodeids = raw_invariant.get("authority_nodeids")
        if not isinstance(invariant_id, str) or not invariant_id:
            issues.append(f"core_invariants[{index}] has invalid invariant_id")
            continue
        if invariant_id in seen_invariants:
            issues.append(f"core invariant is duplicated: {invariant_id}")
        seen_invariants.add(invariant_id)
        if not isinstance(authority_nodeids, list) or not authority_nodeids:
            issues.append(f"core invariant {invariant_id} has no authority nodes")
            continue
        for nodeid in authority_nodeids:
            if not isinstance(nodeid, str) or not nodeid:
                issues.append(f"core invariant {invariant_id} has invalid authority node")
                continue
            previous = authority_node_to_invariant.get(nodeid)
            if previous is not None:
                issues.append(
                    f"authority node {nodeid} is shared by {previous} and {invariant_id}"
                )
                continue
            authority_node_to_invariant[nodeid] = invariant_id
            node = nodes.get(nodeid)
            if node is None:
                issues.append(
                    f"core invariant {invariant_id} authority node is absent: {nodeid}"
                )
            elif bool(node.get("infrastructure")):
                issues.append(
                    f"core invariant {invariant_id} authority node is infrastructure: {nodeid}"
                )
            elif node.get("matrix_role") != "authority" or node.get(
                "invariant_ids"
            ) != [invariant_id]:
                issues.append(
                    f"core invariant {invariant_id} authority metadata is wrong: {nodeid}"
                )
    unexpected_authorities = {
        nodeid
        for nodeid, node in nodes.items()
        if node.get("matrix_role") == "authority"
        and nodeid not in authority_node_to_invariant
    }
    if unexpected_authorities:
        issues.append(
            "manifest has authority nodes outside the core invariant catalog: "
            + _display_nodes(unexpected_authorities)
        )
    return authority_node_to_invariant


def _settle_lane(
    *,
    lane: LaneEvidence,
    full_nodes: Mapping[str, Mapping[str, object]],
    layer_expected_nodes: set[str],
    approved_skip_reasons: Mapping[str, Sequence[str]],
    allowed_product_skip_reasons: tuple[str, ...],
    allowed_product_skip_prefixes: tuple[str, ...],
    authority_node_to_invariant: Mapping[str, str],
    expected_core_invariants: object,
    issues: list[str],
) -> _SettledLane:
    manifest = _read_json_object(lane.node_manifest)
    manifest_nodes = _read_manifest_nodes(manifest, source=lane.node_manifest)
    if manifest.get("schema_version") != _NODE_MANIFEST_SCHEMA:
        issues.append(
            f"lane {lane.layer} manifest has unsupported schema: "
            f"{manifest.get('schema_version')!r}"
        )
    if manifest.get("core_invariants") != expected_core_invariants:
        issues.append(f"lane {lane.layer} core invariant catalog differs from full manifest")
    if manifest.get("isolated_lane_required") is not True:
        issues.append(f"lane {lane.layer} did not enable the isolated-lane runtime guard")
    if set(manifest_nodes) != set(full_nodes):
        missing = set(full_nodes).difference(manifest_nodes)
        added = set(manifest_nodes).difference(full_nodes)
        issues.append(
            f"lane {lane.layer} collection differs from full manifest; "
            f"missing={_display_nodes(missing)}, added={_display_nodes(added)}"
        )
    for nodeid in set(manifest_nodes).intersection(full_nodes):
        lane_node = manifest_nodes[nodeid]
        full_node = full_nodes[nodeid]
        for field in (
            "module_file",
            "infrastructure",
            "module_primary_layer",
            "effective_layer",
            "invariant_ids",
            "matrix_role",
            "risk_areas",
            "concurrency",
        ):
            if lane_node.get(field) != full_node.get(field):
                issues.append(
                    f"lane {lane.layer} node {nodeid} changed manifest field {field}"
                )
    selected = {
        nodeid for nodeid, node in manifest_nodes.items() if bool(node.get("selected"))
    }
    unexpected_selected = selected.difference(layer_expected_nodes)
    if unexpected_selected:
        issues.append(
            f"lane {lane.layer} selects nodes outside its settled layer: "
            f"{_display_nodes(unexpected_selected)}"
        )
    if not selected:
        issues.append(f"lane {lane.layer} selects no nodes")
    deselected_layers = manifest.get("deselected_layers")
    expected_deselected = sorted(set(_LAYERS).difference({lane.layer}))
    if deselected_layers != expected_deselected:
        issues.append(
            f"lane {lane.layer} deselected_layers={deselected_layers!r}; "
            f"expected {expected_deselected!r}"
        )

    events = _read_jsonl_objects(lane.progress_jsonl)
    starts = [event for event in events if event.get("event") == "session_start"]
    ends = [event for event in events if event.get("event") == "session_end"]
    unknown_events = [
        event.get("event")
        for event in events
        if event.get("event")
        not in {
            "session_start",
            "session_end",
            "node_start",
            "phase_end",
            "node_end",
        }
    ]
    if unknown_events:
        issues.append(
            f"lane {lane.layer} progress has unknown events: {unknown_events!r}"
        )
    if len(starts) != 1:
        raise _MalformedEvidence(
            f"lane {lane.layer} must have exactly one session_start; found {len(starts)}"
        )
    if len(ends) != 1:
        last_event = events[-1].get("event") if events else None
        last_node = next(
            (
                str(event.get("nodeid"))
                for event in reversed(events)
                if event.get("nodeid")
            ),
            None,
        )
        raise _MalformedEvidence(
            f"lane {lane.layer} must have exactly one session_end; found {len(ends)}; "
            f"last_event={last_event!r}, last_node={last_node!r}"
        )
    session_start = starts[0]
    session_end = ends[0]
    start_ns = _positive_int(session_start.get("time_ns"), "session_start.time_ns")
    end_ns = _positive_int(session_end.get("time_ns"), "session_end.time_ns")
    if end_ns < start_ns:
        issues.append(f"lane {lane.layer} session_end precedes session_start")
    if session_end.get("exitstatus") != 0:
        issues.append(
            f"lane {lane.layer} pytest exited abnormally with status "
            f"{session_end.get('exitstatus')!r}"
        )

    lane_id, root, temp_env, tmp_env = _lane_identifiers(
        lane=lane,
        manifest=manifest,
        session_start=session_start,
        session_end=session_end,
        issues=issues,
    )
    shard = _lane_shard(
        lane=lane,
        manifest=manifest,
        session_start=session_start,
        session_end=session_end,
        issues=issues,
    )
    for nodeid, node in manifest_nodes.items():
        if node.get("effective_layer") != lane.layer:
            continue
        shard_selected = node.get("shard_selected")
        expected_shard_selected = None if shard is None else nodeid in selected
        if shard_selected is not expected_shard_selected:
            issues.append(
                f"lane {lane.layer} node {nodeid} shard_selected={shard_selected!r}; "
                f"expected {expected_shard_selected!r}"
            )
    session_pid = _positive_int(session_start.get("pid"), "session_start.pid")
    if session_end.get("pid") != session_pid:
        issues.append(
            f"lane {lane.layer} session PID changed: "
            f"{session_pid!r} -> {session_end.get('pid')!r}"
        )

    node_starts = [event for event in events if event.get("event") == "node_start"]
    phase_ends = [event for event in events if event.get("event") == "phase_end"]
    node_ends = [event for event in events if event.get("event") == "node_end"]
    start_counts = Counter(_nodeid(event, lane.layer) for event in node_starts)
    end_counts = Counter(_nodeid(event, lane.layer) for event in node_ends)
    for nodeid, count in sorted(start_counts.items()):
        if count != 1:
            issues.append(f"lane {lane.layer} node_start count for {nodeid} is {count}")
    for nodeid, count in sorted(end_counts.items()):
        if count != 1:
            issues.append(f"lane {lane.layer} node_end count for {nodeid} is {count}")

    actual_starts = set(start_counts)
    actual_ends = set(end_counts)
    if actual_starts != actual_ends:
        issues.append(
            f"lane {lane.layer} node start/end mismatch; "
            f"without_end={_display_nodes(actual_starts.difference(actual_ends))}, "
            f"without_start={_display_nodes(actual_ends.difference(actual_starts))}"
        )
    if actual_ends != selected:
        issues.append(
            f"lane {lane.layer} completed node set is wrong; "
            f"missing={_display_nodes(selected.difference(actual_ends))}, "
            f"unexpected={_display_nodes(actual_ends.difference(selected))}"
        )

    start_by_node = {
        _nodeid(event, lane.layer): event for event in node_starts
    }
    phases_by_node: dict[str, dict[str, Mapping[str, object]]] = {}
    for event in phase_ends:
        nodeid = _nodeid(event, lane.layer)
        phase = event.get("phase")
        if nodeid not in selected:
            issues.append(
                f"lane {lane.layer} phase_end references unselected node {nodeid}"
            )
        if phase not in {"setup", "call", "teardown"}:
            issues.append(
                f"lane {lane.layer} node {nodeid} has invalid phase_end phase {phase!r}"
            )
            continue
        node_phases = phases_by_node.setdefault(nodeid, {})
        if phase in node_phases:
            issues.append(
                f"lane {lane.layer} node {nodeid} has duplicate phase_end for {phase}"
            )
        node_phases[str(phase)] = event
        event_time_ns = _positive_int(
            event.get("time_ns"),
            f"lane {lane.layer} node {nodeid} phase {phase} time_ns",
        )
        if not start_ns <= event_time_ns <= end_ns:
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} time is outside "
                "session interval"
            )
        duration_ns = event.get("duration_ns")
        if (
            not isinstance(duration_ns, int)
            or isinstance(duration_ns, bool)
            or duration_ns < 0
        ):
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} has invalid "
                f"duration_ns {duration_ns!r}"
            )
        if event.get("outcome") not in {"passed", "failed", "skipped"}:
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} has invalid outcome "
                f"{event.get('outcome')!r}"
            )
        expected = full_nodes.get(nodeid)
        if expected is not None:
            _check_node_identity(
                lane=lane,
                event=event,
                expected=expected,
                session_pid=session_pid,
                lane_id=lane_id,
                root=root,
                temp_env=temp_env,
                tmp_env=tmp_env,
                shard=shard,
                authority_node_to_invariant=authority_node_to_invariant,
                issues=issues,
            )
        _check_phase_failure_traceback(
            lane=lane,
            event=event,
            nodeid=nodeid,
            phase=str(phase),
            issues=issues,
        )
    skipped_nodes: set[str] = set()
    for event in node_ends:
        nodeid = _nodeid(event, lane.layer)
        event_time_ns = _positive_int(
            event.get("time_ns"), f"lane {lane.layer} node {nodeid} end time_ns"
        )
        if not start_ns <= event_time_ns <= end_ns:
            issues.append(
                f"lane {lane.layer} node {nodeid} end time is outside session interval"
            )
        duration_ns = event.get("duration_ns")
        if (
            not isinstance(duration_ns, int)
            or isinstance(duration_ns, bool)
            or duration_ns < 0
        ):
            issues.append(
                f"lane {lane.layer} node {nodeid} has invalid duration_ns "
                f"{duration_ns!r}"
            )
        expected = full_nodes.get(nodeid)
        if expected is None:
            continue
        _check_node_identity(
            lane=lane,
            event=event,
            expected=expected,
            session_pid=session_pid,
            lane_id=lane_id,
            root=root,
            temp_env=temp_env,
            tmp_env=tmp_env,
            shard=shard,
            authority_node_to_invariant=authority_node_to_invariant,
            issues=issues,
        )
        start_event = start_by_node.get(nodeid)
        if start_event is not None:
            start_time_ns = _positive_int(
                start_event.get("time_ns"),
                f"lane {lane.layer} node {nodeid} start time_ns",
            )
            if not start_ns <= start_time_ns <= end_ns:
                issues.append(
                    f"lane {lane.layer} node {nodeid} start time is outside session interval"
                )
            _check_node_identity(
                lane=lane,
                event=start_event,
                expected=expected,
                session_pid=session_pid,
                lane_id=lane_id,
                root=root,
                temp_env=temp_env,
                tmp_env=tmp_env,
                shard=shard,
                authority_node_to_invariant=authority_node_to_invariant,
                issues=issues,
            )
            if event_time_ns < start_time_ns:
                issues.append(f"lane {lane.layer} node_end precedes node_start: {nodeid}")
        _check_node_outcome(
            lane=lane,
            event=event,
            infrastructure=bool(expected.get("infrastructure")),
            approved_skip_reasons=approved_skip_reasons,
            allowed_product_skip_reasons=allowed_product_skip_reasons,
            allowed_product_skip_prefixes=allowed_product_skip_prefixes,
            skipped_nodes=skipped_nodes,
            issues=issues,
        )
        for phase, phase_event in phases_by_node.get(nodeid, {}).items():
            phase_outcomes = event.get("phase_outcomes")
            phase_durations = event.get("phase_duration_ns")
            if not isinstance(phase_outcomes, dict) or phase_outcomes.get(
                phase
            ) != phase_event.get("outcome"):
                issues.append(
                    f"lane {lane.layer} node {nodeid} phase_end outcome for {phase} "
                    "differs from node_end"
                )
            if not isinstance(phase_durations, dict) or phase_durations.get(
                phase
            ) != phase_event.get("duration_ns"):
                issues.append(
                    f"lane {lane.layer} node {nodeid} phase_end duration for {phase} "
                    "differs from node_end"
                )

    fresh_runs = _settle_fresh_process_evidence(
        lane=lane,
        session_pid=session_pid,
        session_interval_ns=(start_ns, end_ns),
        issues=issues,
    )
    return _SettledLane(
        layer=lane.layer,
        lane_id=lane_id,
        selected_nodes=selected,
        completed_nodes=actual_ends,
        skipped_nodes=skipped_nodes,
        identifiers=(root, temp_env, tmp_env),
        interval_ns=(start_ns, end_ns),
        fresh_process_runs=fresh_runs,
        shard=shard,
    )


def _lane_identifiers(
    *,
    lane: LaneEvidence,
    manifest: Mapping[str, object],
    session_start: Mapping[str, object],
    session_end: Mapping[str, object],
    issues: list[str],
) -> tuple[str, str, str, str]:
    isolation_values = (
        manifest.get("isolated_lane_required"),
        session_start.get("isolated_lane_required"),
        session_end.get("isolated_lane_required"),
    )
    if isolation_values != (True, True, True):
        issues.append(
            f"lane {lane.layer} isolated-lane guard differs between manifest/session "
            f"events: {isolation_values!r}"
        )
    start_lane_id = session_start.get("lane_id")
    end_lane_id = session_end.get("lane_id")
    manifest_lane_id = manifest.get("lane_id")
    if not isinstance(start_lane_id, str) or not start_lane_id:
        raise _MalformedEvidence(
            f"lane {lane.layer} session_start.lane_id must be a non-empty string"
        )
    if end_lane_id != start_lane_id or manifest_lane_id != start_lane_id:
        issues.append(
            f"lane {lane.layer} lane_id differs between manifest/session events: "
            f"{manifest_lane_id!r}, {start_lane_id!r}, {end_lane_id!r}"
        )
    names = ("root", "temp_env", "tmp_env")
    manifest_names = {
        "root": "pytest_root",
        "temp_env": "temp_env",
        "tmp_env": "tmp_env",
    }
    values: dict[str, str] = {}
    for name in names:
        start_value = _absolute_location(
            session_start.get(name), f"lane {lane.layer} session_start.{name}"
        )
        end_value = _absolute_location(
            session_end.get(name), f"lane {lane.layer} session_end.{name}"
        )
        manifest_value = _absolute_location(
            manifest.get(manifest_names[name]),
            f"lane {lane.layer} manifest.{manifest_names[name]}",
        )
        if not _same_location(start_value, end_value):
            issues.append(
                f"lane {lane.layer} {name} changed during the session: "
                f"{start_value!r} -> {end_value!r}"
            )
        if not _same_location(start_value, manifest_value):
            issues.append(
                f"lane {lane.layer} {name} differs between manifest and progress: "
                f"{manifest_value!r} != {start_value!r}"
            )
        values[name] = start_value
    identifiers = (values["root"], values["temp_env"], values["tmp_env"])
    for index, left in enumerate(identifiers):
        for right in identifiers[index + 1 :]:
            if _locations_overlap(left, right):
                issues.append(
                    f"lane {lane.layer} root/TEMP/TMP are not distinct: "
                    f"{left!r}, {right!r}"
                )
    return start_lane_id, values["root"], values["temp_env"], values["tmp_env"]


def _lane_shard(
    *,
    lane: LaneEvidence,
    manifest: Mapping[str, object],
    session_start: Mapping[str, object],
    session_end: Mapping[str, object],
    issues: list[str],
) -> tuple[str, str, int, int] | None:
    manifest_shard = _parse_shard(manifest.get("shard"), f"lane {lane.layer} manifest")
    start_shard = _parse_shard(
        session_start.get("shard"), f"lane {lane.layer} session_start"
    )
    end_shard = _parse_shard(
        session_end.get("shard"), f"lane {lane.layer} session_end"
    )
    if manifest_shard != start_shard or start_shard != end_shard:
        issues.append(
            f"lane {lane.layer} shard metadata differs between manifest/session events: "
            f"{manifest_shard!r}, {start_shard!r}, {end_shard!r}"
        )
    return start_shard


def _parse_shard(value: object, label: str) -> tuple[str, str, int, int] | None:
    if value is None:
        return None
    if not isinstance(value, dict):
        raise _MalformedEvidence(f"{label}.shard must be an object or null")
    strategy = value.get("strategy")
    layer = value.get("layer")
    count = value.get("count")
    index = value.get("index")
    if strategy != "sorted_nodeid_round_robin_v1":
        raise _MalformedEvidence(
            f"{label}.shard has unsupported strategy {strategy!r}"
        )
    if layer not in _LAYERS:
        raise _MalformedEvidence(f"{label}.shard has invalid layer {layer!r}")
    if (
        not isinstance(count, int)
        or isinstance(count, bool)
        or not isinstance(index, int)
        or isinstance(index, bool)
        or count < 1
        or index < 0
        or index >= count
    ):
        raise _MalformedEvidence(
            f"{label}.shard requires count >= 1 and 0 <= index < count"
        )
    return strategy, str(layer), count, index


def _check_node_identity(
    *,
    lane: LaneEvidence,
    event: Mapping[str, object],
    expected: Mapping[str, object],
    session_pid: int,
    lane_id: str,
    root: str,
    temp_env: str,
    tmp_env: str,
    shard: tuple[str, str, int, int] | None,
    authority_node_to_invariant: Mapping[str, str],
    issues: list[str],
) -> None:
    nodeid = str(event.get("nodeid"))
    if event.get("pid") != session_pid:
        issues.append(
            f"lane {lane.layer} node {nodeid} PID {event.get('pid')!r} "
            f"does not match session PID {session_pid}"
        )
    if event.get("lane_id") != lane_id:
        issues.append(
            f"lane {lane.layer} node {nodeid} reports lane_id "
            f"{event.get('lane_id')!r}, expected {lane_id!r}"
        )
    for name, expected_location in (("temp_env", temp_env), ("tmp_env", tmp_env)):
        try:
            event_location = _absolute_location(
                event.get(name), f"lane {lane.layer} node {nodeid} {name}"
            )
        except _MalformedEvidence as exc:
            issues.append(str(exc))
        else:
            if not _same_location(event_location, expected_location):
                issues.append(
                    f"lane {lane.layer} node {nodeid} {name} changed: "
                    f"{event_location!r} != {expected_location!r}"
                )
    if event.get("module_file") != expected.get("module_file"):
        issues.append(f"lane {lane.layer} node {nodeid} module identity changed")
    if event.get("effective_layer") != lane.layer:
        issues.append(
            f"lane {lane.layer} node {nodeid} reports layer "
            f"{event.get('effective_layer')!r}"
        )
    expected_invariant_ids = expected.get("invariant_ids")
    if event.get("invariant_ids") != expected_invariant_ids:
        issues.append(
            f"lane {lane.layer} node {nodeid} invariant ownership changed: "
            f"{event.get('invariant_ids')!r} != {expected_invariant_ids!r}"
        )
    if event.get("matrix_role") != expected.get("matrix_role"):
        issues.append(f"lane {lane.layer} node {nodeid} matrix role changed")
    authority_invariant = authority_node_to_invariant.get(nodeid)
    if authority_invariant is not None and (
        event.get("matrix_role") != "authority"
        or event.get("invariant_ids") != [authority_invariant]
    ):
        issues.append(
            f"lane {lane.layer} authority node {nodeid} did not execute with "
            f"authority metadata for {authority_invariant}"
        )
    try:
        event_shard = _parse_shard(
            event.get("shard"), f"lane {lane.layer} node {nodeid}"
        )
    except _MalformedEvidence as exc:
        issues.append(str(exc))
    else:
        if event_shard != shard:
            issues.append(
                f"lane {lane.layer} node {nodeid} shard metadata changed: "
                f"{event_shard!r} != {shard!r}"
            )
    event_root = _absolute_location(
        event.get("root"), f"lane {lane.layer} node {nodeid} root"
    )
    if not _contains_location(root, event_root):
        issues.append(
            f"lane {lane.layer} node {nodeid} escaped pytest root: "
            f"{event_root!r} is not under {root!r}"
        )


def _check_phase_failure_traceback(
    *,
    lane: LaneEvidence,
    event: Mapping[str, object],
    nodeid: str,
    phase: str,
    issues: list[str],
) -> None:
    traceback_projection = event.get("failure_traceback")
    outcome = event.get("outcome")
    if outcome != "failed":
        if traceback_projection is not None:
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} has failure "
                "traceback for a non-failed outcome"
            )
        return
    if not isinstance(traceback_projection, dict):
        issues.append(
            f"lane {lane.layer} node {nodeid} phase {phase} has no failure traceback"
        )
        return
    exception_type = traceback_projection.get("exception_type")
    frames = traceback_projection.get("frames")
    truncated = traceback_projection.get("frames_truncated")
    if (
        not isinstance(exception_type, str)
        or not exception_type
        or len(exception_type) > 200
    ):
        issues.append(
            f"lane {lane.layer} node {nodeid} phase {phase} has invalid "
            "traceback exception type"
        )
    if not isinstance(truncated, bool):
        issues.append(
            f"lane {lane.layer} node {nodeid} phase {phase} has invalid "
            "traceback truncation flag"
        )
    if not isinstance(frames, list) or not frames or len(frames) > 64:
        issues.append(
            f"lane {lane.layer} node {nodeid} phase {phase} has invalid bounded "
            "traceback frames"
        )
        return
    for frame in frames:
        if not isinstance(frame, dict) or set(frame) != {"path", "line", "function"}:
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} has malformed "
                "traceback frame"
            )
            continue
        path = frame.get("path")
        line = frame.get("line")
        function = frame.get("function")
        if (
            not isinstance(path, str)
            or not path
            or Path(path).is_absolute()
            or len(path) > 512
            or not isinstance(line, int)
            or isinstance(line, bool)
            or line < 1
            or not isinstance(function, str)
            or not function
            or len(function) > 200
        ):
            issues.append(
                f"lane {lane.layer} node {nodeid} phase {phase} has unsafe "
                "traceback frame metadata"
            )


def _check_node_outcome(
    *,
    lane: LaneEvidence,
    event: Mapping[str, object],
    infrastructure: bool,
    approved_skip_reasons: Mapping[str, Sequence[str]],
    allowed_product_skip_reasons: tuple[str, ...],
    allowed_product_skip_prefixes: tuple[str, ...],
    skipped_nodes: set[str],
    issues: list[str],
) -> None:
    nodeid = str(event.get("nodeid"))
    outcome = event.get("outcome")
    _check_phase_closure(
        lane=lane,
        event=event,
        nodeid=nodeid,
        outcome=outcome,
        issues=issues,
    )
    xfail_reasons = event.get("xfail_reasons", event.get("xfail_reason"))
    if xfail_reasons:
        issues.append(
            f"lane {lane.layer} node {nodeid} produced forbidden xfail/XPASS evidence: "
            f"{xfail_reasons!r}"
        )
    if outcome == "passed":
        return
    if outcome == "skipped":
        skipped_nodes.add(nodeid)
        raw_reasons = event.get("skip_reasons")
        reasons = (
            tuple(
                _normalized_skip_reason(str(value))
                for value in raw_reasons.values()
                if str(value).strip()
            )
            if isinstance(raw_reasons, dict)
            else ()
        )
        explicit_approvals = tuple(approved_skip_reasons.get(nodeid, ()))
        if not reasons:
            issues.append(
                f"lane {lane.layer} skipped node {nodeid} has no recorded reason"
            )
        elif infrastructure and not explicit_approvals:
            issues.append(
                f"lane {lane.layer} skipped node {nodeid} has no explicit approval; "
                f"reason={reasons!r}"
            )
        elif not all(
            reason in explicit_approvals
            or (
                not infrastructure
                and (
                    reason in allowed_product_skip_reasons
                    or any(
                        reason.startswith(prefix)
                        for prefix in allowed_product_skip_prefixes
                    )
                )
            )
            for reason in reasons
        ):
            issues.append(
                f"lane {lane.layer} skipped node {nodeid} reason is not approved; "
                f"reason={reasons!r}, explicit={explicit_approvals!r}, "
                f"product_exact={allowed_product_skip_reasons!r}, "
                f"product_prefixes={allowed_product_skip_prefixes!r}"
            )
        return
    summaries = event.get("phase_failure_summaries")
    issues.append(
        f"lane {lane.layer} node {nodeid} ended {outcome!r}; "
        f"phase_failure_summaries={summaries!r}"
    )


def _check_phase_closure(
    *,
    lane: LaneEvidence,
    event: Mapping[str, object],
    nodeid: str,
    outcome: object,
    issues: list[str],
) -> None:
    raw_outcomes = event.get("phase_outcomes")
    raw_durations = event.get("phase_duration_ns")
    if not isinstance(raw_outcomes, dict) or not raw_outcomes:
        issues.append(
            f"lane {lane.layer} node {nodeid} has no phase closure evidence"
        )
        return
    phase_outcomes = {str(key): value for key, value in raw_outcomes.items()}
    allowed_phases = {"setup", "call", "teardown"}
    if set(phase_outcomes).difference(allowed_phases):
        issues.append(
            f"lane {lane.layer} node {nodeid} has unknown phase outcomes: "
            f"{phase_outcomes!r}"
        )
    if any(value not in {"passed", "failed", "skipped"} for value in phase_outcomes.values()):
        issues.append(
            f"lane {lane.layer} node {nodeid} has invalid phase outcomes: "
            f"{phase_outcomes!r}"
        )
    if not isinstance(raw_durations, dict) or set(raw_durations) != set(phase_outcomes):
        issues.append(
            f"lane {lane.layer} node {nodeid} phase durations do not match outcomes"
        )
    elif any(
        not isinstance(value, int) or isinstance(value, bool) or value < 0
        for value in raw_durations.values()
    ):
        issues.append(
            f"lane {lane.layer} node {nodeid} has invalid phase durations"
        )
    duration_ns = event.get("duration_ns")
    if not isinstance(duration_ns, int) or isinstance(duration_ns, bool) or duration_ns <= 0:
        issues.append(
            f"lane {lane.layer} node {nodeid} has invalid total duration {duration_ns!r}"
        )

    if outcome == "passed":
        expected = {"setup": "passed", "call": "passed", "teardown": "passed"}
        if phase_outcomes != expected:
            issues.append(
                f"lane {lane.layer} node {nodeid} passed without complete phase closure: "
                f"{phase_outcomes!r}"
            )
        skip_reasons = event.get("skip_reasons")
        if skip_reasons not in ({}, None):
            issues.append(
                f"lane {lane.layer} node {nodeid} passed with skip reasons: "
                f"{skip_reasons!r}"
            )
    elif outcome == "skipped":
        setup_skip = {"setup": "skipped", "teardown": "passed"}
        call_skip = {"setup": "passed", "call": "skipped", "teardown": "passed"}
        if phase_outcomes not in (setup_skip, call_skip):
            issues.append(
                f"lane {lane.layer} node {nodeid} has invalid skipped phase closure: "
                f"{phase_outcomes!r}"
            )
        raw_skip_reasons = event.get("skip_reasons")
        skipped_phases = {
            phase for phase, phase_outcome in phase_outcomes.items()
            if phase_outcome == "skipped"
        }
        if not isinstance(raw_skip_reasons, dict) or set(raw_skip_reasons) != skipped_phases:
            issues.append(
                f"lane {lane.layer} node {nodeid} skip reasons do not match skipped "
                f"phases: reasons={raw_skip_reasons!r}, phases={sorted(skipped_phases)!r}"
            )


def _normalized_skip_reason(reason: str) -> str:
    normalized = reason.strip()
    prefix = "Skipped:"
    if normalized.startswith(prefix):
        normalized = normalized[len(prefix) :].strip()
    return normalized


def _settle_fresh_process_evidence(
    *,
    lane: LaneEvidence,
    session_pid: int,
    session_interval_ns: tuple[int, int],
    issues: list[str],
) -> int:
    if lane.fresh_process_jsonl is None:
        if lane.layer == "native_serial":
            issues.append("lane native_serial has no fresh-process evidence log")
        return 0
    events = _read_jsonl_objects(lane.fresh_process_jsonl)
    by_run: dict[str, list[dict[str, object]]] = defaultdict(list)
    for event in events:
        if event.get("schema_version") != _FRESH_PROCESS_SCHEMA:
            issues.append(
                f"lane {lane.layer} fresh-process event has unsupported schema: "
                f"{event.get('schema_version')!r}"
            )
        run_id = event.get("run_id")
        if not isinstance(run_id, str) or not run_id:
            issues.append(f"lane {lane.layer} fresh-process event has no run_id")
            continue
        by_run[run_id].append(event)
    if lane.layer == "native_serial" and not by_run:
        issues.append("lane native_serial fresh-process evidence contains no runs")
    for run_id, run_events in sorted(by_run.items()):
        starts = [event for event in run_events if event.get("event") == "fresh_process_start"]
        ends = [event for event in run_events if event.get("event") == "fresh_process_end"]
        protocols = [
            event for event in run_events if event.get("event") == "fresh_process_protocol"
        ]
        unknown = [
            event.get("event")
            for event in run_events
            if event.get("event")
            not in {
                "fresh_process_start",
                "fresh_process_protocol",
                "fresh_process_end",
            }
        ]
        if unknown:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} has unknown events: {unknown!r}"
            )
        if len(starts) != 1 or len(ends) != 1:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} is incomplete; "
                f"start_count={len(starts)}, end_count={len(ends)}"
            )
            continue
        start = starts[0]
        end = ends[0]
        label = start.get("label")
        for event in (start, end):
            if event.get("role") != "parent":
                issues.append(
                    f"lane {lane.layer} fresh run {run_id} {event.get('event')} "
                    f"has role {event.get('role')!r}, expected 'parent'"
                )
        for event in protocols:
            if event.get("role") != "worker":
                issues.append(
                    f"lane {lane.layer} fresh run {run_id} protocol event has role "
                    f"{event.get('role')!r}, expected 'worker'"
                )
        parent_pid = start.get("parent_pid")
        worker_pid = start.get("worker_pid")
        if not isinstance(parent_pid, int) or parent_pid <= 0:
            issues.append(f"lane {lane.layer} fresh run {run_id} has invalid parent PID")
        if not isinstance(worker_pid, int) or worker_pid <= 0:
            issues.append(f"lane {lane.layer} fresh run {run_id} has invalid worker PID")
        for event in (*protocols, end):
            if event.get("parent_pid") != parent_pid or event.get("worker_pid") != worker_pid:
                issues.append(
                    f"lane {lane.layer} fresh run {run_id} PID identity changed at "
                    f"{event.get('event')!r}"
                )
        if parent_pid != session_pid:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} parent PID {parent_pid!r} "
                f"does not match pytest session PID {session_pid}"
            )
        if worker_pid == parent_pid:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} reuses the parent PID as worker"
            )
        for event in run_events:
            event_time_ns = _positive_int(
                event.get("time_ns"),
                f"lane {lane.layer} fresh run {run_id} {event.get('event')} time_ns",
            )
            if not session_interval_ns[0] <= event_time_ns <= session_interval_ns[1]:
                issues.append(
                    f"lane {lane.layer} fresh run {run_id} event "
                    f"{event.get('event')!r} is outside its pytest session interval"
                )
        observed_stages = tuple(
            str(event.get("stage"))
            for event in protocols
            if event.get("protocol_event") in {"stage", "result"}
            and isinstance(event.get("stage"), str)
        )
        ordered_stages = end.get("ordered_stages")
        if not isinstance(ordered_stages, list) or tuple(ordered_stages) != observed_stages:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} stage evidence differs; "
                f"protocol={observed_stages!r}, end={ordered_stages!r}"
            )
        expected_stages = start.get("expected_stages")
        if not isinstance(expected_stages, list) or tuple(expected_stages) != observed_stages:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} did not cover its expected stages; "
                f"expected={expected_stages!r}, observed={observed_stages!r}"
            )
        last_stage = observed_stages[-1] if observed_stages else None
        if end.get("last_stage") != last_stage:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} last_stage mismatch: "
                f"{end.get('last_stage')!r} != {last_stage!r}"
            )
        if end.get("outcome") != "passed" or end.get("exit_code") != 0:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} ({label!r}) did not exit cleanly; "
                f"outcome={end.get('outcome')!r}, exit_code={end.get('exit_code')!r}, "
                f"timeout={end.get('timeout')!r}, last_stage={end.get('last_stage')!r}"
            )
        if end.get("timeout") is not None:
            issues.append(
                f"lane {lane.layer} fresh run {run_id} ({label!r}) recorded timeout "
                f"{end.get('timeout')!r}"
            )
    return len(by_run)


def _check_layer_shards(
    *,
    layer: str,
    lanes: Sequence[_SettledLane],
    expected_nodes: set[str],
    issues: list[str],
) -> None:
    if not lanes:
        return
    owners: dict[str, list[str]] = defaultdict(list)
    for lane in lanes:
        for nodeid in lane.selected_nodes:
            owners[nodeid].append(lane.lane_id)
    intersections = {
        nodeid: lane_ids for nodeid, lane_ids in owners.items() if len(lane_ids) != 1
    }
    if intersections:
        issues.append(f"layer {layer} shard node intersections are not empty: {intersections!r}")
    selected_union = set(owners)
    if selected_union != expected_nodes:
        issues.append(
            f"layer {layer} shard selected union is incomplete; "
            f"missing={_display_nodes(expected_nodes.difference(selected_union))}, "
            f"unexpected={_display_nodes(selected_union.difference(expected_nodes))}"
        )

    if len(lanes) == 1 and lanes[0].shard is None:
        return
    if any(lane.shard is None for lane in lanes):
        issues.append(f"layer {layer} mixes sharded and unsharded lanes")
        return
    shards = [lane.shard for lane in lanes if lane.shard is not None]
    strategies = {shard[0] for shard in shards}
    shard_layers = {shard[1] for shard in shards}
    counts = {shard[2] for shard in shards}
    indexes = [shard[3] for shard in shards]
    if strategies != {"sorted_nodeid_round_robin_v1"}:
        issues.append(f"layer {layer} has inconsistent shard strategies: {strategies!r}")
    if shard_layers != {layer}:
        issues.append(f"layer {layer} shard metadata names other layers: {shard_layers!r}")
    if len(counts) != 1:
        issues.append(f"layer {layer} has inconsistent shard counts: {counts!r}")
        return
    (count,) = tuple(counts)
    if count != len(lanes) or sorted(indexes) != list(range(count)):
        issues.append(
            f"layer {layer} shard indexes/count are incomplete; "
            f"count={count}, indexes={sorted(indexes)!r}, lanes={len(lanes)}"
        )
        return
    ordered_nodes = sorted(expected_nodes)
    expected_by_index = {
        index: {
            nodeid
            for position, nodeid in enumerate(ordered_nodes)
            if position % count == index
        }
        for index in range(count)
    }
    for lane in lanes:
        assert lane.shard is not None
        shard_index = lane.shard[3]
        expected_shard = expected_by_index[shard_index]
        if lane.selected_nodes != expected_shard:
            issues.append(
                f"layer {layer} lane {lane.lane_id} does not match deterministic "
                f"shard {shard_index}/{count}; "
                f"missing={_display_nodes(expected_shard.difference(lane.selected_nodes))}, "
                f"unexpected={_display_nodes(lane.selected_nodes.difference(expected_shard))}"
            )


def _check_lane_node_partition(
    *,
    settled_lanes: Sequence[_SettledLane],
    expected_nodes: set[str],
    issues: list[str],
) -> None:
    owners: dict[str, list[str]] = defaultdict(list)
    for lane in settled_lanes:
        for nodeid in lane.completed_nodes:
            owners[nodeid].append(lane.layer)
    overlaps = {nodeid: layers for nodeid, layers in owners.items() if len(layers) != 1}
    if overlaps:
        issues.append(f"lane node intersections are not empty: {overlaps!r}")
    actual = set(owners)
    if actual != expected_nodes:
        issues.append(
            "completed lane union differs from expected nodes; "
            f"missing={_display_nodes(expected_nodes.difference(actual))}, "
            f"unexpected={_display_nodes(actual.difference(expected_nodes))}"
        )


def _check_lane_identifier_isolation(
    *,
    settled_lanes: Sequence[_SettledLane],
    issues: list[str],
) -> None:
    lane_id_counts = Counter(lane.lane_id for lane in settled_lanes)
    duplicate_lane_ids = {
        lane_id: count for lane_id, count in lane_id_counts.items() if count != 1
    }
    if duplicate_lane_ids:
        issues.append(f"lane_id values are not unique: {duplicate_lane_ids!r}")
    for index, left in enumerate(settled_lanes):
        for right in settled_lanes[index + 1 :]:
            for left_identifier in set(left.identifiers):
                for right_identifier in set(right.identifiers):
                    if _locations_overlap(left_identifier, right_identifier):
                        issues.append(
                            f"lane roots/TEMP identifiers overlap: {left.layer} "
                            f"{left_identifier!r} and {right.layer} {right_identifier!r}"
                        )


def _check_native_serial_interval(
    *,
    settled_lanes: Sequence[_SettledLane],
    issues: list[str],
) -> None:
    for index, left in enumerate(settled_lanes):
        for right in settled_lanes[index + 1 :]:
            if "native_serial" not in {left.layer, right.layer}:
                continue
            if not _intervals_overlap(left.interval_ns, right.interval_ns):
                continue
            issues.append(
                "native_serial session interval overlaps another verification lane: "
                f"{left.lane_id} {left.interval_ns!r} vs "
                f"{right.lane_id} {right.interval_ns!r}"
            )


def _read_json_object(path: Path) -> dict[str, object]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise _MalformedEvidence(f"cannot read JSON evidence {path}: {exc}") from exc
    if not isinstance(value, dict):
        raise _MalformedEvidence(f"JSON evidence {path} must contain an object")
    return value


def _read_jsonl_objects(path: Path) -> list[dict[str, object]]:
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as exc:
        raise _MalformedEvidence(f"cannot read JSONL evidence {path}: {exc}") from exc
    if not lines:
        raise _MalformedEvidence(f"JSONL evidence {path} is empty")
    events: list[dict[str, object]] = []
    for line_number, line in enumerate(lines, start=1):
        try:
            event = json.loads(line)
        except json.JSONDecodeError as exc:
            raise _MalformedEvidence(
                f"invalid JSONL evidence {path}:{line_number}: {exc}"
            ) from exc
        if not isinstance(event, dict):
            raise _MalformedEvidence(
                f"JSONL evidence {path}:{line_number} must contain an object"
            )
        events.append(event)
    return events


def _read_manifest_nodes(
    payload: Mapping[str, object],
    *,
    source: Path,
) -> dict[str, dict[str, object]]:
    raw_nodes = payload.get("nodes")
    if not isinstance(raw_nodes, list):
        raise _MalformedEvidence(f"node manifest {source} has no nodes array")
    nodes: dict[str, dict[str, object]] = {}
    for index, raw_node in enumerate(raw_nodes):
        if not isinstance(raw_node, dict):
            raise _MalformedEvidence(
                f"node manifest {source} nodes[{index}] must be an object"
            )
        nodeid = raw_node.get("nodeid")
        if not isinstance(nodeid, str) or not nodeid:
            raise _MalformedEvidence(
                f"node manifest {source} nodes[{index}] has invalid nodeid"
            )
        if nodeid in nodes:
            raise _MalformedEvidence(f"node manifest {source} repeats nodeid {nodeid}")
        if raw_node.get("effective_layer") not in _LAYERS:
            raise _MalformedEvidence(
                f"node manifest {source} node {nodeid} has invalid effective_layer"
            )
        if not isinstance(raw_node.get("infrastructure"), bool):
            raise _MalformedEvidence(
                f"node manifest {source} node {nodeid} has invalid infrastructure flag"
            )
        if not isinstance(raw_node.get("selected"), bool):
            raise _MalformedEvidence(
                f"node manifest {source} node {nodeid} has invalid selected flag"
            )
        invariant_ids = raw_node.get("invariant_ids")
        if not isinstance(invariant_ids, list) or any(
            not isinstance(item, str) or not item for item in invariant_ids
        ):
            raise _MalformedEvidence(
                f"node manifest {source} node {nodeid} has invalid invariant_ids"
            )
        matrix_role = raw_node.get("matrix_role")
        if matrix_role not in {"authority", "complementary", "characterization"}:
            raise _MalformedEvidence(
                f"node manifest {source} node {nodeid} has invalid matrix_role"
            )
        if not bool(raw_node.get("infrastructure")) and not invariant_ids:
            raise _MalformedEvidence(
                f"node manifest {source} product node {nodeid} has no invariants"
            )
        nodes[nodeid] = raw_node
    return nodes


def _nodeid(event: Mapping[str, object], layer: str) -> str:
    nodeid = event.get("nodeid")
    if not isinstance(nodeid, str) or not nodeid:
        raise _MalformedEvidence(f"lane {layer} progress event has invalid nodeid")
    return nodeid


def _positive_int(value: object, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
        raise _MalformedEvidence(f"{label} must be a positive integer; found {value!r}")
    return value


def _string_tuple(value: object, label: str) -> tuple[str, ...]:
    if not isinstance(value, list) or any(
        not isinstance(item, str) or not item for item in value
    ):
        raise _MalformedEvidence(f"{label} must be an array of non-empty strings")
    return tuple(value)


def _absolute_location(value: object, label: str) -> str:
    if not isinstance(value, str) or not value:
        raise _MalformedEvidence(f"{label} must be a non-empty absolute path")
    path = PureWindowsPath(value)
    if not path.is_absolute():
        raise _MalformedEvidence(f"{label} must be absolute; found {value!r}")
    return str(path)


def _location_parts(value: str) -> tuple[str, ...]:
    return tuple(part.casefold() for part in PureWindowsPath(value).parts)


def _same_location(left: str, right: str) -> bool:
    return _location_parts(left) == _location_parts(right)


def _contains_location(parent: str, child: str) -> bool:
    parent_parts = _location_parts(parent)
    child_parts = _location_parts(child)
    return child_parts[: len(parent_parts)] == parent_parts


def _locations_overlap(left: str, right: str) -> bool:
    return _contains_location(left, right) or _contains_location(right, left)


def _intervals_overlap(left: tuple[int, int], right: tuple[int, int]) -> bool:
    return left[0] < right[1] and right[0] < left[1]


def _display_nodes(nodes: set[str]) -> str:
    if not nodes:
        return "[]"
    ordered = sorted(nodes)
    shown = ordered[:8]
    suffix = "" if len(ordered) <= len(shown) else f", ... (+{len(ordered) - len(shown)})"
    return "[" + ", ".join(repr(nodeid) for nodeid in shown) + suffix + "]"
