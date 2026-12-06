from __future__ import annotations

import json
import os
from pathlib import Path
from typing import TYPE_CHECKING, Any
from collections.abc import Callable, Iterable

from core.browser_security.local_document import presentation_schema
from ...contracts import (
    CapabilityDefinition,
    CapabilityFailurePolicy,
    CapabilitySideEffect,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    ControlMode,
)
from ..provider import CapabilityHandlerResult, CapabilityRegistration, ToolExecutionContext
from ...contracts.capability import (
    HOST_COMMAND_CAPABILITIES,
    TERMINAL_CAPABILITIES,
    TERMINAL_HOST_CAPABILITY,
    TERMINAL_SANDBOX_CAPABILITY,
    TOOL_RESULT_INLINE_MAX_BYTES,
)
from ...errors import HUB_ENGINEERING_PROCESS_FAILED, HubRuntimeError
from .directory_access import EngineeringDirectoryAccess
from .commands import EngineeringCommandService
from .config import (
    EngineeringConfig,
    EngineeringConfigStore,
)
from .documents import EngineeringDocumentService, document_registrations
from .filesystem import EngineeringFileService
from .local_document import capture_manifest
from .policy import EngineeringResourcePolicy, ResourceBoundEngineeringGuard, SensitiveEngineeringWriteGuard
from .process import ControlledProcessRunner
from .scope import EngineeringScopeResolver
from .search import EngineeringSearchService
from .test_profiles import EngineeringTestService

if TYPE_CHECKING:
    from .host_profiles import WindowsHostProfileService


_OBJECT_OUTPUT_SCHEMA = {"type": "object"}
_PATH_PROPERTY = {"type": "string", "minLength": 1, "maxLength": 4096}
_REVISION_PROPERTY = {"type": "string", "pattern": "^[a-f0-9]{64}$", "minLength": 64, "maxLength": 64}


def _model_file_result(result: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in result.items() if key != "sha256"}


def _model_directory_page(page: dict[str, Any]) -> dict[str, Any]:
    encode = json.JSONEncoder(ensure_ascii=False, separators=(",", ":")).encode
    if len(encode(page).encode("utf-8")) <= TOOL_RESULT_INLINE_MAX_BYTES:
        return page

    # A summarized page hides the cursor needed to request the remaining rows.
    entries = []
    offset = page["offset"]
    bounded = {
        **page,
        "entries": entries,
        "next_offset": max(1000, offset + len(page["entries"])),  # Reserve at least the width of null.
        "outcome": "limit_exceeded",
        "limit_reached": True,
        "truncation_reason": "page_byte_limit",
    }
    remaining = TOOL_RESULT_INLINE_MAX_BYTES - len(encode(bounded).encode("utf-8"))
    for row in page["entries"]:
        row_bytes = len(encode(row).encode("utf-8")) + bool(entries)
        if row_bytes > remaining:
            break
        remaining -= row_bytes
        entries.append(row)
    bounded["next_offset"] = offset + len(entries) if entries else None
    return bounded


class _ListDirectoryHandler:
    def __init__(self, service: EngineeringFileService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        page = self.service.list_directory(
            path=str(arguments.get("path", ".")),
            offset=int(arguments.get("offset", 0)),
            limit=int(arguments.get("limit", 100)),
            control_mode=context.control_mode,
            cancellation_check=context.is_cancelled,
        )
        return _model_directory_page(page)


class _ReadTextHandler:
    def __init__(self, service: EngineeringFileService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self.service.read_text(
            path=str(arguments["path"]),
            start_line=int(arguments.get("start_line", 1)),
            max_lines=int(arguments.get("max_lines", 500)),
            control_mode=context.control_mode,
            include_sha256=False,
        )


class _FileExchangeHandler:
    def __init__(self, service: EngineeringFileService, operation: str, defaults: dict[str, Any]) -> None:
        self.service = service
        self.operation = operation
        self.defaults = defaults

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        return getattr(self.service, self.operation)(
            **{**self.defaults, **arguments}, control_mode=context.control_mode,
        )


class _PresentDocumentHandler:
    def __init__(self, resolver: EngineeringScopeResolver) -> None:
        self.resolver = resolver

    def execute(self, arguments, context):
        if context.begin_effect() is not None:
            raise HubRuntimeError("HUB-ENGINEERING-DOCUMENT-UNAVAILABLE", "Local preview is not authorized.")
        return self.resolver.directory_access.present_native_document(context,
            lambda: capture_manifest(self.resolver, arguments, context))


class _WriteTextHandler:
    def __init__(self, service: EngineeringFileService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return _model_file_result(self.service.write_text_current(
            path=str(arguments["path"]),
            content=str(arguments["content"]),
            create_parents=bool(arguments.get("create_parents", False)),
            control_mode=context.control_mode,
        ))


class _ReplaceTextHandler:
    def __init__(self, service: EngineeringFileService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return _model_file_result(self.service.replace_text_current(
            path=str(arguments["path"]),
            replacements=list(arguments["replacements"]),
            control_mode=context.control_mode,
        ))


class _RevisionEditHandler:
    def __init__(self, service: EngineeringFileService, *, read: bool) -> None:
        self.service, self.read = service, read

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        if self.read:
            result = self.service.read_text_snapshot(path=arguments["path"], control_mode=context.control_mode)
        else:
            EngineeringDocumentService._validate_revision(arguments["expected_revision"])
            result = self.service.write_text(path=arguments["path"], content=arguments["content"],
                expected_sha256=arguments["expected_revision"], create_parents=False, control_mode=context.control_mode)
        return {**_model_file_result(result), "revision": result["sha256"]}


class _SearchPathsHandler:
    def __init__(self, service: EngineeringSearchService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self.service.search_paths(
            root=str(arguments.get("root", ".")),
            pattern=str(arguments["pattern"]),
            kind=str(arguments.get("kind", "any")),
            limit=int(arguments.get("limit", 200)),
            control_mode=context.control_mode,
            max_depth=arguments.get("max_depth"),
            cancellation_check=context.is_cancelled,
        )


class _SearchTextHandler:
    def __init__(self, service: EngineeringSearchService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self.service.search_text(
            root=str(arguments.get("root", ".")),
            text=str(arguments["text"]),
            case_sensitive=bool(arguments.get("case_sensitive", True)),
            file_globs=list(arguments.get("file_globs", ["**/*"])),
            limit=int(arguments.get("limit", 200)),
            control_mode=context.control_mode,
            cancellation_check=context.is_cancelled,
        )


class _CommandHandler:
    def __init__(self, service: EngineeringCommandService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self.service.run(
            str(arguments["command_profile"]),
            dict(arguments.get("parameters", {})),
            context,
        )

    def execute_mxc(self, arguments, context, authorize_workspace_write):
        return self.service.run(str(arguments["command_profile"]), dict(arguments.get("parameters", {})),
                                context, authorize_workspace_write=authorize_workspace_write)


class _TestHandler:
    def __init__(self, service: EngineeringTestService) -> None:
        self.service = service

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self.service.run(
            str(arguments["test_profile"]),
            dict(arguments.get("parameters", {})),
            context,
        )


class _ScopedEngineeringHandler:
    def __init__(self, registration: CapabilityRegistration, resolver: EngineeringScopeResolver,
                 resources: EngineeringResourcePolicy, host_profile: WindowsHostProfileService | None) -> None:
        self.registration = registration
        self.resolver = resolver
        self.resources = resources
        self.host_profile = host_profile

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        request = getattr(context, "current_execution_request", None)
        if request is not None and (
            request.execution_id != context.current_execution_id
            or request.run_id != context.run_id or request.invocation_id != context.invocation_id
            or request.capability_id != self.registration.definition.capability_id
            or request.arguments != arguments
        ):
            request = None
        with self.resolver.operation(context, process=self.registration.definition.side_effect == CapabilitySideEffect.PROCESS,
            resource_check=lambda: self.resources.require_write(request, self.registration.definition, context)) as use:
            handler = self.registration.handler
            capability_id = self.registration.definition.capability_id
            if capability_id in TERMINAL_CAPABILITIES or (
                capability_id in HOST_COMMAND_CAPABILITIES and arguments.get("execution") == "unsandboxed"
            ):
                if self.host_profile is None or request is None:
                    raise HubRuntimeError(HUB_ENGINEERING_PROCESS_FAILED, "No approved Windows host command was started.",
                        details={"outcome": "not_started", "disposition": "no_effect"})
                result = self.host_profile.execute(arguments, context)
            elif isinstance(handler, _CommandHandler):
                from .mxc_profiles import MxcProfileService

                if isinstance(handler.service, MxcProfileService):
                    def authorize_workspace_write():
                        try:
                            self.resources.require_write(request, self.registration.definition, context)
                        except HubRuntimeError:
                            return False
                        return True

                    result = handler.execute_mxc(arguments, context, authorize_workspace_write)
                else:
                    result = handler.execute(arguments, context)
            else:
                result = handler.execute(arguments, context)
            payload = result.output if isinstance(result, CapabilityHandlerResult) else result
            successful = not isinstance(payload, dict) or (
                payload.get("passed") is not False
                and payload.get("exit_code", 0) == 0
                and payload.get("status") not in {"failed", "denied", "cancelled", "blocked", "rejected", "skipped", "unknown", "uncertain", "pending", "queued"})
            self.resolver.directory_access.finish_use(use, successful=successful)
            return result


class _DirectoryAccessHandler:
    def __init__(self, resolver: EngineeringScopeResolver) -> None:
        self.resolver = resolver

    def evaluate(self, request, definition, context) -> CapabilityPolicyDecision:
        del definition
        for field in ("necessity", "planned_operations", "risks_and_boundaries"):
            if not request.arguments[field].strip():
                raise HubRuntimeError("HUB-ENGINEERING-ROOT-REQUEST-INVALID", "Explain necessity, planned operations and risk boundaries before requesting access.")
        write = request.arguments.get("access", "read") == "read_write"
        root = self.resolver.directory_root(request.arguments["root"], write=write)
        self.resolver.directory_access.require_authority(context, write=write)
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code="HUB-ENGINEERING-ROOT-APPROVAL-REQUIRED",
            message="Directory access needs reviewed native core-administrator approval.",
            confirmation_subject=f"Directory {root}; access={'read/write' if write else 'read only'}; idle expiry=10 minutes; {request.arguments['necessity']}; {request.arguments['planned_operations']}; {request.arguments['risks_and_boundaries']}")

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        write = arguments.get("access", "read") == "read_write"
        root = self.resolver.directory_root(arguments["root"], write=write)
        return self.resolver.directory_access.prepare(context, root, write=write)


class EngineeringCapabilityProvider:
    provider_id = "beichen.engineering"

    def __init__(
        self,
        *,
        config: EngineeringConfig | None = None,
        config_dir: str | None = None,
        project_root: str | None = None,
        workspace_root: str | None = None,
        additional_roots: Callable[[], Iterable[str]] | None = None,
        artifact_root: str | None = None,
        directory_access: EngineeringDirectoryAccess | None = None,
        native_command_runtime: tuple[Path | None, tuple[Path, ...]] | None = None,
    ) -> None:
        self.config = config or EngineeringConfigStore(config_dir).load()
        self.resolver = EngineeringScopeResolver(
            self.config,
            project_root=project_root,
            workspace_root=workspace_root,
            additional_roots=additional_roots,
            directory_access=directory_access,
        )
        self.files = EngineeringFileService(self.resolver, self.config, artifact_root=artifact_root)
        self.documents = EngineeringDocumentService(self.files)
        self.search = EngineeringSearchService(self.resolver, self.config)
        self.runner = ControlledProcessRunner(self.config)
        self.commands = EngineeringCommandService(
            self.resolver,
            self.runner,
            self.config,
        )
        self.tests = EngineeringTestService(
            self.resolver,
            self.runner,
            self.config,
        )
        self.host_profiles: dict[str, WindowsHostProfileService] = {}
        if native_command_runtime is not None:
            from .host_profiles import WindowsHostProfileService, WindowsSandboxTerminalService, WindowsTerminalService
            from .mxc_profiles import MxcProfileService

            resource_root, protected = native_command_runtime
            self.commands = MxcProfileService(self.config, data_root=self.resolver.project_root,
                resource_root=resource_root, protected_roots=protected, test_profiles=False)
            self.tests = MxcProfileService(self.config, data_root=self.resolver.project_root,
                resource_root=resource_root, protected_roots=protected, test_profiles=True)
            self.host_profiles = {
                capability_id: WindowsHostProfileService(self.config, data_root=self.resolver.project_root,
                    resource_root=resource_root, protected_roots=protected, test_profiles=test_profiles)
                for capability_id, test_profiles in (("engineering.command.run", False), ("engineering.test.run", True))
            }
            if os.name == "nt":
                self.host_profiles[TERMINAL_HOST_CAPABILITY] = WindowsTerminalService(self.config, resource_root)
                self.host_profiles[TERMINAL_SANDBOX_CAPABILITY] = WindowsSandboxTerminalService(
                    self.config, data_root=self.resolver.project_root, resource_root=resource_root, protected_roots=protected)
        self.sensitive_write_guard = SensitiveEngineeringWriteGuard(
            self.resolver
        )
        self.resource_policy = EngineeringResourcePolicy(self.resolver)

    def bind_resource_policy(self, policy) -> None:
        self.resource_policy.bind(policy)

    def load(self) -> tuple[CapabilityRegistration, ...]:
        file_modes = (ControlMode.WORKSPACE, ControlMode.PROJECT)
        project_mode = (ControlMode.PROJECT,)
        directory_handler = _DirectoryAccessHandler(self.resolver)
        registrations = (
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.request_root_access", llm_name="engineering_request_root_access",
                    description="Request a specific existing directory and its descendants. Default read-only; read_write needs explicit approval. Explain a larger parent scope when necessary. Self-review then native core approval is required; successful in-scope use renews its 10-minute idle lease within the same caller/conversation/runtime generation. Restart revokes it.",
                    input_schema={"type":"object", "properties":{
                        "root":_PATH_PROPERTY, "access":{"type":"string","enum":["read","read_write"],"default":"read"},
                        **{name:{"type":"string","minLength":1,"maxLength":1024}
                           for name in ("necessity","planned_operations","risks_and_boundaries")}},
                        "required":["root","necessity","planned_operations","risks_and_boundaries"],"additionalProperties":False},
                    output_schema=_OBJECT_OUTPUT_SCHEMA, strict=False, side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                    allowed_control_modes=file_modes,
                ), handler=directory_handler, guard=directory_handler),
            *document_registrations(self.documents, self.sensitive_write_guard),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.list_directory",
                    llm_name="engineering_fs_list_directory",
                    description=(
                        "按文件系统顺序分页列出受管工作根或当前已授权目录的直接子项，不递归。"
                        "有 next_offset 才续页；时间截断不代表目录已列完。目录变化时重新从第一页列。"
                        "后续调用将 query_relative_path 拼接到本次输入的目录并重新校验权限。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "path": _PATH_PROPERTY,
                            "offset": {
                                "type": "integer",
                                "minimum": 0,
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 10000,
                            },
                        },
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=file_modes,
                ),
                handler=_ListDirectoryHandler(self.files),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.read_text",
                    llm_name="engineering_fs_read_text",
                    description=(
                        "分页读取受管工作根或当前已授权路径的 UTF-8 文本。"
                        "有单行和每页大小上限，不保证可读任意 JSON/JSONL。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "path": _PATH_PROPERTY,
                            "start_line": {
                                "type": "integer",
                                "minimum": 1,
                            },
                            "max_lines": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 10000,
                            },
                        },
                        "required": ["path"],
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=file_modes,
                ),
                handler=_ReadTextHandler(self.files),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.search_paths",
                    llm_name="engineering_fs_search_paths",
                    description=(
                        "在受管工作根或当前已授权目录内按相对 glob 查找文件或目录。"
                        "知道文件路径时直接读取；知道目录时直接列出，或用 max_depth 限定搜索层数（1 为当前目录）。"
                        "截断时不能判定整个范围无匹配；后续路径用输入根拼接 query_relative_path。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "root": _PATH_PROPERTY,
                            "pattern": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 1024,
                            },
                            "kind": {
                                "type": "string",
                                "enum": ["any", "file", "directory"],
                            },
                            "max_depth": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 64,
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 10000,
                            },
                        },
                        "required": ["pattern"],
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=file_modes,
                ),
                handler=_SearchPathsHandler(self.search),
            ),
            *self._file_exchange_registrations(file_modes),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.search_text",
                    llm_name="engineering_fs_search_text",
                    description=(
                        "在受管工作根或当前已授权目录内搜索 UTF-8 文件。"
                        "截断时范围未查完；后续路径用输入根拼接 query_relative_path。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "root": _PATH_PROPERTY,
                            "text": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 4096,
                            },
                            "case_sensitive": {"type": "boolean"},
                            "file_globs": {
                                "type": "array",
                                "items": {
                                    "type": "string",
                                    "minLength": 1,
                                    "maxLength": 1024,
                                },
                                "maxItems": 50,
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 10000,
                            },
                        },
                        "required": ["text"],
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=file_modes,
                ),
                handler=_SearchTextHandler(self.search),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.write_text",
                    llm_name="engineering_fs_write_text",
                    description=(
                        "新建或原子覆盖 UTF-8 文件；覆盖前由宿主绑定现有文件的当前状态。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "path": _PATH_PROPERTY,
                            "content": {"type": "string"},
                            "create_parents": {"type": "boolean"},
                        },
                        "required": ["path", "content"],
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.WRITE,
                    allowed_control_modes=file_modes,
                ),
                handler=_WriteTextHandler(self.files),
                guard=self.sensitive_write_guard,
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.fs.replace_text",
                    llm_name="engineering_fs_replace_text",
                    description=(
                        "精确替换文本并原子保存；宿主先绑定当前文件，再核验每项预期匹配次数。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "path": _PATH_PROPERTY,
                            "replacements": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": 100,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "old": {
                                            "type": "string",
                                            "minLength": 1,
                                        },
                                        "new": {"type": "string"},
                                        "expected_count": {
                                            "type": "integer",
                                            "minimum": 1,
                                        },
                                    },
                                    "required": [
                                        "old",
                                        "new",
                                        "expected_count",
                                    ],
                                    "additionalProperties": False,
                                },
                            },
                        },
                        "required": [
                            "path",
                            "replacements",
                        ],
                        "additionalProperties": False,
                    },
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.WRITE,
                    allowed_control_modes=file_modes,
                ),
                handler=_ReplaceTextHandler(self.files),
                guard=self.sensitive_write_guard,
            ),
            *self._revision_edit_registrations(file_modes),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.command.run",
                    llm_name="engineering_command_run",
                    canonical_action_ref="process.control",
                    description=(
                        "不经过 shell 执行一个只读 Git 命令配置，仅支持 git_status、git_diff、git_log、git_show。"
                        + ("默认沙盒；仅显式 execution=unsandboxed 可请求以当前 Windows 用户权限执行，须本机批准，不会自动回退。"
                           if self.host_profiles else "")
                    ),
                    input_schema=self._command_schema(bool(self.host_profiles)),
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.PROCESS,
                    failure_policy=CapabilityFailurePolicy.STOP,
                    timeout_seconds=(
                        self.config.command_timeout_seconds + 10
                    ),
                    allowed_control_modes=project_mode,
                ),
                handler=_CommandHandler(self.commands),
                guard=self.host_profiles.get("engineering.command.run"),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="engineering.test.run",
                    llm_name="engineering_test_run",
                    canonical_action_ref="process.control",
                    description=(
                        "不经过 shell 执行受控测试配置：pytest、ruff、mypy、compileall 或 full。测试可能创建工程缓存。"
                        + ("默认沙盒；仅显式 execution=unsandboxed 可请求以当前 Windows 用户权限执行，须本机批准，不会自动回退。"
                           if self.host_profiles else "")
                    ),
                    input_schema=self._test_schema(bool(self.host_profiles)),
                    output_schema=_OBJECT_OUTPUT_SCHEMA,
                    strict=False,
                    side_effect=CapabilitySideEffect.PROCESS,
                    failure_policy=CapabilityFailurePolicy.STOP,
                    timeout_seconds=(
                        self.config.full_test_timeout_seconds + 10
                    ),
                    allowed_control_modes=project_mode,
                ),
                handler=_TestHandler(self.tests),
                guard=self.host_profiles.get("engineering.test.run"),
            ),
        )
        if self.resolver.directory_access.has_native_document_presenter():
            registrations += (
                CapabilityRegistration(
                    definition=CapabilityDefinition(
                        capability_id="engineering.fs.present_html", llm_name="engineering_present_html",
                        description=("只在北辰当前本机会话侧栏展示明确要交付的生成 HTML，不用于普通研究。"
                                     "逐个列出必要的同目录 CSS、经典 JS、PNG、JPEG、WebP；页面无外网和目录权限。"
                                     "使用 addEventListener，不用内联事件属性；不要重复提交结果未知的请求。"),
                        input_schema=presentation_schema(require_sha256=False), output_schema=_OBJECT_OUTPUT_SCHEMA,
                        strict=False, side_effect=CapabilitySideEffect.EXTERNAL, allowed_control_modes=file_modes,
                    ),
                    handler=_PresentDocumentHandler(self.resolver),
                ),
            )
        for capability_id in (TERMINAL_SANDBOX_CAPABILITY, TERMINAL_HOST_CAPABILITY):
            terminal = self.host_profiles.get(capability_id)
            if terminal is None:
                continue
            from .host_profiles import TERMINAL_TIMEOUT_SECONDS

            sandboxed = capability_id == TERMINAL_SANDBOX_CAPABILITY
            properties = {"cwd": _PATH_PROPERTY, "command": {"type": "string", "minLength": 1, "maxLength": 8000}}
            if sandboxed:
                properties["access"] = {"type": "string", "enum": ["read", "write"], "default": "read"}
            registrations += (CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id=capability_id,
                    llm_name="engineering_terminal_run_sandboxed" if sandboxed else "engineering_terminal_run",
                    canonical_action_ref="process.control",
                    description=(
                        "在北辰私有沙盒中运行内置 PowerShell 7。优先用于无需宿主访问的命令。"
                        "cwd 是相对私有目录的路径，省略时使用该目录；access 默认只读。"
                        "不访问网络，不继承项目或 Skill 授权。此批准不适用于非沙盒终端。" if sandboxed else
                        "在当前受验证的本机北辰会话，以普通 Windows 用户身份运行一条 PowerShell 7 命令。"
                        "仅限当前北辰核心管理员授权或本机核心管理员批准；批准后同会话、同工作目录、同解释器闲置五分钟到期。"
                        "非沙盒、不提权，能访问工作目录之外的文件。需传绝对工作目录和完整命令。"
                        "不借用 Skill 或目录授权，不启动交互会话，不将未知结果自动重试。"
                    ),
                    input_schema={"type": "object", "properties": properties,
                        "required": ["command"] if sandboxed else ["cwd", "command"], "additionalProperties": False},
                    output_schema=_OBJECT_OUTPUT_SCHEMA, strict=False, side_effect=CapabilitySideEffect.PROCESS,
                    timeout_seconds=TERMINAL_TIMEOUT_SECONDS + 20, allowed_control_modes=file_modes,
                    failure_policy=CapabilityFailurePolicy.STOP,
                ), handler=terminal, guard=terminal),)
        return tuple(CapabilityRegistration(definition=item.definition,
            handler=_ScopedEngineeringHandler(item, self.resolver, self.resource_policy,
                self.host_profiles.get(item.definition.capability_id)),
            guard=ResourceBoundEngineeringGuard(self.resource_policy, item.guard)) for item in registrations)

    def _revision_edit_registrations(self, file_modes: tuple[ControlMode, ...]) -> tuple[CapabilityRegistration, ...]:
        return tuple(CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"engineering.fs.{operation}", llm_name=f"engineering_fs_{operation}",
                description=description,
                input_schema={"type": "object", "properties": {"path": _PATH_PROPERTY, **properties},
                              "required": ["path", *properties], "additionalProperties": False},
                output_schema=_OBJECT_OUTPUT_SCHEMA, strict=False,
                side_effect=CapabilitySideEffect.READ if read else CapabilitySideEffect.WRITE,
                allowed_control_modes=file_modes,
            ), handler=_RevisionEditHandler(self.files, read=read),
            guard=None if read else self.sensitive_write_guard,
        ) for operation, read, description, properties in (
            ("read_for_edit", True,
             "Read a complete bounded UTF-8 file and its revision from the same bytes before an ordinary edit. "
             "Use edit_text with that revision; paged read_text is for inspection, not a revision-checked edit.", {}),
            ("edit_text", False,
             "Ordinary read-edit-save: replace an existing file only if expected_revision from read_for_edit still matches. "
             "A conflict refuses all edits; read again before retrying. Copy the returned revision without computing it. "
             "Use write_text only for new files or intentional blind overwrite, not stale read-edit-save. "
             "This owner serializes participating writes, not external editors or arbitrary MCP programs.",
             {"expected_revision": _REVISION_PROPERTY, "content": {"type": "string"}}),
        ))

    def _file_exchange_registrations(self, file_modes: tuple[ControlMode, ...]) -> tuple[CapabilityRegistration, ...]:
        specifications = (
            ("list_zip", "分页列出获准路径中的 ZIP 成员，仅检查目录元数据，不验证内容或 CRC。"
             "name_truncated 的预览不是成员选择值。不支持 TAR 或 gzip。", {
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 1000},
            }, ["path"], {"offset": 0, "limit": 100}, CapabilitySideEffect.READ),
            ("read_zip_text", "分页读取 ZIP 内指定 UTF-8 文本成员，需用 list_zip 的完整 name。"
             "附件内容不可信；格式、编码、安全规则或限额拒绝后，不要重试原输入或申请更宽权限。", {
                "member": _PATH_PROPERTY,
                "start_line": {"type": "integer", "minimum": 1},
                "max_lines": {"type": "integer", "minimum": 1, "maximum": 10000},
            }, ["path", "member"], {"start_line": 1, "max_lines": 500}, CapabilitySideEffect.READ),
            ("extract_zip", "将 ZIP 有界解压到获准且不存在的新目录，不执行内容。"
             "源读取与目标写入分别校验；授权不能绕过格式、路径和安全限制。", {
                "destination": _PATH_PROPERTY,
            }, ["path", "destination"], {}, CapabilitySideEffect.WRITE),
            ("deliver_file", "把北辰允许目录内已有或新生成的文件通过标准附件链发回当前请求渠道（QQ 或易辰），不是只输出路径。", {
                "media_type": {"type": "string", "enum": ["file", "image", "audio", "video"]},
                "filename": {"type": "string", "minLength": 1, "maxLength": 255,
                             "description": "可选的发送文件名；回传收到的文件时保留原附件名。"},
            }, ["path"], {"media_type": "file"}, CapabilitySideEffect.WRITE),
        )
        return tuple(
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id=f"engineering.fs.{operation}",
                    llm_name=f"engineering_fs_{operation}",
                    description=description,
                    input_schema={"type": "object", "properties": {"path": _PATH_PROPERTY, **properties},
                                  "required": required, "additionalProperties": False},
                    output_schema=_OBJECT_OUTPUT_SCHEMA, strict=False,
                    side_effect=side_effect, allowed_control_modes=file_modes,
                ),
                handler=_FileExchangeHandler(self.files, operation, defaults),
            )
            for operation, description, properties, required, defaults, side_effect in specifications
        )

    @staticmethod
    def _command_schema(windows_host: bool = False) -> dict[str, Any]:
        return {
            "type": "object",
            "properties": {
                **_execution_property(windows_host),
                "command_profile": {
                    "type": "string",
                    "enum": [
                        "git_status",
                        "git_diff",
                        "git_log",
                        "git_show",
                    ],
                },
                "parameters": {
                    "type": "object",
                    "properties": {
                        "include_untracked": {"type": "boolean"},
                        "staged": {"type": "boolean"},
                        "context_lines": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 20,
                        },
                        "revision": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 128,
                        },
                        "paths": {
                            "type": "array",
                            "items": _PATH_PROPERTY,
                            "maxItems": 100,
                        },
                        "max_count": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 100,
                        },
                        "path": _PATH_PROPERTY,
                    },
                    "additionalProperties": False,
                },
            },
            "required": ["command_profile"],
            "additionalProperties": False,
        }

    @staticmethod
    def _test_schema(windows_host: bool = False) -> dict[str, Any]:
        return {
            "type": "object",
            "properties": {
                **_execution_property(windows_host),
                "test_profile": {
                    "type": "string",
                    "enum": [
                        "pytest",
                        "ruff",
                        "mypy",
                        "compileall",
                        "full",
                    ],
                },
                "parameters": {
                    "type": "object",
                    "properties": {
                        "targets": {
                            "type": "array",
                            "items": _PATH_PROPERTY,
                            "maxItems": 100,
                        },
                        "max_failures": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 100,
                        },
                        "stop_on_failure": {"type": "boolean"},
                    },
                    "additionalProperties": False,
                },
            },
            "required": ["test_profile"],
            "additionalProperties": False,
        }


def _execution_property(windows_host: bool) -> dict[str, Any]:
    return {"execution": {"type": "string", "enum": ["sandboxed", "unsandboxed"],
                          "default": "sandboxed"}} if windows_host else {}
