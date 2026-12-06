"""Authenticated native schedule CONTROL; never a grant for later execution.

ScheduleOwner is deliberately not an authorization boundary. This adapter uses
only the current native request actor and the ordinary conversation/model checks.
It neither creates conversations nor selects, enables, or executes a model.
"""

from __future__ import annotations

from threading import RLock
from time import time_ns
from typing import TYPE_CHECKING

from pydantic import Field

from .contracts import FrameworkActor, FrameworkError
from .schedule_contracts import (
    UNRESOLVED_OUTCOMES, ObjectId, OwnerKey, Revision, ScheduleDefinition, operation_key,
)
from .schedule_dispatch import project_schedule_occurrence
from .schedule_owner import ScheduleOwner, latest_occurrences
from .schedule_models import (
    BeichenScheduleSource, ExistingConversationTarget, ModelScheduleDefinition, WorkbenchScheduleSource,
)
from .schedule_store import ScheduleStateStore
from .storage import digest
from .wire import StrictModel

if TYPE_CHECKING:
    from .native_host import NativeConversationHost


SCHEDULE_LIST = 'conversation.framework.schedule.list'
SCHEDULE_GET = 'conversation.framework.schedule.get'
SCHEDULE_CREATE = 'conversation.framework.schedule.create'
SCHEDULE_UPDATE = 'conversation.framework.schedule.update'
SCHEDULE_SET_ENABLED = 'conversation.framework.schedule.set_enabled'
SCHEDULE_REMOVE = 'conversation.framework.schedule.remove'


class ListSchedules(StrictModel):
    pass


class GetSchedule(StrictModel):
    schedule_id: ObjectId


class _Mutation(StrictModel):
    # The owner's operation_key is the single operation-id validator. Do not
    # introduce a second, subtly different receipt namespace here.
    operation_id: str


class CreateSchedule(_Mutation):
    definition: ScheduleDefinition


class UpdateSchedule(_Mutation):
    schedule_id: ObjectId
    expected_revision: Revision
    definition: ScheduleDefinition


class SetScheduleEnabled(_Mutation):
    schedule_id: ObjectId
    expected_revision: Revision
    enabled: bool


class RemoveSchedule(_Mutation):
    schedule_id: ObjectId
    expected_revision: Revision


_REQUESTS: dict[str, type[StrictModel]] = {
    SCHEDULE_LIST: ListSchedules,
    SCHEDULE_GET: GetSchedule,
    SCHEDULE_CREATE: CreateSchedule,
    SCHEDULE_UPDATE: UpdateSchedule,
    SCHEDULE_SET_ENABLED: SetScheduleEnabled,
    SCHEDULE_REMOVE: RemoveSchedule,
}
SCHEDULE_OPERATIONS = frozenset(_REQUESTS)
SCHEDULE_READ_ONLY_OPERATIONS = frozenset({SCHEDULE_LIST, SCHEDULE_GET})
MODEL_SCHEDULE_DENIALS = frozenset('conversation.framework.' + reason for reason in (
    'schedule_request_invalid', 'schedule_source_denied', 'schedule_not_found', 'schedule_model_denied',
    'schedule_operation_conflict', 'schedule_revision_conflict', 'schedule_capacity', 'schedule_clock_regressed',
    'schedule_time_not_future', 'project_denied', 'session_denied', 'actor_denied',
))


class TimerPage(StrictModel):
    after: ObjectId | None = None
    limit: int = Field(default=8, ge=1, le=16)


class TimerCreate(StrictModel):
    definition: ModelScheduleDefinition


class TimerRemove(GetSchedule):
    expected_revision: Revision


class TimerUpdate(TimerRemove, TimerCreate):
    pass


class TimerEnabled(TimerRemove):
    enabled: bool


class TimerReceipt(StrictModel):
    operation_id: ObjectId


TIMER_MODELS = {
    'schedule_list': TimerPage, 'schedule_get': GetSchedule, 'schedule_create': TimerCreate,
    'schedule_update': TimerUpdate, 'schedule_set_enabled': TimerEnabled,
    'schedule_remove': TimerRemove, 'schedule_receipt': TimerReceipt,
}


class ScheduleControl:
    """Composition owned by one NativeConversationHost, not by a UI actor.

    Construction performs no filesystem access. The schedule writer is acquired
    only inside an authenticated live call, after the framework root exists.
    """

    def __init__(self, host: NativeConversationHost) -> None:
        self._host = host
        # The dispatcher takes this only at create/start, never around model
        # execution. A committed edit and the next admission cannot pass one another.
        self._edit_gate = RLock()
        self._store: ScheduleStateStore | None = None
        self._owner: ScheduleOwner | None = None
        self._closed = False

    def dispatch(self, operation: str, payload: object) -> dict:
        host = self._host
        with self._edit_gate, host._guard:
            if self._closed:
                raise FrameworkError('source_unavailable')
            host._open()
            actor = host._actor()
            try:
                model = _REQUESTS.get(operation)
                if model is None or type(payload) is not dict:
                    raise FrameworkError('schedule_request_invalid') from None
                request = model.model_validate(payload)
                owner_key = OwnerKey(
                    subject_id=actor.subject_id,
                    workspace_id=actor.workspace_id,
                )
                receipt_key = (
                    operation_key(owner_key, request.operation_id)
                    if isinstance(request, _Mutation) else None
                )

                # Supplied definitions always undergo current preflight, even
                # for disabled definitions and exact operation replays.
                if isinstance(request, (CreateSchedule, UpdateSchedule)):
                    self._preflight(actor, request.definition)
                self._assert_current(actor)
                owner = self._get_owner()

                if isinstance(request, ListSchedules):
                    stored = self._store.snapshot()
                    latest = latest_occurrences(stored)
                    response = {'schedules': [
                        self._native_row(record, latest.get(schedule_id))
                        for schedule_id, record in sorted(stored.schedules.items()) if record.owner == owner_key
                    ]}
                    if host._schedule_dispatch.storage_blocked(actor):
                        response["warning_code"] = "conversation.framework.schedule_capacity"
                elif isinstance(request, GetSchedule):
                    stored = self._store.snapshot()
                    record = owner._find(stored, owner_key, request.schedule_id)
                    response = {'schedule': self._native_row(record, latest_occurrences(stored).get(request.schedule_id))}
                else:
                    if isinstance(request, CreateSchedule):
                        result = owner.create(
                            owner_key, request.operation_id, request.definition,
                        )
                    elif isinstance(request, UpdateSchedule):
                        if receipt_key not in self._store.snapshot().operations:
                            previous = owner.inspect(owner_key, request.schedule_id)
                            if previous.source is not None:
                                self._source_scope(actor, previous.source, request.definition)
                        result = owner.update(
                            owner_key, request.operation_id, request.schedule_id,
                            request.expected_revision, request.definition,
                        )
                    elif isinstance(request, SetScheduleEnabled):
                        if request.enabled:
                            assert self._store is not None
                            # A recorded operation cannot produce another effect.
                            # Let Owner validate its exact fingerprint and return
                            # the original receipt, including after row removal.
                            # Do not reconstruct receipts or duplicate its digest.
                            if receipt_key not in self._store.snapshot().operations:
                                record = owner.inspect(owner_key, request.schedule_id)
                                self._preflight(actor, record.definition)
                                if record.source is not None:
                                    self._source_scope(actor, record.source, record.definition)
                                self._assert_current(actor)
                        result = owner.set_enabled(
                            owner_key, request.operation_id, request.schedule_id,
                            request.expected_revision, request.enabled,
                        )
                    elif isinstance(request, RemoveSchedule):
                        # Pausing and removing owned metadata must not require a
                        # grant to a target/model which may no longer exist.
                        result = owner.remove(
                            owner_key, request.operation_id, request.schedule_id,
                            request.expected_revision,
                        )
                    else:
                        raise FrameworkError('schedule_request_invalid')
                    response = {'result': result.model_dump(mode='json')}

                self._assert_current(actor)
                return response
            except FrameworkError:
                raise
            except (TypeError, ValueError, RecursionError):
                # Neither Pydantic locations/inputs nor arbitrary path-like
                # arguments are part of the native error projection.
                raise FrameworkError('schedule_request_invalid') from None

    @staticmethod
    def _state(record, latest):
        if not record.definition.enabled:
            return 'paused'
        if record.next_due_unix_ms is None:
            return 'no_next_run'
        if latest is not None and latest.outcome in UNRESOLVED_OUTCOMES:
            return 'waiting_for_occurrence'
        return 'scheduled'

    @classmethod
    def _native_row(cls, record, latest):
        return {**record.model_dump(mode='json', exclude={'source'}), 'state': cls._state(record, latest),
                'latest_occurrence': None if latest is None else project_schedule_occurrence(latest)}

    @classmethod
    def _summary(cls, record, latest):
        definition = record.definition
        return {'schedule_id': record.schedule_id, 'revision': record.revision,
                'title': definition.title, 'target': definition.target.model_dump(mode='json'),
                'enabled': definition.enabled, 'next_due_unix_ms': record.next_due_unix_ms,
                'state': cls._state(record, latest)}

    def _source_scope(self, actor, source, definition):
        host, target = self._host, definition.target
        if isinstance(source, BeichenScheduleSource):
            if target.kind != 'existing_conversation':
                raise FrameworkError('schedule_source_denied')
            _, session = host._session(actor, target.project_id, target.conversation_id, 'send')
            if session.owner_id != actor.subject_id or not {'read', 'send'} <= set(
                    session.grants.get('beichen-control:' + source.delegation, ())):
                raise FrameworkError('schedule_source_denied')
            return session
        project, session = host._session(actor, source.project_id, source.conversation_id, 'send')
        if session.owner_epoch != source.owner_epoch:
            raise FrameworkError('schedule_source_denied')
        if target.kind == 'existing_conversation':
            if (target.project_id, target.conversation_id) != (project.project_id, session.conversation_id):
                raise FrameworkError('schedule_source_denied')
        elif not (target.project_id is None and project.logical or target.project_id == project.project_id and not project.logical):
            raise FrameworkError('schedule_source_denied')
        return session

    def model_control(self, action, arguments, *, actor, fresh, operation_id,
                      delegation=None, binding=None, on_admitted=None):
        """Execute a model-facing projection without another writer or scheduler."""
        host = self._host
        request = TIMER_MODELS[action].model_validate(arguments)
        key = OwnerKey(subject_id=actor.subject_id, workspace_id=actor.workspace_id)
        with self._edit_gate, host._guard:
            host._open()
            if not fresh():
                raise FrameworkError('schedule_source_denied')
            source = (BeichenScheduleSource(delegation=delegation.removeprefix('beichen-control:')) if delegation
                      else WorkbenchScheduleSource(project_id=binding.project_id, conversation_id=binding.conversation_id,
                                                   owner_epoch=binding.owner_epoch))
            owner = self._get_owner()

            def receipt_key(value):
                return digest(['schedule.model.v1', source.model_dump(mode='json'), value])

            def visible(record):
                if record.source != source:
                    return False
                try:
                    self._source_scope(actor, source, record.definition)
                    return True
                except FrameworkError:
                    return False

            def visible_occurrence(item):
                if item is None or not visible(item.schedule):
                    return None
                view = project_schedule_occurrence(item)
                if item.schedule.definition.target.kind == 'new_conversation':
                    receipt = view['receipt']
                    if 'project_id' in receipt and 'conversation_id' in receipt:
                        try:
                            host._session(actor, receipt['project_id'], receipt['conversation_id'], 'read')
                        except FrameworkError:
                            return None
                return view

            if isinstance(request, TimerReceipt):
                if on_admitted is not None:
                    on_admitted()
                stored = self._store.snapshot().operations.get(operation_key(key, receipt_key(request.operation_id)))
                if stored is None:
                    return {'receipt': None}
                if not stored.result.removed and not visible(owner.inspect(key, stored.result.schedule_id)):
                    raise FrameworkError('schedule_not_found')
                return {'receipt': stored.result.model_dump(mode='json')}
            if isinstance(request, TimerPage):
                if on_admitted is not None:
                    on_admitted()
                stored = self._store.snapshot()
                latest = latest_occurrences(stored)
                rows = [record for uid, record in sorted(stored.schedules.items())
                        if uid > (request.after or '') and record.owner == key and visible(record)]
                page = rows[:request.limit]
                result = {'schedules': [self._summary(row, latest.get(row.schedule_id)) for row in page],
                          'next_after': page[-1].schedule_id if len(rows) > len(page) else None}
                if isinstance(source, WorkbenchScheduleSource):
                    result['current_target'] = ExistingConversationTarget(kind='existing_conversation',
                        project_id=source.project_id, conversation_id=source.conversation_id).model_dump(mode='json')
                    result['now_unix_ms'] = time_ns() // 1_000_000
                return result
            if type(request) is GetSchedule:
                stored = self._store.snapshot()
                record = owner._find(stored, key, request.schedule_id)
                if not visible(record):
                    raise FrameworkError('schedule_not_found')
                if on_admitted is not None:
                    on_admitted()
                latest = latest_occurrences(stored).get(record.schedule_id)
                return {'schedule': {**self._summary(record, latest),
                    'definition': record.definition.model_dump(mode='json'), 'latest_occurrence': visible_occurrence(latest)}}
            if not isinstance(request, TimerCreate) or isinstance(request, TimerUpdate):
                record = owner.inspect(key, request.schedule_id)
                if not visible(record):
                    raise FrameworkError('schedule_not_found')
            if isinstance(request, TimerCreate):
                self._preflight(actor, request.definition)
                self._source_scope(actor, source, request.definition)
            if isinstance(request, TimerEnabled) and request.enabled:
                self._preflight(actor, record.definition)
            if not fresh():
                raise FrameworkError('schedule_source_denied')
            mutation = receipt_key(operation_id)
            if on_admitted is not None:
                on_admitted()
            if isinstance(request, TimerUpdate):
                result = owner.update(key, mutation, request.schedule_id, request.expected_revision, request.definition)
            elif isinstance(request, TimerCreate):
                result = owner.create(key, mutation, request.definition, source=source)
            elif isinstance(request, TimerEnabled):
                result = owner.set_enabled(key, mutation, request.schedule_id, request.expected_revision, request.enabled,
                                           model_request=True)
            else:
                result = owner.remove(key, mutation, request.schedule_id, request.expected_revision)
            return {'operation_id': operation_id, 'result': result.model_dump(mode='json')}

    def _assert_current(self, actor: FrameworkActor) -> None:
        if self._closed:
            raise FrameworkError('source_unavailable')
        self._host._open()
        if self._host._request_actor() is not actor:
            raise FrameworkError('actor_denied')

    def _preflight(self, actor: FrameworkActor, definition: ScheduleDefinition | ModelScheduleDefinition) -> None:
        host = self._host
        target = definition.target
        if target.kind == 'existing_conversation':
            host._session(actor, target.project_id, target.conversation_id, 'send')
        else:
            if (not host._feature(actor, 'session.create')
                    or not host._feature(actor, 'session.read')):
                raise FrameworkError('session_denied')
            if target.project_id is not None:
                project = host._project(actor, target.project_id, 'create_session')
                if project.logical:
                    raise FrameworkError('project_denied')
        if (definition.model_option_ref is not None
                and definition.model_option_ref not in host._visible_refs(actor)):
            raise FrameworkError('schedule_model_denied')

    def _get_owner(self) -> ScheduleOwner:
        # Called under the framework guard after host._open/current actor.
        if self._owner is None:
            store = ScheduleStateStore(self._host.root)
            try:
                owner = ScheduleOwner(store, now_ms=lambda: time_ns() // 1_000_000)
            except BaseException:
                store.close()
                raise
            self._store = store
            self._owner = owner
        return self._owner

    def close(self) -> None:
        # Close after revoking the actor, without waiting for a dispatch lane
        # or holding the native lock while acquiring the framework guard.
        with self._host._guard:
            if self._closed:
                return
            self._closed = True
            store, self._store = self._store, None
            self._owner = None
            if store is not None:
                store.close()
