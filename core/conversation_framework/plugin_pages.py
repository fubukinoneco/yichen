"""Live, actor-bound handles for declarative pages; no plugin code is run here."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from time import monotonic
from typing import TYPE_CHECKING
from uuid import uuid4

from core.yichen_llm_workbench.v2.plugins.interactive_data import PageDataScope
from core.yichen_llm_workbench.v2.plugins.manifest import PluginPackageError

from .contracts import FrameworkActor, FrameworkError
from .wire import PluginInteractiveClose, PluginInteractiveOpen, PluginInteractiveSession, PluginInteractiveUpdate

if TYPE_CHECKING:
    from .owner import ConversationFramework
    from core.yichen_llm_workbench.v2.plugins.catalog import PluginCatalog, PluginEntry, PluginRegistry
    from core.yichen_llm_workbench.v2.plugins.interactive_page import PluginPageDefinition


_MAX_INSTANCES = 64
_MAX_ACTOR_INSTANCES = 8
_IDLE_TTL = 30 * 60


@dataclass(frozen=True, slots=True)
class _PageInstance:
    actor: FrameworkActor
    scope: PageDataScope
    expires: float
    activation_stamp: str


class InteractivePluginPages:
    """Used only under the existing conversation owner's guard and catalog writer."""

    def __init__(self, owner: ConversationFramework, catalog: PluginCatalog, *,
                 resolve_page: Callable[[FrameworkActor, PluginRegistry, PluginEntry, str],
                                        tuple[str, PluginPageDefinition]],
                 version_stamp: Callable[[PluginRegistry, PluginEntry, str], str]) -> None:
        self._owner = owner
        self._catalog = catalog
        self._resolve_page = resolve_page
        self._version_stamp = version_stamp
        self._instances: dict[str, _PageInstance] = {}

    @staticmethod
    def _scope(actor: FrameworkActor, entry: PluginEntry, page_id: str = "legacy") -> PageDataScope:
        if not entry.has_interactive_page or entry.installation_id is None:
            raise FrameworkError("plugin_interactive_page_unavailable")
        return PageDataScope(workspace_id=actor.workspace_id, subject_id=actor.subject_id,
            plugin_id=entry.plugin_id, version=entry.version, package_digest=entry.package_digest,
            installation_id=entry.installation_id, page_id=page_id)

    def _trim(self, now: float) -> None:
        for key, instance in tuple(self._instances.items()):
            if instance.expires <= now:
                del self._instances[key]

    def dispatch(self, actor: FrameworkActor, state: PluginRegistry,
                 request: PluginInteractiveOpen | PluginInteractiveClose) -> dict:
        if self._owner._actor() != actor:
            raise FrameworkError("plugin_access_denied")
        now = monotonic()
        self._trim(now)
        if type(request) is PluginInteractiveClose:
            instance = self._instances.get(request.instance_id)
            # A permission revision may revoke use without preventing the same
            # authenticated subject from releasing its old presentation.
            if instance is not None and (instance.actor.workspace_id, instance.actor.subject_id) == (
                    actor.workspace_id, actor.subject_id):
                del self._instances[request.instance_id]
            return {"instance_id": request.instance_id, "closed": True}
        if not all(self._owner._feature(actor, feature) for feature in ("plugin.read", "plugin.use")):
            raise FrameworkError("plugin_access_denied")
        if isinstance(request, PluginInteractiveOpen):
            entry = state.entries.get(request.plugin_id)
            if entry is None or not entry.enabled:
                raise FrameworkError("plugin_not_enabled")
            if entry.package_digest != request.expected_digest:
                raise FrameworkError("plugin_revision_conflict")
            page_id, page = self._resolve_page(actor, state, entry, request.page_id)
            scope = self._scope(actor, entry, page_id)
            if (len(self._instances) >= _MAX_INSTANCES or sum(
                    (item.actor.workspace_id, item.actor.subject_id) == (actor.workspace_id, actor.subject_id)
                    for item in self._instances.values()) >= _MAX_ACTOR_INSTANCES):
                raise FrameworkError("plugin_interactive_instance_unavailable")
            result = self._catalog.page_data.read(scope, page)
            instance_id = uuid4().hex
            self._instances[instance_id] = _PageInstance(actor, scope, now + _IDLE_TTL,
                                                        self._version_stamp(state, entry, page_id))
            return {"plugin_id": entry.plugin_id, "package_digest": entry.package_digest, "instance_id": instance_id,
                    **({"page_id": page_id} if page_id != "legacy" else {}),
                    "page": page.model_dump(mode="json"), **result}

        instance = self._instances.get(request.instance_id)
        if instance is None or instance.actor != actor:
            raise FrameworkError("plugin_interactive_instance_unavailable")
        entry = state.entries.get(instance.scope.plugin_id)
        if entry is None or not entry.enabled or self._scope(actor, entry, instance.scope.page_id) != instance.scope:
            raise FrameworkError("plugin_interactive_instance_unavailable")
        # Re-resolve the exact installed page and its live requirements for every
        # update/session operation. The handle is never a permission snapshot.
        page_id, page = self._resolve_page(actor, state, entry, instance.scope.page_id)
        if (page_id != instance.scope.page_id
                or self._version_stamp(state, entry, page_id) != instance.activation_stamp):
            del self._instances[request.instance_id]
            raise FrameworkError("plugin_interactive_instance_unavailable")
        if isinstance(request, PluginInteractiveUpdate):
            try:
                result = self._catalog.page_data.update(instance.scope, page, request.expected_revision, request.change)
            except PluginPackageError as error:
                if error.code == "plugin_result_unknown":
                    del self._instances[request.instance_id]
                raise
        else:
            assert isinstance(request, PluginInteractiveSession)
            if not page.allow_conversation_context:
                raise FrameworkError("plugin_interactive_session_denied")
            try:
                project, session = self._owner._session(actor, request.project_id, request.conversation_id, "read")
            except FrameworkError as error:
                raise FrameworkError("plugin_interactive_session_denied") from error
            selection = state.selections.get(session.conversation_id)
            if selection is None or entry.plugin_id not in selection.plugin_ids:
                raise FrameworkError("plugin_interactive_session_denied")
            result = {"project_id": project.project_id, "conversation_id": session.conversation_id, "title": session.title,
                      "project_title": project.title if self._owner._project_allowed(actor, project, "read") else None}
        self._instances[request.instance_id] = _PageInstance(actor, instance.scope, now + _IDLE_TTL, instance.activation_stamp)
        return {"instance_id": request.instance_id,
                **({"page_id": page_id} if page_id != "legacy" else {}), **result}

    def revoke(self, plugin_id: str) -> None:
        for key, instance in tuple(self._instances.items()):
            if instance.scope.plugin_id == plugin_id:
                del self._instances[key]

    def close(self) -> None:
        self._instances.clear()
