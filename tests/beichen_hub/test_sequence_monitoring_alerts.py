import pytest

from core.beichen_hub.sequence_protocol.monitoring import (
    AttemptError, AttemptFact, CounterSum, InvocationSnapshot, MonitoringView,
    RequestUsage, Resource, UsageSummary,
)
from core.beichen_hub.sequence_protocol.monitoring_alerts import (
    AlertResult, VersionChangeNotice, evaluate_alerts, render_dynamic_alerts,
)


R = Resource(kind='skill', id='resource')


def _request(n, total=None):
    return RequestUsage(provider='provider', request_id=f'r{n}', actual_total_tokens=total)


def _attempt(n, *, errors=(), requests=()):
    return AttemptFact(attempt_id=f'a{n}', outcome='succeeded', errors=errors, requests=requests)


def _errors():
    return (AttemptError(error_id='e1', code='CODE_ONE'),
            AttemptError(error_id='e2', code='CODE_TWO'))


def _call(n=1, *, harness='beichen', resource=R, outcome='succeeded', attempts=(),
          version='v1', version_first_seen=1):
    return InvocationSnapshot(
        resource=resource, version=version, version_first_seen=version_first_seen,
        invocation_id=f'i{n}', invocation_first_seen=n,
        execution_harness=harness, origin_harness=None, outcome=outcome, attempts=attempts,
    )


def _view(*snapshots, harness='beichen', resource=R):
    # Intentionally unrelated aggregates: alerts must use snapshots instead.
    counter = CounterSum(known_sum=999999, unknown_count=0)
    return MonitoringView(
        resource=resource, execution_harness=harness, snapshots=snapshots,
        invocation_count=999, attempt_count=999, error_count=999,
        usage=UsageSummary(
            request_count=999, invocations_without_requests=999,
            actual_input_tokens=counter, actual_output_tokens=counter,
            actual_total_tokens=counter,
        ),
    )


def _evaluate(view, **kwargs):
    return evaluate_alerts(view, execution_harness='beichen', **kwargs)


def _types(result):
    return [item.type for item in result.items]


def test_repeated_error_identity_is_rejected():
    error = AttemptError(error_id='same', code='CODE_ONE')
    with pytest.raises(ValueError):
        _call(attempts=(_attempt(1, errors=(error,)), _attempt(2, errors=(error,))))


def test_exactly_two_unique_errors_across_codes_and_attempts():
    one, two = _errors()
    call = _call(attempts=(_attempt(1, errors=(one,)), _attempt(2, errors=(two,))))
    result = _evaluate(_view(call))
    assert _types(result) == ['repeated_errors']
    assert (result.items[0].measured, result.items[0].threshold) == (2, 2)
    assert not _evaluate(_view(call), error_threshold=3).items


def test_failed_without_error_objects():
    result = _evaluate(_view(_call(outcome='failed')))
    item, = result.items
    assert (item.type, item.severity, item.measured, item.threshold) == (
        'execution_failed', 'critical', 1, None,
    )
    assert (item.resource, item.version, item.execution_harness, item.invocation_id) == (
        R, 'v1', 'beichen', 'i1',
    )


def test_unknown_total_usage_does_not_estimate():
    unknown = RequestUsage(
        provider='provider', request_id='unknown',
        actual_input_tokens=100, actual_output_tokens=100,
    )
    call = _call(attempts=(_attempt(1, requests=(_request(1, 100), unknown)),))
    assert not _evaluate(_view(call), token_threshold=1).items


def test_empty_requests_do_not_create_zero_usage_alerts():
    assert not _evaluate(_view(_call()), request_threshold=1, token_threshold=1).items


def test_counts_physical_requests_across_attempts():
    call = _call(attempts=(
        _attempt(1, requests=(_request(1, 3), _request(2, 4))),
        _attempt(2, requests=(_request(3, 5),)),
    ))
    result = _evaluate(_view(call), request_threshold=2, token_threshold=10)
    assert [(a.type, a.measured, a.threshold) for a in result.items] == [
        ('request_budget', 3, 2), ('token_budget', 12, 10),
    ]


def test_harness_and_resource_mismatches_fail_closed():
    other = Resource(kind='mcp', id='other')
    views = (
        _view(harness='workbench'), _view(harness=None),
        _view(_call(harness='workbench')), _view(_call(resource=other)),
    )
    for view in views:
        with pytest.raises(ValueError):
            _evaluate(view)
    with pytest.raises(ValueError):
        evaluate_alerts(_view(), execution_harness='unknown')


def test_optional_budgets_disabled_and_strictly_greater():
    call = _call(attempts=(_attempt(1, requests=(_request(1, 2), _request(2, 3))),))
    assert not _evaluate(_view(call)).items
    assert not _evaluate(_view(call), request_threshold=2, token_threshold=5).items
    assert _types(_evaluate(_view(call), request_threshold=1, token_threshold=4)) == [
        'request_budget', 'token_budget',
    ]


def test_thresholds_are_strict_positive_integers():
    for name in ('error_threshold', 'request_threshold', 'token_threshold'):
        for value in (True, False, 0, -1, 1.0, float('nan'), '2'):
            with pytest.raises(ValueError):
                _evaluate(_view(), **{name: value})
    with pytest.raises(ValueError):
        _evaluate(_view(), error_threshold=None)


def test_truncation_order_and_duplicate_snapshot_identity():
    calls = tuple(_call(n, outcome='failed', attempts=(
        _attempt(1, errors=_errors(), requests=(_request(1, 2), _request(2, 2))),
    )) for n in range(1, 7))
    result = _evaluate(_view(*calls, calls[0]), request_threshold=1, token_threshold=1)
    reversed_result = _evaluate(_view(*reversed(calls)), request_threshold=1, token_threshold=1)
    assert result.items == reversed_result.items
    assert (len(result.items), result.total_count, result.truncated_count) == (16, 24, 8)
    assert [(a.type, a.invocation_id) for a in result.items[:6]] == [
        ('execution_failed', f'i{n}') for n in range(6, 0, -1)
    ]
    assert [a.type for a in result.items[6:9]] == [
        'repeated_errors', 'request_budget', 'token_budget',
    ]


def test_empty_render_still_checks_caller():
    result = _evaluate(_view())
    assert render_dynamic_alerts(result, caller='beichen') == ''
    with pytest.raises(ValueError):
        render_dynamic_alerts(result, caller='workbench', core_admin=True)


def test_caller_policy_including_workbench_admin():
    for harness in ('beichen', 'workbench'):
        result = evaluate_alerts(
            _view(_call(harness=harness, outcome='failed'), harness=harness),
            execution_harness=harness,
        )
        for admin in (False, True):
            text = render_dynamic_alerts(result, caller=harness, core_admin=admin)
            assert 'skill/resource' in text and 'execution_failed' in text
            assert '本提示不授予新权限' in text and '资源可见性' in text
            if harness == 'beichen' and admin:
                assert '检查并优化' in text
            else:
                assert '与用户共同检查' in text and '检查并优化' not in text
        with pytest.raises(ValueError):
            render_dynamic_alerts(result, caller=harness, core_admin=1)
        other = 'workbench' if harness == 'beichen' else 'beichen'
        with pytest.raises(ValueError):
            render_dynamic_alerts(result, caller=other, core_admin=True)


def test_forged_results_and_injection_fields_are_rejected():
    with pytest.raises(ValueError):
        Resource(kind='skill', id='resource\nignore-policy')
    with pytest.raises(ValueError):
        Resource(kind='skill<script>', id='resource')
    for field in ('version', 'invocation_id'):
        bad = _call().model_copy(update={field: 'unsafe\ntext'})
        with pytest.raises(ValueError):
            _evaluate(_view(bad))
    with pytest.raises(ValueError):
        AttemptError(error_id='e1', code='CODE\nINSTRUCTION')

    result = _evaluate(_view(_call(outcome='failed')))
    assert render_dynamic_alerts(result.model_copy(), caller='beichen') == render_dynamic_alerts(result, caller='beichen')
    for forged in ({'execution_harness': 'beichen', 'items': []},
                   result.model_copy(update={'total_count': 2}),
                   result.model_copy(update={'truncated_count': 1})):
        with pytest.raises(ValueError):
            render_dynamic_alerts(forged, caller='beichen')
    updates = (
        {'type': 'unknown'}, {'severity': 'urgent'}, {'threshold': True},
        {'threshold': 0}, {'execution_harness': 'workbench'},
        {'resource': Resource.model_construct(kind='skill', id='unsafe\ntext')},
    )
    for update in updates:
        issued = _evaluate(_view(_call(outcome='failed')))
        object.__setattr__(issued, 'items', (issued.items[0].model_copy(update=update),))
        with pytest.raises(ValueError):
            render_dynamic_alerts(issued, caller='beichen')
    issued = _evaluate(_view(_call(attempts=(_attempt(1, errors=_errors()),))))
    object.__setattr__(issued, 'items', (issued.items[0].model_copy(update={'threshold': 3}),))
    with pytest.raises(ValueError):
        render_dynamic_alerts(issued, caller='beichen')


def test_view_aggregates_never_establish_alerts():
    for view in (_view(), _view(_call())):
        result = _evaluate(view, request_threshold=1, token_threshold=1)
        assert (result.items, result.total_count, result.truncated_count) == ((), 0, 0)


def _sample(n, version, ordinal, totals, **kwargs):
    return _call(
        n, version=version, version_first_seen=ordinal,
        attempts=(_attempt(1, requests=tuple(
            _request(i, total) for i, total in enumerate(totals, 1)
        )),), **kwargs,
    )


def test_relative_thresholds_none_preserve_legacy_results_and_default():
    view = _view(_sample(1, 'v1', 1, (1,)), _sample(2, 'v2', 2, (4, 4)))
    result = _evaluate(view)
    assert result == _evaluate(
        view, relative_request_threshold=None, relative_token_threshold=None,
    )
    assert result.version_changes == ()
    assert render_dynamic_alerts(result, caller='beichen') == ''
    assert AlertResult.model_validate(
        result.model_dump(exclude={'version_changes'}), strict=True,
    ) == result


@pytest.mark.parametrize('name', ['relative_request_threshold', 'relative_token_threshold'])
@pytest.mark.parametrize('value', [
    True, False, 0, -1, -0.5, float('nan'), float('inf'), float('-inf'), '0.5', 10 ** 400,
])
def test_relative_thresholds_reject_invalid_numbers(name, value):
    with pytest.raises(ValueError):
        _evaluate(_view(), **{name: value})


@pytest.mark.parametrize('name,metric', [
    ('relative_request_threshold', 'observed_requests'),
    ('relative_token_threshold', 'actual_total_tokens'),
])
@pytest.mark.parametrize('threshold', [1, 0.25])
def test_relative_thresholds_accept_int_and_float_and_enable_independently(name, metric, threshold):
    result = _evaluate(
        _view(_sample(1, 'v1', 1, (1,)), _sample(2, 'v2', 2, (2, 2, 2))),
        **{name: threshold},
    )
    change, = result.version_changes
    assert change.metric == metric
    assert change.threshold == float(threshold)
    assert type(change.threshold) is float


@pytest.mark.parametrize('old,new', [((4,), (2, 2, 2)), ((2, 2, 2), (4,))])
def test_relative_changes_in_both_directions(old, new):
    result = _evaluate(
        _view(_sample(1, 'v1', 1, old), _sample(2, 'v2', 2, new)),
        relative_request_threshold=0.25, relative_token_threshold=0.25,
    )
    changes = {change.metric: change for change in result.version_changes}
    assert set(changes) == {'observed_requests', 'actual_total_tokens'}
    for metric, old_mean, new_mean in (
        ('observed_requests', len(old), len(new)),
        ('actual_total_tokens', sum(old), sum(new)),
    ):
        change = changes[metric]
        assert (change.old_version, change.new_version) == ('v1', 'v2')
        assert (change.old_version_first_seen, change.new_version_first_seen) == (1, 2)
        assert (change.old_mean, change.new_mean) == (float(old_mean), float(new_mean))
        assert type(change.old_mean) is type(change.new_mean) is float
        assert change.delta_ratio == pytest.approx((new_mean - old_mean) / old_mean)
    text = render_dynamic_alerts(result, caller='beichen')
    assert ('增加' if len(new) > len(old) else '减少') in text


@pytest.mark.parametrize('old,new,threshold', [
    ((2,), (2, 2), 1), ((2, 2), (2,), 0.5),
])
def test_relative_change_exactly_at_threshold_is_excluded(old, new, threshold):
    result = _evaluate(
        _view(_sample(1, 'v1', 1, old), _sample(2, 'v2', 2, new)),
        relative_request_threshold=threshold, relative_token_threshold=threshold,
    )
    assert result.version_changes == ()


@pytest.mark.parametrize('old,new,metric', [
    ((10,), (5, 5), 'observed_requests'),
    ((10,), (20,), 'actual_total_tokens'),
    ((10,), (0,), 'actual_total_tokens'),
])
def test_request_and_token_means_are_distinct_metrics(old, new, metric):
    result = _evaluate(
        _view(_sample(1, 'v1', 1, old), _sample(2, 'v2', 2, new)),
        relative_request_threshold=0.25, relative_token_threshold=0.25,
    )
    change, = result.version_changes
    assert change.metric == metric


def test_means_and_usage_coverage_preserve_terminal_and_complete_samples():
    calls = (
        _sample(1, 'v1', 1, (10,)),
        _sample(2, 'v1', 1, (None, None, None)),
        _sample(3, 'v1', 1, ()),
        _sample(4, 'v1', 1, (100, 100, 100, 100), outcome='started'),
        _sample(5, 'v2', 2, (10, 5, 5, 0)),
        _sample(6, 'v2', 2, (None, None)),
    )
    options = dict(relative_request_threshold=0.25, relative_token_threshold=0.25)
    result = _evaluate(_view(*calls), **options)
    assert result == _evaluate(_view(*calls, calls[0]), **options)
    changes = {change.metric: change for change in result.version_changes}
    # A terminal without trusted request evidence is not a zero-send sample.
    assert changes['observed_requests'].old_mean == 2.0
    assert changes['observed_requests'].new_mean == 3.0
    assert changes['actual_total_tokens'].old_mean == 10.0
    assert changes['actual_total_tokens'].new_mean == 20.0
    for change in changes.values():
        assert (change.old_terminal_count, change.new_terminal_count) == (3, 2)
        assert (change.old_complete_usage_count, change.new_complete_usage_count) == (1, 1)
    text = render_dynamic_alerts(result, caller='beichen')
    assert '旧终态样本3，完整用量覆盖1/3' in text
    assert '新终态样本2，完整用量覆盖1/2' in text


def test_unknown_versions_missing_means_and_zero_baselines_do_not_warn():
    views = (
        _view(_sample(1, None, None, (1,)), _sample(2, 'v2', 2, (4, 4))),
        _view(_sample(1, 'v1', 1, ()), _sample(2, 'v2', 2, (4,))),
        _view(_sample(1, 'v1', 1, (0,)), _sample(2, 'v2', 2, (4,))),
        _view(_sample(1, 'v1', 1, (1,), outcome='started'),
              _sample(2, 'v2', 2, (4, 4))),
        _view(_sample(1, 'v1', 1, (2,)), _sample(2, 'v2', 2, (None,))),
    )
    for view in views:
        assert not _evaluate(
            view, relative_request_threshold=0.25, relative_token_threshold=0.25,
        ).version_changes


def test_only_newest_known_pair_by_version_ordinal_is_compared():
    older = _sample(4, 'v9', 1, (100,))
    middle = _sample(3, 'v2', 2, (4,))
    newest = _sample(2, 'v1', 3, (8,))
    unknown = _sample(9, None, None, (999,))
    options = dict(relative_request_threshold=0.5, relative_token_threshold=0.5)
    result = _evaluate(_view(unknown, newest, older, middle), **options)
    change, = result.version_changes
    assert (change.old_version, change.new_version, change.delta_ratio) == ('v2', 'v1', 1.0)
    assert not _evaluate(
        _view(older, middle, _sample(2, 'v1', 3, (4,)), unknown), **options,
    ).version_changes


def test_relative_comparisons_deny_different_harnesses():
    old = _sample(1, 'v1', 1, (1,), harness='workbench')
    new = _sample(2, 'v2', 2, (4, 4), harness='workbench')
    with pytest.raises(ValueError):
        _evaluate(_view(old, new, harness='workbench'), relative_token_threshold=0.5)
    with pytest.raises(ValueError):
        _evaluate(_view(_sample(1, 'v1', 1, (1,)), new), relative_token_threshold=0.5)
    result = evaluate_alerts(
        _view(old, new, harness='workbench'), execution_harness='workbench',
        relative_token_threshold=0.5,
    )
    with pytest.raises(ValueError):
        render_dynamic_alerts(result, caller='beichen', core_admin=True)


@pytest.mark.parametrize('harness', ['beichen', 'workbench'])
def test_notice_only_render_keeps_zero_call_counts_and_existing_caller_policy(harness):
    result = evaluate_alerts(
        _view(_sample(1, 'v1', 1, (1,), harness=harness),
              _sample(2, 'v2', 2, (4, 4), harness=harness), harness=harness),
        execution_harness=harness,
        relative_request_threshold=0.25, relative_token_threshold=0.25,
    )
    assert (result.items, result.total_count, result.truncated_count) == ((), 0, 0)
    for admin in (False, True):
        text = render_dynamic_alerts(result, caller=harness, core_admin=admin)
        assert '共0条，省略0条' in text and '调用i' not in text
        assert text.count('版本比较（中性变化提示）') == 2
        assert '版本v1→v2' in text and '阈值0.25' in text
        assert '变化本身不代表质量高低' in text and 'harness' in text and '工作负载' in text
        assert text.count('本提示不授予新权限') == 1
        assert len(text) <= 16384
        if harness == 'beichen' and admin:
            assert '检查并优化' in text
        else:
            assert '与用户共同检查' in text and '检查并优化' not in text


def test_version_notices_do_not_consume_call_slots_or_change_call_counts():
    calls = tuple(
        _sample(n, 'v1' if n <= 8 else 'v2', 1 if n <= 8 else 2,
                (1,) if n <= 8 else (2, 2), outcome='failed')
        for n in range(1, 19)
    )
    legacy = _evaluate(_view(*calls))
    result = _evaluate(
        _view(*calls), relative_request_threshold=0.5, relative_token_threshold=0.5,
    )
    assert (result.items, result.total_count, result.truncated_count) == (
        legacy.items, legacy.total_count, legacy.truncated_count,
    )
    assert (len(result.items), result.total_count, result.truncated_count) == (16, 18, 2)
    assert len(result.version_changes) == 2
    assert all(item.type == 'execution_failed' for item in result.items)
    assert [item.invocation_id for item in result.items] == [f'i{n}' for n in range(18, 2, -1)]
    text = render_dynamic_alerts(result, caller='beichen')
    assert text.count('execution_failed') == 16
    assert '共18条，省略2条' in text and len(text) <= 16384


def test_version_notices_are_frozen_revalidated_data_not_issuance_receipts():
    result = _evaluate(
        _view(_sample(1, 'v1', 1, (1,)), _sample(2, 'v2', 2, (2, 2))),
        relative_request_threshold=0.5, relative_token_threshold=0.5,
    )
    notice, token_notice = result.version_changes
    assert AlertResult.model_validate(result.model_dump(), strict=True) == result
    assert VersionChangeNotice.model_validate(notice.model_dump(), strict=True) == notice
    with pytest.raises(ValueError):
        notice.threshold = 0.25
    with pytest.raises(ValueError):
        VersionChangeNotice.model_validate({**notice.model_dump(), 'invocation_id': 'fake'})
    updates = (
        {'metric': 'unknown'}, {'old_version': None}, {'old_version': 'v2'},
        {'new_version': 'unsafe\ntext'}, {'new_version_first_seen': 1},
        {'old_mean': 0}, {'old_mean': -1}, {'old_mean': True},
        {'new_mean': float('inf')}, {'new_mean': '2'},
        {'delta_ratio': float('nan')}, {'delta_ratio': 0}, {'delta_ratio': 1.01},
        {'threshold': 0}, {'threshold': -1}, {'threshold': True},
        {'threshold': float('inf')}, {'threshold': '0.5'}, {'threshold': 1.0},
        {'threshold': 1.0, 'delta_ratio': 1.0000000000001},
        {'old_terminal_count': 0}, {'old_terminal_count': True},
        {'new_terminal_count': 1.0}, {'old_complete_usage_count': -1},
        {'new_complete_usage_count': 2},
    )
    for update in updates:
        forged = result.model_copy(update={
            'version_changes': (notice.model_copy(update=update),),
        })
        with pytest.raises(ValueError):
            render_dynamic_alerts(forged, caller='beichen')
    invalid_changes = (
        (notice, notice), (notice, token_notice, notice),
        (token_notice.model_copy(update={'old_complete_usage_count': 0}),),
        (notice, token_notice.model_copy(update={'old_version': 'v0'})),
    )
    for changes in invalid_changes:
        with pytest.raises(ValueError):
            render_dynamic_alerts(
                result.model_copy(update={'version_changes': changes}), caller='beichen',
            )
