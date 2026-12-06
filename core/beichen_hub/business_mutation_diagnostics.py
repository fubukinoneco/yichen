"""Content-free evidence for ordinary journal mutations, not a mutation API."""
from __future__ import annotations

from collections.abc import Mapping, Sequence
import re
from typing import Any

from .contracts import TraceCategory, TraceRecord

_CAPABILITY = 'beichen.xingshi.mutate_business'
_NAME = 'xingshi_mutate_business'
_DATASETS = frozenset({'weekly_journals', 'monthly_journals', 'yearly_journals'})
_DISPOSITIONS = {'create': 'created', 'update': 'updated', 'delete': 'deleted'}
_EXECUTION = re.compile(r'[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}\Z')


def journal_request_metadata(capability_id: object, llm_name: object, arguments: object) -> dict | None:
    if capability_id != _CAPABILITY or llm_name != _NAME or not isinstance(arguments, dict):
        return None
    dataset, action = arguments.get('dataset'), arguments.get('action')
    refs = arguments.get('source_refs')
    valid_list = (type(refs) is list and len(refs) <= 128
        and all(isinstance(value, str) for value in refs))
    return {'schema_version': 1,
        'dataset': dataset if isinstance(dataset, str) and dataset in _DATASETS else None,
        'action': action if isinstance(action, str) and action in _DISPOSITIONS else None,
        'source_refs_present': 'source_refs' in arguments,
        'source_refs_shape': 'array' if valid_list else ('missing' if 'source_refs' not in arguments else 'invalid'),
        'source_ref_count': len(refs) if valid_list else None}


def journal_result_metadata(capability_id: object, llm_name: object, output: object) -> dict | None:
    if capability_id != _CAPABILITY or llm_name != _NAME or not isinstance(output, dict):
        return None
    dataset, action, disposition = output.get('dataset'), output.get('action'), output.get('disposition')
    if (not isinstance(dataset, str) or dataset not in _DATASETS
            or not isinstance(action, str) or action not in _DISPOSITIONS
            or (disposition != _DISPOSITIONS[action]
                and not (action == 'update' and disposition == 'unchanged'))):
        return None
    result = {'schema_version': 1, 'dataset': dataset, 'action': action, 'disposition': disposition}
    mutation_id = output.get('mutation_id')
    # The native sidecar gateway issues this exact opaque ID. Do not project
    # arbitrary strings or reconstruct a missing ID from another trace field.
    if isinstance(mutation_id, str) and re.fullmatch(r'gateway-[0-9a-f]{32}', mutation_id):
        result['mutation_id'] = mutation_id
    return result


def _request(value: object) -> dict | None:
    required = {'schema_version', 'dataset', 'action', 'source_refs_present', 'source_refs_shape', 'source_ref_count'}
    if (not isinstance(value, dict) or not required.issubset(value)
            or type(value.get('schema_version')) is not int or value['schema_version'] != 1):
        return None
    dataset, action = value.get('dataset'), value.get('action')
    if (not isinstance(dataset, str) or dataset not in _DATASETS
            or not isinstance(action, str) or action not in _DISPOSITIONS
            or type(value.get('source_refs_present')) is not bool):
        return None
    present, shape, count = value['source_refs_present'], value.get('source_refs_shape'), value.get('source_ref_count')
    if not ((present and shape == 'array' and type(count) is int and 0 <= count <= 128)
            or (present and shape == 'invalid' and count is None)
            or (not present and shape == 'missing' and count is None)):
        return None
    return {key: value[key] for key in ('schema_version', 'dataset', 'action',
        'source_refs_present', 'source_refs_shape', 'source_ref_count')}


def journal_mutation_projection(records: Sequence[TraceRecord], ordinals: Mapping[str, int],
        *, run_id: str, history_truncated: bool) -> list[dict[str, object]]:
    attempts: dict[str, dict[str, Any]] = {}
    for record in records:
        payload = record.payload if isinstance(record.payload, dict) else {}
        execution = payload.get('execution_id')
        if not isinstance(execution, str) or not _EXECUTION.fullmatch(execution) or execution not in ordinals:
            continue
        attempt = attempts.setdefault(execution, {'calls': [], 'results': [], 'identity': None,
            'identity_valid': True, 'recognized': False})
        identity = (str(record.run_id), record.tool_call_id, payload.get('capability_id'), payload.get('llm_name'))
        if attempt['identity'] is None:
            attempt['identity'] = identity
        attempt['identity_valid'] &= (attempt['identity'] == identity and identity[0] == run_id
            and isinstance(identity[1], str) and bool(identity[1]))
        recognized = identity[2:] == (_CAPABILITY, _NAME)
        attempt['recognized'] |= recognized
        if record.category == TraceCategory.TOOL_CALL:
            attempt['calls'].append((_request(payload.get('journal_mutation_request')) if recognized else None,
                record.name == 'tool.execution.replayed'))
        elif record.category == TraceCategory.TOOL_RESULT:
            raw = payload.get('journal_mutation_result')
            result = journal_result_metadata(_CAPABILITY, _NAME, raw) if recognized else None
            if not isinstance(raw, dict) or type(raw.get('schema_version')) is not int or raw['schema_version'] != 1:
                result = None
            attempt['results'].append((result, payload.get('status')))
    projected = []
    for execution, attempt in sorted(attempts.items(), key=lambda item: ordinals[item[0]]):
        if not attempt['recognized']:
            continue
        calls, results = attempt['calls'], attempt['results']
        request = calls[0][0] if len(calls) == 1 else None
        result, status = results[0] if len(results) == 1 else (None, None)
        complete = bool(not history_truncated and attempt['identity_valid'] and request is not None
            and result is not None and not calls[0][1]
            and request['dataset'] == result['dataset'] and request['action'] == result['action'])
        projected.append({'attempt_ordinal': ordinals[execution],
            'request': request, 'result': result, 'request_records': len(calls), 'result_records': len(results),
            'result_status': status if isinstance(status, str) and status in {'succeeded', 'failed', 'cancelled', 'confirmation_required'} else None,
            'complete_evidence': complete,
            'explicit_empty_source_refs_succeeded': bool(complete and status == 'succeeded'
                and result['disposition'] != 'unchanged'
                and request['source_refs_present'] and request['source_refs_shape'] == 'array'
                and request['source_ref_count'] == 0)})
    return projected[-32:]
