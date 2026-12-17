"""Caller presentation and availability over the original Sequence resources."""
from __future__ import annotations

import json
from pathlib import Path
import re
from threading import RLock

from core.shared.note_skill_contract import NOTE_SKILL_ID
from core.shared.project_bound_skill_wire import bound_skill_package
from core.shared.sequence_tool_groups import (
    BEICHEN_BROWSER_GROUP, BROWSER_PACKAGE_ID, BROWSER_PACKAGE_SHA256, BROWSER_PACKAGE_VERSION,
    WORKBENCH_BROWSER_GROUP, WORKBENCH_ENGINEERING_GROUP,
)
from core.shared.workbench_control_wire import (
    WORKBENCH_CONTROL_GROUP, WORKBENCH_CONTROL_GUIDE_ID, WORKBENCH_HEADLESS_TASK_GROUP, WORKBENCH_SCHEDULE_GROUP,
)

from ..capabilities.packages import visible_packages
from ..capabilities.packages import DATA_CHART_PACKAGE_ID, XINGSHI_KNOWLEDGE_PACKAGE_ID
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..contracts import CapabilityCatalogSnapshot, ProtocolNodeType, ToolExecutionStatus, canonical_json_hash
from .caller_access import CallerAccessFlags, CallerAccessTarget, SequenceCallerAccessStore
from .external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID
from .monitoring import AttemptError, AttemptFact, MonitoringLink
from .monitoring_owner import owned_monitoring_resource


def _ordinary_outcome(status):
    return {ToolExecutionStatus.SUCCEEDED: 'succeeded', ToolExecutionStatus.FAILED: 'failed',
            ToolExecutionStatus.DENIED: 'denied', ToolExecutionStatus.CANCELLED: 'cancelled'}.get(status, 'unknown')


class ToolGroupObservation:
    def __init__(self, access, monitor, repository):
        self._access, self._monitor = access, monitor
        monitor.wire_original_recovery('tool_group', lambda uid: self._recover(repository, uid))

    @staticmethod
    def _recover(repository, uid):
        status = repository.read_saved_execution_status(uid)
        return None if status is None else _ordinary_outcome(status)

    def capture_group(self, registration, context):
        definition = registration.definition
        if (definition.foundational or not definition.enabled or not definition.llm_callable
                or definition.capability_id in {'beichen.sequence.run_protocol', 'beichen.sequence.use_material'}):
            return None
        if definition.capability_id.startswith('user.tools.'):
            # The original MCP, Skill and protocol owner already observes its
            # own physical work. Do not count the compatibility invocation.
            from ..capabilities.tool_package_provider import OwnedToolBindingHandler
            from ..capabilities.tool_package_storage import load_tool_candidate

            handler = registration.handler
            if type(handler) is OwnedToolBindingHandler:
                authored, _, _ = load_tool_candidate(handler.author.store, handler.candidate_id)
                if authored.binding.kind in {ToolBindingKind.MCP, ToolBindingKind.SKILL, ToolBindingKind.PROTOCOL}:
                    return None
        group = self._access.group_id(context.catalog_snapshot, definition)
        if group is None:
            return None
        caller = context.execution_caller_binding()
        parent = caller.protocol_invocation_id
        if parent is None and context.monitoring_parent_invocation_id is not None:
            parent = context.monitoring_parent_invocation_id
        return (owned_monitoring_resource('tool_group', group), self._access.group_version(context.catalog_snapshot, group),
                MonitoringLink(parent_invocation_id=parent, relation='nested') if parent else None)

    def admitted(self, execution_id, group):
        resource, version, _ = group
        self._monitor.observe_resource_admission(resource=resource, version_sha256=version,
            invocation_id=execution_id, execution_harness='beichen', origin_harness='beichen')

    def terminal(self, result, link, elapsed_ms):
        identity, outcome = str(result.execution_id), _ordinary_outcome(result.status)
        code = result.error_code
        errors = ()
        if outcome in {'failed', 'unknown'} and isinstance(code, str) and re.fullmatch(r'[A-Z][A-Z0-9_:-]{0,63}', code):
            errors = (AttemptError(error_id=identity, code=code),)
        self._monitor.observe_resource_terminal(identity, outcome=outcome, link=link,
            attempts=(AttemptFact(attempt_id=identity, outcome=outcome, errors=errors, elapsed_ms=elapsed_ms),),
            artifact_refs=tuple(dict.fromkeys(f'attachment:{item.attachment_id}'
                                for item in result.response_attachments))[:16])

    def gap(self):
        self._monitor._mark_gap()


class SequenceResourcesAccess:
    def __init__(self, state, author, protocol_registry, capability_registry, *, browser_manifest=None):
        self.author, self.protocols, self.capabilities = author, protocol_registry, capability_registry
        self._browser_groups = self._read_browser_groups(browser_manifest)
        self._borrowed_groups = {**self._browser_groups,
            WORKBENCH_SCHEDULE_GROUP: ('工作台定时任务', CallerAccessFlags(beichen=True, workbench=True)),
            WORKBENCH_ENGINEERING_GROUP: ('工作台工程与文件', CallerAccessFlags(beichen=True, workbench=True))}
        self._store = state.create_sequence_caller_access_store(resolve_defaults=self._defaults)
        self._edit_visibility_fence = RLock()

    @staticmethod
    def _read_browser_groups(manifest):
        if manifest is None:
            return {}
        try:
            with Path(manifest).open('rb') as stream:
                raw = stream.read(128 * 1024 + 1)
            if len(raw) > 128 * 1024:
                return {}
            value = json.loads(raw)
            if (value['package_id'], value['package_version'], value['package_digest'], value['owner_module']) != (
                    BROWSER_PACKAGE_ID, BROWSER_PACKAGE_VERSION, BROWSER_PACKAGE_SHA256, 'browser_service'):
                return {}
            members = value['tools']
            if not 1 <= len(members) <= 32 or any(item['host_operation'] != 'llm.workbench.tool_packages.call'
                    or not item['handler_ref'].startswith('browser_service.') for item in members):
                return {}
        except (OSError, KeyError, TypeError, ValueError):
            return {}
        # These are two original adapter namespaces for one program package.
        # Group entries carry no descriptor, invocation grant or transport.
        return {
            BEICHEN_BROWSER_GROUP: ('北辰桌面浏览器', CallerAccessFlags(beichen=True, workbench=False)),
            WORKBENCH_BROWSER_GROUP: ('工作台浏览器', CallerAccessFlags(beichen=False, workbench=True)),
        }

    def external_groups(self, caller):
        return {identifier: title for identifier, (title, _) in self._borrowed_groups.items()
                if self.allows(caller, CallerAccessTarget(kind='tool_group', id=identifier), 'discovery')}

    @staticmethod
    def group_id(catalog, definition):
        identifier = catalog.disclosure_package_id(definition)
        return identifier if identifier is not None and any(
            item.package_id == identifier for item in catalog.disclosure_packages) else None

    @staticmethod
    def _owned_skill_defaults(package_id):
        # Project visibility additionally requires the current, exact project binding.
        bound = bool(bound_skill_package(package_id))
        return CallerAccessFlags(beichen=not bound, workbench=bound)

    def workbench_skill_read_revision(self, package_id, surface, head):
        """Use one verified material read while sampling the live owner and switches."""
        if (surface not in {"use", "discovery"} or not package_id.startswith("user.tools.")
                or head.definition.package_id != package_id or head.definition.binding.kind != ToolBindingKind.SKILL):
            return None
        target = CallerAccessTarget(kind="skill", id=package_id)

        def current_defaults(requested):
            if requested != target or not self.author.registration_still_current(head):
                return None
            return self._owned_skill_defaults(package_id)

        # Same switch database, no cached grants or shared resolver mutation. Each
        # new read (including the final material fence) starts from fresh bytes.
        access = SequenceCallerAccessStore(self._store.database, resolve_defaults=current_defaults)
        inspection = access.inspect(target)
        if inspection.flags is None or not inspection.flags.workbench or not access.allows("workbench", target, surface):
            return None
        return inspection.revision

    def _defaults(self, target):
        try:
            if target.kind == 'tool_group' and target.id in self._borrowed_groups:
                return self._borrowed_groups[target.id][1]
            if target.kind == 'mcp':
                if self.author.read_current_owned_head(target.id, ToolBindingKind.MCP) is not None:
                    return CallerAccessFlags(beichen=True, workbench=True)
                return None
            if target.kind == 'skill' and target.id.startswith('user.tools.'):
                if self.author.read_current_owned_head(target.id, ToolBindingKind.SKILL) is not None:
                    return self._owned_skill_defaults(target.id)
                return None
            if target.kind in {'ability', 'skill'}:
                protocol = self.protocols.get(target.id)
                if protocol.protocol_id == target.id:
                    return CallerAccessFlags(beichen=True, workbench=target.id in {
                        CHART_DESIGN_ID, MEDIA_PLAN_ID, NOTE_SKILL_ID, WORKBENCH_CONTROL_GUIDE_ID})
                return None
            definitions = self.capabilities.directory_inventory()
            directory = self.capabilities.disclosure_directory.inspect(definitions)
            if not any(item['package_id'] == target.id for item in directory['packages']):
                return None
            workbench = target.id == DATA_CHART_PACKAGE_ID
            if target.kind == 'tool_group' and target.id == WORKBENCH_CONTROL_GROUP:
                # Before Workbench supported this group, OFF was the default
                # and an explicit return to OFF could leave only a receipt.
                receipt = self._store.database.read_one(
                    """SELECT json_type(result_json,'$.flags.workbench') AS enabled
                       FROM sequence_caller_access_operations
                       WHERE caller='native_admin' AND json_extract(result_json,'$.target.kind')=?
                         AND json_extract(result_json,'$.target.id')=?
                       ORDER BY json_extract(result_json,'$.revision') DESC, rowid DESC LIMIT 1""",
                    (target.kind, target.id))
                workbench = receipt is None or receipt['enabled'] == 'true'
            return CallerAccessFlags(beichen=True, workbench=workbench)
        except Exception:
            return None

    def inspect(self, target):
        return self._store.inspect(target)

    def visibility_revision(self) -> int:
        return self._store.visibility_revision()

    def project_skill_use_revision(self, package_id):
        """Scope the proof to this Skill's durable switch history, not directory visibility."""
        return self._workbench_use_revision(CallerAccessTarget(kind="skill", id=package_id), default_enabled=False)

    def workbench_conversation_use_revision(self):
        return self._workbench_use_revision(CallerAccessTarget(kind="tool_group", id=WORKBENCH_CONTROL_GROUP),
                                            default_enabled=True, include_native_noops=True)

    def workbench_schedule_use_revision(self):
        return self._workbench_use_revision(CallerAccessTarget(kind="tool_group", id=WORKBENCH_SCHEDULE_GROUP),
                                            default_enabled=True)

    def _workbench_use_revision(self, target, *, default_enabled, include_native_noops=False):
        with self._edit_visibility_fence:
            if not self.allows("workbench", target, "use"):
                return None
            # Another caller's switch on the same resource does not revoke or reissue this admission.
            row = self._store.database.read_one(
                """WITH edits AS (
                       SELECT json_extract(result_json,'$.revision') AS rev,
                              json_extract(result_json,'$.flags.workbench') AS enabled
                       FROM sequence_caller_access_operations
                       WHERE json_extract(result_json,'$.target.kind')=?
                         AND json_extract(result_json,'$.target.id')=?
                         AND CASE WHEN ? THEN caller='native_admin' ELSE json_extract(result_json,'$.changed')=1 END
                   ), transitions AS (
                       SELECT rev, enabled, lag(enabled,1,?) OVER (ORDER BY rev) AS prior FROM edits
                   ) SELECT MAX(rev) AS revision FROM transitions WHERE enabled != prior""",
                (target.kind, target.id, int(include_native_noops), int(default_enabled)))
            return row["revision"] or 0

    def workbench_edit_visibility_fence(self):
        return self._edit_visibility_fence

    def allows(self, caller, target, surface):
        if caller == 'workbench' and target.kind == 'skill' and bound_skill_package(target.id) and surface == 'modify':
            return False  # Complete material changes only through its project owner.
        if caller == 'workbench' and target.kind == 'tool_group':
            if surface == 'modify':
                if self.workbench_group_forbidden(target.id):
                    return False
            elif not self.supports_workbench_group(target.id):
                return False  # A presentation flag cannot make an absent adapter exist.
            if target.id == WORKBENCH_CONTROL_GROUP:
                with self._edit_visibility_fence:
                    return self._store.allows(caller, target, surface)
        return self._store.allows(caller, target, surface)

    def workbench_edit_placement(self, package_id: str) -> int | None:
        directory = self.capabilities.disclosure_directory
        if directory is None:
            return None
        data = directory.inspect(self.capabilities.directory_inventory())
        placements = [item["package_id"] for item in data["tools"] if item["capability_id"] == package_id]
        if len(placements) != 1 or placements[0] is None:
            return None
        parents = {item["package_id"]: item["parent_package_id"] for item in data["packages"]}
        group = placements[0]
        while group is not None:
            if group not in parents or not self.allows("workbench", CallerAccessTarget(kind="tool_group", id=group), "modify"):
                return None
            group = parents[group]
        return data["revision"]

    def passive_protocol_workbench_alias(self, target):
        if target.kind not in {"skill", "ability"} or target.id.startswith(("beichen.", "user.tools.")):
            return None
        try:
            protocol = self.protocols.get(target.id)
            revision = protocol.metadata.get("standard_registration_revision")
            if (protocol.protocol_id == target.id and type(revision) is int and revision > 0
                    and all(node.node_type in {ProtocolNodeType.CONDITION, ProtocolNodeType.OUTPUT} for node in protocol.nodes)):
                return CallerAccessTarget(kind="ability" if target.kind == "skill" else "skill", id=target.id)
        except (AttributeError, RuntimeError, ValueError):
            pass
        return None

    @staticmethod
    def supports_workbench_group(identifier):
        return identifier in {DATA_CHART_PACKAGE_ID, WORKBENCH_BROWSER_GROUP, WORKBENCH_ENGINEERING_GROUP,
                              WORKBENCH_SCHEDULE_GROUP, WORKBENCH_CONTROL_GROUP}

    @staticmethod
    def workbench_group_forbidden(identifier):
        return (identifier in {BEICHEN_BROWSER_GROUP, WORKBENCH_HEADLESS_TASK_GROUP,
                               XINGSHI_KNOWLEDGE_PACKAGE_ID, 'beichen.behavior.system'}
                or identifier.startswith(('beichen.behavior.automation', 'beichen.behavior.system.',
                                          'beichen.behavior.current_work.')))

    def set_flags(self, **operation):
        from ..errors import HubRuntimeError
        from .caller_access import DENIED

        target, flags = operation['target'], operation['flags']
        if isinstance(target, dict):
            target = CallerAccessTarget.model_validate(target)
        if isinstance(flags, dict):
            flags = CallerAccessFlags.model_validate(flags)
        if target.kind == 'tool_group' and flags.workbench and self.workbench_group_forbidden(target.id):
            raise HubRuntimeError(DENIED, 'Workbench cannot borrow this Beichen-only tool group.')
        with self._edit_visibility_fence:
            alias = self.passive_protocol_workbench_alias(target) if operation.get('changed_field') is not None else None
            return self._store.set_flags(**operation, protocol_alias=alias)

    def prompt_monitoring_inventory(self, catalog, protocol_catalog, *, limit=8):
        """Use only the exact current turn's original default-visible definitions."""
        rows = {}

        def add(kind, identifier, title, factory=owned_monitoring_resource):
            if len(rows) >= limit:
                return
            target = CallerAccessTarget(kind=kind, id=identifier)
            if self.allows('beichen', target, 'default_injection'):
                resource = factory(kind, identifier)
                rows[resource] = title

        for identifier, title in self.external_groups('beichen').items():
            add('tool_group', identifier, title)
        for definition in catalog.disclosure_capabilities:
            if (not definition.enabled or not definition.llm_callable
                    or not definition.capability_id.startswith('user.tools.')):
                continue
            for kind in (ToolBindingKind.SKILL, ToolBindingKind.MCP):
                head = self.author.read_current_owned_head(definition.capability_id, kind)
                if head is not None:
                    add(kind.value, definition.capability_id, head.definition.display_name)
                    break
        from .monitoring_owner import protocol_monitoring_resource

        for item in protocol_catalog.protocols if protocol_catalog is not None else ():
            if self.allows('beichen', CallerAccessTarget(kind='ability', id=item.protocol_id), 'default_injection'):
                add('skill', item.protocol_id, item.protocol_name, lambda _, identifier: protocol_monitoring_resource(identifier))
        groups = {self.group_id(catalog, item) for item in catalog.disclosure_capabilities}
        for item in catalog.disclosure_packages:
            if item.package_id in groups:
                add('tool_group', item.package_id, item.display_name)
        return tuple(rows.items())

    def default_tools(self, catalog, *, contextual_capability_ids=frozenset()):
        """Filter the initial navigation only; exact discovery/use still checks M4."""
        hidden = {}
        retained = []
        chain = {item.package_id: item.parent_package_id for item in catalog.disclosure_packages}
        for definition in catalog.capabilities:
            if definition.foundational:
                retained.append(definition)
                continue
            if bound_skill_package(definition.capability_id):
                # The generic tool directory does not place contextual roles.
                # Only this run's independently checked project scope can list them.
                try:
                    if definition.capability_id in contextual_capability_ids and self.allows(
                            'beichen', CallerAccessTarget(kind='skill', id=definition.capability_id), 'discovery'):
                        retained.append(definition)
                except (OSError, RuntimeError, ValueError):
                    pass
                continue
            group = self.group_id(catalog, definition)
            try:
                groups = []
                while group is not None:
                    if group not in hidden:
                        hidden[group] = not self.allows('beichen', CallerAccessTarget(kind='tool_group', id=group), 'default_injection')
                    groups.append(group)
                    group = chain.get(group)
                if any(hidden[item] for item in groups):
                    continue
                if definition.capability_id.startswith('user.tools.'):
                    kind = next((kind for kind in (ToolBindingKind.MCP, ToolBindingKind.SKILL)
                                 if self.author.read_current_owned_head(definition.capability_id, kind) is not None), None)
                    if kind is not None and not self.allows('beichen', CallerAccessTarget(
                            kind=kind.value, id=definition.capability_id), 'default_injection'):
                        continue
                retained.append(definition)
            except Exception:
                continue  # No unknown catalogue entry becomes a default prompt item.
        if retained == catalog.capabilities:
            return catalog
        kept_ids = {item.capability_id for item in retained}
        return CapabilityCatalogSnapshot.create(generation=catalog.generation, work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode, capabilities=retained,
            packages=visible_packages(retained, catalog.packages),
            disclosure_directory=catalog.disclosure_directory,
            provider_capability_ids=[item for item in catalog.provider_capability_ids if item in kept_ids])

    def default_protocols(self, catalog):
        if catalog is None:
            return None
        allowed = []
        for item in catalog.protocols:
            try:
                if all(self.allows('beichen', CallerAccessTarget(kind=kind, id=item.protocol_id), 'default_injection')
                       for kind in ('skill', 'ability')):
                    allowed.append(item)
            except Exception:
                continue
        if allowed == catalog.protocols:
            return catalog
        from ..contracts import AbilityProtocolCatalogSnapshot

        group_ids = {item.group_id for item in allowed if item.group_id is not None}
        return AbilityProtocolCatalogSnapshot.create(generation=catalog.generation, protocols=allowed,
            groups=[item for item in catalog.groups if item.group_id in group_ids])

    def group_version(self, catalog, group):
        # Full trusted group membership supplies the version, not a digest of
        # whichever members are currently visible to one caller.
        if self.capabilities.generation != catalog.generation:
            return None
        registered = self.capabilities.directory_inventory()
        directory = self.capabilities.disclosure_directory.inspect(registered)
        identities = {item['capability_id'] for item in directory['tools'] if item['package_id'] == group}
        actual = sorted((item.capability_id, item.definition_hash) for item in registered if item.capability_id in identities)
        members = {(item.capability_id, item.definition_hash) for item in catalog.disclosure_capabilities
                   if self.group_id(catalog, item) == group}
        return (canonical_json_hash([list(item) for item in actual])
                if self.capabilities.generation == catalog.generation and members and members <= set(actual) else None)
