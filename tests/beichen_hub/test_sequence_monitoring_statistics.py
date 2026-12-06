import json

import pytest

from core.beichen_hub.sequence_protocol.monitoring import InvocationSnapshot, MonitoringView
from core.beichen_hub.sequence_protocol.monitoring_statistics import summarize_monitoring


def _snapshot(number, *, version='v1', ordinal=1, totals=(10,),
              outcome='succeeded', split=False, **updates):
    requests = tuple({
        'provider': 'provider',
        'request_id': f'call-{number}-request-{index}',
        'actual_input_tokens': 4,
        'actual_output_tokens': 6,
        'actual_total_tokens': total,
    } for index, total in enumerate(totals))
    parts = tuple((request,) for request in requests) if split else (requests,)
    data = {
        'resource': {'kind': 'skill', 'id': 'resource'},
        'version': version,
        'version_first_seen': ordinal,
        'invocation_id': f'call-{number}',
        'invocation_first_seen': number,
        'execution_harness': 'beichen',
        'origin_harness': None,
        'outcome': outcome,
        'attempts': tuple({
            'attempt_id': f'attempt-{index}',
            'outcome': 'failed' if index + 1 < len(parts) else outcome,
            'requests': part,
        } for index, part in enumerate(parts)),
    }
    data.update(updates)
    return InvocationSnapshot.model_validate(data)


def _view(*snapshots, **updates):
    data = {
        'resource': {'kind': 'skill', 'id': 'resource'},
        'execution_harness': 'beichen',
        'snapshots': snapshots,
        'invocation_count': len(snapshots),
        'attempt_count': sum(len(snapshot.attempts) for snapshot in snapshots),
        'error_count': 0,
        'usage': {
            'request_count': 0,
            'invocations_without_requests': 0,
            **{field: {'known_sum': None, 'unknown_count': 0} for field in (
                'actual_input_tokens', 'actual_output_tokens', 'actual_total_tokens',
            )},
        },
    }
    data.update(updates)
    return MonitoringView.model_validate(data)


@pytest.mark.parametrize('requested,declared,snapshot_harness', [
    ('beichen', 'beichen', 'workbench'),
    ('beichen', 'workbench', 'beichen'),
    ('beichen', None, 'beichen'),
    (True, 'beichen', 'beichen'),
    (False, 'beichen', 'beichen'),
    (None, 'beichen', 'beichen'),
    ('invalid', 'beichen', 'beichen'),
])
def test_requires_explicit_matching_harness(requested, declared, snapshot_harness):
    view = _view(
        _snapshot(1), _snapshot(2, execution_harness=snapshot_harness),
        execution_harness=declared,
    )
    with pytest.raises(ValueError):
        summarize_monitoring(view, execution_harness=requested)


@pytest.mark.parametrize('resource', [
    {'kind': 'skill', 'id': 'other'},
    {'kind': 'mcp', 'id': 'resource'},
])
def test_rejects_different_resource(resource):
    with pytest.raises(ValueError):
        summarize_monitoring(_view(_snapshot(1, resource=resource)),
                             execution_harness='beichen')


@pytest.mark.parametrize('outcome', ['loaded', 'started', 'unknown'])
def test_nonterminal_outcomes_are_counted_but_excluded(outcome):
    excluded = _snapshot(2, outcome=outcome, totals=(100, 200))
    group = summarize_monitoring(_view(_snapshot(1), excluded),
                                 execution_harness='beichen')['versions'][0]
    assert (group['retained_count'], group['terminal_count'], group['excluded_count']) == (2, 1, 1)
    assert group['outcome_counts'][outcome] == 1
    assert group['observed_request_count'] == 3
    assert group['complete_usage_count'] == 1
    assert group['incomplete_usage_count'] == 0
    assert group['mean_actual_total_tokens'] == 10
    assert group['mean_observed_requests'] == 1
    alone = summarize_monitoring(_view(excluded), execution_harness='beichen')['versions'][0]
    assert alone['complete_usage_count'] == alone['incomplete_usage_count'] == 0
    assert alone['mean_actual_total_tokens'] is None
    assert alone['median_actual_total_tokens'] is None
    assert alone['mean_observed_requests'] is None
    assert alone['usage_coverage'] is None


@pytest.mark.parametrize('outcome,totals', [
    ('succeeded', ()),
    ('failed', (None,)),
    ('cancelled', (7, None)),
    ('denied', (None,)),
])
def test_incomplete_usage_is_not_zero_or_inferred(outcome, totals):
    group = summarize_monitoring(_view(_snapshot(1, outcome=outcome, totals=totals)),
                                 execution_harness='beichen')['versions'][0]
    assert group['terminal_count'] == 1
    assert group['excluded_count'] == 0
    assert group['outcome_counts'][outcome] == 1
    assert group['complete_usage_count'] == 0
    assert group['incomplete_usage_count'] == 1
    assert group['observed_request_count'] == len(totals)
    assert group['mean_observed_requests'] == (len(totals) if totals else None)
    assert group['mean_actual_total_tokens'] is None
    assert group['median_actual_total_tokens'] is None
    assert group['usage_coverage'] == 0


def test_ordinal_order_and_only_newest_known_pair_are_compared():
    view = _view(
        _snapshot(2, version='v9', ordinal=2, totals=(10,)),
        _snapshot(4, version=None, ordinal=None, totals=(50,)),
        _snapshot(1, version='zz-oldest', ordinal=1, totals=(999,)),
        _snapshot(3, version='v10', ordinal=3, totals=(20,)),
    )
    result = summarize_monitoring(view, execution_harness='beichen')
    assert [group['version'] for group in result['versions']] == [
        'v10', 'v9', 'zz-oldest', None,
    ]
    comparison = result['comparison']
    assert comparison['old']['version'] == 'v9'
    assert comparison['old']['version_first_seen'] == 2
    assert comparison['new']['version'] == 'v10'
    assert comparison['new']['version_first_seen'] == 3
    assert comparison['old']['complete_usage_count'] == 1
    assert comparison['new']['usage_coverage'] == 1
    assert comparison['metrics']['mean_actual_total_tokens'] == {
        'old_mean': 10, 'new_mean': 20, 'delta_ratio': 1,
    }
    assert comparison['metrics']['mean_observed_requests']['delta_ratio'] == 0
    assert 'not quality rankings' in result['notice']
    json.dumps(result, allow_nan=False)


@pytest.mark.parametrize('other_totals,expected_mean,expected_median', [
    ((30,), 20, 20),
    ((30, 100), 140 / 3, 30),
])
def test_invocation_samples_sum_retries_and_have_descriptive_medians(
        other_totals, expected_mean, expected_median):
    snapshots = [_snapshot(1, totals=(4, 6), split=True)]
    snapshots.extend(_snapshot(index, totals=(total,))
                     for index, total in enumerate(other_totals, start=2))
    result = summarize_monitoring(_view(*snapshots), execution_harness='beichen')
    group = result['versions'][0]
    assert group['complete_usage_count'] == len(snapshots)
    assert group['incomplete_usage_count'] == 0
    assert group['observed_request_count'] == len(snapshots) + 1
    assert group['mean_actual_total_tokens'] == pytest.approx(expected_mean)
    assert group['median_actual_total_tokens'] == expected_median
    assert group['mean_observed_requests'] == pytest.approx(
        (len(snapshots) + 1) / len(snapshots))
    json.dumps(result, allow_nan=False)


@pytest.mark.parametrize('old_totals,new_totals,old_mean,new_mean,token_ratio,request_ratio', [
    ((0,), (2,), 0, 2, None, 0),
    ((), (2,), None, 2, None, None),
    ((None,), (2,), None, 2, None, 0),
    ((2,), (None,), 2, None, None, 0),
    ((0,), (0,), 0, 0, None, 0),
    ((4,), (2,), 4, 2, -0.5, 0),
])
def test_comparison_handles_zero_and_missing_baselines(
        old_totals, new_totals, old_mean, new_mean, token_ratio, request_ratio):
    result = summarize_monitoring(_view(
        _snapshot(1, version='old', ordinal=1, totals=old_totals),
        _snapshot(2, version='new', ordinal=2, totals=new_totals),
    ), execution_harness='beichen')
    metrics = result['comparison']['metrics']
    assert metrics['mean_actual_total_tokens'] == {
        'old_mean': old_mean, 'new_mean': new_mean, 'delta_ratio': token_ratio,
    }
    assert metrics['mean_observed_requests']['delta_ratio'] == request_ratio
    json.dumps(result, allow_nan=False)


@pytest.mark.parametrize('conflict', ['version_ordinal', 'ordinal_collision', 'invocation_id'])
def test_rejects_conflicting_identities(conflict):
    first = _snapshot(1)
    if conflict == 'version_ordinal':
        second = _snapshot(2, ordinal=2)
    elif conflict == 'ordinal_collision':
        second = _snapshot(2, version='other', ordinal=1)
    else:
        second = _snapshot(2, invocation_id=first.invocation_id)
    with pytest.raises(ValueError):
        summarize_monitoring(_view(first, second), execution_harness='beichen')


def test_aggregate_counters_are_not_trusted_and_input_is_unchanged():
    snapshot = _snapshot(1, totals=(4, 6))
    inflated = _view(snapshot, invocation_count=999, attempt_count=999, error_count=999,
                     usage={
                         'request_count': 999,
                         'invocations_without_requests': 999,
                         **{field: {'known_sum': 999, 'unknown_count': 999} for field in (
                             'actual_input_tokens', 'actual_output_tokens', 'actual_total_tokens',
                         )},
                     })
    before = inflated.model_dump()
    result = summarize_monitoring(inflated, execution_harness='beichen')
    assert result == summarize_monitoring(_view(snapshot), execution_harness='beichen')
    assert result['versions'][0]['observed_request_count'] == 2
    assert result['versions'][0]['mean_actual_total_tokens'] == 10
    assert inflated.model_dump() == before


@pytest.mark.parametrize('malformation', [
    'outcome', 'tokens', 'duplicate_request', 'version_ordinal', 'extra',
])
def test_revalidates_malformed_views_and_model_instances(malformation):
    snapshot = _snapshot(1)
    view = _view(snapshot)
    if malformation == 'outcome':
        bad_snapshot = snapshot.model_copy(update={'outcome': 'unrecognized'})
        invalid = view.model_copy(update={'snapshots': (bad_snapshot,)})
    else:
        invalid = view.model_dump()
        raw = invalid['snapshots'][0]
        if malformation == 'tokens':
            raw['attempts'][0]['requests'][0]['actual_total_tokens'] = True
        elif malformation == 'duplicate_request':
            request = raw['attempts'][0]['requests'][0]
            raw['attempts'][0]['requests'] = (request, dict(request))
        elif malformation == 'version_ordinal':
            raw['version_first_seen'] = None
        else:
            invalid['unexpected'] = 1
    with pytest.raises(ValueError):
        summarize_monitoring(invalid, execution_harness='beichen')


@pytest.mark.parametrize('harness', ['beichen', 'workbench'])
@pytest.mark.parametrize('include_known', [False, True])
def test_unknown_version_never_supplies_a_comparison_partner(harness, include_known):
    snapshots = [_snapshot(1, version=None, ordinal=None, execution_harness=harness)]
    if include_known:
        snapshots.append(_snapshot(2, execution_harness=harness))
    result = summarize_monitoring(_view(*snapshots, execution_harness=harness),
                                  execution_harness=harness)
    assert result['execution_harness'] == harness
    assert result['comparison'] is None
    assert result['versions'][-1]['version'] is None
    assert result['versions'][-1]['version_first_seen'] is None
    empty = summarize_monitoring(_view(execution_harness=harness), execution_harness=harness)
    assert empty['versions'] == []
    assert empty['comparison'] is None
