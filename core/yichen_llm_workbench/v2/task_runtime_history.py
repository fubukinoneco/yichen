"""Passive seven-day history and delivery acknowledgements, never task recovery."""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace
import hashlib
import threading
import uuid

from . import standard_port_contracts as p
from .business_journal import JournalError, RetentionProtection
from .contracts import ArtifactRef, FinalLedgerRecord, ProvenanceRef, TaskLifecycleState, TaskOriginEnvelope, TerminalDisposition, canonical_sha256
from .store.store import _PinnedDirectoryAuthority, _read_pinned_regular_file
from .terminal_reports import derive_terminal_report, TerminalReportDeliveryReceipt, TerminalReportStore


class CurrentTaskHistoryPort:
    def __init__(self, *, journal, legacy_data_root=None, clock=None):
        self.journal = journal
        self.legacy_data_root = None if legacy_data_root is None else Path(legacy_data_root)
        self.clock = clock or (lambda: datetime.now(timezone.utc))
        self._sessions = None
        self._ack_writer = None
        self._ack_signatures = {}
        self._retention = None
        self._protected_executions = frozenset()
        self._retained_scopes = ()
        self._lock = threading.RLock()
        self.diagnostics = []

    def sessions(self):
        with self._lock:
            if self._sessions is None:
                self._sessions = self._load()
            cutoff = self.clock() - timedelta(days=7)
            self._sessions = tuple(session for session in self._sessions if session.finalized_at >= cutoff)
            return self._sessions

    def retention_protection(self):
        with self._lock:
            if self._sessions is None:
                self._sessions = self._load()
            return self._retention

    def protected_execution_ids(self):
        self.retention_protection()
        return self._protected_executions

    def retained_execution_ids(self, *, now):
        self.retention_protection()
        cutoff = now - timedelta(days=7)
        return frozenset(execution for modified, scopes in self._retained_scopes
                         if modified >= cutoff for execution in scopes)

    def _load(self):
        sessions, acknowledgements = {}, {}
        unresolved_roots, root_executions = set(), {}
        root_modified = {}
        after = None
        cutoff = self.clock() - timedelta(days=7)
        while True:
            catalog = self.journal.catalog(after_name=after)
            for entry in catalog.entries:
                root_modified[entry.root_execution_id] = entry.modified_at
                admissions, terminals, terminal_open = {}, {}, {}
                pending = set()
                scopes = root_executions.setdefault(entry.root_execution_id, set())
                offset = 0
                while True:
                    try:
                        page = self.journal.read(entry.root_execution_id, offset=offset, limit=1000)
                    except (OSError, JournalError, ValueError) as error:
                        self.diagnostics.append((entry.root_execution_id, type(error).__name__))
                        unresolved_roots.add(entry.root_execution_id)
                        break
                    for event in page.events:
                        scopes.add(event.location.execution_id)
                        kind, attempt = event.location.kind, event.location.attempt_id
                        if kind in {"model_request", "tool_request", "external_outcome_unknown"}:
                            pending.add((event.location.execution_id, attempt))
                        elif kind == "model_response":
                            if (event.payload.get("physically_started") is False
                                    or event.payload.get("body_complete") is True and type(event.payload.get("status_code")) is int):
                                pending.discard((event.location.execution_id, attempt))
                        elif kind == "external_outcome_resolved":
                            pending.discard((event.location.execution_id, attempt))
                            if terminal_open.get(event.location.execution_id, 0):
                                terminal_open[event.location.execution_id] -= 1
                        elif kind == "tool_result":
                            usage = event.payload.get("cumulative_usage", {})
                            unknown_usage = not isinstance(usage, dict) or any(isinstance(value, dict) and value.get("state") == "unknown" for value in usage.values())
                            if ((event.payload.get("outcome_known") is True and not unknown_usage)
                                    or "outcome_known" not in event.payload and event.payload.get("executed") is False):
                                pending.discard((event.location.execution_id, attempt))
                            else:
                                pending.add((event.location.execution_id, attempt))
                        if event.location.kind == "task_admitted":
                            admissions[event.location.execution_id] = event
                        elif event.location.kind == "task_terminal":
                            terminals[event.location.execution_id] = event
                            terminal_open[event.location.execution_id] = event.payload.get("open_responsibilities", 0)
                            if event.payload.get("open_responsibilities") == 0:
                                pending = {key for key in pending if key[0] != event.location.execution_id}
                        elif event.location.kind == "terminal_report_ack":
                            report_ref = event.payload.get("report_ref")
                            if isinstance(report_ref, str):
                                acknowledgements.setdefault(report_ref, []).append(event.payload)
                    if page.diagnostics:
                        self.diagnostics.append((entry.root_execution_id, page.diagnostics))
                    if page.next_offset is None:
                        break
                    offset = page.next_offset
                if pending or any(terminal_open.values()):
                    unresolved_roots.add(entry.root_execution_id)
                for execution_id, terminal in terminals.items():
                    admitted = admissions.get(execution_id)
                    if admitted is None:
                        continue
                    try:
                        session = self._from_events(admitted, terminal)
                        if session.finalized_at >= cutoff:
                            sessions[execution_id] = session
                    except (ValueError, TypeError, KeyError, AttributeError) as error:
                        self.diagnostics.append((execution_id, type(error).__name__))
            if catalog.next_name is None:
                break
            after = catalog.next_name
        self._retention = RetentionProtection(frozenset(), frozenset(unresolved_roots), frozenset())
        self._protected_executions = frozenset(execution for root in unresolved_roots for execution in root_executions[root])
        self._retained_scopes = tuple((root_modified[root], frozenset(scopes)) for root, scopes in root_executions.items())
        self.diagnostics.extend((root, "historical_external_responsibility_unresolved") for root in sorted(unresolved_roots))
        try:
            self._load_legacy(sessions, cutoff)
        except (OSError, ValueError, RuntimeError) as error:
            self.diagnostics.append(("legacy_history", type(error).__name__))
        # Scope is rechecked by the public port before an ACK can be written.
        # Stored ACKs are applied only to their exact report identity.
        from .task_runtime_ports import CurrentTaskPortService
        for session in sessions.values():
            report = CurrentTaskPortService.report(session)
            if report is None:
                continue
            for ack in acknowledgements.get(report.report_ref, ()):
                try:
                    disposition = p.TerminalReportAckDisposition(ack["disposition"])
                    at = ack["acknowledged_at_unix_ms"]
                    if type(at) is not int or at < int(session.finalized_at.timestamp() * 1000):
                        raise ValueError("invalid historical acknowledgement time")
                    session.acknowledgements[report.report_ref] = (disposition, at)
                    if "request_sha256" in ack:
                        self._ack_signatures[report.report_ref] = ack["request_sha256"]
                except (KeyError, ValueError, TypeError):
                    self.diagnostics.append((session.spec.execution_id, "invalid_ack"))
        return tuple(sessions.values())

    @staticmethod
    def _from_events(admitted, terminal):
        from .task_runtime_coordinator import CurrentTerminalRequestScope
        data, final = admitted.payload, terminal.payload
        origin = TaskOriginEnvelope.model_validate(data["origin"], strict=False)
        from .standard_task_binding import StandardTaskProducerBinding
        producer = (None if data.get("producer_binding") is None
            else StandardTaskProducerBinding.model_validate(data["producer_binding"], strict=False))
        from .remote_component_task_provenance import RemoteComponentTaskProvenance
        remote = (None if data.get("remote_provenance") is None
            else RemoteComponentTaskProvenance.model_validate(data["remote_provenance"], strict=False))
        if remote is not None and (producer is None or remote.component_id != producer.component_id
                or remote.originating_instance_id != producer.instance_id):
            raise ValueError("historical remote provenance differs from its original producer")
        request = p.StandardTaskSubmitRequest.model_validate(data["request"], strict=False)
        display = p.StandardTaskDisplaySnapshot.model_validate(data["display"], strict=False)
        location = admitted.location
        created = datetime.fromisoformat(data.get("created_at", location.timestamp))
        finalized = datetime.fromisoformat(final.get("finalized_at", terminal.location.timestamp))
        return SimpleNamespace(
            spec=SimpleNamespace(execution_id=location.execution_id, root_execution_id=location.root_execution_id,
                parent_execution_id=location.parent_execution_id,
                caller=SimpleNamespace(origin=origin, producer_binding=producer, remote_provenance=remote),
                request=CurrentTerminalRequestScope(request.task_port_ref, request.external_task_ref, request.goal), display=display), owner=None,
            created_at=created, updated_at=finalized, finalized_at=finalized,
            lifecycle=TaskLifecycleState.TERMINAL, phase=None,
            terminal_disposition=TerminalDisposition(final["disposition"]), summary=final["summary"],
            artifacts=tuple(ArtifactRef.model_validate(item, strict=False) for item in final["artifacts"]),
            errors=tuple(p.StandardTerminalErrorProjection.model_validate(item, strict=False) for item in final["errors"]),
            evidence=tuple(ProvenanceRef.model_validate(item, strict=False) for item in final["evidence"]),
            acceptance_coverage_verified=final["acceptance_coverage_verified"],
            required_evidence_committed=final["required_evidence_committed"],
            structured_self_review_committed=final["structured_self_review_committed"],
            terminal_business_sha256=canonical_sha256(final), report=None, acknowledgements={})

    def _load_legacy(self, sessions, cutoff):
        if self.legacy_data_root is None:
            return
        directory = self.legacy_data_root / "final_ledger"
        if not directory.exists():
            return
        from .standard_task_port import StandardTaskPortService
        from .identity_contracts import DisplayLanguage
        with _PinnedDirectoryAuthority((directory,), create=False):
            for path in sorted(directory.glob("*.json")):
                try:
                    raw = _read_pinned_regular_file(path, max_bytes=32 * 1024 * 1024)
                    record = FinalLedgerRecord.model_validate_json(raw)
                    if path.name != hashlib.sha256(record.task_execution_id.encode()).hexdigest() + ".json":
                        raise ValueError("legacy history filename mismatch")
                    finalized = datetime.fromtimestamp(record.finalized_at_unix_ms / 1000, timezone.utc)
                    if finalized < cutoff or record.task_execution_id in sessions:
                        continue
                    summary = StandardTaskPortService.project_final_summary(record, DisplayLanguage.EN)
                    report = derive_terminal_report(record)
                    session = SimpleNamespace(spec=SimpleNamespace(execution_id=record.task_execution_id,
                        root_execution_id=record.task_execution_id, parent_execution_id=None,
                        caller=SimpleNamespace(origin=SimpleNamespace(owner=record.owner, origin_kind=record.origin_kind, caller_ref=record.caller_ref)),
                        request=SimpleNamespace(task_port_ref=record.task_port_ref, external_task_ref=record.external_task_ref), display=summary.display),
                        owner=None, created_at=datetime.fromtimestamp(record.created_at_unix_ms / 1000, timezone.utc),
                        updated_at=finalized, finalized_at=finalized, lifecycle=TaskLifecycleState.TERMINAL,
                        phase=None, terminal_disposition=record.terminal_disposition, summary=report.result_summary,
                        artifacts=record.artifacts, errors=record.errors, evidence=record.evidence,
                        report=report, acknowledgements={})
                    receipt_path = directory / "receipts" / path.stem / "terminal_report" / "receipt.json"
                    if receipt_path.exists():
                        with _PinnedDirectoryAuthority((receipt_path.parent,), create=False):
                            receipt = TerminalReportDeliveryReceipt.model_validate_json(_read_pinned_regular_file(receipt_path, max_bytes=1024 * 1024))
                        TerminalReportStore._validate_receipt_against_record(receipt, record=record, report=report)
                        session.acknowledgements[report.report_ref] = (receipt.disposition, receipt.acknowledged_at_unix_ms)
                    sessions[record.task_execution_id] = session
                except (OSError, ValueError, TypeError, RuntimeError) as error:
                    self.diagnostics.append((path.name, type(error).__name__))

    def acknowledge_terminal(self, session, request, report):
        from .task_runtime_coordinator import IdempotencyConflictError
        with self._lock:
            if not any(item is session for item in self.sessions()) or report is not session.report:
                raise ValueError("Historical report is outside the retained history scope")
            signature = canonical_sha256(request)
            old = session.acknowledgements.get(report.report_ref)
            if old is not None:
                prior_signature = self._ack_signatures.get(report.report_ref)
                if old[0] != request.disposition or prior_signature is not None and prior_signature != signature:
                    raise IdempotencyConflictError("terminal_ack_conflict")
                return old[1], False
            if self._ack_writer is None:
                self._ack_writer = self.journal.create_root("history-ack:" + uuid.uuid4().hex)
            now = self.clock()
            at = int(now.timestamp() * 1000)
            self._ack_writer.append(kind="terminal_report_ack", execution_id=self._ack_writer.root_execution_id,
                event_id="ack:" + uuid.uuid4().hex, timestamp=now,
                payload={"target_root_execution_id": session.spec.root_execution_id,
                    "report_ref": report.report_ref, "request_sha256": signature,
                    "disposition": request.disposition.value, "acknowledged_at_unix_ms": at})
            session.acknowledgements[report.report_ref] = (request.disposition, at)
            self._ack_signatures[report.report_ref] = signature
            return at, True
