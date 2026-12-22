from __future__ import annotations

import argparse
import base64
import binascii
import hashlib
import hmac
from html import escape
import json
import os
import re
import secrets
import tempfile
import threading
import time
from collections.abc import Callable
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, unquote, urlparse
from uuid import uuid4

from core.shared.official_cli_agents import OfficialCliAgents, OfficialCliError
from core.llm_core import (
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    MediaSourceType,
    Operation,
)

from .application import BeichenApplication
from .connectors.napcat import (
    NapCatSettingsCorruptError,
    NapCatSettingsRevisionConflictError,
)
from .contracts import (
    AbilityProtocol,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ControlMode,
    InboundEvent,
    InteractionDecision,
    InteractionKind,
    ProtocolDisclosure,
    ProtocolInterfaceCard,
    ProtocolInterfaceCatalogSnapshot,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNodeType,
    SubmissionResult,
    new_attachment_id,
    new_invocation_id,
    new_run_id,
)
from .errors import HubRuntimeError
from .model_roles import MODEL_ROLE_OPERATIONS, ModelRoleSettings
from .memes.service import MemeLibraryError
from .local_model_management import (
    LocalModelManagementError, import_sovits_reference, open_sovits_model_directory,
    require_local_desktop, vits_speaker_page,
)
from .sequence_protocol.guidance import STANDARD_GUIDE_IDS
from .sequence_protocol.guidance_consumers import (
    standard_guidance_http_response,
    standard_guidance_protocol_projection,
)
from .speech import SpeechServiceError
from .settings_projection import read_desktop_work_mode_status, read_prompt_projection
from .tool_flow_diagnostics import read_tool_flow


# https://fetch.spec.whatwg.org/#port-blocking
_FETCH_BAD_PORTS = frozenset({
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69,
    77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123,
    135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530,
    531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719,
    1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666,
    6667, 6668, 6669, 6679, 6697, 10080,
})
_BROWSER_PORT_BIND_ATTEMPTS = 16
_EXTERNAL_CLI_SETTINGS = "/api/llm/external-cli"
_EXTERNAL_CLI_LOGIN = "/api/llm/external-cli/login"


def _load_page_template() -> str:
    root = Path(__file__).with_name("native_ui")
    template = (root / "index.html").read_text(encoding="utf-8")
    styles = "\n".join(
        (root / name).read_text(encoding="utf-8")
        for name in (
            "shell.css", "canvas.css", "components.css", "xingshi.css",
            "chat.css", "governance.css", "table-fields.css", "responsive.css", "v3.css",
            "standard-guidance.css", "xingshi-manual.css",
            "memes.css",
            "avatar-crop.css",
            "settings-foundation.css",
            "settings-content.css",
            "appearance-theme.css",
        )
    )
    scripts = "\n".join(
        (root / name).read_text(encoding="utf-8")
        for name in (
            "shared.js", "settings-primitives.js", "navigation.js", "bridges.js", "settings-leave.js", "xingshi-external-access.js", "pagination.js",
            "status.js", "avatar-crop.js", "persona.js", "persona-runtime.js", "memes.js", "model-connection.js", "model-local-speech.js", "model-channel-editor.js", "model.js", "search-channels.js", "external-cli.js", "qq.js", "external.js", "chat.js",
            "sequence-package.js", "standard-guidance.js", "sequence-monitoring.js", "sequence.js", "table-fields.js", "formal-tables.js", "formal-table-dialogs.js", "formal-memory.js", "xingshi-manual.js", "xingshi-canvas.js",
            "automation.js", "governance.js", "diagnostics.js", "debug-controls.js",
            "appearance-theme.js", "bootstrap.js",
        )
    )
    return template.replace("{{NATIVE_UI_STYLES}}", styles).replace(
        "{{NATIVE_UI_SCRIPTS}}", scripts
    )


XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION = "xingshi.module2.native_read_view.v1"
_XINGSHI_GOVERNED_MUTATION_PATHS = frozenset(
    {
        "/api/xingshi/tables",
        "/api/xingshi/records",
        "/api/xingshi/drafts/replace",
        "/api/xingshi/nodes",
        "/api/xingshi/nodes/move",
        "/api/xingshi/nodes/delete",
        "/api/xingshi/edges",
        "/api/xingshi/edges/build",
        "/api/xingshi/edges/build_preview",
        "/api/xingshi/edges/delete",
        "/api/xingshi/annotations",
        "/api/xingshi/annotations/delete",
        "/api/xingshi/views",
        "/api/xingshi/publish",
        "/api/xingshi/node_review",
        "/api/xingshi/node_build",
        "/api/xingshi/node_build_preview",
        "/api/xingshi/node_test_run",
        "/api/xingshi/assist_request",
    }
)
XINGSHI_MODULE2_NATIVE_DATASETS: tuple[tuple[str, str, str, str], ...] = (
    (
        "formal_memory_dialogue",
        "对话记忆",
        "正式记忆中的真实对话，只读且由数据库先筛选再分页。",
        "memory",
    ),
    (
        "formal_memory",
        "正式记忆",
        "由模块二正式 PostgreSQL 记忆库提供的只读投影。",
        "memory",
    ),
    (
        "system_log",
        "共享系统诊断",
        "由共享系统事件日志提供的运行、维护与故障事实；不是模块二数据库表。",
        "operations",
    ),
    (
        "daily_events",
        "每日事件",
        "按日期截止的事件整理投影；不建立独立日记表。",
        "journals",
    ),
    (
        "weekly_journals",
        "周记",
        "按完整周边界整理的周记。",
        "journals",
    ),
    (
        "monthly_journals",
        "月记",
        "按完整月边界整理的月记。",
        "journals",
    ),
    (
        "yearly_journals",
        "年记",
        "按完整年边界整理的年记。",
        "journals",
    ),
    (
        "cognition",
        "认知",
        "北辰当前认知及其修订来源。",
        "cognition",
    ),
    (
        "temporary_knowledge",
        "临时知识",
        "仅按确认顺序追加的临时知识条目。",
        "cognition",
    ),
    (
        "social_relationships",
        "社会关系",
        "以人物为单位的关系记录与关系图投影。",
        "social",
    ),
    (
        "social_organizations",
        "社会组织",
        "组织、成员与组织关系的被动查询投影。",
        "social",
    ),
    (
        "notebook",
        "主动笔记",
        "北辰 Notebook V3 主动笔记的只读投影。",
        "notebook",
    ),
    (
        "governance_votes",
        "治理投票",
        "核心管理员投票任务及其公开状态。",
        "governance",
    ),
    (
        "schedule_status",
        "调度状态",
        "模块二整理、补写、冻结与等待状态。",
        "operations",
    ),
)
XINGSHI_MODULE2_NATIVE_DATASET_BY_ID = {
    dataset_id: {
        "dataset": dataset_id,
        "title": title,
        "description": description,
        "group": group,
    }
    for dataset_id, title, description, group in XINGSHI_MODULE2_NATIVE_DATASETS
}


def _optional_text(value: Any) -> str | None:
    if value is None:
        return None
    text = str(value).strip()
    return text or None


def _generic_interface_payload(
    item: ProtocolInterfaceCard,
) -> dict[str, Any]:
    return {
        "kind": item.kind.value,
        "id": item.ref_id,
        "ref_id": item.ref_id,
        "display_name": item.display_name,
        "description": item.description,
        "source": item.source,
        "disclosure": item.disclosure.value,
    }


class NativeFrontendSettingsStore:
    def __init__(
        self,
        path: str | Path,
        route_provider,
        route_activator,
        role_settings: ModelRoleSettings | None = None,
    ) -> None:
        self._route_provider = route_provider
        self._route_activator = route_activator
        self._roles = role_settings or ModelRoleSettings(path, route_provider)

    def get(self) -> dict[str, Any]:
        try:
            value = self._roles.get()
        except ValueError as exc:
            # A concurrently removed model route can leave the durable
            # personality binding readable but unresolved. Keep management
            # surfaces available without mutating that authoritative state.
            all_routes = self._route_provider()
            value = {
                "schema_version": "1.0",
                "roles": {role: None for role in MODEL_ROLE_OPERATIONS},
                "routes": all_routes,
                "configured_selected": None,
                "selected": None,
                "vision_binding_problem": "settings_unreadable",
                "configuration_error": {
                    "code": "personality_model_route_unavailable",
                    "detail": str(exc),
                },
            }
        all_routes = value["routes"]
        return {
            **value,
            "routes": self._routes_for_operation(
                all_routes,
                "chat",
                runnable_only=True,
            ),
            "role_routes": {
                role: self._routes_for_operation(all_routes, operation)
                for role, operation in MODEL_ROLE_OPERATIONS.items()
            },
            "selected_route_valid": value["selected"] is not None,
        }

    def update(
        self,
        *,
        channel_id: str,
        model_id: str,
    ) -> dict[str, Any]:
        self._roles.update_with_activation(
            {
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": channel_id,
                        "model_id": model_id,
                    }
                }
            },
            self._route_activator,
        )
        return self.get()

    def update_roles(self, roles: dict[str, Any]) -> dict[str, Any]:
        self._roles.update_with_activation(
            {"roles": roles},
            self._route_activator,
        )
        return self.get()

    def update_personality_runtime(
        self,
        *,
        channel_id: str,
        model_id: str,
        user_max_concurrency: int,
        expected_revision: int,
    ) -> dict[str, Any]:
        self._roles.update_with_activation(
            {
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": channel_id,
                        "model_id": model_id,
                    }
                },
                "personality_model_max_concurrency": user_max_concurrency,
                "personality_model_expected_revision": expected_revision,
            },
            self._route_activator,
        )
        return self.get()

    @staticmethod
    def _routes_for_operation(
        routes: list[dict[str, Any]],
        operation: str,
        *,
        runnable_only: bool = False,
    ) -> list[dict[str, Any]]:
        return [
            route
            for route in routes
            if operation in route["operations"]
            and (not runnable_only or route.get("selectable", False))
        ]


class NativeFrontendAdapter:
    adapter_name = "native_frontend"

    def __init__(
        self,
        application: BeichenApplication,
        *,
        instance_id: str = "native-default",
        event_submitter: Callable[[InboundEvent], SubmissionResult] | None = None,
    ) -> None:
        self.application = application
        self.instance_id = instance_id
        self._event_submitter = event_submitter

    def submit_message(
        self,
        *,
        text: str,
        channel_id: str,
        model_id: str,
        session_id: str,
        workspace_id: str | None = None,
        actor_id: str = "local-user",
        actor_name: str = "Local User",
        page_context: dict[str, Any] | None = None,
        control_mode: ControlMode = ControlMode.PROJECT,
        work_mode_id: int | None = 1,
        attachments: list[AttachmentReference] | None = None,
        external_event_id: str | None = None,
        trusted_host_scope: dict[str, object] | None = None,
        input_modality: str | None = None,
        internal_hints: list[tuple[str, str]] | None = None,
        caption_focus_span: tuple[int, int] | None = None,
        _model_snapshot=None,
    ) -> dict[str, Any]:
        return self.application.native_connector.submit_text(
            self.application,
            text=text,
            channel_id=channel_id,
            model_id=model_id,
            session_id=session_id,
            workspace_id=workspace_id,
            actor_id=actor_id,
            actor_name=actor_name,
            page_context=page_context,
            control_mode=control_mode.value,
            work_mode_id=work_mode_id,
            attachments=attachments,
            external_event_id=external_event_id,
            trusted_host_scope=trusted_host_scope,
            input_modality=input_modality,
            internal_hints=internal_hints,
            caption_focus_span=caption_focus_span,
            event_submitter=self._event_submitter,
            **({"_model_snapshot": _model_snapshot} if _model_snapshot is not None else {}),
        )

    def submit_interaction(
        self,
        *,
        run_id: str,
        interaction_id: str,
        interaction_kind: InteractionKind,
        text: str,
        channel_id: str,
        model_id: str,
        session_id: str,
        workspace_id: str | None = None,
        actor_id: str = "local-user",
        actor_name: str = "Local User",
        page_context: dict[str, Any] | None = None,
        control_mode: ControlMode = ControlMode.PROJECT,
        work_mode_id: int | None = 1,
        attachments: list[AttachmentReference] | None = None,
        external_event_id: str | None = None,
        trusted_host_scope: dict[str, object] | None = None,
        decision: InteractionDecision | None = None,
        decision_feedback: str | None = None,
        input_modality: str | None = None,
        internal_hints: list[tuple[str, str]] | None = None,
        caption_focus_span: tuple[int, int] | None = None,
    ) -> dict[str, Any]:
        return self.application.native_connector.submit_interaction(
            self.application,
            run_id=run_id,
            interaction_id=interaction_id,
            interaction_kind=interaction_kind,
            decision=decision,
            decision_feedback=decision_feedback,
            input_modality=input_modality,
            internal_hints=internal_hints,
            caption_focus_span=caption_focus_span,
            text=text,
            channel_id=channel_id,
            model_id=model_id,
            session_id=session_id,
            workspace_id=workspace_id,
            actor_id=actor_id,
            actor_name=actor_name,
            page_context=page_context,
            control_mode=control_mode.value,
            work_mode_id=work_mode_id,
            attachments=attachments,
            external_event_id=external_event_id,
            trusted_host_scope=trusted_host_scope,
            event_submitter=self._event_submitter,
        )


class NativePseudoFrontend:
    def __init__(
        self,
        application: BeichenApplication,
        *,
        host: str = "127.0.0.1",
        port: int = 8765,
        access_token: str | None = None,
        embedded: bool = False,
        event_submitter: Callable[[InboundEvent], SubmissionResult] | None = None,
    ) -> None:
        self.application = application
        self.adapter = NativeFrontendAdapter(
            application,
            event_submitter=event_submitter,
        )
        self.settings = NativeFrontendSettingsStore(
            application.project_root
            / "runtime_state"
            / "beichen_hub"
            / "native_frontend.json",
            application.available_model_routes,
            application.activate_model_routes,
            application.model_role_settings,
        )
        self.host = host
        self.port = port
        self.access_token = access_token or secrets.token_hex(32)
        self.embedded = embedded
        self._official_cli_agents = (
            getattr(application, "official_cli_agents", None) or OfficialCliAgents(application.project_root)
        )
        self._server: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self._napcat_settings_update_lock = threading.RLock()
        self._model_management_lock = threading.RLock()
        from core.shared.model_connection_test import ModelConnectionTester
        self._model_connection_tester = ModelConnectionTester()
        self._test_attachment_lock = threading.RLock()
        self._test_attachment_directory: tempfile.TemporaryDirectory[str] | None = None
        self._test_attachments: dict[str, AttachmentReference] = {}

    def test_registered_model_connection(self, payload: dict[str, Any]) -> dict[str, Any]:
        from .model_connection_test import prepare_model_connection_test

        def prepare(channel_id, model_id):
            store = self.application.llm_core_runtime.config_store
            with store.channel_mutation_scope():
                return prepare_model_connection_test(self.application, channel_id, model_id)

        return self._model_connection_tester.run(payload, prepare)

    @property
    def url(self) -> str:
        return f"http://{self.host}:{self.port}"

    @property
    def embed_url(self) -> str:
        if not self.embedded:
            raise RuntimeError("Embedded frontend access is not configured.")
        return self.access_url

    @property
    def access_url(self) -> str:
        return f"{self.url}/settings#access_token={self.access_token}"

    def start(self) -> None:
        if self._server is not None:
            return
        if self.port != 0 and self.port in _FETCH_BAD_PORTS:
            raise ValueError("beichen.native_frontend_browser_port_blocked")
        frontend = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                frontend._dispatch(self, "GET")

            def do_POST(self) -> None:
                frontend._dispatch(self, "POST")

            def log_message(self, format: str, *args: Any) -> None:
                del format, args

        # Keep the accepted socket bound; a separate free-port probe would race.
        for _ in range(_BROWSER_PORT_BIND_ATTEMPTS):
            server = ThreadingHTTPServer((self.host, self.port), Handler)
            bound_port = int(server.server_address[1])
            if bound_port not in _FETCH_BAD_PORTS:
                break
            server.server_close()
        else:
            raise OSError("beichen.native_frontend_browser_port_unavailable")

        try:
            thread = threading.Thread(
                target=server.serve_forever,
                name="beichen-native-frontend",
                daemon=True,
            )
            thread.start()
        except BaseException:
            server.server_close()
            raise
        self.port = bound_port
        self._server = server
        self._thread = thread

    def stop(self) -> None:
        server = self._server
        if server is not None:
            server.shutdown()
            server.server_close()
            if self._thread is not None:
                self._thread.join(timeout=2)
        self._server = None
        self._thread = None
        with self._test_attachment_lock:
            self._test_attachments.clear()
            directory = self._test_attachment_directory
            self._test_attachment_directory = None
        if directory is not None:
            directory.cleanup()

    def health(self) -> dict[str, Any]:
        return {
            "status": (
                "healthy"
                if self._thread is not None and self._thread.is_alive()
                else "stopped"
            ),
            "url": self.url,
        }

    def _dispatch(
        self,
        handler: BaseHTTPRequestHandler,
        method: str,
    ) -> None:
        try:
            if not self._authorized(handler):
                self._json(
                    handler,
                    {"error": "authentication_required"},
                    HTTPStatus.UNAUTHORIZED,
                )
                return
            if method == "POST":
                violation = self._write_request_violation(handler)
                if violation is not None:
                    error, status = violation
                    self._json(handler, {"error": error}, status)
                    return
            if method == "GET":
                self._handle_get(handler)
            else:
                self._handle_post(handler)
        except NapCatSettingsCorruptError as exc:
            self._json(
                handler,
                {
                    "error": exc.code,
                    "message": str(exc),
                    "reason": exc.reason,
                },
                HTTPStatus.CONFLICT,
            )
        except NapCatSettingsRevisionConflictError as exc:
            self._json(
                handler,
                {
                    "error": exc.code,
                    "message": str(exc),
                    "retryable": True,
                },
                HTTPStatus.CONFLICT,
            )
        except LocalModelManagementError as exc:
            self._json(handler, {"error": exc.code, "message": str(exc)},
                       HTTPStatus.FORBIDDEN if exc.forbidden else HTTPStatus.BAD_REQUEST)
        except OfficialCliError as exc:
            status = (HTTPStatus.FORBIDDEN if exc.code == "external_cli_local_desktop_required"
                      else HTTPStatus.CONFLICT if exc.code in {"external_cli_settings_conflict", "external_cli_busy"}
                      else HTTPStatus.BAD_REQUEST)
            self._json(handler, {"error": exc.code}, status)
        except MemeLibraryError as exc:
            status = (
                HTTPStatus.CONFLICT
                if exc.code in {"revision_conflict", "name_exists", "category_in_use", "tag_in_use"}
                else HTTPStatus.NOT_FOUND if exc.code == "not_found"
                else HTTPStatus.BAD_REQUEST
            )
            self._json(handler, {"error": exc.code, "message": str(exc)}, status)
        except (KeyError, TypeError, ValueError) as exc:
            self._json(
                handler,
                {"error": "invalid_request", "message": str(exc)},
                HTTPStatus.BAD_REQUEST,
            )
        except HubRuntimeError as exc:
            self._json(
                handler,
                {
                    "error": exc.code,
                    "message": exc.message,
                    "retryable": exc.retryable,
                },
                HTTPStatus.CONFLICT,
            )
        except SpeechServiceError as exc:
            self._json(
                handler,
                {
                    "error": exc.code,
                    "message": str(exc),
                    "retryable": exc.retryable,
                },
                HTTPStatus.CONFLICT,
            )
        except Exception as exc:
            self._json(
                handler,
                {
                    "error": "internal_error",
                    "message": type(exc).__name__,
                },
                HTTPStatus.INTERNAL_SERVER_ERROR,
            )

    def _authorized(self, handler: BaseHTTPRequestHandler) -> bool:
        path = urlparse(handler.path).path
        if not path.startswith("/api/"):
            return not (self.embedded and path == "/chat")
        candidate = handler.headers.get("X-Yichen-Embed-Token", "")
        return hmac.compare_digest(candidate, self.access_token)

    def _write_request_violation(
        self,
        handler: BaseHTTPRequestHandler,
    ) -> tuple[str, HTTPStatus] | None:
        content_type = handler.headers.get("Content-Type", "")
        if content_type.partition(";")[0].strip().lower() != "application/json":
            return "json_content_type_required", HTTPStatus.UNSUPPORTED_MEDIA_TYPE
        if handler.headers.get("Sec-Fetch-Site", "").lower() == "cross-site":
            return "cross_origin_request_rejected", HTTPStatus.FORBIDDEN
        origin = handler.headers.get("Origin")
        if origin:
            host = handler.headers.get("Host", "")
            if not host or origin.rstrip("/") != f"http://{host}":
                return "cross_origin_request_rejected", HTTPStatus.FORBIDDEN
        return None

    def _napcat_settings_payload(
        self,
        value: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        payload = dict(value or self.application.napcat_settings.get())
        settings = dict(payload.get("settings") or {})
        reverse_websocket = dict(settings.get("reverse_websocket") or {})
        token = reverse_websocket.pop("token", None)
        reverse_websocket["token_configured"] = bool(token)
        settings["reverse_websocket"] = reverse_websocket
        payload["settings"] = settings
        return payload

    def _update_napcat_settings(self, payload: dict[str, Any]) -> dict[str, Any]:
        store = self.application.napcat_settings
        connector = self.application.napcat_connector
        server = self.application.onebot_server
        with self._napcat_settings_update_lock:
            previous = store.snapshot()
            candidate = store.prepare_update(payload)
            restart_required = "reverse_websocket" in payload
            accepting_events = bool(
                self.application.health().get("accepting_events")
            )
            store.commit(candidate)
            server_health: dict[str, Any] | None = None
            try:
                connector.update_settings(candidate.settings)
                if restart_required:
                    server.stop()
                    if accepting_events:
                        server.start(
                            submit_event=self.application.runtime.submit_event,
                            get_run=self.application.runtime.get_run,
                        )
                    server_health = server.health()
                    if accepting_events and server_health.get("status") not in {
                        "healthy",
                        "degraded",
                    }:
                        raise RuntimeError("OneBot listener failed to activate")
            except Exception as activation_error:
                rollback_error: Exception | None = None
                try:
                    store.restore(previous, expected_revision=candidate.revision)
                except Exception as exc:
                    rollback_error = exc

                try:
                    connector.update_settings(store.load())
                    if restart_required:
                        server.stop()
                        if accepting_events:
                            server.start(
                                submit_event=self.application.runtime.submit_event,
                                get_run=self.application.runtime.get_run,
                            )
                except Exception as exc:
                    if rollback_error is None:
                        rollback_error = exc

                if rollback_error is not None:
                    raise HubRuntimeError(
                        "HUB-ONEBOT-SETTINGS-ROLLBACK-FAILED",
                        "OneBot settings activation failed and the previous listener "
                        "could not be restored automatically.",
                    ) from rollback_error
                raise HubRuntimeError(
                    "HUB-ONEBOT-SETTINGS-ACTIVATION-FAILED",
                    "QQ settings were not activated; the previous settings were restored.",
                    retryable=True,
                ) from activation_error

            response = self._napcat_settings_payload(store.get())
            response["applied"] = True
            if server_health is not None:
                response["onebot_server"] = server_health
            return response

    def _handle_get(self, handler: BaseHTTPRequestHandler) -> None:
        parsed = urlparse(handler.path)
        if parsed.path == _EXTERNAL_CLI_SETTINGS:
            self._require_official_cli_settings(handler, parsed.query)
            return self._json(handler, self._official_cli_agents.snapshot())
        if parsed.path in {"/api/memes", "/api/memes/image", "/api/memes/export"}:
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            query = parse_qs(parsed.query, keep_blank_values=True)
            if parsed.path != "/api/memes/image":
                if query:
                    raise MemeLibraryError("invalid_request", "此操作不接受路径或查询参数")
                if parsed.path == "/api/memes":
                    return self._json(handler, self.application.meme_library.snapshot())
                return self._meme_binary(
                    handler, self.application.meme_library.export_archive(),
                    "application/zip", attachment="beichen-meme-library.zip",
                )
            if (set(query) - {"id", "variant"} or "id" not in query
                    or any(len(values) != 1 for values in query.values())):
                raise MemeLibraryError("invalid_request", "图片请求只能包含一个编号及版本")
            identity, variant = query["id"][0], query.get("variant", ["small"])[0]
            if not identity or len(identity) > 128 or variant not in {"small", "original"}:
                raise MemeLibraryError("invalid_request", "图片编号或版本无效")
            data, mime_type = self.application.meme_library.image_bytes(identity, variant)
            if mime_type not in {"image/png", "image/jpeg", "image/webp", "image/gif"}:
                raise MemeLibraryError("invalid_image", "图库返回了不受支持的图片格式")
            return self._meme_binary(handler, data, mime_type)
        if parsed.path == "/api/standard-guidance":
            status, output = standard_guidance_http_response(
                parse_qs(parsed.query, keep_blank_values=True)
            )
            return self._json(handler, output, status, compact=True)
        query = parse_qs(parsed.query)
        package_prefix = "/api/sequence/packages/"
        if parsed.path.startswith(package_prefix):
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            from .sequence_protocol.package_frontend import serve_artifact
            return serve_artifact(handler, self.application.sequence_packages,
                                  unquote(parsed.path[len(package_prefix):]))
        attachment_prefix = "/api/test/attachments/"
        if parsed.path.startswith(attachment_prefix):
            return self._serve_test_attachment(
                handler,
                unquote(parsed.path[len(attachment_prefix) :]),
            )
        if parsed.path in {"/api/channels", "/api/settings"}:
            return self._json(handler, self.settings.get())
        if parsed.path == "/api/llm/channels":
            return self._json(
                handler,
                self.application.llm_channel_management_payload(),
            )
        if parsed.path == "/api/llm/ocr/settings":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            return self._json(handler, self.application.ocr_model_settings())
        if parsed.path == "/api/search/channels":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise HubRuntimeError("hub.search.invalid_request", "搜索渠道不接受查询参数。")
            return self._json(handler, self.application.search_channels.snapshot())
        if parsed.path == "/api/llm/local-speech/voices":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if (set(query) - {"channel_id", "model_id", "page", "page_size"}
                    or any(len(values) != 1 for values in query.values())):
                raise LocalModelManagementError("model.voice_page_invalid", "The voice page is invalid.")
            channel_id = query.get("channel_id", [""])[0]
            channel = next((item for item in self.application.llm_core_runtime.config_store.load_channels().channels
                            if item.channel_id == channel_id), None)
            if channel is None or query.get("model_id", [""])[0] != "vits_aishell3_zh_int8":
                raise LocalModelManagementError("model.voice_catalog_unavailable", "Select the built-in VITS model.")
            try:
                page, page_size = int(query.get("page", ["1"])[0]), int(query.get("page_size", ["20"])[0])
            except ValueError as error:
                raise LocalModelManagementError("model.voice_page_invalid", "The voice page is invalid.") from error
            return self._json(handler, vits_speaker_page(channel.model_dump(mode="json"), page=page, page_size=page_size))
        if parsed.path == "/api/llm/sovits/imports":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise LocalModelManagementError("model.import_request_invalid", "This operation accepts no host path.")
            importer = self.application.sovits_importer
            dependency_check = self.application.sovits_dependency_settings.read()
            return self._json(handler, {**importer.status(), "capabilities": importer.cached_capabilities(dependency_check)})
        if parsed.path == "/api/napcat/settings":
            return self._json(handler, self._napcat_settings_payload())
        if parsed.path == "/api/framework/settings":
            return self._json(handler, self.application.framework_channel.settings.load().model_dump())
        if parsed.path == "/api/framework/profile":
            return self._json(handler, self.application.framework_channel.profile())
        if parsed.path == "/api/onebot/settings":
            return self._json(
                handler,
                {
                    **self._napcat_settings_payload(),
                    "onebot_server": self.application.onebot_server.health(),
                },
            )
        if parsed.path == "/api/frontend/liveness":
            # The authenticated embed probe must not inspect or advance hub work.
            if not self.embedded or parsed.query:
                return self._json(handler, {"error": "not_found"}, HTTPStatus.NOT_FOUND)
            return self._json(handler, {"alive": True})
        if parsed.path == "/api/health":
            include_mode = self.embedded and query.get("include_desktop_work_mode") == ["true"]
            if include_mode:
                require_local_desktop(self.host, handler.client_address[0], handler.headers)
            status = {"frontend": self.health(), "hub": self.application.health()}
            if include_mode:
                # This owner-bound listener reads its own snapshot without a desktop IPC operation lease.
                status["desktop_work_mode"] = read_desktop_work_mode_status(self.application)
            return self._json(handler, status)
        if parsed.path == "/api/terminal":
            return self._json(
                handler,
                self._terminal_payload(
                    limit=min(int(query.get("limit", ["120"])[0]), 300)
                ),
            )
        if parsed.path == "/api/hub/settings":
            return self._json(handler, self._hub_settings_payload(
                include_prompt_preview=query.get("include_prompt_preview", ["true"])[0] != "false"
            ))
        if parsed.path == "/api/debug/settings":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            return self._json(handler, self._debug_settings_payload())
        if parsed.path == "/api/hub/prompts":
            section = str(query.get("section", ["personality"])[0])
            source = str(query.get("source", ["configuration"])[0])
            if section == "notebook" or source != "configuration":
                return self._json(handler, {
                    "error": "beichen.prompt_requires_desktop_identity",
                }, HTTPStatus.FORBIDDEN)
            return self._json(handler, read_prompt_projection(
                self.application,
                section=section,
                work_mode_id=int(query.get("work_mode_id", ["1"])[0]),
            ))
        if parsed.path == "/api/module01/activity":
            return self._json(handler, self._module01_activity_payload())
        if parsed.path == "/api/module01/settings":
            return self._json(handler, self._module01_settings_payload())
        if parsed.path == "/api/automation":
            return self._json(handler, self.application.automation_payload(
                board=(query.get("board") or [None])[0],
                page=int((query.get("page") or ["1"])[0]),
                page_size=int((query.get("page_size") or ["20"])[0]),
            ))
        if parsed.path == "/api/xingshi/data/catalog":
            return self._json(handler, self._xingshi_module2_data_catalog_payload())
        if parsed.path == "/api/xingshi/data":
            dataset = str((query.get("dataset") or [""])[0])
            cursor = _optional_text((query.get("cursor") or [""])[0])
            return self._json(
                handler,
                self._xingshi_module2_read_payload(
                    dataset,
                    limit=min(
                        200,
                        max(1, int((query.get("limit") or ["50"])[0])),
                    ),
                    cursor=cursor,
                ),
            )
        if parsed.path == "/api/xingshi":
            draft_id = _optional_text((query.get("draft_id") or [""])[0])
            return self._json(handler, self._xingshi_payload(draft_id=draft_id))
        if parsed.path == "/api/xingshi/manual":
            return self._json(
                handler, self.application.xingshi_design_workspace.manual()
            )
        if parsed.path == "/api/xingshi/table":
            table_name = str(query.get("table_name", [""])[0])
            return self._json(
                handler,
                {
                    "table": self.application.xingshi_design_workspace.get_table(
                        table_name
                    ).model_dump(mode="json")
                },
            )
        if parsed.path == "/api/xingshi/records":
            table_name = str(query.get("table_name", [""])[0])
            return self._json(
                handler,
                {
                    "records": [
                        item.model_dump(mode="json")
                        for item in self.application.xingshi_design_workspace.query_records(
                            table_name,
                            contains_text=_optional_text(
                                (query.get("contains_text") or [""])[0]
                            ),
                            limit=min(int(query.get("limit", ["50"])[0]), 200),
                        )
                    ]
                },
            )
        if parsed.path == "/api/sequence":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            return self._json(handler, self._sequence_payload())
        if parsed.path in {"/api/sequence/resources", "/api/sequence/skill", "/api/sequence/skill/package"}:
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            from .sequence_protocol.resource_frontend import NativeSequenceResources

            values = parse_qs(parsed.query, keep_blank_values=True)
            if any(len(items) != 1 for items in values.values()):
                raise ValueError("Expected one value for each Sequence selector")
            selection = {key: items[0] for key, items in values.items()}
            resources = NativeSequenceResources(self.application)
            if parsed.path == "/api/sequence/skill/package":
                pin = selection.pop("content_pin", None)
                filename, data = resources.package(selection, pin)
                return self._meme_binary(handler, data, "application/zip", attachment=filename)
            if parsed.path == "/api/sequence/skill":
                expected = selection.pop("expected", None)
                if selection.get("version") == "":
                    selection["version"] = None
                return self._json(handler, resources.detail(selection, expected))
            if set(selection) - {"view", "offset", "expected"}:
                raise ValueError("Invalid Sequence page selectors")
            offset = selection.get("offset", "0")
            if not offset.isascii() or not offset.isdigit() or len(offset) > 6:
                raise ValueError("Invalid Sequence page")
            return self._json(handler, resources.page(view=selection.get("view"), offset=int(offset),
                                                       expected=selection.get("expected")), compact=True)
        if parsed.path == "/api/responses":
            consumer_id = query.get(
                "consumer_id",
                ["native-browser"],
            )[0]
            run_id = _optional_text((query.get("run_id") or [""])[0])
            deliveries = self.application.runtime.claim_responses(
                adapter=self.adapter.adapter_name,
                instance_id=self.adapter.instance_id,
                consumer_id=consumer_id,
                limit=min(int(query.get("limit", ["20"])[0]), 100),
                lease_seconds=30,
                run_id=run_id,
            )
            return self._json(
                handler,
                {
                    "consumer_id": consumer_id,
                    "deliveries": [item.model_dump(mode="json") for item in deliveries],
                },
            )
        if parsed.path == "/api/trace":
            if "tool_flow" in query.get("view", ()):
                try:
                    require_local_desktop(self.host, handler.client_address[0], handler.headers)
                except LocalModelManagementError:
                    return self._json(handler, {"error": "local_desktop_required"}, HTTPStatus.FORBIDDEN)
                exact = parse_qs(parsed.query, keep_blank_values=True)
                ids = exact.get("trace_record_id", [])
                if (set(exact) != {"trace_record_id", "view"} or exact["view"] != ["tool_flow"]
                        or len(ids) != 1 or not re.fullmatch(r"trc_[0-9a-f]{32}", ids[0])):
                    raise ValueError("Tool flow requires one exact trace record ID.")
                return self._json(handler, read_tool_flow(
                    ids[0], read_trace=self.application.xingshi_graph.trace_repository.get_tool_flow_trace,
                    read_request=self.application.runtime_state.tool_executions.read_tool_flow_request,
                ))
            trace_record_id = query.get("trace_record_id", [None])[0]
            if trace_record_id:
                record = self.application.xingshi_graph.get_trace(trace_record_id)
                return self._json(
                    handler,
                    {"record": record.model_dump(mode="json")},
                )
            run_id = query.get("run_id", [None])[0]
            limit = min(int(query.get("limit", ["100"])[0]), 500)
            values = (
                self.application.xingshi_graph.trace_for_run(
                    run_id,
                    limit=limit,
                )
                if run_id
                else self.application.xingshi_graph.latest_trace(limit=limit)
            )
            return self._json(
                handler,
                {
                    "records": [
                        {
                            "trace_record_id": item.trace_record_id,
                            "category": item.category.value,
                            "name": item.name,
                            "severity": item.severity.value,
                            "run_id": item.run_id,
                            "invocation_id": item.invocation_id,
                            "occurred_at": item.occurred_at.isoformat(),
                        }
                        for item in values
                    ]
                },
            )
        if parsed.path == "/api/system_events":
            limit = max(1, min(int(query.get("limit", ["20"])[0]), 100))
            offset = max(0, int(query.get("offset", ["0"])[0]))
            return self._json(
                handler,
                self.application.runtime_evidence.system_event_page(limit=limit, offset=offset),
            )
        if parsed.path in {
            "/",
            "/channels",
            "/chat",
            "/trace",
            "/sequence",
            "/napcat",
            "/onebot",
            "/settings",
            "/terminal",
            "/hub",
            "/automation",
            "/xingshi",
            "/xingshi/data",
            "/governance",
        }:
            return self._html(handler, self._page(parsed.path))
        self._json(handler, {"error": "not_found"}, HTTPStatus.NOT_FOUND)

    def _require_official_cli_settings(self, handler: BaseHTTPRequestHandler, query: str) -> None:
        if not self.embedded:
            raise OfficialCliError("external_cli_local_desktop_required")
        require_local_desktop(self.host, handler.client_address[0], handler.headers)
        if query:
            raise OfficialCliError("external_cli_invalid_settings")

    def _handle_post(self, handler: BaseHTTPRequestHandler) -> None:
        parsed = urlparse(handler.path)
        if parsed.path in {_EXTERNAL_CLI_SETTINGS, _EXTERNAL_CLI_LOGIN}:
            self._require_official_cli_settings(handler, parsed.query)
            payload = self._read_json(handler, max_bytes=4096)
            if parsed.path == _EXTERNAL_CLI_SETTINGS:
                return self._json(handler, self._official_cli_agents.save(payload))
            if payload.keys() != {"cli_id"}:
                raise OfficialCliError("external_cli_invalid_settings")
            self._official_cli_agents.launch_login(payload["cli_id"])
            return self._json(handler, {"login_window_started": True})
        limit = 32 * 1024 * 1024
        if parsed.path == "/api/llm/models/test":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise LocalModelManagementError("model.test_request_invalid", "The model test accepts no query parameters.")
            limit = 1024
        if parsed.path == "/api/llm/sovits/dependencies/check":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise LocalModelManagementError("model.dependency_check_request_invalid", "The dependency check accepts no query parameters.")
            limit = 1024
        if parsed.path.startswith("/api/memes"):
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.path not in {"/api/memes/mutate", "/api/memes/import"} or parsed.query:
                raise MemeLibraryError("invalid_request", "图库写入入口或参数无效")
            limit = 14 * 1024 * 1024 if parsed.path == "/api/memes/import" else 128 * 1024
        if parsed.path.startswith("/api/llm/sovits/imports"):
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise LocalModelManagementError("model.import_request_invalid", "Voice imports accept selected bytes, not host paths.")
            limit = 4 * ((1024 * 1024 + 2) // 3) + 8192 if parsed.path.endswith("/chunk") else 32768
        payload = self._read_json(handler, max_bytes=limit)
        if parsed.path == "/api/memes/mutate":
            return self._json(handler, self._mutate_meme_library(payload))
        if parsed.path == "/api/memes/import":
            if set(payload) != {"name", "category_id", "tag_ids", "data_base64", "expected_revision"}:
                raise MemeLibraryError("invalid_request", "导入仅接受图片字节、名称、已有分类和标签")
            self._validate_meme_fields(payload)
            encoded = payload["data_base64"]
            if (not isinstance(encoded, str) or not encoded
                    or len(encoded) > 4 * ((10 * 1024 * 1024 + 2) // 3)):
                raise MemeLibraryError("image_too_large", "图片不能为空且不能超过10 MiB")
            try:
                data = base64.b64decode(encoded, validate=True)
            except (binascii.Error, ValueError) as exc:
                raise MemeLibraryError("invalid_image", "图片编码无效") from exc
            return self._json(handler, self.application.meme_library.import_bytes(
                data, payload["name"], payload["category_id"], payload["tag_ids"],
                payload["expected_revision"],
            ))
        if parsed.path in {
            "/api/sequence/uploads", "/api/sequence/interfaces",
            "/api/sequence/interfaces/delete",
        }:
            return self._json(handler, {
                "error": "sequence_human_write_disabled",
                "message": "Sequence construction is available only to Beichen's governed capability chain.",
                "applied": False,
            }, HTTPStatus.FORBIDDEN)
        if parsed.path in _XINGSHI_GOVERNED_MUTATION_PATHS:
            return self._json(
                handler,
                {
                    "error": "xingshi.formal_governance_adapter_unavailable",
                    "message": (
                        "Formal graph mutation requires an immutable JSON proposal "
                        "and a verified governance approval receipt."
                    ),
                    "formal_mutation_applied": False,
                },
                HTTPStatus.LOCKED,
            )
        if parsed.path == "/api/settings":
            if isinstance(payload.get("roles"), dict):
                return self._json(
                    handler,
                    self.settings.update_roles(dict(payload["roles"])),
                )
            channel_id = str(payload["channel_id"])
            model_id = str(payload["model_id"])
            result = self.settings.update(
                channel_id=channel_id,
                model_id=model_id,
            )
            return self._json(handler, result)
        if parsed.path == "/api/llm/channels":
            return self._json(
                handler,
                self.application.save_llm_channel(payload),
            )
        if parsed.path == "/api/llm/models/test":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            return self._json(handler, self.test_registered_model_connection(payload))
        if parsed.path == "/api/llm/ocr/settings":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if set(payload) != {"model_id"} or not isinstance(payload["model_id"], str):
                raise HubRuntimeError("hub.ocr.invalid_request", "请选择已登记的 OCR 模型。")
            return self._json(handler, self.application.ocr_model_settings(payload["model_id"]))
        if parsed.path == "/api/search/channels":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if parsed.query:
                raise HubRuntimeError("hub.search.invalid_request", "搜索渠道不接受查询参数。")
            return self._json(handler, self.application.search_channels.apply_from_native_editor(payload))
        if parsed.path == "/api/llm/sovits/open-model-directory":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            if payload:
                raise LocalModelManagementError("model.directory_request_invalid", "This operation accepts no model path.")
            return self._json(handler, open_sovits_model_directory(self.application.sovits_paths))
        if parsed.path == "/api/llm/sovits/dependencies/check":
            if payload:
                raise LocalModelManagementError("model.dependency_check_request_invalid", "The dependency check accepts no path or configuration.")
            return self._json(handler, self.application.sovits_dependency_settings.check())
        if parsed.path == "/api/llm/sovits/references/import":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            with self._model_management_lock:
                imported = import_sovits_reference(self.application.sovits_paths, payload)
            return self._json(handler, imported)
        if parsed.path in {"/api/llm/sovits/imports", "/api/llm/sovits/imports/chunk", "/api/llm/sovits/imports/complete", "/api/llm/sovits/imports/cancel"}:
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            importer = self.application.sovits_importer
            if parsed.path.endswith("/chunk"):
                return self._json(handler, importer.upload(payload))
            if parsed.path.endswith(("/complete", "/cancel")):
                if set(payload) != {"task_id"}:
                    raise LocalModelManagementError("model.import_request_invalid", "This operation requires one preparation task.")
                operation = importer.complete if parsed.path.endswith("/complete") else importer.cancel
                return self._json(handler, operation(payload["task_id"]))
            return self._json(handler, importer.begin(payload))
        if parsed.path == "/api/llm/channels/delete":
            return self._json(
                handler,
                self.application.delete_llm_channel(str(payload["channel_id"])),
            )
        if parsed.path == "/api/framework/settings":
            return self._json(handler, self.application.framework_channel.settings.update(payload))
        if parsed.path in {"/api/napcat/settings", "/api/onebot/settings"}:
            return self._json(handler, self._update_napcat_settings(payload))
        if parsed.path == "/api/onebot/login_identity/refresh":
            if payload:
                raise ValueError("This operation accepts no account or action parameters.")
            return self._json(handler, self.application.onebot_server.refresh_login_identity())
        if parsed.path == "/api/hub/settings":
            return self._json(handler, self._update_hub_settings(payload))
        if parsed.path == "/api/debug/settings":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            return self._json(handler, self._update_debug_settings(payload))
        if parsed.path == "/api/module01/settings":
            return self._json(handler, self._update_module01_settings(payload))
        if parsed.path == "/api/automation/free_plan/disable":
            return self._json(
                handler,
                self.application.disable_schedule(str(payload["schedule_id"])),
            )
        if parsed.path == "/api/automation/free_plan/delete":
            return self._json(
                handler,
                self.application.delete_schedule(str(payload["schedule_id"])),
            )
        if parsed.path == "/api/automation/tasks":
            return self._json(
                handler,
                self.application.update_automation_task(payload),
            )
        if parsed.path == "/api/automation/tasks/run_once":
            return self._json(
                handler,
                {
                    "result": self.application.run_automation_task_once(
                        str(payload["task_id"])
                    )
                },
            )
        if parsed.path == "/api/xingshi/tables":
            table = self.application.xingshi_design_workspace.upsert_table(payload)
            return self._json(handler, {"table": table.model_dump(mode="json")})
        if parsed.path == "/api/xingshi/records":
            record_id = _optional_text(payload.get("record_id"))
            if record_id:
                record = self.application.xingshi_design_workspace.update_record(
                    record_id=record_id,
                    summary=_optional_text(payload.get("summary")),
                    content=payload.get("content"),
                    require_llm_edit=False,
                )
            else:
                record = self.application.xingshi_design_workspace.insert_record(
                    table_name=str(payload["table_name"]),
                    summary=str(payload.get("summary", "")),
                    content=dict(payload.get("content", {})),
                    source_ref=_optional_text(payload.get("source_ref")),
                    require_llm_edit=False,
                )
            return self._json(handler, {"record": record.model_dump(mode="json")})
        if parsed.path == "/api/xingshi/drafts/replace":
            xsy_draft = (
                self.application.xingshi_design_workspace.replace_draft_snapshot(
                    str(payload["draft_id"]),
                    dict(payload["draft"]),
                    tables=[
                        dict(item)
                        for item in payload.get("tables", [])
                        if isinstance(item, dict)
                    ],
                )
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/nodes":
            xsy_draft = self.application.xingshi_design_workspace.upsert_node(
                str(payload["draft_id"]),
                dict(payload["node"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/nodes/move":
            xsy_draft = self.application.xingshi_design_workspace.move_node(
                str(payload["draft_id"]),
                node_id=str(payload["node_id"]),
                position=dict(payload["position"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/nodes/delete":
            xsy_draft = self.application.xingshi_design_workspace.delete_node(
                str(payload["draft_id"]),
                node_id=str(payload["node_id"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/edges":
            xsy_draft = self.application.xingshi_design_workspace.connect_edge(
                str(payload["draft_id"]),
                dict(payload["edge"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/edges/build":
            return self._json(handler, self._build_xingshi_edge(payload))
        if parsed.path == "/api/xingshi/edges/build_preview":
            return self._json(handler, self._preview_xingshi_edge_build(payload))
        if parsed.path == "/api/xingshi/edges/delete":
            xsy_draft = self.application.xingshi_design_workspace.delete_edge(
                str(payload["draft_id"]),
                edge_id=str(payload["edge_id"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/annotations":
            xsy_draft = self.application.xingshi_design_workspace.upsert_annotation(
                str(payload["draft_id"]),
                dict(payload["annotation"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/annotations/delete":
            xsy_draft = self.application.xingshi_design_workspace.delete_annotation(
                str(payload["draft_id"]),
                annotation_id=str(payload["annotation_id"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/views":
            xsy_draft = self.application.xingshi_design_workspace.upsert_view_group(
                str(payload["draft_id"]),
                dict(payload["view_group"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/validate":
            validation = self.application.xingshi_design_workspace.validate_draft(
                str(payload["draft_id"])
            )
            return self._json(
                handler,
                {"validation": validation.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/publish":
            graph = self.application.xingshi_design_workspace.publish_draft(
                str(payload["draft_id"])
            )
            return self._json(
                handler,
                {"published_graph": graph.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/node_review":
            xsy_draft = self.application.xingshi_design_workspace.refresh_node_review(
                str(payload["draft_id"]),
                node_id=str(payload["node_id"]),
            )
            return self._json(
                handler,
                {"draft": xsy_draft.model_dump(mode="json")},
            )
        if parsed.path == "/api/xingshi/node_build":
            return self._json(handler, self._build_xingshi_node(payload))
        if parsed.path == "/api/xingshi/node_build_preview":
            return self._json(handler, self._preview_xingshi_node_build(payload))
        if parsed.path == "/api/xingshi/node_test_run":
            return self._json(handler, self._run_xingshi_node_test(payload))
        if parsed.path == "/api/xingshi/assist_request":
            return self._json(
                handler,
                self._submit_xingshi_assist_request(payload),
                HTTPStatus.ACCEPTED,
            )
        if parsed.path == "/api/test/attachments":
            return self._json(
                handler,
                self._store_test_attachment(payload),
                HTTPStatus.CREATED,
            )
        if parsed.path == "/api/test/speech/transcribe":
            return self._json(
                handler,
                self._transcribe_test_audio(payload),
            )
        if parsed.path == "/api/test/speech/synthesize":
            return self._json(
                handler,
                self._synthesize_test_audio(payload),
                HTTPStatus.CREATED,
            )
        if parsed.path == "/api/chat":
            forbidden_authority_fields = {
                "actor_id",
                "actor_name",
                "channel_id",
                "model_id",
                "source_proof",
                "workspace_id",
            }.intersection(payload)
            if forbidden_authority_fields:
                raise ValueError("chat_authority_fields_are_host_owned")
            selected = self.settings.get()["selected"]
            if selected is None:
                raise ValueError("No enabled chat route is available.")
            text = str(payload.get("text", "")).strip()
            raw_interaction = payload.get("interaction_response")
            interaction_response: dict[str, Any] | None = None
            if raw_interaction is not None:
                if not isinstance(raw_interaction, dict) or set(raw_interaction) not in (
                    {"run_id", "interaction_id", "kind"},
                    {"run_id", "interaction_id", "kind", "decision"},
                ):
                    raise ValueError("chat_interaction_response_invalid")
                run_id = raw_interaction.get("run_id")
                interaction_id = raw_interaction.get("interaction_id")
                if (
                    not isinstance(run_id, str)
                    or not run_id.strip()
                    or not isinstance(interaction_id, str)
                    or not interaction_id.strip()
                ):
                    raise ValueError("chat_interaction_response_invalid")
                try:
                    interaction_kind = InteractionKind(raw_interaction.get("kind"))
                    decision = (
                        InteractionDecision(raw_interaction["decision"])
                        if raw_interaction.get("decision") is not None
                        else None
                    )
                except (TypeError, ValueError) as exc:
                    raise ValueError("chat_interaction_response_invalid") from exc
                if (
                    interaction_kind == InteractionKind.INPUT
                    and decision not in {None, InteractionDecision.CANCELLED}
                ) or (
                    interaction_kind == InteractionKind.CONFIRMATION
                    and decision is None
                ):
                    raise ValueError("chat_interaction_response_invalid")
                interaction_response = {
                    "run_id": run_id,
                    "interaction_id": interaction_id,
                    "kind": interaction_kind,
                    "decision": decision,
                }
            attachment_ids = payload.get("attachment_ids", [])
            if (
                not isinstance(attachment_ids, list)
                or len(attachment_ids) > 8
                or any(not isinstance(item, str) for item in attachment_ids)
                or len(set(attachment_ids)) != len(attachment_ids)
            ):
                raise ValueError("chat_attachments_invalid")
            with self._test_attachment_lock:
                try:
                    attachments = [
                        self._test_attachments[attachment_id]
                        for attachment_id in attachment_ids
                    ]
                except KeyError as exc:
                    raise ValueError("chat_attachment_not_found") from exc
            if not text and not attachments and interaction_response is None:
                raise ValueError("Message text or an attachment is required.")
            if interaction_response is not None and (
                interaction_response["kind"] == InteractionKind.CONFIRMATION
                or interaction_response["decision"] == InteractionDecision.CANCELLED
            ) and (text or attachments):
                raise ValueError("chat_interaction_response_invalid")
            submission = {
                "text": text,
                "channel_id": str(selected["channel_id"]),
                "model_id": str(selected["model_id"]),
                "session_id": str(payload.get("session_id", "native-session")),
                "actor_id": "local-user",
                "actor_name": "Local User",
                "page_context": dict(payload.get("page_context", {}))
                if isinstance(payload.get("page_context"), dict)
                else {},
                "control_mode": ControlMode(
                    str(payload.get("control_mode", "project"))
                ),
                "work_mode_id": int(payload.get("work_mode_id", 1)),
            }
            if attachments:
                submission["attachments"] = attachments
            if interaction_response is None:
                result = self.adapter.submit_message(**submission)
            else:
                result = self.adapter.submit_interaction(
                    **submission,
                    run_id=interaction_response["run_id"],
                    interaction_id=interaction_response["interaction_id"],
                    interaction_kind=interaction_response["kind"],
                    decision=interaction_response["decision"],
                )
            return self._json(handler, result, HTTPStatus.ACCEPTED)
        if parsed.path == "/api/sequence/protocols/run":
            return self._json(
                handler,
                {
                    "error": "sequence_direct_run_retired",
                    "execution_allowed": False,
                    "message": (
                        "Ability protocols can run only through the disclosed "
                        "Beichen capability execution path."
                    ),
                },
                HTTPStatus.GONE,
            )
        if parsed.path == "/api/sequence/packages/export":
            require_local_desktop(self.host, handler.client_address[0], handler.headers)
            from .sequence_protocol.package_frontend import export_request
            return self._json(handler, export_request(self.application.sequence_packages, payload))
        if parsed.path == "/api/responses/ack":
            result = self.application.runtime.ack_response(
                str(payload["response_id"]),
                consumer_id=str(payload["consumer_id"]),
                lease_id=str(payload["lease_id"]),
            )
            return self._json(handler, result.model_dump(mode="json"))
        if parsed.path == "/api/responses/nack":
            result = self.application.runtime.nack_response(
                str(payload["response_id"]),
                consumer_id=str(payload["consumer_id"]),
                lease_id=str(payload["lease_id"]),
                retryable=bool(payload.get("retryable", True)),
                error_code=payload.get("error_code"),
            )
            return self._json(handler, result.model_dump(mode="json"))
        self._json(handler, {"error": "not_found"}, HTTPStatus.NOT_FOUND)

    def _sequence_payload(self) -> dict[str, Any]:
        catalog = self.application.sequence_protocols.snapshot(include_on_request=True)
        protocols = self.application.sequence_protocols.list_protocols(
            include_on_request=True
        )
        interface_catalog = self._sequence_interface_catalog()
        upload_dir = (
            self.application.project_root
            / "runtime_state"
            / "beichen_hub"
            / "sequence_protocol_uploads"
        )
        upload_dir.mkdir(parents=True, exist_ok=True)
        return {
            "catalog": catalog.model_dump(mode="json"),
            "protocols": [standard_guidance_protocol_projection(item) for item in protocols],
            "tool_system": {
                "registry": self.application.capability_registry.inspection_snapshot(),
                "disclosure": (
                    self.application.runtime_state.capability_disclosures.inspection_summary()
                ),
                "execution": dict(self.application.capability_executor.health()),
                "sequence_runtime": dict(self.application.sequence_runtime.health()),
            },
            "protocol_docs": self._sequence_protocol_docs(protocols),
            "interface_catalog": interface_catalog.model_dump(mode="json"),
            "interface_docs": self._sequence_interface_docs(
                interface_catalog.interfaces
            ),
            "node_types": [item.value for item in ProtocolNodeType],
            "interface_kinds": [item.value for item in ProtocolInterfaceKind],
            "interface_tables": self._sequence_interface_tables(
                interface_catalog.interfaces
            ),
            "candidate_store": "managed_sequence_candidates",
            "package_candidates": self.application.sequence_packages.list_candidates(),
            "routes": self.application.available_model_routes(),
        }

    def _sequence_protocol_docs(
        self,
        protocols: tuple[AbilityProtocol, ...],
    ) -> dict[str, dict[str, str]]:
        docs: dict[str, dict[str, str]] = {}
        for protocol in protocols:
            if protocol.protocol_id in STANDARD_GUIDE_IDS:
                docs[protocol.protocol_id] = {
                    "protocol_id": protocol.protocol_id,
                    "title": protocol.protocol_name,
                    "registration_prompt": "",
                    "content": protocol.description,
                }
                continue
            metadata = protocol.metadata or {}
            content = str(metadata.get("protocol_markdown") or "").strip()
            if not content:
                content = self._fallback_protocol_markdown(protocol)
            docs[protocol.protocol_id] = {
                "protocol_id": protocol.protocol_id,
                "title": protocol.protocol_name,
                "registration_prompt": str(metadata.get("registration_prompt") or ""),
                "content": content,
            }
        return docs

    def _sequence_interface_docs(
        self,
        interfaces: tuple[ProtocolInterfaceCard, ...],
    ) -> dict[str, dict[str, str]]:
        docs: dict[str, dict[str, str]] = {}
        for card in interfaces:
            if card.kind != ProtocolInterfaceKind.SKILL:
                continue
            path = self._workspace_relative_file(card.ref_id)
            content = ""
            if path is not None:
                try:
                    content = path.read_text(encoding="utf-8")
                except OSError:
                    content = ""
            docs[f"{card.kind.value}:{card.ref_id}"] = {
                "kind": card.kind.value,
                "ref_id": card.ref_id,
                "title": card.display_name,
                "content": content,
            }
        return docs

    def _workspace_relative_file(self, value: str) -> Path | None:
        candidate = (self.application.project_root / value).resolve()
        root = self.application.project_root.resolve()
        if (
            candidate.exists()
            and candidate.is_file()
            and (candidate == root or str(candidate).startswith(str(root) + os.sep))
        ):
            return candidate
        return None

    @staticmethod
    def _fallback_protocol_markdown(protocol: AbilityProtocol) -> str:
        node_lines = "\n".join(
            f"- `{node.node_id}` ({node.node_type.value}): {node.title}"
            for node in protocol.nodes
        )
        return (
            f"# {protocol.protocol_name}\n\n"
            f"{protocol.description}\n\n"
            f"- Protocol ID: `{protocol.protocol_id}`\n"
            f"- Version: `{protocol.version}`\n"
            f"- Entry node: `{protocol.entry_node}`\n\n"
            "## Nodes\n\n"
            f"{node_lines or '- None'}\n"
        )

    def _module01_activity_payload(self) -> dict[str, Any]:
        hub = self.application.health()
        traces = self.application.xingshi_graph.latest_trace(limit=240)
        waiting_records = self.application.runtime.list_waiting_run_records()
        run_ids: list[str] = []
        for record in waiting_records:
            run_id = str(record.state.run_id)
            if run_id not in run_ids:
                run_ids.append(run_id)
        for item in traces:
            if item.run_id is not None and str(item.run_id) not in run_ids:
                run_ids.append(str(item.run_id))
            if len(run_ids) >= 32:
                break

        runs: list[dict[str, Any]] = []
        projection_gaps: list[dict[str, str]] = []
        for run_id in run_ids:
            try:
                state = self.application.runtime.get_run(run_id)
            except Exception as exc:
                projection_gaps.append(
                    {
                        "code": "module01.activity.run_projection_unavailable",
                        "run_id": run_id,
                        "detail": type(exc).__name__,
                    }
                )
                continue
            information = None
            try:
                information = self.application.runtime_state.information_control.query(
                    event_id=str(state.inbound_event_id)
                )
            except Exception as exc:
                projection_gaps.append(
                    {
                        "code": "module01.activity.information_projection_unavailable",
                        "run_id": run_id,
                        "detail": type(exc).__name__,
                    }
                )
            deliveries: list[dict[str, Any]] = []
            try:
                deliveries = [
                    {
                        "response_id": str(item.response_id),
                        "status": item.status.value,
                        "sent_at": (
                            item.sent_at.isoformat() if item.sent_at is not None else None
                        ),
                        "error_code": item.error_code,
                    }
                    for item in self.application.runtime.inspect_run_responses(run_id)
                ]
            except Exception as exc:
                projection_gaps.append(
                    {
                        "code": "module01.activity.delivery_projection_unavailable",
                        "run_id": run_id,
                        "detail": type(exc).__name__,
                    }
                )
            information_payload = (
                {
                    "information_id": information.information_id,
                    "status": information.status.value,
                    "revision": information.revision,
                    "boundary_at": (
                        information.boundary_at.isoformat()
                        if information.boundary_at is not None
                        else None
                    ),
                    "experience_order": information.experience_order,
                    "final_hash": information.final_hash,
                    "journal_sequence": (
                        information.journal_receipt.sequence
                        if information.journal_receipt is not None
                        else None
                    ),
                    "error_code": information.error_code,
                }
                if information is not None
                else None
            )
            runs.append(
                {
                    "run_id": run_id,
                    "status": state.status.value,
                    "phase": state.phase.value if state.phase is not None else None,
                    "revision": state.revision,
                    "current_invocation_id": state.current_invocation_id,
                    "created_at": state.created_at.isoformat(),
                    "updated_at": state.updated_at.isoformat(),
                    "started_at": (
                        state.started_at.isoformat()
                        if state.started_at is not None
                        else None
                    ),
                    "waiting": (
                        {
                            "interaction_id": state.pending_interaction.interaction_id,
                            "kind": state.pending_interaction.kind.value,
                            "subject": state.pending_interaction.subject,
                            "expires_at": (
                                state.pending_interaction.expires_at.isoformat()
                                if state.pending_interaction.expires_at is not None
                                else None
                            ),
                        }
                        if state.pending_interaction is not None
                        else None
                    ),
                    "information": information_payload,
                    "deliveries": deliveries,
                    "stage": self._module01_run_stage(
                        status=state.status.value,
                        phase=state.phase.value if state.phase is not None else None,
                        information_status=(
                            information.status.value
                            if information is not None
                            else None
                        ),
                        delivery_statuses=[item["status"] for item in deliveries],
                    ),
                }
            )

        timeline = [
            {
                "trace_record_id": item.trace_record_id,
                "stage": stage,
                "name": item.name,
                "severity": item.severity.value,
                "source_component": item.source_component,
                "run_id": item.run_id,
                "invocation_id": item.invocation_id,
                "event_id": item.event_id,
                "tool_call_id": item.tool_call_id,
                "occurred_at": item.occurred_at.isoformat(),
            }
            for item in traces
            if (stage := self._module01_trace_stage(item)) is not None
        ][:120]
        try:
            delivered = self.application.response_delivery.list_delivered(limit=40)
        except Exception as exc:
            delivered = ()
            projection_gaps.append(
                {
                    "code": "module01.activity.delivered_projection_unavailable",
                    "run_id": "",
                    "detail": type(exc).__name__,
                }
            )
        timeline.extend(
            {
                "trace_record_id": f"delivery:{item.response_id}",
                "stage": "reliable_delivery",
                "name": "response.delivery.delivered",
                "severity": "info",
                "source_component": "beichen.response_delivery",
                "run_id": (
                    str(item.response.run_id) if item.response is not None else None
                ),
                "invocation_id": None,
                "event_id": (
                    str(item.response.inbound_event_id)
                    if item.response is not None
                    else None
                ),
                "tool_call_id": None,
                "occurred_at": (
                    item.sent_at.isoformat() if item.sent_at is not None else None
                ),
            }
            for item in delivered
        )
        timeline.sort(key=lambda item: item.get("occurred_at") or "", reverse=True)

        stage_counts = {item["id"]: 0 for item in self._module01_stage_catalog()}
        for run in runs:
            stage_counts[run["stage"]] += 1
        status_counts = dict(hub.get("status_counts") or {})
        delivery_health = dict(
            (hub.get("component_health") or {}).get("response_delivery") or {}
        )
        stage_counts["queued"] = int(status_counts.get("queued", 0))
        stage_counts["waiting_recovery"] = int(
            status_counts.get("waiting_for_input", 0)
        ) + int(status_counts.get("waiting_for_confirmation", 0))
        stage_counts["output"] = int(delivery_health.get("pending", 0)) + int(
            delivery_health.get("leased", 0)
        )
        stage_counts["reliable_delivery"] = int(
            delivery_health.get("delivered", 0)
        )
        global_stage_ids = {
            "queued",
            "waiting_recovery",
            "output",
            "reliable_delivery",
        }
        stages = [
            {
                **item,
                "count": stage_counts[item["id"]],
                "count_scope": (
                    "global" if item["id"] in global_stage_ids else "recent_sample"
                ),
            }
            for item in self._module01_stage_catalog()
        ]
        return {
            "schema_version": "1.0",
            "projection_source": {
                "runtime": "BeichenRuntime.health/get_run",
                "information": "InformationControlRepository.query(read-only)",
                "model_and_tools": "XingshiTraceRepository.latest(read-only sample)",
                "output": "ResponseDeliveryService.health/list_delivered",
                "ui_is_fact_source": False,
            },
            "runtime": {
                "status": hub.get("status"),
                "lifecycle_status": hub.get("lifecycle_status"),
                "generation": hub.get("generation"),
                "accepting_events": hub.get("accepting_events"),
                "queued_runs": hub.get("queued_runs", 0),
                "active_runs": hub.get("active_runs", 0),
                "waiting_runs": hub.get("waiting_runs", 0),
            },
            "stages": stages,
            "runs": runs,
            "timeline": timeline[:120],
            "coverage": {
                "trace_sample_limit": 240,
                "correlated_run_limit": 32,
                "timeline_limit": 120,
                "global_stage_ids": sorted(global_stage_ids),
                "sample_stage_ids": sorted(
                    set(stage_counts) - global_stage_ids
                ),
            },
            "projection_gaps": projection_gaps,
            "limitations": [
                {
                    "code": "module01.activity.position_list_api_unavailable",
                    "todo": (
                        "后端需提供带权限过滤的活动运行位置列表；当前明细由近期 trace "
                        "关联 run_id 后逐项调用 runtime.get_run；页面明确区分全局计数与近期样本计数。"
                    ),
                }
            ],
        }

    @staticmethod
    def _module01_stage_catalog() -> list[dict[str, str]]:
        return [
            {"id": "queued", "label": "排队", "detail": "渠道已保存，尚未代表北辰接收"},
            {"id": "received", "label": "实际接收", "detail": "运行位置已领取并固定接收边界"},
            {"id": "standardized_m01", "label": "标准化 / M01", "detail": "最终标准信息及经历回执"},
            {"id": "model", "label": "模型", "detail": "上下文、Prompt 与唯一人格模型调用"},
            {"id": "tool", "label": "工具", "detail": "工具请求、执行与结果处理"},
            {"id": "waiting_recovery", "label": "等待 / 恢复", "detail": "精确等待、崩溃恢复与异常隔离"},
            {"id": "output", "label": "输出", "detail": "候选与 outbox 仍待可靠发送"},
            {"id": "reliable_delivery", "label": "可靠发送", "detail": "发送边界已有 delivered / sent_at 证明"},
        ]

    @staticmethod
    def _module01_run_stage(
        *,
        status: str,
        phase: str | None,
        information_status: str | None,
        delivery_statuses: list[str],
    ) -> str:
        if "delivered" in delivery_statuses:
            return "reliable_delivery"
        if any(value in {"pending", "leased"} for value in delivery_statuses):
            return "output"
        if status in {"waiting_for_input", "waiting_for_confirmation"}:
            return "waiting_recovery"
        if status == "queued" or information_status == "admitted":
            return "queued"
        if phase in {"executing_tool", "processing_tool_result"}:
            return "tool"
        if phase in {
            "loading_context",
            "rendering_prompt",
            "calling_model",
            "processing_model_output",
        }:
            return "model"
        if phase in {"finalizing", "persisting"}:
            return "output"
        if information_status in {"standardized", "journal_pending", "journaled"}:
            return "standardized_m01"
        if information_status in {"claimed", "conflict", "failed"} or status == "running":
            return "received"
        return "waiting_recovery"

    @staticmethod
    def _module01_trace_stage(item: Any) -> str | None:
        category = item.category.value
        name = str(item.name)
        if category in {"inbound_event", "submission"}:
            return "queued"
        if category == "run_state":
            payload = item.payload if isinstance(item.payload, dict) else {}
            return NativePseudoFrontend._module01_run_stage(
                status=str(payload.get("status") or ""),
                phase=_optional_text(payload.get("phase")),
                information_status=None,
                delivery_statuses=[],
            )
        if category in {"llm_request", "llm_event", "model_output"}:
            return "model"
        if category in {"tool_call", "tool_result"}:
            return "tool"
        if category == "response":
            return "output"
        if category == "error" or any(
            token in name for token in ("wait", "resume", "recover", "crash", "quarant")
        ):
            return "waiting_recovery"
        return None

    def _module01_settings_payload(self) -> dict[str, Any]:
        model_settings = self.settings.get()
        snapshot = self.application.personality_model.snapshot()
        state = snapshot.state
        primary = model_settings.get("roles", {}).get("primary_chat")
        routes = model_settings.get("role_routes", {}).get("primary_chat", [])
        active_binding = (
            state.binding.model_dump(mode="json") if state is not None else primary
        )
        selected_route = next(
            (
                item
                for item in routes
                if active_binding is not None
                and item.get("channel_id") == active_binding.get("channel_id")
                and item.get("model_id") == active_binding.get("model_id")
            ),
            None,
        )
        runtime_policy = self.application.module01_runtime_settings()
        agent = runtime_policy.agent
        budget = runtime_policy.responsibility
        probe = state.capacity_probe if state is not None else None
        return {
            "schema_version": runtime_policy.schema_version,
            "revision": runtime_policy.revision,
            "effective_boundary": {
                "agent": "next_safe_boundary",
                "responsibility": "new_authorizations_and_renewals",
                "existing_accounts_rewritten": False,
                "existing_reservations_rewritten": False,
                "conversation_debug": "conversation_read",
            },
            "personality_model": {
                "status": snapshot.status.value,
                "failure_reason": (
                    snapshot.failure_reason.value
                    if snapshot.failure_reason is not None
                    else None
                ),
                "binding": active_binding,
                "revision": snapshot.expected_revision,
                "generation": state.generation if state is not None else None,
                "user_max_concurrency": (
                    state.user_max_concurrency if state is not None else 1
                ),
                "probe": {
                    "status": probe.status.value if probe is not None else None,
                    "probed_capacity": (
                        probe.probed_capacity if probe is not None else None
                    ),
                    "probed_at": (
                        probe.probed_at.isoformat()
                        if probe is not None and probe.probed_at is not None
                        else None
                    ),
                    "configuration_fingerprint": (
                        probe.configuration_fingerprint if probe is not None else None
                    ),
                    "failure_reason": (
                        probe.failure_reason.value
                        if probe is not None and probe.failure_reason is not None
                        else None
                    ),
                },
                "channel_hard_limit": (
                    selected_route.get("max_concurrent")
                    if selected_route is not None
                    else None
                ),
                "effective_concurrency": (
                    state.effective_capacity if state is not None else 1
                ),
                "routes": routes,
            },
            "context_limits": {
                "max_context_tokens": agent.max_context_tokens,
                "max_model_output_tokens": agent.max_model_output_tokens,
                "reserved_output_tokens": agent.reserved_output_tokens,
                "max_input_tokens": (
                    agent.max_context_tokens - agent.reserved_output_tokens
                ),
                "max_transcript_bytes": agent.max_transcript_bytes,
                "compaction_target_ratio": agent.compaction_target_ratio,
                "dynamic_history_limit": None,
            },
            "conversation_debug": runtime_policy.conversation_debug.model_dump(
                mode="json"
            ),
            "soft_budget": {
                "initial": budget.initial_grant(),
                "renewal": budget.renewal_grant(),
                "no_progress_review_windows": budget.no_progress_review_windows,
            },
            "emergency_boundaries": {
                "max_active_seconds": agent.max_active_seconds,
                "default_hard_limits": {
                    str(key): value for key, value in budget.default_hard_limits.items()
                },
                "crash_loop_fuse_count": budget.crash_loop_fuse_count,
                "max_consecutive_failed_tool_batches": (
                    agent.max_consecutive_failed_tool_batches
                ),
                "interaction_timeout_seconds": agent.interaction_timeout_seconds,
                "default_wait_review_milliseconds": (
                    budget.default_wait_review_milliseconds
                ),
            },
            "controls": {
                "conversation_debug": {
                    "writable": True,
                    "action": "update_runtime_policy",
                    "requires_expected_revision": True,
                },
                "personality_model": {
                    "writable": True,
                    "endpoint": "/api/module01/settings",
                    "action": "update_personality_runtime",
                    "requires_expected_revision": True,
                },
                "context_limits": {
                    "writable": True,
                    "action": "update_runtime_policy",
                    "requires_expected_revision": True,
                },
                "soft_budget": {
                    "writable": True,
                    "action": "update_runtime_policy",
                    "requires_expected_revision": True,
                },
                "emergency_boundaries": {
                    "writable": True,
                    "action": "update_runtime_policy",
                    "requires_expected_revision": True,
                },
            },
            "compatibility": {
                "legacy_hub_settings_endpoint": "/api/hub/settings",
                "hidden_from_module01_primary_settings": [
                    "fallback_chat",
                    "qq_reply_model",
                    "max_model_invocations",
                    "max_tool_calls",
                ],
            },
        }

    def _update_module01_settings(self, payload: dict[str, Any]) -> dict[str, Any]:
        action = payload.get("action")
        if action == "update_runtime_policy":
            return self._update_module01_runtime_policy(payload)
        if action != "update_personality_runtime":
            raise ValueError("unsupported module01 settings action")
        allowed = {"action", "expected_revision", "personality_model"}
        unknown = set(payload) - allowed
        if unknown:
            raise ValueError(
                "unsupported module01 setting fields: "
                + ", ".join(sorted(unknown))
            )
        expected_revision = payload.get("expected_revision")
        if not isinstance(expected_revision, int) or isinstance(expected_revision, bool):
            raise ValueError("expected_revision must be an integer")
        personality = payload.get("personality_model")
        if not isinstance(personality, dict):
            raise ValueError("personality_model must be an object")
        unknown_personality = set(personality) - {
            "channel_id",
            "model_id",
            "user_max_concurrency",
        }
        if unknown_personality:
            raise ValueError(
                "unsupported personality model fields: "
                + ", ".join(sorted(unknown_personality))
            )
        channel_id = str(personality.get("channel_id") or "").strip()
        model_id = str(personality.get("model_id") or "").strip()
        user_max_concurrency = personality.get("user_max_concurrency")
        if not channel_id or not model_id:
            raise ValueError("personality model channel_id and model_id are required")
        if not isinstance(user_max_concurrency, int) or isinstance(
            user_max_concurrency, bool
        ):
            raise ValueError("user_max_concurrency must be an integer")
        result = self.settings.update_personality_runtime(
            channel_id=channel_id,
            model_id=model_id,
            user_max_concurrency=user_max_concurrency,
            expected_revision=expected_revision,
        )
        actual_revision = (result.get("personality_model") or {}).get("revision")
        return {
            "receipt": {
                "receipt_id": f"module01-setting-{uuid4().hex}",
                "action": "update_personality_runtime",
                "accepted": True,
                "expected_revision": expected_revision,
                "actual_revision": actual_revision,
            },
            "settings": self._module01_settings_payload(),
        }

    def _update_module01_runtime_policy(
        self,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        allowed = {
            "action",
            "expected_revision",
            "context_limits",
            "soft_budget",
            "emergency_boundaries",
            "conversation_debug",
        }
        unknown = set(payload) - allowed
        if unknown:
            raise ValueError(
                "unsupported module01 runtime policy fields: "
                + ", ".join(sorted(unknown))
            )
        expected_revision = payload.get("expected_revision")
        if not isinstance(expected_revision, int) or isinstance(
            expected_revision, bool
        ):
            raise ValueError("expected_revision must be an integer")

        conversation_debug = payload.get("conversation_debug", {})
        if not isinstance(conversation_debug, dict):
            raise ValueError("conversation_debug must be an object")
        if set(conversation_debug) - {"cot_enabled"}:
            raise ValueError("unsupported conversation debug fields")
        if "cot_enabled" in conversation_debug and not isinstance(
            conversation_debug["cot_enabled"], bool
        ):
            raise ValueError("conversation_debug.cot_enabled must be a boolean")

        context = payload.get("context_limits", {})
        if not isinstance(context, dict):
            raise ValueError("context_limits must be an object")
        context_allowed = {
            "max_context_tokens",
            "max_model_output_tokens",
            "reserved_output_tokens",
            "max_transcript_bytes",
            "compaction_target_ratio",
        }
        unknown_context = set(context) - context_allowed
        if unknown_context:
            raise ValueError(
                "unsupported context limit fields: "
                + ", ".join(sorted(unknown_context))
            )

        soft_budget = payload.get("soft_budget", {})
        if not isinstance(soft_budget, dict):
            raise ValueError("soft_budget must be an object")
        unknown_soft = set(soft_budget) - {
            "initial",
            "renewal",
            "no_progress_review_windows",
        }
        if unknown_soft:
            raise ValueError(
                "unsupported soft budget fields: "
                + ", ".join(sorted(unknown_soft))
            )
        budget_dimensions = {
            "model_invocations",
            "model_input_tokens",
            "model_output_tokens",
            "tool_calls",
            "tool_active_milliseconds",
            "active_milliseconds",
            "retries",
            "proactive_contacts",
        }
        initial = soft_budget.get("initial", {})
        renewal = soft_budget.get("renewal", {})
        if not isinstance(initial, dict):
            raise ValueError("soft_budget.initial must be an object")
        if not isinstance(renewal, dict):
            raise ValueError("soft_budget.renewal must be an object")
        unknown_initial = set(initial) - budget_dimensions
        unknown_renewal = set(renewal) - budget_dimensions
        if unknown_initial:
            raise ValueError(
                "unsupported initial budget fields: "
                + ", ".join(sorted(unknown_initial))
            )
        if unknown_renewal:
            raise ValueError(
                "unsupported renewal budget fields: "
                + ", ".join(sorted(unknown_renewal))
            )

        emergency = payload.get("emergency_boundaries", {})
        if not isinstance(emergency, dict):
            raise ValueError("emergency_boundaries must be an object")
        emergency_allowed = {
            "max_active_seconds",
            "interaction_timeout_seconds",
            "max_consecutive_failed_tool_batches",
            "crash_loop_fuse_count",
            "default_hard_limits",
            "default_wait_review_milliseconds",
        }
        unknown_emergency = set(emergency) - emergency_allowed
        if unknown_emergency:
            raise ValueError(
                "unsupported emergency boundary fields: "
                + ", ".join(sorted(unknown_emergency))
            )
        hard_limits = emergency.get("default_hard_limits")
        if hard_limits is not None:
            if not isinstance(hard_limits, dict):
                raise ValueError("default_hard_limits must be an object")
            unknown_hard_limits = set(hard_limits) - budget_dimensions
            if unknown_hard_limits:
                raise ValueError(
                    "unsupported default hard limit fields: "
                    + ", ".join(sorted(unknown_hard_limits))
                )

        agent_updates = dict(context)
        for field in (
            "max_active_seconds",
            "interaction_timeout_seconds",
            "max_consecutive_failed_tool_batches",
        ):
            if field in emergency:
                agent_updates[field] = emergency[field]
        responsibility_updates = {
            **{f"initial_{key}": value for key, value in initial.items()},
            **{f"renewal_{key}": value for key, value in renewal.items()},
        }
        if "no_progress_review_windows" in soft_budget:
            responsibility_updates["no_progress_review_windows"] = soft_budget[
                "no_progress_review_windows"
            ]
        for field in (
            "crash_loop_fuse_count",
            "default_hard_limits",
            "default_wait_review_milliseconds",
        ):
            if field in emergency:
                responsibility_updates[field] = emergency[field]
        if not agent_updates and not responsibility_updates and not conversation_debug:
            raise ValueError("runtime policy update must include at least one setting")

        updates = dict(
            expected_revision=expected_revision,
            agent_updates=agent_updates,
            responsibility_updates=responsibility_updates,
        )
        if conversation_debug:
            updates["conversation_debug_updates"] = conversation_debug
        updated = self.application.update_module01_runtime_policy(**updates)
        return {
            "receipt": {
                "receipt_id": f"module01-setting-{uuid4().hex}",
                "action": "update_runtime_policy",
                "accepted": True,
                "expected_revision": expected_revision,
                "actual_revision": updated.revision,
            },
            "settings": self._module01_settings_payload(),
        }

    def _debug_settings_payload(self) -> dict[str, Any]:
        value = self.application.module01_runtime_settings()
        return {"schema_version": "1.0", "revision": value.revision,
            "xingshi_debug": value.xingshi_debug.model_dump(mode="json"),
            "effective": {"python": self.application.runtime_evidence.debug_enabled,
                          **self.application.xingshi_debug_sync_state()},
            "retention_days": 7}

    def _update_debug_settings(self, payload: dict[str, Any]) -> dict[str, Any]:
        if set(payload) != {"expected_revision", "xingshi_debug"}:
            raise ValueError("debug settings require expected_revision and xingshi_debug")
        section = payload["xingshi_debug"]
        if not isinstance(section, dict) or set(section) != {"details_enabled"} or type(section["details_enabled"]) is not bool:
            raise ValueError("xingshi_debug.details_enabled must be a boolean")
        updated = self.application.update_module01_runtime_policy(
            expected_revision=payload["expected_revision"], agent_updates={},
            responsibility_updates={}, xingshi_debug_updates=section)
        return {"receipt": {"accepted": True, "actual_revision": updated.revision},
                "settings": self._debug_settings_payload()}

    def _hub_settings_payload(self, *, include_prompt_preview: bool = True) -> dict[str, Any]:
        persona, revision = self.application.persona_store.snapshot_with_static_revision()
        agent_config = self.application.agent_runner.config
        result = {
            "agent": agent_config.model_dump(mode="json"),
            "persona": persona.model_dump(mode="json", exclude={"appearance"}),
            "time": self.application.hub_settings.load_time_settings(),
            "appearance": (
                persona.appearance.model_dump(mode="json") if persona.appearance is not None
                else self.application.hub_settings.load_legacy_appearance()
            ),
            "basic_persona_revision": revision,
        }
        if include_prompt_preview:
            result["prompt_preview"] = self._prompt_preview(persona.work_modes[0].mode_id)
        return result

    def _update_hub_settings(self, payload: dict[str, Any]) -> dict[str, Any]:
        if "agent" in payload:
            raise ValueError(
                "agent settings require /api/module01/settings action "
                "update_runtime_policy with expected_revision"
            )
        if any(key in payload for key in ("personality", "work_modes", "appearance", "basic_persona")):
            raise ValueError("persona_change_requires_governance_proposal")
        time_settings = payload.get("time")
        if isinstance(time_settings, dict) and "timezone" in time_settings:
            self.application.hub_settings.write_time_settings(
                str(time_settings.get("timezone") or "")
            )
        return self._hub_settings_payload()

    @staticmethod
    def _xingshi_module2_unavailable_payload(
        dataset: str,
        *,
        reason_code: str,
    ) -> dict[str, Any]:
        definition = XINGSHI_MODULE2_NATIVE_DATASET_BY_ID[dataset]
        return {
            "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
            **definition,
            "read_only": True,
            "state": "unavailable",
            "reason_code": reason_code,
            "entries": [],
            "next_cursor": None,
            "metadata": {},
        }

    def _xingshi_module2_data_catalog_payload(self) -> dict[str, Any]:
        return {
            "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
            "read_only": True,
            "datasets": [
                {
                    **definition,
                    "read_only": True,
                }
                for definition in XINGSHI_MODULE2_NATIVE_DATASET_BY_ID.values()
            ],
        }

    def _xingshi_module2_read_payload(
        self,
        dataset: str,
        *,
        limit: int,
        cursor: str | None,
    ) -> dict[str, Any]:
        if dataset not in XINGSHI_MODULE2_NATIVE_DATASET_BY_ID:
            raise ValueError("xingshi_module2_dataset_unknown")
        if dataset == "system_log":
            return self._xingshi_shared_system_diagnostic_payload(
                limit=limit,
                cursor=cursor,
            )
        reader = getattr(self.application, "xingshi_module2_read_view", None)
        if not callable(reader):
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_port_unavailable",
            )
        try:
            value = reader(dataset, limit=limit, cursor=cursor)
            model_dump = getattr(value, "model_dump", None)
            if callable(model_dump):
                value = model_dump(mode="json")
        except Exception:
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_port_failed",
            )
        if not isinstance(value, dict):
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_contract_invalid",
            )
        if (
            value.get("schema_version")
            != XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION
            or value.get("dataset") != dataset
        ):
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_contract_invalid",
            )
        state = value.get("state")
        if state not in {"available", "unavailable"}:
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_contract_invalid",
            )
        entries = value.get("entries")
        metadata = value.get("metadata")
        next_cursor = value.get("next_cursor")
        if not isinstance(entries, list) or not isinstance(metadata, dict):
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_contract_invalid",
            )
        if next_cursor is not None and not isinstance(next_cursor, str):
            return self._xingshi_module2_unavailable_payload(
                dataset,
                reason_code="xingshi.module2.read_contract_invalid",
            )
        reason_code = value.get("reason_code")
        if not isinstance(reason_code, str) or not reason_code:
            reason_code = None
        if state == "unavailable" and reason_code is None:
            reason_code = "xingshi.module2.read_unavailable"
        return {
            "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
            **XINGSHI_MODULE2_NATIVE_DATASET_BY_ID[dataset],
            "read_only": True,
            "state": state,
            "reason_code": reason_code,
            "entries": entries if state == "available" else [],
            "next_cursor": next_cursor if state == "available" else None,
            "metadata": metadata,
        }

    def _xingshi_shared_system_diagnostic_payload(
        self,
        *,
        limit: int,
        cursor: str | None,
    ) -> dict[str, Any]:
        definition = XINGSHI_MODULE2_NATIVE_DATASET_BY_ID["system_log"]
        diagnostic_metadata = {
            "storage_backend": "shared_system_event_journal",
            "provider": "beichen_hub.system_event_journal",
            "diagnostic_endpoint": "/api/system_events",
            "module2_table": False,
        }
        try:
            offset = 0 if cursor is None else int(cursor)
        except (TypeError, ValueError):
            offset = -1
        if offset < 0 or offset > 10_000:
            return {
                "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
                **definition,
                "read_only": True,
                "state": "unavailable",
                "reason_code": "xingshi.shared_system_log.cursor_invalid",
                "entries": [],
                "next_cursor": None,
                "metadata": diagnostic_metadata,
            }
        try:
            records = self.application.runtime_evidence.latest_system_events(
                limit=limit + 1,
                offset=offset,
            )
        except Exception:
            return {
                "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
                **definition,
                "read_only": True,
                "state": "unavailable",
                "reason_code": "xingshi.shared_system_log.provider_unavailable",
                "entries": [],
                "next_cursor": None,
                "metadata": diagnostic_metadata,
            }
        return {
            "schema_version": XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION,
            **definition,
            "read_only": True,
            "state": "available",
            "reason_code": None,
            "entries": records[:limit],
            "next_cursor": str(offset + limit) if len(records) > limit else None,
            "metadata": diagnostic_metadata,
        }

    def _prompt_preview(self, work_mode_id: int) -> str:
        return "\n\n".join(
            read_prompt_projection(
                self.application, section=section, work_mode_id=work_mode_id
            )["content"]
            for section in ("personality", "tool_navigation")
        )

    def _terminal_payload(self, *, limit: int) -> dict[str, Any]:
        traces = self.application.xingshi_graph.latest_trace(limit=limit)
        interesting = {
            "inbound_event",
            "submission",
            "run_state",
            "llm_request",
            "llm_event",
            "model_output",
            "tool_call",
            "tool_result",
            "response",
            "runtime_event",
            "error",
        }
        trace_records = [
            {
                "trace_record_id": item.trace_record_id,
                "timestamp": item.occurred_at.isoformat(),
                "category": item.category.value,
                "name": item.name,
                "severity": item.severity.value,
                "source_component": item.source_component,
                "run_id": item.run_id,
                "invocation_id": item.invocation_id,
                "event_id": item.event_id,
                "tool_call_id": item.tool_call_id,
            }
            for item in traces
            if item.category.value in interesting
        ]
        memory_entries: list[dict[str, Any]] = []
        terminal_lines = self._terminal_lines(
            trace_records=trace_records,
            memory_entries=memory_entries,
            limit=100,
        )
        return {
            "health": {
                "frontend": self.health(),
                "hub": self.application.health(),
            },
            "trace_records": trace_records,
            "memory_entries": memory_entries,
            "terminal_lines": terminal_lines,
        }

    @staticmethod
    def _terminal_lines(
        *,
        trace_records: list[dict[str, Any]],
        memory_entries: list[dict[str, Any]],
        limit: int,
    ) -> list[dict[str, str]]:
        lines: list[dict[str, str]] = []
        for item in trace_records:
            parts = [
                item["category"],
                item["name"],
                item["severity"],
            ]
            if item.get("run_id"):
                parts.append(f"run={item['run_id']}")
            if item.get("tool_call_id"):
                parts.append(f"tool={item['tool_call_id']}")
            lines.append(
                {
                    "timestamp": item["timestamp"],
                    "line": f"[{item['timestamp']}] TRACE {' '.join(parts)}",
                }
            )
        labels = {
            "current_input": "USER",
            "assistant_output": "ASSISTANT",
            "internal_thought": "THOUGHT",
            "tool_call_summary": "TOOL_CALL",
            "tool_result_summary": "TOOL_RESULT",
        }
        for item in memory_entries:
            label = labels.get(item["kind"])
            if label is None:
                continue
            content = item.get("text_content") or item.get("tool_name") or ""
            content = " ".join(str(content).split())
            if len(content) > 260:
                content = content[:259].rstrip() + "..."
            session = " ".join(
                value
                for value in [
                    str(item.get("session_scope") or ""),
                    str(item.get("session_id") or ""),
                ]
                if value
            )
            suffix = f" {session}" if session else ""
            lines.append(
                {
                    "timestamp": item["timestamp"],
                    "line": f"[{item['timestamp']}] {label}{suffix}: {content}",
                }
            )
        lines.sort(key=lambda item: item["timestamp"])
        return lines[-limit:]

    def _sequence_interface_catalog(
        self,
    ) -> ProtocolInterfaceCatalogSnapshot:
        mode = self.application.persona_store.resolve_work_mode("native-sequence")
        tools = self.application.capability_registry.snapshot(
            mode,
            ControlMode.PROJECT,
        )
        tool_interfaces = [
            ProtocolInterfaceCard.from_capability(item) for item in tools.capabilities
        ]
        interface_catalog = self.application.sequence_interfaces.snapshot(
            include_on_request=True,
            extra_interfaces=tool_interfaces,
        )
        return interface_catalog

    @staticmethod
    def _sequence_interface_tables(
        interfaces: list[ProtocolInterfaceCard],
    ) -> dict[str, list[dict[str, Any]]]:
        by_kind = {
            kind: [item for item in interfaces if item.kind == kind]
            for kind in ProtocolInterfaceKind
        }
        return {
            "tools": [
                {
                    "kind": item.kind.value,
                    "ref_id": item.ref_id,
                    "display_name": item.display_name,
                    "description": item.description,
                    "source": item.source,
                    "capability_id": item.ref_id,
                    "llm_name": item.display_name,
                    "side_effect": item.metadata.get("side_effect", ""),
                    "allowed_control_modes": (
                        item.permission_scope.split(",")
                        if item.permission_scope
                        else []
                    ),
                }
                for item in by_kind[ProtocolInterfaceKind.TOOL]
            ],
            "skills": [
                _generic_interface_payload(item)
                for item in by_kind[ProtocolInterfaceKind.SKILL]
            ],
            "mcps": [
                _generic_interface_payload(item)
                for item in by_kind[ProtocolInterfaceKind.MCP]
            ],
            "scripts": [
                _generic_interface_payload(item)
                for item in by_kind[ProtocolInterfaceKind.SCRIPT]
            ],
            "frontends": [
                _generic_interface_payload(item)
                for item in by_kind[ProtocolInterfaceKind.FRONTEND]
            ],
            "memories": [
                _generic_interface_payload(item)
                for item in by_kind[ProtocolInterfaceKind.MEMORY]
            ],
        }

    @staticmethod
    def _sequence_interface_ref(value: Any) -> ProtocolInterfaceRef | None:
        if value is None:
            return None
        if not isinstance(value, dict):
            raise ValueError("interface_ref must be an object.")
        return ProtocolInterfaceRef(
            kind=ProtocolInterfaceKind(str(value["kind"])),
            ref_id=str(value["ref_id"]),
            display_name=_optional_text(value.get("display_name")),
            registry_hint=_optional_text(value.get("registry_hint")),
        )

    @staticmethod
    def _sequence_interface_card(value: Any) -> ProtocolInterfaceCard:
        if not isinstance(value, dict):
            raise ValueError("interface material must be an object.")
        metadata = dict(value.get("metadata", {}))
        metadata.update(
            {
                "publication_status": "draft_interface_card",
                "execution_allowed": False,
            }
        )
        return ProtocolInterfaceCard(
            kind=ProtocolInterfaceKind(str(value["kind"])),
            ref_id=str(value["ref_id"]),
            display_name=str(value["display_name"]),
            description=str(value.get("description", "")),
            disclosure=ProtocolDisclosure(str(value.get("disclosure", "on_request"))),
            source="runtime_interface_store",
            version=_optional_text(value.get("version")),
            input_schema=value.get("input_schema"),
            output_schema=value.get("output_schema"),
            permission_scope=_optional_text(value.get("permission_scope")),
            frontend_fields=dict(value.get("frontend_fields", {})),
            metadata=metadata,
        )

    def _xingshi_payload(self, *, draft_id: str | None = None) -> dict[str, Any]:
        payload = self.application.xingshi_design_workspace.snapshot(draft_id=draft_id)
        settings = self.settings.get()
        payload["routes"] = settings["routes"]
        payload["selected_route"] = settings["selected"]
        return payload

    def _preview_xingshi_node_build(
        self,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        node = dict(payload.get("node") or {})
        build_prompt = str(payload.get("build_prompt") or "").strip()
        if not build_prompt:
            raise ValueError("Node build prompt cannot be empty.")
        node_id = str(node.get("node_id") or payload.get("node_id") or "node")
        instruction = "\n".join(
            [
                "你正在预览构建星识云图模拟云图中的单个节点。",
                "本次输出只会写入前端模拟缓存，不会保存正式云图，也不会写入正式记忆或系统日志。",
                "修改范围只限当前节点，不得要求修改其他节点、表、连线或记忆。",
                "请输出可保存到当前节点 code_text / prompt_template / parameters 的设计说明。",
                "必须包含：节点目标、输入字段、输出字段、参数控件、失败处理、是否需要用户确认。",
                "当前节点 JSON：",
                json.dumps(node, ensure_ascii=False, indent=2),
                "用户自然语言要求：",
                build_prompt,
            ]
        )
        result_text = self._invoke_xingshi_direct_llm(
            payload,
            instruction,
            metadata_source="xingshi_node_build_preview",
            metadata_id=node_id,
        )
        return {"node_id": node_id, "output": result_text}

    def _preview_xingshi_edge_build(
        self,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        edge = dict(payload.get("edge") or {})
        source = payload.get("source")
        target = payload.get("target")
        edge_id = str(edge.get("edge_id") or payload.get("edge_id") or "edge")
        instruction = "\n".join(
            [
                "你正在预览构建星识云图模拟云图中的一条连接线。",
                "本次输出只会写入前端模拟缓存，不会保存正式云图，也不会写入正式记忆或系统日志。",
                "连接线只负责说明两个端点之间如何传递字段、如何校验端口、失败时如何处理。",
                "如果端点节点只有自然语言构建说明，请同时给出该端点节点需要补全的设计摘要。",
                "不得要求修改连接线之外的其他无关对象。",
                "源端 JSON：",
                json.dumps(source, ensure_ascii=False, indent=2),
                "目标端 JSON：",
                json.dumps(target, ensure_ascii=False, indent=2),
                "连接线 JSON：",
                json.dumps(edge, ensure_ascii=False, indent=2),
                "请输出：端点补全摘要、字段传递规则、端口匹配说明、多播/合流许可、错误处理和连接线缓存内容。",
            ]
        )
        result_text = self._invoke_xingshi_direct_llm(
            payload,
            instruction,
            metadata_source="xingshi_edge_build_preview",
            metadata_id=edge_id,
        )
        return {"edge_id": edge_id, "output": result_text}

    def _build_xingshi_node(self, payload: dict[str, Any]) -> dict[str, Any]:
        draft_id = str(payload["draft_id"])
        node_id = str(payload["node_id"])
        build_prompt = str(payload.get("build_prompt") or "").strip()
        if not build_prompt:
            raise ValueError("Node build prompt cannot be empty.")
        draft = self.application.xingshi_design_workspace.get_draft(draft_id)
        node = next((item for item in draft.nodes if item.node_id == node_id), None)
        if node is None:
            raise ValueError("Yanxian node was not found.")
        instruction = "\n".join(
            [
                "你正在帮助构建星识云图衍弦图式中的单个节点。",
                "修改范围只限当前节点，除非用户明确要求，不得修改其他节点、表、连接线或正式数据。",
                "请输出可保存到当前节点 code_text / prompt_template / parameters 的设计说明。",
                "必须包含：节点目标、输入字段、输出字段、参数控件、失败处理、是否需要用户确认。",
                "当前节点 JSON：",
                json.dumps(node.model_dump(mode="json"), ensure_ascii=False, indent=2),
                "用户自然语言要求：",
                build_prompt,
            ]
        )
        result_text = self._invoke_xingshi_direct_llm(
            payload,
            instruction,
            metadata_source="xingshi_node_build",
            metadata_id=node_id,
        )
        updated = self.application.xingshi_design_workspace.store_node_build_result(
            draft_id,
            node_id=node_id,
            build_prompt=build_prompt,
            build_cache=result_text,
            code_text=result_text,
        )
        return {
            "draft": updated.model_dump(mode="json"),
            "node_id": node_id,
            "output": result_text,
        }

    def _build_xingshi_edge(self, payload: dict[str, Any]) -> dict[str, Any]:
        draft_id = str(payload["draft_id"])
        edge_id = str(payload["edge_id"])
        draft = self.application.xingshi_design_workspace.get_draft(draft_id)
        edge = next((item for item in draft.edges if item.edge_id == edge_id), None)
        if edge is None:
            raise ValueError("Yanxian edge was not found.")
        nodes = {item.node_id: item for item in draft.nodes}
        source = nodes.get(edge.from_node)
        target = nodes.get(edge.to_node)
        source_table = None
        target_table = None
        if edge.from_node.startswith("table:"):
            source_table = self.application.xingshi_design_workspace.get_table(
                edge.from_node.split(":", 1)[1]
            ).model_dump(mode="json")
        if edge.to_node.startswith("table:"):
            target_table = self.application.xingshi_design_workspace.get_table(
                edge.to_node.split(":", 1)[1]
            ).model_dump(mode="json")
        if source is None and source_table is None:
            raise ValueError("Source endpoint was not found.")
        if target is None and target_table is None:
            raise ValueError("Target endpoint was not found.")

        def node_has_design(node: Any) -> bool:
            return bool(
                str(getattr(node, "code_text", "") or "").strip()
                or str(getattr(node, "prompt_template", "") or "").strip()
            )

        def node_has_natural_request(node: Any) -> bool:
            return bool(str(getattr(node, "build_prompt", "") or "").strip())

        undesigned: list[str] = []
        natural_nodes: list[Any] = []
        for role, node in (("源节点", source), ("目标节点", target)):
            if node is None or node_has_design(node):
                continue
            if node_has_natural_request(node):
                natural_nodes.append(node)
            else:
                undesigned.append(f"{role} {node.title}({node.node_id})")
        if undesigned:
            return {
                "draft": draft.model_dump(mode="json"),
                "edge_id": edge_id,
                "output": "节点未设计：" + "；".join(undesigned),
            }

        build_prompt = (
            "请自动读取前后端点的节点/表声明，构建这条接口连接。"
            "如果端点节点已有自然语言设计但尚未补全正式设计，请同时补全相关节点和连接线。"
        )
        if natural_nodes:
            build_prompt += " 需要补全的节点：" + "；".join(
                f"{node.title}({node.node_id})：{node.build_prompt}"
                for node in natural_nodes
            )
        instruction = "\n".join(
            [
                "你正在帮助构建星识云图的云图中的一条衍弦图式连接接口。",
                "连接线只负责说明两个端点之间如何传递字段、如何校验端口、失败时如何处理。",
                "如果端点节点只有自然语言构建说明而没有正式代码或提示词，请同时补全这些端点节点的设计。",
                "不得修改连接线外的其他节点和表。",
                "源节点 JSON：",
                json.dumps(
                    source.model_dump(mode="json") if source else source_table,
                    ensure_ascii=False,
                    indent=2,
                ),
                "目标节点 JSON：",
                json.dumps(
                    target.model_dump(mode="json") if target else target_table,
                    ensure_ascii=False,
                    indent=2,
                ),
                "连接线 JSON：",
                json.dumps(edge.model_dump(mode="json"), ensure_ascii=False, indent=2),
                "自动构建要求：",
                build_prompt,
                "请输出：需要补全的端点节点设计、字段传递规则、端口匹配说明、是否允许多播/合流、错误处理和连接线缓存内容。",
            ]
        )
        result_text = self._invoke_xingshi_direct_llm(
            payload,
            instruction,
            metadata_source="xingshi_edge_build",
            metadata_id=edge_id,
        )
        for node in natural_nodes:
            self.application.xingshi_design_workspace.store_node_build_result(
                draft_id,
                node_id=node.node_id,
                build_prompt=str(node.build_prompt or ""),
                build_cache=result_text,
                code_text=result_text,
            )
        updated = self.application.xingshi_design_workspace.build_edge(
            draft_id,
            edge_id=edge_id,
            build_prompt=build_prompt,
            build_cache=result_text,
        )
        return {
            "draft": updated.model_dump(mode="json"),
            "edge_id": edge_id,
            "output": result_text,
        }

    def _invoke_xingshi_direct_llm(
        self,
        payload: dict[str, Any],
        prompt: str,
        *,
        metadata_source: str,
        metadata_id: str,
    ) -> str:
        route_value = payload.get("llm_route") or self.settings.get()["selected"] or {}
        channel_id = str(route_value.get("channel_id") or "")
        model_id = str(route_value.get("model_id") or "")
        if not channel_id or not model_id:
            return "未选择可用 LLM 路由，本次构建没有调用模型。"
        run_id = new_run_id()
        invocation_id = new_invocation_id()
        request = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id=model_id),
            operation=Operation.CHAT,
            input=LLMInput(
                messages=[
                    ChatMessage(
                        role="system",
                        content=[
                            ContentPart(
                                type="text",
                                text=(
                                    "你是星识云图衍弦图式构建助手。"
                                    "回答必须聚焦当前节点或当前连接线，"
                                    "不要执行正式图式，不要写入正式记忆或系统日志。"
                                ),
                            )
                        ],
                    ),
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text=prompt)],
                    ),
                ]
            ),
            metadata={
                "source": metadata_source,
                "xingshi_id": metadata_id,
            },
        )
        result = self.application.llm_gateway.invoke(
            request,
            run_id=run_id,
            invocation_id=invocation_id,
            timeout=90,
        )
        return "\n".join(
            [
                f"LLM 路由：{channel_id} / {model_id}",
                f"run_id: {run_id}",
                f"invocation_id: {invocation_id}",
                "",
                self._xingshi_llm_result_text(result.terminal_event.data),
            ]
        )

    def _run_xingshi_node_test(self, payload: dict[str, Any]) -> dict[str, Any]:
        draft_id = str(payload["draft_id"])
        node_id = str(payload["node_id"])
        test_input = str(payload.get("test_input") or "")
        draft = self.application.xingshi_design_workspace.get_draft(draft_id)
        node = next((item for item in draft.nodes if item.node_id == node_id), None)
        if node is None:
            raise ValueError("Yanxian node was not found.")

        incoming = [edge for edge in draft.edges if edge.to_node == node_id]
        outgoing = [edge for edge in draft.edges if edge.from_node == node_id]
        lines = [
            "Xingshi node test run",
            f"node: {node.node_id} / {node.title}",
            f"type: {node.node_type.value}",
            "mode: test_only_no_formal_graph_execution",
        ]
        if not incoming:
            lines.append(
                "input: no incoming edge; using manual test input or empty input."
            )
        else:
            lines.append(
                "input edges: "
                + ", ".join(
                    f"{edge.from_node}.{edge.from_port}->{edge.to_port}"
                    for edge in incoming
                )
            )

        llm_test_types = {
            "free",
            "field_classify",
            "field_summary",
            "field_compare",
            "field_score",
            "field_judge",
        }
        if (
            node.node_type.value in llm_test_types
            or node.node_type.value == "llm_analysis"
        ):
            lines.extend(self._run_xingshi_llm_node(node, payload, test_input))
        elif node.node_type.value in {"table_read", "table_io"}:
            operation = self._xingshi_node_parameter(
                node,
                "operation",
                default="read",
            )
            if str(operation) == "write":
                lines.append("table_io: test run does not write records.")
                lines.append(
                    "table_io: write operations require formal permission checks."
                )
                if node.target_table:
                    lines.append(f"target_table: {node.target_table}")
                else:
                    lines.append("target_table: not configured.")
            elif not node.target_table:
                table_name = self._xingshi_node_parameter(
                    node,
                    "table_name",
                    default="",
                )
                lines.append(
                    f"table_io: no target_table is configured; parameter table_name={table_name or '<empty>'}."
                )
            else:
                records = self.application.xingshi_design_workspace.query_records(
                    node.target_table,
                    contains_text=(test_input.strip() or None),
                    limit=20,
                )
                lines.append(
                    f"table_io: read {len(records)} isolated test records from {node.target_table}."
                )
                lines.append(
                    json.dumps(
                        [item.model_dump(mode="json") for item in records],
                        ensure_ascii=False,
                        indent=2,
                    )
                )
        elif node.node_type.value == "table_read":
            if not node.target_table:
                lines.append("table_read: no target_table is configured.")
            else:
                records = self.application.xingshi_design_workspace.query_records(
                    node.target_table,
                    contains_text=(test_input.strip() or None),
                    limit=20,
                )
                lines.append(
                    f"table_read: read {len(records)} isolated test records from {node.target_table}."
                )
                lines.append(
                    json.dumps(
                        [item.model_dump(mode="json") for item in records],
                        ensure_ascii=False,
                        indent=2,
                    )
                )
        elif node.node_type.value in {"table_write"}:
            lines.append("table_write: test run does not write records.")
            if node.target_table:
                lines.append(f"target_table: {node.target_table}")
            else:
                lines.append("target_table: not configured.")
        else:
            lines.append("dry_run: this node type has no concrete test executor yet.")
            lines.append("test_input: " + (test_input or "<empty>"))

        if not outgoing:
            lines.append("output: no downstream node is connected; test stops here.")
        else:
            lines.append(
                "output edges: "
                + ", ".join(
                    f"{edge.from_port}->{edge.to_node}.{edge.to_port}"
                    for edge in outgoing
                )
            )
        output = "\n".join(lines)
        updated = self.application.xingshi_design_workspace.store_node_test_result(
            draft_id,
            node_id=node_id,
            output=output,
        )
        return {
            "draft": updated.model_dump(mode="json"),
            "node_id": node_id,
            "output": output,
        }

    def _run_xingshi_llm_node(
        self,
        node: Any,
        payload: dict[str, Any],
        test_input: str,
    ) -> list[str]:
        route_value = payload.get("llm_route") or {}
        channel_id = str(
            route_value.get("channel_id")
            or (node.llm_route.channel_id if node.llm_route else "")
        )
        model_id = str(
            route_value.get("model_id")
            or (node.llm_route.model_id if node.llm_route else "")
        )
        if not channel_id or not model_id:
            return ["llm_analysis: no LLM route is selected; model invocation skipped."]
        prompt = self._xingshi_llm_test_prompt(node, test_input)
        run_id = new_run_id()
        invocation_id = new_invocation_id()
        request = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id=model_id),
            operation=Operation.CHAT,
            input=LLMInput(
                messages=[
                    ChatMessage(
                        role="system",
                        content=[
                            ContentPart(
                                type="text",
                                text=(
                                    "You are executing a Xingshi Yanxian node "
                                    "test run. Return only the node analysis "
                                    "result. Do not claim that this is a formal "
                                    "graph execution."
                                ),
                            )
                        ],
                    ),
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text=prompt)],
                    ),
                ]
            ),
            metadata={
                "source": "xingshi_node_test_run",
                "node_id": node.node_id,
            },
        )
        result = self.application.llm_gateway.invoke(
            request,
            run_id=run_id,
            invocation_id=invocation_id,
            timeout=60,
        )
        return [
            f"{node.node_type.value}: invoked {channel_id} / {model_id}",
            f"run_id: {run_id}",
            f"invocation_id: {invocation_id}",
            "prompt:",
            prompt,
            "model_output:",
            self._xingshi_llm_result_text(result.terminal_event.data),
        ]

    @staticmethod
    def _xingshi_node_parameter(
        node: Any,
        param_id: str,
        *,
        default: Any = None,
    ) -> Any:
        for parameter in node.parameters:
            if parameter.param_id == param_id:
                if parameter.current_value not in (None, ""):
                    return parameter.current_value
                if parameter.default_value not in (None, ""):
                    return parameter.default_value
        return default

    def _xingshi_llm_test_prompt(self, node: Any, test_input: str) -> str:
        task_prompt = self._xingshi_node_parameter(
            node,
            "task_prompt",
            default="",
        )
        prompt_parts = [
            f"Node ID: {node.node_id}",
            f"Node title: {node.title}",
            f"Node description: {node.description or '<empty>'}",
            f"Node fixed prompt template: {node.prompt_template or '<empty>'}",
            f"Node adjustable task prompt: {task_prompt or '<empty>'}",
            "Node parameters:",
            json.dumps(
                [
                    {
                        "param_id": item.param_id,
                        "name": item.name,
                        "control": item.control.value,
                        "current_value": item.current_value,
                        "description": item.description,
                    }
                    for item in node.parameters
                ],
                ensure_ascii=False,
                indent=2,
            ),
            "Manual test input:",
            test_input or "<empty>",
        ]
        return "\n".join(prompt_parts)

    @staticmethod
    def _xingshi_llm_result_text(data: dict[str, Any]) -> str:
        parts: list[str] = []
        if data.get("reasoning"):
            parts.append("reasoning:\n" + str(data["reasoning"]))
        if data.get("text"):
            parts.append(str(data["text"]))
        if not parts and isinstance(data.get("items"), list):
            for item in data["items"]:
                if isinstance(item, dict) and item.get("text"):
                    parts.append(str(item["text"]))
        if parts:
            return "\n\n".join(parts)
        return json.dumps(data, ensure_ascii=False, indent=2)

    def _submit_xingshi_assist_request(
        self,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        selected = self.settings.get()["selected"]
        if selected is None:
            raise ValueError("No enabled chat route is available.")
        description = str(payload["description"]).strip()
        if not description:
            raise ValueError("Xingshi design description cannot be empty.")
        draft_id = _optional_text(payload.get("draft_id"))
        snapshot = self.application.xingshi_design_workspace.snapshot(draft_id=draft_id)
        instruction = "\n\n".join(
            [
                "请按星识云图第二阶段第一步骤原则，审查并帮助建设衍弦图式。",
                "本次消息来自 native_frontend 的星识云图侧边对话框，"
                "回复必须返回星识云图侧边对话框，不要要求用户去正常对话查看。",
                "当前只允许提出隔离工作台内的表声明、节点、端口、连接线、"
                "参数控件、审查缓存和外观分组建议，不要要求改动当前正式"
                "memory/trace。",
                "如果用户描述可以转化为节点，请给出节点草案 JSON；"
                "如果存在错误，请按严重程度列出。",
                "工作手册：\n"
                + json.dumps(snapshot["manual"], ensure_ascii=False, indent=2),
                "当前工作台摘要：\n"
                + json.dumps(
                    {
                        "tables": snapshot["table_summaries"],
                        "draft": snapshot["selected_draft"],
                    },
                    ensure_ascii=False,
                    indent=2,
                ),
                "用户描述：\n" + description,
            ]
        )
        submission = self.adapter.submit_message(
            text=instruction,
            channel_id=str(payload.get("channel_id") or selected["channel_id"]),
            model_id=str(payload.get("model_id") or selected["model_id"]),
            session_id=str(
                payload.get("session_id") or f"xingshi:{draft_id or 'default'}"
            ),
            actor_id=str(payload.get("actor_id", "xingshi-user")),
            control_mode=ControlMode(str(payload.get("control_mode", "project"))),
            work_mode_id=int(payload.get("work_mode_id", 1)),
        )
        return {"submission": submission, "instruction": instruction}

    def _store_test_attachment(self, payload: dict[str, Any]) -> dict[str, Any]:
        file_name = str(payload.get("file_name", "")).strip()
        if (
            not file_name
            or Path(file_name).name != file_name
            or "\x00" in file_name
            or len(file_name.encode("utf-8")) > 255
        ):
            raise ValueError("test_attachment_name_invalid")
        media_type = AttachmentMediaType(str(payload.get("media_type", "file")))
        mime_type = str(payload.get("mime_type") or "application/octet-stream")
        if (
            len(mime_type) > 127
            or not mime_type.isascii()
            or any(character.isspace() for character in mime_type)
            or "/" not in mime_type
        ):
            raise ValueError("test_attachment_mime_invalid")
        encoded = payload.get("content_base64")
        if not isinstance(encoded, str) or len(encoded) > 24 * 1024 * 1024:
            raise ValueError("test_attachment_content_invalid")
        try:
            content = base64.b64decode(encoded, validate=True)
        except (ValueError, binascii.Error) as exc:
            raise ValueError("test_attachment_content_invalid") from exc
        if not content or len(content) > 16 * 1024 * 1024:
            raise ValueError("test_attachment_content_invalid")

        with self._test_attachment_lock:
            if len(self._test_attachments) >= 32:
                raise ValueError("test_attachment_limit_reached")
            if self._test_attachment_directory is None:
                self._test_attachment_directory = tempfile.TemporaryDirectory(
                    prefix="beichen-native-test-"
                )
            attachment_id = str(new_attachment_id())
            stored = (
                Path(self._test_attachment_directory.name)
                / f"{attachment_id}-{file_name}"
            )
            with stored.open("xb") as stream:
                stream.write(content)
                stream.flush()
                os.fsync(stream.fileno())
            content_sha256 = hashlib.sha256(content).hexdigest()
            attachment = AttachmentReference(
                attachment_id=attachment_id,
                media_type=media_type,
                filename=file_name,
                mime_type=mime_type,
                size_bytes=len(content),
                locators=[
                    AttachmentLocator(
                        kind=AttachmentLocatorKind.LOCAL_PATH,
                        value=str(stored.resolve(strict=True)),
                        temporary=True,
                        metadata={"content_sha256": content_sha256},
                    )
                ],
                metadata={
                    "source": "native_test_page",
                    "content_sha256": content_sha256,
                },
            )
            self._test_attachments[attachment_id] = attachment
        return {
            "attachment_id": attachment_id,
            "file_name": file_name,
            "media_type": media_type.value,
            "mime_type": mime_type,
            "size_bytes": len(content),
            "content_sha256": content_sha256,
        }

    @staticmethod
    def _is_test_attachment_id(value: str) -> bool:
        return (
            len(value) == 36
            and value.startswith("att_")
            and all(character in "0123456789abcdef" for character in value[4:])
        )

    def _test_attachment_for_id(self, attachment_id: Any) -> AttachmentReference:
        if not isinstance(attachment_id, str) or not self._is_test_attachment_id(
            attachment_id
        ):
            raise ValueError("test_attachment_id_invalid")
        with self._test_attachment_lock:
            attachment = self._test_attachments.get(attachment_id)
        if attachment is None:
            raise ValueError("test_attachment_not_found")
        return attachment

    @staticmethod
    def _test_attachment_local_path(attachment: AttachmentReference) -> Path:
        locator = next(
            (
                item
                for item in attachment.locators
                if item.kind == AttachmentLocatorKind.LOCAL_PATH
            ),
            None,
        )
        if locator is None:
            raise ValueError("test_attachment_local_source_unavailable")
        try:
            path = Path(locator.value).resolve(strict=True)
            if not path.is_file():
                raise ValueError("test_attachment_local_source_unavailable")
            return path
        except (OSError, RuntimeError, ValueError) as exc:
            if isinstance(exc, ValueError):
                raise
            raise ValueError("test_attachment_local_source_unavailable") from exc

    def _transcribe_test_audio(self, payload: dict[str, Any]) -> dict[str, Any]:
        attachment = self._test_attachment_for_id(payload.get("attachment_id"))
        if attachment.media_type != AttachmentMediaType.AUDIO:
            raise ValueError("test_speech_audio_required")
        source = self._test_attachment_local_path(attachment)
        if source.stat().st_size > 8 * 1024 * 1024:
            raise ValueError("test_speech_audio_too_large")
        # The path is resolved from the server-owned attachment registry; clients
        # never supply a filesystem path to the speech boundary.
        text = self.application.speech.transcribe_file(
            source,
            trusted_inside_data_root=False,
        )
        return {"text": text, "attachment_id": attachment.attachment_id}

    def _synthesize_test_audio(self, payload: dict[str, Any]) -> dict[str, Any]:
        text = payload.get("text")
        if not isinstance(text, str) or not text.strip() or len(text.strip()) > 4000:
            raise ValueError("test_speech_text_invalid")
        media = self.application.speech.synthesize(text.strip())
        source = next(
            (item for item in media.sources if item.kind == MediaSourceType.LOCAL_PATH),
            None,
        )
        if source is None:
            raise SpeechServiceError("speech.local_output_unavailable")
        try:
            path = Path(source.value).resolve(strict=True)
            size_bytes = path.stat().st_size
        except (OSError, RuntimeError, ValueError) as exc:
            raise SpeechServiceError(
                "speech.local_output_unavailable", retryable=True
            ) from exc
        if not path.is_file() or size_bytes <= 0 or size_bytes > 16 * 1024 * 1024:
            raise SpeechServiceError("speech.local_output_invalid")

        with self._test_attachment_lock:
            if len(self._test_attachments) >= 32:
                raise ValueError("test_attachment_limit_reached")
            attachment_id = str(new_attachment_id())
            filename = Path(media.filename or path.name).name or path.name
            attachment = AttachmentReference(
                attachment_id=attachment_id,
                media_type=AttachmentMediaType.AUDIO,
                filename=filename,
                mime_type=source.mime_type or "audio/wav",
                size_bytes=size_bytes,
                locators=[
                    AttachmentLocator(
                        kind=AttachmentLocatorKind.LOCAL_PATH,
                        value=str(path),
                        temporary=True,
                    )
                ],
                metadata={"source": "native_test_page_tts"},
            )
            self._test_attachments[attachment_id] = attachment
        return {
            "attachment_id": attachment_id,
            "file_name": filename,
            "media_type": attachment.media_type.value,
            "mime_type": attachment.mime_type,
            "size_bytes": size_bytes,
            "content_url": f"/api/test/attachments/{attachment_id}",
        }

    def _serve_test_attachment(
        self,
        handler: BaseHTTPRequestHandler,
        attachment_id: str,
    ) -> None:
        if not self._is_test_attachment_id(attachment_id):
            self._json(handler, {"error": "test_attachment_not_found"}, HTTPStatus.NOT_FOUND)
            return
        with self._test_attachment_lock:
            attachment = self._test_attachments.get(attachment_id)
        if attachment is None:
            self._json(handler, {"error": "test_attachment_not_found"}, HTTPStatus.NOT_FOUND)
            return
        try:
            source = self._test_attachment_local_path(attachment)
            data = source.read_bytes()
        except (OSError, ValueError):
            self._json(
                handler,
                {"error": "test_attachment_unavailable"},
                HTTPStatus.GONE,
            )
            return
        handler.send_response(HTTPStatus.OK)
        handler.send_header(
            "Content-Type", attachment.mime_type or "application/octet-stream"
        )
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("X-Content-Type-Options", "nosniff")
        handler.send_header("Content-Length", str(len(data)))
        handler.end_headers()
        handler.wfile.write(data)

    def _mutate_meme_library(self, payload: dict[str, Any]) -> dict[str, Any]:
        operation = payload.get("operation")
        fields = {
            "category.create": {"name", "enabled"},
            "category.update": {"id", "name", "enabled"},
            "category.delete": {"id"},
            "tag.create": {"name", "enabled"},
            "tag.update": {"id", "name", "enabled"},
            "tag.delete": {"id"},
            "tag.merge": {"id", "target_id"},
            "item.update": {"id", "ids", "name", "category_id", "tag_ids", "enabled"},
            "item.trash": {"id", "ids"},
            "item.restore": {"id", "ids"},
            "item.delete": {"id", "ids", "confirm"},
            "command.update": {"profile"},
        }
        if not isinstance(operation, str) or operation not in fields:
            raise MemeLibraryError("invalid_operation", "不支持的图库操作")
        if (set(payload) - fields[operation] - {"operation", "expected_revision"}
                or "expected_revision" not in payload
                or ("id" in payload and "ids" in payload)):
            raise MemeLibraryError("invalid_request", "图库操作包含未知或冲突的参数")
        self._validate_meme_fields(payload)
        kind, action = operation.split(".")
        if ((kind in {"category", "tag"} and action != "create" and "id" not in payload)
                or (action == "create" and "name" not in payload)
                or (action == "merge" and "target_id" not in payload)
                or (kind == "item" and not ({"id", "ids"} & set(payload)))
                or (kind == "command" and "profile" not in payload)
                or (action == "update" and kind != "command"
                    and not (fields[operation] - {"id", "ids"}) & set(payload))):
            raise MemeLibraryError("invalid_request", "图库操作缺少对象或修改内容")
        return self.application.meme_library.mutate(
            operation, {key: value for key, value in payload.items() if key != "operation"}
        )

    @staticmethod
    def _validate_meme_fields(payload: dict[str, Any]) -> None:
        if type(payload.get("expected_revision")) is not int or payload["expected_revision"] < 0:
            raise MemeLibraryError("invalid_request", "图库修订号无效")
        for key in {"id", "target_id", "category_id"} & set(payload):
            if not isinstance(payload[key], str) or not payload[key] or len(payload[key]) > 128:
                raise MemeLibraryError("invalid_request", "图库对象编号无效")
        for key in {"ids", "tag_ids"} & set(payload):
            values = payload[key]
            if (not isinstance(values, list) or (key == "ids" and not values)
                    or any(not isinstance(value, str) or not value or len(value) > 128 for value in values)):
                raise MemeLibraryError("invalid_request", "图库编号列表无效")
        if "name" in payload and not isinstance(payload["name"], str):
            raise MemeLibraryError("invalid_request", "名称必须是文字")
        if any(type(payload[key]) is not bool for key in {"enabled", "confirm"} & set(payload)):
            raise MemeLibraryError("invalid_request", "启用及确认状态须为布尔值")
        if "profile" in payload and not isinstance(payload["profile"], dict):
            raise MemeLibraryError("invalid_request", "指令配置必须是五字段对象")

    @staticmethod
    def _meme_binary(
        handler: BaseHTTPRequestHandler, data: bytes, mime_type: str, *, attachment: str | None = None,
    ) -> None:
        handler.send_response(HTTPStatus.OK)
        handler.send_header("Content-Type", mime_type)
        handler.send_header("Content-Length", str(len(data)))
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("X-Content-Type-Options", "nosniff")
        handler.send_header("Cross-Origin-Resource-Policy", "same-origin")
        if attachment is not None:
            handler.send_header("Content-Disposition", f'attachment; filename="{attachment}"')
        handler.end_headers()
        handler.wfile.write(data)

    @staticmethod
    def _read_json(handler: BaseHTTPRequestHandler, *, max_bytes: int = 32 * 1024 * 1024) -> dict[str, Any]:
        content_type = handler.headers.get("Content-Type", "")
        if content_type.partition(";")[0].strip().lower() != "application/json":
            raise ValueError("Content-Type must be application/json.")
        length = int(handler.headers.get("Content-Length", "0"))
        if length < 0 or length > max_bytes:
            raise ValueError("JSON body exceeds the test frontend limit.")
        value = json.loads(handler.rfile.read(length) or b"{}")
        if not isinstance(value, dict):
            raise ValueError("JSON body must be an object.")
        return value

    @staticmethod
    def _json(
        handler: BaseHTTPRequestHandler,
        payload: Any,
        status: HTTPStatus = HTTPStatus.OK,
        *,
        compact: bool = False,
    ) -> None:
        data = json.dumps(
            payload,
            ensure_ascii=False,
            separators=(",", ":") if compact else None,
        ).encode("utf-8")
        handler.send_response(status)
        handler.send_header(
            "Content-Type",
            "application/json; charset=utf-8",
        )
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("Content-Length", str(len(data)))
        handler.end_headers()
        handler.wfile.write(data)

    @staticmethod
    def _html(handler: BaseHTTPRequestHandler, content: str) -> None:
        data = content.encode("utf-8")
        handler.send_response(HTTPStatus.OK)
        handler.send_header("Content-Type", "text/html; charset=utf-8")
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("Referrer-Policy", "no-referrer")
        handler.send_header("X-Content-Type-Options", "nosniff")
        handler.send_header(
            "Content-Security-Policy",
            "default-src 'none'; base-uri 'none'; form-action 'self'; "
            "connect-src 'self'; img-src 'self' data: blob:; "
            "style-src 'unsafe-inline'; script-src 'unsafe-inline'; "
            "frame-ancestors tauri://localhost http://tauri.localhost "
            "https://tauri.localhost http://localhost:* http://127.0.0.1:*",
        )
        handler.send_header("Content-Length", str(len(data)))
        handler.end_headers()
        handler.wfile.write(data)

    def _page(self, path: str) -> str:
        title = {
            "/": "任务与运行状态",
            "/channels": "模型设置（星核熔炉）",
            "/chat": "原生对话",
            "/sequence": "工具与技能（序轨协议）",
            "/napcat": "QQ 渠道配置",
            "/onebot": "易辰原生框架对话设置",
            "/settings": "任务与运行状态",
            "/trace": "运行与错误日志",
            "/hub": "基础人格",
            "/terminal": "运行与错误日志",
            "/automation": "自动任务",
            "/xingshi": "记忆与认知（星识云图）",
            "/xingshi/data": "星识数据",
            "/governance": "身份与权限",
        }.get(path, "中枢设置")
        navigation = (
            '<a href="/settings">任务与运行状态</a><a href="/hub">基础人格</a>'
            '<a href="/hub?v3=persona-main">模型设置（星核熔炉）</a>\n'
            '<a href="/sequence">工具与技能（序轨协议）</a><a href="/napcat">QQ 回复</a>'
            '<a href="/onebot">易辰原生框架对话设置</a><a href="/automation">自动任务</a>'
            '<a href="/xingshi">记忆与认知（星识云图）</a><a href="/xingshi/data">星识数据</a>'
            '<a href="/governance">身份与权限</a>'
        )
        appearance = self.application.hub_settings.load_appearance()
        ai_name = str(appearance["ai_name"])
        avatar = appearance["avatar_data_url"]
        avatar_attr = f'src="{escape(avatar, quote=True)}"' if isinstance(avatar, str) and avatar else ""
        avatar_tag = (
            f'<img class="brandAvatar" {avatar_attr} alt="">'
            if avatar_attr
            else ""
        )
        replacements = {
            "TITLE": escape(title), "PATH": path,
            "EMBEDDED": "true" if self.embedded else "false",
            "ASSISTANT_NAME_JSON": json.dumps(ai_name).replace("<", "\\u003c"),
            "ASSISTANT_AVATAR_ATTR_JSON": json.dumps(avatar_attr).replace("<", "\\u003c"),
            "ASSISTANT_AVATAR_TAG": avatar_tag, "ASSISTANT_AVATAR_ATTR": avatar_attr,
            "ASSISTANT_NAME": escape(ai_name, quote=True),
            "BRAND": escape(f"yichen / {ai_name}"), "SURFACE_LABEL": "运行管理面",
            "NAV_LABEL": escape(f"{ai_name}页面", quote=True), "NAVIGATION": navigation,
        }

        def render(template: str) -> str:
            return re.sub(
                r"\{\{([A-Z_]+)\}\}",
                lambda match: replacements.get(match[1], match[0]),
                template,
            )

        replacements["FLOATING_CHAT"] = "" if self.embedded else render(_FLOATING_CHAT_HTML)
        return render(_PAGE_TEMPLATE)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run the Beichen Hub native pseudo frontend."
    )
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8765)
    arguments = parser.parse_args(argv)
    application = BeichenApplication()
    frontend = application.create_native_frontend(
        host=arguments.host,
        port=arguments.port,
    )
    application.start()
    try:
        frontend.start()
        print(f"Beichen native frontend: {frontend.access_url}")
        print("Press Ctrl+C to stop.")
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        return 0
    finally:
        frontend.stop()
        application.stop()


_PAGE_TEMPLATE = _load_page_template()


_FLOATING_CHAT_HTML = """<div id="floatChat" class="floatChat">
  <div id="floatChatHead" class="floatChatHead"><img class="floatChatAvatar" {{ASSISTANT_AVATAR_ATTR}} alt=""><strong>{{ASSISTANT_NAME}}</strong><span id="floatPageLabel" class="mini"></span></div>
  <div id="floatChatLog" class="floatChatLog"></div>
  <div class="floatChatControls"><textarea id="floatChatText" placeholder="向 {{ASSISTANT_NAME}} 发送消息"></textarea><button id="floatChatSend">发送</button></div>
  <div id="floatChatResize" class="floatChatResize"></div>
</div>"""


if __name__ == "__main__":
    raise SystemExit(main())
