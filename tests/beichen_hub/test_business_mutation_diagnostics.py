from __future__ import annotations

import json
import pytest

from core.beichen_hub.business_mutation_diagnostics import (
    journal_request_metadata, journal_result_metadata, journal_mutation_projection,
)
from core.beichen_hub.contracts import (ToolExecutionRequest, ToolExecutionResult,
    ToolExecutionStatus, TraceCategory, TraceRecord, canonical_json_hash,
    new_execution_id, new_invocation_id, new_run_id, new_tool_call_id, utc_now)
from core.beichen_hub.xingshi_graph.recorder import _tool_request_trace_payload, _tool_result_trace_payload

CAP = 'beichen.xingshi.mutate_business'
NAME = 'xingshi_mutate_business'


def pair(*, dataset='weekly_journals', refs=None, action='create', disposition='created'):
    arguments = {'dataset': dataset, 'action': action, 'source_refs': [] if refs is None else refs,
        'reason': 'PRIVATE-REASON', 'payload': {'content': 'PRIVATE-CONTENT'}}
    request = ToolExecutionRequest(run_id=new_run_id(), invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(), item_index=0, capability_id=CAP, llm_name=NAME,
        arguments=arguments, arguments_hash=canonical_json_hash(arguments), catalog_generation=1, catalog_hash='0' * 64)
    result = ToolExecutionResult(execution_id=request.execution_id, run_id=request.run_id,
        invocation_id=request.invocation_id, tool_call_id=request.tool_call_id, item_index=0,
        capability_id=CAP, llm_name=NAME, status=ToolExecutionStatus.SUCCEEDED,
        output={'dataset': dataset, 'action': action, 'disposition': disposition,
            'record_id': 'PRIVATE-ID', 'mutation_id': 'PRIVATE-MUTATION', 'modified_at': 'PRIVATE-TIME'},
        catalog_generation=1, catalog_hash='0' * 64, started_at=utc_now(), finished_at=utc_now())
    call = TraceRecord(category=TraceCategory.TOOL_CALL, name='tool.execution.requested',
        source_component='test', run_id=request.run_id, tool_call_id=request.tool_call_id,
        payload=_tool_request_trace_payload(request))
    reply = TraceRecord(category=TraceCategory.TOOL_RESULT, name='tool.execution.succeeded',
        source_component='test', run_id=request.run_id, tool_call_id=request.tool_call_id,
        payload=_tool_result_trace_payload(result))
    return request, call, reply


def project(request, records, *, truncated=False):
    return journal_mutation_projection(records, {request.execution_id: 1},
        run_id=request.run_id, history_truncated=truncated)


@pytest.mark.parametrize('dataset', ['weekly_journals', 'monthly_journals', 'yearly_journals'])
def test_original_recorder_pair_proves_only_safe_explicit_empty_journal_metadata(dataset):
    request, call, reply = pair(dataset=dataset)
    rows = project(request, [call, reply])
    assert len(rows) == 1
    assert rows[0]['complete_evidence'] is True
    assert rows[0]['explicit_empty_source_refs_succeeded'] is True
    assert rows[0]['request']['dataset'] == dataset
    for value in (call.payload, reply.payload, rows):
        encoded = json.dumps(value)
        for secret in ('PRIVATE-', 'reason', 'content', 'record_id', 'mutation_id', 'modified_at'):
            assert secret not in encoded


@pytest.mark.parametrize('arguments,shape,count', [
    ({}, 'missing', None), ({'source_refs': None}, 'invalid', None),
    ({'source_refs': ''}, 'invalid', None), ({'source_refs': False}, 'invalid', None),
    ({'source_refs': [True]}, 'invalid', None), ({'source_refs': [1]}, 'invalid', None),
    ({'source_refs': ['PRIVATE-REF'] * 129}, 'invalid', None),
    ({'source_refs': ['PRIVATE-REF']}, 'array', 1), ({'source_refs': []}, 'array', 0),
])
def test_missing_invalid_and_over_bound_references_never_become_zero(arguments, shape, count):
    value = journal_request_metadata(CAP, NAME, {'dataset': 'weekly_journals', 'action': 'create', **arguments})
    assert value['source_refs_shape'] == shape
    assert value['source_ref_count'] == count
    assert value['source_refs_present'] is ('source_refs' in arguments)
    assert 'PRIVATE' not in json.dumps(value)


@pytest.mark.parametrize('field,value', [('capability_id', 'other'), ('llm_name', 'yichen_invoke_tool')])
def test_only_the_exact_direct_capability_is_recorded(field, value):
    values = {'capability_id': CAP, 'llm_name': NAME}
    values[field] = value
    assert journal_request_metadata(**values, arguments={'source_refs': []}) is None
    assert journal_result_metadata(**values, output={'disposition': 'created'}) is None


def test_unchanged_journal_update_is_evidence_of_no_effect_not_an_empty_source_write():
    request, call, reply = pair(action='update', disposition='unchanged')
    rows = project(request, [call, reply])
    assert rows[0]['complete_evidence'] is True
    assert rows[0]['result']['disposition'] == 'unchanged'
    assert rows[0]['explicit_empty_source_refs_succeeded'] is False
    assert journal_result_metadata(CAP, NAME, {
        'dataset': 'weekly_journals', 'action': 'create', 'disposition': 'unchanged',
    }) is None


@pytest.mark.parametrize('case', ['missing_call', 'missing_result', 'duplicate_call', 'duplicate_result',
    'replayed', 'other_run', 'other_tool_call', 'other_capability', 'mismatched_dataset',
    'invalid_count_bool', 'invalid_count_range', 'invalid_enum', 'failed_result', 'malformed_status', 'truncated'])
def test_incomplete_conflicting_or_truncated_history_never_proves_empty_write(case):
    request, call, reply = pair()
    records = [call, reply]
    if case == 'missing_call': records = [reply]
    elif case == 'missing_result': records = [call]
    elif case == 'duplicate_call': records = [call, call, reply]
    elif case == 'duplicate_result': records = [call, reply, reply]
    elif case == 'replayed': records[0] = call.model_copy(update={'name': 'tool.execution.replayed'})
    elif case == 'other_run': records[1] = reply.model_copy(update={'run_id': new_run_id()})
    elif case == 'other_tool_call': records[1] = reply.model_copy(update={'tool_call_id': new_tool_call_id()})
    elif case in {'invalid_count_bool', 'invalid_count_range', 'invalid_enum'}:
        payload = {**call.payload, 'journal_mutation_request': {**call.payload['journal_mutation_request']}}
        key, value = {'invalid_count_bool': ('source_ref_count', False),
            'invalid_count_range': ('source_ref_count', 129), 'invalid_enum': ('dataset', 'PRIVATE-TABLE')}[case]
        payload['journal_mutation_request'][key] = value
        records[0] = call.model_copy(update={'payload': payload})
    elif case in {'other_capability', 'mismatched_dataset', 'failed_result', 'malformed_status'}:
        payload = {**reply.payload}
        if case == 'other_capability': payload['capability_id'] = 'other'
        elif case == 'mismatched_dataset':
            payload['journal_mutation_result'] = {**payload['journal_mutation_result'], 'dataset': 'monthly_journals'}
        else: payload['status'] = {} if case == 'malformed_status' else 'failed'
        records[1] = reply.model_copy(update={'payload': payload})
    rows = project(request, records, truncated=case == 'truncated')
    assert rows and rows[0]['explicit_empty_source_refs_succeeded'] is False
    assert 'PRIVATE-TABLE' not in json.dumps(rows)


def test_identical_tool_call_ids_with_distinct_execution_ids_are_not_paired():
    request, call, reply = pair()
    payload = {**reply.payload, 'execution_id': new_execution_id()}
    reply = reply.model_copy(update={'payload': payload})
    rows = project(request, [call, reply])
    assert rows[0]['result_records'] == 0
    assert rows[0]['explicit_empty_source_refs_succeeded'] is False


@pytest.mark.parametrize('shape,present', [('missing', False), ('invalid', True), ('array', True)])
@pytest.mark.parametrize('missing', ['schema_version', 'dataset', 'action',
    'source_refs_present', 'source_refs_shape', 'source_ref_count'])
def test_each_missing_required_metadata_key_is_unknown_without_reader_exception(shape, present, missing):
    request, call, reply = pair()
    value = {**call.payload['journal_mutation_request'], 'source_refs_present': present,
        'source_refs_shape': shape, 'source_ref_count': 0 if shape == 'array' else None}
    del value[missing]
    call = call.model_copy(update={'payload': {**call.payload, 'journal_mutation_request': value}})
    rows = project(request, [call, reply])
    assert rows[0]['request'] is None
    assert rows[0]['complete_evidence'] is False
    assert rows[0]['explicit_empty_source_refs_succeeded'] is False

