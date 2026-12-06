'''Passive descriptive statistics over a partial retained monitoring window.'''
from __future__ import annotations

from collections import Counter
from statistics import mean, median

from .monitoring import Harness, InvocationSnapshot, MonitoringView, execution_requests

_OUTCOMES = (
    'loaded', 'started', 'succeeded', 'failed', 'cancelled', 'denied', 'unknown',
)
_TERMINAL = frozenset({'succeeded', 'failed', 'cancelled', 'denied'})
_COMPARISON_FIELDS = (
    'version', 'version_first_seen', 'retained_count', 'terminal_count',
    'excluded_count', 'observed_request_count', 'request_sample_count', 'complete_usage_count',
    'incomplete_usage_count', 'composite_count', 'usage_coverage',
)
_NOTICE = (
    'Results reflect different harness mechanisms and workload, not quality rankings.'
)


def _summarize_version(snapshots: list[InvocationSnapshot]) -> dict:
    individual = [snapshot for snapshot in snapshots if snapshot.attribution != 'composite']
    outcomes = Counter(snapshot.outcome for snapshot in individual)
    complete_totals: list[int] = []
    terminal_requests: list[int] = []
    observed_request_count = terminal_count = 0
    for snapshot in individual:
        requests = execution_requests(snapshot)
        observed_request_count += len(requests)
        if snapshot.outcome not in _TERMINAL:
            continue
        terminal_count += 1
        # Report observed counts for old rows with actual requests, but never
        # turn entirely unobserved execution or known truncation into a zero.
        if snapshot.request_coverage == 'complete' or (requests and snapshot.request_coverage is None):
            terminal_requests.append(len(requests))
        totals = [request.actual_total_tokens for request in requests
                  if request.actual_total_tokens is not None]
        if requests and snapshot.request_coverage != 'partial' and len(totals) == len(requests):
            complete_totals.append(sum(totals))
    complete_count = len(complete_totals)
    return {
        'version': snapshots[0].version,
        'version_first_seen': snapshots[0].version_first_seen,
        'retained_count': len(snapshots),
        'terminal_count': terminal_count,
        'excluded_count': len(snapshots) - terminal_count,
        'composite_count': len(snapshots) - len(individual),
        'outcome_counts': {outcome: outcomes[outcome] for outcome in _OUTCOMES},
        'observed_request_count': observed_request_count,
        'request_sample_count': len(terminal_requests),
        'complete_usage_count': complete_count,
        'incomplete_usage_count': terminal_count - complete_count,
        'usage_coverage': complete_count / terminal_count if terminal_count else None,
        'mean_actual_total_tokens': mean(complete_totals) if complete_totals else None,
        'median_actual_total_tokens': median(complete_totals) if complete_totals else None,
        'mean_observed_requests': mean(terminal_requests) if terminal_requests else None,
    }


def _compare(old: dict, new: dict) -> dict:
    metrics = {}
    for metric in ('mean_actual_total_tokens', 'mean_observed_requests'):
        old_mean, new_mean = old[metric], new[metric]
        metrics[metric] = {
            'old_mean': old_mean,
            'new_mean': new_mean,
            'delta_ratio': (
                (new_mean - old_mean) / old_mean
                if old_mean is not None and new_mean is not None and old_mean != 0
                else None
            ),
        }
    return {
        'old': {field: old[field] for field in _COMPARISON_FIELDS},
        'new': {field: new[field] for field in _COMPARISON_FIELDS},
        'metrics': metrics,
    }


def summarize_monitoring(view: MonitoringView, *, execution_harness: Harness) -> dict:
    '''Recompute descriptive per-version statistics, without trusting aggregates.

    Requests from every retained outcome contribute to observed_request_count;
    only terminal, noncomposite calls contribute to arithmetic. Token samples sum the explicit
    actual_total_tokens across all attempts of one invocation, and require at
    least one request with no missing totals. Input/output counters are not used.
    usage_coverage is complete_usage_count / terminal_count, or None without
    terminal calls. Comparison sides carry the corresponding counts/coverage.
    '''
    view = MonitoringView.model_validate(view, strict=True)
    if (not isinstance(execution_harness, str)
            or execution_harness not in ('beichen', 'workbench')
            or view.execution_harness != execution_harness):
        raise ValueError('An explicit matching execution harness is required.')

    groups: dict[str | None, list[InvocationSnapshot]] = {}
    version_ordinals: dict[str | None, int | None] = {}
    ordinal_versions: dict[int, str | None] = {}
    invocation_ids: set[str] = set()
    for snapshot in view.snapshots:
        if (snapshot.execution_harness != execution_harness
                or snapshot.resource != view.resource):
            raise ValueError('Every snapshot must match the view resource and harness.')
        if snapshot.invocation_id in invocation_ids:
            raise ValueError('Duplicate invocation_id in monitoring view.')
        invocation_ids.add(snapshot.invocation_id)
        version, ordinal = snapshot.version, snapshot.version_first_seen
        if version in version_ordinals and version_ordinals[version] != ordinal:
            raise ValueError('A version has inconsistent first-seen ordinals.')
        if ordinal is not None:
            owner = ordinal_versions.setdefault(ordinal, version)
            if owner != version:
                raise ValueError('Different versions share a first-seen ordinal.')
        version_ordinals[version] = ordinal
        groups.setdefault(version, []).append(snapshot)

    versions = [_summarize_version(snapshots) for snapshots in groups.values()]
    versions.sort(key=lambda group: group['version_first_seen'] or 0, reverse=True)
    known = [group for group in versions if group['version'] is not None]
    comparison = _compare(known[1], known[0]) if len(known) >= 2 else None
    return {
        'resource': view.resource.model_dump(mode='json'),
        'execution_harness': execution_harness,
        'versions': versions,
        'comparison': comparison,
        'notice': _NOTICE,
    }
