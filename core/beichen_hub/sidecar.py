from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import sys
from dataclasses import dataclass, replace
from pathlib import Path
from typing import TYPE_CHECKING, Any, TextIO
from uuid import uuid4
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from core.beichen_hub.sidecar_protocol import (
    SIDECAR_SESSION_TOKEN_ENV,
    SidecarProtocolServer,
)

if TYPE_CHECKING:
    from core.beichen_hub.xingshi_graph.config import XingshiConfig


SIDECAR_BOOTSTRAP_PROTOCOL = "beichen-sidecar-bootstrap.v1"
SIDECAR_SUPERVISED_BOOTSTRAP_PROTOCOL = "beichen-sidecar-bootstrap.v2"
SIDECAR_VERSION = "0.2.5"

_SAFE_BOOTSTRAP_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$")


class SidecarBootstrapError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


@dataclass(frozen=True, slots=True)
class SidecarRoots:
    data_root: Path
    resource_root: Path
    channel_permit_root: Path | None = None
    model_asset_root: Path | None = None
    ocr_runtime_root: Path | None = None
    project_skill_catalog: Path | None = None

    def with_ocr_runtime_root(self, path: str | None) -> SidecarRoots:
        if path is None:
            return self
        from core.llm_core_ocr_worker_bootstrap import checked_runtime_root

        try:
            root = checked_runtime_root(path)
            if any(_contains(other, root) or _contains(root, other)
                   for other in (self.data_root, self.resource_root, self.channel_permit_root, self.model_asset_root)
                   if other is not None):
                raise ValueError("OCR runtime root overlaps another owner")
        except (OSError, RuntimeError, ValueError) as error:
            raise SidecarBootstrapError("sidecar.ocr_runtime_root_invalid") from error
        return replace(self, ocr_runtime_root=root)

    def with_channel_permit_root(self, path: str | None) -> SidecarRoots:
        if path is None:
            return self
        error = "sidecar.channel_permit_root_invalid"
        resolved = _absolute_path(path, error)
        if self.model_asset_root is not None and (
            _contains(self.model_asset_root, resolved)
            or _contains(resolved, self.model_asset_root)
        ):
            raise SidecarBootstrapError("sidecar.model_asset_root_invalid")
        if Path(path) != resolved or any(
            _contains(root, resolved) or _contains(resolved, root)
            for root in (self.data_root, self.resource_root)
        ):
            raise SidecarBootstrapError(error)
        return replace(self, channel_permit_root=resolved)

    def with_model_asset_root(self, path: str | None) -> SidecarRoots:
        if path is None:
            return self
        error = "sidecar.model_asset_root_invalid"
        if (
            not isinstance(path, str)
            or not path
            or "\x00" in path
            or any(
                part in {".", ".."}
                for part in path.replace("\\", "/").split("/")
            )
        ):
            raise SidecarBootstrapError(error)
        try:
            candidate = Path(path)
            if not candidate.is_absolute():
                raise ValueError
            # Screen root-first before resolve; engine checks still govern use.
            missing_bank = False
            for current in reversed((candidate, *candidate.parents)):
                if current.is_symlink():
                    raise ValueError
                try:
                    info = current.lstat()
                except FileNotFoundError:
                    if current != candidate or current.name != "model-assets":
                        raise
                    missing_bank = True
                    break
                if (
                    getattr(info, "st_file_attributes", 0)
                    & stat.FILE_ATTRIBUTE_REPARSE_POINT
                ) or not stat.S_ISDIR(info.st_mode):
                    raise ValueError
            resolved = (
                candidate.parent.resolve(strict=True) / candidate.name
                if missing_bank else candidate.resolve(strict=True)
            )
        except (OSError, ValueError, RuntimeError) as cause:
            raise SidecarBootstrapError(error) from cause
        # Resource nesting is allowed; writable roots must remain separate.
        if any(
            _contains(root, resolved) or _contains(resolved, root)
            for root in (self.data_root, self.channel_permit_root)
            if root is not None
        ):
            raise SidecarBootstrapError(error)
        return replace(self, model_asset_root=resolved)

    @classmethod
    def resolve(cls, data_root: str, resource_root: str) -> SidecarRoots:
        data = _absolute_path(data_root, "sidecar.data_root_invalid")
        resources = _absolute_path(
            resource_root,
            "sidecar.resource_root_invalid",
        )
        if _contains(data, resources) or _contains(resources, data):
            raise SidecarBootstrapError("sidecar.root_overlap")
        return cls(data_root=data, resource_root=resources)

    @classmethod
    def resolve_syntax(cls, data_root: str, resource_root: str) -> SidecarRoots:
        data = _absolute_path_syntax(data_root, "sidecar.data_root_invalid")
        resources = _absolute_path_syntax(
            resource_root,
            "sidecar.resource_root_invalid",
        )
        if _contains(data, resources) or _contains(resources, data):
            raise SidecarBootstrapError("sidecar.root_overlap")
        return cls(data_root=data, resource_root=resources)


def health_check(roots: SidecarRoots) -> dict[str, str]:
    _verify_data_root(roots.data_root)
    _verify_packaged_configuration(roots.resource_root)
    _verify_runtime_dependencies()
    return {
        "protocol": SIDECAR_BOOTSTRAP_PROTOCOL,
        "status": "ready",
        "version": SIDECAR_VERSION,
    }


def main(argv: list[str] | None = None) -> int:
    arguments = list(sys.argv[1:] if argv is None else argv)
    if arguments[:1] == ["--standard-guidance"]:
        from .sequence_protocol.guidance_consumers import main as guidance_main
        return guidance_main(arguments[1:])
    if arguments[:1] == ["--ocr-worker"]:
        from core.llm_core_ocr_worker_bootstrap import worker_main

        return worker_main(arguments[1:])

    parser = argparse.ArgumentParser(prog="beichen-sidecar")
    actions = parser.add_mutually_exclusive_group(required=True)
    actions.add_argument("--health-check", action="store_true")
    actions.add_argument("--verify-packaged-scripts", action="store_true")
    actions.add_argument(
        "--restore-xingshi-notebook",
        action="store_true",
    )
    actions.add_argument("--stdio", action="store_true")
    actions.add_argument("--supervised-stdio", action="store_true")
    parser.add_argument("--data-root", required=True)
    parser.add_argument("--resource-root", required=True)
    parser.add_argument("--channel-permit-root")
    parser.add_argument("--model-asset-root")
    parser.add_argument("--ocr-runtime-root")
    parser.add_argument("--project-skill-catalog")
    parser.add_argument("--worker-mode", choices=("normal", "repair"), default="normal")
    parser.add_argument("--dependency-snapshot")
    parser.add_argument("--incident-id")
    parser.add_argument("--xingshi-notebook-workspace-id")
    parser.add_argument("--xingshi-notebook-restore-id")
    parser.add_argument("--xingshi-notebook-restore-mode")
    parser.add_argument("--xingshi-notebook-expected-chain-sha256")
    parser.add_argument("--xingshi-postgres-restore-receipt-sha256")
    parser.add_argument("--xingshi-legacy-postgres-restore-receipt-sha256")
    arguments = parser.parse_args(argv)
    bootstrap_stage = "arguments"
    result_protocol = (
        SIDECAR_SUPERVISED_BOOTSTRAP_PROTOCOL
        if arguments.supervised_stdio
        else SIDECAR_BOOTSTRAP_PROTOCOL
    )
    try:
        if arguments.model_asset_root is not None:
            if not arguments.supervised_stdio:
                raise SidecarBootstrapError(
                    "sidecar.model_asset_root_requires_supervisor"
                )
            if arguments.worker_mode != "normal":
                raise SidecarBootstrapError("sidecar.model_asset_root_invalid")
        if not arguments.supervised_stdio and (
            arguments.worker_mode != "normal" or arguments.incident_id is not None
        ):
            raise SidecarBootstrapError("sidecar.legacy_mode_arguments_invalid")
        roots = (
            SidecarRoots.resolve_syntax(arguments.data_root, arguments.resource_root)
            if arguments.supervised_stdio
            else SidecarRoots.resolve(arguments.data_root, arguments.resource_root)
        )
        if arguments.channel_permit_root is not None and not arguments.supervised_stdio:
            raise SidecarBootstrapError("sidecar.channel_permit_root_requires_supervisor")
        roots = roots.with_channel_permit_root(arguments.channel_permit_root)
        roots = roots.with_model_asset_root(arguments.model_asset_root)
        if arguments.ocr_runtime_root is not None and (
            not arguments.supervised_stdio or arguments.worker_mode != "normal"
        ):
            raise SidecarBootstrapError("sidecar.ocr_runtime_root_invalid")
        roots = roots.with_ocr_runtime_root(arguments.ocr_runtime_root)
        if arguments.project_skill_catalog is not None:
            error = "sidecar.project_skill_catalog_invalid"
            if not arguments.supervised_stdio or arguments.worker_mode != "normal":
                raise SidecarBootstrapError(error)
            catalog = _absolute_path_syntax(arguments.project_skill_catalog, error)
            if catalog.name != "conversation_framework" or any(
                    _contains(root, catalog) or _contains(catalog, root) for root in (roots.data_root, roots.resource_root)):
                raise SidecarBootstrapError(error)
            roots = replace(roots, project_skill_catalog=catalog)
        bootstrap_stage = "health_check"
        if arguments.health_check:
            result = health_check(roots)
        elif arguments.verify_packaged_scripts:
            health_check(roots)
            bootstrap_stage = "packaged_scripts"
            result = _verify_packaged_scripts(roots)
        elif arguments.restore_xingshi_notebook:
            bootstrap_stage = "xingshi_notebook_restore_offline"
            anchors = _notebook_restore_anchors(arguments)
            result = _restore_xingshi_notebook_offline(
                roots,
                workspace_id=anchors[0],
                restore_id=anchors[1],
                mode=anchors[2],
                expected_chain_sha256=anchors[3],
                postgres_restore_receipt_sha256=anchors[4],
                legacy_postgres_restore_receipt_sha256=anchors[5],
            )
        elif arguments.stdio:
            from core.beichen_hub.sidecar_application import (
                SidecarApplicationRuntime,
            )

            token = os.environ.pop(SIDECAR_SESSION_TOKEN_ENV, None)
            if token is None:
                raise SidecarBootstrapError("sidecar.authentication_unavailable")
            health_check(roots)
            bootstrap_stage = "runtime_construct"
            runtime = (SidecarApplicationRuntime(roots, dependency_snapshot=arguments.dependency_snapshot)
                       if arguments.dependency_snapshot is not None else SidecarApplicationRuntime(roots))
            server = SidecarProtocolServer(runtime.handle)
            bootstrap_stage = "runtime_start"
            runtime.start(server.host_gateway)
            try:
                bootstrap_stage = "protocol_serve"
                server.serve(
                    sys.stdin.buffer,
                    sys.stdout.buffer,
                    token,
                )
            finally:
                runtime.stop()
            return 0
        else:
            bootstrap_stage = "supervised_core_construct"
            _run_supervised_stdio(roots, arguments)
            return 0
    except SidecarBootstrapError as error:
        _write_result(
            sys.stderr,
            {"protocol": result_protocol, "error": error.code},
        )
        return 2
    except Exception as error:
        _write_result(
            sys.stderr,
            {
                "protocol": result_protocol,
                "error": "sidecar.health_failed",
                "diagnostic": _safe_bootstrap_diagnostic(
                    bootstrap_stage,
                    error,
                ),
            },
        )
        return 1
    _write_result(sys.stdout, result)
    return 0


def _run_supervised_stdio(
    roots: SidecarRoots,
    arguments: argparse.Namespace,
) -> None:
    from core.beichen_hub.bootstrap import (
        SUPERVISED_BOOTSTRAP_PROTOCOL,
        DataRootMarkerVerifier,
        WorkerRuntimeController,
    )

    if SUPERVISED_BOOTSTRAP_PROTOCOL != SIDECAR_SUPERVISED_BOOTSTRAP_PROTOCOL:
        raise SidecarBootstrapError("sidecar.supervised_contract_mismatch")
    token = os.environ.pop(SIDECAR_SESSION_TOKEN_ENV, None)
    if token is None:
        raise SidecarBootstrapError("sidecar.authentication_unavailable")
    _verify_supervised_resource_root(roots.resource_root)

    incident_id = arguments.incident_id
    repair_control_operation: str | None = None
    if arguments.worker_mode == "repair":
        if (
            not isinstance(incident_id, str)
            or _SAFE_BOOTSTRAP_ID.fullmatch(incident_id) is None
        ):
            raise SidecarBootstrapError("sidecar.repair_incident_invalid")
        marker_verifier = DataRootMarkerVerifier(
            roots.data_root,
            marker_name=".yichen-repair-shell.v1",
            generation_field="repair_generation",
            incident_id=incident_id,
        )

        def runtime_factory():
            from core.beichen_hub.recovery import RepairRuntime
            from core.beichen_hub.recovery.repair_channel import (
                RepairChannelService,
            )

            return RepairRuntime(
                channel_port=RepairChannelService(
                    repair_root=roots.data_root,
                    resource_root=roots.resource_root,
                    incident_id=incident_id,
                )
            )

        repair_control_operation = "system.repair_channel_control"

    else:
        if incident_id is not None:
            raise SidecarBootstrapError("sidecar.normal_incident_forbidden")
        marker_verifier = DataRootMarkerVerifier(
            roots.data_root,
            marker_name=".yichen-generation.v1",
            generation_field="generation_id",
        )

        def runtime_factory():
            _verify_packaged_configuration(roots.resource_root)
            _verify_runtime_dependencies()
            from core.beichen_hub.sidecar_application import (
                SidecarApplicationRuntime,
            )

            snapshot = getattr(arguments, "dependency_snapshot", None)
            return (SidecarApplicationRuntime(roots, dependency_snapshot=snapshot)
                    if snapshot is not None else SidecarApplicationRuntime(roots))

    controller = WorkerRuntimeController(
        worker_mode=arguments.worker_mode,
        runtime_factory=runtime_factory,
        marker_verifier=marker_verifier,
        incident_id=incident_id,
    )
    reserved_operations, background_reserved_operations = (
        _supervised_reserved_operations(
            controller,
            worker_mode=arguments.worker_mode,
            repair_control_operation=repair_control_operation,
        )
    )
    from .sequence_protocol.external_contract import SEQUENCE_NATIVE_OPERATIONS
    from core.shared.sequence_edit_wire import EDIT_OPERATION
    from core.shared.sequence_mcp_wire import MCP_NATIVE_OPERATIONS
    from core.shared.sequence_skill_wire import SKILL_NATIVE_OPERATIONS

    sequence_operations = (SEQUENCE_NATIVE_OPERATIONS | MCP_NATIVE_OPERATIONS | SKILL_NATIVE_OPERATIONS | {EDIT_OPERATION}
                           if arguments.worker_mode == "normal" else frozenset())
    reserved_operations.update({operation: controller.handle_workbench_sequence for operation in sequence_operations})
    background_reserved_operations.update(sequence_operations)
    private_callback_operations = sequence_operations
    furnace_data_operations = furnace_control_operations = frozenset()
    if arguments.worker_mode == "normal":
        from .autonomous_tool_admission import AUTONOMOUS_TOOL_CHECK_OPERATION
        from .sequence_protocol.repo_install import REPOSITORY_OPERATION
        from .sequence_protocol.project_navigation_owner import OPERATION as PROJECT_NAVIGATION
        from .furnace_private import OPERATIONS as FURNACE_PRIVATE_OPERATIONS

        reserved_operations[REPOSITORY_OPERATION] = controller.handle_sequence_repository
        reserved_operations[PROJECT_NAVIGATION] = controller.handle_project_navigation
        reserved_operations[AUTONOMOUS_TOOL_CHECK_OPERATION] = controller.handle
        private_callback_operations = sequence_operations | {AUTONOMOUS_TOOL_CHECK_OPERATION}
        background_reserved_operations.add(AUTONOMOUS_TOOL_CHECK_OPERATION)
        background_reserved_operations.add(PROJECT_NAVIGATION)
        reserved_operations.update({operation: controller.handle_furnace_private for operation in FURNACE_PRIVATE_OPERATIONS})
        background_reserved_operations.update(FURNACE_PRIVATE_OPERATIONS)
        furnace_control_operations = frozenset({"furnace.private.cancel", "furnace.private.ack", "furnace.private.release"})
        furnace_data_operations = FURNACE_PRIVATE_OPERATIONS - furnace_control_operations
    server = SidecarProtocolServer(
        controller.handle,
        reserved_operations=reserved_operations,
        background_reserved_operations=background_reserved_operations,
        sequence_reserved_operations=private_callback_operations,
        furnace_data_operations=furnace_data_operations,
        furnace_control_operations=furnace_control_operations,
        on_authenticated=lambda: controller.mark_core_ready(server.host_gateway),
    )
    try:
        server.serve(
            sys.stdin.buffer,
            sys.stdout.buffer,
            token,
        )
    finally:
        controller.stop()


def _supervised_reserved_operations(
    controller: Any,
    *,
    worker_mode: str,
    repair_control_operation: str | None,
) -> tuple[dict[str, Any], set[str]]:
    reserved_operations = {
        "system.bootstrap_control": controller.handle_bootstrap_control,
        "system.health": controller.handle,
    }
    background_reserved_operations = {"system.bootstrap_control"}
    if worker_mode == "repair":
        if repair_control_operation != "system.repair_channel_control":
            raise SidecarBootstrapError("sidecar.repair_control_unavailable")
        reserved_operations[repair_control_operation] = (
            controller.handle_repair_channel_control
        )
        background_reserved_operations.add(repair_control_operation)
    elif repair_control_operation is not None:
        raise SidecarBootstrapError("sidecar.normal_repair_control_forbidden")
    else:
        from .bootstrap import SHARED_CHANNEL_FENCE_OPERATION

        reserved_operations[SHARED_CHANNEL_FENCE_OPERATION] = controller.handle_shared_channel_fence
        background_reserved_operations.add(SHARED_CHANNEL_FENCE_OPERATION)
    return reserved_operations, background_reserved_operations


def _verify_supervised_resource_root(resource_root: Path) -> None:
    if not resource_root.is_dir():
        raise SidecarBootstrapError("sidecar.resource_root_unavailable")
    if not (resource_root / "core" / "beichen_hub").is_dir():
        raise SidecarBootstrapError("sidecar.resources_invalid")


def _notebook_restore_anchors(
    arguments: argparse.Namespace,
) -> tuple[str, str, str, str, str, str | None]:
    workspace_id = arguments.xingshi_notebook_workspace_id
    restore_id = arguments.xingshi_notebook_restore_id
    mode = arguments.xingshi_notebook_restore_mode
    expected_chain_sha256 = arguments.xingshi_notebook_expected_chain_sha256
    postgres_receipt_sha256 = arguments.xingshi_postgres_restore_receipt_sha256
    legacy_postgres_receipt_sha256 = arguments.xingshi_legacy_postgres_restore_receipt_sha256
    if (
        not isinstance(workspace_id, str)
        or _SAFE_BOOTSTRAP_ID.fullmatch(workspace_id) is None
        or not isinstance(restore_id, str)
        or _SAFE_BOOTSTRAP_ID.fullmatch(restore_id) is None
        or mode not in {"empty", "replace"}
        or not _is_sha256(expected_chain_sha256)
        or not _is_sha256(postgres_receipt_sha256)
        or (legacy_postgres_receipt_sha256 is not None and (
            not _is_sha256(legacy_postgres_receipt_sha256)
            or legacy_postgres_receipt_sha256 == postgres_receipt_sha256
        ))
    ):
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_anchors_required"
        )
    return (
        workspace_id,
        restore_id,
        mode,
        expected_chain_sha256,
        postgres_receipt_sha256,
        legacy_postgres_receipt_sha256,
    )


def _restore_xingshi_notebook_offline(
    roots: SidecarRoots,
    *,
    workspace_id: str,
    restore_id: str,
    mode: str,
    expected_chain_sha256: str,
    postgres_restore_receipt_sha256: str,
    legacy_postgres_restore_receipt_sha256: str | None = None,
) -> dict[str, object]:
    """Restore Notebook V3 without constructing or starting the normal worker."""

    from core.beichen_hub.xingshi_graph.config import XingshiConfigStore
    from core.beichen_hub.xingshi_graph.notebook_v3 import (
        NotebookIncrementalRestoreService,
        SQLiteNotebookV3Repository,
    )

    _verify_data_root(roots.data_root)
    if not roots.resource_root.is_dir():
        raise SidecarBootstrapError("sidecar.resource_root_unavailable")
    try:
        config = XingshiConfigStore(
            roots.resource_root / "core" / "beichen_hub" / "xingshi_graph" / "config"
        ).load()
    except Exception as error:
        raise SidecarBootstrapError("sidecar.resources_invalid") from error
    config = _resolve_xingshi_data_directory(config, roots.data_root)
    data_directory = XingshiConfigStore.resolve_data_directory(config)
    notebook_path = (data_directory / config.notebook_database).resolve()
    if not _contains(roots.data_root, notebook_path):
        raise SidecarBootstrapError("sidecar.xingshi_notebook_target_invalid")

    workspace_digest = hashlib.sha256(workspace_id.encode("utf-8")).hexdigest()[:24]
    target_id = f"notebook_monthly_{workspace_digest}"
    backup_directory = (
        roots.data_root
        / "backups"
        / "xingshi_notebook_v3"
        / workspace_digest
    ).resolve()
    if not _contains(roots.data_root, backup_directory):
        raise SidecarBootstrapError("sidecar.xingshi_notebook_backup_invalid")
    request_value = {
        "schema_version": 1,
        "workspace_id": workspace_id,
        "restore_id": restore_id,
        "mode": mode,
        "expected_chain_sha256": expected_chain_sha256,
        "postgres_restore_receipt_sha256": postgres_restore_receipt_sha256,
    }
    intent_path = backup_directory / "restore_operation_intents" / f"{restore_id}.json"
    receipt_path = backup_directory / "restore_operation_receipts" / f"{restore_id}.json"
    target_path_sha256 = hashlib.sha256(str(notebook_path).encode("utf-8")).hexdigest()

    def intent_for(request: dict[str, object]) -> dict[str, object]:
        body = {"request": request, "target_id": target_id, "target_path_sha256": target_path_sha256}
        return {**body, "intent_sha256": _sha256_json(body)}

    legacy_request = None
    legacy_intent = None
    if legacy_postgres_restore_receipt_sha256 is not None:
        legacy_request = {
            **request_value,
            "postgres_restore_receipt_sha256": legacy_postgres_restore_receipt_sha256,
        }
        legacy_intent = intent_for(legacy_request)
    if receipt_path.is_file():
        if legacy_intent is not None and _exact_existing_json(intent_path, legacy_intent):
            assert legacy_request is not None
            request_value = legacy_request
        return _read_notebook_restore_operation_receipt(receipt_path, request_value=request_value)
    matched_legacy = _write_once_json(
        intent_path, intent_for(request_value), "sidecar.xingshi_notebook_restore_conflict",
        legacy_value=legacy_intent,
    )
    if matched_legacy:
        assert legacy_request is not None
        request_value = legacy_request

    try:
        notebook_receipt = NotebookIncrementalRestoreService(
            backup_directory
        ).restore(
            SQLiteNotebookV3Repository(
                notebook_path,
                busy_timeout_ms=config.busy_timeout_ms,
            ),
            mode=mode,  # type: ignore[arg-type]
            expected_chain_sha256=expected_chain_sha256,
            expected_target_id=target_id,
        )
    except Exception as error:
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_failed"
        ) from error
    notebook_receipt_sha256 = notebook_receipt.get("receipt_sha256")
    if not _is_sha256(notebook_receipt_sha256):
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_receipt_invalid"
        )
    reconciliation_body = {
        "workspace_id": workspace_id,
        "restore_id": restore_id,
        "postgres_restore_receipt_sha256": request_value["postgres_restore_receipt_sha256"],
        "notebook_restore_receipt_sha256": notebook_receipt_sha256,
    }
    body: dict[str, object] = {
        "protocol": SIDECAR_BOOTSTRAP_PROTOCOL,
        "status": "completed",
        "operation": "xingshi.notebook.restore_offline",
        **request_value,
        "verified": True,
        "notebook_restore_receipt": notebook_receipt,
        "notebook_restore_receipt_sha256": notebook_receipt_sha256,
        "reconciliation_sha256": _sha256_json(reconciliation_body),
    }
    receipt = {**body, "receipt_sha256": _sha256_json(body)}
    _write_once_json(
        receipt_path,
        receipt,
        "sidecar.xingshi_notebook_restore_conflict",
    )
    return receipt


def _read_notebook_restore_operation_receipt(
    path: Path,
    *,
    request_value: dict[str, object],
) -> dict[str, object]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_receipt_invalid"
        ) from error
    if not isinstance(value, dict):
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_receipt_invalid"
        )
    expected_keys = {
        "protocol",
        "status",
        "operation",
        *request_value,
        "verified",
        "notebook_restore_receipt",
        "notebook_restore_receipt_sha256",
        "reconciliation_sha256",
        "receipt_sha256",
    }
    body = {key: item for key, item in value.items() if key != "receipt_sha256"}
    notebook_receipt = value.get("notebook_restore_receipt")
    notebook_body = (
        {
            key: item
            for key, item in notebook_receipt.items()
            if key != "receipt_sha256"
        }
        if isinstance(notebook_receipt, dict)
        else {}
    )
    reconciliation_body = {
        "workspace_id": request_value["workspace_id"],
        "restore_id": request_value["restore_id"],
        "postgres_restore_receipt_sha256": request_value[
            "postgres_restore_receipt_sha256"
        ],
        "notebook_restore_receipt_sha256": value.get(
            "notebook_restore_receipt_sha256"
        ),
    }
    if (
        set(value) != expected_keys
        or any(value.get(key) != item for key, item in request_value.items())
        or value.get("protocol") != SIDECAR_BOOTSTRAP_PROTOCOL
        or value.get("status") != "completed"
        or value.get("operation") != "xingshi.notebook.restore_offline"
        or value.get("verified") is not True
        or not _is_sha256(value.get("notebook_restore_receipt_sha256"))
        or not _is_sha256(value.get("reconciliation_sha256"))
        or not isinstance(notebook_receipt, dict)
        or notebook_receipt.get("receipt_sha256")
        != value.get("notebook_restore_receipt_sha256")
        or notebook_receipt.get("receipt_sha256") != _sha256_json(notebook_body)
        or notebook_receipt.get("chain_sha256")
        != request_value["expected_chain_sha256"]
        or notebook_receipt.get("mode") != request_value["mode"]
        or value.get("reconciliation_sha256") != _sha256_json(reconciliation_body)
        or value.get("receipt_sha256") != _sha256_json(body)
    ):
        raise SidecarBootstrapError(
            "sidecar.xingshi_notebook_restore_receipt_invalid"
        )
    return value


def _is_sha256(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _sha256_json(value: object) -> str:
    raw = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()


def _once_json_bytes(value: dict[str, object]) -> bytes:
    return (
        json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
        + "\n"
    ).encode("utf-8")


def _exact_existing_json(path: Path, value: dict[str, object]) -> bool:
    raw = _once_json_bytes(value)
    try:
        with path.open("rb") as handle:
            return handle.read(len(raw) + 1) == raw
    except FileNotFoundError:
        return False


def _write_once_json(
    path: Path, value: dict[str, object], conflict_code: str,
    *, legacy_value: dict[str, object] | None = None,
) -> bool:
    """Write only the current form; True means an exact legacy intent already exists."""
    raw = _once_json_bytes(value)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        with path.open("xb") as handle:
            handle.write(raw)
            handle.flush()
            os.fsync(handle.fileno())
    except FileExistsError as error:
        if _exact_existing_json(path, value):
            return False
        if legacy_value is not None and _exact_existing_json(path, legacy_value):
            return True
        raise SidecarBootstrapError(conflict_code) from error
    return False


def _resolve_xingshi_data_directory(
    config: XingshiConfig,
    data_root: Path,
) -> XingshiConfig:
    data_directory = Path(config.data_directory)
    if data_directory.is_absolute():
        return config
    return config.model_copy(update={"data_directory": str(data_root / data_directory)})


def _safe_bootstrap_diagnostic(
    stage: str,
    error: BaseException,
) -> dict[str, object]:
    current: BaseException | None = error
    deepest = error
    seen: set[int] = set()
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        deepest = current
        current = current.__cause__ or current.__context__
    diagnostic: dict[str, object] = {
        "stage": stage,
        "exception_type": type(deepest).__name__,
    }
    if isinstance(deepest, OSError):
        if deepest.errno is not None:
            diagnostic["errno"] = int(deepest.errno)
        winerror = getattr(deepest, "winerror", None)
        if isinstance(winerror, int):
            diagnostic["winerror"] = winerror
    sqlite_errorcode = getattr(deepest, "sqlite_errorcode", None)
    if isinstance(sqlite_errorcode, int):
        diagnostic["sqlite_errorcode"] = sqlite_errorcode
    sqlite_errorname = getattr(deepest, "sqlite_errorname", None)
    if (
        isinstance(sqlite_errorname, str)
        and sqlite_errorname
        and len(sqlite_errorname) <= 64
        and sqlite_errorname.replace("_", "").isalnum()
    ):
        diagnostic["sqlite_errorname"] = sqlite_errorname
    start_component = getattr(deepest, "beichen_start_component", None)
    if (
        isinstance(start_component, str)
        and start_component
        and len(start_component) <= 128
        and start_component.replace("_", "").isalnum()
    ):
        diagnostic["start_component"] = start_component
    return diagnostic


def _verify_packaged_scripts(roots: SidecarRoots) -> dict[str, object]:
    from core.beichen_hub.sequence_protocol.runtime import (
        verify_packaged_script_modules,
    )
    from core.beichen_hub.sequence_protocol.standard_provider import (
        StandardProtocolFileProvider,
    )

    protocol_root = roots.resource_root / "core" / "beichen_hub" / "sequence_protocol"
    protocols = StandardProtocolFileProvider(protocol_root).load()
    try:
        summary = verify_packaged_script_modules(protocols)
    except Exception as error:
        raise SidecarBootstrapError("sidecar.packaged_scripts_unavailable") from error
    if summary["script_nodes"] < 1:
        raise SidecarBootstrapError("sidecar.packaged_scripts_unavailable")
    return {
        "protocol": SIDECAR_BOOTSTRAP_PROTOCOL,
        "status": "ready",
        **summary,
    }


def _absolute_path(value: str, error_code: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        raise SidecarBootstrapError(error_code)
    try:
        return path.resolve(strict=False)
    except OSError as error:
        raise SidecarBootstrapError(error_code) from error


def _absolute_path_syntax(value: str, error_code: str) -> Path:
    if not isinstance(value, str) or not value or "\x00" in value:
        raise SidecarBootstrapError(error_code)
    path = Path(value)
    if not path.is_absolute():
        raise SidecarBootstrapError(error_code)
    try:
        return Path(os.path.normpath(value))
    except (OSError, ValueError) as error:
        raise SidecarBootstrapError(error_code) from error


def _contains(parent: Path, child: Path) -> bool:
    try:
        child.relative_to(parent)
    except ValueError:
        return False
    return True


def _verify_data_root(data_root: Path) -> None:
    try:
        data_root.mkdir(parents=True, exist_ok=True)
        if not data_root.is_dir():
            raise OSError("not a directory")
        probe = data_root / f".write-probe-{uuid4().hex}"
        with probe.open("x", encoding="utf-8") as handle:
            handle.write("ready")
            handle.flush()
            os.fsync(handle.fileno())
        probe.unlink()
    except OSError as error:
        raise SidecarBootstrapError("sidecar.data_root_unavailable") from error


def _verify_packaged_configuration(resource_root: Path) -> None:
    from core.beichen_hub.runtime_config import HubConfigStore
    from core.beichen_hub.state_store.config import RuntimeStateConfigStore
    from core.beichen_hub.xingshi_graph.config import XingshiConfigStore
    from core.llm_core.config_store import ConfigStore

    if not resource_root.is_dir():
        raise SidecarBootstrapError("sidecar.resource_root_unavailable")
    try:
        HubConfigStore(resource_root / "core" / "beichen_hub" / "config").load_runtime()
        RuntimeStateConfigStore(
            resource_root / "core" / "beichen_hub" / "state_store" / "config"
        ).load()
        XingshiConfigStore(
            resource_root / "core" / "beichen_hub" / "xingshi_graph" / "config"
        ).load()
        ConfigStore(resource_root / "core" / "llm_core" / "config").load_runtime()
        ZoneInfo("Asia/Shanghai")
    except ZoneInfoNotFoundError as error:
        raise SidecarBootstrapError("sidecar.timezone_data_unavailable") from error
    except Exception as error:
        raise SidecarBootstrapError("sidecar.resources_invalid") from error


def _verify_runtime_dependencies() -> None:
    try:
        import websockets

        if not callable(websockets.serve):
            raise AttributeError("websockets.serve")
    except (AttributeError, ImportError) as error:
        raise SidecarBootstrapError("sidecar.runtime_dependency_unavailable") from error


def _write_result(stream: TextIO, payload: dict[str, object]) -> None:
    text = json.dumps(payload, ensure_ascii=True, separators=(",", ":"))
    stream.write(f"{text}\n")
    stream.flush()


if __name__ == "__main__":
    raise SystemExit(main())


