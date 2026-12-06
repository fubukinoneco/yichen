from __future__ import annotations

from copy import deepcopy
from hashlib import sha256
import json
from types import SimpleNamespace

from jsonschema import Draft202012Validator
import pytest

from core.beichen_hub.data_chart_toolkit.schema import design_input_schema, render_input_schema
from core.beichen_hub.data_chart_toolkit.service import DataChartService
from core.beichen_hub.errors import HubRuntimeError
from core.yichen_llm_workbench.v2.tools.data_chart_guidance import read_guide


def reading():
    return {'id': 'original', 'type': 'reading', 'data': {'source': {'paragraphs': [{'id': 'p1', 'text': 'Original text 😀'}]}}}


def test_shared_envelope_and_existing_selected_guide_retain_discriminator_contracts():
    schema = render_input_schema()
    Draft202012Validator.check_schema(schema)
    valid = reading()
    assert Draft202012Validator(schema).is_valid({'registration': valid})
    for field in ('title', 'prototype', 'note_id', 'html'):
        invalid = deepcopy(valid)
        invalid[field] = 'unrelated'
        assert not Draft202012Validator(schema).is_valid({'registration': invalid})
    legacy = read_guide('bar')['registration_schema']
    assert not Draft202012Validator(legacy).is_valid({'id': 'bar', 'type': 'bar', 'data': {}})
    assert len(read_guide()['chart_types']) == 14
    with pytest.raises(ValueError):
        read_guide('reading')


def test_sequence_documents_disclose_no_legacy_fields_and_do_not_require_pairwise_for_pages():
    validator = Draft202012Validator(design_input_schema())
    selected = {'request': {'action': 'select', 'session': 'original', 'selection': [{'id': 'original', 'branch': 'reading.general.v2'}]}}
    assert validator.is_valid(selected)
    submitted = {'request': {'action': 'submit', 'session': 'original', 'registrations': [{'id': 'original', 'data': reading()['data']}]}}
    assert validator.is_valid(submitted)
    selected['request']['selection'].append({'id': 'second', 'branch': 'reading.general.v2'})
    assert not validator.is_valid(selected)
    submitted['request']['registrations'][0]['note_id'] = 'unrelated'
    assert not validator.is_valid(submitted)


def test_document_failure_retains_exact_source_under_existing_owned_cleanup_and_sanitizes_diagnostics(tmp_path):
    def reject(_command, **_kwargs):
        return SimpleNamespace(exit_code=1, stdout='', stderr=json.dumps({
            'code': 'document/invalid', 'message': 'private body', 'details': {
                'text_preserved': True, 'error_count': 2, 'truncated': False,
                'diagnostics': [{'code': 'document/range', 'path': '/data/layout/refs/0'},
                                {'code': 'document/omission', 'path': '/data/source/paragraphs/0'},
                                {'code': 'document/private', 'path': '/private-path'}],
            },
        }))
    runtime = SimpleNamespace(renderer=tmp_path / 'inert-renderer.exe', program_root=tmp_path,
                              require_available=lambda: None)
    service = DataChartService(tmp_path / 'artifacts', runtime=runtime, runner=SimpleNamespace(run=reject))
    current = SimpleNamespace(run_id='original-run', is_cancelled=lambda: False)
    with pytest.raises(HubRuntimeError) as raised:
        service.execute('render', {'registration': reading()}, current)
    details = raised.value.details
    assert details['renderer_code'] == 'document/invalid'
    assert details['text_preserved'] is True
    assert [row['code'] for row in details['diagnostics']] == ['document/range', 'document/omission']
    assert 'private' not in json.dumps(details)
    work = service.root / sha256(str(current.run_id).encode()).hexdigest()
    sources = list((work / 'sources').glob('*.json'))
    assert len(sources) == 1
    assert json.loads(sources[0].read_text(encoding='utf-8'))['registration'] == reading()
    registry = json.loads((work / '.chart-sources.v1.json').read_text(encoding='utf-8'))
    assert 'sources/' + sources[0].name in registry['files']
