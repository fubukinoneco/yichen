from __future__ import annotations

from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import HubRunState,HubRunStatus,HubResponse,HubResponseKind,ResponseTextItem,response_id_for_emission
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.framework_pdi import admission_ack_for,PDI_DELIVERY_ADAPTER
from core.beichen_hub.run_repository import RunRecord
from .runtime_factories import message_event
from .test_framework_pdi_ack_recovery import open_owner,frozen_event,register


PREFIXES=("yichen.framework.main:pdi-desktop:","yichen.framework.main:pdi-desktop-v2:")


def audit(state,*,active=frozenset(),limit=4096):
    key=admission_ack_for(frozen_event()).scope_key
    return state.run_repository.audit_admission_inventory(record_selector=lambda record:record.admission_ack_key.scope_key==key,
        settlement_scope_keys=frozenset({key}),output_is_settled=lambda record,output:True,
        candidate_event_prefixes=PREFIXES,candidate_output_adapters=(PDI_DELIVERY_ADAPTER,),active_run_ids=active,limit=limit)


def bulk_history(state,count,*,pdi):
    records=[];repo=state.run_repository
    with state._database.transaction() as connection:
        for number in range(count):
            event=frozen_event(event_id=f"{number:032x}") if pdi else message_event(f"native-history:{number}")
            if not pdi: event=event.model_copy(update={"source":event.source.model_copy(update={"adapter":"native_frontend","instance_id":"native-default"})})
            run=HubRunState.create(event.event_id).transition(HubRunStatus.RUNNING).transition(HubRunStatus.COMPLETED)
            record=RunRecord(state=run,root_event=event,trigger_event=event,scheduling_key=scheduling_key_for_event(event),
                queue_sequence=number+1,admission_ack_classified=True,admission_ack_key=admission_ack_for(event),admission_ack_confirmed=pdi)
            repo._insert_record(connection,record);repo._insert_event(connection,event,run.run_id)
            repo._register_information(connection,event,run.run_id)
            records.append(record)
    return records


def test_large_native_and_settled_pdi_history_is_not_a_lifetime_capacity_limit(tmp_path):
    state=open_owner(tmp_path)
    try:
        bulk_history(state,4100,pdi=False)
        records=bulk_history(state,4100,pdi=True)
        snapshot=audit(state)
        assert snapshot.accepted_run_count==4100 and snapshot.unsettled_run_ids==()
        # A terminal status does not erase an original still-active producer.
        assert audit(state,active=frozenset({records[0].state.run_id})).unsettled_run_ids==(records[0].state.run_id,)
        with state._database.transaction() as connection:
            for record in records:state.run_repository._update_record(connection,replace(record,admission_ack_confirmed=False))
        with pytest.raises(ValueError,match="unsettled budget"):audit(state)
    finally:state.stop()


@pytest.mark.parametrize("lane",["dedup","output"])
def test_independent_original_indexes_expose_pdi_misclassified_as_not_required(tmp_path,lane):
    state=open_owner(tmp_path)
    try:
        event=frozen_event();run=register(state,event).run_id
        if lane=="output":
            response=HubResponse(response_id=response_id_for_emission(run,"original"),run_id=run,inbound_event_id=event.event_id,
                sequence=1,kind=HubResponseKind.FINAL,reply_target=event.reply_target,items=[ResponseTextItem(text="original")])
            state.response_outbox.enqueue(response,emission_key="original")
        with state._database.transaction() as connection:
            connection.execute("UPDATE runs SET admission_ack_state='not_required',admission_ack_scope=NULL WHERE run_id=?",(run,))
            if lane=="output":connection.execute("UPDATE inbound_events SET deduplication_key='damaged-original-dedup' WHERE run_id=?",(run,))
        with pytest.raises(ValueError,match="index does not match"):audit(state)
    finally:state.stop()


def test_bad_candidate_unknown_and_interrupted_audit_never_return_empty_success(tmp_path,monkeypatch):
    from core.beichen_hub.state_store import run_repository as module
    state=open_owner(tmp_path)
    try:
        register(state,frozen_event())
        ticks=iter([0.0,11.0])
        with monkeypatch.context() as patch:
            patch.setattr(module,"time",SimpleNamespace(monotonic=lambda:next(ticks)))
            with pytest.raises(TimeoutError,match="incomplete"):audit(state)
        assert audit(state).unsettled_run_ids
        with state._database.transaction() as connection:connection.execute("UPDATE runs SET payload_sha256=?",("0"*64,))
        with pytest.raises(Exception):audit(state)
    finally:state.stop()
