'''Bounded alerts over trusted snapshots; no I/O or authorization decisions.

Validated results are data, not permission receipts. The host owns their source,
resource visibility and the live caller policy used during prompt composition.
'''
from __future__ import annotations

from math import isclose, isfinite
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter, field_validator, model_validator

from .monitoring import Harness, InvocationSnapshot, MonitoringView, Ordinal, Resource, Token, execution_requests
from .monitoring_statistics import summarize_monitoring

MAX_ALERTS = 16
_HARNESS = TypeAdapter(Harness)
_Count = Annotated[int, Field(strict=True, ge=0)]
_Positive = Annotated[int, Field(strict=True, ge=1)]
_AlertType = Literal['execution_failed', 'repeated_errors', 'request_budget', 'token_budget']


class _Model(BaseModel):
    model_config = ConfigDict(
        extra='forbid', frozen=True, strict=True, revalidate_instances='always',
    )


def _finite_float(value: object) -> float:
    if type(value) not in (int, float):
        raise ValueError('A finite int or float is required; booleans are not numbers here.')
    try:
        number = float(value)
    except OverflowError:
        raise ValueError('A finite number is required.') from None
    if not isfinite(number):
        raise ValueError('A finite number is required.')
    return number


def _relative_threshold(value: float | None) -> float | None:
    if value is None:
        return None
    number = _finite_float(value)
    if number <= 0:
        raise ValueError('Relative thresholds must be finite positive numbers.')
    return number


class VersionChangeNotice(_Model):
    '''Neutral descriptive comparison, not an invocation alert or permission receipt.'''

    metric: Literal['observed_requests', 'actual_total_tokens']
    old_version: Token
    new_version: Token
    old_version_first_seen: Ordinal
    new_version_first_seen: Ordinal
    old_mean: float = Field(ge=0)
    new_mean: float = Field(ge=0)
    delta_ratio: float
    threshold: float = Field(gt=0)
    old_terminal_count: _Positive
    new_terminal_count: _Positive
    old_complete_usage_count: _Count
    new_complete_usage_count: _Count

    @field_validator('old_mean', 'new_mean', 'delta_ratio', 'threshold', mode='before')
    @classmethod
    def finite_numbers(cls, value: object) -> float:
        return _finite_float(value)

    @model_validator(mode='after')
    def coherent(self) -> VersionChangeNotice:
        if (self.old_version == self.new_version
                or self.new_version_first_seen <= self.old_version_first_seen
                or self.old_mean == 0
                or self.old_complete_usage_count > self.old_terminal_count
                or self.new_complete_usage_count > self.new_terminal_count
                or (self.metric == 'actual_total_tokens'
                    and (not self.old_complete_usage_count
                         or not self.new_complete_usage_count))):
            raise ValueError('Incoherent version comparison samples.')
        expected = (self.new_mean - self.old_mean) / self.old_mean
        # Allow arithmetic rounding, but never let it manufacture a threshold crossing.
        if (not isfinite(expected)
                or not isclose(self.delta_ratio, expected, rel_tol=1e-12, abs_tol=0.0)
                or abs(expected) <= self.threshold
                or abs(self.delta_ratio) <= self.threshold):
            raise ValueError('Incoherent relative change or threshold.')
        return self


class _Alert(_Model):
    type: _AlertType
    severity: Literal['critical', 'warning']
    resource: Resource
    version: Token | None
    execution_harness: Harness
    invocation_id: Token
    invocation_first_seen: Ordinal
    measured: _Count
    threshold: _Positive | None

    @model_validator(mode='after')
    def policy(self) -> _Alert:
        if self.type == 'execution_failed':
            valid = self.severity == 'critical' and self.measured == 1 and self.threshold is None
        else:
            valid = self.severity == 'warning' and self.threshold is not None
            if valid:
                valid = (self.measured >= self.threshold if self.type == 'repeated_errors'
                         else self.measured > self.threshold)
        if not valid:
            raise ValueError('Invalid alert measurement or threshold.')
        return self


class AlertResult(_Model):
    execution_harness: Harness
    resource: Resource
    items: tuple[_Alert, ...] = Field(max_length=MAX_ALERTS)
    truncated_count: _Count
    total_count: _Count = Field(le=480)
    version_changes: tuple[VersionChangeNotice, ...] = Field(default=(), max_length=2)

    @model_validator(mode='after')
    def coherent(self) -> AlertResult:
        if (self.total_count != len(self.items) + self.truncated_count
                or (self.truncated_count and len(self.items) != MAX_ALERTS)
                or any(item.resource != self.resource
                       or item.execution_harness != self.execution_harness for item in self.items)
                or len({(item.invocation_id, item.type) for item in self.items}) != len(self.items)
                or len({change.metric for change in self.version_changes}) != len(self.version_changes)
                or len({(
                    change.old_version, change.new_version,
                    change.old_version_first_seen, change.new_version_first_seen,
                    change.old_terminal_count, change.new_terminal_count,
                    change.old_complete_usage_count, change.new_complete_usage_count,
                ) for change in self.version_changes}) > 1):
            raise ValueError('Incoherent alert result.')
        return self


def _threshold(value: int | None, *, optional: bool) -> None:
    if optional and value is None:
        return
    if type(value) is not int or value <= 0:
        raise ValueError('Thresholds must be strict positive integers.')


def evaluate_alerts(
    view: MonitoringView, *, execution_harness: Harness, error_threshold: int = 2,
    request_threshold: int | None = None, token_threshold: int | None = None,
    relative_request_threshold: float | None = None,
    relative_token_threshold: float | None = None,
) -> AlertResult:
    '''Evaluate supplied facts only; aggregate counters never establish alerts.'''
    harness = _HARNESS.validate_python(execution_harness, strict=True)
    _threshold(error_threshold, optional=False)
    _threshold(request_threshold, optional=True)
    _threshold(token_threshold, optional=True)
    relative_request_threshold = _relative_threshold(relative_request_threshold)
    relative_token_threshold = _relative_threshold(relative_token_threshold)
    if not isinstance(view, MonitoringView):
        raise ValueError('A trusted MonitoringView is required.')
    view = MonitoringView.model_validate(view, strict=True)
    if view.execution_harness != harness:
        raise ValueError('View and execution harness must match explicitly.')

    calls: dict[str, InvocationSnapshot] = {}
    ordinals: dict[int, str] = {}
    for snapshot in view.snapshots:
        if snapshot.resource != view.resource or snapshot.execution_harness != harness:
            raise ValueError('Snapshot resource or execution harness mismatch.')
        previous = calls.get(snapshot.invocation_id)
        if previous is not None and previous != snapshot:
            raise ValueError('Conflicting snapshots for one logical invocation.')
        owner = ordinals.setdefault(snapshot.invocation_first_seen, snapshot.invocation_id)
        if owner != snapshot.invocation_id:
            raise ValueError('Invocation ordinals must be unique.')
        calls[snapshot.invocation_id] = snapshot

    alerts: dict[tuple[str, str], _Alert] = {}
    for snapshot in calls.values():
        def add(kind: _AlertType, measured: int, threshold: int | None) -> None:
            alerts[(snapshot.invocation_id, kind)] = _Alert(
                type=kind, severity='critical' if kind == 'execution_failed' else 'warning',
                resource=snapshot.resource, version=snapshot.version,
                execution_harness=harness, invocation_id=snapshot.invocation_id,
                invocation_first_seen=snapshot.invocation_first_seen,
                measured=measured, threshold=threshold,
            )

        requests = execution_requests(snapshot)
        excluded = {r.request_id for a in snapshot.attempts for r in a.requests
                    if snapshot.attribution == 'composite' or r.phase == 'approval_review'}
        errors = {e.error_id for a in snapshot.attempts for e in a.errors if e.error_id not in excluded}
        if snapshot.outcome == 'failed':
            add('execution_failed', 1, None)
        if len(errors) >= error_threshold:
            add('repeated_errors', len(errors), error_threshold)
        if request_threshold is not None and len(requests) > request_threshold:
            add('request_budget', len(requests), request_threshold)
        if (token_threshold is not None and requests
                and all(r.actual_total_tokens is not None for r in requests)):
            total = sum(r.actual_total_tokens for r in requests
                        if r.actual_total_tokens is not None)
            if total > token_threshold:
                add('token_budget', total, token_threshold)

    ordered = sorted(alerts.values(), key=lambda a: (
        0 if a.severity == 'critical' else 1,
        -a.invocation_first_seen, a.type, a.invocation_id,
    ))
    changes: list[VersionChangeNotice] = []
    if relative_request_threshold is not None or relative_token_threshold is not None:
        # Keep existing call deduplication semantics; statistics rejects duplicate IDs.
        comparison = summarize_monitoring(
            view.model_copy(update={'snapshots': tuple(calls.values())}),
            execution_harness=harness,
        )['comparison']
        if comparison is not None:
            old, new = comparison['old'], comparison['new']
            for metric, threshold in (
                ('observed_requests', relative_request_threshold),
                ('actual_total_tokens', relative_token_threshold),
            ):
                measured = comparison['metrics'][f'mean_{metric}']
                ratio = measured['delta_ratio']
                if (threshold is None or ratio is None or not isfinite(ratio)
                        or abs(ratio) <= threshold):
                    continue
                changes.append(VersionChangeNotice(
                    metric=metric,
                    old_version=old['version'], new_version=new['version'],
                    old_version_first_seen=old['version_first_seen'],
                    new_version_first_seen=new['version_first_seen'],
                    old_mean=measured['old_mean'], new_mean=measured['new_mean'],
                    delta_ratio=ratio, threshold=threshold,
                    old_terminal_count=old['terminal_count'],
                    new_terminal_count=new['terminal_count'],
                    old_complete_usage_count=old['complete_usage_count'],
                    new_complete_usage_count=new['complete_usage_count'],
                ))
    return AlertResult(
        execution_harness=harness, resource=view.resource,
        items=tuple(ordered[:MAX_ALERTS]), total_count=len(ordered),
        truncated_count=max(0, len(ordered) - MAX_ALERTS),
        version_changes=tuple(changes),
    )


def render_dynamic_alerts(
    result: AlertResult, *, caller: Harness, core_admin: bool = False,
) -> str:
    '''Render validated host-produced data; callers must enforce visibility.'''
    caller = _HARNESS.validate_python(caller, strict=True)
    if type(core_admin) is not bool:
        raise ValueError('core_admin must be a boolean.')
    payload = AlertResult.model_validate(result, strict=True)
    if caller != payload.execution_harness:
        raise ValueError('Caller and execution harness must match.')
    if not payload.items and not payload.version_changes:
        return ''

    lines = [
        f'监测数据（{payload.execution_harness}，{payload.resource.kind}/{payload.resource.id}；'
        f'共{payload.total_count}条，省略{payload.truncated_count}条）：',
    ]
    for item in payload.items:
        threshold = '不适用' if item.threshold is None else str(item.threshold)
        lines.append(
            f'- {item.resource.kind}/{item.resource.id}，版本{item.version or "未知"}，'
            f'调用{item.invocation_id}，{item.type}（{item.severity}）：'
            f'观测数{item.measured}，阈值{threshold}。'
        )
    for change in payload.version_changes:
        direction = '增加' if change.delta_ratio > 0 else '减少'
        lines.append(
            f'- 版本比较（中性变化提示）：版本{change.old_version}→{change.new_version}，'
            f'{change.metric}均值{change.old_mean}→{change.new_mean}，{direction}，'
            f'相对变化{change.delta_ratio}，阈值{change.threshold}（绝对变化率严格超过阈值）；'
            f'旧终态样本{change.old_terminal_count}，完整用量覆盖'
            f'{change.old_complete_usage_count}/{change.old_terminal_count}；'
            f'新终态样本{change.new_terminal_count}，完整用量覆盖'
            f'{change.new_complete_usage_count}/{change.new_terminal_count}。'
        )
    lines.append('变化本身不代表质量高低；执行环境（harness）机制及工作负载可能不同。')
    if caller == 'beichen' and core_admin:
        lines.append('Beichen 核心管理员可在既有授权及资源可见性范围内检查并优化；本提示不授予新权限。')
    else:
        lines.append('请与用户共同检查，仅在既有授权及资源可见性范围内操作；本提示不授予新权限。')
    text = '\n'.join(lines)
    if len(text) > 16384:
        raise ValueError('Rendered alerts exceed the output bound.')
    return text
