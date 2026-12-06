from __future__ import annotations

import threading
from collections.abc import Callable, Mapping
from typing import Any

from .formal_artifact_lifecycle import (
    ArtifactRecoveryProtection,
    FormalArtifactLifecycle,
    _digest,
)


class FormalArtifactRecoveryProbe:
    """Bounded exact-run metadata probes; no ledger or provider-ACK prerequisite."""

    def __init__(self, *, lifecycle: FormalArtifactLifecycle, run_repository: Any,
                 session_repository: Any, response_outbox: Any, tool_executions: Any,
                 trace_repository: Any, maximum_payload_bytes: int = 32 * 1024 * 1024) -> None:
        self.lifecycle = lifecycle
        self.run_repository = run_repository
        self.session_repository = session_repository
        self.response_outbox = response_outbox
        self.tool_executions = tool_executions
        self.trace_repository = trace_repository
        self.maximum_payload_bytes = maximum_payload_bytes
        self._remaining_payload_bytes = maximum_payload_bytes

    def begin_cycle(self, maximum_bytes: int) -> None:
        self._remaining_payload_bytes = min(self.maximum_payload_bytes, maximum_bytes)

    @staticmethod
    def _job_ref(item: Mapping[str, Any]) -> dict[str, Any]:
        # The original admitted host event supplies every field. Defaults from a
        # new DTO must not fill gaps in an older, unprovable ticket.
        from .formal_analysis import XingshiFormalJobRef

        metadata = item["trusted_metadata"]
        fields = {"run_id": "formal_run_id", "job_id": "formal_job_id", "step_id": "formal_step_id",
                  "attempt": "formal_attempt", "timezone_name": "formal_timezone_name",
                  "window_start_unix_ms": "formal_window_start_unix_ms",
                  "window_end_exclusive_unix_ms": "formal_window_end_exclusive_unix_ms",
                  "generation": "formal_generation", "supersedes_run_id": "formal_supersedes_run_id",
                  "supersession_kind": "formal_supersession_kind",
                  "source_fingerprint_sha256": "formal_source_fingerprint_sha256",
                  "target_journal_binding_sha256": "formal_target_journal_binding_sha256",
                  "input_sha256": "formal_input_sha256"}
        value = {key: metadata[source] for key, source in fields.items()}
        value["beichen_run_id"] = item["binding"]["beichen_run_id"]
        return XingshiFormalJobRef.model_validate(value).model_dump(mode="json")

    def __call__(self, bindings: tuple[dict[str, Any], ...]) -> ArtifactRecoveryProtection:
        remaining = self._remaining_payload_bytes
        reasons: list[str] = []
        try:
            known_ids = tuple(item["binding"]["beichen_run_id"] for item in bindings)
            related = self.run_repository.formal_artifact_related_runs(known_ids)
            if related and not self.lifecycle.related_bindings_are_known(bindings[0]["family_id"], related):
                # Pre-catalog continuations cannot be assigned ownership by
                # inference. The exact native thread relation is a live root.
                return ArtifactRecoveryProtection(True, True, ("formal_artifact.unregistered_continuation",))
            for item in bindings:
                run_id = item["binding"]["beichen_run_id"]
                run = self.run_repository.formal_artifact_recovery_metadata(run_id)
                if run is None:
                    return ArtifactRecoveryProtection(True, True, ("formal_artifact.run_metadata_unknown",))
                if run["leased"] or run["status"] not in {"completed", "failed", "cancelled", "timed_out"}:
                    reasons.append("formal_artifact.live_run_or_continuation")
                    continue
                session = self.session_repository.formal_artifact_recovery_metadata(run_id, maximum_payload_bytes=remaining)
                remaining -= session["payload_bytes"]
                self._remaining_payload_bytes = remaining
                if any(session.get(key) for key in (
                    "leased", "pending", "pending_tool_deliveries", "model_result_recovery_required",
                    "pending_formal_delivery", "formal_material_checkpoint_required",
                )):
                    reasons.append("formal_artifact.pending_session")
                if self.response_outbox.formal_artifact_recovery_metadata(run_id)["protected"]:
                    reasons.append("formal_artifact.pending_outbox")
                if self.trace_repository.formal_artifact_recovery_metadata(run_id)["protected"]:
                    reasons.append("formal_artifact.pending_model_result")
                job_ref = self._job_ref(item)
                ticket = _digest(job_ref)
                prepared_path = self.lifecycle.directory / "prepared_outcomes" / f"{ticket}.json"
                if prepared_path.resolve().relative_to(self.lifecycle.directory).as_posix() != f"prepared_outcomes/{ticket}.json":
                    raise ValueError("prepared outcome escaped its original directory")
                if prepared_path.is_file():
                    # A missing compact proof can be repaired once by reading
                    # one exact legacy outcome within this cycle's byte budget.
                    outcome = self.lifecycle.directory / "outcomes" / f"{ticket}.json"
                    cost = outcome.stat().st_size if outcome.is_file() else 0
                    if not self.lifecycle.finalized_outcome_is_valid(job_ref, repair_budget_bytes=remaining):
                        reasons.append("formal_artifact.prepared_without_valid_outcome")
                    remaining = max(0, remaining - cost)
                    self._remaining_payload_bytes = remaining
            run_ids = tuple(item["binding"]["beichen_run_id"] for item in bindings)
            # Existing effect protection intentionally does not require a final
            # tool result to have been consumed by another model invocation.
            if self.tool_executions.release_blockers_for_runs(run_ids):
                reasons.append("formal_artifact.unresolved_tool_effect")
        except Exception:
            return ArtifactRecoveryProtection(True, True, ("formal_artifact.recovery_probe_unknown",))
        return ArtifactRecoveryProtection(bool(reasons), False, tuple(dict.fromkeys(reasons))[:8])


class FormalArtifactMaintenance:
    def __init__(self, lifecycle: FormalArtifactLifecycle, boundary_pending: Any,
                 recovery_probe: Callable[[tuple[dict[str, Any], ...]], ArtifactRecoveryProtection],
                 *, interval_seconds: float = 60, maximum_families: int = 8,
                 maximum_files: int = 32, maximum_bytes: int = 32 * 1024 * 1024,
                 diagnostic: Callable[[str], None] | None = None) -> None:
        if interval_seconds <= 0:
            raise ValueError("formal material maintenance interval must be positive")
        self.lifecycle = lifecycle
        self.boundary_pending = boundary_pending
        self.recovery_probe = recovery_probe
        self.interval_seconds = interval_seconds
        self.maximum_families = max(1, min(maximum_families, 32))
        self.maximum_files = max(1, min(maximum_files, 128))
        self.maximum_bytes = max(1, maximum_bytes)
        self._diagnostic = diagnostic
        self._stop = threading.Event()
        self._wake = threading.Event()
        self._run_lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self._last_error: str | None = None

    def _report(self, code: str) -> None:
        if code != self._last_error and self._diagnostic is not None:
            try:
                self._diagnostic(code)
            except Exception:
                pass
        self._last_error = code

    def wake(self) -> None:
        self._wake.set()

    def record_admitted_completion(self, notice_id: str) -> None:
        try:
            for evidence in self.boundary_pending.completion_candidates(notice_id=notice_id, limit=1):
                self.lifecycle.record_completion(evidence)
        except Exception:
            # The admitted boundary source is durable independently of the GC
            # catalog. Its sequence will be replayed on startup/maintenance.
            self._report("xingshi.formal.artifact_completion_registration_retry_required")
        finally:
            self.wake()

    def run_once(self) -> dict[str, int]:
        with self._run_lock:
            self.boundary_pending.index_unsequenced_completions(limit=self.maximum_families)
            cursor = self.lifecycle.cursor("task_boundary_completion")
            for evidence in self.boundary_pending.completion_candidates(after_sequence=cursor, limit=self.maximum_families):
                self.lifecycle.record_completion(evidence)
                self.lifecycle.advance_cursor("task_boundary_completion", evidence["sequence"])
            begin_cycle = getattr(self.recovery_probe, "begin_cycle", None)
            if callable(begin_cycle):
                begin_cycle(self.maximum_bytes)
            result = self.lifecycle.collect(self.recovery_probe, max_families=self.maximum_families,
                max_files=self.maximum_files, max_bytes=self.maximum_bytes)
            self._last_error = None
            return result

    def start(self) -> None:
        if self._thread is not None:
            return
        self._stop.clear()
        self.lifecycle.set_maintenance_wakeup(self.wake)
        self._thread = threading.Thread(target=self._run, name="formal-artifact-maintenance", daemon=True)
        self._thread.start()

    def _run(self) -> None:
        while not self._stop.is_set():
            self._wake.clear()
            try:
                self.run_once()
            except Exception as error:
                self._report(getattr(error, "code", "xingshi.formal.artifact_maintenance_retry_required"))
            self._wake.wait(self.interval_seconds)

    def stop(self) -> None:
        self._stop.set()
        self._wake.set()
        thread = self._thread
        if thread is not None:
            thread.join()
        self._thread = None
        self.lifecycle.set_maintenance_wakeup(None)
