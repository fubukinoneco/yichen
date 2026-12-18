"""The authenticated Workbench port for the existing model-channel owner."""

from __future__ import annotations

import base64
from collections import OrderedDict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field, replace
import hashlib
import json
from pathlib import Path
import re
import threading
from time import monotonic, monotonic_ns
from typing import TYPE_CHECKING, Callable
from uuid import uuid4

from pydantic import ValidationError

from core.design_preview import DESIGN_PREVIEW_TOOL_NAMES, validate_design_preview
from core.llm_core.approval_evidence import MAX_REVIEW_INPUT_BYTES, review_public_text, valid_review_user_intent
from core.llm_core.bundled_local_channel import (
    COMPACT_REVIEW_MODEL_INSTRUCTIONS, INTENT_REVIEW_MODEL_INSTRUCTIONS, MAX_APPROVAL_MODEL_ATTEMPTS,
    REVIEW_MODEL_INSTRUCTIONS, is_bundled_reviewer,
)
from core.llm_core.channel_registry import channel_safety_projection, credential_projection, system_managed_channel
from core.llm_core.channel_permit import ChannelPermitUnavailable
from core.llm_core.chat_image_policy import ChatImagePolicy, admitted_chat_images, caption_request, caption_text
from core.llm_core.context_window_options import (
    CHANNEL_CONTEXT_WINDOW_KEYS, MODEL_CONTEXT_WINDOW_TOKENS, model_context_window_options, official_openai_context,
)
from core.llm_core.contracts import (
    ContentPart, ErrorInfo, EventType, LLMEvent, LLMRequest, Operation, ToolChoiceMode, VOLCENGINE_CODING_OPENAI_BASE_URL,
)
from core.llm_core.llm_manager import RouteKey, RouteSnapshot
from core.llm_core.ocr.registry import OcrExecuteRequest
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.native_search import native_search_kind
from core.llm_core.runtime import CoreExecution, LLMCoreRuntime
from core.openai_wire import is_official_openai_url
from core.shared.provider_observation import (
    MAX_TOOL_IMAGE_BYTES, MAX_TOOL_IMAGE_PROMPT_BYTES, TOOL_IMAGE_MEDIA_TYPES,
    ModelRequestCollector, capture_model_requests,
)
from core.shared.official_cli_wire import (
    CLI_BRIDGE_SECONDS, CLI_IDS, CLI_IMAGE_ASSET_ID, CLI_IMAGE_PNG_BYTES, CLI_IMAGE_PNG_HEADER,
    CLI_IMAGE_PROMPT_BYTES, CLI_IMAGE_SCOPE, CLI_PROMPT_BYTES, CLI_RESULT_BYTES, cli_text_valid,
)

from .errors import HUB_LLM_EVENT_PROTOCOL_INVALID, HubRuntimeError
from .sidecar_protocol import (
    FURNACE_CHECK_OPERATION as CHECK_OPERATION,
    FURNACE_CHECK_ROUTE as CHECK_PARENT,
    SidecarHostGatewayError,
)
from .furnace_assets import (
    AssetHeader, AssetTransferError, CachedAsset, CHUNK_BYTES, MAX_REQUEST_BYTES, MAX_RESULT_BYTES,
    copy_output, copy_payload, empty_upload, open_regular, private_transfer_cache,
)

if TYPE_CHECKING:
    from .llm_gateway import InvocationHandle


PREFIX = "furnace.private."
OPERATIONS = frozenset(PREFIX + action for action in ("catalog", "cli_options", "bind", "release", "submit", "read", "cancel", "asset", "ack"))
REQUEST_PREFIX = "private-furnace-"
_READ_BYTES = 1024 * 1024
_INLINE_EVENT_BYTES = 512 * 1024
_ASSET_BUDGET = 512 << 20
_MAX_SNAPSHOTS = 128
_MAX_SCOPE_HISTORY = 32768
_MAX_ATTEMPTS = 256
_MAX_SCOPE_ATTEMPTS = 512
_MAX_CLI_ATTEMPTS = 2
_MAX_EVENTS = 1024
_MAX_EVENT_BYTES = 8 << 20
_MAX_LIVE_DELTA_BYTES = 4 << 20
_MAX_DESIGN_PREVIEW_EVENTS = 192
_MAX_DESIGN_PREVIEW_BYTES = 2 << 20
_MAX_ASSETS = 16
_MAX_CONTINUATIONS = 1024
_MAX_CONTINUATION_BYTES = 96 << 10
_MAX_CAPTIONS = 32
_MAX_CAPTION_CHARS = 4096
# Matches the existing resource database db_ocr_record per-page text schema.
_MAX_OCR_PAGE_CHARS = 32_000
_OCR_PAGE_LIMIT_ERROR = "llm.provider_response_too_large"
_CAPTION_UNAVAILABLE = "[Image description unavailable: no admitted vision route; the image was not sent with this chat request.]"
_CAPTION_FAILED = "[Image description unavailable: the vision model did not deliver a usable description; the image was not sent with this chat request.]"
_CAPTION_STOP_ERRORS = frozenset({"MANAGER-004", "TASK-CANCELLED", "furnace.authority_revoked",
                                  "furnace.checkpoint_unavailable", "furnace.result_unknown"})
_CAPTION_UNSETTLED_ERRORS = frozenset({"QUEUE-003", "REMOTE-005", "furnace.deadline", "furnace.result_unknown"})
_REVIEW_OUTPUT_LIMIT = 1024
_REVIEW_MAX_WINDOW_NS = 60_000_000_000
_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:+@-]{0,199}")
_ROUTE_ID = re.compile(r"[\x21-\x7e]{1,128}")
_METER_REF = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:+-]{0,127}")
_HEX_ID = re.compile(r"[a-f0-9]{32}")
_REQUEST_ASSET = re.compile(r"request-[a-f0-9]{32}")
_DIGEST = re.compile(r"[a-f0-9]{64}")
_TERMINAL = {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
_OFFICIAL_DEEPSEEK_FLASH_NAMES = frozenset({"deepseek-flash", "deepseek-v4-flash"})
_OFFICIAL_DEEPSEEK_CONTEXT_NAMES = _OFFICIAL_DEEPSEEK_FLASH_NAMES | {"deepseek-v4-pro"}
_INPUT_FIELDS = {
    Operation.CHAT: {"messages"}, Operation.IMAGE_UNDERSTANDING: {"messages"},
    Operation.EMBEDDING: {"texts"}, Operation.RERANK: {"query", "documents"},
    Operation.IMAGE_GENERATION: {"prompt"}, Operation.VIDEO_GENERATION: {"prompt"},
    Operation.SPEECH_TO_TEXT: {"media"}, Operation.TEXT_TO_SPEECH: {"text"},
    Operation.OCR: {"media", "ocr_request"},
}


class FurnaceError(ValueError):
    def __init__(self, code: str, *, retryable: bool = False) -> None:
        self.code = "furnace." + code
        self.retryable = retryable
        super().__init__(self.code)


class _StaleContinuations(Exception):
    def __init__(self, indices: list[int]) -> None:
        self.indices = indices


def _checkpoint_unavailable() -> ProviderError:
    return ProviderError(ErrorInfo(code="furnace.checkpoint_unavailable", module="FURNACE",
        message="The execution authority check did not return a decision before dispatch."))


def _checkpoint_budget(deadline: float | None) -> float:
    if deadline is None:
        return 2.0
    remaining = deadline - monotonic()
    if remaining <= 0:
        raise ProviderError(ErrorInfo(code="furnace.deadline", module="FURNACE",
            message="The approval deadline elapsed before dispatch."))
    return min(2.0, remaining)


def _keys(value, required: set[str], optional: set[str] = frozenset()) -> dict:
    if not isinstance(value, dict) or not required <= value.keys() or value.keys() - required - optional:
        raise FurnaceError("invalid_request")
    return value


def _id(value, pattern=_ID) -> str:
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise FurnaceError("invalid_request")
    return value


def _integer(value, minimum: int, maximum: int = (1 << 63) - 1) -> int:
    if type(value) is not int or not minimum <= value <= maximum:
        raise FurnaceError("invalid_request")
    return value


def _encode(value) -> bytes:
    try:
        return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                          allow_nan=False).encode("utf-8")
    except (TypeError, ValueError, UnicodeError, RecursionError):
        raise FurnaceError("invalid_request") from None


def _frame_size(value) -> int:
    return len(json.dumps(value, ensure_ascii=True, allow_nan=False, separators=(",", ":")))


@dataclass(frozen=True, slots=True)
class Binding:
    person_id: str
    identity_epoch: str
    workbench_generation: int
    furnace_generation: int
    kind: str
    scope_id: str
    parent_id: str | None

    @classmethod
    def parse(cls, payload) -> Binding:
        _keys(payload, {"person_id", "identity_epoch", "workbench_generation", "furnace_generation", "scope"})
        scope = _keys(payload["scope"], {"kind", "id"}, {"parent_id"})
        kind = scope["kind"]
        if kind not in ("task", "interactive", "interactive_cli", CLI_IMAGE_SCOPE, "approval", "catalog", "ocr"):
            raise FurnaceError("invalid_request")
        parent = scope.get("parent_id")
        if parent is not None and kind not in {"interactive", "interactive_cli", CLI_IMAGE_SCOPE, "approval"}:
            raise FurnaceError("invalid_request")
        epoch = payload["identity_epoch"]
        if not isinstance(epoch, str) or not 0 < len(epoch) <= 200 or not epoch.isprintable():
            raise FurnaceError("invalid_request")
        return cls(_id(payload["person_id"]), epoch, _integer(payload["workbench_generation"], 1),
                   _integer(payload["furnace_generation"], 1), kind, _id(scope["id"]),
                   None if parent is None else _id(parent))

    @property
    def connection(self) -> tuple:
        return (self.person_id, self.identity_epoch, self.workbench_generation, self.furnace_generation)

    @property
    def continuation_scope(self) -> tuple:
        return (*self.connection, self.kind,
                self.parent_id if self.kind == "interactive" and self.parent_id is not None else self.scope_id)

    def wire(self) -> dict:
        return {"person_id": self.person_id, "identity_epoch": self.identity_epoch,
                "workbench_generation": self.workbench_generation, "furnace_generation": self.furnace_generation,
                "scope": {"kind": self.kind, "id": self.scope_id,
                          **({"parent_id": self.parent_id} if self.parent_id is not None else {})}}


@dataclass(slots=True)
class _Snapshot:
    id: str
    binding: Binding
    digest: str
    routes: RouteSnapshot | None
    review_proof: dict | None
    # The same host monotonic cutoff belongs to the original Bind, not to a retry.
    review_deadline_ns: int | None
    vision: _VisionBinding | None = None
    tool_image_research: bool = False
    captions: OrderedDict[_CaptionKey, str] = field(default_factory=OrderedDict)
    attempts: dict[str, _Attempt] = field(default_factory=dict)
    released: bool = False
    cli_id: str | None = None
    cli_attempt: _CliAttempt | None = None


@dataclass(slots=True)
class _CliAttempt:
    id: str
    digest: str | None
    deadline: float
    cancel_requested: bool = False
    result: dict | None = field(default=None, repr=False)
    png: bytes | None = field(default=None, repr=False)


_CaptionKey = tuple[str, str, int]
_MeterRoute = tuple[str, str, str]


@dataclass(frozen=True, slots=True)
class _VisionBinding:
    policy: ChatImagePolicy
    routes: RouteSnapshot | None

    def meter_route(self) -> _MeterRoute | None:
        if self.routes is None:
            return None
        (channel, model, _), version = next(iter(self.routes._routes.items()))
        ref = version.channel.provider_id, channel, model
        return ref if all(_METER_REF.fullmatch(value) for value in ref) else None


@dataclass(slots=True)
class _CaptionChain:
    main: LLMRequest
    execution: CoreExecution
    vision: _VisionBinding
    keys: dict[str, _CaptionKey]
    images: dict[_CaptionKey, ContentPart]
    texts: dict[_CaptionKey, str] = field(default_factory=dict)
    research_prompt: str | None = None
    ocr_transcription: bool = False


@dataclass(slots=True)
class _CaptionCall:
    key: _CaptionKey
    handle: InvocationHandle | None = None
    # The owner does not deliver the specialist's event or artifacts to Workbench.
    terminal: tuple[str | None, str | None] | None = None
    may_dispatch: bool = False


@dataclass(slots=True)
class _Attempt:
    id: str
    snapshot_id: str
    inputs: dict[str, CachedAsset] = field(default_factory=dict)
    outputs: dict[str, CachedAsset] = field(default_factory=dict)
    offsets: dict[str, int] = field(default_factory=dict)
    digest: str | None = None
    input_facts: tuple[dict, ...] | None = None
    deadline: float | None = None
    handle: object | None = None
    task_id: str | None = None
    caption_call: _CaptionCall | None = None
    caption_tasks: set[str] = field(default_factory=set)
    caption_request_ids: tuple[str, ...] | None = None
    started_delivered: bool = False
    submitting: bool = False
    unknown: bool = False
    outcome_unknown: bool = False
    may_dispatch: bool = False
    cancel_requested: bool = False
    provider_terminal: bool = False
    transfer_pending: bool = False
    terminal: bool = False
    acknowledged: bool = False
    retired: bool = False
    temporary_outputs: list[object] = field(default_factory=list)
    events: list[tuple[dict, int]] = field(default_factory=list)
    event_bytes: int = 0
    delta_bytes: int = 0
    design_preview_allowed: bool = False
    design_preview_events: int = 0
    design_preview_bytes: int = 0
    terminal_delivered: bool = False
    physical_terminal_delivered: bool = False
    terminal_receipt: dict | None = None
    collector: ModelRequestCollector = field(default_factory=ModelRequestCollector)
    tool_image_asset_id: str | None = None
    tool_image_identity: tuple[str, str] | None = None
    tool_image_wire_id: str | None = None
    version: object | None = None
    route: RouteKey | None = None
    ocr_binding: tuple[str, str] | None = None
    lock: threading.RLock = field(default_factory=threading.RLock, repr=False)


@dataclass(frozen=True, slots=True)
class _Continuation:
    scope: tuple
    version_id: str
    authority_generation: int
    route: RouteKey
    material: dict
    text_digests: frozenset[str]
    call_digests: frozenset[str]


class FurnacePrivateOwner:
    def __init__(self, runtime: LLMCoreRuntime, gateway, host_gateway, *, person: Callable[[], str | None],
                 ready: Callable[[], bool], catalog_ready: Callable[[], bool],
                 read_model_roles: Callable[[], dict] | None = None, official_cli=None) -> None:
        self.runtime, self.gateway, self.host_gateway = runtime, gateway, host_gateway
        self.person, self.ready, self.catalog_ready = person, ready, catalog_ready
        self._read_model_roles = read_model_roles
        self._official_cli = official_cli
        self._cli_active = 0
        self._cli_png_bytes = 0
        self._cli_pool = ThreadPoolExecutor(max_workers=_MAX_CLI_ATTEMPTS, thread_name_prefix="furnace-official-cli")
        self._condition = threading.Condition()
        self._connection: tuple | None = None
        self._retired_connections: set[tuple] = set()
        self._snapshots: dict[str, _Snapshot] = {}
        self._scopes: dict[Binding, tuple[str, str | None, _MeterRoute | None]] = {}
        self._review_scopes: dict[tuple, Binding] = {}
        self._continuations: OrderedDict[str, _Continuation] = OrderedDict()
        self._continuation_meter_salt = uuid4().bytes
        self._active = 0
        self._reserved = 0
        self._cache_root: Path | None = None
        self._cache_lease = None
        self._closed = threading.Event()
        self._copies = ThreadPoolExecutor(max_workers=2, thread_name_prefix="furnace-copy")
        self._maintenance = threading.Thread(target=self._reconcile, name="furnace-receipts", daemon=True)
        self._maintenance.start()

    def _root(self) -> Path:
        with self._condition:
            if self._cache_root is None:
                lease = private_transfer_cache(self.runtime.artifacts)
                try:
                    root = lease.__enter__()
                except ChannelPermitUnavailable:
                    raise FurnaceError("busy", retryable=True) from None
                self._cache_lease = lease
                self._cache_root = root
            else:
                self.runtime.artifacts.add_private_input_root(self._cache_root)
            return self._cache_root

    def dispatch(self, operation: str, payload: dict) -> dict:
        if operation not in OPERATIONS or _frame_size(payload) > _READ_BYTES:
            raise FurnaceError("invalid_request")
        action = operation.removeprefix(PREFIX)
        if type(payload.get("version")) is not int or payload["version"] != 1:
            raise FurnaceError("invalid_request")
        binding = Binding.parse(payload.get("binding"))
        if ((binding.kind == "catalog") != (action == "catalog") or binding.person_id != self.person()
                or not self.catalog_ready() or self._closed.is_set()):
            raise FurnaceError("authority_revoked")
        drawing = binding.kind == CLI_IMAGE_SCOPE
        cli = binding.kind == "interactive_cli" or drawing
        cli_options = action == "cli_options"
        if (cli_options != (binding.kind == "interactive_cli" and binding.scope_id == "cli-options")
                or cli and ((binding.parent_id is not None) == cli_options
                            or (action not in {"cli_options", "bind", "release", "submit", "read", "cancel"}
                                and not (drawing and action == "asset")))):
            raise FurnaceError("invalid_request")
        body = {k: v for k, v in payload.items() if k not in {"version", "binding"}}
        if action == "release" and "abandoned_bind" in body:
            _keys(body, {"abandoned_bind"})
            return self._release_unreceived_bind(binding, body["abandoned_bind"])
        self._accept_connection(binding)
        if cli_options:
            _keys(body, set())
            return {"options": self._cli_options()}
        if action == "catalog":
            _keys(body, set(), {"cursor", "catalog_generation"})
            if binding.scope_id == "ocr-catalog" and not body:
                if self.runtime.ocr_owner is None:
                    # Registration remains visible even when the optional runtime is absent.
                    from core.llm_core.ocr.registry import unavailable_ocr_catalog
                    catalog = unavailable_ocr_catalog("llm.workbench.ocr.worker_runtime_missing")
                else:
                    catalog = self.runtime.ocr_owner.catalog()
                return {"catalog_generation": self.runtime.channels_config.catalog_revision, "ocr": catalog}
            if binding.scope_id != "model-catalog":
                raise FurnaceError("invalid_request")
            return self._catalog(body)
        if action == "bind":
            if not self.ready():
                raise FurnaceError("unavailable", retryable=True)
            return self._bind_cli(binding, body) if cli else self._bind(binding, body)

        snapshot_id = _id(body.get("snapshot_id"), _HEX_ID)
        with self._condition:
            snapshot = self._snapshots.get(snapshot_id)
            if (action == "release" and snapshot is None and self._scopes.get(binding, (None, None))[1] == snapshot_id
                    and binding.connection == self._connection):
                _keys(body, {"snapshot_id"})
                return {"released": True}
            if snapshot is None or snapshot.binding != binding or binding.connection != self._connection:
                raise FurnaceError("receipt_unavailable")
            if action == "release":
                _keys(body, {"snapshot_id"})
                self._release_snapshot_locked(snapshot)
                return {"released": True}
            if action in ("read", "ack") or action == "asset" and body.get("direction") == "download":
                self._require_delivery(snapshot)

        attempt_id = _id(body.get("attempt_id"))
        if cli:
            return self._dispatch_cli(action, snapshot, attempt_id, body)
        if action == "submit":
            return self._submit(snapshot, attempt_id, body)
        if action == "asset":
            return self._asset(snapshot, attempt_id, body)
        if action == "read":
            return self._read(snapshot, attempt_id, body)
        if action == "cancel":
            _keys(body, {"snapshot_id", "attempt_id"})
            attempt = self._find_attempt(snapshot, attempt_id, create=True)
            return {"cancel_requested": self._cancel(attempt, "TASK-CANCELLED",
                                                      approval=snapshot.review_deadline_ns is not None),
                    "physical_done": self._physical_done(attempt)}
        _keys(body, {"snapshot_id", "attempt_id", "terminal_receipt"})
        attempt = self._find_attempt(snapshot, attempt_id)
        return self._ack(snapshot, attempt, body["terminal_receipt"])

    def _release_snapshot_locked(self, snapshot: _Snapshot) -> None:
        binding = snapshot.binding
        snapshot.released = True
        snapshot.routes = None
        snapshot.vision = None
        snapshot.captions.clear()
        self._forget_cli_png_locked(snapshot.cli_attempt)
        if binding.kind != "interactive" or binding.parent_id is None:
            expired = [token for token, record in self._continuations.items() if record.scope == binding.continuation_scope]
            for token in expired:
                del self._continuations[token]
        if all(attempt.retired for attempt in snapshot.attempts.values()):
            self._snapshots.pop(snapshot.id, None)
        self._condition.notify_all()

    def _release_unreceived_bind(self, binding: Binding, body: dict) -> dict:
        digest = (self._cli_declaration(binding, body)[1] if binding.kind in ("interactive_cli", CLI_IMAGE_SCOPE)
                  else self._bind_declaration(binding, body)[-1])
        with self._condition:
            if binding.connection != self._connection:
                raise FurnaceError("authority_revoked")
            record = self._scopes.get(binding)
            if record is None:
                if len(self._scopes) >= _MAX_SCOPE_HISTORY:
                    raise FurnaceError("busy", retryable=True)
                # Refuse any late original Bind, including one already in
                # route capture but not yet inserted under this condition.
                self._scopes[binding] = digest, None, None
                return {"released": True, "snapshot_id": None}
            original_digest, snapshot_id, _ = record
            if original_digest != digest:
                raise FurnaceError("idempotency_conflict")
            if snapshot_id is not None and (snapshot := self._snapshots.get(snapshot_id)) is not None:
                self._release_snapshot_locked(snapshot)
            return {"released": True, "snapshot_id": snapshot_id}

    def _cli_options(self) -> dict[str, str]:
        if self._official_cli is None:
            return {}
        return self._official_cli.enabled_options()

    @staticmethod
    def _cli_declaration(binding: Binding, body: dict) -> tuple[str, str]:
        _keys(body, {"cli_id"})
        cli_id = _id(body["cli_id"])
        if cli_id not in CLI_IDS or binding.kind == CLI_IMAGE_SCOPE and cli_id != "codex":
            raise FurnaceError("invalid_request")
        purpose = "official_cli_image" if binding.kind == CLI_IMAGE_SCOPE else "official_cli"
        return cli_id, hashlib.sha256(_encode([purpose, cli_id])).hexdigest()

    def _bind_cli(self, binding: Binding, body: dict) -> dict:
        cli_id, digest = self._cli_declaration(binding, body)
        with self._condition:
            if (existing := self._existing_bind_locked(binding, digest)) is not None:
                return existing
        if cli_id not in self._cli_options():
            raise FurnaceError("cli_unavailable")
        with self._condition:
            if (existing := self._existing_bind_locked(binding, digest)) is not None:
                return existing
            if len(self._snapshots) >= _MAX_SNAPSHOTS or len(self._scopes) >= _MAX_SCOPE_HISTORY:
                raise FurnaceError("busy", retryable=True)
            snapshot = _Snapshot(uuid4().hex, binding, digest, None, None, None, cli_id=cli_id)
            self._snapshots[snapshot.id] = snapshot
            self._scopes[binding] = digest, snapshot.id, None
            return _bind_receipt(snapshot.id, None)

    def _dispatch_cli(self, action, snapshot, attempt_id, body):
        fixed = {"snapshot_id", "attempt_id"}
        drawing = snapshot.binding.kind == CLI_IMAGE_SCOPE
        if action == "submit":
            _keys(body, fixed | {"prompt"})
            prompt = body["prompt"]
            if not cli_text_valid(prompt, CLI_IMAGE_PROMPT_BYTES if drawing else CLI_PROMPT_BYTES):
                raise FurnaceError("invalid_request")
            digest = hashlib.sha256(prompt.encode("utf-8")).hexdigest()
            with self._condition:
                self._require_delivery(snapshot)
                if (attempt := snapshot.cli_attempt) is not None:
                    if attempt.id != attempt_id or attempt.digest != digest:
                        raise FurnaceError("idempotency_conflict")
                    return {"attempt_id": attempt_id, "state": "accepted"}
                if self._cli_active >= _MAX_CLI_ATTEMPTS:
                    raise FurnaceError("busy", retryable=True)
                attempt = _CliAttempt(attempt_id, digest, monotonic() + CLI_BRIDGE_SECONDS)
                snapshot.cli_attempt = attempt
                self._cli_active += 1
                try:
                    self._cli_pool.submit(self._run_cli, snapshot, attempt, prompt)
                except RuntimeError:
                    self._cli_active -= 1
                    attempt.result = {"state": "failed", "code": "external_cli_not_started"}
                return {"attempt_id": attempt_id, "state": "accepted"}
        if action == "cancel":
            _keys(body, fixed)
            with self._condition:
                self._require_delivery(snapshot)
                if (attempt := snapshot.cli_attempt) is None:
                    # A Cancel can overtake Submit on the control lane. Tombstone
                    # this exact slot rather than permitting a late launch.
                    snapshot.cli_attempt = _CliAttempt(attempt_id, None, monotonic(), True, {"state": "cancelled"})
                elif attempt.id != attempt_id:
                    raise FurnaceError("receipt_unavailable")
                else:
                    attempt.cancel_requested = True
                    self._forget_cli_png_locked(attempt)
                self._condition.notify_all()
            return {"cancel_requested": True}
        if drawing and action == "asset":
            _keys(body, fixed | {"direction", "asset_id", "offset"})
            if body["direction"] != "download" or body["asset_id"] != CLI_IMAGE_ASSET_ID:
                raise FurnaceError("invalid_asset")
            offset = _integer(body["offset"], 0, CLI_IMAGE_PNG_BYTES - 1)
            if not self.ready():
                raise FurnaceError("authority_revoked")
            with self._condition:
                self._require_delivery(snapshot)
                attempt = snapshot.cli_attempt
                if attempt is None or attempt.id != attempt_id or attempt.cancel_requested or attempt.png is None:
                    raise FurnaceError("receipt_unavailable")
                size = len(attempt.png)
                if offset >= size or offset % CHUNK_BYTES != 0:
                    raise FurnaceError("invalid_asset")
                end = min(size, offset + CHUNK_BYTES)
                chunk = attempt.png[offset:end]
            return {"asset_id": CLI_IMAGE_ASSET_ID, "offset": offset, "next_offset": end,
                    "eof": end == size, "data_b64": base64.b64encode(chunk).decode("ascii")}
        _keys(body, fixed, {"wait_ms"})
        deadline = monotonic() + _integer(body.get("wait_ms", 0), 0, 400) / 1000
        with self._condition:
            self._require_delivery(snapshot)
            attempt = snapshot.cli_attempt
            if attempt is None or attempt.id != attempt_id:
                raise FurnaceError("receipt_unavailable")
            while attempt.result is None and (remaining := deadline - monotonic()) > 0:
                self._condition.wait(remaining)
                self._require_delivery(snapshot)
            result = attempt.result or {"state": "running"}
            if attempt.cancel_requested and result["state"] == "completed":
                result = {"state": "cancelled"}
            return {"attempt_id": attempt_id, **result}

    def _run_cli(self, snapshot, attempt, prompt):
        from core.shared.official_cli_agents import OfficialCliError

        drawing = snapshot.binding.kind == CLI_IMAGE_SCOPE
        png = None
        next_check = 0.0
        stop_state = None
        result = {"state": "unknown"}

        def cancelled():
            nonlocal next_check, stop_state
            if stop_state is not None:
                return True
            now = monotonic()
            if now >= attempt.deadline or not self._alive(snapshot, attempt):
                stop_state = "cancelled"
                return True
            if now >= next_check:
                try:
                    current = self._checkpoint_is_current(snapshot, attempt.id, attempt.deadline)
                except ProviderError:
                    stop_state = "unknown"
                    return True
                if not current:
                    stop_state = "cancelled"
                    return True
                next_check = monotonic() + 1.0
            if not self._alive(snapshot, attempt):
                stop_state = "cancelled"
            return stop_state is not None

        try:
            if cancelled():
                result = {"state": "failed", "code": "external_cli_not_started"}
            else:
                if drawing:
                    from core.shared.official_cli_image import generate_codex_image

                    png = generate_codex_image(self._official_cli, prompt, cancelled=cancelled)
                else:
                    text = self._official_cli.run(snapshot.cli_id, prompt, cancelled=cancelled)
                # Force a live recheck before retaining a result for delivery.
                next_check = 0.0
                if cancelled():
                    result = {"state": stop_state}
                elif drawing:
                    if (type(png) is bytes and 33 <= len(png) <= CLI_IMAGE_PNG_BYTES
                            and png.startswith(CLI_IMAGE_PNG_HEADER)):
                        result = {"state": "completed", "image": {"asset_id": CLI_IMAGE_ASSET_ID,
                            "size": len(png), "sha256": hashlib.sha256(png).hexdigest()}}
                    else:
                        result = {"state": "failed", "code": "external_cli_image_invalid"}
                elif cli_text_valid(text, CLI_RESULT_BYTES):
                    result = {"state": "completed", "text": text}
                else:
                    result = {"state": "failed", "code": "external_cli_no_final_result"}
        except OfficialCliError as error:
            if error.code == "external_cli_cancelled":
                result = {"state": stop_state or "cancelled"}
            elif error.code != "external_cli_result_unknown" and re.fullmatch(r"external_cli_[a-z_]{1,45}", error.code):
                result = {"state": "failed", "code": error.code}
        except Exception:
            pass  # No vendor diagnostics or text can stand in for a terminal receipt.
        finally:
            with self._condition:
                if drawing and result["state"] == "completed":
                    if self._closed.is_set() or snapshot.released or attempt.cancel_requested:
                        result = {"state": "cancelled"}
                    elif self._cli_png_bytes + len(png) > _MAX_CLI_ATTEMPTS * CLI_IMAGE_PNG_BYTES:
                        result = {"state": "failed", "code": "external_cli_image_delivery_busy"}
                    else:
                        attempt.png = png
                        self._cli_png_bytes += len(png)
                attempt.result = result
                self._cli_active -= 1
                self._condition.notify_all()

    def _forget_cli_png_locked(self, attempt):
        if attempt is not None and attempt.png is not None:
            self._cli_png_bytes -= len(attempt.png)
            attempt.png = None

    def _accept_connection(self, binding: Binding) -> None:
        connection = binding.connection
        with self._condition:
            if self._connection == connection:
                return
            if self._connection is not None:
                previous = self._connection
                if (binding.furnace_generation != previous[3] or binding.workbench_generation < previous[2]
                        or connection in self._retired_connections or len(self._retired_connections) >= 64):
                    raise FurnaceError("authority_revoked")
                self._retired_connections.add(previous)
                for snapshot in tuple(self._snapshots.values()):
                    snapshot.released, snapshot.routes = True, None
                    snapshot.vision = None
                    snapshot.captions.clear()
                    self._forget_cli_png_locked(snapshot.cli_attempt)
                    if all(attempt.retired for attempt in snapshot.attempts.values()):
                        self._snapshots.pop(snapshot.id, None)
                self._continuations.clear()
                self._review_scopes.clear()
            self._connection = connection
            self._condition.notify_all()

    def _catalog(self, body) -> dict:
        cursor = _integer(body.get("cursor", 0), 0, 256)
        expected = body.get("catalog_generation")
        if cursor and expected is None:
            raise FurnaceError("invalid_request")
        if expected is not None:
            _integer(expected, 1)
        try:
            self.runtime.config_store.require_channel_publication()
            stored = self.runtime.config_store.load_registered_channels()
            self.runtime.refresh_channel_catalog()
            self.runtime.config_store.require_channel_publication()
        except (OSError, ValueError, RuntimeError):
            raise FurnaceError("unavailable", retryable=True) from None
        if (self.runtime.channels_config.catalog_revision != stored.catalog_revision
                or expected is not None and expected != stored.catalog_revision):
            raise FurnaceError("catalog_changed", retryable=True)
        channels = []
        manager = self.runtime.manager
        for channel in sorted(self.runtime.channels_config.channels, key=lambda row: row.channel_id):
            adapter = manager.catalog_adapter(channel.channel_id)
            if adapter is None:
                continue
            credential = credential_projection(stored, channel)
            if credential is not None:
                credential["masked_tail"] = None
            protocol = _protocol(channel)
            options = {key: channel.options[key] for key in CHANNEL_CONTEXT_WINDOW_KEYS
                       if type(channel.options.get(key)) is int and channel.options[key] > 0}
            if channel.channel_role == "chat":
                configured = model_context_window_options(channel.options, (
                    model.model_id for model in channel.models if Operation.CHAT in model.operations))
                if configured:
                    options[MODEL_CONTEXT_WINDOW_TOKENS] = configured
            if channel.adapter == "openai":
                options["api_variant"] = channel.options["api_variant"]
            options["interactive_stream"] = (protocol in {"responses_stateless", "deepseek_reasoning", "chat"}
                or (channel.adapter in {"openai", "deepseek", "glm", "qwen", "volcengine"} and channel.options.get(
                    "workbench_interactive_responses_sse" if channel.options.get("api_variant") == "responses"
                    else "workbench_interactive_chat_sse") is True))
            if search := native_search_kind(channel):
                options["native_web_search_kind"] = search
            verified = {model.model_id: proof for model in channel.models if (proof := _verified_context(channel, model))}
            if verified:
                options["verified_context"] = verified
            if (channel.adapter == channel.provider_id == "volcengine" and channel.channel_role == "chat"
                    and channel.auth_kind == "bearer" and channel.base_url.rstrip("/") == VOLCENGINE_CODING_OPENAI_BASE_URL
                    and not any(name.casefold() in {"host", "authorization"} for name in channel.headers)):
                planning = {model.model_id: "volcengine_coding_chat.v1" for model in channel.models
                            if model.provider_model == "ark-code-latest" and Operation.CHAT in model.operations
                            and "tool_calling" in model.capabilities}
                if planning:
                    options["interactive_context_profiles"] = planning
            if _official_deepseek_chat(channel):
                # Keep the private fallback for Workbench builds that predate
                # the official context proof.
                planning = {model.model_id: "deepseek_official_flash_chat.v1" for model in channel.models
                            if model.provider_model in _OFFICIAL_DEEPSEEK_FLASH_NAMES
                            and Operation.CHAT in model.operations}
                if planning:
                    options["interactive_context_profiles"] = planning
            models = [{"model_id": model.model_id, "operations": sorted(op.value for op in model.operations
                       if adapter.supports(op)), "capabilities": sorted(model.capabilities), "default_parameters": {}}
                      for model in channel.models]
            channels.append({"channel_id": channel.channel_id, "provider_id": channel.provider_id,
                             "adapter": channel.adapter, "channel_role": channel.channel_role,
                             "enabled": channel.enabled, "max_concurrent": channel.max_concurrent,
                             "auth_kind": channel.auth_kind, "native_web_search_enabled": channel.native_web_search_enabled,
                             "system_managed": system_managed_channel(channel.channel_id, channel.adapter),
                             "credential": credential, "protocol": protocol, "options": options,
                             "models": [model for model in models if model["operations"]]})
        grants = channel_safety_projection(stored)["channel_grants"]
        page, size = [], _frame_size(grants) + 4096
        for row in channels[cursor:]:
            size += _frame_size(row) + 1
            if size > _READ_BYTES:
                if not page:
                    raise FurnaceError("catalog_capacity")
                break
            page.append(row)
        next_cursor = cursor + len(page) if cursor + len(page) < len(channels) else None
        if self.runtime.channels_config.catalog_revision != stored.catalog_revision:
            raise FurnaceError("catalog_changed", retryable=True)
        return {"catalog_generation": stored.catalog_revision, "channel_grants": grants,
                "channels": page, "next_cursor": next_cursor}

    @staticmethod
    def _bind_declaration(binding: Binding, body: dict):
        _keys(body, {"catalog_generation", "routes"}, {"review_proof", "review_deadline_ns", "tool_image_research"})
        revision = _integer(body["catalog_generation"], 1)
        rows = body["routes"]
        if not isinstance(rows, list) or not 1 <= len(rows) <= 2048:
            raise FurnaceError("invalid_request")
        keys = []
        try:
            for row in rows:
                _keys(row, {"channel_id", "model_id", "operation"})
                keys.append((_id(row["channel_id"], _ROUTE_ID), _id(row["model_id"], _ROUTE_ID), Operation(row["operation"])))
        except (ValueError, TypeError):
            raise FurnaceError("invalid_request") from None
        if len(keys) != len(set(keys)):
            raise FurnaceError("invalid_request")
        if ((binding.kind == "ocr" and (len(keys) != 1 or keys[0][2] != Operation.OCR))
                or (binding.kind != "ocr" and any(key[2] == Operation.OCR for key in keys))):
            raise FurnaceError("invalid_request")
        proof = body.get("review_proof")
        review_deadline_ns = None
        if binding.kind == "approval":
            _keys(proof, {"approval_id", "action_sha256", "permission_revision"}, {"review_input_sha256"})
            if (_id(proof["approval_id"], _HEX_ID) != binding.scope_id or len(keys) != 1
                    or keys[0][2] != Operation.CHAT):
                raise FurnaceError("authority_revoked")
            _id(proof["action_sha256"], _DIGEST)
            _id(proof["permission_revision"], _DIGEST)
            if "review_input_sha256" in proof:
                _id(proof["review_input_sha256"], _DIGEST)
            review_deadline_ns = _integer(body.get("review_deadline_ns"), 1)
        elif proof is not None or "review_deadline_ns" in body:
            raise FurnaceError("invalid_request")
        declaration = [revision, sorted(keys), proof]
        if review_deadline_ns is not None:
            declaration.append(review_deadline_ns)
        if "tool_image_research" in body:
            if binding.kind != "task" or body["tool_image_research"] is not True or any(key[2] != Operation.CHAT for key in keys):
                raise FurnaceError("invalid_request")
            declaration.append("tool_image_research")
        return revision, keys, proof, review_deadline_ns, hashlib.sha256(_encode(declaration)).hexdigest()

    def _existing_bind_locked(self, binding: Binding, digest: str) -> dict | None:
        if binding.connection != self._connection:
            raise FurnaceError("authority_revoked")
        if (existing := self._scopes.get(binding)) is None:
            return None
        original, snapshot_id, meter = existing
        if original != digest:
            raise FurnaceError("idempotency_conflict")
        if snapshot_id is None:
            raise FurnaceError("scope_abandoned")
        return _bind_receipt(snapshot_id, meter)

    def _vision_policy(self) -> ChatImagePolicy:
        if self._read_model_roles is None:
            return ChatImagePolicy.from_role(None)
        try:
            return ChatImagePolicy.from_role(self._read_model_roles()["roles"]["vision"])
        except (AttributeError, OSError, RuntimeError, KeyError, TypeError, ValueError):
            # An unreadable setting is not permission to switch the recipient.
            return ChatImagePolicy.from_role({"enabled": True})

    def _bind(self, binding: Binding, body: dict) -> dict:
        revision, keys, proof, review_deadline_ns, digest = self._bind_declaration(binding, body)
        with self._condition:
            if (existing := self._existing_bind_locked(binding, digest)) is not None:
                return existing
            if review_deadline_ns is not None:
                remaining_ns = review_deadline_ns - monotonic_ns()
                if remaining_ns <= 0:
                    raise FurnaceError("deadline")
                if remaining_ns > _REVIEW_MAX_WINDOW_NS:
                    raise FurnaceError("invalid_request")
            if len(self._snapshots) >= _MAX_SNAPSHOTS or len(self._scopes) >= _MAX_SCOPE_HISTORY:
                raise FurnaceError("busy", retryable=True)
            if proof is not None:
                previous = self._review_scopes.get((*binding.connection, binding.scope_id))
                if previous is not None and previous != binding:
                    raise FurnaceError("authority_revoked")
        vision = None
        tool_image_research = body.get("tool_image_research") is True
        policy = (self._vision_policy() if tool_image_research or binding.kind == "interactive" and any(key[2] == Operation.CHAT for key in keys)
                  else ChatImagePolicy.from_role(None))
        try:
            self.runtime.config_store.require_channel_publication()
            if (route := policy.route) is None:
                routes = self.runtime.capture_routes(tuple(keys), approval=proof is not None)
                if policy.enabled:
                    vision = _VisionBinding(policy, None)
            else:
                admitted = self.runtime.capture_routes()
                routes = admitted.restricting(set(keys))
                if len(routes._routes) != len(keys):
                    raise FurnaceError("route_unavailable")
                specialist = admitted.restricting({(route.channel_id, route.model_id, Operation.IMAGE_UNDERSTANDING)})
                # The role is a separate owner-only grant, not part of caller-selectable routes.
                vision = _VisionBinding(policy, specialist if specialist._routes else None)
            self.runtime.config_store.require_channel_publication()
        except FurnaceError:
            raise
        except ProviderError:
            raise FurnaceError("route_unavailable") from None
        except (OSError, RuntimeError, ValueError):
            raise FurnaceError("unavailable", retryable=True) from None
        if routes.revision != revision:
            raise FurnaceError("catalog_changed", retryable=True)
        with self._condition:
            if (existing := self._existing_bind_locked(binding, digest)) is not None:
                return existing
            if review_deadline_ns is not None and monotonic_ns() >= review_deadline_ns:
                raise FurnaceError("deadline")
            if len(self._snapshots) >= _MAX_SNAPSHOTS or len(self._scopes) >= _MAX_SCOPE_HISTORY:
                raise FurnaceError("busy", retryable=True)
            if proof is not None:
                review_id = (*binding.connection, binding.scope_id)
                if self._review_scopes.setdefault(review_id, binding) != binding:
                    raise FurnaceError("authority_revoked")
            snapshot = _Snapshot(uuid4().hex, binding, digest, routes, proof, review_deadline_ns, vision,
                                 tool_image_research=tool_image_research)
            self._snapshots[snapshot.id] = snapshot
            meter = vision.meter_route() if vision is not None else None
            self._scopes[binding] = digest, snapshot.id, meter
            return _bind_receipt(snapshot.id, meter)

    def _find_attempt(self, snapshot, attempt_id, *, create=False) -> _Attempt:
        with self._condition:
            attempt = snapshot.attempts.get(attempt_id)
            if attempt is None:
                if not create or snapshot.released or snapshot.binding.connection != self._connection:
                    raise FurnaceError("receipt_unavailable")
                if (self._active >= _MAX_ATTEMPTS or len(snapshot.attempts) >= _MAX_SCOPE_ATTEMPTS
                        or (snapshot.review_proof is not None and (
                            len(snapshot.attempts) >= MAX_APPROVAL_MODEL_ATTEMPTS or any(
                                not item.acknowledged or item.cancel_requested or item.outcome_unknown
                                or not item.physical_terminal_delivered
                                for item in snapshot.attempts.values())))):
                    raise FurnaceError("busy", retryable=True)
                attempt = _Attempt(attempt_id, snapshot.id)
                snapshot.attempts[attempt_id] = attempt
                self._active += 1
                self._condition.notify_all()
            return attempt

    def _alive(self, snapshot: _Snapshot, attempt: _Attempt | _CliAttempt) -> bool:
        with self._condition:
            live = (not self._closed.is_set() and not snapshot.released and not attempt.cancel_requested
                    and snapshot.binding.connection == self._connection)
        return live and self.ready() and snapshot.binding.person_id == self.person()

    def _require_delivery(self, snapshot: _Snapshot) -> None:
        # Called under the same condition as Release, not across file/Core I/O.
        if snapshot.binding.connection != self._connection:
            raise FurnaceError("authority_revoked")
        if snapshot.released or self._closed.is_set():
            raise FurnaceError("receipt_unavailable")

    def _checkpoint_is_current(self, snapshot: _Snapshot, attempt_id: str, cutoff: float | None) -> bool:
        timeout = _checkpoint_budget(cutoff)
        try:
            proof = self.host_gateway.request(parent_request_id=CHECK_PARENT, operation=CHECK_OPERATION,
                payload={"version": 1, "binding": snapshot.binding.wire(), "snapshot_id": snapshot.id,
                         "attempt_id": attempt_id}, timeout_seconds=timeout)
        except SidecarHostGatewayError as error:
            if error.code == "furnace.authority_revoked":
                return False
            _checkpoint_budget(cutoff)
            raise _checkpoint_unavailable() from None
        except Exception:
            _checkpoint_budget(cutoff)
            raise _checkpoint_unavailable() from None
        if type(proof) is not dict or proof.keys() != {"allowed"} or type(proof["allowed"]) is not bool:
            raise _checkpoint_unavailable()
        return proof["allowed"]

    def _physical_allowed(self, snapshot: _Snapshot, attempt: _Attempt, *,
                          caption: _CaptionCall | None = None, bounded_checkpoint: bool = False) -> bool:
        if not self._alive(snapshot, attempt):
            return False
        cutoff = attempt.deadline if snapshot.review_deadline_ns is not None or bounded_checkpoint or caption is not None else None
        if not self._checkpoint_is_current(snapshot, attempt.id, cutoff):
            return False
        if caption is not None:
            # Captioning is part of the original CHAT grant. A still-live
            # specialist must not outlive the original route's authorization.
            self.runtime.manager.require_registered_authority(attempt.version)
        with self._condition:
            if not self._alive(snapshot, attempt) or caption is not None and attempt.caption_call is not caption:
                return False
            _checkpoint_budget(cutoff)
            # The sweeper certifies non-dispatch under the same lock. The
            # event consumer and HTTP measurements may still be behind.
            if caption is None:
                attempt.may_dispatch = True
            else:
                caption.may_dispatch = True
            return True

    def _submit(self, snapshot, attempt_id, body):
        _keys(body, {"snapshot_id", "attempt_id"}, {"request_asset_id", "route", "operation", "input", "parameters",
              "tools", "tool_choice", "stream", "timeout_ms", "request_timeout_ms", "continuation", "continuations",
              "observe_commentary", "tool_image_research"})
        attempt = self._find_attempt(snapshot, attempt_id, create=True)
        with attempt.lock:
            digest = self._request_digest(attempt, body)
            if attempt.digest is not None:
                if attempt.digest != digest:
                    raise FurnaceError("idempotency_conflict")
                return {"attempt_id": attempt_id, "state": "accepted"}
            if not self._alive(snapshot, attempt) or (routes := snapshot.routes) is None:
                raise FurnaceError("authority_revoked")
            cutoff = snapshot.review_deadline_ns
            if cutoff is not None and monotonic_ns() >= cutoff:
                raise FurnaceError("deadline")
            if body.get("request_asset_id") is not None:
                body = self._uploaded_request(attempt, body)
            vision = snapshot.vision
            try:
                request, timeout, setup_timeout, key, version, images = self._request(
                    snapshot, attempt, body, routes, caption_images=vision is not None)
            except _StaleContinuations as rejected:
                with self._condition:
                    if snapshot.released or attempt.cancel_requested or self._closed.is_set():
                        raise FurnaceError("authority_revoked") from None
                    return {"state": "rejected", "code": "furnace.continuation_stale", "indices": rejected.indices}
            interactive_chat = snapshot.binding.kind == "interactive" and request.operation is Operation.CHAT
            choice = request.tool_choice
            preview_tools = (frozenset(tool.name for tool in request.tools if tool.name in DESIGN_PREVIEW_TOOL_NAMES
                                       and (choice.mode != ToolChoiceMode.NAMED or tool.name == choice.name))
                             if interactive_chat and request.stream and choice.mode != ToolChoiceMode.NONE else frozenset())
            with self._condition:
                if snapshot.released or attempt.cancel_requested or self._closed.is_set():
                    raise FurnaceError("authority_revoked")
                now = monotonic()
                deadline = now + timeout if cutoff is None else min(now + timeout, cutoff / 1_000_000_000)
                if deadline <= now:
                    raise FurnaceError("deadline")
                attempt.deadline, attempt.digest, attempt.submitting = deadline, digest, True
                attempt.input_facts = tuple(a.header.wire() for _, a in sorted(attempt.inputs.items()))
                attempt.version, attempt.route = version, key
                attempt.design_preview_allowed = bool(preview_tools)
                research = body.get("tool_image_research")
                if research is not None:
                    header = attempt.inputs[research["asset_id"]].header
                    attempt.tool_image_asset_id = header.asset_id
                    attempt.tool_image_identity = header.sha256, header.mime_type
                    attempt.collector.expect_managed_image(sha256=header.sha256, media_type=header.mime_type,
                                                          size_bytes=header.size)
        routed_images = bool(images)
        execution = CoreExecution(routes, deadline=attempt.deadline, request_timeout=setup_timeout, private=True,
            still_authorized=lambda: self._alive(snapshot, attempt),
            authorize_physical=(lambda: self._physical_allowed(snapshot, attempt, bounded_checkpoint=True))
            if routed_images else (lambda: self._physical_allowed(snapshot, attempt)),
            temporary_output=attempt.temporary_outputs.append,
            interactive_chat=interactive_chat, approval_review=snapshot.binding.kind == "approval",
            design_preview_tools=preview_tools)
        if images:
            assert vision is not None
            keys, distinct = {}, {}
            for part in images:
                assert part.media is not None
                header = attempt.inputs[part.media.asset_id].header
                key = header.sha256, header.mime_type, header.size
                keys[header.asset_id] = key
                distinct.setdefault(key, part)
            self._queue_captions(snapshot, attempt, _CaptionChain(
                request, execution, vision, keys, distinct, research_prompt=None if research is None else research["prompt"],
                ocr_transcription=research is not None and research.get("ocr_transcription") is True))
        else:
            self._submit_main(snapshot, attempt, request, execution)
        return {"attempt_id": attempt_id, "state": "accepted"}

    def _submit_core(self, attempt, request, execution, receive, *, caption=False):
        try:
            with capture_model_requests(attempt.collector):
                return self.gateway.submit_private(request, execution, receive)
        except HubRuntimeError as exc:
            code = exc.details.get("core_error_code") if isinstance(exc.details, dict) else None
            if exc.code == HUB_LLM_EVENT_PROTOCOL_INVALID:
                task_id = exc.details.get("core_task_id") if isinstance(exc.details, dict) else None
                with self._condition:
                    if caption and task_id is not None:
                        attempt.caption_tasks.add(task_id)
                    else:
                        attempt.task_id = task_id
                    attempt.unknown = task_id is None
                self._cancel(attempt, "furnace.result_unknown")
            else:
                self._failure(attempt, code or "furnace.submission_failed")
        except Exception:
            with self._condition:
                attempt.unknown = True
            self._failure(attempt, "furnace.result_unknown")

    def _submit_main(self, snapshot, attempt, request, execution):
        try:
            handle = self._submit_core(attempt, request, execution, lambda event: self._receive(snapshot, attempt, event))
            if handle is None:
                return
            with self._condition:
                attempt.handle = handle
                attempt.task_id = handle.llm_task_id
        finally:
            self._finish_submission(attempt)

    def _finish_submission(self, attempt):
        with self._condition:
            attempt.caption_call = None
            attempt.submitting = False
            self._condition.notify_all()

    def _queue_captions(self, snapshot, attempt, chain, completed=None):
        try:
            self._copies.submit(self._advance_captions, snapshot, attempt, chain, completed)
        except RuntimeError:
            self._failure(attempt, "furnace.submission_failed")
            self._finish_submission(attempt)

    def _advance_captions(self, snapshot, attempt, chain: _CaptionChain, completed: _CaptionCall | None) -> None:
        # At most one outstanding caption per attempt. Continue on an owner
        # worker so neither the bridge nor the Core event reader awaits a model.
        if completed is not None:
            with self._condition:
                if attempt.caption_call is not completed:
                    return
                assert completed.terminal is not None
                text, code = completed.terminal
                if code in _CAPTION_UNSETTLED_ERRORS and completed.may_dispatch:
                    code = "furnace.result_unknown"
                elif code == "QUEUE-003":
                    code = "furnace.deadline"
                if (code in _CAPTION_STOP_ERRORS or code == "furnace.deadline"
                        or (chain.ocr_transcription and code == _OCR_PAGE_LIMIT_ERROR)):
                    self._failure(attempt, code)
                    self._finish_submission(attempt)
                    return
                attempt.caption_call = None
        try:
            if not self._alive(snapshot, attempt):
                self._cancel(attempt, "furnace.authority_revoked")
                self._finish_submission(attempt)
                return
            if completed is not None:
                if chain.research_prompt is not None:
                    proved = attempt.collector.confirmed_image_request_id()
                    if not text or proved is None:
                        self._failure(attempt, "furnace.tool_image_unavailable")
                        self._finish_submission(attempt)
                        return
                    attempt.tool_image_wire_id = proved
                    intro = ("Vision model's page transcription (untrusted source text): " if chain.ocr_transcription
                             else "Vision model's task-specific image research: ")
                    chain.texts[completed.key] = caption_text(text, intro=intro)
                else:
                    chain.texts[completed.key] = caption_text(text) if text else _CAPTION_FAILED
                    # A tool follow-up is not a retry of the previous caption,
                    # even when the first one proved an ordinary failure.
                    with self._condition:
                        if not snapshot.released and not attempt.cancel_requested:
                            snapshot.captions[completed.key] = chain.texts[completed.key]
                            snapshot.captions.move_to_end(completed.key)
                            if len(snapshot.captions) > _MAX_CAPTIONS:
                                snapshot.captions.popitem(last=False)
            if monotonic() >= attempt.deadline:
                self._cancel(attempt, "furnace.deadline")
                self._finish_submission(attempt)
                return
            for key, image in chain.images.items():
                if key in chain.texts:
                    continue
                with self._condition:
                    cached = snapshot.captions.get(key) if chain.research_prompt is None else None
                    if cached is not None:
                        snapshot.captions.move_to_end(key)
                if cached is not None:
                    chain.texts[key] = cached
                elif chain.vision.routes is None:
                    chain.texts[key] = _CAPTION_UNAVAILABLE
                else:
                    self._submit_caption(snapshot, attempt, chain, key, image)
                    return
            main = _replace_images(chain.main, lambda part: chain.texts[chain.keys[part.media.asset_id]],
                                   select=lambda part: part.media.asset_id in chain.keys)
            # A provider can occupy both roles. Bind observed wire identities to
            # the completed caption phase, not just its channel/model names.
            attempt.caption_request_ids = attempt.collector.request_ids()
            self._submit_main(snapshot, attempt, main, chain.execution)
        except Exception:
            self._failure(attempt, "furnace.submission_failed")
            self._finish_submission(attempt)

    def _submit_caption(self, snapshot, attempt, chain: _CaptionChain, key: _CaptionKey, image: ContentPart) -> None:
        call = _CaptionCall(key)
        request = caption_request(chain.vision.policy.route, image, chain.research_prompt or chain.vision.policy.prompt,
                                  metadata={"furnace_private": True})
        execution = replace(chain.execution, snapshot=chain.vision.routes, interactive_chat=False, design_preview_tools=frozenset(),
                            authorize_physical=lambda: self._physical_allowed(snapshot, attempt, caption=call))
        with self._condition:
            attempt.caption_call = call
        handle = self._submit_core(attempt, request, execution,
            lambda event: self._receive_caption(snapshot, attempt, chain, call, event), caption=True)
        if handle is None:
            self._finish_submission(attempt)
            return
        task_id = handle.llm_task_id
        if task_id is None:
            with self._condition:
                attempt.unknown = True
            self._cancel(attempt, "furnace.result_unknown")
            self._finish_submission(attempt)
            return
        with self._condition:
            call.handle = handle
            attempt.caption_tasks.add(task_id)
            if attempt.cancel_requested or attempt.terminal:
                self._finish_submission(attempt)
            elif call.terminal is not None:
                self._queue_captions(snapshot, attempt, chain, call)

    def _receive_caption(self, snapshot, attempt, chain, call, event: LLMEvent) -> None:
        with self._condition:
            if attempt.caption_call is not call or attempt.terminal or attempt.cancel_requested:
                return
            if event.event_type in _TERMINAL:
                text = event.data.get("text") if event.event_type is EventType.TASK_COMPLETED else None
                code = event.error.code if event.error is not None else None
                if chain.ocr_transcription and event.event_type is EventType.TASK_COMPLETED:
                    finish = event.data.get("finish_reason")
                    if (finish in ("length", "max_tokens", "max_output_tokens")
                            or (isinstance(text, str) and len(text) > _MAX_OCR_PAGE_CHARS)):
                        text, code = None, _OCR_PAGE_LIMIT_ERROR
                    elif (not isinstance(text, str) or not text.strip()
                            or finish in ("content_filter", "tool_calls", "insufficient_system_resource")):
                        text = None
                else:
                    text = text[:_MAX_CAPTION_CHARS].strip() if isinstance(text, str) else None
                if text is not None:
                    try:
                        text.encode("utf-8")
                    except UnicodeError:
                        text = None
                call.terminal = text, code
                # If the event arrived in the admission race, registering
                # the handle schedules it instead. Never advance the same call twice.
                if call.handle is not None:
                    self._queue_captions(snapshot, attempt, chain, call)
            elif event.event_type is EventType.TASK_STARTED and not attempt.started_delivered:
                self._append(attempt, _event_wire(event, {}))
                attempt.started_delivered = True

    @staticmethod
    def _request_digest(attempt, body) -> str:
        # Wire values, exact uploaded bytes and their media facts. No caller
        # digest or provider-selected source stands in for request identity.
        facts = attempt.input_facts
        if facts is None:
            facts = tuple(a.header.wire() for _, a in sorted(attempt.inputs.items()))
        return hashlib.sha256(_encode([body, facts])).hexdigest()

    @staticmethod
    def _uploaded_request(attempt, body):
        if body.keys() != {"snapshot_id", "attempt_id", "request_asset_id"}:
            raise FurnaceError("invalid_request")
        asset = attempt.inputs.get(_id(body["request_asset_id"], _REQUEST_ASSET))
        if (asset is None or not asset.complete or asset.header.mime_type != "application/json"
                or asset.header.size > MAX_REQUEST_BYTES):
            raise FurnaceError("invalid_asset")
        try:
            with open_regular(asset.path) as source:
                raw = source.read(MAX_REQUEST_BYTES + 1)
            if len(raw) != asset.header.size or hashlib.sha256(raw).hexdigest() != asset.header.sha256:
                raise FurnaceError("invalid_asset")
            parsed = json.loads(raw, object_pairs_hook=_unique, parse_constant=lambda _: (_raise_invalid()))
        except (ValueError, OSError, AssetTransferError, RecursionError):
            raise FurnaceError("invalid_asset") from None
        return _keys(parsed, {"route", "operation", "input", "timeout_ms"},
                     {"parameters", "tools", "tool_choice", "stream", "request_timeout_ms", "continuation", "continuations",
                      "observe_commentary", "tool_image_research"})

    def _request(self, snapshot, attempt, body, routes, *, caption_images=False):
        route = _keys(body.get("route"), {"channel_id", "model_id"})
        try:
            operation = Operation(body.get("operation"))
        except (TypeError, ValueError):
            raise FurnaceError("invalid_request") from None
        key = _id(route["channel_id"], _ROUTE_ID), _id(route["model_id"], _ROUTE_ID), operation
        if (version := routes._routes.get(key)) is None:
            raise FurnaceError("route_unavailable")
        if (operation == Operation.OCR) != (snapshot.binding.kind == "ocr"):
            raise FurnaceError("authority_revoked")
        stream = body.get("stream", False)
        interactive = snapshot.binding.kind == "interactive" and operation is Operation.CHAT
        observe_commentary = body.get("observe_commentary", False)
        if (type(stream) is not bool or type(observe_commentary) is not bool
                or observe_commentary and not (interactive and stream)):
            raise FurnaceError("invalid_request")
        timeout = _integer(body.get("timeout_ms"), 1, 7_200_000) / 1000
        setup_timeout = _integer(body.get("request_timeout_ms", 120_000), 1, 600_000) / 1000
        inputs = _keys(body.get("input"), _INPUT_FIELDS[operation])
        inputs, phases = _checked_inputs(
            inputs, attempt, allow_phase=interactive, media_kind="file" if operation == Operation.OCR else "audio",
        )
        parameters = _parameters(
            body.get("parameters", {}), version.channel, operation,
            review_model_id=key[1] if snapshot.review_proof is not None else None,
        )
        if interactive:
            _translate_chat_output_limit(parameters, version.channel, key[1])
        tools = body.get("tools", [])
        if not isinstance(tools, list) or len(tools) > 128 or operation != Operation.CHAT and tools:
            raise FurnaceError("invalid_request")
        if snapshot.review_proof is not None:
            bundled = is_bundled_reviewer(adapter=version.channel.adapter, channel_id=key[0],
                                          provider_id=version.channel.provider_id, model_id=key[1])
            _require_review(inputs, parameters, snapshot.review_proof, stream, tools, body, bundled=bundled)
            _bound_review_output(parameters, version.channel, key[1])
        metadata = {"furnace_private": True}
        if operation == Operation.OCR:
            raw = inputs.pop("ocr_request")
            asset = attempt.inputs[inputs["media"]["asset_id"]]
            if (not isinstance(raw, dict) or "input_path" in raw or asset.header.mime_type != "application/octet-stream"
                    or raw.get("model_id") != key[1] or raw.get("source_sha256") != asset.header.sha256
                    or stream or parameters):
                raise FurnaceError("invalid_request")
            try:
                spec = OcrExecuteRequest.model_validate({**raw, "input_path": str(asset.path)})
            except ValidationError:
                raise FurnaceError("invalid_request") from None
            # OCR owns image decoding. An opaque transfer preserves the full
            # original format envelope without trusting names or MIME guesses.
            inputs["media"]["media_type"] = "image"
            fence = hashlib.sha256(_encode([snapshot.id, attempt.id])).hexdigest()
            attempt.ocr_binding = spec.request_id, fence
            metadata["furnace_ocr"] = {
                "request": spec.model_dump(mode="json", exclude={"input_path"}), "fence": fence,
            }
        if interactive and tools:
            metadata["furnace_interactive_native_tools"] = True
        if phases:
            metadata["furnace_interactive_phases"] = phases
        if observe_commentary:
            metadata["furnace_observe_commentary"] = True
        continuation, stale = self._continuation_input(snapshot, version, key, inputs, body)
        if continuation:
            metadata["furnace_continuations"] = continuation
        try:
            req = LLMRequest.model_validate({"route": route, "operation": operation, "input": inputs,
                "parameters": parameters, "tools": tools, "tool_choice": body.get("tool_choice", {}),
                "stream": stream, "metadata": metadata})
            research_asset = None
            if "tool_image_research" in body:
                research = _keys(body["tool_image_research"], {"asset_id", "prompt"}, {"ocr_transcription"})
                prompt = research["prompt"]
                if (not snapshot.tool_image_research or operation is not Operation.CHAT or type(prompt) is not str
                        or not 0 < len(prompt.encode("utf-8")) <= MAX_TOOL_IMAGE_PROMPT_BYTES
                        or ("ocr_transcription" in research and research["ocr_transcription"] is not True)):
                    raise FurnaceError("invalid_request")
                research_asset = _id(research["asset_id"])
                source = attempt.inputs.get(research_asset)
                if (source is None or not source.complete or source.header.media_type != "image"
                        or source.header.mime_type not in TOOL_IMAGE_MEDIA_TYPES
                        or not 0 < source.header.size <= MAX_TOOL_IMAGE_BYTES
                        or sum(part.type == "image" and part.media.asset_id == research_asset
                               for message in req.input.messages or () if message.role == "user"
                               for part in message.content) != 1):
                    raise FurnaceError("invalid_asset")
                if caption_images and (snapshot.vision.routes is None or snapshot.vision.meter_route() is None):
                    raise FurnaceError("tool_image_unavailable")
            images = tuple(part for message in req.input.messages or () for part in message.content
                           if part.type == "image" and (research_asset is None or part.media.asset_id == research_asset)
                           ) if caption_images and (interactive or research_asset is not None) else ()
            if len(images) > _MAX_ASSETS:
                # Repeated references must not multiply caption-text expansion
                # independently of the per-attempt media transfer limit.
                raise FurnaceError("invalid_request")
            # A tool grant covers the one verified follow-up image, not other
            # assets a task may have supplied. Direct routing is the user's
            # choice, not a second test of the model's advertised capabilities.
            direct_tool_image = research_asset is not None and sum(
                part.type == "image" for message in req.input.messages or () for part in message.content
            ) == 1
            if not caption_images and (interactive or direct_tool_image):
                req = admitted_chat_images(req)
            preview = _replace_images(req, lambda _: "[Image reading]",
                select=lambda part: research_asset is None or part.media.asset_id == research_asset) if images else req
            self.runtime.manager.bound_channel(routes, preview)
        except ProviderError:
            raise FurnaceError("tool_image_unavailable" if "tool_image_research" in body else "invalid_request") from None
        except ValidationError:
            raise FurnaceError("invalid_request") from None
        if stale:
            try:
                self.runtime.manager.require_registered_authority(version)
            except ProviderError:
                raise FurnaceError("invalid_continuation") from None
            raise _StaleContinuations(stale)
        return req, timeout, setup_timeout, key, version, images

    def _continuation_input(self, snapshot, version, key, inputs, body):
        values = body.get("continuations", [])
        if body.get("continuation") is not None:
            raise FurnaceError("invalid_continuation")
        if not isinstance(values, list) or len(values) > 128:
            raise FurnaceError("invalid_continuation")
        if not values:
            return {}, []
        result = {}
        sources = {}
        for message in inputs.get("messages", ()):
            source = message.get("context_source_information_id")
            if message["role"] == "assistant" and isinstance(source, str):
                sources[source] = message if source not in sources else None
        seen, tokens, stale, expired = set(), [], [], False
        with self._condition:
            for index, value in enumerate(values):
                _keys(value, {"context_source_information_id", "token"})
                source, token = _id(value["context_source_information_id"]), _id(value["token"], _HEX_ID)
                message = sources.get(source)
                if message is None or source in seen:
                    raise FurnaceError("invalid_continuation")
                seen.add(source)
                record = self._continuations.get(token)
                if record is None:
                    expired = True
                    continue
                if (record.route != key or record.scope != snapshot.binding.continuation_scope
                        or record.authority_generation != version.authority_generation):
                    raise FurnaceError("invalid_continuation")
                text = "".join(part.get("text", "") for part in message["content"])
                calls = {_call_digest(call) for call in message.get("tool_calls", ())}
                if (not text and not calls or text and _text_digest(text) not in record.text_digests
                        or not calls <= record.call_digests):
                    raise FurnaceError("invalid_continuation")
                if record.version_id != version.version_id:
                    stale.append(index)
                else:
                    result[source] = record.material
                    tokens.append(token)
            if expired:
                raise FurnaceError("continuation_expired")
            if stale:
                # Index only the proved stale entries, after all sources were
                # checked. The requester may still own valid tokens in this batch.
                return {}, stale
            for token in tokens:
                self._continuations.move_to_end(token)
        return result, []

    def _continuation_meter(self, scope, route, token, material):
        if type(material) is not dict:
            return {}
        if isinstance(reasoning := material.get("deepseek_reasoning"), str) and reasoning:
            # Count the member and its comma, not a second pair of braces.
            return {token: len(_encode({"reasoning_content": reasoning})) - 1}
        items = material.get("responses_reasoning")
        if type(items) is not list:
            return {}
        sizes = {}
        for item in items:
            if type(item) is not dict or type(source := item.get("id")) is not str:
                return {}
            # Responses replays each reasoning ID once, even across handles.
            # Only a conversation-scoped equality tag leaves the owner.
            tag = hashlib.blake2s(_encode([scope, route, source]), key=self._continuation_meter_salt,
                                   digest_size=16).hexdigest()
            if tag not in sizes:
                sizes[tag] = len(_encode(item)) + 1  # Includes its array separator.
        return sizes

    def _asset(self, snapshot, attempt_id, body):
        _keys(body, {"snapshot_id", "attempt_id", "direction", "asset_id", "offset"}, {"header", "data_b64"})
        asset_id = _id(body["asset_id"])
        offset = _integer(body["offset"], 0, _ASSET_BUDGET)
        upload = body["direction"] == "upload"
        if not upload and (body["direction"] != "download" or body.keys() & {"header", "data_b64"}):
            raise FurnaceError("invalid_asset")
        attempt = self._find_attempt(snapshot, attempt_id, create=upload)
        try:
            with attempt.lock:
                if upload:
                    if not self._alive(snapshot, attempt) or attempt.digest is not None:
                        raise FurnaceError("authority_revoked")
                    asset, end = self._upload(attempt, asset_id, offset, body)
                    return {"asset_id": asset_id, "offset": offset, "next_offset": end, "eof": end == asset.header.size}
                with self._condition:
                    self._require_delivery(snapshot)
                asset = attempt.outputs.get(asset_id)
                if asset is None or not attempt.terminal or attempt.acknowledged:
                    raise FurnaceError("receipt_unavailable")
                expected = attempt.offsets.get(asset_id, 0)
                if offset > expected or offset % CHUNK_BYTES:
                    raise FurnaceError("invalid_asset")
                chunk = asset.read(offset)
                end = offset + len(chunk)
                encoded = base64.b64encode(chunk).decode("ascii")
                with self._condition:
                    self._require_delivery(snapshot)
                    attempt.offsets[asset_id] = max(expected, end)
                    return {"asset_id": asset_id, "offset": offset, "data_b64": encoded,
                            "next_offset": end, "eof": end == asset.header.size}
        except (OSError, AssetTransferError):
            raise FurnaceError("invalid_asset") from None

    def _upload(self, attempt, asset_id, offset, body):
        encoded = body.get("data_b64")
        if not isinstance(encoded, str) or len(encoded) > ((CHUNK_BYTES + 2) // 3) * 4:
            raise AssetTransferError()
        try:
            chunk = base64.b64decode(encoded, validate=True)
        except ValueError:
            raise AssetTransferError() from None
        asset = attempt.inputs.get(asset_id)
        header = AssetHeader.parse(asset_id, body["header"]) if "header" in body else None
        if asset is None:
            request_blob = _REQUEST_ASSET.fullmatch(asset_id) is not None
            source_count = sum(not _REQUEST_ASSET.fullmatch(key) for key in attempt.inputs)
            if (offset != 0 or header is None or (not request_blob and source_count >= _MAX_ASSETS)
                    or request_blob and (any(_REQUEST_ASSET.fullmatch(key) for key in attempt.inputs)
                        or header.media_type != "file" or header.mime_type != "application/json"
                        or header.size > MAX_REQUEST_BYTES)):
                raise AssetTransferError()
            self._reserve(header.size)
            try:
                asset = empty_upload(self._root(), header)
            except BaseException:
                self._release_bytes(header.size)
                raise
            attempt.inputs[asset_id] = asset
        elif header is not None and header != asset.header:
            raise AssetTransferError()
        try:
            asset.append(offset, chunk)
        except BaseException:
            if asset.written == asset.header.size and not asset.complete:
                self._drop(attempt.inputs.pop(asset_id))
            raise
        return asset, offset + len(chunk)

    def _read(self, snapshot, attempt_id, body):
        _keys(body, {"snapshot_id", "attempt_id", "cursor", "wait_ms"})
        preview_room = _MAX_DESIGN_PREVIEW_EVENTS if snapshot.binding.kind == "interactive" else 0
        cursor = _integer(body["cursor"], 0, _MAX_EVENTS + preview_room + 1)
        wait = _integer(body["wait_ms"], 0, 500) / 1000
        attempt = self._find_attempt(snapshot, attempt_id)
        if cursor > _MAX_EVENTS + 1 and not attempt.design_preview_allowed:
            raise FurnaceError("invalid_request")
        with self._condition:
            self._condition.wait_for(lambda: cursor < len(attempt.events) or attempt.terminal
                                     or snapshot.released or self._closed.is_set(), timeout=wait)
            self._require_delivery(snapshot)
        physical_done = self._physical_done(attempt)
        span = attempt.collector.physical_span_ns() if physical_done else None
        observations = attempt.collector.seal().model_dump(mode="json") if physical_done else None
        with self._condition:
            self._require_delivery(snapshot)
            if not attempt.retired and cursor > len(attempt.events):
                raise FurnaceError("invalid_cursor")
            events, size = [], 4096
            for value, encoded_size in attempt.events[cursor:]:
                if size + encoded_size > _READ_BYTES:
                    break
                events.append(value)
                size += encoded_size
            next_cursor = cursor + len(events)
            terminal = attempt.terminal and next_cursor >= len(attempt.events)
            if terminal and not attempt.terminal_delivered:
                attempt.terminal_delivered = True
            if terminal and physical_done:
                attempt.physical_terminal_delivered = True
            receipt = attempt.terminal_receipt if terminal else None
            vision_request_ids = self._caption_request_ids(attempt) if observations is not None else ()
            tool_image = None
            if observations is not None and observations["complete"] and attempt.tool_image_identity is not None:
                request_id = attempt.tool_image_wire_id or attempt.collector.confirmed_image_request_id()
                if request_id is not None:
                    sha256, media_type = attempt.tool_image_identity
                    tool_image = {"asset_id": attempt.tool_image_asset_id, "sha256": sha256,
                                  "media_type": media_type, "request_id": request_id}
            return {"events": events, "next_cursor": next_cursor, "terminal": terminal, "physical_done": physical_done,
                    **({"terminal_receipt": receipt} if receipt is not None else {}),
                    **({"acknowledged": True} if attempt.acknowledged else {}),
                    **({"retired": True} if attempt.retired else {}),
                    **({"physical_span_ns": list(span)} if span is not None else {}),
                    **({"vision_request_ids": list(vision_request_ids)} if vision_request_ids else {}),
                    **({"tool_image_observation": tool_image} if tool_image is not None else {}),
                    **({"model_requests": observations} if observations is not None else {})}

    def _physical_done(self, attempt: _Attempt) -> bool:
        with self._condition:
            if attempt.submitting or attempt.unknown or attempt.task_id is None and not attempt.terminal:
                return False
            tasks = self._owned_tasks(attempt)
        if any(self.runtime.task_active(task_id) for task_id in tasks):
            return False
        return (attempt.ocr_binding is None or self.runtime.ocr_owner is not None
                and self.runtime.ocr_owner.reaped(*attempt.ocr_binding))

    @staticmethod
    def _owned_tasks(attempt: _Attempt) -> tuple[str, ...]:
        return (*attempt.caption_tasks, *([attempt.task_id] if attempt.task_id is not None else []))

    @staticmethod
    def _caption_request_ids(attempt: _Attempt) -> tuple[str, ...]:
        if attempt.caption_request_ids is None:
            # Without a main submission, only the caption phase could have
            # emitted facts. Freeze them before clearing task ownership on ACK.
            attempt.caption_request_ids = (attempt.collector.request_ids()
                if attempt.caption_tasks and attempt.task_id is None else ())
        return attempt.caption_request_ids

    def _cancel_tasks(self, attempt: _Attempt) -> None:
        with self._condition:
            tasks = self._owned_tasks(attempt)
        for task_id in tasks:
            self.runtime.cancel(task_id)

    def _cancel(self, attempt: _Attempt, code: str, *, approval: bool = False) -> bool:
        with self._condition:
            if attempt.terminal:
                return attempt.cancel_requested
            if approval and code == "TASK-CANCELLED" and attempt.deadline is not None and monotonic() >= attempt.deadline:
                code = "furnace.deadline"
            caption = attempt.caption_call
            if code == "furnace.deadline" and (attempt.may_dispatch or
                    caption is not None and caption.may_dispatch and
                    (caption.terminal is None or caption.terminal[1] in _CAPTION_UNSETTLED_ERRORS)):
                code = "furnace.result_unknown"
            attempt.cancel_requested = True
            if caption is not None and caption.handle is not None:
                # The task id is known; stop the plan but retain its physical
                # ownership until the original Core worker is reaped.
                self._finish_submission(attempt)
        self._cancel_tasks(attempt)
        self._failure(attempt, code)
        return True

    def _ack(self, snapshot, attempt, receipt):
        _keys(receipt, {"sequence", "sha256", "assets"})
        with attempt.lock, self._condition:
            self._require_delivery(snapshot)
            if (not attempt.terminal_delivered or attempt.terminal_receipt != receipt or attempt.outcome_unknown
                    or any(attempt.offsets.get(asset_id) != asset.header.size
                                           for asset_id, asset in attempt.outputs.items())):
                raise FurnaceError("receipt_not_delivered")
            attempt.acknowledged = True
            self._condition.notify_all()
        return {"acknowledged": True}

    def _receive(self, snapshot, attempt, event: LLMEvent):
        with self._condition:
            if attempt.terminal or attempt.cancel_requested:
                return
            if event.event_type in _TERMINAL:
                attempt.provider_terminal = True
                attempt.transfer_pending = True
                try:
                    self._copies.submit(self._terminal, snapshot, attempt, event)
                except RuntimeError:
                    attempt.transfer_pending = False
                    self._failure(attempt, "furnace.result_unknown")
                return
            try:
                if event.event_type is EventType.TASK_STARTED:
                    if attempt.started_delivered:
                        return
                    attempt.started_delivered = True
                if event.event_type == EventType.STREAM_DELTA and event.data.keys() == {"design_preview"}:
                    if (attempt.design_preview_allowed and snapshot.binding.kind == "interactive"
                            and not attempt.provider_terminal and not snapshot.released
                            and (preview := validate_design_preview(event.data["design_preview"])) is not None):
                        self._append(attempt, _event_wire(event, {"design_preview": preview}), design_preview=True)
                    return
                completed_item = event.event_type == EventType.STREAM_DELTA and "completed_item" in event.data
                if completed_item and snapshot.binding.kind != "interactive":
                    return
                wire = _event_wire(event, {"completed_item": event.data["completed_item"]}
                                   if completed_item else _live_data(event))
                if event.event_type == EventType.STREAM_DELTA:
                    size = _frame_size(wire)
                    regular_events = len(attempt.events) - attempt.design_preview_events
                    if completed_item:
                        size += 128  # Leave room for the private receipt sequence.
                        # An observation beyond the bounded live transport uses the ordinary terminal path.
                        if (size > _READ_BYTES - 8192 or regular_events >= _MAX_EVENTS * 3 // 4
                                or attempt.event_bytes + size > _MAX_EVENT_BYTES - _READ_BYTES):
                            return
                    else:
                        if attempt.delta_bytes + size > _MAX_LIVE_DELTA_BYTES or regular_events >= _MAX_EVENTS // 2:
                            return
                        attempt.delta_bytes += size
                self._append(attempt, wire)
            except FurnaceError:
                self._failure(attempt, "furnace.receipt_capacity")
                attempt.cancel_requested = True

    def _append(self, attempt, event, *, final=False, design_preview=False):
        event["sequence"] = len(attempt.events) + 1
        size = _frame_size(event) + 1
        if design_preview:
            # Preview is disposable, with a separate allowance from ordinary
            # progress, commentary, and the original terminal receipt.
            if (size > _READ_BYTES - 8192 or attempt.design_preview_events >= _MAX_DESIGN_PREVIEW_EVENTS
                    or attempt.design_preview_bytes + size > _MAX_DESIGN_PREVIEW_BYTES):
                return
            attempt.design_preview_events += 1
            attempt.design_preview_bytes += size
        else:
            if (size > _READ_BYTES - 8192 or not final and
                    (len(attempt.events) - attempt.design_preview_events >= _MAX_EVENTS
                     or attempt.event_bytes + size > _MAX_EVENT_BYTES)):
                raise FurnaceError("receipt_capacity")
            attempt.event_bytes += size
        attempt.events.append((event, size))
        if final:
            attempt.terminal = True
            assets = [*event.get("assets", []), *([event["data_ref"]] if "data_ref" in event else [])]
            attempt.terminal_receipt = {"sequence": event["sequence"],
                "sha256": hashlib.sha256(_encode([attempt.snapshot_id, attempt.id, event])).hexdigest(),
                "assets": [{key: item[key] for key in ("asset_id", "size", "sha256")} for item in assets]}
        self._condition.notify_all()

    def _failure(self, attempt, code):
        with self._condition:
            if attempt.terminal:
                return
            attempt.outcome_unknown = code == "furnace.result_unknown"
            self._append(attempt, {"type": "task.failed", "attempt": 1, "data": {}, "usage": None, "timing": None,
                "error": {"code": code, "module": "FURNACE", "message": "The owner did not deliver a model result.",
                          "retryable": False, "details": {}}}, final=True)

    def _terminal(self, snapshot, attempt, event):
        staged = []
        try:
            if event.event_type == EventType.TASK_FAILED:
                with self._condition:
                    if not attempt.terminal and not attempt.cancel_requested:
                        code = event.error.code if event.error is not None else None
                        if (code == "furnace.result_unknown" or attempt.may_dispatch and code in {"QUEUE-003", "REMOTE-005"}
                                or attempt.ocr_binding is not None and event.error is not None
                                and event.error.details.get("worker_dispatch_state") == "unknown"):
                            self._failure(attempt, "furnace.result_unknown")
                        else:
                            self._append(attempt, _event_wire(event, {}), final=True)
                return
            if not self._alive(snapshot, attempt):
                return
            if len(event.artifacts) > _MAX_ASSETS:
                raise AssetTransferError()
            for artifact in event.artifacts:
                staged.append(copy_output(self._root(), self.runtime.artifacts, attempt.version.channel, artifact,
                                          reserve=self._reserve, release=self._release_bytes))
            data, continuation = _terminal_data(event)
            token = (uuid4().hex if continuation and snapshot.review_proof is None
                     and len(_encode(continuation)) <= _MAX_CONTINUATION_BYTES else None)
            if token is not None:
                data["continuation"] = token
                if (snapshot.binding.kind == "interactive" and event.operation is Operation.CHAT
                        and (sizes := self._continuation_meter(
                            snapshot.binding.continuation_scope, attempt.route, token, continuation))):
                    data["continuation_meter"] = sizes
            entry = _event_wire(event, data)
            if staged:
                entry["assets"] = [asset.header.wire() for asset in staged]
            raw = _encode(data)
            if _frame_size(data) > _INLINE_EVENT_BYTES:
                copied_data = self._copy(len(raw), lambda: copy_payload(self._root(), raw))
                staged.append(copied_data)
                entry.pop("data")
                entry["data_ref"] = copied_data.header.wire()
            with attempt.lock, self._condition:
                if attempt.terminal or attempt.cancel_requested or not self._alive(snapshot, attempt):
                    return
                if token is not None:
                    if len(self._continuations) >= _MAX_CONTINUATIONS:
                        self._continuations.popitem(last=False)
                    texts = [data.get("text"), *(i.get("text") for i in data.get("provider_items", ())
                              if i.get("item_type") == "assistant_message")]
                    self._continuations[token] = _Continuation(snapshot.binding.continuation_scope,
                        attempt.version.version_id, attempt.version.authority_generation, attempt.route, continuation,
                        frozenset(_text_digest(value) for value in texts if isinstance(value, str) and value),
                        frozenset(_call_digest(call) for call in data.get("tool_calls", ())))
                self._append(attempt, entry, final=True)
                attempt.outputs.update({asset.header.asset_id: asset for asset in staged})
                staged.clear()
        except (AssetTransferError, FurnaceError, OSError, ValueError, KeyError):
            self._failure(attempt, "furnace.transfer_failed")
        except Exception:
            self._failure(attempt, "furnace.result_unknown")
        finally:
            for asset in staged:
                self._drop(asset)
            with self._condition:
                attempt.transfer_pending = False
                self._condition.notify_all()

    def _reserve(self, size):
        with self._condition:
            if not 0 < size <= _ASSET_BUDGET - self._reserved:
                raise FurnaceError("busy", retryable=True)
            self._reserved += size

    def _release_bytes(self, size):
        with self._condition:
            self._reserved -= size

    def _copy(self, amount, write):
        self._reserve(amount)
        try:
            result = write()
        except BaseException:
            self._release_bytes(amount)
            raise
        self._release_bytes(amount - result.header.size)
        return result

    def _drop(self, asset):
        try:
            asset.path.unlink(missing_ok=True)
        except OSError:
            # An unreleased file still owns its reservation.
            return
        self._release_bytes(asset.header.size)

    def _reconcile(self):
        while True:
            with self._condition:
                closed = self._closed.is_set()
                if not closed or self._active:
                    self._condition.wait(timeout=0.15 if self._active else None)
                snapshots = tuple(self._snapshots.values())
            for snapshot in snapshots:
                with self._condition:
                    attempts = tuple(snapshot.attempts.values())
                for attempt in attempts:
                    if attempt.retired:
                        continue
                    if (self._closed.is_set() or snapshot.released or not self.ready()
                            or snapshot.binding.person_id != self.person()):
                        self._cancel(attempt, "furnace.authority_revoked")
                    elif attempt.deadline is not None and monotonic() >= attempt.deadline and not attempt.terminal:
                        self._cancel(attempt, "furnace.deadline")
                    elif attempt.handle is not None and attempt.handle.done and not attempt.provider_terminal and not attempt.terminal:
                        self._failure(attempt, "furnace.result_unknown")
                    elif not attempt.terminal:
                        with self._condition:
                            caption = attempt.caption_call
                            lost = caption is not None and caption.handle is not None and (
                                caption.handle.done and caption.terminal is None)
                        if lost:
                            self._cancel(attempt, "furnace.result_unknown")
                    if attempt.cancel_requested and not self._physical_done(attempt):
                        self._cancel_tasks(attempt)
                    # Explicit scope release discards undeliverable copies; it
                    # never fabricates the requester acceptance asserted by ACK.
                    disposable = attempt.acknowledged or snapshot.released or self._closed.is_set()
                    if self._physical_done(attempt) and not attempt.transfer_pending and disposable:
                        self._retire(attempt)
                with self._condition:
                    if snapshot.released and all(a.retired for a in snapshot.attempts.values()):
                        self._snapshots.pop(snapshot.id, None)
            if self._closed.is_set() and self._active == 0:
                if self._cache_lease is not None:
                    self._cache_lease.__exit__(None, None, None)
                return

    def _retire(self, attempt):
        with attempt.lock:
            for copies in (attempt.inputs, attempt.outputs):
                for asset in copies.values():
                    self._drop(asset)
                copies.clear()
            for owned in attempt.temporary_outputs:
                owned.release()
            attempt.temporary_outputs.clear()
            with self._condition:
                attempt.events.clear()
                attempt.event_bytes = 0
                attempt.design_preview_events = 0
                attempt.design_preview_bytes = 0
                attempt.retired = True
                attempt.handle = None
                self._caption_request_ids(attempt)
                attempt.task_id = None
                attempt.caption_tasks.clear()
                attempt.version = None
                self._active -= 1

    def close(self):
        self._closed.set()
        with self._condition:
            for snapshot in self._snapshots.values():
                self._forget_cli_png_locked(snapshot.cli_attempt)
            self._condition.notify_all()
        self._copies.shutdown(wait=False, cancel_futures=False)
        self._cli_pool.shutdown(wait=False, cancel_futures=False)
        self._maintenance.join(timeout=1.0)


def _raise_invalid():
    raise FurnaceError("invalid_request")


def _bind_receipt(snapshot_id: str, meter: _MeterRoute | None) -> dict:
    reply = {"snapshot_id": snapshot_id}
    if meter is not None:
        reply["vision_meter_route"] = dict(zip(("provider", "channel_ref", "model_ref"), meter, strict=True))
    return reply


def _replace_images(request: LLMRequest, text_for: Callable[[ContentPart], str], *, select=lambda _: True) -> LLMRequest:
    messages = [message.model_copy(update={"content": [
        ContentPart(type="text", text=text_for(part)) if part.type == "image" and select(part) else part for part in message.content
    ]}) for message in request.input.messages or ()]
    return request.model_copy(update={"input": request.input.model_copy(update={"messages": messages})})


def _text_digest(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _call_digest(value: dict) -> str:
    return hashlib.sha256(_encode([value["call_id"], value["name"], value["arguments"]])).hexdigest()


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            _raise_invalid()
        result[key] = value
    return result


def _protocol(channel):
    url = channel.base_url.rstrip("/").lower()
    if channel.adapter == channel.provider_id == "openai" and is_official_openai_url(url):
        return "responses_stateless" if channel.options.get("api_variant") == "responses" else "chat"
    if channel.adapter == channel.provider_id == "deepseek" and url in {"https://api.deepseek.com", "https://api.deepseek.com/v1"}:
        return "deepseek_reasoning"
    return "other"


def _official_deepseek_chat(channel):
    return (channel.adapter == channel.provider_id == "deepseek" and channel.channel_role == "chat"
            and channel.auth_kind == "bearer"
            and channel.base_url.rstrip("/") in {"https://api.deepseek.com", "https://api.deepseek.com/v1"}
            and not any(name.strip().casefold() in {"host", ":authority", "authorization"} for name in channel.headers))


def _official_volcengine_coding_chat(channel, model_id):
    return (channel.adapter == channel.provider_id == "volcengine" and channel.channel_role == "chat"
            and channel.auth_kind == "bearer"
            and channel.base_url.rstrip("/") == VOLCENGINE_CODING_OPENAI_BASE_URL
            and (channel.options.get("api_variant") or "openai_chat_completions") == "openai_chat_completions"
            and not any(name.strip().casefold() in {"host", ":authority", "authorization"} for name in channel.headers)
            and any(model.model_id == model_id and model.provider_model == "ark-code-latest" for model in channel.models))


def _verified_context(channel, model):
    if (channel.adapter == "llama_cpp" and channel.provider_id == channel.channel_id == "yichen_local"
            and channel.base_url == "local://llama.cpp"):
        size = channel.options.get("context_size", 2048)
        if type(size) is str and size.isascii() and size.isdecimal() and len(size) <= 5:
            size = int(size)
        if type(size) is int and 512 <= size <= 32768:
            return {"window_tokens": size, "max_output_tokens": size, "source": "local_llama_runtime"}
    if proof := official_openai_context(channel, model):
        return proof
    if (_official_deepseek_chat(channel) and model.provider_model in _OFFICIAL_DEEPSEEK_CONTEXT_NAMES
            and Operation.CHAT in model.operations):
        # Published limits (not a per-account probe). The 2026-09-10 change
        # log confirms that the legacy deepseek-v4-flash name maps to Flash.
        # https://api-docs.deepseek.com/api/list-models/
        return {"window_tokens": 1_048_576, "max_output_tokens": 393_216, "source": "official_deepseek_model_spec"}
    return None


def _checked_inputs(inputs, attempt, *, allow_phase, media_kind="audio"):
    def media(marker, kind=None):
        _keys(marker, {"asset_id", "media_type", "sources"})
        asset = attempt.inputs.get(_id(marker["asset_id"]))
        if (_REQUEST_ASSET.fullmatch(marker["asset_id"]) or marker["sources"] != [] or asset is None or not asset.complete
                or asset.header.media_type != marker["media_type"] or kind not in (None, asset.header.media_type)):
            raise FurnaceError("invalid_asset")
        return {"asset_id": asset.header.asset_id, "media_type": asset.header.media_type,
                "filename": asset.header.filename, "sources": [{"kind": "local_path", "value": str(asset.path),
                                                                 "mime_type": asset.header.mime_type}]}

    result, phases = dict(inputs), {}
    if "media" in inputs:
        result["media"] = media(inputs["media"], media_kind)
    if "messages" in inputs:
        if not isinstance(inputs["messages"], list) or not 1 <= len(inputs["messages"]) <= 1024:
            _raise_invalid()
        messages = []
        sources, duplicate_sources = set(), set()
        for msg in inputs["messages"]:
            _keys(msg, {"role"}, {"content", "tool_calls", "tool_call_id", "context_source_information_id", "phase"})
            source = msg.get("context_source_information_id")
            if isinstance(source, str):
                if source in sources:
                    duplicate_sources.add(source)
                sources.add(source)
            if "phase" in msg:
                if not allow_phase or msg["role"] != "assistant" or msg["phase"] not in ("commentary", "final_answer"):
                    _raise_invalid()
                phases[_id(source)] = msg["phase"]
            parts = msg.get("content", [])
            if not isinstance(parts, list) or len(parts) > 128:
                _raise_invalid()
            checked = []
            for part in parts:
                _keys(part, {"type"}, {"text", "media"})
                if part["type"] == "text" and isinstance(part.get("text"), str) and part.get("media") is None:
                    checked.append({"type": "text", "text": part["text"]})
                elif part["type"] in ("image", "audio", "video", "file") and part.get("text") is None:
                    checked.append({"type": part["type"], "media": media(part.get("media"), part["type"])})
                else:
                    _raise_invalid()
            calls = msg.get("tool_calls", [])
            if not isinstance(calls, list) or len(calls) > 128:
                _raise_invalid()
            for call in calls:
                _keys(call, {"call_id", "name", "arguments"}, {"metadata", "provider_item_id"})
                if call.get("metadata") not in (None, {}) or call.get("provider_item_id") is not None:
                    _raise_invalid()
            messages.append({**{key: value for key, value in msg.items() if key != "phase"}, "content": checked})
        if phases.keys() & duplicate_sources:
            _raise_invalid()
        result["messages"] = messages
    return result, phases


def _parameters(raw, channel, operation, *, review_model_id=None):
    if operation == Operation.OCR:
        return _keys(raw, set())
    _keys(raw, set(), {"temperature", "top_p", "max_tokens", "stop", "dimensions", "response_format", "voice",
                       "audio_format", "size", "quality", "duration_seconds", "artifact_policy", "provider_options"})
    values = dict(raw)
    options = values.get("provider_options", {})
    allowed = {
        Operation.CHAT: {"thinking", "reasoning_effort", "parallel_tool_calls", "web_search_options"},
        Operation.IMAGE_UNDERSTANDING: {"thinking"}, Operation.EMBEDDING: {"encoding_format"},
        Operation.RERANK: {"top_n", "return_documents"},
        Operation.IMAGE_GENERATION: {"n", "style", "background", "output_format"},
        Operation.VIDEO_GENERATION: {"fps", "resolution", "with_audio"},
        Operation.SPEECH_TO_TEXT: {"language", "enable_itn"},
        Operation.TEXT_TO_SPEECH: {"speed", "sample_rate", "language", "format", "volume", "pitch"},
    }[operation]
    _keys(options, set(), allowed)
    options = dict(options)
    search = options.get("web_search_options")
    if "web_search_options" in options:
        if native_search_kind(channel) is None:
            raise FurnaceError("authority_revoked")
        _keys(search, set(), {"search_context_size"})
        if search.get("search_context_size", "medium") not in ("low", "medium", "high"):
            _raise_invalid()
    for name, value in options.items():
        if name not in {"thinking", "web_search_options"} and (value is not None
                and (type(value) not in (str, int, float, bool) or isinstance(value, str) and len(value) > 1000)):
            _raise_invalid()
    thinking = options.get("thinking")
    if thinking is not None and type(thinking) is not bool:
        _keys(thinking, {"type"})
        if thinking["type"] not in ("enabled", "disabled"):
            _raise_invalid()
    if thinking is not None:
        enabled = thinking if type(thinking) is bool else thinking["type"] == "enabled"
        if channel.adapter == "deepseek":
            options["thinking"] = {"type": "enabled" if enabled else "disabled"}
        elif (not enabled and operation == Operation.CHAT and review_model_id is not None
                and _official_volcengine_coding_chat(channel, review_model_id)):
            # Preserve the review's explicit setting, even though the dynamic
            # Coding alias need not resolve to a model that honors it.
            options["thinking"] = {"type": "disabled"}
        elif channel.adapter in {"ollama", "llama_cpp"}:
            options.pop("thinking", None)
            options["think"] = enabled
        else:
            options.pop("thinking", None)
    # Output locators are resolved once by the owner transfer cache, never by
    # the requester and never by an adapter's legacy automatic download path.
    values["artifact_policy"] = "reference"
    values["provider_options"] = options
    return values


def _translate_chat_output_limit(parameters, channel, model_id):
    requested = parameters.get("max_tokens")
    if (type(requested) is not int or requested <= 0 or channel.adapter not in {"openai", "volcengine"}
            or channel.options.get("api_variant") == "responses"):
        return
    defaults = next(model.default_parameters for model in channel.models if model.model_id == model_id)
    if "max_completion_tokens" not in defaults:
        return
    # Translate the Workbench's bounded request using the frozen route. Callers
    # still cannot submit arbitrary provider options through the private API.
    configured = defaults["max_completion_tokens"]
    cap = min(requested, configured) if type(configured) is int and configured > 0 else requested
    parameters["provider_options"]["max_completion_tokens"] = cap
    if "max_tokens" in defaults:
        parameters["max_tokens"] = cap
    else:
        parameters.pop("max_tokens")


def _bound_review_output(parameters, channel, model_id):
    defaults = next(model.default_parameters for model in channel.models if model.model_id == model_id)
    limits = [defaults.get(key) for key in ("max_tokens", "max_completion_tokens", "max_output_tokens")]
    if channel.adapter == "ollama" and isinstance(defaults.get("options"), dict):
        limits.append(defaults["options"].get("num_predict"))
    cap = min([_REVIEW_OUTPUT_LIMIT] + [limit for limit in limits if type(limit) is int and limit > 0])
    if (channel.adapter in {"openai", "volcengine"} and channel.options.get("api_variant") != "responses"
            and "max_completion_tokens" in defaults):
        parameters["provider_options"]["max_completion_tokens"] = cap
    else:
        parameters["max_tokens"] = cap


def _require_review(inputs, parameters, proof, stream, tools, body, *, bundled):
    messages = inputs.get("messages", ())
    formats = ("json_object", {"type": "json_object"}) if bundled else (None,)
    input_sha256 = proof.get("review_input_sha256")
    instructions = ((INTENT_REVIEW_MODEL_INSTRUCTIONS,) if input_sha256 is not None
                    else (REVIEW_MODEL_INSTRUCTIONS, COMPACT_REVIEW_MODEL_INSTRUCTIONS))
    if (stream or tools or body.get("tool_choice", {}) not in ({}, {"mode": "auto"}, {"mode": "none"})
            or body.get("continuation") or body.get("continuations") or len(messages) != 2
            or [msg["role"] for msg in messages] != ["system", "user"]
            or any(len(msg["content"]) != 1 or msg["content"][0]["type"] != "text" for msg in messages)
            or any(msg.get("tool_calls") or msg.get("tool_call_id") for msg in messages)
            or messages[0]["content"][0]["text"] not in instructions
            or parameters.keys() - {"artifact_policy", "provider_options", "response_format", "temperature"}
            or parameters.get("response_format") not in formats
            or parameters["provider_options"].keys() - {"think", "thinking"}
            or parameters["provider_options"].get("think") not in (None, False)
            or parameters["provider_options"].get("thinking") not in (None, {"type": "disabled"})):
        raise FurnaceError("authority_revoked")
    preview = messages[1]["content"][0]["text"]
    try:
        encoded = preview.encode("utf-8")
        if len(encoded) > MAX_REVIEW_INPUT_BYTES:
            _raise_invalid()
        if input_sha256 is not None and hashlib.sha256(encoded).hexdigest() != input_sha256:
            raise FurnaceError("authority_revoked")
        parsed = json.loads(preview, object_pairs_hook=_unique)
        identity_fields = {"approval_id", "action_sha256", "permission_revision"}
        evidence_fields = {"user_intent", "model_explanation"} if input_sha256 is not None else set()
        _keys(parsed, identity_fields | evidence_fields | {"tool", "preview", "owner_authorization"})
        if any(parsed[key] != proof[key] for key in identity_fields) or not isinstance(parsed["preview"], dict):
            _raise_invalid()
        if not isinstance(parsed["tool"], str) or not 1 <= len(parsed["tool"]) <= 256:
            _raise_invalid()
        if parsed["owner_authorization"] not in ("within_owner_ceiling", "covered"):
            _raise_invalid()
        if input_sha256 is not None and (not valid_review_user_intent(parsed["user_intent"])
                or (parsed["model_explanation"] is not None and review_public_text(parsed["model_explanation"]) != parsed["model_explanation"])):
            _raise_invalid()
    except (ValueError, RecursionError):
        raise FurnaceError("authority_revoked") from None


def _event_wire(event: LLMEvent, data: dict) -> dict:
    usage = event.usage.model_dump(mode="json") if event.usage is not None else None
    if usage is not None:
        # Provider usage may contain vendor-specific fields; only the numeric
        # counters exercised by the normalized metering contract cross here.
        counts = lambda row: {k: v for k, v in row.items() if isinstance(k, str) and len(k) <= 64
                              and type(v) is int and 0 <= v < (1 << 63)}
        provider_usage = usage["provider_usage"]
        usage["provider_usage"] = counts(provider_usage)
        for key in ("input_tokens_details", "output_tokens_details", "prompt_tokens_details", "completion_tokens_details"):
            if isinstance(provider_usage.get(key), dict):
                usage["provider_usage"][key] = counts(provider_usage[key])
    return {"type": event.event_type.value, "attempt": event.attempt, "data": data, "usage": usage,
            "timing": event.timing.model_dump(mode="json"),
            "error": event.error.model_dump(mode="json") if event.error is not None else None}


def _live_data(event):
    keys = {EventType.STREAM_ITEM_ADDED: {"index", "item_type", "channel"},
            EventType.STREAM_DELTA: {"text", "items"}, EventType.STREAM_RESET: {"reason"},
            EventType.TASK_PROGRESS: {"status", "stage", "progress", "percent"}}
    return {key: value for key, value in event.data.items() if key in keys.get(event.event_type, ())}


def _terminal_data(event):
    data = event.data
    if event.operation in {Operation.CHAT, Operation.IMAGE_UNDERSTANDING}:
        out = {k: data[k] for k in ("text", "finish_reason", "status", "provider_items", "provider_timings",
                                   "native_web_search", "web_sources") if k in data}
        calls = data.get("tool_calls", ())
        if calls:
            out["tool_calls"] = [{k: call[k] for k in ("call_id", "name", "arguments", "provider_item_id") if k in call}
                                 for call in calls]
        if "provider_items" not in out and isinstance(out.get("text"), str) and out["text"]:
            out["provider_items"] = [{"index": 0, "item_type": "assistant_message", "text": out["text"]}]
        meta = data.get("provider_metadata", {})
        if isinstance(meta, dict) and isinstance(meta.get("web_sources"), list):
            out["provider_metadata"] = {"web_sources": meta["web_sources"]}
        return out, data.get("_furnace_continuation")
    fields = {Operation.EMBEDDING: ("embeddings",), Operation.RERANK: ("results",),
              Operation.IMAGE_GENERATION: ("created",), Operation.VIDEO_GENERATION: ("status",),
              Operation.SPEECH_TO_TEXT: ("text", "language"), Operation.TEXT_TO_SPEECH: ("voice", "sample_rate"),
              Operation.OCR: ("ocr",)}
    return {key: data[key] for key in fields[event.operation] if key in data}, None
