"""Fixed document-tool adaptation through the unchanged canonical artifact ingress."""

import json
from types import SimpleNamespace

import pytest

from core.shared.controlled_process import ProcessResult
from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeValueRef
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
from core.yichen_llm_workbench.v2.tools.data_chart import (
    FixedChartRenderer, _DocumentRenderFailure, _read_tool_guide,
)
from tests.yichen_llm_workbench.current_runtime.test_data_chart_tool import components, PNG
from tests.yichen_llm_workbench.current_runtime.test_task_runtime_tools import setup, EXECUTION_ID


def registration():
    return {'id': 'document', 'type': 'reading', 'data': {'source': {'paragraphs': [{'id': 'p1', 'text': 'Original text'}]}}}


def test_document_guidance_is_parallel_to_unchanged_legacy_navigation():
    navigation = _read_tool_guide()
    assert len(navigation['chart_types']) == 14
    assert [item['type'] for item in navigation['document_types']] == ['text_custom', 'reading', 'table']
    selected = _read_tool_guide('reading')
    assert selected['chart_type'] == 'reading'
    assert selected['form']['semanticFields'] == {}
    assert 'note_id' not in json.dumps(selected['registration_schema'])


@pytest.mark.parametrize('pages', [1, 2])
def test_document_pages_commit_in_one_existing_task_attachment_batch(monkeypatch, tmp_path, pages):
    expected = tuple(PNG + bytes([index]) for index in range(pages))

    class Renderer:
        calls = 0

        def render_document(self, data, *, context):
            context.raise_if_cancelled()
            assert data == registration()
            self.calls += 1
            return expected

    renderer = Renderer()
    bundle = components(tmp_path, renderer)
    descriptor, = bundle.descriptors
    backend = bundle.backends[descriptor.descriptor_ref]
    runtime, _, token, call, _ = setup(monkeypatch, descriptor, backend)
    store = CurrentTaskArtifactStore(directory=tmp_path / 'artifacts', registry=runtime._registry)
    runtime._artifact_store = store
    runtime._projector = CurrentToolProjector()
    profile, = bundle.attempt_reservation_profiles
    budget = RuntimeValueRef('fixture-budget', SimpleNamespace(reservations=(
        SimpleNamespace(attempt_ref=token.attempt_id, reserved=profile.reservation),)))
    try:
        result = runtime.execute(**{**call, 'arguments': {'action': 'render', 'registration': registration()}}, dispatched_budget=budget)
        assert result.error_code is None
        assert result.outcome.payload['page_count'] == pages
        commits = result.outcome.canonical_artifact_commits
        assert len(commits) == pages
        assert tuple(store.read_artifact(EXECUTION_ID, proof.artifact) for proof in commits) == expected
        assert result.outcome.cumulative_usage.artifact_bytes.value == sum(map(len, expected))
        assert renderer.calls == 1
        assert backend.reconcile(result.request, context=SimpleNamespace(assert_request=lambda request: None)) is None
    finally:
        store.close()


def test_document_failure_returns_all_safe_paths_and_retains_text_without_artifacts(monkeypatch, tmp_path):
    class Renderer:
        def render_document(self, data, *, context):
            raise _DocumentRenderFailure('document/invalid', [{'code': 'document/range', 'path': '/data/layout/refs/0'},
                                                             {'code': 'document/omission', 'path': '/data/source/paragraphs/0'}])

    bundle = components(tmp_path, Renderer())
    descriptor, = bundle.descriptors
    runtime, _, _, call, _ = setup(monkeypatch, descriptor, bundle.backends[descriptor.descriptor_ref])
    original = registration()
    result = runtime.execute(**{**call, 'arguments': {'action': 'render', 'registration': original}})
    assert result.outcome.payload['text_preserved'] is True
    assert result.outcome.payload['fallback'] == 'original_text'
    assert len(result.outcome.payload['diagnostics']) == 2
    assert result.outcome.canonical_artifact_commits == ()
    assert original == registration()


@pytest.mark.parametrize('invalid', ['order', 'scope', 'total'])
def test_fixed_document_wrapper_checks_scope_order_total_budget_and_cleans(tmp_path, invalid):
    runtime = tmp_path / 'runtime' / 'data-chart'
    (runtime / 'node').mkdir(parents=True)
    (runtime / 'node' / 'node.exe').touch()
    (runtime / 'yichen-data-chart-renderer.exe').touch()
    scopes = []

    class Runner:
        def run(self, _command, **values):
            work = values['cwd']
            scopes.append(work)
            images = []
            for index in range(2):
                chart_id = 'document' + ('-p2' if index else '')
                target = work / 'outputs' / 'render-1234' / (chart_id + '.png')
                target.parent.mkdir(parents=True, exist_ok=True)
                data = bytearray(PNG)
                data[16:20] = (2560).to_bytes(4, 'big')
                data[20:24] = (1200).to_bytes(4, 'big')
                if invalid == 'total':
                    data.extend(b'x' * (16 * 1024 * 1024))
                target.write_bytes(data)
                images.append({'id': chart_id, 'png': f'outputs/render-1234/{chart_id}.png',
                               'page': index + 1, 'page_count': 2, 'document_id': 'document'})
            if invalid == 'order':
                images.reverse()
            if invalid == 'scope':
                images[0]['png'] = '../document.png'
            return ProcessResult('completed', 0, json.dumps({'status': 'completed', 'images': images}), '', .01)

    renderer = FixedChartRenderer(program_root=tmp_path, data_root=tmp_path / 'data', runner=Runner())
    context = SimpleNamespace(raise_if_cancelled=lambda: None, remaining_timeout_ms=lambda: 30000, is_cancelled=lambda: False)
    with pytest.raises(ValueError):
        renderer.render_document(registration(), context=context)
    assert scopes and all(not scope.exists() for scope in scopes)
