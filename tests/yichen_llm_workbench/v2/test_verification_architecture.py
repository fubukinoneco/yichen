from __future__ import annotations

import ast
import json
import os
from pathlib import Path
from types import SimpleNamespace

import pytest

from tests.yichen_llm_workbench.v2.conftest import (
    _failure_traceback,
    _reported_xfail_reason,
    _static_marker_reason,
)
from tests.yichen_llm_workbench.v2.verification_manifest import (
    ALLOWED_PRODUCT_SKIP_REASON_PREFIXES,
    ALLOWED_PRODUCT_SKIP_REASONS,
    AUTHORITY_NODE_TO_INVARIANT,
    CONCURRENCY_POLICIES,
    CORE_INVARIANTS,
    EXTERNAL_G1_EVIDENCE,
    MODULE_VERIFICATION,
    NODE_LAYER_OVERRIDES,
    PRODUCT_XFAIL_ALLOWED,
    RISK_AREAS,
    V0_INITIAL_COLLECTED_MODULE_COUNT,
    V0_INITIAL_COLLECTED_NODE_COUNT,
    VERIFICATION_LAYERS,
    UnknownV2TestModuleError,
    default_matrix_role,
    module_invariant_ids,
    require_module_verification,
    validate_verification_catalog,
)


_V2_DIR = Path(__file__).resolve().parent


def test_v2_cli_options_are_registered_before_nested_collection_hooks() -> None:
    root_conftest = (_V2_DIR.parents[1] / "conftest.py").read_text(encoding="utf-8")
    nested_conftest = (_V2_DIR / "conftest.py").read_text(encoding="utf-8")
    assert "def pytest_addoption(" in root_conftest
    assert "def pytest_addoption(" not in nested_conftest
    parsed = ast.parse(root_conftest)
    option_calls = [
        node
        for node in ast.walk(parsed)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "addoption"
        and node.args
        and isinstance(node.args[0], ast.Constant)
        and isinstance(node.args[0].value, str)
    ]
    registered = [str(call.args[0].value) for call in option_calls]
    for option in [
        "--v2-deselect-layer",
        "--v2-node-manifest",
        "--v2-progress-jsonl",
        "--v2-authority-matrix-only",
        "--v2-require-isolated-lane",
        "--v2-shard-count",
        "--v2-shard-index",
    ]:
        assert registered.count(option) == 1
    shard_index_call = next(
        call for call in option_calls if call.args[0].value == "--v2-shard-index"
    )
    help_keyword = next(
        keyword for keyword in shard_index_call.keywords if keyword.arg == "help"
    )
    assert isinstance(help_keyword.value, ast.Constant)
    assert "--v2-shard-count" in str(help_keyword.value.value)


def test_every_v2_test_module_has_fail_closed_file_level_ownership() -> None:
    discovered = {
        path.relative_to(_V2_DIR).as_posix()
        for path in _V2_DIR.rglob("test_*.py")
    }
    assert discovered == set(MODULE_VERIFICATION)


def test_unknown_v2_test_module_fails_closed() -> None:
    with pytest.raises(UnknownV2TestModuleError, match="unclassified"):
        require_module_verification("test_unreviewed_future_surface.py")


def test_catalog_covers_every_approved_batch_and_g1_risk() -> None:
    product_entries = (
        entry for entry in MODULE_VERIFICATION.values() if not entry.infrastructure
    )
    covered = {risk for entry in product_entries for risk in entry.risk_areas}
    assert covered == set(RISK_AREAS)
    assert validate_verification_catalog() == ()


def test_each_module_has_one_primary_layer_and_concurrency_contract() -> None:
    for entry in MODULE_VERIFICATION.values():
        assert entry.primary_layer in VERIFICATION_LAYERS
        assert entry.concurrency in CONCURRENCY_POLICIES
        assert entry.isolation
        assert entry.rationale.strip()
        if entry.primary_layer == "native_serial":
            assert entry.concurrency == "serial_process_global"
        else:
            assert entry.concurrency != "serial_process_global"


def test_revisioned_config_files_are_never_classified_parallel_safe() -> None:
    credentials = require_module_verification("test_config_credentials.py")
    models = require_module_verification("test_config_models.py")
    assert (credentials.primary_layer, credentials.concurrency) == (
        "recovery",
        "isolated_root",
    )
    assert (models.primary_layer, models.concurrency) == (
        "durable",
        "isolated_root",
    )


def test_files_with_crash_or_response_loss_scenarios_are_recovery_layer() -> None:
    recovery_modules = (
        "test_artifacts.py",
        "test_budget.py",
        "test_compaction.py",
        "test_composition.py",
        "test_consultation.py",
        "test_final_records.py",
        "test_identity_allocator.py",
        "test_lifecycle.py",
        "test_planning.py",
    )
    for module_file in recovery_modules:
        entry = require_module_verification(module_file)
        assert (entry.primary_layer, entry.concurrency) == (
            "recovery",
            "isolated_root",
        )


def test_catalog_is_json_serializable_and_keeps_v0_initial_inventory_metadata() -> None:
    payload = {
        "v0_initial_collected_module_count": V0_INITIAL_COLLECTED_MODULE_COUNT,
        "v0_initial_collected_node_count": V0_INITIAL_COLLECTED_NODE_COUNT,
        "modules": [
            MODULE_VERIFICATION[name].as_json()
            for name in sorted(MODULE_VERIFICATION)
        ],
    }
    encoded = json.dumps(payload, ensure_ascii=False, sort_keys=True)
    decoded = json.loads(encoded)
    assert decoded["v0_initial_collected_module_count"] == 36
    assert decoded["v0_initial_collected_node_count"] == 645
    assert sum(module["infrastructure"] for module in decoded["modules"]) >= 1
    assert {module["module_kind"] for module in decoded["modules"]} == {
        "infrastructure",
        "product",
    }


def test_core_invariants_have_exact_unique_authority_nodes() -> None:
    assert CORE_INVARIANTS
    assert {item.batch for item in CORE_INVARIANTS.values()} == {
        "B01",
        "B02",
        "B03",
        "B04",
        "B05",
        "B06",
        "B07",
        "B08",
        "B09",
        "B12",
        "B14A",
    }
    authority_nodes = [
        nodeid
        for invariant in CORE_INVARIANTS.values()
        for nodeid in invariant.authority_nodeids
    ]
    assert len(authority_nodes) == len(set(authority_nodes))
    assert set(authority_nodes) == set(AUTHORITY_NODE_TO_INVARIANT)
    assert all("::" in nodeid and "*" not in nodeid and "?" not in nodeid for nodeid in authority_nodes)


def test_every_product_module_has_invariants_and_a_non_authority_role() -> None:
    for entry in MODULE_VERIFICATION.values():
        if entry.infrastructure:
            continue
        assert module_invariant_ids(entry)
        assert default_matrix_role(entry) in {"complementary", "characterization"}


def test_semantic_layer_overrides_are_exact_reviewed_nodes_only() -> None:
    for nodeid, override in NODE_LAYER_OVERRIDES.items():
        assert nodeid == override.nodeid
        assert "::" in nodeid and "*" not in nodeid and "?" not in nodeid
        assert override.effective_layer == "semantic"
        assert override.rationale.strip()


def test_external_g1_evidence_has_all_six_non_node_reused_gates() -> None:
    assert {evidence.evidence_id for evidence in EXTERNAL_G1_EVIDENCE} == {
        "g1_contracts_generate",
        "g1_contracts_check",
        "g1_rust_contracts",
        "g1_whole_workbench_python",
        "g1_sidecar_build",
        "g1_sidecar_verify",
    }
    assert all(
        evidence.v0_status == "reused_not_rerun_v0" and not evidence.node_backed
        for evidence in EXTERNAL_G1_EVIDENCE
    )


def test_product_skip_catalog_is_platform_only_and_xfail_is_forbidden() -> None:
    assert ALLOWED_PRODUCT_SKIP_REASONS == (
        "requires native Windows handles",
        "requires Windows CRT adoption",
        "requires native Windows byte locks",
        "Windows junction contract",
        "Windows junction creation is unavailable",
        "Windows no-share-delete contract",
    )
    assert ALLOWED_PRODUCT_SKIP_REASON_PREFIXES == (
        "directory symlinks are unavailable:",
    )
    assert PRODUCT_XFAIL_ALLOWED is False


def test_empty_xfail_reason_is_still_reported() -> None:
    class EmptyReasonReport:
        wasxfail = ""

    assert _reported_xfail_reason(EmptyReasonReport()) == "<empty xfail reason>"
    assert _static_marker_reason(
        pytest.mark.xfail(reason="").mark,
        empty_reason="<empty xfail reason>",
    ) == "<empty xfail reason>"


def test_failure_traceback_projection_is_bounded_and_omits_exception_values() -> None:
    raw_business_value = "customer-private-payload-42"

    def fail_at_depth(depth: int) -> None:
        if depth:
            fail_at_depth(depth - 1)
            return
        raise RuntimeError(raw_business_value)

    try:
        fail_at_depth(80)
    except RuntimeError:
        excinfo = pytest.ExceptionInfo.from_current()
    else:  # pragma: no cover - the fixture must fail to produce a traceback
        raise AssertionError("failure fixture unexpectedly returned")

    projection = _failure_traceback(SimpleNamespace(excinfo=excinfo))

    assert projection is not None
    assert projection["exception_type"] == "RuntimeError"
    assert projection["frames_truncated"] is True
    frames = projection["frames"]
    assert isinstance(frames, list) and len(frames) == 64
    assert all(not Path(str(frame["path"])).is_absolute() for frame in frames)
    encoded = json.dumps(projection, ensure_ascii=False)
    assert raw_business_value not in encoded


@pytest.mark.skipif(
    os.environ.get("YICHEN_V0_EXPLICIT_SKIP_PROBE") == "1",
    reason="V0 explicit progress skip-reason probe",
)
def test_progress_jsonl_explicit_skip_probe() -> None:
    assert True
