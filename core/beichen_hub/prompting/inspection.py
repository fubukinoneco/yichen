from __future__ import annotations

import json

from ..contracts import (
    ControlMode,
    InvocationId,
    PromptInspectionKind,
    PromptInspectionRequest,
    PromptModuleId,
    PromptSnapshot,
    RunId,
    SnapshotId,
)
from ..errors import (
    HUB_PROMPT_INSPECTION_NOT_FOUND,
    HubRuntimeError,
)
from .snapshot_store import PromptSnapshotRepository


class PromptCommandParser:
    _FULL_COMMANDS = {
        "查询当前提示词",
        "查看当前提示词",
        "/prompt",
        "/prompt current",
    }
    _ORDER_COMMANDS = {
        "查看提示词顺序",
        "查询提示词顺序",
        "/prompt order",
    }

    def parse(self, value: str) -> PromptInspectionRequest | None:
        command = value.strip()
        if command in self._FULL_COMMANDS:
            return PromptInspectionRequest(
                kind=PromptInspectionKind.FULL
            )
        if command in self._ORDER_COMMANDS:
            return PromptInspectionRequest(
                kind=PromptInspectionKind.ORDER
            )
        prefixes = ("/prompt module ", "查看提示词模块 ", "查询提示词模块 ")
        for prefix in prefixes:
            if command.startswith(prefix):
                name = command[len(prefix) :].strip()
                try:
                    module_id = PromptModuleId(name)
                except ValueError:
                    return None
                return PromptInspectionRequest(
                    kind=PromptInspectionKind.MODULE,
                    module_id=module_id,
                )
        return None


class PromptInspectionService:
    requires_privileged_caller = True

    def __init__(
        self,
        repository: PromptSnapshotRepository,
    ) -> None:
        self._repository = repository

    def inspect(
        self,
        request: PromptInspectionRequest,
        *,
        snapshot_id: SnapshotId | None = None,
        run_id: RunId | None = None,
        invocation_id: InvocationId | None = None,
    ) -> str:
        snapshot = self._select_snapshot(
            snapshot_id=snapshot_id,
            run_id=run_id,
            invocation_id=invocation_id,
        )
        if request.kind == PromptInspectionKind.ORDER:
            return self._render_order(snapshot)
        if request.kind == PromptInspectionKind.MODULE:
            return self._render_module(snapshot, request.module_id)
        return self._render_full(snapshot)

    def inspect_scoped(
        self,
        request: PromptInspectionRequest,
        *,
        control_mode: ControlMode,
        current_run_id: RunId,
        snapshot_id: SnapshotId | None = None,
        invocation_id: InvocationId | None = None,
    ) -> str:
        snapshot = self._select_snapshot(
            snapshot_id=snapshot_id,
            run_id=None,
            invocation_id=invocation_id,
        )
        if snapshot.run_id != current_run_id:
            raise HubRuntimeError(
                HUB_PROMPT_INSPECTION_NOT_FOUND,
                "Only the current run prompt snapshot can be inspected.",
            )
        if control_mode == ControlMode.PROJECT:
            if request.kind == PromptInspectionKind.ORDER:
                return self._render_order(snapshot)
            if request.kind == PromptInspectionKind.MODULE:
                return self._render_module(snapshot, request.module_id)
            return self._render_full(snapshot)
        return self._render_limited(snapshot, request)

    def _select_snapshot(
        self,
        *,
        snapshot_id: SnapshotId | None,
        run_id: RunId | None,
        invocation_id: InvocationId | None,
    ) -> PromptSnapshot:
        selectors = sum(
            value is not None
            for value in (snapshot_id, run_id, invocation_id)
        )
        if selectors > 1:
            raise ValueError("only one prompt snapshot selector is allowed")
        snapshot: PromptSnapshot | None
        try:
            if snapshot_id is not None:
                snapshot = self._repository.get(snapshot_id)
            elif run_id is not None:
                snapshot = self._repository.latest_for_run(run_id)
            elif invocation_id is not None:
                snapshot = self._repository.get_for_invocation(
                    invocation_id
                )
            else:
                snapshot = self._repository.latest()
        except KeyError as exc:
            raise HubRuntimeError(
                HUB_PROMPT_INSPECTION_NOT_FOUND,
                "The requested prompt snapshot was not found.",
            ) from exc
        if snapshot is None:
            raise HubRuntimeError(
                HUB_PROMPT_INSPECTION_NOT_FOUND,
                "The requested prompt snapshot was not found.",
            )
        return snapshot

    @staticmethod
    def _render_order(snapshot: PromptSnapshot) -> str:
        return "\n".join(
            (
                f"{module.order}: {module.module_id.value} "
                f"(enabled={str(module.enabled).lower()}, "
                f"sources={','.join(module.sources)})"
            )
            for module in snapshot.modules
        )

    @staticmethod
    def _render_module(
        snapshot: PromptSnapshot,
        module_id: PromptModuleId | None,
    ) -> str:
        if module_id is None:
            raise ValueError("module inspection requires module_id")
        for module in snapshot.modules:
            if module.module_id == module_id:
                return (
                    f"name={module.module_id.value}\n"
                    f"order={module.order}\n"
                    f"enabled={str(module.enabled).lower()}\n"
                    f"sources={','.join(module.sources)}\n"
                    f"{module.rendered_block}"
                )
        raise HubRuntimeError(
            HUB_PROMPT_INSPECTION_NOT_FOUND,
            "The requested prompt module was not found.",
        )

    def _render_full(self, snapshot: PromptSnapshot) -> str:
        module_details = "\n\n".join(
            self._render_module(snapshot, module.module_id)
            for module in snapshot.modules
        )
        messages = json.dumps(
            self._inspection_messages(snapshot),
            ensure_ascii=False,
            indent=2,
        )
        return (
            f"snapshot_id={snapshot.snapshot_id}\n"
            f"run_id={snapshot.run_id}\n"
            f"invocation_id={snapshot.invocation_id}\n"
            f"work_mode_id={snapshot.work_mode_id}\n\n"
            f"{module_details}\n\n"
            f"FINAL MESSAGES\n{messages}"
        )

    @staticmethod
    def _render_limited(
        snapshot: PromptSnapshot,
        request: PromptInspectionRequest,
    ) -> str:
        modules = snapshot.modules
        if request.kind == PromptInspectionKind.MODULE:
            modules = [
                module
                for module in modules
                if module.module_id == request.module_id
            ]
            if not modules:
                raise HubRuntimeError(
                    HUB_PROMPT_INSPECTION_NOT_FOUND,
                    "The requested prompt module was not found.",
                )
        lines = [
            f"snapshot_id={snapshot.snapshot_id}",
            f"run_id={snapshot.run_id}",
            f"control_mode={snapshot.control_mode.value}",
            "workspace_limited=true",
        ]
        for module in modules:
            lines.append(
                f"{module.order}: {module.module_id.value} "
                f"title={module.title} "
                f"enabled={str(module.enabled).lower()} "
                f"characters={len(module.rendered_content)}"
            )
        return "\n".join(lines)

    @staticmethod
    def _inspection_messages(
        snapshot: PromptSnapshot,
    ) -> list[dict[str, object]]:
        result: list[dict[str, object]] = []
        for message in snapshot.messages:
            parts: list[dict[str, object]] = []
            for part in message.content:
                if part.type == "text":
                    parts.append({"type": "text", "text": part.text})
                    continue
                media = part.media
                sources = []
                if media is not None:
                    for source in media.sources:
                        value = source.value
                        if source.kind.value == "base64":
                            value = (
                                f"<inline base64 omitted; "
                                f"characters={len(source.value)}>"
                            )
                        sources.append(
                            {
                                "kind": source.kind.value,
                                "value": value,
                                "provider": source.provider,
                            }
                        )
                parts.append(
                    {
                        "type": part.type,
                        "asset_id": media.asset_id if media else None,
                        "filename": media.filename if media else None,
                        "sources": sources,
                    }
                )
            result.append({"role": message.role, "content": parts})
        return result
