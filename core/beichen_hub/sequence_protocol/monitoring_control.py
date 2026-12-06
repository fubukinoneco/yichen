"""Native monitoring settings and bounded, caller-filtered observation."""
from __future__ import annotations

from collections import Counter
from collections.abc import Callable
from statistics import mean
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

from ..contracts import canonical_json_hash
from ..errors import HubRuntimeError
from .caller_access import CallerAccessFlags, CallerAccessTarget
from .monitoring import Harness, execution_requests
from .monitoring_alerts import evaluate_alerts, render_dynamic_alerts
from .monitoring_owner import owned_monitoring_resource, protocol_monitoring_resource
from .monitoring_statistics import summarize_monitoring


_Revision = Annotated[int, Field(ge=0, lt=2**53 - 1)]
_Count = Annotated[int, Field(ge=1, le=1_000_000_000)]
_Ratio = Annotated[float, Field(gt=0, le=100, allow_inf_nan=False)]


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class MonitoringRules(_Strict):
    error_threshold: _Count = 2
    request_threshold: _Count | None = None
    token_threshold: _Count | None = None
    relative_request_threshold: _Ratio | None = None
    relative_token_threshold: _Ratio | None = None
    duration_ms_threshold: _Count | None = None
    relative_duration_threshold: _Ratio | None = None
    minimum_samples: Annotated[int, Field(ge=1, le=30)] = 3


class MonitoringSettingsRecord(_Strict):
    schema_version: Literal[1] = 1
    revision: _Revision = 0
    rules: MonitoringRules = Field(default_factory=MonitoringRules)
    last_operation: Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")] | None = None
    last_sha256: Annotated[str, Field(pattern=r"^[a-f0-9]{64}$")] | None = None


class MonitoringRuleChange(_Strict):
    operation_id: Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")]
    expected_revision: _Revision
    rules: MonitoringRules


class MonitoringSnapshotRequest(_Strict):
    harness: Harness
    view: Literal['overview', 'tools', 'mcp', 'skills'] = 'tools'
    offset: Annotated[int, Field(ge=0, le=100_000)] = 0
    expected: Annotated[str, Field(pattern=r'^[a-f0-9]{64}$')] | None = None

    @model_validator(mode='after')
    def has_cursor(self):
        if self.offset and (self.expected is None or self.view == 'overview'):
            raise ValueError('A continuation requires the original visible resource snapshot.')
        return self


class CallerFlagsChange(_Strict):
    operation_id: Annotated[str, Field(pattern=r"^[a-f0-9]{32}$")]
    expected_revision: _Revision
    target: CallerAccessTarget
    flags: CallerAccessFlags
    changed_field: Literal['beichen', 'workbench'] | None = None


def native_monitoring_snapshot(application, request):
    from .resource_frontend import NativeSequenceResources

    access = application.sequence_resources_access
    monitor = application.sequence_runtime.monitoring

    def epoch():
        return (access.visibility_revision(), application.capability_registry.generation,
                application.sequence_protocols.generation, application.sequence_interfaces.generation)

    before = epoch()
    viewer = NativeSequenceResources(application)
    overview = request.view == 'overview'
    projection = viewer.page_for_monitoring(request.harness, view=None if overview else request.view,
        offset=request.offset, limit=100 if overview else 8, expected=request.expected)
    groups = {item['package_id']: item['display_name'] for item in
              application.tool_disclosure_directory.inspect(tuple(application.capability_registry.directory_inventory()))['packages']}
    groups.update(access.external_groups('native_admin' if request.harness == 'beichen' else 'workbench'))
    inventory = {}
    targets = {}

    def add(resource, title, kind, identifier, *, for_stats=True):
        target = CallerAccessTarget(kind=kind, id=identifier)
        if for_stats:
            inventory[resource] = title
        targets[target.kind, target.id] = (resource, title, target)

    def collect(row, view):
        identity = row['identity']
        origin, identifier, title = identity['origin'], identity['ref_id'], row['name']
        if view == 'tools':
            for group in row['group_ids']:
                if group in groups:
                    add(owned_monitoring_resource('tool_group', group), groups[group], 'tool_group', group)
        elif view == 'mcp' and origin == 'material':
            add(owned_monitoring_resource('mcp', identifier), title, 'mcp', identifier)
        elif origin == 'protocol':
            resource = protocol_monitoring_resource(identifier)
            add(resource, title, 'skill', identifier)
            # The pre-existing fixed export also checks the original ability
            # alias. An old alias denial must remain visible to the owner.
            if (request.harness == 'beichen' and access.passive_protocol_workbench_alias(CallerAccessTarget(kind='skill', id=identifier)) is None
                    and access.inspect(CallerAccessTarget(kind='ability', id=identifier)).flags != access.inspect(
                    CallerAccessTarget(kind='skill', id=identifier)).flags):
                add(resource, f'{title} (Ability)', 'ability', identifier, for_stats=False)
        elif origin == 'material':
            add(owned_monitoring_resource('skill', identifier), title, 'skill', identifier)

    for category, rows in projection['views'].items():
        for row in rows:
            collect(row, category)
    measured_resource_limit = 128 if overview else 8
    truncated = any(page['next_offset'] is not None for page in projection['pages'].values()) if overview else False
    truncated |= len(inventory) > measured_resource_limit
    inventory = dict(tuple(inventory.items())[:measured_resource_limit])
    # The native owner can edit existing targets even when this harness hides
    # them; no permission to use the target is inferred from the setting.
    management = []
    if request.harness == 'beichen' and not overview:
        for resource, title, target in targets.values():
            current = access.inspect(target)
            if current.revision != before[0] or current.flags is None:
                continue
            workbench_supported = target.kind != 'tool_group' or access.supports_workbench_group(target.id)
            workbench_forbidden = target.kind == 'tool_group' and access.workbench_group_forbidden(target.id)
            alias = access.passive_protocol_workbench_alias(target)
            alias_flags = access.inspect(alias).flags if alias is not None else None
            workbench = current.flags.workbench and not workbench_forbidden and (alias is None or bool(alias_flags and alias_flags.workbench))
            management.append({"resource": resource.model_dump(mode="json"), "title": title,
                "target": target.model_dump(mode="json"),
                "flags": {"beichen": current.flags.beichen and (alias is None or bool(alias_flags and alias_flags.beichen)),
                           "workbench": workbench},
                "workbench_support": 'forbidden' if workbench_forbidden else 'available' if workbench_supported else 'unavailable'})
    # Read a bounded neighborhood from the same visible snapshot, so a
    # cross-category causal endpoint cannot expose a withdrawn resource.
    visible_neighbors = dict(inventory)
    adjacent = viewer.page_for_monitoring(request.harness, limit=100,
        expected=projection['snapshot_hash']) if inventory and not overview else {'views': {}}
    for category, items in adjacent['views'].items():
        for row in items:
            origin, identifier = row['identity']['origin'], row['identity']['ref_id']
            if category == 'tools':
                for group in row['group_ids']:
                    if group in groups:
                        visible_neighbors[owned_monitoring_resource('tool_group', group)] = groups[group]
            elif category == 'mcp' and origin == 'material':
                visible_neighbors[owned_monitoring_resource('mcp', identifier)] = row['name']
            elif category == 'skills' and origin in {'material', 'protocol'}:
                identity = (protocol_monitoring_resource(identifier) if origin == 'protocol'
                            else owned_monitoring_resource('skill', identifier))
                visible_neighbors[identity] = row['name']
    payload = project_monitoring(monitor, tuple(inventory.items()), harness=request.harness,
        status_visible=request.harness == 'beichen', include_unobserved=not overview,
        neighbors=tuple(visible_neighbors.items())[:128], overview=overview)
    if before != epoch():
        raise HubRuntimeError("HUB-SEQUENCE-MONITORING-CONFLICT", "Sequence visibility changed during observation.")
    page = ({'offset': 0, 'limit': 0, 'next_offset': None} if overview else projection['pages'][request.view])
    # This is a cursor, not a count of resource observations or discovered MCP
    # targets. Perform live revalidation again for every requested page.
    payload.update(management=management, availability_revision=before[0], view=request.view,
                   page={key: page[key] for key in ('offset', 'limit', 'next_offset')}, expected=projection['snapshot_hash'],
                   inventory=projection['summary']['counts'], inventory_coverage=projection['view_status'],
                   alert_scope_partial=truncated)
    return payload


def _duration_alerts(view, rules):
    absolute, versions = [], {}
    known_versions = sorted({row.version_first_seen for row in view.snapshots if row.version_first_seen is not None})
    for row in view.snapshots:
        if row.outcome not in {"succeeded", "failed", "cancelled", "denied"} or row.attribution == 'composite':
            continue
        # Only one measured physical interval has an unambiguous duration.
        # Summing arbitrary child attempts may double-count overlap.
        if len(row.attempts) != 1 or row.attempts[0].elapsed_ms is None:
            continue
        elapsed = row.attempts[0].elapsed_ms
        if rules.duration_ms_threshold is not None and elapsed > rules.duration_ms_threshold:
            absolute.append({"type": "elapsed_time", "severity": "warning", "invocation_id": row.invocation_id,
                             "measured": elapsed, "threshold": rules.duration_ms_threshold})
        if row.version_first_seen is not None:
            versions.setdefault(row.version_first_seen, []).append(elapsed)
    change = None
    if len(known_versions) >= 2 and rules.relative_duration_threshold is not None:
        old, new = known_versions[-2:]
        low, high = versions.get(old, []), versions.get(new, [])
        if min(len(low), len(high)) >= rules.minimum_samples and (baseline := mean(low)) > 0:
            ratio = (mean(high) - baseline) / baseline
            if abs(ratio) > rules.relative_duration_threshold:
                change = {"metric": "elapsed_ms", "old_version_first_seen": old,
                          "new_version_first_seen": new, "old_mean": baseline, "new_mean": mean(high),
                          "delta_ratio": ratio, "old_terminal_count": len(low), "new_terminal_count": len(high)}
    return absolute, change, sum(len(rows) for rows in versions.values())


def _configured_alerts(view, *, harness, rules, statistics):
    limits = rules.model_dump(exclude={"duration_ms_threshold", "relative_duration_threshold", "minimum_samples"})
    alerts = evaluate_alerts(view, execution_harness=harness, **limits)
    if not alerts.version_changes:
        return alerts
    sides = statistics['comparison']

    def enough_samples(change):
        field = 'request_sample_count' if change.metric == 'observed_requests' else 'complete_usage_count'
        return min(sides['old'][field], sides['new'][field]) >= rules.minimum_samples

    return alerts.model_copy(update={'version_changes': tuple(item for item in alerts.version_changes if enough_samples(item))})


def project_monitoring(monitor, resources, *, harness: Harness, status_visible: bool = False,
                       include_unobserved: bool = False, neighbors=(), overview: bool = False):
    """resources are already authorized; never derive visible names from the database."""
    counters, entries, edges = Counter(), [], Counter()
    names = dict(resources)
    names.update(neighbors)
    settings, views = monitor.read_projection(tuple(names), execution_harness=harness)
    by_id = {item.invocation_id: item for view in views.values() for item in view.snapshots}
    activity = []
    for resource, title in resources:
        view = views[resource]
        if view.invocation_count == 0 and not include_unobserved:
            continue
        statistics = summarize_monitoring(view, execution_harness=harness)
        alerts = _configured_alerts(view, harness=harness, rules=settings.rules, statistics=statistics)
        elapsed_alerts, elapsed_change, elapsed_samples = _duration_alerts(view, settings.rules)
        shown_alerts = [{"type": item.type, "severity": item.severity, "invocation_id": item.invocation_id,
                         "measured": item.measured, "threshold": item.threshold}
                        for item in alerts.items[:8]] + elapsed_alerts[:4]
        changes = [item.model_dump(mode="json") for item in alerts.version_changes]
        if elapsed_change is not None:
            changes.append(elapsed_change)
        counters.update(item.type for item in alerts.items)
        counters['elapsed_time'] += len(elapsed_alerts)
        counters['version_change'] += len(changes)
        if any(item.request_coverage == 'partial' and item.attribution != 'composite' for item in view.snapshots):
            counters['partial_observation'] += 1
        if overview:
            if shown_alerts or changes:
                activity.append({"title": title, "alerts": shown_alerts[:2], "version_changes": changes[:1]})
            continue
        routes = Counter((request.channel_ref, request.model_ref) for item in view.snapshots
                         for request in execution_requests(item) if request.channel_ref is not None or request.model_ref is not None)
        entries.append({"resource": resource.model_dump(mode="json"), "title": title,
            "retained_invocations": view.invocation_count, "attempts": view.attempt_count,
            "outcomes": dict(Counter(item.outcome for item in view.snapshots)),
            "origins": dict(Counter((item.origin_harness or 'unknown') for item in view.snapshots)),
            "composite_invocations": sum(item.attribution == 'composite' for item in view.snapshots),
            "review_requests": sum(request.phase == 'approval_review' for item in view.snapshots
                                   for attempt in item.attempts for request in attempt.requests),
            "observed_routes": [{"channel_ref": channel, "model_ref": model, "request_count": count}
                                for (channel, model), count in routes.most_common(8)],
            "recorded_requests": view.usage.request_count if (view.usage.request_count or any(
                item.request_coverage == 'complete' for item in view.snapshots)) else None,
            "actual_input_tokens": view.usage.actual_input_tokens.model_dump(mode="json"),
            "actual_output_tokens": view.usage.actual_output_tokens.model_dump(mode="json"),
            "actual_total_tokens": view.usage.actual_total_tokens.model_dump(mode="json"),
            "usage_coverage": {"total": view.invocation_count, "not_attributed": view.usage.invocations_without_requests,
                               "complete_boundary": sum(item.request_coverage == 'complete' for item in view.snapshots),
                               "partial_boundary": sum(item.request_coverage == 'partial' for item in view.snapshots)},
            "alerts": shown_alerts, "elapsed_samples": elapsed_samples, "version_changes": changes,
            "statistics": statistics,
            "recent_calls": [_call_summary(item) for item in view.snapshots[:12]],
        })
    current = {resource for resource, _ in resources}
    for item in by_id.values():
        parent = by_id.get(item.link.parent_invocation_id) if item.link is not None else None
        if (not overview and parent is not None and parent.resource != item.resource
                and (item.resource in current or parent.resource in current)):
            edges[(parent.resource, item.resource, item.link.relation)] += 1
    coverage_gap = monitor.health()["coverage_gap"] if status_visible else None
    if coverage_gap:
        counters['coverage_gap'] += 1
    return {"harness": harness, "coverage_gap": coverage_gap,
            "rules": settings.rules.model_dump(mode="json"), "rules_revision": settings.revision,
            "categories": {kind: count for kind, count in counters.items() if count}, "resources": entries,
            "recent_alerts": activity[:12],
            "causal_links": [{"from": names[parent], "to": names[child], "relation": relation, "observed_count": count}
                             for (parent, child, relation), count in edges.most_common(16)],
            "link_coverage": 'visible_retained_samples'}


def _call_summary(item):
    requests = execution_requests(item)
    excluded = {request.request_id for attempt in item.attempts for request in attempt.requests
                if item.attribution == 'composite' or request.phase == 'approval_review'}
    return {"invocation_id": item.invocation_id, "version": item.version,
            "version_first_seen": item.version_first_seen, "outcome": item.outcome,
            "origin_harness": item.origin_harness, "attribution": item.attribution,
            "request_coverage": item.request_coverage,
            "observed_requests": len(requests) if requests or item.request_coverage == 'complete' else None,
            "elapsed_ms": item.attempts[0].elapsed_ms if len(item.attempts) == 1 else None,
            "artifact_refs": item.artifact_refs,
            "token_totals": {dimension: _observed_sum(requests, dimension) for dimension in
                             ('actual_input_tokens', 'actual_output_tokens', 'actual_total_tokens')},
            "error_codes": list(dict.fromkeys(error.code for attempt in item.attempts for error in attempt.errors
                                              if error.error_id not in excluded))[:8]}


def _observed_sum(requests, dimension):
    values = [value for request in requests if (value := getattr(request, dimension)) is not None]
    return {"known_sum": sum(values) if values else None, "unknown_count": len(requests) - len(values)}


def project_dynamic_monitoring(monitor, resources, *, harness: Harness,
                               core_admin: bool | Callable[[], bool] = False) -> str:
    if not resources:
        return ''
    result = []
    settings, views = monitor.read_projection(tuple(resource for resource, _ in resources[:8]), execution_harness=harness)
    for resource, _ in resources[:8]:
        view = views[resource]
        if view.invocation_count == 0:
            continue
        # Prompt text includes only typed evidence and never SDK error strings.
        flags = _configured_alerts(view, harness=harness, rules=settings.rules,
                                 statistics=summarize_monitoring(view, execution_harness=harness))
        elapsed, changes, _ = _duration_alerts(view, settings.rules)
        if flags.items or flags.version_changes or elapsed or changes:
            if callable(core_admin):
                core_admin = core_admin() is True
            # Keep the recommendation intact rather than truncating its bounds.
            clean = flags.model_copy(update={'items': flags.items[:2], 'truncated_count': 0,
                                             'total_count': len(flags.items[:2]), 'version_changes': flags.version_changes[:1]})
            rendered = render_dynamic_alerts(clean, caller=harness, core_admin=core_admin)
            if elapsed:
                item = elapsed[0]
                rendered += f"\n{resource.id} {item['invocation_id']} \u8017\u65f6 {item['measured']}ms > {item['threshold']}ms\u3002"
            if changes:
                rendered += f"\n{resource.id} \u6700\u8fd1\u4e24\u7248\u8017\u65f6 {changes['old_mean']}ms \u2192 {changes['new_mean']}ms\u3002"
            if not clean.items and not clean.version_changes:
                rendered += ('\n\u8bf7\u5728\u65e2\u6709\u6388\u6743\u5185\u68c0\u67e5\u3002' if core_admin and harness == 'beichen'
                             else '\n\u8bf7\u4e0e\u7528\u6237\u5171\u540c\u68c0\u67e5\uff0c\u4e0d\u589e\u52a0\u4efb\u4f55\u6743\u9650\u3002')
            if len(rendered) + sum(len(text) + 2 for text in result) <= 1800:
                result.append(rendered.strip())
        if len(result) >= 2:
            break
    return "\n\n".join(result)


def _next_rules(current, change):
    digest = canonical_json_hash(change.model_dump(mode="json"))
    if current.last_operation == change.operation_id:
        if current.last_sha256 != digest:
            raise HubRuntimeError("HUB-SEQUENCE-MONITORING-CONFLICT", "Monitoring settings operation changed.")
        return current
    if current.revision != change.expected_revision or current.revision >= 2**53 - 2:
        raise HubRuntimeError("HUB-SEQUENCE-MONITORING-CONFLICT", "Monitoring settings were changed.")
    return MonitoringSettingsRecord(revision=current.revision + 1, rules=change.rules,
        last_operation=change.operation_id, last_sha256=digest)
