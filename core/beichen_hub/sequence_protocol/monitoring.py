'''Bounded, host-only telemetry snapshots; not runtime wiring or authorization.

Within each resource, version and invocation first-seen ordinals must each be
stable, unique and monotonic at logical creation, shared across both harnesses.
They are supplied by the host, never allocated from delivery order or timestamps.
This codec does not allocate them or establish provider provenance.

Only retained calls have identity/revision/request receipts. Fixed-size resource
registrations preserve retirement high-water marks after those receipts expire.
Old ordinals cannot resurrect retired telemetry; opaque IDs alone are not durable
identity authority. Unknown versions remain a separate retained bucket.
'''
from __future__ import annotations

import hashlib
import json
from collections.abc import Sequence
from typing import Annotated, Any, Literal, NoReturn

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator
from ..errors import HubRuntimeError

INVALID = 'HUB-SEQUENCE-MONITORING-INVALID'
CONFLICT = 'HUB-SEQUENCE-MONITORING-CONFLICT'
CAPACITY = 'HUB-SEQUENCE-MONITORING-CAPACITY'
RETIRED = 'HUB-SEQUENCE-MONITORING-RETIRED'
MAX_RESOURCES, VERSIONS_PER_RESOURCE, CALLS_PER_VERSION = 128, 3, 30
MAX_REVISIONS = 32
MAX_RECORD_BYTES, MAX_STATE_BYTES = 32 * 1024, 16 * 1024 * 1024

Harness = Literal['beichen', 'workbench']
Outcome = Literal['loaded', 'started', 'succeeded', 'failed', 'cancelled', 'denied', 'unknown']
Attribution = Literal['exclusive', 'composite']
RequestCoverage = Literal['complete', 'partial']
Token = Annotated[str, StringConstraints(
    strict=True, min_length=1, max_length=128, pattern=r'^[A-Za-z0-9][A-Za-z0-9_.:+-]*$',
)]
ErrorCode = Annotated[str, StringConstraints(
    strict=True, min_length=1, max_length=64, pattern=r'^[A-Z][A-Z0-9_:-]*$',
)]
Digest = Annotated[str, StringConstraints(pattern=r'^[0-9a-f]{64}$')]
Ordinal = Annotated[int, Field(strict=True, ge=1, le=(1 << 63) - 1)]
_HighWater = Annotated[int, Field(strict=True, ge=0, le=(1 << 63) - 1)]
ActualTokens = Annotated[int, Field(strict=True, ge=0, le=(1 << 63) - 1)]
Count = Annotated[int, Field(strict=True, ge=0)]
Revision = Annotated[int, Field(strict=True, ge=0, le=MAX_REVISIONS - 1)]
_COUNTERS = ('actual_input_tokens', 'actual_output_tokens', 'actual_total_tokens')
_TERMINAL_OUTCOMES = frozenset({'succeeded', 'failed', 'cancelled', 'denied'})

SEQUENCE_MONITORING_SCHEMA_SQL = '''
CREATE TABLE IF NOT EXISTS sequence_monitoring_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    payload_json TEXT NOT NULL,
    payload_hash TEXT NOT NULL CHECK (length(payload_hash) = 64)
);
'''
_SELECT = 'SELECT payload_json, payload_hash FROM sequence_monitoring_state WHERE singleton = 1'


def install_sequence_monitoring_schema(database: Any) -> None:
    '''Explicit host installation; deliberately not a runtime-state migration.'''
    with database.transaction() as connection:
        connection.execute(SEQUENCE_MONITORING_SCHEMA_SQL)


class _Model(BaseModel):
    model_config = ConfigDict(
        extra='forbid', frozen=True, strict=True, revalidate_instances='always',
    )


class Resource(_Model):
    kind: Literal['tool_group', 'mcp', 'skill']
    id: Token


class RequestUsage(_Model):
    '''Actual provider facts; the trusted host must validate request provenance.'''

    provider: Token
    request_id: Token
    actual_input_tokens: ActualTokens | None = None
    actual_output_tokens: ActualTokens | None = None
    actual_total_tokens: ActualTokens | None = None
    channel_ref: Token | None = Field(default=None, exclude_if=lambda value: value is None)
    model_ref: Token | None = Field(default=None, exclude_if=lambda value: value is None)
    phase: Literal['execution', 'approval_review'] | None = Field(default=None, exclude_if=lambda value: value is None)


class AttemptError(_Model):
    error_id: Token
    code: ErrorCode


class AttemptFact(_Model):
    attempt_id: Token | None = None
    outcome: Outcome
    errors: tuple[AttemptError, ...] = Field(default=(), max_length=8)
    requests: tuple[RequestUsage, ...] = Field(default=(), max_length=8)
    elapsed_ms: ActualTokens | None = Field(default=None, exclude_if=lambda value: value is None)


class MonitoringLink(_Model):
    parent_invocation_id: Token
    relation: Literal['nested', 'handoff']


class InvocationSnapshot(_Model):
    resource: Resource
    version: Token | None
    version_first_seen: Ordinal | None
    invocation_id: Token
    invocation_first_seen: Ordinal
    revision: Revision = 0
    execution_harness: Harness
    origin_harness: Harness | None
    outcome: Outcome
    attempts: tuple[AttemptFact, ...] = Field(default=(), max_length=8)
    artifact_refs: tuple[Token, ...] = Field(default=(), max_length=16)
    attribution: Attribution | None = Field(default=None, exclude_if=lambda value: value is None)
    request_coverage: RequestCoverage | None = Field(default=None, exclude_if=lambda value: value is None)
    link: MonitoringLink | None = Field(default=None, exclude_if=lambda value: value is None)

    @model_validator(mode='after')
    def identities(self) -> InvocationSnapshot:
        if (self.version is None) != (self.version_first_seen is None):
            raise ValueError('Unknown version requires an unknown version ordinal.')
        if self.attribution == 'composite' and self.request_coverage == 'complete':
            raise ValueError('Composite usage is not a complete per-resource sample.')
        if self.link is not None and self.link.parent_invocation_id == self.invocation_id:
            raise ValueError('A monitoring invocation cannot be its own parent.')
        groups = (
            [a.attempt_id for a in self.attempts],
            [e.error_id for a in self.attempts for e in a.errors],
            [(u.provider, u.request_id) for a in self.attempts for u in a.requests],
            self.artifact_refs,
        )
        if any(len(set(group)) != len(group) for group in groups):
            raise ValueError('Repeated telemetry fact identity.')
        return self


class CounterSum(_Model):
    known_sum: Count | None
    unknown_count: Count


class UsageSummary(_Model):
    request_count: Count
    invocations_without_requests: Count
    actual_input_tokens: CounterSum
    actual_output_tokens: CounterSum
    actual_total_tokens: CounterSum


class _Filter(_Model):
    resource: Resource
    execution_harness: Harness | None = None


class MonitoringView(_Filter):
    '''Partial retained telemetry, not a complete history or active-call registry.'''

    snapshots: tuple[InvocationSnapshot, ...] = Field(
        max_length=(VERSIONS_PER_RESOURCE + 1) * CALLS_PER_VERSION,
    )
    invocation_count: Count
    attempt_count: Count
    error_count: Count
    usage: UsageSummary


class _Watermark(_Model):
    resource: Resource
    invocation_retired_through: _HighWater = 0
    version_retired_through: _HighWater = 0


class _Receipt(_Model):
    hashes: tuple[Digest, ...] = Field(min_length=1, max_length=MAX_REVISIONS)
    snapshot: InvocationSnapshot


class _State(_Model):
    schema_version: Literal[2] = 2
    watermarks: tuple[_Watermark, ...] = Field(default=(), max_length=MAX_RESOURCES)
    records: tuple[_Receipt, ...] = Field(
        default=(),
        max_length=MAX_RESOURCES * (VERSIONS_PER_RESOURCE + 1) * CALLS_PER_VERSION,
    )


def _json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(',', ':'))


def _dump(value: _Model) -> str:
    return _json(value.model_dump(mode='json'))


def _hash(raw: str) -> str:
    return hashlib.sha256(raw.encode('utf-8')).hexdigest()


def _resource_key(resource: Resource) -> tuple[str, str]:
    return resource.kind, resource.id


def _identity(s: InvocationSnapshot) -> str:
    return _hash(_json([
        s.resource.kind, s.resource.id, s.version, s.version_first_seen,
        s.invocation_id, s.invocation_first_seen, s.execution_harness, s.origin_harness,
    ]))


def _requests(s: InvocationSnapshot) -> tuple[RequestUsage, ...]:
    return tuple(u for a in s.attempts for u in a.requests)


def execution_requests(s: InvocationSnapshot) -> tuple[RequestUsage, ...]:
    if s.attribution == 'composite':
        return ()
    return tuple(request for request in _requests(s) if request.phase != 'approval_review')


def _retained(records: Sequence[_Receipt]) -> set[int]:
    versions: dict[tuple[str, str], dict[str, int]] = {}
    for receipt in records:
        s = receipt.snapshot
        if s.version is not None and s.version_first_seen is not None:
            versions.setdefault(_resource_key(s.resource), {})[s.version] = s.version_first_seen
    active = {
        key: {version for version, _ in sorted(group.items(), key=lambda item: item[1])
              [-VERSIONS_PER_RESOURCE:]}
        for key, group in versions.items()
    }
    groups: dict[tuple[str, str, str | None], list[int]] = {}
    for i, receipt in enumerate(records):
        s = receipt.snapshot
        key = _resource_key(s.resource)
        if s.version is None or s.version in active.get(key, set()):
            groups.setdefault((*key, s.version), []).append(i)
    return {
        i for indexes in groups.values()
        for i in sorted(indexes, key=lambda i: records[i].snapshot.invocation_first_seen)
        [-CALLS_PER_VERSION:]
    }


def _audit(state: _State) -> None:
    resource_keys = [_resource_key(w.resource) for w in state.watermarks]
    watermarks = dict(zip(resource_keys, state.watermarks))
    snapshots = tuple(r.snapshot for r in state.records)
    if (len(watermarks) != len(state.watermarks) or len(watermarks) > MAX_RESOURCES
            or set(watermarks) != {_resource_key(s.resource) for s in snapshots}
            or len({s.invocation_id for s in snapshots}) != len(snapshots)
            or len({(*_resource_key(s.resource), s.invocation_first_seen)
                    for s in snapshots}) != len(snapshots)):
        raise ValueError('Invalid monitoring resource or invocation identity.')
    versions: dict[tuple[str, str, str | None], int | None] = {}
    orders: dict[tuple[str, str, int], str | None] = {}
    requests: set[tuple[str, str]] = set()
    for receipt in state.records:
        s = receipt.snapshot
        key = _resource_key(s.resource)
        watermark = watermarks[key]
        raw = _dump(s)
        if (s.revision != len(receipt.hashes) - 1 or _hash(raw) != receipt.hashes[-1]
                or len(raw.encode('utf-8')) > MAX_RECORD_BYTES):
            raise ValueError('Invalid monitoring snapshot or revision receipt.')
        version_key = (*key, s.version)
        if version_key in versions and versions[version_key] != s.version_first_seen:
            raise ValueError('Invalid monitoring version identity.')
        versions[version_key] = s.version_first_seen
        if s.version_first_seen is not None:
            order_key = (*key, s.version_first_seen)
            if (s.version_first_seen <= watermark.version_retired_through
                    or (order_key in orders and orders[order_key] != s.version)):
                raise ValueError('Invalid monitoring version retirement watermark.')
            orders[order_key] = s.version
        for usage in _requests(s):
            request_key = (usage.provider, usage.request_id)
            if request_key in requests:
                raise ValueError('Invalid retained monitoring request ownership.')
            requests.add(request_key)
    if _retained(state.records) != set(range(len(state.records))):
        raise ValueError('Expired monitoring receipts must not be persisted.')


def _load(row: Any) -> _State:
    if row is None:
        return _State()
    try:
        raw = row['payload_json']
        if type(raw) is not str or len(raw.encode('utf-8')) > MAX_STATE_BYTES:
            raise ValueError('Invalid monitoring payload size.')
        if row['payload_hash'] != _hash(raw):
            raise ValueError('Invalid monitoring payload hash.')
        state = _State.model_validate_json(raw, strict=True)
        # Canonical round-trip also rejects duplicate JSON keys and omitted fields.
        if raw != _dump(state):
            raise ValueError('Noncanonical monitoring payload.')
        _audit(state)
        return state
    except (ValueError, TypeError, KeyError, IndexError, RecursionError) as exc:
        raise HubRuntimeError(INVALID, 'Sequence monitoring state is corrupt.') from exc


def _conflict() -> NoReturn:
    raise HubRuntimeError(CONFLICT, 'Conflicting monitoring identity, revision, or immutable fact.')


def _retired() -> NoReturn:
    raise HubRuntimeError(RETIRED, 'Monitoring observation is outside the retained scope.')


def _limit(size: int, maximum: int) -> None:
    if size > maximum:
        raise HubRuntimeError(CAPACITY, 'Monitoring retained-state or resource capacity exceeded.')


def _outcome_progress(before: Outcome, after: Outcome) -> None:
    if before == after or before == 'unknown':
        return
    if (before == 'loaded' and (after == 'started' or after in _TERMINAL_OUTCOMES)
            or before == 'started' and after in _TERMINAL_OUTCOMES):
        return
    _conflict()


def _compatible(old: InvocationSnapshot, new: InvocationSnapshot) -> None:
    _outcome_progress(old.outcome, new.outcome)
    if (not set(old.artifact_refs).issubset(new.artifact_refs)
            or old.attribution is not None and old.attribution != new.attribution
            or old.request_coverage == 'complete' and new.request_coverage != 'complete'
            or old.request_coverage is not None and new.request_coverage is None
            or old.link is not None and old.link != new.link):
        _conflict()
    attempts = {a.attempt_id: a for a in new.attempts}
    for before in old.attempts:
        after = attempts.get(before.attempt_id)
        if after is None:
            _conflict()
        if before.elapsed_ms is not None and before.elapsed_ms != after.elapsed_ms:
            _conflict()
        _outcome_progress(before.outcome, after.outcome)
        errors = {e.error_id: e for e in after.errors}
        if any(errors.get(e.error_id) != e for e in before.errors):
            _conflict()
        usages = {(u.provider, u.request_id): u for u in after.requests}
        for previous in before.requests:
            current = usages.get((previous.provider, previous.request_id))
            if current is None or any(
                getattr(previous, field) is not None
                and getattr(previous, field) != getattr(current, field)
                for field in (*_COUNTERS, 'channel_ref', 'model_ref', 'phase')
            ):
                _conflict()


def _advance(state: _State, s: InvocationSnapshot, digest: str) -> _State | None:
    '''Apply validated input; None means an exact retained revision replay.'''
    records, watermarks = list(state.records), list(state.watermarks)
    watermark_index = next((i for i, w in enumerate(watermarks) if w.resource == s.resource), None)
    watermark = (watermarks[watermark_index] if watermark_index is not None
                 else _Watermark(resource=s.resource))
    index = next((i for i, r in enumerate(records)
                  if r.snapshot.invocation_id == s.invocation_id), None)
    if index is not None:
        old = records[index]
        if _identity(old.snapshot) != _identity(s):
            _conflict()
        if s.revision < len(old.hashes):
            if old.hashes[s.revision] != digest:
                _conflict()
            return None
        if s.revision != len(old.hashes):
            _conflict()
        _compatible(old.snapshot, s)
        hashes = old.hashes + (digest,)
    else:
        scoped = tuple(r.snapshot for r in records if r.snapshot.resource == s.resource)
        if any(old.invocation_first_seen == s.invocation_first_seen for old in scoped):
            _conflict()
        if any(old.version == s.version and old.version_first_seen != s.version_first_seen
               for old in scoped):
            _conflict()
        if s.version_first_seen is not None and any(
            old.version != s.version and old.version_first_seen == s.version_first_seen
            for old in scoped
        ):
            _conflict()
        if (s.invocation_first_seen <= watermark.invocation_retired_through
                or (s.version_first_seen is not None
                    and s.version_first_seen <= watermark.version_retired_through)):
            _retired()
        if s.revision != 0:
            _conflict()
        if watermark_index is None:
            _limit(len(watermarks) + 1, MAX_RESOURCES)
        hashes = (digest,)

    # Check the pre-pruning scope: this write must not transfer a retained request
    # even when accepting the new call/version would evict its current owner.
    owners = {(u.provider, u.request_id): r.snapshot.invocation_id
              for r in state.records for u in _requests(r.snapshot)}
    for usage in _requests(s):
        owner = owners.get((usage.provider, usage.request_id))
        if owner is not None and owner != s.invocation_id:
            _conflict()

    receipt = _Receipt(hashes=hashes, snapshot=s)
    if index is None:
        records.append(receipt)
        index = len(records) - 1
    else:
        records[index] = receipt
    keep = _retained(records)
    if index not in keep:
        _retired()
    expired = [r.snapshot for i, r in enumerate(records)
               if i not in keep and r.snapshot.resource == s.resource]
    retained_versions = {r.snapshot.version for i, r in enumerate(records)
                         if i in keep and r.snapshot.resource == s.resource}
    watermark = _Watermark(
        resource=s.resource,
        invocation_retired_through=max(
            [watermark.invocation_retired_through]
            + [old.invocation_first_seen for old in expired],
        ),
        version_retired_through=max(
            [watermark.version_retired_through]
            + [old.version_first_seen for old in expired
               if old.version_first_seen is not None and old.version not in retained_versions],
        ),
    )
    if watermark_index is None:
        watermarks.append(watermark)
    else:
        watermarks[watermark_index] = watermark
    return _State(
        watermarks=tuple(watermarks),
        records=tuple(r for i, r in enumerate(records) if i in keep),
    )


class SequenceMonitoringStore:
    '''Trusted host API, never a model-selected collection or trust surface.

    Transactions must serialize writers (SQLite BEGIN IMMEDIATE). Revisions start
    at zero and advance by one, up to MAX_REVISIONS. Exact accepted revisions are
    idempotent only while their invocation remains retained. After eviction there
    is no exact-replay receipt: old ordinals are RETIRED, not acknowledged replays.
    The host must never relabel an old creation with a fresh ordinal. Arbitrary
    opaque IDs are not deduplicated forever without an external durable authority.

    Three known versions plus a separate unknown bucket retain 30 logical calls
    each, total across both harnesses. Retirement high-water marks are per resource
    and never decrease. Late first observations above them may fit the window;
    those at/below them fail closed even if their IDs were never observed. Retained
    calls can still update/replay below a retirement mark raised by another version.
    At most MAX_RESOURCES distinct resources may register in one persistent store;
    registrations/marks are never evicted. Byte bounds apply to retained state.

    Facts accumulate. Terminal outcomes cannot change; loaded/started cannot move
    backwards. Known actual counters and error facts cannot be retracted/rewritten.
    Provider namespace and request IDs MUST come from trusted, validated provider
    receipts, not model/client labels; namespaces must distinguish physical requests
    across provider accounts. This store cannot establish that provenance. Within
    the whole retained store a request has one invocation owner, checked before
    pruning. After its owner expires there is no durable request ownership receipt.

    This is a partial telemetry window, not lifecycle authority. Retention also
    prunes loaded/started calls; a subsequent completion observation is RETIRED.
    Hosts must terminate business execution independently and must not gate it on
    retaining monitoring updates. There is no active-call archive or cancellation.
    All monitoring/database errors escape to the host. Only this telemetry payload
    is replaced; business data is not pruned. Artifacts are opaque references only,
    with no artifact I/O.
    '''

    def __init__(self, database: Any) -> None:
        self.database = database

    def record(self, snapshot: InvocationSnapshot) -> bool:
        s = InvocationSnapshot.model_validate(snapshot, strict=True)
        raw = _dump(s)
        _limit(len(raw.encode('utf-8')), MAX_RECORD_BYTES)
        digest = _hash(raw)
        with self.database.transaction() as connection:
            state = _load(connection.execute(_SELECT).fetchone())
            updated = _advance(state, s, digest)
            if updated is None:
                return False
            payload = _dump(updated)
            _limit(len(payload.encode('utf-8')), MAX_STATE_BYTES)
            connection.execute(
                'INSERT INTO sequence_monitoring_state(singleton, payload_json, payload_hash) '
                'VALUES (1, ?, ?) ON CONFLICT(singleton) DO UPDATE SET '
                'payload_json=excluded.payload_json, payload_hash=excluded.payload_hash',
                (payload, _hash(payload)),
            )
            return True

    def query(self, resource: Resource, *, execution_harness: Harness | None = None) -> MonitoringView:
        query = _Filter(resource=resource, execution_harness=execution_harness)
        state = _load(self.database.read_one(_SELECT))
        return _describe_view(state, query)


def _describe_view(state: _State, query: _Filter) -> MonitoringView:
    snapshots = tuple(sorted(
        (r.snapshot for r in state.records if r.snapshot.resource == query.resource
         and (query.execution_harness is None
              or r.snapshot.execution_harness == query.execution_harness)),
        key=lambda s: s.invocation_first_seen, reverse=True,
    ))
    requests = tuple(u for s in snapshots for u in execution_requests(s))

    def counter(field: str) -> CounterSum:
        known = [getattr(u, field) for u in requests if getattr(u, field) is not None]
        return CounterSum(known_sum=sum(known) if known else None,
                          unknown_count=len(requests) - len(known))

    return MonitoringView(
        resource=query.resource, execution_harness=query.execution_harness, snapshots=snapshots,
        invocation_count=len(snapshots), attempt_count=sum(len(s.attempts) for s in snapshots),
        error_count=sum(len(a.errors) for s in snapshots for a in s.attempts),
        usage=UsageSummary(
            request_count=len(requests),
            invocations_without_requests=sum(not execution_requests(s) and s.request_coverage != 'complete'
                                             for s in snapshots),
            **{field: counter(field) for field in _COUNTERS},
        ),
    )
