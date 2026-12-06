"""Three-category observation of the existing, caller-filtered four-view sources.

Host contract
-------------
* Every call requires an actual FourViewVisibility. There is no owner/admin
  fallback. Its dependency-disclosure obligations remain unchanged.
* tool_group_membership is the authoritative directory-inventory mapping from
  capability_id to group_id (explicit None for an ungrouped capability),
  coherent with the supplied capability snapshot.
  Only disclosed capability IDs are looked up. Missing or invalid membership
  rejects the snapshot; identifiers, disclosure paths and names are not parsed.
* protocol_identity receives the original visible AbilityProtocolSummary and
  must return its original protocol ID/version with origin='protocol'. It is
  required when protocols are visible. This adapter deliberately does not
  guess an additional protocol-summary schema. The complete original JSON
  summary, including hashes and execution references, is copied unchanged.
* caller_access is an optional observation for original MaterialExecutionRefs,
  not an authorization/effect grant. Tools and protocols have unknown execution
  observations; their executability is not inferred from disclosure or pins.

Rows have identity, capability_ids, group_ids, source and execution fields.
source is the original serialized capability/protocol, or the original
four-view owned/instruction row. Material identity uses package_id and the
original binding version, not a manifest address or display name. Interface
identity uses the original card ref/version. Origins are never equated across
protocol/material/interface. The shared source collector alone performs its
accepted-owned-binding-ref/version versus interface-card suppression.

Tools contains unique visible capability IDs not already represented by a
visible owned MCP/Skill row. Thus summary.counts.tools counts ordinary tool
rows, while summary.tool_members.total counts ALL unique disclosed capability
IDs. Its ordinary/mcp/skill_material partition counts accepted capability
members, not additional resources. MCP classification uses accepted owned
registrations, never a directory group name. Groups count distinct authoritative
group IDs containing disclosed capabilities. Groups are not added to
resource_count. Counts include represented disabled/historical heads and
instruction cards; registered_materials separately counts current owned heads.
All counts are scoped to the visible projection, not an unavailable inventory.

Inventory health has an important upstream limitation: _visible_sources
intentionally redacts/swallow-loads registration observation failures. Absence
of rows therefore cannot certify a healthy empty inventory. By default,
registered_inventory_status is 'not_observed', tools/MCP completeness is unknown
and Skills completeness is partial. A host may assert 'available' ONLY for a
coherent, complete source read whose status is itself caller-disclosable. An
explicit 'unavailable' withholds tools/owned rows, retains independently visible
protocols/instructions and reports a null group count. This is host metadata,
not automatic global-health disclosure. No cross-store transaction is invented.

skill_graphs is optional host-provided JSON metadata keyed by exact identity.
Only visible protocol/material Skills consume it. It is copied, not synthesized,
converted into a model prompt, or used for admission/execution. Instruction-only
cards cannot acquire an execution graph through this adapter.

One complete merged, filtered, deduplicated snapshot supplies counts, hash and
pages. The hash covers only the visible envelope, including observations and
provided visible metadata. Catalog generations/global hashes and hidden map
entries are excluded. Page parameters are excluded; changed expected hashes
raise resource_projection_snapshot_changed before any page is returned.
"""
from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from math import isfinite
from typing import Any, Literal

from ..capabilities.provider import ToolExecutionContext
from ..capabilities.tool_package_contracts import MaterialExecutionRef
from ..contracts import (
    AbilityProtocolCatalogSnapshot, CapabilityCatalogSnapshot,
    ProtocolInterfaceCatalogSnapshot, canonical_json_hash,
)
from ..contracts.sequence_protocol import AbilityProtocolSummary
from .four_view_projection import (
    FourViewCallerAccess, FourViewVisibility, SequenceFourViewProjection,
    _OBSERVATION_ERRORS,
)


_CATEGORIES = ('tools', 'mcp', 'skills')
_EXECUTION_FIELDS = ('caller_authorized', 'execution_adapter_available', 'executable')
_MISSING = object()


class ResourceProjectionSnapshotConflict(ValueError):
    """A cursor no longer names the caller's visible resource snapshot."""


@dataclass(frozen=True, slots=True)
class ResourceIdentity:
    """Host/source identity, never a display-name or cross-origin equivalence key."""

    origin: Literal['capability', 'protocol', 'material', 'interface']
    ref_id: str
    version: str | int | None = None

    def __post_init__(self) -> None:
        if (type(self.origin) is not str
                or self.origin not in ('capability', 'protocol', 'material', 'interface')):
            raise ValueError('invalid_resource_origin')
        if (not isinstance(self.ref_id, str) or not self.ref_id
                or self.ref_id != self.ref_id.strip()):
            raise ValueError('invalid_resource_identity')
        # Do not stringify versions or normalize an original empty/unknown value.
        if self.version is not None and type(self.version) not in (str, int):
            raise ValueError('invalid_resource_version')

    def to_dict(self) -> dict[str, Any]:
        return {'origin': self.origin, 'ref_id': self.ref_id, 'version': self.version}


def _json_value(value: Any) -> Any:
    """Detach JSON without retaining schema/graph dictionaries owned by sources."""
    if value is None or type(value) in (str, int, bool):
        return value
    if type(value) is float and isfinite(value):
        return value
    if isinstance(value, list):
        return [_json_value(item) for item in value]
    if isinstance(value, dict):
        if not all(isinstance(key, str) for key in value):
            raise ValueError
        return {key: _json_value(item) for key, item in value.items()}
    raise ValueError


def _object(value: Any) -> dict[str, Any]:
    try:
        if not isinstance(value, dict):
            raise ValueError
        return _json_value(value)
    except (ValueError, TypeError, RuntimeError, OverflowError):
        raise ValueError('resource_projection_requires_json_objects') from None


def _dump(item: Any) -> dict[str, Any]:
    try:
        return _object(item.model_dump(mode='json'))
    except _OBSERVATION_ERRORS:
        raise ValueError('resource_source_observation_unavailable') from None


def _row(identity: ResourceIdentity, source: dict[str, Any], *,
         capability_ids: tuple[str, ...], membership: Mapping[str, str | None]) -> dict[str, Any]:
    source = _object(source)
    ids = sorted(set(capability_ids))
    execution = (
        {name: source[name] for name in _EXECUTION_FIELDS}
        if identity.origin in ('material', 'interface')
        else {name: None for name in _EXECUTION_FIELDS}
    )
    return {
        'identity': identity.to_dict(),
        'capability_ids': ids,
        'group_ids': sorted({group for item in ids if (group := membership[item]) is not None}),
        'source': source,
        'execution': execution,
    }


def _attach_skill_graph(identity: ResourceIdentity, row: dict[str, Any],
                        graphs: Mapping[ResourceIdentity, Mapping[str, Any]] | None) -> None:
    if graphs is None:
        return
    try:
        graph = graphs.get(identity, _MISSING)
    except _OBSERVATION_ERRORS:
        raise ValueError('resource_skill_graph_unavailable') from None
    if graph is _MISSING:
        return
    if identity.origin == 'interface':
        raise ValueError('instruction_material_has_no_execution_graph')
    try:
        if not isinstance(graph, Mapping):
            raise ValueError
        row['metadata'] = {'skill_graph': _object(dict(graph))}
    except _OBSERVATION_ERRORS:
        raise ValueError('resource_skill_graph_unavailable') from None


def _add(rows: dict[ResourceIdentity, dict[str, Any]], identity: ResourceIdentity,
         row: dict[str, Any]) -> None:
    if identity in rows:
        if canonical_json_hash(rows[identity]) != canonical_json_hash(row):
            # Never select an arbitrary winner for conflicting accepted identities.
            raise ValueError('resource_identity_conflict')
        return
    rows[identity] = row


def _order(identity: ResourceIdentity) -> tuple[str, str, str]:
    version = identity.version
    version_key = '' if version is None else (
        'int:' + str(version) if type(version) is int else 'str:' + version
    )
    return identity.origin, identity.ref_id, version_key


class SequenceResourceProjection:
    """Passive resource observation; does not register, authorize or dispatch."""

    def __init__(self, author: Any) -> None:
        self._four_view = SequenceFourViewProjection(author)

    def snapshot(
        self,
        *,
        capability_catalog: CapabilityCatalogSnapshot,
        protocol_catalog: AbilityProtocolCatalogSnapshot,
        interface_catalog: ProtocolInterfaceCatalogSnapshot,
        trusted_visibility: FourViewVisibility,
        tool_group_membership: Mapping[str, str | None],
        protocol_identity: Callable[[AbilityProtocolSummary], ResourceIdentity] | None = None,
        context: ToolExecutionContext | None = None,
        caller_access: Callable[[MaterialExecutionRef], FourViewCallerAccess] | None = None,
        skill_graphs: Mapping[ResourceIdentity, Mapping[str, Any]] | None = None,
        registered_inventory_status: Literal[
            'not_observed', 'available', 'unavailable'
        ] = 'not_observed',
        view: Literal['tools', 'mcp', 'skills'] | None = None,
        offset: int = 0,
        limit: int = 100,
        expected_snapshot_hash: str | None = None,
        external_tool_groups: dict[str, str] | None = None,
        exact_skill: ResourceIdentity | None = None,
    ) -> dict[str, Any]:
        if not isinstance(trusted_visibility, FourViewVisibility):
            raise TypeError('resource_projection_requires_host_visibility')
        if not isinstance(tool_group_membership, Mapping):
            raise TypeError('resource_tool_group_membership_requires_a_host_mapping')
        if caller_access is not None and not callable(caller_access):
            raise TypeError('caller_access_must_be_callable')
        if protocol_identity is not None and not callable(protocol_identity):
            raise TypeError('protocol_identity_must_be_callable')
        if skill_graphs is not None and not isinstance(skill_graphs, Mapping):
            raise TypeError('skill_graphs_must_be_a_host_mapping')
        if (type(registered_inventory_status) is not str
                or registered_inventory_status not in ('not_observed', 'available', 'unavailable')):
            raise ValueError('resource_registered_inventory_status_invalid')
        if (view not in (None, *_CATEGORIES)
                or type(offset) is not int or offset < 0
                or type(limit) is not int or not 1 <= limit <= 100):
            raise ValueError('resource_queries_require_a_known_view_and_valid_page')
        if expected_snapshot_hash is not None and not isinstance(expected_snapshot_hash, str):
            raise TypeError('expected_snapshot_hash_must_be_text')
        if exact_skill is not None and (not isinstance(exact_skill, ResourceIdentity)
                or exact_skill.origin == 'capability' or view not in (None, 'skills') or offset != 0):
            raise ValueError('resource_queries_require_an_exact_skill_selection')
        if context is not None and (
            context.catalog_snapshot.generation != capability_catalog.generation
            or context.catalog_snapshot.catalog_hash != capability_catalog.catalog_hash
        ):
            raise ValueError('resource_context_must_match_capability_snapshot')

        visibility = trusted_visibility
        if registered_inventory_status == 'unavailable':
            # Prevent unavailable heads from suppressing independently visible
            # instruction cards in the original collector's owned-ref dedup.
            visibility = FourViewVisibility(
                capability_definition=visibility.capability_definition,
                ability_protocol=visibility.ability_protocol,
                owned_definition=lambda _: False,
                instruction_card=visibility.instruction_card,
            )
        sources = self._four_view._visible_sources(
            capability_catalog=capability_catalog, protocol_catalog=protocol_catalog,
            interface_catalog=interface_catalog, trusted_visibility=visibility,
        )
        if registered_inventory_status == 'unavailable':
            sources['tools'] = []
            sources['mcp'] = []
            sources['skills'] = [item for item in sources['skills'] if not isinstance(item, tuple)]

        tools: dict[str, tuple[Any, dict[str, Any]]] = {}
        for item in sources['tools']:
            payload = _dump(item)
            previous = tools.get(item.capability_id)
            if previous is not None and canonical_json_hash(previous[1]) != canonical_json_hash(payload):
                raise ValueError('resource_capability_identity_conflict')
            tools[item.capability_id] = (item, payload)
        # Exactly the original caller-filtered catalog, never hidden flags or
        # synthetic package-id aliases, is passed to the original owned row.
        catalog_by_id = {key: item[0] for key, item in tools.items()}
        membership: dict[str, str | None] = {}
        for capability_id in sorted(tools):
            try:
                group_id = tool_group_membership[capability_id]
            except _OBSERVATION_ERRORS:
                raise ValueError('resource_tool_group_membership_unavailable') from None
            if group_id is not None and (not isinstance(group_id, str) or not group_id
                                         or group_id != group_id.strip()):
                raise ValueError('resource_tool_group_membership_unavailable')
            membership[capability_id] = group_id

        owners: dict[str, tuple[str, ResourceIdentity]] = {}
        owned_items = []
        for category in ('mcp', 'skills'):
            for item in sources[category]:
                if not isinstance(item, tuple):
                    continue
                registration, definition, _, _ = item
                identity = ResourceIdentity('material', definition.package_id, definition.binding.version)
                capability_id = registration.definition.capability_id
                ids = (capability_id,) if capability_id in tools else ()
                if ids:
                    owner = (category, identity)
                    previous_owner = owners.get(capability_id)
                    if previous_owner is not None and previous_owner != owner:
                        raise ValueError('resource_capability_origin_conflict')
                    owners[capability_id] = owner
                owned_items.append((category, item, identity, ids))

        by_identity: dict[str, dict[ResourceIdentity, dict[str, Any]]] = {
            name: {} for name in _CATEGORIES
        }
        for capability_id, (_, payload) in tools.items():
            if capability_id not in owners:
                identity = ResourceIdentity('capability', capability_id)
                _add(by_identity['tools'], identity, _row(
                    identity, payload, capability_ids=(capability_id,), membership=membership,
                ))
        for category, item, identity, ids in owned_items:
            try:
                source = self._four_view._owned_row(
                    *item, context=context, catalog_by_id=catalog_by_id,
                    caller_access=caller_access,
                )
            except _OBSERVATION_ERRORS:
                # No invented pin, fabricated unavailable row or exception detail.
                raise RuntimeError('resource_owned_observation_unavailable') from None
            row = _row(identity, source, capability_ids=ids, membership=membership)
            if category == 'skills':
                _attach_skill_graph(identity, row, skill_graphs)
            _add(by_identity[category], identity, row)
        for card in sources['skills']:
            if isinstance(card, tuple):
                continue
            identity = ResourceIdentity('interface', card.ref_id, card.version)
            row = _row(identity, self._four_view._instruction_row(card),
                       capability_ids=(), membership=membership)
            _attach_skill_graph(identity, row, skill_graphs)
            _add(by_identity['skills'], identity, row)
        for summary in sources['abilities']:
            if protocol_identity is None:
                raise ValueError('resource_protocol_identity_required')
            try:
                identity = protocol_identity(summary)
            except _OBSERVATION_ERRORS:
                raise ValueError('resource_protocol_identity_unavailable') from None
            if not isinstance(identity, ResourceIdentity) or identity.origin != 'protocol':
                raise ValueError('resource_protocol_identity_unavailable')
            row = _row(identity, _dump(summary), capability_ids=(), membership=membership)
            _attach_skill_graph(identity, row, skill_graphs)
            _add(by_identity['skills'], identity, row)

        rows = {name: [items[key] for key in sorted(items, key=_order)] for name, items in by_identity.items()}
        external_tool_groups = external_tool_groups or {}
        rows['tools'][:0] = [{
            'identity': {'origin': 'tool_group', 'ref_id': identifier, 'version': None},
            'source': {'display_name': title}, 'capability_ids': [], 'group_ids': [identifier],
            'execution': {key: None for key in _EXECUTION_FIELDS},
        } for identifier, title in sorted(external_tool_groups.items())]
        totals = {name: len(rows[name]) for name in _CATEGORIES}
        mcp_members = sum(owner[0] == 'mcp' for owner in owners.values())
        skill_members = sum(owner[0] == 'skills' for owner in owners.values())
        summary = {
            'count_scope': 'visible_projection',
            'counts': {
                'groups': (None if registered_inventory_status == 'unavailable'
                           else len((set(membership.values()) - {None}) | external_tool_groups.keys())),
                **totals,
            },
            'resource_count': sum(totals.values()),
            'tool_members': {
                'total': len(tools), 'ordinary': len(tools) - len(owners),
                'mcp': mcp_members, 'skill_material': skill_members,
            },
            'skill_origins': {
                origin: sum(row['identity']['origin'] == origin for row in rows['skills'])
                for origin in ('protocol', 'material', 'interface')
            },
            'registered_materials': {
                'mcp': sum(row['source'].get('registered') is True for row in rows['mcp']),
                'skills': sum(
                    row['identity']['origin'] == 'material'
                    and row['source'].get('registered') is True for row in rows['skills']
                ),
            },
        }
        status = registered_inventory_status
        view_status = {
            'available': {'tools': 'ready', 'mcp': 'ready', 'skills': 'ready'},
            'not_observed': {'tools': 'not_observed', 'mcp': 'not_observed', 'skills': 'partial'},
            'unavailable': {'tools': 'unavailable', 'mcp': 'unavailable', 'skills': 'partial'},
        }[status]
        canonical = {
            'schema_version': '1.0', 'visibility': 'caller_filtered',
            'source_status': {'registered_material_catalog': status},
            'view_status': view_status,
            'availability_reason': {
                'available': None,
                'not_observed': 'registered_material_catalog_not_observed',
                'unavailable': 'registered_material_catalog_unavailable',
            }[status],
            'summary': summary, 'views': rows,
        }
        snapshot_hash = canonical_json_hash(canonical)
        if expected_snapshot_hash is not None and expected_snapshot_hash != snapshot_hash:
            raise ResourceProjectionSnapshotConflict('resource_projection_snapshot_changed')
        selected = _CATEGORIES if view is None else (view,)
        if exact_skill is not None:
            selected = ('skills',)
            selected_row = by_identity['skills'].get(exact_skill)
            rows = {name: [selected_row] if name == 'skills' and selected_row is not None else [] for name in _CATEGORIES}
        return {
            **canonical, 'snapshot_hash': snapshot_hash,
            'pages': {
                name: {
                    'offset': offset, 'limit': limit, 'total': totals[name],
                    'next_offset': offset + limit if exact_skill is None and offset + limit < totals[name] else None,
                } for name in selected
            },
            'views': {
                name: rows[name][offset:offset + limit] if name in selected else []
                for name in _CATEGORIES
            },
        }
