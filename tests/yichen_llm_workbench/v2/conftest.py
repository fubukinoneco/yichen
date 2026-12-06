from __future__ import annotations

import json
import os
import time
from pathlib import Path
from threading import Lock
from typing import Any

import pytest

from core.yichen_llm_workbench.v2.artifacts import sanitize_projection_text
from tests.yichen_llm_workbench.v2.verification_manifest import (
    ALLOWED_PRODUCT_SKIP_REASON_PREFIXES,
    ALLOWED_PRODUCT_SKIP_REASONS,
    AUTHORITY_NODE_TO_INVARIANT,
    CORE_INVARIANTS,
    EXTERNAL_G1_EVIDENCE,
    MODULE_VERIFICATION,
    NODE_LAYER_OVERRIDES,
    PRODUCT_XFAIL_ALLOWED,
    RISK_AREAS,
    V0_INITIAL_COLLECTED_MODULE_COUNT,
    V0_INITIAL_COLLECTED_NODE_COUNT,
    VERIFICATION_LAYERS,
    ModuleVerification,
    UnknownV2TestModuleError,
    default_matrix_role,
    effective_layer,
    module_invariant_ids,
    require_module_verification,
)


_V2_DIR = Path(__file__).resolve().parent
_PROJECT_ROOT = _V2_DIR.parents[2]
_LAYER_MARKERS = {layer: f"v2_{layer}" for layer in VERIFICATION_LAYERS}
_RISK_MARKERS = {risk: f"v2_{risk.lower()}" for risk in RISK_AREAS}
_MAX_FAILURE_TRACEBACK_FRAMES = 64
_MAX_TRACEBACK_LABEL_CHARACTERS = 200


@pytest.fixture(scope="module")
def live_graph(tmp_path_factory):
    # Import builders after collection so fixture registration cannot create a
    # conftest -> test_kernel -> test_provider_runtime import cycle.
    from core.yichen_llm_workbench.v2.task_driver import _TaskRuntimeDriver
    from tests.yichen_llm_workbench.v2.test_kernel import _graph

    root = tmp_path_factory.mktemp("live-store")
    graph = _graph(
        root / "data", root / "config", require_dispatch=False,
        complete_startup_handoff=True,
    )
    try:
        # Storage tests own mutations; background dispatch would be a second
        # writer and inherit deliberately injected I/O failures.
        with pytest.MonkeyPatch.context() as patch:
            patch.setattr(_TaskRuntimeDriver, "start", lambda *_args, **_kwargs: None)
            assert graph.issue().startup().startup_state == "handoff_complete"
        yield graph
    finally:
        graph.close()


@pytest.fixture
def environment_factory():
    from tests.yichen_llm_workbench.v2.test_provider_runtime import _build_environment

    environments = []

    def factory(root: Path, **kwargs: Any):
        environment = _build_environment(root, **kwargs)
        environments.append(environment)
        return environment

    yield factory
    for environment in reversed(environments):
        environment.harness.release.set()
        for runtime in reversed(environment.runtimes):
            runtime.stop()


class _ProgressRecorder:
    def __init__(self, path: Path) -> None:
        self.path = path
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._stream = self.path.open("w", encoding="utf-8", newline="\n")
        self._lock = Lock()

    def write(self, event: dict[str, Any]) -> None:
        with self._lock:
            self._stream.write(json.dumps(event, ensure_ascii=False, sort_keys=True))
            self._stream.write("\n")
            self._stream.flush()

    def close(self) -> None:
        with self._lock:
            if not self._stream.closed:
                self._stream.close()


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", "v2_layer(name): file-level Workbench v2 verification layer"
    )
    config.addinivalue_line(
        "markers", "v2_risk(*areas): B01-B09/B12/G1 verification ownership"
    )
    config.addinivalue_line(
        "markers", "v2_concurrency(policy): declared execution isolation policy"
    )
    config.addinivalue_line(
        "markers", "v2_invariant(*ids): node-level core invariant ownership"
    )
    config.addinivalue_line(
        "markers", "v2_matrix_role(role): authority, complementary, or characterization"
    )
    for layer, marker in _LAYER_MARKERS.items():
        config.addinivalue_line(
            "markers", f"{marker}: primary Workbench v2 {layer} verification layer"
        )
    for risk, marker in _RISK_MARKERS.items():
        config.addinivalue_line(
            "markers", f"{marker}: owns Workbench {risk} verification risk"
        )
    for policy in ("parallel_safe", "isolated_root", "serial_process_global"):
        config.addinivalue_line(
            "markers", f"v2_{policy}: Workbench v2 concurrency policy {policy}"
        )

    _validate_isolated_lane(config)
    shard = _validated_shard_metadata(config)
    setattr(config, "_v2_shard_metadata", shard)

    progress_path = config.getoption("v2_progress_jsonl")
    if progress_path:
        recorder = _ProgressRecorder(Path(progress_path).resolve())
        setattr(config, "_v2_progress_recorder", recorder)
        recorder.write(
            {
                "event": "session_start",
                "pid": os.getpid(),
                "root": _pytest_root(config),
                **_lane_fields(config),
                "isolated_lane_required": bool(
                    config.getoption("v2_require_isolated_lane")
                ),
                "shard": shard,
                "time_ns": time.time_ns(),
            }
        )


def _pytest_root(config: pytest.Config) -> str:
    base_temp = config.getoption("basetemp")
    if base_temp:
        return str(Path(base_temp).resolve())
    factory = getattr(config, "_tmp_path_factory", None)
    if factory is not None:
        return str(factory.getbasetemp().resolve())
    return "pytest-managed"


def _resolved_env_path(name: str) -> str | None:
    value = os.environ.get(name)
    return str(Path(value).resolve()) if value else None


def _lane_fields(config: pytest.Config) -> dict[str, str | None]:
    return {
        "lane_id": os.environ.get("YICHEN_V2_LANE_ID") or None,
        "temp_env": _resolved_env_path("TEMP"),
        "tmp_env": _resolved_env_path("TMP"),
    }


def _validate_isolated_lane(config: pytest.Config) -> None:
    if not config.getoption("v2_require_isolated_lane"):
        return
    lane = _lane_fields(config)
    base_temp = config.getoption("basetemp")
    missing = [
        name
        for name, value in (
            ("YICHEN_V2_LANE_ID", lane["lane_id"]),
            ("--basetemp", base_temp),
            ("TEMP", lane["temp_env"]),
            ("TMP", lane["tmp_env"]),
        )
        if not value
    ]
    if missing:
        raise pytest.UsageError(
            "isolated V2 lane is missing: " + ", ".join(missing)
        )
    paths = [Path(str(value)).resolve() for value in (base_temp, lane["temp_env"], lane["tmp_env"])]
    if len(set(paths)) != 3:
        raise pytest.UsageError("isolated V2 lane requires distinct basetemp, TEMP, and TMP paths")
    common = Path(os.path.commonpath([str(path) for path in paths])).resolve()
    if common == Path(common.anchor):
        raise pytest.UsageError(
            "isolated V2 lane paths must share a lane root below the volume root"
        )


def _validated_shard_metadata(config: pytest.Config) -> dict[str, object] | None:
    count = config.getoption("v2_shard_count")
    index = config.getoption("v2_shard_index")
    if count is None and index is None:
        return None
    if count is None or index is None:
        raise pytest.UsageError("V2 sharding requires both count and index")
    if count < 1 or index < 0 or index >= count:
        raise pytest.UsageError("V2 shard requires count >= 1 and 0 <= index < count")
    if not config.getoption("v2_require_isolated_lane"):
        raise pytest.UsageError("V2 sharding requires --v2-require-isolated-lane")
    if config.getoption("v2_authority_matrix_only"):
        raise pytest.UsageError("authority-matrix selection cannot be combined with sharding")
    deselected = set(config.getoption("v2_deselect_layer"))
    remaining = set(VERIFICATION_LAYERS).difference(deselected)
    if len(remaining) != 1:
        raise pytest.UsageError("V2 sharding requires exactly one effective layer selection")
    (layer,) = tuple(remaining)
    return {
        "strategy": "sorted_nodeid_round_robin_v1",
        "layer": layer,
        "count": count,
        "index": index,
    }


def _v2_item_entry(item: pytest.Item) -> ModuleVerification | None:
    path = Path(str(item.path)).resolve()
    try:
        relative_path = path.relative_to(_V2_DIR)
    except ValueError:
        return None
    if not path.name.startswith("test_") or path.suffix != ".py":
        return None
    try:
        return require_module_verification(relative_path.as_posix())
    except UnknownV2TestModuleError as exc:
        raise pytest.UsageError(str(exc)) from exc


def _mark_item(
    item: pytest.Item,
    entry: ModuleVerification,
    *,
    node_layer: str,
    invariant_ids: tuple[str, ...],
    matrix_role: str,
) -> None:
    item.add_marker(pytest.mark.v2_layer(node_layer))
    item.add_marker(getattr(pytest.mark, _LAYER_MARKERS[node_layer]))
    item.add_marker(pytest.mark.v2_risk(*entry.risk_areas))
    item.add_marker(pytest.mark.v2_invariant(*invariant_ids))
    item.add_marker(pytest.mark.v2_matrix_role(matrix_role))
    item.add_marker(pytest.mark.v2_concurrency(entry.concurrency))
    item.add_marker(getattr(pytest.mark, f"v2_{entry.concurrency}"))
    for risk in entry.risk_areas:
        item.add_marker(getattr(pytest.mark, _RISK_MARKERS[risk]))


def _static_marker_reason(marker: pytest.Mark, *, empty_reason: str) -> str:
    reason = marker.kwargs.get("reason")
    if isinstance(reason, str) and reason.strip():
        return reason
    return empty_reason


def pytest_collection_modifyitems(
    config: pytest.Config,
    items: list[pytest.Item],
) -> None:
    deselected_layers = set(config.getoption("v2_deselect_layer"))
    authority_matrix_only = bool(config.getoption("v2_authority_matrix_only"))
    shard = getattr(config, "_v2_shard_metadata", None)
    if authority_matrix_only and deselected_layers:
        raise pytest.UsageError(
            "authority-matrix selection requires the complete V2 layer set"
        )
    if authority_matrix_only and not config.getoption("v2_require_isolated_lane"):
        raise pytest.UsageError(
            "authority-matrix execution requires the isolated-lane runtime guard"
        )
    selected: list[pytest.Item] = []
    deselected: list[pytest.Item] = []
    manifest_nodes: list[dict[str, object]] = []
    authority_matches = {nodeid: 0 for nodeid in AUTHORITY_NODE_TO_INVARIANT}
    override_matches = {nodeid: 0 for nodeid in NODE_LAYER_OVERRIDES}

    classified: dict[str, ModuleVerification] = {}
    for item in items:
        entry = _v2_item_entry(item)
        if entry is not None:
            classified[item.nodeid] = entry
    shard_selected_nodeids: set[str] | None = None
    if shard is not None:
        candidates = sorted(
            nodeid
            for nodeid, entry in classified.items()
            if effective_layer(nodeid, entry) == shard["layer"]
        )
        shard_selected_nodeids = {
            nodeid
            for position, nodeid in enumerate(candidates)
            if position % int(shard["count"]) == int(shard["index"])
        }

    for item in items:
        entry = classified.get(item.nodeid)
        if entry is None:
            selected.append(item)
            continue
        node_layer = effective_layer(item.nodeid, entry)
        if item.nodeid in NODE_LAYER_OVERRIDES:
            override_matches[item.nodeid] += 1
        authority_invariant = AUTHORITY_NODE_TO_INVARIANT.get(item.nodeid)
        if authority_invariant is not None:
            authority_matches[item.nodeid] += 1
            invariant_ids = (authority_invariant,)
            matrix_role = "authority"
        elif entry.infrastructure:
            invariant_ids = ()
            matrix_role = "characterization"
        else:
            invariant_ids = module_invariant_ids(entry)
            matrix_role = default_matrix_role(entry)
        if not entry.infrastructure and not invariant_ids:
            raise pytest.UsageError(
                f"product node has no invariant ownership: {item.nodeid}"
            )
        _mark_item(
            item,
            entry,
            node_layer=node_layer,
            invariant_ids=invariant_ids,
            matrix_role=matrix_role,
        )
        setattr(item, "_v2_effective_layer", node_layer)
        setattr(item, "_v2_invariant_ids", invariant_ids)
        setattr(item, "_v2_matrix_role", matrix_role)
        static_skip_reasons = tuple(
            _static_marker_reason(marker, empty_reason="<empty skip reason>")
            for marker_name in ("skip", "skipif")
            for marker in item.iter_markers(marker_name)
        )
        static_xfail_reasons = tuple(
            _static_marker_reason(marker, empty_reason="<empty xfail reason>")
            for marker in item.iter_markers("xfail")
        )
        is_deselected = (
            node_layer in deselected_layers
            or (authority_matrix_only and matrix_role != "authority")
            or (
                shard_selected_nodeids is not None
                and node_layer == shard["layer"]
                and item.nodeid not in shard_selected_nodeids
            )
        )
        manifest_nodes.append(
            {
                "nodeid": item.nodeid,
                "module_file": entry.module_file,
                "module_kind": (
                    "infrastructure" if entry.infrastructure else "product"
                ),
                "infrastructure": entry.infrastructure,
                "module_primary_layer": entry.primary_layer,
                "effective_layer": node_layer,
                "primary_layer": node_layer,
                "invariant_ids": invariant_ids,
                "matrix_role": matrix_role,
                "risk_areas": entry.risk_areas,
                "concurrency": entry.concurrency,
                "isolation": entry.isolation,
                "static_skip_reasons": static_skip_reasons,
                "static_xfail_reasons": static_xfail_reasons,
                "shard_selected": (
                    None
                    if shard_selected_nodeids is None
                    else item.nodeid in shard_selected_nodeids
                ),
                "selected": not is_deselected,
            }
        )
        (deselected if is_deselected else selected).append(item)

    if deselected:
        config.hook.pytest_deselected(items=deselected)
        items[:] = selected

    collected_product_modules = {
        str(node["module_file"])
        for node in manifest_nodes
        if not bool(node["infrastructure"])
    }
    all_product_modules = {
        name for name, entry in MODULE_VERIFICATION.items() if not entry.infrastructure
    }
    if collected_product_modules == all_product_modules or authority_matrix_only:
        unresolved_authorities = {
            nodeid: count for nodeid, count in authority_matches.items() if count != 1
        }
        unresolved_overrides = {
            nodeid: count for nodeid, count in override_matches.items() if count != 1
        }
        if unresolved_authorities:
            raise pytest.UsageError(
                "exact authority node resolution failed: "
                + json.dumps(unresolved_authorities, sort_keys=True)
            )
        if unresolved_overrides:
            raise pytest.UsageError(
                "exact layer override resolution failed: "
                + json.dumps(unresolved_overrides, sort_keys=True)
            )
    selected_authority_nodeids = {
        str(node["nodeid"])
        for node in manifest_nodes
        if bool(node["selected"]) and node["matrix_role"] == "authority"
    }
    expected_authority_nodeids = set(AUTHORITY_NODE_TO_INVARIANT)
    if authority_matrix_only and selected_authority_nodeids != expected_authority_nodeids:
        raise pytest.UsageError(
            "authority-matrix selection is incomplete: "
            + json.dumps(
                {
                    "missing": sorted(
                        expected_authority_nodeids.difference(
                            selected_authority_nodeids
                        )
                    ),
                    "unexpected": sorted(
                        selected_authority_nodeids.difference(
                            expected_authority_nodeids
                        )
                    ),
                },
                sort_keys=True,
            )
        )

    manifest_path = config.getoption("v2_node_manifest")
    if manifest_path:
        path = Path(manifest_path).resolve()
        path.parent.mkdir(parents=True, exist_ok=True)
        selected_count = sum(bool(node["selected"]) for node in manifest_nodes)
        product_nodes = [
            node for node in manifest_nodes if not bool(node["infrastructure"])
        ]
        infrastructure_nodes = [
            node for node in manifest_nodes if bool(node["infrastructure"])
        ]
        collected_module_names = {
            str(node["module_file"]) for node in manifest_nodes
        }
        product_module_names = {
            name
            for name in collected_module_names
            if not MODULE_VERIFICATION[name].infrastructure
        }
        infrastructure_module_names = (
            collected_module_names.difference(product_module_names)
        )
        payload = {
            "schema_version": "workbench-v2-verification-node-manifest.v1",
            "generated_at_unix_ns": time.time_ns(),
            "pid": os.getpid(),
            "pytest_root": _pytest_root(config),
            **_lane_fields(config),
            "v0_initial_inventory": {
                "scope": "tests/yichen_llm_workbench/v2 collected tests",
                "is_collection_lock": False,
                "module_count": V0_INITIAL_COLLECTED_MODULE_COUNT,
                "node_count": V0_INITIAL_COLLECTED_NODE_COUNT,
            },
            "deselected_layers": sorted(deselected_layers),
            "authority_matrix_only": authority_matrix_only,
            "isolated_lane_required": bool(
                config.getoption("v2_require_isolated_lane")
            ),
            "shard": shard,
            "collected_v2_node_count": len(manifest_nodes),
            "collected_product_node_count": len(product_nodes),
            "collected_infrastructure_node_count": len(infrastructure_nodes),
            "selected_v2_node_count": selected_count,
            "deselected_v2_node_count": len(manifest_nodes) - selected_count,
            "collected_product_module_count": len(product_module_names),
            "collected_infrastructure_module_count": len(
                infrastructure_module_names
            ),
            "collected_authority_node_count": sum(
                node["matrix_role"] == "authority" for node in manifest_nodes
            ),
            "selected_authority_node_count": len(selected_authority_nodeids),
            "core_invariants": [
                CORE_INVARIANTS[name].as_json() for name in sorted(CORE_INVARIANTS)
            ],
            "external_g1_evidence": [
                evidence.as_json() for evidence in EXTERNAL_G1_EVIDENCE
            ],
            "allowed_product_skip_reasons": ALLOWED_PRODUCT_SKIP_REASONS,
            "allowed_product_skip_reason_prefixes": (
                ALLOWED_PRODUCT_SKIP_REASON_PREFIXES
            ),
            "product_xfail_allowed": PRODUCT_XFAIL_ALLOWED,
            "modules": [
                MODULE_VERIFICATION[name].as_json()
                for name in sorted(collected_module_names)
            ],
            "nodes": manifest_nodes,
        }
        path.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )


def _recorder(config: pytest.Config) -> _ProgressRecorder | None:
    return getattr(config, "_v2_progress_recorder", None)


def _short_report_text(value: object, *, max_characters: int = 1000) -> str:
    lines = [line.strip() for line in str(value).splitlines() if line.strip()]
    text = " | ".join(lines[-8:])
    if len(text) <= max_characters:
        return text
    return "..." + text[-(max_characters - 3) :]


def _reported_xfail_reason(report: pytest.TestReport) -> str | None:
    if not hasattr(report, "wasxfail") or report.wasxfail is None:
        return None
    reason = _short_report_text(report.wasxfail)
    return reason or "<empty xfail reason>"


def _skip_reason(report: pytest.TestReport) -> str:
    was_xfail = _reported_xfail_reason(report)
    if was_xfail is not None:
        return _short_report_text(f"xfail: {was_xfail}")
    longrepr = report.longrepr
    if isinstance(longrepr, tuple) and len(longrepr) >= 3:
        return _short_report_text(longrepr[2])
    return _short_report_text(report.longreprtext)


def _failure_summary(report: pytest.TestReport) -> str:
    return _short_report_text(sanitize_projection_text(report.longreprtext))


def _traceback_path(value: object) -> str:
    path = Path(str(value)).resolve()
    try:
        return path.relative_to(_PROJECT_ROOT).as_posix()
    except ValueError:
        # External frames retain the useful module filename without persisting
        # an operator-specific path or an arbitrary data-bearing directory.
        return path.name


def _failure_traceback(call: pytest.CallInfo[None]) -> dict[str, object] | None:
    excinfo = call.excinfo
    if excinfo is None:
        return None
    entries = tuple(excinfo.traceback)
    selected = entries[-_MAX_FAILURE_TRACEBACK_FRAMES:]
    return {
        "exception_type": str(excinfo.typename)[
            :_MAX_TRACEBACK_LABEL_CHARACTERS
        ],
        "frames": [
            {
                "path": _traceback_path(entry.path),
                "line": int(entry.lineno) + 1,
                "function": str(entry.name)[:_MAX_TRACEBACK_LABEL_CHARACTERS],
            }
            for entry in selected
        ],
        "frames_truncated": len(entries) > len(selected),
    }


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_protocol(item: pytest.Item, nextitem: pytest.Item | None):
    del nextitem
    entry = _v2_item_entry(item)
    recorder = _recorder(item.config)
    if entry is None or recorder is None:
        yield
        return

    started_ns = time.perf_counter_ns()
    setattr(item, "_v2_phase_reports", {})
    recorder.write(
        {
            "event": "node_start",
            "nodeid": item.nodeid,
            "module_file": entry.module_file,
            "module_kind": "infrastructure" if entry.infrastructure else "product",
            "module_primary_layer": entry.primary_layer,
            "effective_layer": getattr(
                item, "_v2_effective_layer", effective_layer(item.nodeid, entry)
            ),
            "primary_layer": getattr(
                item, "_v2_effective_layer", effective_layer(item.nodeid, entry)
            ),
            "invariant_ids": getattr(item, "_v2_invariant_ids", ()),
            "matrix_role": getattr(item, "_v2_matrix_role", "characterization"),
            "pid": os.getpid(),
            "root": _pytest_root(item.config),
            **_lane_fields(item.config),
            "shard": getattr(item.config, "_v2_shard_metadata", None),
            "time_ns": time.time_ns(),
        }
    )
    yield
    duration_ns = time.perf_counter_ns() - started_ns
    reports = getattr(item, "_v2_phase_reports", {})
    outcomes = {
        phase: str(diagnostic["outcome"])
        for phase, diagnostic in reports.items()
    }
    skip_reasons = {
        phase: str(diagnostic["skip_reason"])
        for phase, diagnostic in reports.items()
        if diagnostic.get("skip_reason")
    }
    failure_summaries = {
        phase: str(diagnostic["failure_summary"])
        for phase, diagnostic in reports.items()
        if diagnostic.get("failure_summary")
    }
    failure_tracebacks = {
        phase: diagnostic["failure_traceback"]
        for phase, diagnostic in reports.items()
        if diagnostic.get("failure_traceback")
    }
    xfail_reasons = {
        phase: str(diagnostic["xfail_reason"])
        for phase, diagnostic in reports.items()
        if diagnostic.get("xfail_reason")
    }
    phase_duration_ns = {
        phase: int(diagnostic["duration_ns"])
        for phase, diagnostic in reports.items()
    }
    if "failed" in outcomes.values():
        outcome = "failed"
    elif "skipped" in outcomes.values():
        outcome = "skipped"
    elif not outcomes or "call" not in outcomes:
        outcome = "incomplete"
    else:
        outcome = "passed"
    node_root = getattr(item, "_v2_observed_root", _pytest_root(item.config))
    recorder.write(
        {
            "event": "node_end",
            "nodeid": item.nodeid,
            "module_file": entry.module_file,
            "module_kind": "infrastructure" if entry.infrastructure else "product",
            "module_primary_layer": entry.primary_layer,
            "effective_layer": getattr(
                item, "_v2_effective_layer", effective_layer(item.nodeid, entry)
            ),
            "primary_layer": getattr(
                item, "_v2_effective_layer", effective_layer(item.nodeid, entry)
            ),
            "invariant_ids": getattr(item, "_v2_invariant_ids", ()),
            "matrix_role": getattr(item, "_v2_matrix_role", "characterization"),
            "pid": os.getpid(),
            "root": node_root,
            **_lane_fields(item.config),
            "shard": getattr(item.config, "_v2_shard_metadata", None),
            "duration_ns": duration_ns,
            "outcome": outcome,
            "phase_outcomes": outcomes,
            "phase_duration_ns": phase_duration_ns,
            "skip_reasons": skip_reasons,
            "xfail_reasons": xfail_reasons,
            "phase_failure_summaries": failure_summaries,
            "phase_failure_tracebacks": failure_tracebacks,
            "time_ns": time.time_ns(),
        }
    )


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call: pytest.CallInfo[None]):
    outcome = yield
    report = outcome.get_result()
    reports = getattr(item, "_v2_phase_reports", None)
    if reports is not None:
        diagnostic = {
            "outcome": report.outcome,
            "duration_ns": int(report.duration * 1_000_000_000),
        }
        was_xfail = _reported_xfail_reason(report)
        if was_xfail is not None:
            diagnostic["xfail_reason"] = was_xfail
        if report.skipped:
            diagnostic["skip_reason"] = _skip_reason(report)
        if report.failed:
            diagnostic["failure_summary"] = _failure_summary(report)
            diagnostic["failure_traceback"] = _failure_traceback(call)
        reports[report.when] = diagnostic
        tmp_path = (getattr(item, "funcargs", None) or {}).get("tmp_path")
        if tmp_path is not None:
            setattr(item, "_v2_observed_root", str(Path(tmp_path).resolve()))
        entry = _v2_item_entry(item)
        recorder = _recorder(item.config)
        if entry is not None and recorder is not None:
            recorder.write(
                {
                    "event": "phase_end",
                    "nodeid": item.nodeid,
                    "module_file": entry.module_file,
                    "effective_layer": getattr(
                        item,
                        "_v2_effective_layer",
                        effective_layer(item.nodeid, entry),
                    ),
                    "invariant_ids": getattr(item, "_v2_invariant_ids", ()),
                    "matrix_role": getattr(
                        item, "_v2_matrix_role", "characterization"
                    ),
                    "pid": os.getpid(),
                    "root": getattr(
                        item, "_v2_observed_root", _pytest_root(item.config)
                    ),
                    **_lane_fields(item.config),
                    "shard": getattr(item.config, "_v2_shard_metadata", None),
                    "phase": report.when,
                    "outcome": report.outcome,
                    "duration_ns": diagnostic["duration_ns"],
                    "skip_reason": diagnostic.get("skip_reason"),
                    "xfail_reason": diagnostic.get("xfail_reason"),
                    "failure_summary": diagnostic.get("failure_summary"),
                    "failure_traceback": diagnostic.get("failure_traceback"),
                    "time_ns": time.time_ns(),
                }
            )


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    recorder = _recorder(session.config)
    if recorder is None:
        return
    recorder.write(
        {
            "event": "session_end",
            "pid": os.getpid(),
            "root": _pytest_root(session.config),
            **_lane_fields(session.config),
            "isolated_lane_required": bool(
                session.config.getoption("v2_require_isolated_lane")
            ),
            "shard": getattr(session.config, "_v2_shard_metadata", None),
            "exitstatus": exitstatus,
            "time_ns": time.time_ns(),
        }
    )
    recorder.close()
