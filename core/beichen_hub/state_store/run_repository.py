from __future__ import annotations

import sqlite3
import json
import threading
import time
from collections.abc import Callable
from dataclasses import asdict, replace
from typing import Any

from ..confirmation_policy import ConfirmationPolicy, same_interaction_actor, same_interaction_session
from ..contracts import (
    ActorKind,
    ConfirmationAuthorization,
    EventType,
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    HubResponse,
    ResponseDeliveryStatus,
    InboundEvent,
    InteractionKind,
    InteractionResponsePayload,
    InvocationId,
    RunId,
    SessionScope,
    SubmissionResult,
    utc_now,
    response_id_for_emission,
)
from ..errors import (
    HUB_INTERACTION_MISMATCH,
    HUB_INVALID_TRANSITION,
    HUB_RUN_NOT_FOUND,
    HUB_RUN_QUARANTINED,
    HUB_STATE_DATABASE_FAILED,
    HubRuntimeError,
)
from ..contracts.managed_child import ManagedChildBinding, ManagedChildRunEvidence
from ..information_control import (
    ChannelNormalizedInformation,
    LegacyInboundEventAdapter,
)
from ..information_control.repository import INFORMATION_STATE_CONFLICT, SQLiteInformationControlRepository
from ..information_control.state import InformationRecord, InformationRecordStatus
from ..run_repository import (
    AdmissionAckClassification,
    AdmissionAckConfirmation,
    AdmissionAckKey,
    AdmissionAckPage,
    AdmissionAckResolver,
    AdmissionAckOutput,
    AdmissionAckRunInventory,
    AdmissionInventorySnapshot,
    RunRecord,
    NATIVE_CONVERSATION_INTERRUPTED,
    NATIVE_CONVERSATION_RELOADED,
    NATIVE_RESPONSE_CLOSURE_REASONS,
    TerminalResponseIntent,
    close_native_response_record,
    is_native_default_run,
    native_response_delivery_closed,
    classify_admission_ack,
)
from ..vision_observer import vision_observer_event_scope
from ..xingshi_graph.codec import EncodedPayload, PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase


class SQLiteRunRepository:
    def formal_artifact_related_runs(self, run_ids: tuple[str, ...]) -> tuple[str, ...]:
        """Find only exact same-path continuation members, never ledger contents."""
        if not run_ids:
            return ()
        placeholders = ",".join("?" for _ in run_ids)
        rows = self._database.read_all(f"""SELECT DISTINCT related.run_id
            FROM logical_work_thread_runs anchor JOIN logical_work_thread_runs related
              ON related.thread_id=anchor.thread_id AND related.thread_generation=anchor.thread_generation
            WHERE anchor.run_id IN ({placeholders}) ORDER BY related.run_id LIMIT 1025""", run_ids)
        if len(rows) > 1024:
            raise ValueError("formal artifact continuation projection exceeds its budget")
        return tuple(row["run_id"] for row in rows)

    def formal_artifact_recovery_metadata(self, run_id: str) -> dict[str, Any] | None:
        row = self._database.read_one("SELECT status,revision,lease_id FROM runs WHERE run_id=?", (run_id,))
        return None if row is None else {"status": row["status"], "revision": int(row["revision"]),
                                         "leased": row["lease_id"] is not None}

    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
        *,
        crash_recovery_limit: int = 3,
        information_control: SQLiteInformationControlRepository | None = None,
        information_adapter: LegacyInboundEventAdapter | None = None,
    ) -> None:
        if isinstance(crash_recovery_limit, bool) or crash_recovery_limit < 1:
            raise ValueError("crash recovery limit must be positive")
        self._database = database
        self._codec = codec
        self._config_lock = threading.RLock()
        self._crash_recovery_limit = crash_recovery_limit
        self._information_control = information_control
        self._information_adapter = information_adapter or LegacyInboundEventAdapter()
        self._admission_ack_resolver: AdmissionAckResolver | None = None
        self._workbench_feedback_verifier = None

    def configure_workbench_feedback_verifier(self,verifier):
        from ..agent_tasks.feedback_admission import WorkbenchFeedbackAdmissionVerifier
        if type(verifier) is not WorkbenchFeedbackAdmissionVerifier or verifier.runs is not self:
            raise ValueError("workbench feedback verifier is not the original owner")
        with self._config_lock:
            previous=self._workbench_feedback_verifier
            if previous is not None and previous.tasks is not verifier.tasks:
                raise ValueError("workbench feedback verifier is already configured")
            if previous is None: self._workbench_feedback_verifier=verifier
            return self._workbench_feedback_verifier

    def prepare_workbench_feedback_admission(self,task,event):
        verifier=self._workbench_feedback_verifier
        if verifier is None: raise ValueError("workbench feedback verifier is unavailable")
        return verifier.prepare(task,event)

    def inspect_workbench_feedback_owner(self,task_id,owner_run_id):
        verifier=self._workbench_feedback_verifier
        if verifier is None:raise ValueError("workbench feedback verifier is unavailable")
        return verifier.inspect_owner(task_id,owner_run_id)

    def list_workbench_feedback_for_reproof(self,*,scope_key,limit=40,cursor=None):
        verifier=self._workbench_feedback_verifier
        if verifier is None:raise ValueError("workbench feedback verifier is unavailable")
        return verifier.list_for_reproof(scope_key,limit,cursor)

    def _classify_ack_record(self,connection,record,resolver):
        if record.admission_ack_key is None and self._workbench_feedback_verifier is not None:
            if self._workbench_feedback_verifier.verify_record(connection,record):
                return replace(record,admission_ack_classified=True)
        return classify_admission_ack(record,resolver)

    def configure_admission_acknowledgements(self, resolver: AdmissionAckResolver) -> None:
        """Install trusted program code, never a resolver supplied by an inbound payload."""
        if not callable(resolver):
            raise ValueError("admission acknowledgement resolver must be callable")
        with self._config_lock:
            if self._admission_ack_resolver is not None and self._admission_ack_resolver is not resolver:
                raise ValueError("admission acknowledgement resolver is already configured")
            self._admission_ack_resolver = resolver

    def _ack_resolver(self) -> AdmissionAckResolver:
        with self._config_lock:
            resolver = self._admission_ack_resolver
        if resolver is None:
            raise ValueError("admission_ack.resolver_unavailable")
        return resolver

    @staticmethod
    def _ack_scope(scope_key: str) -> None:
        AdmissionAckKey(scope_key=scope_key, event_id="scope", evidence_sha256="0" * 64)

    def classify_legacy_admission_acknowledgements(self, *, limit: int = 128) -> AdmissionAckClassification:
        if type(limit) is not int or not 1 <= limit <= 128:
            raise ValueError("admission acknowledgement classification limit is invalid")
        resolver = self._ack_resolver()
        with self._database.transaction() as connection:
            # Classified rows are the durable cursor: concurrent legacy inserts
            # cannot appear behind a caller's keyset cursor and be skipped.
            rows = connection.execute("""SELECT * FROM runs WHERE admission_ack_state='legacy'
                ORDER BY run_id LIMIT ?""", (limit,)).fetchall()
            for row in rows:
                record = self._classify_ack_record(connection,self._decode_available_record(row), resolver)
                if record.admission_ack_key is not None:
                    self._verify_original_admission(connection, record)
                self._update_record(connection, record)
            remaining = connection.execute("SELECT 1 FROM runs WHERE admission_ack_state='legacy' LIMIT 1").fetchone() is not None
            return AdmissionAckClassification(classified_count=len(rows), remaining=remaining)

    def list_pending_admission_acknowledgements(
        self, *, scope_key: str, limit: int = 40, cursor: str | None = None,
    ) -> AdmissionAckPage:
        self._ack_scope(scope_key)
        if type(limit) is not int or not 1 <= limit <= 40 or (cursor is not None and (not isinstance(cursor, str) or not 1 <= len(cursor) <= 512)):
            raise ValueError("admission acknowledgement page is invalid")
        resolver = self._ack_resolver()
        with self._database.transaction() as connection:
            self._require_ack_classified(connection)
            if cursor is not None:
                anchor = connection.execute("SELECT * FROM runs WHERE run_id=? AND admission_ack_scope=?", (cursor, scope_key)).fetchone()
                if anchor is None:
                    raise ValueError("admission acknowledgement cursor is unavailable")
                self._verify_ack_record(connection, anchor, resolver)
            rows = connection.execute("""SELECT * FROM runs
                WHERE admission_ack_state='pending' AND admission_ack_scope=? AND run_id>?
                ORDER BY run_id LIMIT ?""", (scope_key, cursor or "", limit + 1)).fetchall()
            records = tuple(self._verify_ack_record(connection, row, resolver) for row in rows[:limit])
            return AdmissionAckPage(records=records, next_cursor=records[-1].state.run_id if len(rows) > limit else None)

    def confirm_admission_acknowledgements(
        self, *, scope_key: str, confirmations: tuple[AdmissionAckConfirmation, ...],
    ) -> tuple[RunId, ...]:
        self._ack_scope(scope_key)
        if (not isinstance(confirmations, tuple) or not 1 <= len(confirmations) <= 40
                or any(not isinstance(item, AdmissionAckConfirmation) or not isinstance(item.key, AdmissionAckKey)
                       or item.key.scope_key != scope_key for item in confirmations)
                or len({item.run_id for item in confirmations}) != len(confirmations)):
            raise ValueError("admission acknowledgement confirmation subset is invalid")
        resolver = self._ack_resolver()
        with self._database.transaction() as connection:
            self._require_ack_classified(connection)
            for item in confirmations:
                row = connection.execute("SELECT * FROM runs WHERE run_id=?", (item.run_id,)).fetchone()
                if row is None:
                    raise HubRuntimeError(HUB_RUN_NOT_FOUND, "Admission acknowledgement Run was not found.")
                record = self._verify_ack_record(connection, row, resolver)
                if record.admission_ack_key != item.key:
                    raise ValueError("admission acknowledgement frozen key mismatch")
                if not record.admission_ack_confirmed:
                    self._update_record(connection, replace(record, admission_ack_confirmed=True))
            return tuple(item.run_id for item in confirmations)

    def inspect_admission_inventory(self, *, scope_key: str | None, limit: int = 4096) -> tuple[AdmissionAckRunInventory, ...]:
        """A complete bounded snapshot, not an outbox claim or an empty-page proof."""
        if scope_key is not None: self._ack_scope(scope_key)
        if type(limit) is not int or not 1 <= limit <= 4096:
            raise ValueError("admission inventory limit is invalid")
        resolver = self._ack_resolver()
        with self._database.transaction() as connection:
            self._require_ack_classified(connection)
            # A missing original Run must not disappear through an inner join.
            if connection.execute("""SELECT 1 FROM inbound_events e LEFT JOIN runs r ON r.run_id=e.run_id
                    WHERE r.run_id IS NULL LIMIT 1""").fetchone() is not None:
                raise ValueError("admission inventory original Run is unavailable")
            if connection.execute("""SELECT 1 FROM response_outbox o LEFT JOIN runs r ON r.run_id=o.run_id
                    WHERE r.run_id IS NULL LIMIT 1""").fetchone() is not None:
                raise ValueError("admission inventory output Run is unavailable")
            # Activation is an explicit one-off audit, not the periodic ACK
            # query. Verify the owner-wide index/payload agreement too: a moved
            # or damaged scope index must not hide a Run behind an empty scope.
            rows = connection.execute("SELECT * FROM runs ORDER BY run_id LIMIT ?", (limit + 1,)).fetchall()
            if len(rows) > limit:
                raise ValueError("admission inventory budget exceeded")
            inventory, output_count = [], 0
            for row in rows:
                audited = self._decode_available_record(row)
                self._classify_ack_record(connection,audited,resolver)
                selected=audited.admission_ack_key is not None and (scope_key is None or audited.admission_ack_key.scope_key==scope_key)
                record=self._verify_ack_record(connection,row,resolver) if audited.admission_ack_key is not None else audited
                outputs = []
                output_rows = connection.execute("""SELECT * FROM response_outbox WHERE run_id=?
                    ORDER BY sequence LIMIT ?""", (record.state.run_id, limit + 1 - output_count)).fetchall()
                output_count += len(output_rows)
                if output_count > limit:
                    raise ValueError("admission inventory output budget exceeded")
                for output in output_rows:
                    response = HubResponse.model_validate(self._codec.decode(codec=str(output["payload_codec"]),
                        payload=bytes(output["payload"]), sha256=str(output["payload_sha256"]), declared_bytes=output["payload_bytes"]))
                    if (response.run_id != record.state.run_id or response.response_id != output["response_id"]
                            or response.sequence != output["sequence"]):
                        raise ValueError("admission inventory output evidence mismatch")
                    prepared = None if output["prepared_delivery"] is None else json.loads(output["prepared_delivery"])
                    if prepared is not None and not isinstance(prepared, dict):
                        raise ValueError("admission inventory prepared evidence invalid")
                    outputs.append(AdmissionAckOutput(response, ResponseDeliveryStatus(output["status"]),
                        prepared, output["lease_id"] is not None or output["lease_expires_at"] is not None,
                        str(output["adapter"]), str(output["instance_id"])))
                if [item.response.sequence for item in outputs] != list(range(1, record.next_response_sequence)):
                    raise ValueError("admission inventory allocated output is missing")
                if selected:
                    inventory.append(AdmissionAckRunInventory(record, tuple(outputs)))
            return tuple(inventory)

    def audit_admission_inventory(self, *,record_selector,settlement_scope_keys,output_is_settled,
        candidate_event_prefixes,candidate_output_adapters,active_run_ids=frozenset(),limit=4096) -> AdmissionInventorySnapshot:
        """Stream the original owner indexes once, retaining only live debt IDs.

        All callbacks and selectors are program-owned local functions. Neither
        the historical row count nor a claim page is an inventory completion.
        """
        if type(limit) is not int or not 1<=limit<=4096 or not callable(record_selector) or not callable(output_is_settled):
            raise ValueError("admission inventory policy is invalid")
        branches=["SELECT run_id FROM runs WHERE admission_ack_state IN ('pending','confirmed')"]
        parameters=[]
        for prefix in candidate_event_prefixes:
            if not isinstance(prefix,str) or not 1<=len(prefix)<=512 or any(not 33<=ord(c)<=126 for c in prefix):
                raise ValueError("admission inventory event prefix is invalid")
            branches.append("SELECT run_id FROM inbound_events WHERE deduplication_key>=? AND deduplication_key<?")
            parameters.extend((prefix,prefix[:-1]+chr(ord(prefix[-1])+1)))
        for adapter in candidate_output_adapters:
            if not isinstance(adapter,str) or not 1<=len(adapter)<=256:
                raise ValueError("admission inventory output selector is invalid")
            branches.append("SELECT run_id FROM response_outbox WHERE adapter=?")
            parameters.append(adapter)
        candidates=" UNION ".join(branches)
        resolver=self._ack_resolver(); deadline=time.monotonic()+10.0
        scopes=set(); accepted=0; unsettled=[]
        with self._database.transaction(timeout_seconds=10.0) as connection:
            self._require_ack_classified(connection)
            if connection.execute(f"SELECT 1 FROM ({candidates}) c LEFT JOIN runs r ON r.run_id=c.run_id WHERE r.run_id IS NULL LIMIT 1",
                    tuple(parameters)).fetchone() is not None:
                raise ValueError("admission inventory original Run is unavailable")
            cursor=connection.execute(f"SELECT r.* FROM runs r JOIN ({candidates}) c ON c.run_id=r.run_id ORDER BY r.run_id",tuple(parameters))
            while rows:=cursor.fetchmany(64):
                for row in rows:
                    if time.monotonic()>=deadline: raise TimeoutError("admission inventory audit is incomplete")
                    record=self._verify_ack_record(connection,row,resolver)
                    if not record_selector(record): continue
                    key=record.admission_ack_key
                    scopes.add(key.scope_key); accepted+=1
                    if len(scopes)>16: raise ValueError("admission inventory scope budget exceeded")
                    if key.scope_key not in settlement_scope_keys: continue
                    live=record.state.run_id in active_run_ids
                    debt=(live or not record.admission_ack_confirmed or record.execution_lease_id is not None
                        or record.state.status not in {HubRunStatus.COMPLETED,HubRunStatus.CANCELLED,HubRunStatus.FAILED,HubRunStatus.TIMED_OUT})
                    summary=connection.execute("""SELECT COUNT(*) n,MIN(sequence) first,MAX(sequence) last,
                        SUM(CASE WHEN status!='delivered' OR lease_id IS NOT NULL OR lease_expires_at IS NOT NULL
                            OR prepared_delivery IS NULL THEN 1 ELSE 0 END) unsettled
                        FROM response_outbox WHERE run_id=?""",(record.state.run_id,)).fetchone()
                    complete=(summary['n']==record.next_response_sequence-1 and (summary['n']==0 or
                        (summary['first']==1 and summary['last']==summary['n'])))
                    # Only these two original terminal transitions cannot leave
                    # a delayed terminal-response intent for cold reconciliation.
                    closed=(not debt and complete and not summary['unsettled']
                        and record.state.status in {HubRunStatus.COMPLETED,HubRunStatus.CANCELLED}
                        and record.terminal_response_intent is None)
                    if closed: continue
                    debt=debt or not complete
                    intent=record.terminal_response_intent
                    intent_response=None if intent is None else response_id_for_emission(record.state.run_id,intent.emission_key)
                    intent_found=intent is None
                    output_cursor=connection.execute("SELECT * FROM response_outbox WHERE run_id=? ORDER BY sequence",(record.state.run_id,))
                    while outputs:=output_cursor.fetchmany(64):
                        for output in outputs:
                            if time.monotonic()>=deadline: raise TimeoutError("admission inventory audit is incomplete")
                            response=HubResponse.model_validate(self._codec.decode(codec=str(output['payload_codec']),payload=bytes(output['payload']),
                                sha256=str(output['payload_sha256']),declared_bytes=output['payload_bytes']))
                            if (response.run_id!=record.state.run_id or response.response_id!=output['response_id'] or response.sequence!=output['sequence']):
                                raise ValueError("admission inventory output evidence mismatch")
                            prepared=None if output['prepared_delivery'] is None else json.loads(output['prepared_delivery'])
                            if prepared is not None and not isinstance(prepared,dict): raise ValueError("admission inventory prepared evidence invalid")
                            item=AdmissionAckOutput(response,ResponseDeliveryStatus(output['status']),prepared,
                                output['lease_id'] is not None or output['lease_expires_at'] is not None,str(output['adapter']),str(output['instance_id']))
                            if item.leased or item.status!=ResponseDeliveryStatus.DELIVERED or not output_is_settled(record,item): debt=True
                            if response.response_id==intent_response:
                                intent_found=(response.kind,response.items,response.metadata)==(intent.kind,intent.items,intent.metadata)
                    if debt or not intent_found:
                        unsettled.append(record.state.run_id)
                        if len(unsettled)>limit: raise ValueError("admission inventory unsettled budget exceeded")
            if settlement_scope_keys:
                verifier=self._workbench_feedback_verifier
                if verifier is not None:
                    unsettled=sorted(set(unsettled).union(verifier.settlement_debt(connection,settlement_scope_keys,active_run_ids,deadline,limit)))
                    if len(unsettled)>limit:raise ValueError("admission inventory unsettled budget exceeded")
                else:
                    placeholders=",".join("?" for _ in settlement_scope_keys)
                    tasks=connection.execute(f"""SELECT 1 FROM agent_tasks t LEFT JOIN runs r ON r.run_id=t.owner_run_id
                        WHERE t.task_kind='workbench_task' AND (r.run_id IS NULL OR r.admission_ack_scope IN ({placeholders})) LIMIT 1""",
                        tuple(sorted(settlement_scope_keys))).fetchone()
                    if tasks is not None:raise ValueError("workbench feedback inventory verifier is unavailable")
        return AdmissionInventorySnapshot(frozenset(scopes),accepted,tuple(unsettled))

    def inspect_admitted_record(self, *,scope_key:str,run_id:RunId) -> RunRecord:
        self._ack_scope(scope_key); resolver=self._ack_resolver()
        with self._database.transaction() as connection:
            row=connection.execute("SELECT * FROM runs WHERE run_id=? AND admission_ack_scope=?",(run_id,scope_key)).fetchone()
            if row is None: raise ValueError("admission reproof original Run is unavailable")
            return self._verify_ack_record(connection,row,resolver)

    def list_admitted_for_reproof(self, *,scope_key:str,limit:int=40,cursor:str|None=None) -> AdmissionAckPage:
        self._ack_scope(scope_key); resolver=self._ack_resolver()
        if type(limit) is not int or not 1<=limit<=40 or (cursor is not None and (not isinstance(cursor,str) or not 1<=len(cursor)<=512)):
            raise ValueError("admission reproof page invalid")
        with self._database.transaction() as connection:
            self._require_ack_classified(connection)
            rows=connection.execute("""SELECT * FROM runs WHERE admission_ack_scope=? AND admission_ack_state IN ('pending','confirmed')
                AND status IN ('queued','running','waiting_for_input','waiting_for_confirmation') AND run_id>?
                ORDER BY run_id LIMIT ?""",(scope_key,cursor or "",limit+1)).fetchall()
            records=tuple(self._verify_ack_record(connection,row,resolver) for row in rows[:limit])
            return AdmissionAckPage(records,records[-1].state.run_id if len(rows)>limit else None)

    @staticmethod
    def _require_ack_classified(connection: sqlite3.Connection) -> None:
        if connection.execute("SELECT 1 FROM runs WHERE admission_ack_state='legacy' LIMIT 1").fetchone() is not None:
            raise ValueError("admission_ack.legacy_unclassified")
        if connection.execute("""SELECT 1 FROM runs WHERE admission_ack_state NOT IN ('legacy','not_required','pending','confirmed')
            OR (admission_ack_state IN ('pending','confirmed') AND admission_ack_scope IS NULL)
            OR (admission_ack_state IN ('legacy','not_required') AND admission_ack_scope IS NOT NULL) LIMIT 1""").fetchone() is not None:
            raise ValueError("admission inventory acknowledgement classification is invalid")

    def _verify_original_admission(self, connection: sqlite3.Connection, record: RunRecord) -> None:
        event = record.root_event
        row = connection.execute("SELECT * FROM inbound_events WHERE event_id=?", (event.event_id,)).fetchone()
        if row is None or row["run_id"] != record.state.run_id or row["deduplication_key"] != event.deduplication_key:
            raise ValueError("admission acknowledgement original inbound admission is unavailable")
        original = self._codec.decode(codec=str(row["payload_codec"]), payload=bytes(row["payload"]), sha256=str(row["payload_sha256"]))
        if InboundEvent.model_validate(original) != event:
            raise ValueError("admission acknowledgement original inbound evidence changed")
        if self._information_control is not None:
            information = connection.execute("SELECT run_id FROM information_records WHERE event_id=? AND direction='inbound'", (event.event_id,)).fetchone()
            if information is None or information["run_id"] != record.state.run_id:
                raise ValueError("admission acknowledgement information admission is unavailable")

    def _verify_ack_record(self, connection: sqlite3.Connection, row: Any, resolver: AdmissionAckResolver) -> RunRecord:
        record = self._decode_available_record(row)
        if not record.admission_ack_classified or record.admission_ack_key is None:
            raise ValueError("admission acknowledgement was not durably classified")
        self._classify_ack_record(connection,record,resolver)
        self._verify_original_admission(connection, record)
        return record

    def replace_crash_recovery_limit(self, crash_recovery_limit: int) -> None:
        with self._config_lock:
            self._crash_recovery_limit = crash_recovery_limit

    def find_by_deduplication_key(self, key: str) -> RunRecord | None:
        row = self._database.read_one(
            """
            SELECT r.* FROM inbound_events e
            JOIN runs r ON r.run_id = e.run_id
            WHERE e.deduplication_key = ?
            """,
            (key,),
        )
        return self._decode_available_record(row) if row is not None else None

    def find_admitted_conversation_event(self, event_id: str) -> tuple[RunRecord, InboundEvent] | None:
        row = self._database.read_one(
            """SELECT r.*, e.payload AS original_payload, e.payload_codec AS original_codec,
                      e.payload_sha256 AS original_sha256 FROM inbound_events e
               JOIN runs r ON r.run_id = e.run_id WHERE e.event_id = ?""",
            (event_id,),
        )
        if row is None:
            return None
        record = self._decode_available_record(row)
        original = self._codec.decode(codec=str(row["original_codec"]), payload=bytes(row["original_payload"]),
                                      sha256=str(row["original_sha256"]))
        event = InboundEvent.model_validate(original)
        if event.event_id != event_id:
            return None
        root = record.root_event
        if event.event_id == root.event_id:
            return (record, root) if event == root else None
        # Both durable copies must agree. A Run id or a request key alone is not evidence of admission.
        if (
            not isinstance(event.payload, InteractionResponsePayload) or event.payload.run_id != record.state.run_id
            or not same_interaction_actor(root, event) or not same_interaction_session(root, event)
            or event not in record.interaction_events
        ):
            return None
        return record, event

    def register_event(
        self,
        event: InboundEvent,
        *,
        scheduling_key: str,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        return self._register_event(
            event,
            scheduling_key=scheduling_key,
            confirmation_policy=confirmation_policy,
            normalized_information=None,
        )

    def register_workbench_feedback_event(self,event,*,scheduling_key,confirmation_policy,normalized_information,check):
        from ..agent_tasks.feedback_admission import _WorkbenchFeedbackAdmissionCheck
        if type(check) is not _WorkbenchFeedbackAdmissionCheck or check.verifier is not self._workbench_feedback_verifier:
            raise ValueError("workbench feedback admission check is unavailable")
        if scheduling_key!=check.owner_path.path_key or (normalized_information is not None and normalized_information.path!=check.owner_path):
            raise ValueError("workbench feedback admission path is invalid")
        return self._register_event(event,scheduling_key=scheduling_key,confirmation_policy=confirmation_policy,
            normalized_information=normalized_information,workbench_feedback_check=check)

    def register_normalized_event(
        self,
        event: InboundEvent,
        *,
        normalized_information: ChannelNormalizedInformation,
        scheduling_key: str,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        if normalized_information.path.path_key != scheduling_key:
            raise ValueError("normalized information scheduling key mismatch")
        return self._register_event(
            event,
            scheduling_key=scheduling_key,
            confirmation_policy=confirmation_policy,
            normalized_information=normalized_information,
        )

    def _register_event(
        self,
        event: InboundEvent,
        *,
        scheduling_key: str,
        confirmation_policy: ConfirmationPolicy,
        normalized_information: ChannelNormalizedInformation | None,
        managed_child_binding: ManagedChildBinding | None = None,
        workbench_feedback_check=None,
    ) -> SubmissionResult:
        with self._database.transaction() as connection:
            if workbench_feedback_check is not None:workbench_feedback_check(connection,event)
            duplicate = connection.execute(
                """
                SELECT r.* FROM inbound_events e
                JOIN runs r ON r.run_id = e.run_id
                WHERE e.deduplication_key = ?
                """,
                (event.deduplication_key,),
            ).fetchone()
            if duplicate is not None:
                record = self._decode_available_record(duplicate)
                was_classified = record.admission_ack_classified
                resolver = self._admission_ack_resolver
                if resolver is not None:
                    record = self._classify_ack_record(connection,record,resolver)
                    if workbench_feedback_check is None and resolver(event) != record.admission_ack_key:
                        raise ValueError("admission acknowledgement duplicate evidence mismatch")
                    if record.admission_ack_key is not None:
                        self._verify_original_admission(connection, record)
                    if not was_classified:
                        self._update_record(connection, record)
                if managed_child_binding is not None and record.managed_child_binding != managed_child_binding:
                    raise ValueError("managed child deduplication binding mismatch")
                return SubmissionResult(
                    event_id=event.event_id,
                    run_id=record.state.run_id,
                    accepted=True,
                    duplicate=True,
                    current_status=record.state.status,
                )
            if event.event_type == EventType.INTERACTION_RESPONSE:
                return self._register_interaction(
                    connection,
                    event,
                    confirmation_policy,
                )
            queue_sequence = self._next_queue_sequence(connection)
            state = HubRunState.create(event.event_id)
            record = RunRecord(
                state=state,
                root_event=event,
                trigger_event=event,
                scheduling_key=scheduling_key,
                queue_sequence=queue_sequence,
                managed_child_binding=managed_child_binding,
            )
            if workbench_feedback_check is not None:
                record=replace(record,admission_ack_classified=True)
            elif self._admission_ack_resolver is not None:
                record = classify_admission_ack(record, self._admission_ack_resolver)
            if managed_child_binding is not None:
                if record.admission_ack_key is not None:
                    raise ValueError("Managed child admission cannot acknowledge an external delivery.")
                parent = self._get_in_transaction(connection, managed_child_binding.parent_run_id)
                if parent.state.status != HubRunStatus.RUNNING:
                    raise ValueError("managed child admission requires its running parent")
                self._update_record(connection, replace(
                    parent, managed_child_run_ids=(*parent.managed_child_run_ids, state.run_id),
                ))
            self._insert_record(connection, record)
            self._insert_event(connection, event, state.run_id)
            admission = self._register_information(
                connection,
                event,
                state.run_id,
                normalized_information=normalized_information,
            )
            if managed_child_binding is not None and self._information_control is not None and (
                admission is None
                or admission.event_id != event.event_id
                or admission.run_id != state.run_id
                or admission.status != InformationRecordStatus.ADMITTED
            ):
                # A conflict can return the original inbound record instead of admitting this child.
                raise HubRuntimeError(
                    INFORMATION_STATE_CONFLICT,
                    "The managed child did not receive its own inbound admission.",
                )
            if workbench_feedback_check is not None and not self._workbench_feedback_verifier.verify_record(connection,record):
                raise ValueError("workbench feedback admission mapping is unavailable")
            return SubmissionResult(
                event_id=event.event_id,
                run_id=state.run_id,
                accepted=True,
                scheduled=True,
                current_status=state.status,
            )

    def register_managed_child_event(
        self, event: InboundEvent, *, scheduling_key: str,
        confirmation_policy: ConfirmationPolicy, binding: ManagedChildBinding,
    ) -> SubmissionResult:
        return self._register_event(
            event, scheduling_key=scheduling_key, confirmation_policy=confirmation_policy,
            normalized_information=self._information_adapter.adapt(event),
            managed_child_binding=binding,
        )

    def record_managed_child_evidence(
        self, run_id: RunId, evidence: ManagedChildRunEvidence, *,
        generation: int, lease_id: str,
    ) -> None:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            self._validate_lease(record, generation, lease_id)
            if record.managed_child_binding is None or record.state.status != HubRunStatus.RUNNING:
                raise ValueError("managed child evidence requires its active durable admission")
            previous = record.managed_child_evidence or ManagedChildRunEvidence()
            self._update_record(connection, replace(record, managed_child_evidence=previous.merge(evidence)))

    def get(self, run_id: RunId) -> RunRecord:
        row = self._database.read_one(
            "SELECT * FROM runs WHERE run_id = ?",
            (run_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RUN_NOT_FOUND,
                "Run was not found.",
                details={"run_id": run_id},
            )
        return self._decode_available_record(row)

    def recover_runnable(self) -> list[RunRecord]:
        with self._config_lock:
            crash_recovery_limit = self._crash_recovery_limit
        with self._database.transaction() as connection:
            rows = connection.execute(
                """
                SELECT * FROM runs
                WHERE status IN (?, ?)
                ORDER BY scheduling_key, queue_sequence
                """,
                (
                    HubRunStatus.QUEUED.value,
                    HubRunStatus.RUNNING.value,
                ),
            ).fetchall()
            recovered: list[RunRecord] = []
            for row in rows:
                try:
                    record = self._decode_record(row)
                except Exception as exc:
                    self._quarantine_recovery_record(connection, row, exc)
                    continue
                if record.state.status == HubRunStatus.RUNNING:
                    recovery_count = record.crash_recovery_count + 1
                    record = replace(
                        record,
                        state=(
                            record.state.transition(
                                HubRunStatus.CANCELLED,
                                cancellation_reason=(
                                    "run.crash_recovery_budget_exhausted"
                                ),
                            )
                            if recovery_count > crash_recovery_limit
                            else record.state.recover_after_crash()
                        ),
                        execution_lease_id=None,
                        execution_generation=None,
                        recovered_from_crash=(
                            recovery_count <= crash_recovery_limit
                        ),
                        crash_recovery_count=recovery_count,
                    )
                    self._update_record(connection, record)
                if record.state.status == HubRunStatus.QUEUED:
                    recovered.append(record)
            return recovered

    def list_activity_records(self) -> tuple[RunRecord, ...]:
        rows = self._database.read_all(
            "SELECT * FROM runs WHERE status IN (?, ?, ?, ?)",
            (HubRunStatus.QUEUED.value, HubRunStatus.RUNNING.value,
             HubRunStatus.WAITING_FOR_INPUT.value, HubRunStatus.WAITING_FOR_CONFIRMATION.value),
        )
        return tuple(self._decode_available_record(row) for row in rows)

    def list_waiting(self) -> tuple[RunRecord, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM runs
            WHERE status IN (?, ?)
            ORDER BY scheduling_key, queue_sequence
            """,
            (
                HubRunStatus.WAITING_FOR_INPUT.value,
                HubRunStatus.WAITING_FOR_CONFIRMATION.value,
            ),
        )
        return tuple(self._decode_available_record(row) for row in rows)

    def list_terminal_response_intents(self) -> tuple[RunRecord, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM runs
            WHERE status IN (?, ?)
            ORDER BY scheduling_key, queue_sequence
            """,
            (
                HubRunStatus.FAILED.value,
                HubRunStatus.TIMED_OUT.value,
            ),
        )
        records = tuple(self._decode_available_record(row) for row in rows)
        return tuple(
            record
            for record in records
            if record.terminal_response_intent is not None
        )

    @staticmethod
    def _quarantine_recovery_record(
        connection: sqlite3.Connection,
        row: Any,
        exc: Exception,
    ) -> None:
        run_id = str(row["run_id"])
        timestamp = utc_now().isoformat()
        connection.execute(
            """
            INSERT OR IGNORE INTO run_recovery_quarantine(
                run_id, original_status, reason_code, error_type,
                payload_sha256, quarantined_at
            ) VALUES(?, ?, ?, ?, ?, ?)
            """,
            (
                run_id,
                str(row["status"]),
                "run.recovery_record_invalid",
                type(exc).__name__,
                str(row["payload_sha256"]),
                timestamp,
            ),
        )
        connection.execute(
            """
            UPDATE runs
            SET status = ?, lease_id = NULL, lease_generation = NULL,
                updated_at = ?
            WHERE run_id = ?
            """,
            ("quarantined", timestamp, run_id),
        )

    def claim_for_execution(
        self,
        run_id: RunId,
        *,
        generation: int,
        lease_id: str,
    ) -> RunRecord:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            if record.state.status != HubRunStatus.QUEUED:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Only a queued run can be claimed.",
                )
            claimed = replace(
                record,
                state=record.state.transition(HubRunStatus.RUNNING),
                execution_lease_id=lease_id,
                execution_generation=generation,
                recovered_from_crash=False,
            )
            self._update_record(connection, claimed)
            if (
                self._information_control is not None
                and claimed.trigger_event.event_type != EventType.SYSTEM_EVENT
            ):
                self._information_control.claim_inbound_in_transaction(
                    connection,
                    claimed.trigger_event.event_id,
                    claimed.state.run_id,
                    claimed.state.started_at or utc_now(),
                )
            return claimed

    def replace_state(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        wait_model_binding: str | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        return self._replace_state(
            run_id,
            expected_revision=expected_revision,
            state=state,
            terminal_response_intent=None,
            wait_model_binding=wait_model_binding,
            generation=generation,
            lease_id=lease_id,
        )

    def replace_state_with_terminal_intent(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        terminal_response_intent: TerminalResponseIntent,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        return self._replace_state(
            run_id,
            expected_revision=expected_revision,
            state=state,
            terminal_response_intent=terminal_response_intent,
            generation=generation,
            lease_id=lease_id,
        )

    def _replace_state(
        self,
        run_id: RunId,
        *,
        expected_revision: int,
        state: HubRunState,
        wait_model_binding: str | None = None,
        terminal_response_intent: TerminalResponseIntent | None,
        generation: int | None,
        lease_id: str | None,
    ) -> RunRecord:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            self._validate_revision(record, expected_revision, state)
            if terminal_response_intent is not None and state.status not in {
                HubRunStatus.FAILED,
                HubRunStatus.TIMED_OUT,
            }:
                raise HubRuntimeError(
                    HUB_INVALID_TRANSITION,
                    "Terminal response intent requires a failed or timed-out run.",
                )
            self._validate_lease(record, generation, lease_id)
            updated = replace(
                record,
                state=state,
                wait_model_binding=wait_model_binding if state.pending_interaction is not None else None,
                terminal_response_intent=terminal_response_intent,
                execution_lease_id=(
                    record.execution_lease_id
                    if state.status == HubRunStatus.RUNNING
                    else None
                ),
                execution_generation=(
                    record.execution_generation
                    if state.status == HubRunStatus.RUNNING
                    else None
                ),
            )
            self._update_record(connection, updated)
            return updated

    def advance_phase(
        self,
        run_id: RunId,
        phase: HubRunPhase,
        *,
        current_invocation_id: InvocationId | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> RunRecord:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            self._validate_lease(record, generation, lease_id)
            updated = replace(
                record,
                state=record.state.advance_phase(
                    phase,
                    current_invocation_id=current_invocation_id,
                ),
            )
            self._update_record(connection, updated)
            return updated

    def allocate_response_sequence(self, run_id: RunId) -> int:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            sequence = record.next_response_sequence
            self._update_record(
                connection,
                replace(
                    record,
                    next_response_sequence=sequence + 1,
                ),
            )
            return sequence

    def enqueue_response_with_sequence(
        self,
        outbox_database: SQLiteDatabase,
        response: HubResponse,
        enqueue: Callable[[sqlite3.Connection, HubResponse], tuple[HubResponse, bool]],
    ) -> tuple[HubResponse, bool] | None:
        if outbox_database is not self._database:
            raise ValueError("The run repository and response outbox must share a SQLite owner.")
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, response.run_id)
            if native_response_delivery_closed(record, response.reply_target):
                return None
            sequence = record.next_response_sequence
            if sequence < 1:
                raise HubRuntimeError(HUB_STATE_DATABASE_FAILED, "Invalid run response sequence.")
            stored, inserted = enqueue(connection, response.model_copy(update={"sequence": sequence}))
            if inserted:
                self._update_record(connection, replace(record, next_response_sequence=sequence + 1))
            return stored, inserted

    def cancel_if_active(self, run_id: RunId, reason: str) -> RunRecord:
        with self._database.transaction() as connection:
            record = self._get_in_transaction(connection, run_id)
            if record.state.status not in {
                HubRunStatus.QUEUED,
                HubRunStatus.RUNNING,
                HubRunStatus.WAITING_FOR_INPUT,
                HubRunStatus.WAITING_FOR_CONFIRMATION,
            }:
                return record
            updated = replace(
                record,
                state=record.state.transition(
                    HubRunStatus.CANCELLED,
                    cancellation_reason=reason,
                ),
                execution_lease_id=None,
                execution_generation=None,
            )
            self._update_record(connection, updated)
            return updated

    def status_counts(self) -> dict[str, int]:
        counts = {status.value: 0 for status in HubRunStatus}
        for row in self._database.read_all(
            "SELECT status, COUNT(*) AS count FROM runs GROUP BY status"
        ):
            counts[str(row["status"])] = int(row["count"])
        return counts

    def close_native_response_delivery(
        self, run_id: RunId, *, reason_code: str
    ) -> RunRecord:
        with self._database.transaction() as connection:
            return self.close_native_response_delivery_in_transaction(
                connection, run_id, reason_code=reason_code
            )

    def close_native_response_delivery_in_transaction(
        self, connection: sqlite3.Connection, run_id: RunId, *, reason_code: str
    ) -> RunRecord:
        record = self._get_in_transaction(connection, run_id)
        updated = close_native_response_record(record, reason_code=reason_code)
        if updated is not record:
            self._update_record(connection, updated)
        return updated

    def close_native_conversations_for_startup_in_transaction(
        self, connection: sqlite3.Connection, *, owner_id: str, reason_code: str
    ) -> tuple[str, ...]:
        if reason_code not in {NATIVE_CONVERSATION_INTERRUPTED, NATIVE_CONVERSATION_RELOADED}:
            raise ValueError("invalid native conversation recovery reason")
        cold_start = reason_code == NATIVE_CONVERSATION_INTERRUPTED
        rows = connection.execute(
            """
            WITH pending_native AS (
                SELECT run_id FROM response_outbox
                WHERE adapter = ? AND instance_id = ? AND status IN (?, ?)
            )
            SELECT r.*, r.run_id IN (SELECT run_id FROM pending_native) AS pending_native_delivery
            FROM runs r
            WHERE r.status IN (?, ?, ?, ?, ?, ?)
               OR r.run_id IN (SELECT run_id FROM pending_native)
            ORDER BY r.queue_sequence
            """,
            (
                "native_frontend",
                "native-default",
                ResponseDeliveryStatus.PENDING.value,
                ResponseDeliveryStatus.LEASED.value,
                HubRunStatus.QUEUED.value,
                HubRunStatus.RUNNING.value,
                HubRunStatus.WAITING_FOR_INPUT.value,
                HubRunStatus.WAITING_FOR_CONFIRMATION.value,
                HubRunStatus.FAILED.value,
                HubRunStatus.TIMED_OUT.value,
            ),
        ).fetchall()
        closed: list[str] = []
        for row in rows:
            try:
                record = self._decode_available_record(row)
            except Exception:
                if not cold_start:
                    raise
                # Ordinary recovery still owns invalid records whose origin we cannot establish.
                continue
            if not is_native_default_run(record, owner_id=owner_id):
                continue
            if cold_start:
                event = record.root_event
                if (
                    event.event_type != EventType.MESSAGE
                    or (not event.direct_user_interaction and vision_observer_event_scope(event) is None)
                    or event.actor.kind != ActorKind.USER
                    or event.session.scope != SessionScope.DIRECT
                    or record.managed_child_binding is not None
                ):
                    continue
                if (
                    record.state.status in {HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}
                    and not row["pending_native_delivery"]
                ):
                    # An already settled error is not an abandoned consumer. Only
                    # an unmaterialized terminal intent could still republish.
                    intent = record.terminal_response_intent
                    if intent is None or connection.execute(
                        "SELECT 1 FROM response_outbox WHERE run_id = ? AND emission_key = ?",
                        (record.state.run_id, intent.emission_key),
                    ).fetchone() is not None:
                        continue
            updated = close_native_response_record(record, reason_code=reason_code)
            if updated is not record:
                self._update_record(connection, updated)
            closed.append(record.state.run_id)
        return tuple(closed)

    def _register_interaction(
        self,
        connection: sqlite3.Connection,
        event: InboundEvent,
        confirmation_policy: ConfirmationPolicy,
    ) -> SubmissionResult:
        payload = event.payload
        if not isinstance(payload, InteractionResponsePayload):
            raise AssertionError("interaction event has incompatible payload")
        record = self._get_in_transaction(connection, payload.run_id)
        pending = record.state.pending_interaction
        expected_status = {
            InteractionKind.INPUT: HubRunStatus.WAITING_FOR_INPUT,
            InteractionKind.CONFIRMATION: HubRunStatus.WAITING_FOR_CONFIRMATION,
        }[payload.interaction_kind]
        if (
            not same_interaction_session(record.root_event, event)
            or (payload.interaction_kind == InteractionKind.INPUT
                and not same_interaction_actor(record.root_event, event))
            or record.state.status != expected_status
            or pending is None
            or pending.interaction_id != payload.interaction_id
            or pending.kind != payload.interaction_kind
            or (
                pending.expires_at is not None
                and pending.expires_at <= utc_now()
            )
        ):
            raise HubRuntimeError(
                HUB_INTERACTION_MISMATCH,
                "Interaction response does not match the pending interaction.",
            )
        authorization = ConfirmationAuthorization.NOT_REQUIRED
        if payload.interaction_kind == InteractionKind.CONFIRMATION:
            decision = confirmation_policy.authorize(
                root_event=record.root_event,
                response_event=event,
                pending_interaction=pending,
            )
            authorization = (
                ConfirmationAuthorization.AUTHORIZED
                if decision.authorized
                else ConfirmationAuthorization.DENIED
            )
            if not decision.authorized:
                updated = replace(
                    record,
                    interaction_events=(*record.interaction_events, event),
                )
                self._update_record(connection, updated)
                self._insert_event(connection, event, payload.run_id)
                self._register_information(connection, event, payload.run_id)
                return SubmissionResult(
                    event_id=event.event_id,
                    run_id=payload.run_id,
                    accepted=True,
                    scheduled=False,
                    confirmation_authorization=authorization,
                    current_status=record.state.status,
                )
        updated = replace(
            record,
            state=record.state.transition(HubRunStatus.QUEUED),
            trigger_event=event,
            interaction_events=(*record.interaction_events, event),
            queue_sequence=self._next_queue_sequence(connection),
            execution_lease_id=None,
            execution_generation=None,
        )
        self._update_record(connection, updated)
        self._insert_event(connection, event, payload.run_id)
        self._register_information(connection, event, payload.run_id)
        return SubmissionResult(
            event_id=event.event_id,
            run_id=payload.run_id,
            accepted=True,
            scheduled=True,
            resumed=True,
            confirmation_authorization=authorization,
            current_status=updated.state.status,
        )

    def _register_information(
        self,
        connection: sqlite3.Connection,
        event: InboundEvent,
        run_id: RunId,
        *,
        normalized_information: ChannelNormalizedInformation | None = None,
    ) -> InformationRecord | None:
        if (
            self._information_control is None
            or event.event_type == EventType.SYSTEM_EVENT
        ):
            return None
        information = normalized_information or self._information_adapter.adapt(event)
        return self._information_control.register_admission_in_transaction(
            connection,
            information,
            event_id=event.event_id,
            run_id=run_id,
        )

    def _get_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_id: RunId,
    ) -> RunRecord:
        row = connection.execute(
            "SELECT * FROM runs WHERE run_id = ?",
            (run_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(HUB_RUN_NOT_FOUND, "Run was not found.")
        return self._decode_available_record(row)

    def _decode_available_record(self, row: Any) -> RunRecord:
        if str(row["status"]) == "quarantined":
            raise HubRuntimeError(
                HUB_RUN_QUARANTINED,
                "The run was quarantined because its persisted record is invalid.",
                details={"run_id": str(row["run_id"])},
            )
        return self._decode_record(row)

    def _insert_record(
        self,
        connection: sqlite3.Connection,
        record: RunRecord,
    ) -> None:
        encoded = self._encode_record(record)
        connection.execute(
            """
            INSERT INTO runs(
                run_id, status, revision, scheduling_key, queue_sequence,
                next_response_sequence, lease_id, lease_generation,
                payload_codec, payload, payload_sha256, payload_bytes,
                updated_at, admission_ack_state, admission_ack_scope
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            self._record_parameters(record, encoded),
        )

    def _update_record(
        self,
        connection: sqlite3.Connection,
        record: RunRecord,
    ) -> None:
        encoded = self._encode_record(record)
        cursor = connection.execute(
            """
            UPDATE runs SET
                status = ?, revision = ?, scheduling_key = ?,
                queue_sequence = ?, next_response_sequence = ?,
                lease_id = ?, lease_generation = ?, payload_codec = ?,
                payload = ?, payload_sha256 = ?, payload_bytes = ?,
                updated_at = ?, admission_ack_state = ?, admission_ack_scope = ?
            WHERE run_id = ?
            """,
            (*self._record_parameters(record, encoded)[1:], record.state.run_id),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "Run state update did not affect one record.",
            )

    def _record_parameters(
        self,
        record: RunRecord,
        encoded: EncodedPayload,
    ) -> tuple[Any, ...]:
        ack_state, ack_scope = self._ack_index(record)
        return (
            record.state.run_id,
            record.state.status.value,
            record.state.revision,
            record.scheduling_key,
            record.queue_sequence,
            record.next_response_sequence,
            record.execution_lease_id,
            record.execution_generation,
            encoded.codec,
            encoded.payload,
            encoded.sha256,
            encoded.uncompressed_bytes,
            record.state.updated_at.isoformat(),
            ack_state,
            ack_scope,
        )

    @staticmethod
    def _ack_index(record: RunRecord) -> tuple[str, str | None]:
        if type(record.admission_ack_confirmed) is not bool or type(record.admission_ack_classified) is not bool:
            raise ValueError("stored admission acknowledgement flags are invalid")
        key = record.admission_ack_key
        if (key is not None and (not isinstance(key, AdmissionAckKey) or not record.admission_ack_classified)
                or record.admission_ack_confirmed and key is None):
            raise ValueError("stored admission acknowledgement state is inconsistent")
        if not record.admission_ack_classified:
            return "legacy", None
        if key is None:
            return "not_required", None
        return ("confirmed" if record.admission_ack_confirmed else "pending"), key.scope_key

    def _encode_record(self, record: RunRecord) -> EncodedPayload:
        return self._codec.encode(
            {
                "state": record.state.model_dump(mode="json"),
                "root_event": record.root_event.model_dump(mode="json"),
                "trigger_event": record.trigger_event.model_dump(mode="json"),
                "interaction_events": [
                    event.model_dump(mode="json")
                    for event in record.interaction_events
                ],
                "recovered_from_crash": record.recovered_from_crash,
                "crash_recovery_count": record.crash_recovery_count,
                "terminal_response_intent": (
                    record.terminal_response_intent.model_dump(mode="json")
                    if record.terminal_response_intent is not None
                    else None
                ),
                "native_response_closed_reason": record.native_response_closed_reason,
                "managed_child_binding": (
                    record.managed_child_binding.model_dump(mode="json")
                    if record.managed_child_binding is not None else None
                ),
                "managed_child_run_ids": list(record.managed_child_run_ids),
                "managed_child_evidence": (
                    record.managed_child_evidence.model_dump(mode="json")
                    if record.managed_child_evidence is not None else None
                ),
                "admission_ack_key": asdict(record.admission_ack_key) if record.admission_ack_key is not None else None,
                "admission_ack_confirmed": record.admission_ack_confirmed,
                "admission_ack_classified": record.admission_ack_classified,
                **({"wait_model_binding": record.wait_model_binding} if record.wait_model_binding else {}),
            }
        )

    def _decode_record(self, row: Any) -> RunRecord:
        payload = self._codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
        )
        closed_reason = payload.get("native_response_closed_reason")
        if closed_reason is not None and closed_reason not in NATIVE_RESPONSE_CLOSURE_REASONS:
            raise ValueError("stored native response closure reason is invalid")
        record = RunRecord(
            state=HubRunState.model_validate(payload["state"]),
            root_event=InboundEvent.model_validate(payload["root_event"]),
            trigger_event=InboundEvent.model_validate(
                payload["trigger_event"]
            ),
            scheduling_key=str(row["scheduling_key"]),
            queue_sequence=int(row["queue_sequence"]),
            interaction_events=tuple(
                InboundEvent.model_validate(item)
                for item in payload["interaction_events"]
            ),
            next_response_sequence=int(row["next_response_sequence"]),
            execution_lease_id=row["lease_id"],
            execution_generation=row["lease_generation"],
            recovered_from_crash=bool(
                payload.get("recovered_from_crash", False)
            ),
            crash_recovery_count=int(payload.get("crash_recovery_count", 0)),
            terminal_response_intent=(
                TerminalResponseIntent.model_validate(
                    payload["terminal_response_intent"]
                )
                if payload.get("terminal_response_intent") is not None
                else None
            ),
            native_response_closed_reason=closed_reason,
            managed_child_binding=(
                ManagedChildBinding.model_validate(payload["managed_child_binding"])
                if payload.get("managed_child_binding") is not None else None
            ),
            managed_child_run_ids=tuple(payload.get("managed_child_run_ids", ())),
            managed_child_evidence=(
                ManagedChildRunEvidence.model_validate(payload["managed_child_evidence"])
                if payload.get("managed_child_evidence") is not None else None
            ),
            admission_ack_key=AdmissionAckKey(**payload["admission_ack_key"]) if payload.get("admission_ack_key") is not None else None,
            admission_ack_confirmed=payload.get("admission_ack_confirmed", False),
            admission_ack_classified=payload.get("admission_ack_classified", False),
            wait_model_binding=payload.get("wait_model_binding"),
        )
        if (record.state.run_id != row["run_id"]
                or self._ack_index(record) != (row["admission_ack_state"], row["admission_ack_scope"])):
            raise ValueError("stored admission acknowledgement index does not match its original Run")
        return record

    def _insert_event(
        self,
        connection: sqlite3.Connection,
        event: InboundEvent,
        run_id: RunId,
    ) -> None:
        encoded = self._codec.encode(event.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO inbound_events(
                event_id, deduplication_key, run_id, payload_codec,
                payload, payload_sha256, payload_bytes
            ) VALUES(?, ?, ?, ?, ?, ?, ?)
            """,
            (
                event.event_id,
                event.deduplication_key,
                run_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
            ),
        )

    @staticmethod
    def _next_queue_sequence(connection: sqlite3.Connection) -> int:
        row = connection.execute(
            "SELECT COALESCE(MAX(queue_sequence), 0) + 1 FROM runs"
        ).fetchone()
        return int(row[0])

    @staticmethod
    def _validate_revision(
        record: RunRecord,
        expected_revision: int,
        state: HubRunState,
    ) -> None:
        if record.state.revision != expected_revision:
            raise HubRuntimeError(
                HUB_INVALID_TRANSITION,
                "Run state changed concurrently.",
                retryable=True,
            )
        if state.run_id != record.state.run_id:
            raise HubRuntimeError(
                HUB_INVALID_TRANSITION,
                "Replacement state belonged to another run.",
            )
        if state.revision != expected_revision + 1:
            raise HubRuntimeError(
                HUB_INVALID_TRANSITION,
                "Replacement state does not follow the current revision.",
            )

    @staticmethod
    def _validate_lease(
        record: RunRecord,
        generation: int | None,
        lease_id: str | None,
    ) -> None:
        if generation is None and lease_id is None:
            return
        if (
            generation is None
            or lease_id is None
            or record.execution_generation != generation
            or record.execution_lease_id != lease_id
        ):
            raise HubRuntimeError(
                HUB_INVALID_TRANSITION,
                "Run execution lease is stale.",
                retryable=True,
            )
