"""Intrinsic chart contracts and the existing common-tool artifact ingress."""

import json
from pathlib import Path
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.shared.controlled_process import ControlledProcessError, ProcessResult
from core.shared.data_chart_contracts import render_input_schema
from core.yichen_llm_workbench.v2.task_runtime_artifacts import CurrentTaskArtifactStore
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeValueRef
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
from core.yichen_llm_workbench.v2.tools.data_chart import (
    DATA_CHART_DESCRIPTOR_REF, FixedChartRenderer, create_data_chart_tool_bundle,
    resolve_data_chart_program_root,
)
from core.yichen_llm_workbench.v2.tools.data_chart_guidance import read_guide
from tests.yichen_llm_workbench.current_runtime.test_task_runtime_tools import setup, EXECUTION_ID, NOW


PNG = b'\x89PNG\r\n\x1a\n' + b'\x00\x00\x00\x0dIHDR' + b'\x00' * 32


def test_chart_program_locator_preserves_explicit_source_root(tmp_path):
    assert resolve_data_chart_program_root(tmp_path, frozen=False) == tmp_path.resolve()
    with pytest.raises(ValueError, match='absolute'):
        resolve_data_chart_program_root(Path('relative-root'), frozen=False)


def test_chart_program_locator_uses_exact_frozen_workbench_layout(tmp_path):
    resource = tmp_path / 'runtime' / 'llm-workbench-sidecar' / '_internal'
    resource.mkdir(parents=True)
    executable = resource.parent / 'llm-workbench-sidecar.exe'
    executable.touch()
    assert resolve_data_chart_program_root(resource, frozen=True) == tmp_path.resolve()
    executable.unlink()
    with pytest.raises(ValueError, match='layout'):
        resolve_data_chart_program_root(resource, frozen=True)
    with pytest.raises(ValueError, match='layout'):
        resolve_data_chart_program_root(tmp_path, frozen=True)


def registration(kind):
    data = ({'source': 'fixture', 'unit': 'count', 'xLabel': 'class', 'yLabel': 'count',
             'values': [{'x': 'A', 'y': 3}, {'x': 'B', 'y': 5}]} if kind == 'bar' else
            {'schema_version': 1, 'diagram_type': 'tree', 'nodes': [
                {'id': 'root', 'label': 'Root'}, {'id': 'child', 'label': 'Child', 'parent': 'root'}]})
    return {'id': 'test_chart', 'type': kind, 'title': 'Test', 'prototype': 'Fixture',
            'purpose': 'Compare' if kind == 'bar' else 'Hierarchy', 'limits': 'Fixture only', 'data': data}


class Renderer:
    calls = 0

    def render(self, data, *, context):
        context.raise_if_cancelled()
        Draft202012Validator(render_input_schema()).validate({'registration': data})
        self.calls += 1
        return PNG


def components(tmp_path, renderer=None):
    return create_data_chart_tool_bundle(checked_at_unix_ms=NOW,
        program_root=tmp_path, data_root=tmp_path / 'data', renderer=renderer or Renderer())


def test_progressive_guide_is_task_neutral_and_known_type_includes_form():
    navigation = read_guide()
    assert len(navigation['chart_types']) == 14
    for item in navigation['chart_types']:
        guide = read_guide(item['type'])
        Draft202012Validator.check_schema(guide['registration_schema'])
        assert guide['form']['semanticFields']
        assert 'data' in guide['registration_schema']['properties']
        assert not any(key in guide['registration_schema']['properties'] for key in ('note_id', 'audience', 'question'))
    with pytest.raises(ValueError):
        read_guide('unsupported')


def test_guide_does_not_start_renderer_and_reconcile_never_replays(monkeypatch, tmp_path):
    bundle = components(tmp_path)
    descriptor, = bundle.descriptors
    backend = bundle.backends[descriptor.descriptor_ref]
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)
    result = runtime.execute(**{**call, 'arguments': {'action': 'read_guide', 'chart_type': 'bar'}})
    assert result.outcome.error is None
    assert result.outcome.payload['chart_type'] == 'bar'
    assert backend._renderer.calls == 0
    assert result.outcome.canonical_artifact_commits == ()


@pytest.mark.parametrize('kind', ['bar', 'tree'])
def test_common_chart_commits_and_reads_back_under_current_task(monkeypatch, tmp_path, kind):
    bundle = components(tmp_path)
    descriptor, = bundle.descriptors
    backend = bundle.backends[descriptor.descriptor_ref]
    runtime, owner, token, call, _ = setup(monkeypatch, descriptor, backend)
    store = CurrentTaskArtifactStore(directory=tmp_path / 'artifacts', registry=runtime._registry)
    runtime._artifact_store = store
    runtime._projector = CurrentToolProjector()
    profile, = bundle.attempt_reservation_profiles
    reservation = SimpleNamespace(attempt_ref=token.attempt_id, reserved=profile.reservation)
    budget = RuntimeValueRef('fixture-budget', SimpleNamespace(reservations=(reservation,)))
    try:
        result = runtime.execute(**{**call, 'arguments': {'action': 'render', 'registration': registration(kind)}},
                                 dispatched_budget=budget)
        assert result.error_code is None
        assert result.outcome.outcome_known
        proof, = result.outcome.canonical_artifact_commits
        assert proof.attempt_ref == token.attempt_id and proof.read_back_verified
        assert store.read_artifact(EXECUTION_ID, proof.artifact) == PNG
        assert result.artifacts == (proof.artifact,)
        assert result.outcome.cumulative_usage.artifact_bytes.value == len(PNG)
        observation = SimpleNamespace(assert_request=lambda request: None)
        assert backend.reconcile(result.request, context=observation) is None
        assert backend._renderer.calls == 1
    finally:
        store.close()


@pytest.mark.parametrize('failure', [False, True])
def test_fixed_helper_uses_private_scope_and_always_cleans(monkeypatch, tmp_path, failure):
    runtime = tmp_path / 'runtime' / 'data-chart'
    (runtime / 'node').mkdir(parents=True)
    (runtime / 'node' / 'node.exe').touch()
    (runtime / 'yichen-data-chart-renderer.exe').touch()
    observed = []

    class Runner:
        def run(self, command, **values):
            work = values['cwd']
            observed.append(work)
            assert command == [str(runtime / 'yichen-data-chart-renderer.exe'), '--tool-host']
            assert json.loads(values['input_bytes'])['operation'] == 'render'
            assert values['environment_mode'] == 'replace'
            assert 'YICHEN_SIDECAR_SESSION_TOKEN' not in values['environment']
            if failure:
                raise ControlledProcessError('process_cancelled', 'Cancelled')
            target = work / 'outputs' / 'render-1234' / 'test_chart.png'
            target.parent.mkdir(parents=True)
            target.write_bytes(PNG)
            return ProcessResult('completed', 0, json.dumps({'status': 'completed', 'images': [
                {'id': 'test_chart', 'png': 'outputs/render-1234/test_chart.png'}]}), '', 0.01)

    context = SimpleNamespace(raise_if_cancelled=lambda: None, remaining_timeout_ms=lambda: 30000,
                              is_cancelled=lambda: False)
    renderer = FixedChartRenderer(program_root=tmp_path, data_root=tmp_path / 'data', runner=Runner())
    if failure:
        with pytest.raises(ControlledProcessError):
            renderer.render(registration('bar'), context=context)
    else:
        assert renderer.render(registration('bar'), context=context) == PNG
    assert observed and all(not path.exists() for path in observed)


def test_descriptor_keeps_initial_disclosure_short_and_identity_exact(tmp_path):
    bundle = components(tmp_path)
    descriptor, = bundle.descriptors
    backend = bundle.backends[DATA_CHART_DESCRIPTOR_REF]
    authority = bundle.backend_identity_authorities[descriptor.origin.execution_authority_ref]
    assert len(descriptor.description) < 400
    assert 'chart_types' not in descriptor.input_schema
    assert authority.verify_backend_identity(descriptor=descriptor, backend=backend)
    assert not authority.verify_backend_identity(descriptor=descriptor, backend=object())


def test_cancelled_renderer_reports_cancel_without_artifact_or_replay(monkeypatch, tmp_path):
    class CancelledRenderer:
        calls = 0

        def render(self, data, *, context):
            self.calls += 1
            raise ControlledProcessError('process_cancelled', 'private path must not reach model')

    renderer = CancelledRenderer()
    bundle = components(tmp_path, renderer)
    descriptor, = bundle.descriptors
    backend = bundle.backends[descriptor.descriptor_ref]
    runtime, _, _, call, _ = setup(monkeypatch, descriptor, backend)
    result = runtime.execute(**{**call, 'arguments': {'action': 'render', 'registration': registration('bar')}})
    assert result.outcome.state.value == 'cancelled'
    assert result.outcome.canonical_artifact_commits == ()
    assert 'private path' not in result.outcome.error.message
    assert backend.reconcile(result.request, context=SimpleNamespace(assert_request=lambda request: None)) is None
    assert renderer.calls == 1


def test_intrinsic_chart_is_registered_on_production_task_ports_without_model_start(monkeypatch, tmp_path):
    import core.yichen_llm_workbench.v2.production_config as production
    from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
    from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
    from tests.yichen_llm_workbench.v2.test_production_host import _grants, _synthetic_available_ocr_owner

    task, control = _grants()
    second_port = 'port:chart-second'
    task = task.model_copy(update={'allowed_task_port_refs': (*task.allowed_task_port_refs, second_port)})
    monkeypatch.setattr(production.ManagedOcrProductionOwner, 'prepare',
                        staticmethod(lambda *, roots, **kwargs: _synthetic_available_ocr_owner(roots)))
    repository = Path(__file__).resolve().parents[3]
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(str(tmp_path / 'assembly-data'), str(repository)),
        task_callers={'caller': task}, control_callers={'owner': control},
        task_port_web_enabled={second_port: False}, checked_at_unix_ms=NOW)
    try:
        assembly = host._assembly
        assert DATA_CHART_DESCRIPTOR_REF in assembly.tool_backends
        descriptors = assembly.composition.tool_registry.management_snapshot.descriptors
        assert sum(item.descriptor_ref == DATA_CHART_DESCRIPTOR_REF for item in descriptors) == 1
        for port in task.allowed_task_port_refs:
            route = assembly.composition.route_registry._routes[port]
            assert DATA_CHART_DESCRIPTOR_REF in route.capability.allowed_tool_refs
        backend = assembly.tool_backends[DATA_CHART_DESCRIPTOR_REF]
        assert backend._renderer.program_root == repository
        assert backend._renderer.root.is_relative_to(tmp_path / 'assembly-data')
    finally:
        host.stop()
        host.retire()
