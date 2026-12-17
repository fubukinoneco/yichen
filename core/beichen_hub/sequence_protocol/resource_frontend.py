"""Native Sequence settings: three-category readback and exact Skill views."""
from __future__ import annotations

import re
from dataclasses import asdict
from pathlib import Path
from typing import Any

from ..capabilities.labels import capability_display_name
from ..capabilities.tool_package_contracts import ToolBindingKind
from ..capabilities.tool_package_storage import load_tool_candidate
from ..contracts import CapabilityDefinition, CapabilityExposureMode, ControlMode, ProtocolInterfaceKind, canonical_json_hash
from .caller_access import CallerAccessTarget
from core.shared.note_skill_contract import NOTE_SKILL_ID
from core.shared.project_bound_skill_wire import bound_skill_package
from core.shared.sequence_skill_wire import OfficialSkillMaterialPin
from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GUIDE_ID
from .external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID
from .four_view_projection import FourViewVisibility
from .official_skills import ROOT as OFFICIAL_ROOT, display_graph, read_official_skill
from .package_archive import archive_bytes, hash_bytes, read_owned_file
from .package_portable import candidate_path
from .resource_projection import ResourceIdentity, SequenceResourceProjection
from .standard_skill_package import export_standard_skill_files, owned_skill_tree, read_owned_standard_skill


_CATEGORIES = ("tools", "mcp", "skills")
_DIGEST = re.compile(r"[0-9a-f]{64}")
_NOT_OBSERVED = {"status": "absent", "display_only": True}
_WORKBENCH_CHART_TOOLS = frozenset({"beichen.data_chart.design_stage", "beichen.data_chart.render"})


def _protocol_identity(item: Any) -> ResourceIdentity:
    return ResourceIdentity("protocol", item.protocol_id, item.version)


def _same_text(left: Any, right: Any) -> bool:
    return type(left) is type(right) and left == right


def _query_identity(value: dict[str, Any]) -> ResourceIdentity:
    if (set(value) != {"origin", "ref_id", "version"} or value["origin"] not in {"material", "protocol", "interface"}
            or not isinstance(value["ref_id"], str) or not 1 <= len(value["ref_id"]) <= 512
            or value["version"] is not None and not (isinstance(value["version"], str) and 1 <= len(value["version"]) <= 128)):
        raise ValueError("Invalid Skill selection")
    return ResourceIdentity(value["origin"], value["ref_id"], value["version"])


def _pin(value: Any) -> str:
    if not isinstance(value, str) or _DIGEST.fullmatch(value) is None:
        raise ValueError("Invalid Skill content pin")
    return value


class NativeSequenceResources:
    """Caller classification is set by the host, never by a query argument.

    This adapter serves the local authenticated settings surface, not model
    disclosure or a Workbench execution port. Nothing here can run a resource.
    """
    def __init__(self, application: Any) -> None:
        self.app = application
        self.author = application.tool_package_author
        self.access = application.sequence_resources_access

    def _catalogs(self):
        app = self.app
        mode = app.persona_store.resolve_work_mode("native-sequence")
        caps = app.capability_registry.snapshot(mode, ControlMode.PROJECT)
        protocols = app.sequence_protocols.snapshot(include_on_request=True)
        interfaces = app.sequence_interfaces.snapshot(include_on_request=True)
        return caps, protocols, interfaces

    def _visibility(self, caps, protocols, interfaces, *, caller: str):
        app = self.app
        directory = app.tool_disclosure_directory.inspect(tuple(caps.capabilities))
        placements = {item["capability_id"]: item["package_id"] for item in directory["tools"]}
        packages = {item["package_id"]: item["parent_package_id"] for item in directory["packages"]}
        by_tool = {item.capability_id: item for item in caps.capabilities}
        by_protocol = {item.protocol_id: item for item in protocols.protocols}
        public_cards = {item.ref_id: item for item in interfaces.interfaces if item.kind == ProtocolInterfaceKind.SKILL}
        memo: dict[tuple[str, str], bool] = {}
        checking: set[str] = set()
        heads: dict[tuple[str, ToolBindingKind], Any] = {}
        mcp_offers: dict[str, bool] = {}
        mcp_targets = None
        skill_materials = None
        if caller == "workbench":
            from .shared_mcp_authority import SharedMcpTargets
            from .shared_skill_materials import SharedSkillMaterials

            mcp_targets = SharedMcpTargets(self.author, app.managed_mcp_owner, app.runtime_state, access=self.access)
            skill_materials = SharedSkillMaterials(app)

        def shared_mcp(identifier: str) -> bool:
            if identifier not in mcp_offers:
                mcp_offers[identifier] = mcp_targets is not None and mcp_targets.resolve(identifier, surface="discovery") is not None
            return mcp_offers[identifier]

        def head(identifier: str, kind: ToolBindingKind):
            key = identifier, kind
            if key not in heads:
                heads[key] = self.author.read_current_owned_head(identifier, kind)
            return heads[key]

        def allowed(kind: str, identifier: str) -> bool:
            key = kind, identifier
            if key not in memo:
                memo[key] = self.access.allows(caller, CallerAccessTarget(kind=kind, id=identifier), "discovery")
            return memo[key]

        def tool(item) -> bool:
            if not item.enabled or not item.llm_callable or item.exposure_mode == CapabilityExposureMode.INTERNAL:
                return False
            if bound_skill_package(item.capability_id):
                return False  # Listing these without the project would make an unscoped material surface.
            if caller == "workbench":
                if item.capability_id in _WORKBENCH_CHART_TOOLS:
                    # These are outputs of the original fixed chart port, not
                    # independently borrowable raw Beichen implementations.
                    if not all(allowed(kind, CHART_DESIGN_ID) for kind in ("skill", "ability")):
                        return False
                else:
                    return item.capability_id.startswith("user.tools.") and shared_mcp(item.capability_id)
            current = placements.get(item.capability_id)
            while current is not None:
                if not allowed("tool_group", current):
                    return False
                current = packages[current]
            return True

        def owned(definition) -> bool:
            if caller == "workbench":
                if definition.binding.kind == ToolBindingKind.SKILL:
                    return skill_materials.current(definition.package_id, surface="discovery")
                if definition.binding.kind != ToolBindingKind.MCP:
                    return False
            current = by_tool.get(definition.package_id)
            if (current is None or not tool(current) or not allowed(definition.binding.kind.value, definition.package_id)):
                return False
            return all(dependency.kind != "tool" or (
                (target := by_tool.get(dependency.ref_id)) is not None and tool(target)
                and target.definition_hash == dependency.definition_hash
            ) for dependency in definition.binding.dependencies)

        def summary(item) -> bool:
            identifier = item.protocol_id
            if caller == "workbench" and identifier not in {
                    CHART_DESIGN_ID, MEDIA_PLAN_ID, NOTE_SKILL_ID, WORKBENCH_CONTROL_GUIDE_ID}:
                return False
            if (identifier in checking or len(checking) >= 16
                    or not all(allowed(kind, identifier) for kind in ("skill", "ability"))):
                return False
            checking.add(identifier)
            try:
                protocol = app.sequence_protocols.get(identifier)
                if protocol.summary() != item:
                    return False
                for node in protocol.nodes:
                    ref = node.interface_ref
                    if node.node_type.value == "protocol":
                        binding = node.metadata.get("owner_binding", {})
                        target = by_protocol.get(binding.get("ref_id"))
                        if (target is None or target.version != binding.get("version") or not summary(target)
                                or app.sequence_protocols.pin(app.sequence_protocols.get(target.protocol_id)).definition_hash
                                != binding.get("definition_hash")):
                            return False
                    elif ref is not None and ref.kind == ProtocolInterfaceKind.TOOL:
                        target = by_tool.get(ref.ref_id)
                        if target is None or not tool(target):
                            return False
                        if ref.ref_id.startswith("user.tools."):
                            for kind in (ToolBindingKind.MCP, ToolBindingKind.SKILL):
                                accepted = head(ref.ref_id, kind)
                                if accepted is not None and not owned(accepted.definition):
                                    return False
                    elif ref is not None and ref.kind in {ProtocolInterfaceKind.MCP, ProtocolInterfaceKind.SKILL}:
                        # A prepared but unregistered material is not in this
                        # discovery surface, even if a private owner can run it.
                        binding = node.metadata.get("owner_binding", {})
                        candidates = (head(item.capability_id, ToolBindingKind(ref.kind.value))
                                      for item in by_tool.values() if item.capability_id.startswith("user.tools."))
                        from ..capabilities.tool_package_contracts import ToolBinding
                        exact = ToolBinding.model_validate(binding)
                        if exact.ref_id != ref.ref_id or not any(head is not None and head.definition.binding == exact
                                                               and owned(head.definition) for head in candidates):
                            return False
                return True
            finally:
                checking.remove(identifier)

        def instruction(item) -> bool:
            # Instruction cards in the local interface catalog are not package
            # authorities. Publish only their explicit description/identity.
            return caller == "native_admin" and public_cards.get(item.ref_id) == item

        return FourViewVisibility(tool, summary, owned, instruction), placements, directory["revision"]

    def _workbench_official_skill_materials(self, surface, *, package_id=None):
        revision = self.access.visibility_revision()
        caps, protocols, interfaces = self._catalogs()
        visibility, _, directory_revision = self._visibility(caps, protocols, interfaces, caller="workbench")
        registry = self.app.sequence_protocols
        resolved = []
        for item in protocols.protocols:
            identifier = item.protocol_id
            if (package_id is not None and identifier != package_id
                    or not visibility.ability_protocol(item)
                    or not all(self.access.allows("workbench", CallerAccessTarget(kind=kind, id=identifier), surface)
                               for kind in ("skill", "ability"))):
                continue
            protocol = registry.get(identifier)
            if protocol.summary() != item:
                continue
            try:
                official = read_official_skill(protocol)
            except (OSError, ValueError):
                continue  # Other official and imported packages have independent owners.
            if official is None:
                continue
            _, material = official
            pin = OfficialSkillMaterialPin(package_id=identifier, version=protocol.version,
                content_pin=canonical_json_hash(["workbench-official-skill.v1", identifier, protocol.version,
                    registry.pin(protocol).definition_hash, material.tree_hash]))
            resolved.append((pin, protocol.protocol_name, protocol.description, revision, material))
        def is_current():
            return (self.access.visibility_revision() == revision
                    and self.app.capability_registry.generation == caps.generation
                    and registry.generation == protocols.generation
                    and self.app.sequence_interfaces.generation == interfaces.generation
                    and self.app.tool_disclosure_directory.store.load().revision == directory_revision)

        if not is_current():
            raise ValueError("Official Skill materials changed during Workbench projection")
        return tuple(resolved), is_current

    def _project(self, *, view: str | None = None, offset: int = 0, limit: int = 100,
                 expected: str | None = None, exact_skill: ResourceIdentity | None = None,
                 caller: str = "native_admin") -> dict[str, Any]:
        revision = self.access.visibility_revision()
        caps, protocols, interfaces = self._catalogs()
        visibility, placements, _ = self._visibility(caps, protocols, interfaces, caller=caller)
        data = SequenceResourceProjection(self.author).snapshot(
            capability_catalog=caps, protocol_catalog=protocols, interface_catalog=interfaces,
            trusted_visibility=visibility, tool_group_membership={item.capability_id: placements.get(item.capability_id)
                                                               for item in caps.capabilities},
            protocol_identity=_protocol_identity, view=view, offset=offset, limit=limit,
            expected_snapshot_hash=expected, exact_skill=exact_skill,
            external_tool_groups=self.access.external_groups(caller),
        )
        if (self.access.visibility_revision() != revision or self.app.capability_registry.generation != caps.generation
                or self.app.sequence_protocols.generation != protocols.generation
                or self.app.sequence_interfaces.generation != interfaces.generation):
            raise ValueError("Sequence resources changed while they were being read")
        return data

    def page(self, **kwargs: Any) -> dict[str, Any]:
        revision = self.access.visibility_revision()
        projection = self._page(self._project(**kwargs))
        if kwargs.get("caller", "native_admin") != "native_admin" or not projection["views"]["mcp"]:
            return projection
        from .shared_mcp_authority import SharedMcpTargets

        targets = SharedMcpTargets(self.author, self.app.managed_mcp_owner, self.app.runtime_state, access=self.access)
        for row in projection["views"]["mcp"]:
            identity = row["identity"]
            if identity["origin"] != "material":
                continue
            target = targets.resolve(identity["ref_id"], surface="discovery")
            if target is not None and target.package_version == identity["version"]:
                row["workbench_pin"] = target.resource_sha256
        # Recheck the same snapshot before exposing a usable dependency pin.
        if any("workbench_pin" in row for row in projection["views"]["mcp"]):
            self._project(**{**kwargs, "expected": projection["snapshot_hash"]})
            if revision != self.access.visibility_revision():
                raise ValueError("Sequence resources changed while they were being read")
        return projection

    def page_for_monitoring(self, harness: str, **kwargs: Any) -> dict[str, Any]:
        if harness not in {"beichen", "workbench"}:
            raise ValueError("Invalid Sequence monitoring comparison")
        return self._page(self._project(caller="native_admin" if harness == "beichen" else "workbench", **kwargs))

    @staticmethod
    def _page(data: dict[str, Any]) -> dict[str, Any]:
        views = {name: [] for name in _CATEGORIES}
        for name in _CATEGORIES:
            for row in data["views"][name]:
                source, identity = row["source"], row["identity"]
                if identity["origin"] == "capability":
                    # Actual display label from the same capability definition,
                    # without sending schemas, hints or unrelated authority.
                    label = capability_display_name(CapabilityDefinition.model_validate(source))
                else:
                    label = source.get("display_name") or source.get("protocol_name") or identity["ref_id"]
                views[name].append({"identity": identity, "name": label, "group_ids": row["group_ids"],
                    "description": source.get("description") or "", "execution": row["execution"],
                    "status": (source.get("qualification") or ("registered" if source.get("registered") else None)),
                })
        return {"summary": data["summary"], "snapshot_hash": data["snapshot_hash"], "views": views,
                "pages": data["pages"], "view_status": data["view_status"]}

    def _find(self, identity: ResourceIdentity) -> dict[str, Any]:
        items = self._project(exact_skill=identity)["views"]["skills"]
        if len(items) != 1:
            raise ValueError("The selected Skill revision is not available")
        return items[0]["source"]

    def _snapshot(self, identity: ResourceIdentity) -> tuple[dict[str, Any], tuple[Path, ...]]:
        source = self._find(identity)
        app = self.app
        if identity.origin == "protocol":
            protocol = app.sequence_protocols.get(identity.ref_id)
            if protocol.protocol_id != identity.ref_id or not _same_text(protocol.version, identity.version):
                raise ValueError("The selected Skill revision changed")
            pin = app.sequence_protocols.pin(protocol).definition_hash
            graph = display_graph(protocol)
            official = read_official_skill(protocol)
            description = {"name": protocol.protocol_name, "description": protocol.description}
            if official is None:
                files, paths = [], ()
            else:
                name, skill = official
                files = [asdict(item) for item in skill.manifest]
                paths = tuple(OFFICIAL_ROOT / name / item.path for item in skill.manifest)
                description["body"] = skill.body
        elif identity.origin == "material":
            definition, manifest, raw = load_tool_candidate(self.author.store, source["candidate_id"])
            binding = definition.binding
            if (binding.kind != ToolBindingKind.SKILL or definition.package_id != identity.ref_id
                    or not _same_text(binding.version, identity.version)
                    or source["binding_hash"] != self.author.binding_hash(definition, manifest)
                    or binding.material_path is None):
                raise ValueError("The selected Skill revision changed")
            pin = source["binding_hash"]
            description = {"name": definition.display_name, "description": definition.description}
            standard = read_owned_standard_skill(definition, raw)
            root = candidate_path(self.author.store, source["candidate_id"])
            prefix = binding.material_path.removesuffix("SKILL.md")
            if standard is None:
                material = owned_skill_tree(binding.material_path, raw)
                paths = tuple(root / path for path in sorted(material))
                files = [{"path": path.removeprefix(prefix), "size": len(raw[path]), "sha256": hash_bytes(raw[path])}
                         for path in sorted(material)]
                description["body"] = raw[binding.material_path].decode("utf-8")
                graph = dict(_NOT_OBSERVED)
            else:
                files = [asdict(item) for item in standard.manifest]
                paths = tuple(root / (prefix + item.path) for item in standard.manifest)
                graph = standard.graph()
                description["body"] = standard.body
                label = standard.metadata.get("metadata", {}).get("version")
                if label:
                    description["publisher_version"] = label
        else:
            pin = canonical_json_hash(source)
            description = {"name": source["display_name"], "description": source["description"]}
            files, paths, graph = [], (), dict(_NOT_OBSERVED)
        # The visibility/version read and the material read are not one DB
        # transaction. Do not return a withdrawn/superseded resource on drift.
        if self._find(identity) != source:
            raise ValueError("The selected Skill revision changed")
        return {"identity": identity.to_dict(), "content_pin": pin, "description": description,
                "files": [{**item, "ordinal": index} for index, item in enumerate(files)], "graph": graph}, paths

    def detail(self, value: dict[str, Any], expected: str) -> dict[str, Any]:
        identity = _query_identity(value)
        self._project(exact_skill=identity, expected=_pin(expected))
        result = self._snapshot(identity)[0]
        self._project(exact_skill=identity, expected=expected)
        return result

    def reveal_locator(self, value: dict[str, Any]) -> dict[str, Any]:
        if set(value) != {"identity", "content_pin", "ordinal", "sha256"} or not isinstance(value["identity"], dict):
            raise ValueError("Invalid Skill file selection")
        identity = _query_identity(value["identity"])
        pin, digest, index = _pin(value["content_pin"]), _pin(value["sha256"]), value["ordinal"]
        if type(index) is not int or not 0 <= index < 4096:
            raise ValueError("Invalid Skill file selection")
        detail, paths = self._snapshot(identity)
        if pin != detail["content_pin"] or index >= len(paths) or detail["files"][index]["sha256"] != digest:
            raise ValueError("The selected Skill file changed")
        path = paths[index]
        material = read_owned_file(path)
        if hash_bytes(material) != digest:
            raise ValueError("The selected Skill file changed")
        # Never return an absolute path, even to the authenticated Desktop.
        # The original host selects its guarded data/program root independently.
        root_kind, root = ("official", OFFICIAL_ROOT) if identity.origin == "protocol" else ("candidate", self.author.store.root)
        return {"root_kind": root_kind, "relative_path": path.relative_to(root).as_posix(),
                "size_bytes": len(material), "sha256": digest}

    def package(self, identity_value: dict[str, Any], content_pin: Any) -> tuple[str, bytes]:
        identity = _query_identity(identity_value)
        detail, paths = self._snapshot(identity)
        if not paths or detail["content_pin"] != _pin(content_pin):
            raise ValueError("The selected Skill package is not available")
        source = self._find(identity)
        if identity.origin == "protocol":
            name, _ = read_official_skill(self.app.sequence_protocols.get(identity.ref_id))
            files = {f"{name}/{item['path']}": read_owned_file(path) for item, path in zip(detail["files"], paths, strict=True)}
            data = archive_bytes(files)
        else:
            definition, _, raw = load_tool_candidate(self.author.store, source["candidate_id"])
            standard = read_owned_standard_skill(definition, raw)
            if standard is None:
                name, data = "managed-skill", archive_bytes(raw)
            else:
                name = standard.metadata["name"]
                data = archive_bytes(export_standard_skill_files(standard))
        latest = self._snapshot(identity)[0]
        if latest["content_pin"] != content_pin or latest["files"] != detail["files"]:
            raise ValueError("The selected Skill package changed")
        return f"{name}.zip", data
