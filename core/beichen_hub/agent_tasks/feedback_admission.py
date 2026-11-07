from __future__ import annotations

from dataclasses import dataclass
import time

from .contracts import AgentTask
from .workbench_delivery import build_workbench_feedback_from_task
from ..information_control.adapters import LegacyInboundEventAdapter


@dataclass(frozen=True,slots=True)
class _WorkbenchFeedbackAdmissionCheck:
    verifier: WorkbenchFeedbackAdmissionVerifier
    task_id: str
    task_revision: int
    owner_run_id: str
    owner_path: object

    def __call__(self,connection,event) -> None:
        task,owner=self.verifier._owner(connection,event.event_id)
        if task.task_id!=self.task_id or task.revision!=self.task_revision or task.owner_run_id!=self.owner_run_id:
            raise ValueError("workbench feedback admission changed")
        self.verifier._verify_event(task,owner,event)
        if LegacyInboundEventAdapter().channel_path(owner.root_event)!=self.owner_path:
            raise ValueError("workbench feedback owner path changed")


class WorkbenchFeedbackAdmissionVerifier:
    """Original Core Task/Run owner proof, not a source or native authority.

    Installed only by application composition. These methods perform local
    reads on the caller's existing owner transaction, never another lock/IPC.
    """
    def __init__(self,run_repository,task_repository):
        if run_repository._database is not task_repository._database:
            raise ValueError("workbench feedback owners do not share the original database")
        self.runs=run_repository
        self.tasks=task_repository

    def _owner(self,connection,event_id):
        row=connection.execute("SELECT * FROM agent_tasks WHERE feedback_event_id=?",(event_id,)).fetchone()
        if row is None: raise ValueError("workbench feedback task is unavailable")
        task=self.tasks._decode(row)
        if task.task_kind!="workbench_task" or not task.status.terminal or task.finished_at is None:
            raise ValueError("workbench feedback task is not terminal")
        owner_row=connection.execute("SELECT * FROM runs WHERE run_id=?",(task.owner_run_id,)).fetchone()
        if owner_row is None: raise ValueError("workbench feedback owner is unavailable")
        owner=self.runs._verify_ack_record(connection,owner_row,self.runs._ack_resolver())
        return task,owner

    @staticmethod
    def _verify_event(task,owner,event):
        expected=build_workbench_feedback_from_task(task,owner.root_event)
        # received_at is the original Core intake time, not business payload.
        expected=expected.model_copy(update={"received_at":event.received_at})
        if expected!=event:
            raise ValueError("workbench feedback does not match the original builder")

    def prepare(self,task:AgentTask,event):
        with self.runs._database.transaction() as connection:
            current,owner=self._owner(connection,event.event_id)
            if current!=task: raise ValueError("workbench feedback task changed")
            self._verify_event(current,owner,event)
            existing=connection.execute("SELECT r.* FROM inbound_events e JOIN runs r ON r.run_id=e.run_id WHERE e.event_id=?",(event.event_id,)).fetchone()
            if existing is not None:
                record=self.runs._decode_available_record(existing)
                self._verify_event(current,owner,record.root_event)
                self.runs._verify_original_admission(connection,record)
                event=record.root_event
        path=LegacyInboundEventAdapter().channel_path(owner.root_event)
        if path.path_key!=owner.scheduling_key: raise ValueError("workbench feedback owner path is invalid")
        return event,_WorkbenchFeedbackAdmissionCheck(self,task.task_id,task.revision,task.owner_run_id,path)

    def verify_record(self,connection,record) -> bool:
        row=connection.execute("SELECT task_id,owner_run_id FROM agent_tasks WHERE feedback_event_id=? AND task_kind='workbench_task'",
            (record.root_event.event_id,)).fetchone()
        if row is None: return False
        owner_row=connection.execute("SELECT * FROM runs WHERE run_id=?",(row['owner_run_id'],)).fetchone()
        if owner_row is None: raise ValueError("workbench feedback owner is unavailable")
        owner=self.runs._decode_available_record(owner_row)
        if owner.admission_ack_key is None:
            # Ordinary non-PDI Workbench callbacks keep their existing path.
            if self.runs._ack_resolver()(owner.root_event) is None: return False
            raise ValueError("workbench feedback owner admission is unknown")
        task,owner=self._owner(connection,record.root_event.event_id)
        self._verify_event(task,owner,record.root_event)
        if record.scheduling_key!=owner.scheduling_key:
            raise ValueError("workbench feedback owner path changed")
        self.runs._verify_original_admission(connection,record)
        return True

    def inspect_owner(self,task_id,owner_run_id):
        with self.runs._database.transaction() as connection:
            row=connection.execute("SELECT * FROM agent_tasks WHERE task_id=? AND owner_run_id=? AND task_kind='workbench_task'",
                (task_id,owner_run_id)).fetchone()
            if row is None:raise ValueError("workbench feedback task owner is unavailable")
            task=self.tasks._decode(row)
            row=connection.execute("SELECT * FROM runs WHERE run_id=?",(owner_run_id,)).fetchone()
            if row is None:raise ValueError("workbench feedback owner is unavailable")
            owner=self.runs._decode_available_record(row)
            if owner.admission_ack_key is None:
                if self.runs._ack_resolver()(owner.root_event) is not None:
                    raise ValueError("workbench feedback owner admission is unknown")
                return task,owner,None
            owner=self.runs._verify_ack_record(connection,row,self.runs._ack_resolver())
            feedback=None
            if task.feedback_event_id is not None:
                row=connection.execute("SELECT r.* FROM inbound_events e JOIN runs r ON r.run_id=e.run_id WHERE e.event_id=?",
                    (task.feedback_event_id,)).fetchone()
                if row is not None:
                    feedback=self.runs._decode_available_record(row)
                    if not self.verify_record(connection,feedback):
                        raise ValueError("workbench feedback original mapping is unavailable")
            return task,owner,feedback

    def settlement_debt(self,connection,scope_keys,active_run_ids,deadline,limit):
        if not scope_keys:return ()
        placeholders=",".join("?" for _ in scope_keys)
        cursor=connection.execute(f"""SELECT t.*,r.run_id AS original_owner
            FROM agent_tasks t LEFT JOIN runs r ON r.run_id=t.owner_run_id
            WHERE t.task_kind='workbench_task' AND (r.run_id IS NULL OR r.admission_ack_scope IN ({placeholders}))
            ORDER BY t.task_id""",tuple(sorted(scope_keys)))
        debt=set()
        def retain(run_id):
            debt.add(run_id)
            if len(debt)>limit:raise ValueError("admission inventory unsettled budget exceeded")
        while rows:=cursor.fetchmany(64):
            for row in rows:
                if time.monotonic()>=deadline:raise TimeoutError("workbench feedback inventory is incomplete")
                if row['original_owner'] is None:raise ValueError("workbench feedback owner is unavailable")
                task=self.tasks._decode(row)
                if not task.status.terminal:
                    retain(task.owner_run_id);continue
                if task.feedback_event_id is None:continue
                feedback=connection.execute("SELECT r.* FROM inbound_events e JOIN runs r ON r.run_id=e.run_id WHERE e.event_id=?",
                    (task.feedback_event_id,)).fetchone()
                if feedback is None:
                    if task.feedback_accepted_at is not None:raise ValueError("workbench feedback accepted Run is unavailable")
                    retain(task.owner_run_id);continue
                record=self.runs._decode_available_record(feedback)
                if not self.verify_record(connection,record):raise ValueError("workbench feedback original mapping is unavailable")
                if task.feedback_accepted_at is None or not self._feedback_settled(connection,record,active_run_ids,deadline):
                    retain(record.state.run_id)
        return tuple(sorted(debt))

    def list_for_reproof(self,scope_key,limit,cursor):
        self.runs._ack_scope(scope_key)
        if type(limit) is not int or not 1<=limit<=40 or (cursor is not None and (not isinstance(cursor,str) or not 1<=len(cursor)<=512)):
            raise ValueError("workbench feedback reproof page is invalid")
        with self.runs._database.transaction() as connection:
            self.runs._require_ack_classified(connection)
            query="""SELECT f.* FROM agent_tasks t JOIN runs o ON o.run_id=t.owner_run_id
                JOIN inbound_events e ON e.event_id=t.feedback_event_id JOIN runs f ON f.run_id=e.run_id
                WHERE t.task_kind='workbench_task' AND o.admission_ack_scope=?"""
            if cursor is not None:
                anchor=connection.execute(query+" AND f.run_id=?",(scope_key,cursor)).fetchone()
                if anchor is None or not self.verify_record(connection,self.runs._decode_available_record(anchor)):
                    raise ValueError("workbench feedback reproof cursor is invalid")
            rows=connection.execute(query+" AND f.status IN ('queued','running','waiting_for_input','waiting_for_confirmation') AND f.run_id>? ORDER BY f.run_id LIMIT ?",
                (scope_key,cursor or "",limit+1)).fetchall()
            records=[]
            for row in rows[:limit]:
                record=self.runs._decode_available_record(row)
                if not self.verify_record(connection,record):raise ValueError("workbench feedback original mapping is unavailable")
                task,owner=self._owner(connection,record.root_event.event_id)
                records.append((task,owner,record))
            return tuple(records),records[-1][2].state.run_id if len(rows)>limit else None

    def _feedback_settled(self,connection,record,active_run_ids,deadline):
        from ..contracts import HubRunStatus,HubResponse,ResponseDeliveryStatus
        from ..contracts.common import response_id_for_emission
        if (record.state.run_id in active_run_ids or record.execution_lease_id is not None
                or record.state.status not in {HubRunStatus.COMPLETED,HubRunStatus.CANCELLED,HubRunStatus.FAILED,HubRunStatus.TIMED_OUT}):
            return False
        intent=record.terminal_response_intent
        intent_response=None if intent is None else response_id_for_emission(record.state.run_id,intent.emission_key)
        intent_found=intent is None
        sequence=0;settled=True
        cursor=connection.execute("SELECT * FROM response_outbox WHERE run_id=? ORDER BY sequence",(record.state.run_id,))
        while rows:=cursor.fetchmany(64):
            for row in rows:
                if time.monotonic()>=deadline:raise TimeoutError("workbench feedback inventory is incomplete")
                sequence+=1
                response=HubResponse.model_validate(self.runs._codec.decode(codec=str(row['payload_codec']),payload=bytes(row['payload']),
                    sha256=str(row['payload_sha256']),declared_bytes=row['payload_bytes']))
                if (response.run_id!=record.state.run_id or response.response_id!=row['response_id']
                        or response.sequence!=row['sequence'] or response.sequence!=sequence):
                    raise ValueError("workbench feedback output evidence mismatch")
                if (ResponseDeliveryStatus(row['status'])!=ResponseDeliveryStatus.DELIVERED
                        or row['lease_id'] is not None or row['lease_expires_at'] is not None):settled=False
                if response.response_id==intent_response:
                    intent_found=(response.kind,response.items,response.metadata)==(intent.kind,intent.items,intent.metadata)
        return settled and intent_found and sequence==record.next_response_sequence-1
