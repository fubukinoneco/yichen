"""Finite installed owners and the original registry's tool-package provider."""
from __future__ import annotations

from collections.abc import Mapping
from copy import deepcopy
from dataclasses import replace
from typing import Any, TYPE_CHECKING

from pydantic import ValidationError

from ..contracts import (
    CapabilityCatalogSnapshot, CapabilityDefinition, CapabilityExposureMode, CapabilityPolicyDecision, CapabilityPolicyOutcome,
    CapabilitySideEffect, ToolCallItem, ToolExecutionStatus, canonical_json_hash,
)
from ..errors import (
    HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError,
)
from ..sequence_protocol.package_manifest import PackageRequirement
from ..sequence_protocol.package_materials import AttachmentMaterial, MAX_TEXT_MATERIALS, TextMaterial
from .execution_evidence import ToolEffectReceipt, ToolExecutionCallerBinding, ToolExecutionOriginKind
from .provider import CapabilityHandler, CapabilityHandlerResult, CapabilityRegistration, ToolExecutionContext
from .tool_package_contracts import (
    AUTHORED_BEHAVIOR_PATH, AUTHORED_PACKAGE_ID, OwnerBindingResolution, OwnerEffectProfile,
    ToolBindingIssue, ToolBindingKind, ToolBindingResolver, ToolPackageDefinition,
    ToolPackageManifest, validate_object_schema,
)
from .tool_package_storage import load_tool_candidate

if TYPE_CHECKING:
    from .tool_package_author import ToolPackageAuthor


BINDING_BLOCKED = "beichen.tool_package_binding_blocked"
PACKAGE_INVALID = "beichen.tool_package_invalid"


class CurrentToolBindingResolver:
    """Owner ports are installed by application composition, never by package data."""

    def __init__(
        self, *, executor: Any = None, script_owner: ToolBindingResolver | None = None,
        protocol_owner: ToolBindingResolver | None = None, mcp_owner: ToolBindingResolver | None = None,
        skill_owner: ToolBindingResolver | None = None,
    ) -> None:
        self.executor = executor
        self.script_owner = script_owner
        self.protocol_owner = protocol_owner
        self.mcp_owner = mcp_owner
        self.skill_owner = skill_owner

    def resolve(
        self, *, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
        materials: Mapping[str, bytes], context: ToolExecutionContext | None,
    ) -> OwnerBindingResolution:
        kind = definition.binding.kind
        if kind != ToolBindingKind.TOOL:
            owner = {
                ToolBindingKind.SCRIPT: self.script_owner, ToolBindingKind.PROTOCOL: self.protocol_owner,
                ToolBindingKind.MCP: self.mcp_owner, ToolBindingKind.SKILL: self.skill_owner,
            }[kind]
            if owner is not None:
                return owner.resolve(definition=definition, manifest=manifest, materials=materials, context=context)
            return OwnerBindingResolution(False, False, False, issues=(ToolBindingIssue(
                f"{kind.value}_owner_unavailable", definition.binding.ref_id,
                "The required execution owner is not installed; passive materials do not install it.",
            ),))
        binding = definition.binding
        owner_available = self.executor is not None
        if context is None:
            return OwnerBindingResolution(False, owner_available, False, issues=(ToolBindingIssue(
                "current_catalog_unavailable", binding.ref_id, "An exact current owner catalog is required.",
            ),))
        return self.resolve_tool_contract(definition, manifest, context.catalog_snapshot.capabilities)

    def resolve_tool_contract(self, definition: ToolPackageDefinition, manifest: ToolPackageManifest,
                              capabilities) -> OwnerBindingResolution:
        """Revalidate a pinned forwarding contract without authorizing a call."""
        binding = definition.binding
        owner_available = self.executor is not None
        by_id = {item.capability_id: item for item in capabilities}
        target = by_id.get(binding.ref_id)
        issues: list[ToolBindingIssue] = []
        if target is None:
            issues.append(ToolBindingIssue("tool_reference_unresolved", binding.ref_id, "The exact tool ID is unavailable in the current catalog."))
        elif target.definition_hash != binding.definition_hash:
            issues.append(ToolBindingIssue("tool_definition_pin_mismatch", binding.ref_id, "The target definition differs from the explicit immutable pin."))
        elif target.exposure_mode != CapabilityExposureMode.DISCOVERABLE:
            issues.append(ToolBindingIssue("tool_owner_scope_unsupported", binding.ref_id, "This author profile requires an ordinary discoverable target, not a receipt-bound or hidden adapter."))
        elif binding.version is not None:
            issues.append(ToolBindingIssue("tool_version_unresolved", binding.ref_id, "This owner exposes a definition hash, not a separate version; omit version for TOOL."))
        elif (definition.input_schema != target.input_schema or definition.output_schema != target.output_schema):
            issues.append(ToolBindingIssue("tool_contract_mismatch", binding.ref_id, "This forwarding profile requires the exact target input and output schemas."))
        elif target.capability_id.startswith("user.tools."):
            issues.append(ToolBindingIssue("nested_tool_binding_unsupported", binding.ref_id, "Nested authored forwarding has no installed bounded execution owner."))
        for dependency in binding.dependencies:
            dependency_target = by_id.get(dependency.ref_id) if dependency.kind == "tool" else None
            if (dependency_target is None or dependency.definition_hash is None
                    or dependency_target.definition_hash != dependency.definition_hash or dependency.version is not None):
                issues.append(ToolBindingIssue("dependency_unresolved", dependency.ref_id, "No installed owner verified this exact declared dependency."))
        issues.extend(ToolBindingIssue("requirement_unverified", requirement.requirement_id,
                                      "The target tool owner has not verified this extra declared runtime requirement.")
                      for requirement in manifest.requirements)
        references_resolved = not issues
        if not owner_available:
            issues.append(ToolBindingIssue("tool_executor_unavailable", binding.ref_id, "The original capability executor is unavailable."))
        profile = None
        handler = None
        if references_resolved and target is not None:
            profile = OwnerEffectProfile(
                side_effect=target.side_effect, canonical_action_ref=target.canonical_action_ref,
                access_profile=target.access_profile, failure_policy=target.failure_policy,
                timeout_seconds=target.timeout_seconds, allowed_control_modes=target.allowed_control_modes,
            )
            if owner_available:
                handler = _ForwardToolHandler(self.executor, target, manifest.manifest_hash)
        return OwnerBindingResolution(references_resolved, owner_available, not issues,
                                      issues=tuple(issues), effect_profile=profile, handler=handler)


class _ForwardToolHandler:
    def __init__(self, executor: Any, target: CapabilityDefinition, manifest_hash: str) -> None:
        self.executor = executor
        self.target = target
        self.manifest_hash = manifest_hash

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> CapabilityHandlerResult:
        parent = context.current_execution_id
        if parent is None:
            raise HubRuntimeError(BINDING_BLOCKED, "A managed TOOL call requires its original parent execution identity.")
        current = next((item for item in context.catalog_snapshot.capabilities
                        if item.capability_id == self.target.capability_id), None)
        if current is None or current.definition_hash != self.target.definition_hash:
            raise HubRuntimeError(BINDING_BLOCKED, "The target tool pin is no longer current.")
        thread = context.logical_work_thread
        caller = ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.SYSTEM, run_id=context.run_id, invocation_id=context.invocation_id,
            source_adapter=context.source.adapter, source_instance_id=context.source.instance_id,
            logical_thread_id=thread.thread_id if thread is not None else None,
            logical_thread_generation=thread.generation if thread is not None else None,
            thread_bound=thread is not None, trusted_binding_ref=f"tool-package:{self.manifest_hash}",
            origin_operation_id=str(parent), parent_operation_id=str(parent),
        )
        catalog = context.catalog_snapshot
        child_catalog = CapabilityCatalogSnapshot.create(
            generation=catalog.generation, work_mode_id=catalog.work_mode_id, control_mode=catalog.control_mode,
            capabilities=catalog.capabilities, packages=catalog.packages,
            provider_capability_ids=sorted(set(catalog.provider_capability_ids) | {current.capability_id}),
        )
        child_context = replace(context, current_execution_id=None, caller_binding=caller, catalog_snapshot=child_catalog,
                                invocation_grants=None, provider_invocation_admitted_at=None,
                                model_generation=None, model_configuration_revision=None,
                                allow_legacy_model_without_invocation_grant=False)
        identity = canonical_json_hash({"parent": parent, "binding": self.manifest_hash, "target": current.definition_hash})
        batch = self.executor.execute_ordered(
            [ToolCallItem(tool_call_id=f"call_{identity[:32]}", tool_name=current.llm_name, arguments=arguments)],
            catalog=child_catalog, context=child_context,
        )
        if len(batch.results) != 1:
            raise HubRuntimeError(BINDING_BLOCKED, "The original executor returned no unique child result.")
        child = batch.results[0]
        if child.status != ToolExecutionStatus.SUCCEEDED:
            uncertain = child.status in {ToolExecutionStatus.UNCERTAIN, ToolExecutionStatus.TIMED_OUT}
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN if uncertain else child.error_code or BINDING_BLOCKED,
                child.error_message or "The target owner did not complete the child tool call.",
                details={"child_execution_id": child.execution_id, "child_status": child.status.value,
                         "target_definition_hash": current.definition_hash},
            )
        output = child.output
        if child.response_attachments and isinstance(output, dict):
            output = {**output, "_response_attachments": [item.model_dump(mode="json") for item in child.response_attachments]}
        return CapabilityHandlerResult(
            output=output, terminal_response_text=child.terminal_response_text,
            protocol_continuation=child.protocol_continuation,
            effect_receipt=ToolEffectReceipt(
                receipt_id=f"tool_child:{child.execution_id}", owner_id="beichen.tools.author",
                effect_identity=f"tool_binding:{self.manifest_hash}:child:{child.execution_id}",
                committed_at=child.finished_at, result_ref=f"tool_execution:{child.execution_id}",
                result_hash=canonical_json_hash(child.model_dump(mode="json")),
            ) if self.target.side_effect not in {CapabilitySideEffect.NONE, CapabilitySideEffect.READ} else None,
        )


class _ManagedPackageGuard:
    def __init__(self, author: "ToolPackageAuthor", candidate_id: str, revision: int, accepted: CapabilityDefinition) -> None:
        self.author, self.candidate_id, self.revision, self.accepted = author, candidate_id, revision, accepted

    def evaluate(self, request: Any, definition: CapabilityDefinition, context: ToolExecutionContext) -> CapabilityPolicyDecision:
        del request
        try:
            self.author.assert_dispatch_head(self.candidate_id, self.revision, self.accepted, context)
            if definition.definition_hash != self.accepted.definition_hash:
                raise ValueError("The loaded definition differs from its immutable accepted binding")
        except (ValueError, OSError, HubRuntimeError) as exc:
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code=BINDING_BLOCKED,
                                            message=exc.message if isinstance(exc, HubRuntimeError) else "The immutable accepted tool binding is unavailable for a new call.")
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)


class OwnedToolBindingHandler:
    """An exact accepted head remains attached when a node uses its real owner."""

    def __init__(self, author: "ToolPackageAuthor", candidate_id: str, revision: int, accepted: CapabilityDefinition) -> None:
        self.author, self.candidate_id, self.revision, self.accepted = author, candidate_id, revision, accepted

    def assert_current_binding(self, context: ToolExecutionContext) -> None:
        self.author.assert_dispatch_head(self.candidate_id, self.revision, self.accepted, context)

    def _resolve_owner(self, context: ToolExecutionContext | None, *, resume_invocation_id: str | None = None) -> tuple[ToolPackageDefinition, OwnerBindingResolution]:
        if context is not None:
            self.assert_current_binding(context)
        definition, manifest, files = load_tool_candidate(self.author.store, self.candidate_id)
        if resume_invocation_id is not None and definition.binding.kind == ToolBindingKind.PROTOCOL:
            from ..sequence_protocol.managed_protocol_owner import ManagedProtocolOwner
            owner = getattr(self.author.binding_resolver, "protocol_owner", None)
            if not isinstance(owner, ManagedProtocolOwner) or context is None:
                raise HubRuntimeError(BINDING_BLOCKED, "No installed protocol owner can verify this original pending admission.")
            resolution = owner.resolve_resume(definition=definition, manifest=manifest, materials=files,
                context=context, resume_invocation_id=resume_invocation_id)
        else:
            resolution = self.author.binding_resolver.resolve(definition=definition, manifest=manifest, materials=files, context=context)
        if not resolution.execution_admissible or resolution.handler is None or resolution.effect_profile is None:
            raise HubRuntimeError(BINDING_BLOCKED, "The pinned execution owner or its dependencies are unavailable.",
                                  details={"issues": [item.public() for item in resolution.issues]})
        expected = self.author.derive_definition(definition, manifest, resolution.effect_profile)
        if expected != self.accepted:
            raise HubRuntimeError(BINDING_BLOCKED, "The current owner effect profile differs from the accepted immutable binding.")
        if definition.binding.kind == ToolBindingKind.MCP:
            from ..sequence_protocol.managed_mcp_owner import ManagedMcpHandler
            from ..sequence_protocol.shared_mcp_authority import accepted_mcp_version

            handler = resolution.handler
            if type(handler) is ManagedMcpHandler:
                resolution = replace(resolution, handler=replace(handler, owned_registration=(definition.package_id,
                    accepted_mcp_version(self.candidate_id, self.accepted, handler.target), self.revision)))
        return definition, resolution

    def unwrap_owner_handler(self, owner: Any, context: ToolExecutionContext) -> CapabilityHandler:
        _, resolution = self._resolve_owner(context)
        if getattr(resolution.handler, "owner", None) is not owner:
            raise HubRuntimeError(BINDING_BLOCKED, "The accepted binding belongs to a different execution owner.")
        return resolution.handler

    def node_contract(self, context: ToolExecutionContext | None = None) -> tuple[dict[str, Any], dict[str, Any] | None]:
        self.author._assert_head(self.candidate_id, self.revision, self.accepted)
        if context is not None:
            self.assert_current_binding(context)
        definition, _, _ = load_tool_candidate(self.author.store, self.candidate_id)
        if definition.binding.kind not in {ToolBindingKind.SKILL, ToolBindingKind.PROTOCOL}:
            return deepcopy(self.accepted.input_schema), deepcopy(self.accepted.output_schema)
        if definition.binding.kind == ToolBindingKind.PROTOCOL:
            from ..sequence_protocol.managed_protocol_owner import ManagedProtocolOwner
            owner = getattr(self.author.binding_resolver, "protocol_owner", None)
            if not isinstance(owner, ManagedProtocolOwner):
                raise HubRuntimeError(BINDING_BLOCKED, "The accepted protocol has no installed business-contract reader.")
            input_schema, output_schema = owner.accepted_contract(definition)
            return deepcopy(input_schema), deepcopy(output_schema)
        _, resolution = self._resolve_owner(context)
        contract = getattr(resolution.handler, "node_contract", None)
        if not callable(contract):
            raise HubRuntimeError(BINDING_BLOCKED, "The asynchronous owner has no trusted node business contract.")
        input_schema, output_schema = contract()
        validate_object_schema(input_schema)
        if output_schema is not None:
            validate_object_schema(output_schema)
        return deepcopy(input_schema), deepcopy(output_schema)

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        _, resolution = self._resolve_owner(context, resume_invocation_id=arguments.get("resume_invocation_id"))
        self.assert_current_binding(context)
        return resolution.handler.execute(arguments, context)


def managed_registration(author: "ToolPackageAuthor", candidate_id: str, revision: int, accepted: CapabilityDefinition, withdrawn: bool) -> CapabilityRegistration:
    if withdrawn:
        from ..contracts import CapabilityExposureMode
        definition = accepted.model_copy(update={"enabled": False, "llm_callable": False,
                                                 "exposure_mode": CapabilityExposureMode.INTERNAL, "behavior_path": ()})
    else:
        definition = accepted
    return CapabilityRegistration(definition=definition,
                                  handler=OwnedToolBindingHandler(author, candidate_id, revision, accepted),
                                  guard=_ManagedPackageGuard(author, candidate_id, revision, accepted))


class ToolPackageAuthorHandler:
    def __init__(self, author: "ToolPackageAuthor", action: str) -> None:
        self.author, self.action = author, action

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        try:
            if self.action == "inspect":
                return self.author.inspect(arguments["candidate_id"], context)
            if self.action == "validate":
                return self.author.validate(arguments["candidate_id"], context)
            if self.action == "create":
                result = self.author.create(arguments, context)
            elif self.action == "prepare":
                result = self.author.prepare(arguments["candidate_id"], arguments.get("version"), context)
            elif self.action == "register":
                result = self.author.register(arguments["candidate_id"], arguments.get("expected_revision"), context)
            elif self.action == "unregister":
                result = self.author.unregister(arguments["package_id"], arguments["expected_revision"], context)
            elif self.action == "import":
                result = self.author.import_attachment(arguments["attachment_id"], context)
            else:
                result = self.author.export(arguments["candidate_id"], context)
                from ..contracts import AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference
                path = self.author.artifact_path(result["artifact_id"])
                attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename=result["filename"],
                    mime_type="application/zip", size_bytes=path.stat().st_size,
                    locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(path))])
                result["_response_attachments"] = [attachment.model_dump(mode="json")]
            receipt = ToolEffectReceipt.model_validate(result.pop("_effect_receipt"))
            return CapabilityHandlerResult(output=result, effect_receipt=receipt)
        except (ValueError, ValidationError, KeyError, OSError) as exc:
            raise HubRuntimeError(PACKAGE_INVALID, "The declared tool package is invalid; no execution authority was created.") from exc


def tool_package_registrations(author: "ToolPackageAuthor") -> tuple[CapabilityRegistration, ...]:
    identifier = {"type": "string", "minLength": 1, "maxLength": 256}
    definitions: dict[str, Any] = {}
    for model in (ToolPackageDefinition, AttachmentMaterial, TextMaterial, PackageRequirement):
        document = model.model_json_schema()
        definitions.update(document.pop("$defs", {}))
        definitions[model.__name__] = document
    actions = {
        "create": ({"definition": {"$ref": "#/$defs/ToolPackageDefinition"},
                    "materials": {"type": "array", "maxItems": 8, "items": {"$ref": "#/$defs/AttachmentMaterial"}},
                    "text_materials": {"type": "array", "maxItems": MAX_TEXT_MATERIALS, "items": {"$ref": "#/$defs/TextMaterial"}},
                    "script_text": {"type": "string", "maxLength": 1024 * 1024},
                    "required_paths": {"type": "array", "maxItems": 4096, "items": identifier},
                    "requirements": {"type": "array", "maxItems": 128, "items": {"$ref": "#/$defs/PackageRequirement"}}}, ["definition"],
                   "保存普通工具的不可执行候选和受管材料。text_materials 声明 UTF8 文本树（128 文件、单文件 1 MiB、合计 4 MiB），可与原附件合并但重复路径拒绝；script_text 仍是 SCRIPT 单入口快捷方式，不覆盖材料。公开定义只含精确 owner binding 与输入输出 schema；不接受任意磁盘路径、handler、shell、权限或审批声明。"),
        "inspect": ({"candidate_id": identifier}, ["candidate_id"], "读取普通工具候选的字节完整性、精确 binding、持久 head/revision 与撤销状态，不授予执行权限。"),
        "prepare": ({"candidate_id": identifier, "version": identifier}, ["candidate_id"],
                    "从原受管候选材料显式准备精确 owner pin 并创建新的不可变候选，不覆盖原候选、不登记或启动。已发布版本须显式新 version。MCP 缺少声明程序字节 pin 时，经原 process.control 有界读取所声明程序和附属 artifacts；不读取隐含依赖、不安装或连接。"),
        "validate": ({"candidate_id": identifier}, ["candidate_id"], "分别核普通工具材料完整、引用解析、真实执行 owner、依赖、D2 精读和已装入目录状态；无 owner 时明确 blocked，不把包完整当作可调用。"),
        "register": ({"candidate_id": identifier, "expected_revision": {"type": "integer", "minimum": 1}}, ["candidate_id"],
                     "将已校验不可变工具版本以精确 revision CAS 登记到原工具 provider，再重载原目录。MCP 显式登记会用现 process.control 初始化并列举精确连接，不调用业务工具；导入和检查不启动。更新须新版本；commit 后 reload 失败保留原 receipt，不重复写。"),
        "unregister": ({"package_id": identifier, "expected_revision": {"type": "integer", "minimum": 1}}, ["package_id", "expected_revision"],
                       "按当前 revision 撤销普通工具 head 并保留候选、历史版本和 tombstone。阻止旧披露发起新调用，不回滚已开始的真实效果。"),
        "import": ({"attachment_id": identifier}, ["attachment_id"], "从当前对话精确 ZIP 附件导入普通工具的 inert 材料候选；不登记、安装依赖、连接服务、启动进程或复制凭据。"),
        "export": ({"candidate_id": identifier}, ["candidate_id"], "将普通工具不可变候选完整导出为受管 ZIP 附件。包含非敏感定义、声明材料与依赖，不携带本机执行接纳、权限或秘密。"),
    }
    return tuple(CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=f"beichen.tools.{action}_package", llm_name=f"beichen_tools_{action}_package",
            description=description, package_id=AUTHORED_PACKAGE_ID, behavior_path=AUTHORED_BEHAVIOR_PATH,
            input_schema={"type": "object", "properties": properties, "required": required,
                          "additionalProperties": False, "$defs": definitions}, output_schema={"type": "object"}, strict=False,
            side_effect=CapabilitySideEffect.READ if action in {"inspect", "validate"} else CapabilitySideEffect.WRITE,
            canonical_action_ref=None if action in {"inspect", "validate"} else "workspace.write",
        ), handler=ToolPackageAuthorHandler(author, action),
    ) for action, (properties, required, description) in actions.items())
