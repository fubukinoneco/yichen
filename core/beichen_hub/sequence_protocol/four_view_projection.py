"""Passive views of the existing catalogs and accepted owned material heads.

Omitting trusted_visibility retains the legacy owner/admin observation surface.
Filtered snapshots provide disclosure isolation, not execution authorization.
"""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Literal
import sqlite3

from ..capabilities.provider import ToolExecutionContext
from ..capabilities.tool_package_contracts import (
    MaterialExecutionRef, ToolBindingKind, ToolPackageDefinition,
)
from ..capabilities.tool_package_provider import OwnedToolBindingHandler
from ..capabilities.tool_package_storage import load_tool_candidate
from ..contracts import (
    AbilityProtocolCatalogSnapshot, CapabilityCatalogSnapshot, CapabilityDefinition,
    ProtocolInterfaceCard, ProtocolInterfaceCatalogSnapshot, ProtocolInterfaceKind,
    canonical_json_hash,
)
from ..contracts.sequence_protocol import AbilityProtocolSummary
from ..errors import HubRuntimeError
from .material_execution import material_execution_ref


_VIEWS = ("tools", "abilities", "mcp", "skills")
_OBSERVATION_ERRORS = (
    ValueError, OSError, RuntimeError, TypeError, LookupError, AttributeError,
    sqlite3.Error, HubRuntimeError,
)


@dataclass(frozen=True, slots=True)
class FourViewCallerAccess:
    """Observation from the original caller/owner adapter, not a transferable grant."""

    use_allowed: bool | None
    execution_adapter_available: bool | None
    reason_code: str | None = None

    def __post_init__(self) -> None:
        if (self.use_allowed is not None and type(self.use_allowed) is not bool
                or self.execution_adapter_available is not None and type(self.execution_adapter_available) is not bool):
            raise ValueError("caller observations must be booleans or unknown")


@dataclass(frozen=True, slots=True)
class FourViewVisibility:
    """HOST-ONLY, read-only disclosure callbacks; never deserialize from model input.

    All callbacks receive original source contracts. Only exactly True permits
    disclosure; unknown, other return values and expected observation errors deny.

    capability_definition must use authoritative host tool-group membership,
    not identifier prefixes, package display placement or behavior paths.
    owned_definition receives an MCP/Skill ToolPackageDefinition: its stable
    package_id and binding kind identify the resource, not its manifest hash.
    instruction_card must independently resolve the card's authoritative target.

    The host must close these callbacks over live caller access AND dependency
    permission, including transitive/nested ability dependencies. Allowing only
    an ability ID does not allow its denied descendants. Original definitions
    and execution pins are not rewritten to manufacture a permitted subgraph.

    Neither visibility nor an executable observation is an execution/effect
    grant. Dispatch still requires live authorization and admission checks.
    """

    capability_definition: Callable[[CapabilityDefinition], bool | None]
    ability_protocol: Callable[[AbilityProtocolSummary], bool | None]
    owned_definition: Callable[[ToolPackageDefinition], bool | None]
    instruction_card: Callable[[ProtocolInterfaceCard], bool | None]

    def __post_init__(self) -> None:
        if not all(callable(callback) for callback in (
            self.capability_definition, self.ability_protocol,
            self.owned_definition, self.instruction_card,
        )):
            raise TypeError("four-view visibility requires host-installed callbacks")


def _is_visible(callback: Callable[[Any], bool | None], item: Any) -> bool:
    try:
        return callback(item) is True
    except _OBSERVATION_ERRORS:
        # Do not turn denial/observation details into public rows or metadata.
        return False


class SequenceFourViewProjection:
    def __init__(self, author: Any) -> None:
        self.author = author

    def snapshot(
        self,
        *,
        capability_catalog: CapabilityCatalogSnapshot,
        protocol_catalog: AbilityProtocolCatalogSnapshot,
        interface_catalog: ProtocolInterfaceCatalogSnapshot,
        context: ToolExecutionContext | None = None,
        caller_access: Callable[[MaterialExecutionRef], FourViewCallerAccess] | None = None,
        trusted_visibility: FourViewVisibility | None = None,
        view: Literal["tools", "abilities", "mcp", "skills"] | None = None,
        offset: int = 0,
        limit: int = 100,
        expected_snapshot_hash: str | None = None,
    ) -> dict[str, Any]:
        if (view not in {None, "tools", "abilities", "mcp", "skills"}
                or type(offset) is not int or offset < 0
                or type(limit) is not int or not 1 <= limit <= 100):
            raise ValueError("four-view queries require a known view, nonnegative offset and a 1..100 page size")
        if context is not None and (
            context.catalog_snapshot.generation != capability_catalog.generation
            or context.catalog_snapshot.catalog_hash != capability_catalog.catalog_hash
        ):
            raise ValueError("four-view context must match the original capability snapshot")
        if trusted_visibility is not None:
            if not isinstance(trusted_visibility, FourViewVisibility):
                raise TypeError("four-view visibility requires a host-installed adapter")
            return self._restricted_snapshot(
                capability_catalog=capability_catalog, protocol_catalog=protocol_catalog,
                interface_catalog=interface_catalog, context=context,
                caller_access=caller_access, trusted_visibility=trusted_visibility,
                view=view, offset=offset, limit=limit,
                expected_snapshot_hash=expected_snapshot_hash,
            )
        result = {
            "schema_version": "1.0",
            "generations": {"tools": capability_catalog.generation,
                            "abilities": protocol_catalog.generation,
                            "interfaces": interface_catalog.generation},
            "view_status": {"tools": "ready", "abilities": "ready", "mcp": "ready", "skills": "ready"},
            "availability_reason": None,
            "views": {"tools": [], "abilities": [], "mcp": [], "skills": []},
        }
        try:
            registrations = self.author.load()
        except (ValueError, OSError, RuntimeError, sqlite3.Error, HubRuntimeError):
            result["view_status"].update(mcp="unavailable", skills="unavailable")
            result["availability_reason"] = "registered_material_catalog_unavailable"
            registrations = ()
        catalog_by_id = {item.capability_id: item for item in capability_catalog.capabilities}
        sources: dict[str, list[Any]] = {"tools": list(capability_catalog.capabilities),
            "abilities": list(protocol_catalog.protocols), "mcp": [], "skills": []}
        owned_skills: set[tuple[str, str | None]] = set()
        heads = []
        for registration in registrations:
            handler = registration.handler
            if not isinstance(handler, OwnedToolBindingHandler) or handler.author is not self.author:
                continue
            try:
                definition, manifest, _ = load_tool_candidate(self.author.store, handler.candidate_id)
            except (ValueError, OSError):
                result["view_status"].update(mcp="unavailable", skills="unavailable")
                result["availability_reason"] = "registered_material_catalog_unavailable"
                continue
            if definition.binding.kind not in {ToolBindingKind.MCP, ToolBindingKind.SKILL}:
                continue
            kind = definition.binding.kind.value
            # load() already reads accepted heads, including disabled withdrawn
            # heads. Do not reread mutable heads while assembling one page.
            current = registration.definition.enabled and registration.definition.llm_callable
            heads.append({"id": handler.candidate_id, "revision": handler.revision, "current": current,
                          "definition_hash": registration.definition.definition_hash})
            sources["mcp" if kind == "mcp" else "skills"].append(
                (registration, definition, manifest, current))
            if kind == "skill":
                owned_skills.add((definition.binding.ref_id, definition.binding.version))
        for card in interface_catalog.interfaces:
            if card.kind == ProtocolInterfaceKind.SKILL and (card.ref_id, card.version) not in owned_skills:
                sources["skills"].append(card)
        result["snapshot_hash"] = canonical_json_hash({"tools": capability_catalog.catalog_hash,
            "abilities": protocol_catalog.catalog_hash, "interfaces": interface_catalog.catalog_hash,
            "owned_heads": heads, "view_status": result["view_status"]})
        if expected_snapshot_hash is not None and expected_snapshot_hash != result["snapshot_hash"]:
            raise ValueError("four_view_snapshot_changed")
        selected = (view,) if view is not None else tuple(sources)
        result["pages"] = {name: {"offset": offset, "limit": limit, "total": len(sources[name]),
            "next_offset": offset + limit if offset + limit < len(sources[name]) else None}
            for name in selected}
        for name in selected:
            for item in sources[name][offset:offset + limit]:
                if name in {"tools", "abilities"}:
                    result["views"][name].append(item.model_dump(mode="json"))
                elif isinstance(item, tuple):
                    result["views"][name].append(self._owned_row(*item, context=context,
                        catalog_by_id=catalog_by_id, caller_access=caller_access))
                else:
                    result["views"][name].append(self._instruction_row(item))
        return result

    def _visible_sources(self, *, capability_catalog, protocol_catalog,
                         interface_catalog, trusted_visibility):
        """Finish all source filtering before constructing any public row."""
        sources: dict[str, list[Any]] = {name: [] for name in _VIEWS}
        denied_tool_ids: set[str] = set()
        registrations_known = True
        try:
            # Materialize before using any heads: a failing iterator must not
            # produce a partly trusted registration inventory.
            for registration in tuple(self.author.load()):
                handler = registration.handler
                if not isinstance(handler, OwnedToolBindingHandler) or handler.author is not self.author:
                    continue
                capability_id = registration.definition.capability_id
                try:
                    definition, manifest, _ = load_tool_candidate(self.author.store, handler.candidate_id)
                except _OBSERVATION_ERRORS:
                    # Its material kind is unknown. The accepted capability
                    # identity is still known and must not become a tool escape.
                    denied_tool_ids.add(capability_id)
                    continue
                if definition.binding.kind not in {ToolBindingKind.MCP, ToolBindingKind.SKILL}:
                    continue
                if not _is_visible(trusted_visibility.owned_definition, definition):
                    # The accepted tool identity can differ from the material's
                    # stable package identity. Neither is a manifest address.
                    denied_tool_ids.update((definition.package_id, capability_id))
                    continue
                current = registration.definition.enabled and registration.definition.llm_callable
                name = "mcp" if definition.binding.kind == ToolBindingKind.MCP else "skills"
                sources[name].append((registration, definition, manifest, current))
        except _OBSERVATION_ERRORS:
            registrations_known = False
            sources["mcp"].clear()
            sources["skills"].clear()

        if registrations_known:
            sources["tools"] = [
                item for item in capability_catalog.capabilities
                if item.capability_id not in denied_tool_ids
                and _is_visible(trusted_visibility.capability_definition, item)
            ]
        # Without the accepted inventory there is no supplied authoritative way
        # to distinguish ordinary capabilities from unknown-material aliases.
        # Conservatively withhold all tools, rather than treating a load error
        # as permission or guessing ownership from prefixes/display placement.
        sources["abilities"] = [
            item for item in protocol_catalog.protocols
            if _is_visible(trusted_visibility.ability_protocol, item)
        ]
        for name in ("mcp", "skills"):
            sources[name].sort(key=lambda item: (
                item[1].package_id, item[0].definition.capability_id,
            ))
        owned_skills = {
            (item[1].binding.ref_id, item[1].binding.version)
            for item in sources["skills"]
        }
        for card in interface_catalog.interfaces:
            if (card.kind == ProtocolInterfaceKind.SKILL
                    and _is_visible(trusted_visibility.instruction_card, card)
                    and (card.ref_id, card.version) not in owned_skills):
                # Only visible owned heads participate in deduplication. A
                # hidden head must not suppress independently visible material.
                sources["skills"].append(card)
        return sources

    def _restricted_snapshot(self, *, capability_catalog, protocol_catalog,
                             interface_catalog, context, caller_access,
                             trusted_visibility, view, offset, limit,
                             expected_snapshot_hash):
        """Build the stable caller-filtered envelope, without global metadata.

        Shape: schema_version="1.0", visibility="caller_filtered", view_status,
        availability_reason=None, views, snapshot_hash and requested pages.
        There is deliberately no generations field or global registration health.
        "ready" means the redacted projection was assembled, not that every
        hidden catalog/registration was available. Visible row status remains
        in the original owned/instruction row shapes.

        The hash preimage contains exactly schema_version, visibility,
        view_status, availability_reason, all four complete serialized visible
        views, and totals (the four visible lengths). Query view/offset/limit
        are excluded. Thus one hash pins traversal across pages and views,
        including visible rows not returned on the requested page.
        """
        sources = self._visible_sources(
            capability_catalog=capability_catalog, protocol_catalog=protocol_catalog,
            interface_catalog=interface_catalog, trusted_visibility=trusted_visibility,
        )
        # Do not disclose a denied capability's flags through an independently
        # visible material row's caller_enabled observation.
        catalog_by_id = {item.capability_id: item for item in sources["tools"]}
        rows: dict[str, list[Any]] = {name: [] for name in _VIEWS}
        for name in _VIEWS:
            for item in sources[name]:
                if name in {"tools", "abilities"}:
                    rows[name].append(item.model_dump(mode="json"))
                elif isinstance(item, tuple):
                    rows[name].append(self._owned_row(
                        *item, context=context, catalog_by_id=catalog_by_id,
                        caller_access=caller_access,
                    ))
                else:
                    rows[name].append(self._instruction_row(item))
        totals = {name: len(rows[name]) for name in _VIEWS}
        result = {
            "schema_version": "1.0",
            "visibility": "caller_filtered",
            "view_status": {name: "ready" for name in _VIEWS},
            "availability_reason": None,
            "views": rows,
        }
        result["snapshot_hash"] = canonical_json_hash({**result, "totals": totals})
        if expected_snapshot_hash is not None and expected_snapshot_hash != result["snapshot_hash"]:
            raise ValueError("four_view_snapshot_changed")
        selected = (view,) if view is not None else _VIEWS
        result["pages"] = {
            name: {"offset": offset, "limit": limit, "total": totals[name],
                   "next_offset": offset + limit if offset + limit < totals[name] else None}
            for name in selected
        }
        result["views"] = {
            name: rows[name][offset:offset + limit] if name in selected else []
            for name in _VIEWS
        }
        return result

    def _owned_row(self, registration, definition, manifest, current, *, context, catalog_by_id, caller_access):
        handler = registration.handler
        kind = definition.binding.kind.value
        ref = None
        issues: list[str] = []
        try:
            ref = material_execution_ref(definition, manifest)
            _, _, files = load_tool_candidate(self.author.store, handler.candidate_id)
            resolution = self.author.binding_resolver.resolve(
                definition=definition, manifest=manifest, materials=files, context=context,
            )
            qualification = "qualified" if resolution.execution_admissible else "unqualified"
            issues = [item.reason_code for item in resolution.issues]
        except (ValueError, OSError, RuntimeError, HubRuntimeError):
            qualification = "unverified"
            issues = ["owned_material_observation_unavailable"]
        access = None
        if current and ref is not None and caller_access is not None:
            try:
                access = caller_access(ref)
                if not isinstance(access, FourViewCallerAccess):
                    raise TypeError("invalid caller observation")
            except (ValueError, OSError, RuntimeError, TypeError, HubRuntimeError):
                access = FourViewCallerAccess(None, None, "caller_authority_unavailable")
        if access is None:
            access = FourViewCallerAccess(None, None, "scoped_caller_not_observed")
        capability = catalog_by_id.get(definition.package_id)
        caller_enabled = capability.enabled and capability.llm_callable if capability is not None else None
        qualified = None if qualification == "unverified" else qualification == "qualified"
        prerequisites = (current, qualified, caller_enabled,
                         access.use_allowed, access.execution_adapter_available)
        executable = False if False in prerequisites else (None if None in prerequisites else True)
        reason_codes = [*issues, *([access.reason_code] if access.reason_code else [])]
        if not current:
            reason_codes.append("registered_material_disabled")
        if caller_enabled is not True:
            reason_codes.append("caller_catalog_disabled" if caller_enabled is False else "caller_catalog_not_observed")
        if access.use_allowed is False:
            reason_codes.append("caller_use_denied")
        if access.execution_adapter_available is False:
            reason_codes.append("caller_execution_adapter_unavailable")
        return {
            "kind": kind, "package_id": definition.package_id, "display_name": definition.display_name,
            "candidate_id": handler.candidate_id, "registration_revision": handler.revision,
            "binding": definition.binding.model_dump(mode="json"),
            "binding_hash": self.author.binding_hash(definition, manifest),
            "material_ref": ref.model_dump(mode="json") if ref is not None else None,
            "material_kind": "owned_execution", "registered": current, "previously_registered": True,
            "enabled": current, "caller_enabled": caller_enabled, "qualification": qualification,
            # A passive accepted pin or historical handshake is not a live connection.
            "connection": "not_observed" if kind == "mcp" else "not_applicable",
            "caller_authorized": access.use_allowed,
            "execution_adapter_available": access.execution_adapter_available,
            "executable": executable, "availability_reason": reason_codes[0] if reason_codes else None,
            "reason_codes": reason_codes,
            "provenance": {"registered": "tool_package_author.accepted_head", "enabled": "tool_package_author.accepted_head",
                "caller_enabled": "capability_catalog", "qualification": "installed_owner.passive_resolution",
                "connection": "not_observed", "caller_authorized": "live_caller_adapter" if caller_access else "not_observed"},
            "input_schema": definition.input_schema, "output_schema": definition.output_schema,
        }

    @staticmethod
    def _instruction_row(card):
        return {
                "kind": "skill", "display_name": card.display_name,
                "interface_ref": {"kind": card.kind.value, "ref_id": card.ref_id},
                "version": card.version, "description": card.description,
                "material_kind": "instruction_material", "registered": False,
                "previously_registered": False, "enabled": False, "caller_enabled": None, "qualification": "unverified",
                "connection": "not_applicable", "caller_authorized": None,
                "execution_adapter_available": False, "executable": False,
                "material_ref": None, "reason_codes": ["instruction_material_not_executable"],
                "availability_reason": "instruction_material_not_executable",
                "provenance": {"registered": "interface_catalog.only", "enabled": "not_registered",
                    "caller_enabled": "not_applicable", "qualification": "not_observed",
                    "connection": "not_applicable", "caller_authorized": "not_observed"},
        }
