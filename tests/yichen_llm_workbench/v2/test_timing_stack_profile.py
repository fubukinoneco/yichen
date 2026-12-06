from __future__ import annotations

import sys
import threading
import time
from types import ModuleType, SimpleNamespace

from core.yichen_llm_workbench.v2 import timing_diagnostics
from core.yichen_llm_workbench.v2.contracts import (
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.store import store as store_module
from core.yichen_llm_workbench.v2.timing_diagnostics import (
    TaskTimingCaptureOwner,
    probe_operation,
    probe_subject,
    record_probe_metric,
)


def _profile(snapshot: object) -> dict[str, object]:
    assert isinstance(snapshot, dict)
    profile = snapshot.get("profile")
    assert isinstance(profile, dict)
    return profile


def test_default_timing_mode_does_not_activate_stack_sampling(tmp_path) -> None:
    owner = TaskTimingCaptureOwner()
    assert owner.arm_next_task(5_000) == {
        "state": "armed",
        "window_ms": 5_000,
        "profile_mode": "timing",
    }
    with owner.task_scope("default-timing") as capturing:
        assert capturing is True
        with store_module._WriterFileLock(tmp_path / "default.lock"):
            pass
        assert timing_diagnostics._PROFILE_REGISTRY_TOKEN is None
    snapshot = owner.snapshot("default-timing")
    assert isinstance(snapshot, dict)
    assert snapshot["profile"] is None


def test_stack_profile_links_only_same_writer_lock_holder_and_waiter(tmp_path) -> None:
    owner = TaskTimingCaptureOwner()
    assert owner.arm_next_task(5_000, "first-party-stacks")["state"] == "armed"
    path = tmp_path / "contended.lock"
    holder_entered = threading.Event()

    def hold_writer_lock() -> None:
        with owner.observation_scope("profiled-task") as capturing:
            assert capturing is True
            with probe_operation("store.diagnostic-holder"):
                with store_module._WriterFileLock(path):
                    holder_entered.set()
                    time.sleep(0.35)

    with owner.task_scope("profiled-task") as capturing:
        assert capturing is True
        holder = threading.Thread(target=hold_writer_lock)
        holder.start()
        assert holder_entered.wait(2)
        with probe_operation("store.business-waiter"):
            with store_module._WriterFileLock(path):
                pass
        holder.join(2)
        assert not holder.is_alive()

    profile = _profile(owner.snapshot("profiled-task"))
    assert profile["grouping"] == "role-state-function-stack"
    assert 1 <= profile["represented_sample_count"] <= profile["sample_count"]
    assert profile["first_sample_offset_ms"] <= profile["last_sample_offset_ms"]
    assert profile["head_samples"][0]["offset_ms"] == profile["first_sample_offset_ms"]
    assert profile["tail_samples"][-1]["offset_ms"] == profile["last_sample_offset_ms"]
    assert len(profile["head_samples"]) <= 8
    assert len(profile["tail_samples"]) <= 16
    roles = {group["role"] for group in profile["groups"]}
    assert "writer-lock-waiter" in roles
    assert "writer-lock-holder" in roles
    assert "holder-unobserved" not in roles
    assert {
        ("store.business-waiter", "store.diagnostic-holder")
    } <= {
        (item["waiter_operation"], item["holder_operation"])
        for item in profile["lock_links"]
    }
    waiter = next(
        group for group in profile["groups"] if group["role"] == "writer-lock-waiter"
    )
    assert waiter["state"] == "observed"
    assert any(
        frame["module"] == "core.yichen_llm_workbench.v2.store.store"
        for frame in waiter["frames"]
    )


def test_split_probe_metrics_are_opt_in_origin_bound_and_content_free() -> None:
    owner = TaskTimingCaptureOwner()
    with probe_operation("store.outside"):
        record_probe_metric("store.outside-bytes", units=99)
    assert owner.snapshot("probe-task") is None

    owner.arm_task("probe-task", 5_000)
    subject = "a" * 64
    with owner.task_scope("probe-task"):
        with probe_subject(subject), probe_operation("provider.bundle.model-read"):
            record_probe_metric("store.artifact-blob-bytes", units=41)
    with owner.observation_scope("probe-task") as capturing:
        assert capturing is True
        with probe_subject(subject), probe_operation("store.read-transactions"):
            record_probe_metric("store.ledger-transaction-bytes", units=73)

    snapshot = owner.snapshot("probe-task")
    assert isinstance(snapshot, dict)
    metrics = {
        (item["origin"], item["operation"]): item
        for item in snapshot["probe_metrics"]
        if item["subject_sha256"] is not None
    }
    assert metrics[("business", "store.artifact-blob-bytes")]["total_units"] == 41
    assert metrics[("diagnostic", "store.ledger-transaction-bytes")]["total_units"] == 73
    assert {item["subject_sha256"] for item in metrics.values()} == {subject}
    global_metrics = {
        (item["origin"], item["operation"]): item
        for item in snapshot["probe_metrics"]
        if item["subject_sha256"] is None
    }
    assert global_metrics[("business", "store.artifact-blob-bytes")][
        "total_units"
    ] == 41
    assert global_metrics[("diagnostic", "store.ledger-transaction-bytes")][
        "total_units"
    ] == 73

    owner.complete("probe-task")
    owner.record_release_probe_for_execution(
        "other-task",
        resource="managed-inputs",
        phase="after-terminal-report-ack",
        outcome="released",
    )
    owner.record_release_probe_for_execution(
        "probe-task",
        resource="managed-inputs",
        phase="after-terminal-report-ack",
        outcome="released",
    )
    completed = owner.snapshot("probe-task")
    assert isinstance(completed, dict)
    assert tuple(
        (item["resource"], item["phase"], item["outcome"])
        for item in completed["release_probes"]
    ) == (("managed-inputs", "after-terminal-report-ack", "released"),)


def test_subject_detail_overflow_cannot_evict_late_global_metrics() -> None:
    owner = TaskTimingCaptureOwner()
    owner.arm_task("many-subjects", 5_000)
    with owner.task_scope("many-subjects"):
        for index in range(40):
            with probe_subject(f"{index + 1:064x}"):
                record_probe_metric("provider.bundle.model-read", units=1)
                record_probe_metric("store.artifact-blob-bytes", units=index + 1)
        record_probe_metric("store.late-global", units=777)

    snapshot = owner.snapshot("many-subjects")
    assert isinstance(snapshot, dict)
    global_metrics = {
        item["operation"]: item
        for item in snapshot["probe_metrics"]
        if item["subject_sha256"] is None
    }
    subject_metrics = tuple(
        item
        for item in snapshot["probe_metrics"]
        if item["subject_sha256"] is not None
    )
    assert global_metrics["provider.bundle.model-read"]["count"] == 40
    assert global_metrics["store.artifact-blob-bytes"]["count"] == 40
    assert global_metrics["store.late-global"]["total_units"] == 777
    assert len(subject_metrics) == 32
    assert snapshot["probe_global_truncated"] is False
    assert snapshot["probe_subject_truncated"] is True
    assert snapshot["truncated"] is True
    from core.yichen_llm_workbench.v2.standard_port_contracts import (
        StandardControlTaskTimingProjection,
    )

    projected = StandardControlTaskTimingProjection.model_validate(snapshot)
    assert projected.probe_subject_truncated is True


def test_reentrant_writer_lock_is_not_profiled_as_a_wait(tmp_path) -> None:
    owner = TaskTimingCaptureOwner()
    owner.arm_next_task(5_000, "first-party-stacks")
    path = tmp_path / "reentrant.lock"
    with owner.task_scope("reentrant-task"):
        with store_module._WriterFileLock(path):
            with store_module._WriterFileLock(path):
                time.sleep(0.15)
    profile = _profile(owner.snapshot("reentrant-task"))
    assert all(
        group["role"] != "writer-lock-waiter" for group in profile["groups"]
    )


def test_sampler_failure_is_fail_open_and_bounded(monkeypatch) -> None:
    owner = TaskTimingCaptureOwner()
    owner.arm_next_task(5_000, "first-party-stacks")

    def fail_frames():
        raise RuntimeError("frame service unavailable")

    monkeypatch.setattr(timing_diagnostics.sys, "_current_frames", fail_frames)
    with owner.task_scope("fail-open-task"):
        time.sleep(0.15)
    profile = _profile(owner.snapshot("fail-open-task"))
    assert 1 <= profile["sample_count"] <= 9_216
    assert 1 <= profile["dropped_sample_count"] <= 27_648
    assert profile["represented_sample_count"] == 0
    assert profile["evicted_observation_count"] == 0
    assert profile["first_sample_offset_ms"] <= profile["last_sample_offset_ms"]
    assert profile["profile_truncated"] is True
    assert profile["groups"] == ()

    bounded = timing_diagnostics._TaskProfileRecord()
    for index in range(65):
        timing_diagnostics._fold_profile_observation(
            bounded,
            role="worker",
            state="observed",
            frames=(
                timing_diagnostics._ProfileFrame(
                    module="core.yichen_llm_workbench.v2.task_driver",
                    function=f"stage_{index}",
                    line=index + 1,
                ),
            ),
            offset_ms=index,
        )
    bounded.sample_count = 65
    bounded.first_sample_offset_ms = 0
    bounded.last_sample_offset_ms = 64
    assert len(bounded.groups) == 64
    functions = {group.frames[0].function for group in bounded.groups.values()}
    assert "stage_0" not in functions
    assert "stage_64" in functions
    assert bounded.profile_truncated is True
    assert bounded.dropped_sample_count == 1
    assert bounded.evicted_observation_count == 1
    bounded_snapshot = timing_diagnostics._profile_snapshot(bounded)
    assert bounded_snapshot is not None
    assert bounded_snapshot["represented_sample_count"] == 64


def test_function_stack_groups_lines_and_keeps_the_latest_representative() -> None:
    profile = timing_diagnostics._TaskProfileRecord(
        sample_count=2,
        first_sample_offset_ms=0,
        last_sample_offset_ms=100,
    )
    for line, offset in ((10, 0), (20, 100)):
        timing_diagnostics._fold_profile_observation(
            profile,
            role="worker",
            state="observed",
            frames=(
                timing_diagnostics._ProfileFrame(
                    module="core.yichen_llm_workbench.v2.task_driver",
                    function="same_stage",
                    line=line,
                ),
            ),
            offset_ms=offset,
        )

    snapshot = timing_diagnostics._profile_snapshot(profile)
    assert snapshot is not None
    assert snapshot["grouping"] == "role-state-function-stack"
    assert snapshot["represented_sample_count"] == 2
    assert snapshot["dropped_sample_count"] == 0
    assert len(snapshot["groups"]) == 1
    assert snapshot["groups"][0]["sample_count"] == 2
    assert snapshot["groups"][0]["frames"][0]["line"] == 20


def test_expiry_and_stop_clear_registry_without_joining_worker() -> None:
    monotonic = [10_000_000_000]
    owner = TaskTimingCaptureOwner(monotonic_ns=lambda: monotonic[0])
    owner.arm_next_task(1_000, "first-party-stacks")
    with owner.task_scope("stop-task"):
        assert timing_diagnostics._PROFILE_REGISTRY_TOKEN is not None
        owner.stop()
        assert timing_diagnostics._PROFILE_REGISTRY_TOKEN is None

    owner.arm_next_task(1_000, "first-party-stacks")
    with owner.task_scope("expired-task"):
        assert timing_diagnostics._PROFILE_REGISTRY_TOKEN is not None
        monotonic[0] += 1_001_000_000
        snapshot = owner.snapshot("expired-task")
        assert isinstance(snapshot, dict)
        assert snapshot["state"] == "expired"
        assert timing_diagnostics._PROFILE_REGISTRY_TOKEN is None


def test_frame_projection_validates_loaded_module_identity_and_hides_private_data() -> None:
    module_name = "core.yichen_llm_workbench.v2.profile_probe"
    module = ModuleType(module_name)
    module.__file__ = "D:/runtime/core/yichen_llm_workbench/v2/profile_probe.pyc"
    module.__dict__["sys"] = sys
    code = compile(
        "def capture(secret):\n    return sys._getframe()\n",
        "C:/build/core/yichen_llm_workbench/v2/profile_probe.py",
        "exec",
    )
    exec(code, module.__dict__)
    sys.modules[module_name] = module
    try:
        frame = module.capture("must-not-escape")
        projected = timing_diagnostics._verified_first_party_frame(frame)
        assert projected is not None
        assert projected.module == module_name
        assert projected.function == "capture"
        wire = {
            "module": projected.module,
            "function": projected.function,
            "line": projected.line,
        }
        serialized = repr(wire)
        assert "must-not-escape" not in serialized
        assert "C:/build" not in serialized
        assert "D:/runtime" not in serialized

        untrusted = ModuleType(module_name)
        untrusted.__file__ = module.__file__
        untrusted.__dict__["sys"] = sys
        exec(
            compile("def capture():\n    return sys._getframe()\n", "C:/private.py", "exec"),
            untrusted.__dict__,
        )
        sys.modules[module_name] = untrusted
        assert (
            timing_diagnostics._verified_first_party_frame(untrusted.capture()) is None
        )
    finally:
        sys.modules.pop(module_name, None)


def test_canonical_json_callsite_capture_is_inert_without_arm(monkeypatch) -> None:
    def fail_getframe(*args):
        raise AssertionError("caller frame requested without an active capture")

    monkeypatch.setattr(
        timing_diagnostics,
        "sys",
        SimpleNamespace(_getframe=fail_getframe),
    )

    assert canonical_json_bytes({"value": 1}) == b'{"value":1}'


def test_canonical_json_callsite_groups_direct_and_sha_origins() -> None:
    owner = TaskTimingCaptureOwner()
    owner.arm_task("canonical-callsite-task", 5_000)
    payload = {"value": "short"}
    output_bytes = len(canonical_json_bytes(payload))

    def business_call():
        return canonical_json_bytes(payload)

    def diagnostic_hash():
        return canonical_sha256(payload)

    with owner.task_scope("canonical-callsite-task"):
        business_call()
        business_call()
    with owner.observation_scope("canonical-callsite-task") as capturing:
        assert capturing is True
        assert diagnostic_hash()

    snapshot = owner.snapshot("canonical-callsite-task")
    assert isinstance(snapshot, dict)
    callsites = {
        (item["origin"], item["function"]): item
        for item in snapshot["canonical_json_callsites"]
    }
    business = callsites[("business", "business_call")]
    assert business["module"] == "external"
    assert business["count"] == 2
    assert business["total_output_bytes"] == output_bytes * 2
    diagnostic = callsites[("diagnostic", "diagnostic_hash")]
    assert diagnostic["module"] == "external"
    assert diagnostic["count"] == 1
    assert diagnostic["total_output_bytes"] == output_bytes
    assert snapshot["canonical_json_callsites_truncated"] is False

    byte_metrics = {
        item["origin"]: item
        for item in snapshot["probe_metrics"]
        if item["operation"] == "contracts.canonical-json-output-bytes"
    }
    assert byte_metrics["business"]["total_units"] == output_bytes * 2
    assert byte_metrics["diagnostic"]["total_units"] == output_bytes


def test_canonical_tool_digest_callsite_skips_bounded_cache_wrappers() -> None:
    from core.yichen_llm_workbench.v2.tools.descriptors import canonical_tool_sha256

    owner = TaskTimingCaptureOwner()
    payload = {"tool": {"name": "callsite-probe"}}
    expected_bytes = len(canonical_json_bytes(payload))
    owner.arm_task("canonical-tool-callsite", 5_000)

    def business_tool_digest():
        return canonical_tool_sha256(payload)

    with owner.task_scope("canonical-tool-callsite"):
        assert business_tool_digest()

    snapshot = owner.snapshot("canonical-tool-callsite")
    assert isinstance(snapshot, dict)
    assert timing_diagnostics._MAX_CANONICAL_CALLSITE_FRAME_WALK == 6
    [callsite] = snapshot["canonical_json_callsites"]
    assert callsite["origin"] == "business"
    assert callsite["module"] == "external"
    assert callsite["function"] == "business_tool_digest"
    assert callsite["count"] == 1
    assert callsite["total_output_bytes"] == expected_bytes


def test_canonical_json_callsites_truncate_and_stop_after_completion() -> None:
    owner = TaskTimingCaptureOwner()
    owner.arm_task("canonical-callsite-limit", 10_000)
    namespace = {"canonical_json_bytes": canonical_json_bytes}
    source = "\n".join(
        f"def callsite_{index}():\n"
        f"    return canonical_json_bytes({{'index': {index}}})"
        for index in range(513)
    )
    exec(compile(source, "<canonical-json-callsite-test>", "exec"), namespace)

    with owner.task_scope("canonical-callsite-limit") as capturing:
        assert capturing is True
        for index in range(513):
            namespace[f"callsite_{index}"]()
        owner.complete("canonical-callsite-limit")
        namespace["callsite_512"]()

    snapshot = owner.snapshot("canonical-callsite-limit")
    assert isinstance(snapshot, dict)
    assert snapshot["state"] == "complete"
    assert len(snapshot["canonical_json_callsites"]) == 512
    assert sum(item["count"] for item in snapshot["canonical_json_callsites"]) == 512
    assert snapshot["canonical_json_callsites_truncated"] is True
    assert snapshot["truncated"] is True
