"""Private model transport for the current Workbench kernel; no provider wire.

Selection, tool authority and budget stay in Workbench. The authenticated
desktop route pins the original Furnace worker and stamps the native identity.
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import stat
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from uuid import uuid4

from core.llm_core.contracts import LLMParameters, ToolChoice, ToolDefinition
from core.llm_core.ocr.registry import (
    DEFAULT_MAX_OUTPUT_BYTES, OcrExecutionResult, OcrWorkerDispatchState, WorkbenchOcrError, builtin_ocr_channel_id,
)
from core.shared.provider_observation import ModelRequestCollection
from core.shared.official_cli_wire import (
    CLI_BRIDGE_SECONDS, CLI_IDS, CLI_IMAGE_ASSET_ID, CLI_IMAGE_PNG_BYTES, CLI_IMAGE_PNG_HEADER,
    CLI_IMAGE_PROMPT_BYTES, CLI_IMAGE_SCOPE, CLI_PROMPT_BYTES, CLI_RESULT_BYTES, cli_text_valid,
)
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from ..assets import AssetResolutionError
from ..contracts import (
    AssetKind, INTERNAL_NATIVE_TOOL_STATE_KEY, INTERNAL_NATIVE_WEB_SEARCH_KEY,
    MAX_OUTPUT_ARTIFACTS, MAX_TOTAL_OUTPUT_ARTIFACT_BYTES, Operation,
)
from ..providers import ProviderAbortResult, ProviderExecutionError
from ..sidecar_protocol import SidecarHostGatewayError
from ..voice_provider import VOICE_OUTPUT_MAX_BYTES
from .agent_runtime.provider_items import InteractiveWireOptions


HOST_ROUTE = "workbench-native-furnace"
CHECK_OPERATION = "host.workbench.furnace.check"
PRIVATE_REQUEST_PREFIX = "private-furnace-"
REVIEW_DEADLINE_CODE = "furnace.deadline"
_CHUNK = 256 * 1024
_FRAME_PAYLOAD = 1024 * 1024 - 8192
_REQUEST_LIMIT = 16 * 1024 * 1024
_RESULT_BLOB_LIMIT = 48 * 1024 * 1024
_MAX_CONTINUATION_BYTES = 96 << 10  # The owner bounds each retained continuation.
_MAX_DELIVERY_BINDINGS = 256
_ID = re.compile(r"[A-Za-z0-9_.:-]{1,128}\Z")
_HEX = re.compile(r"[a-f0-9]{32}\Z")
_UNKNOWN = {"sidecar.host_request_timed_out", "sidecar.host_gateway_closed", "sidecar.host_response_invalid",
            "furnace.outcome_unknown", "furnace.result_unknown", "llm.provider_result_unknown", "furnace.continuation_stale"}
_RECEIPT_UNAVAILABLE = {"furnace.attempt_not_found", "furnace.receipt_unavailable", "furnace.snapshot_unavailable"}
_TRANSIENT = _UNKNOWN | _RECEIPT_UNAVAILABLE | {"furnace.busy", "furnace.unavailable"}
_OBSOLETE_DELIVERY = {"furnace.generation_changed", "furnace.snapshot_obsolete"}
_SAFE_PROVIDER_CODES = {"llm.request_invalid", "llm.request_cancelled", "llm.channel_invalid", "llm.operation_unsupported",
                        "llm.provider_request_failed", "llm.provider_unreachable", "llm.provider_generation_timeout",
                        "llm.provider_response_too_large", "llm.provider_response_failed", "llm.provider_response_incomplete",
                        "llm.provider_response_cancelled", "llm.local.runtime_missing"}


class FurnaceTransportError(RuntimeError):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


@dataclass(frozen=True, slots=True)
class FurnaceCliResult:
    state: str
    code: str | None = None
    text: str | None = field(default=None, repr=False)
    png: bytes | None = field(default=None, repr=False)


def _encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")


def _unique_mapping(rows):
    result = {}
    for key, value in rows:
        if key in result:
            raise ValueError("duplicate JSON field")
        result[key] = value
    return result


def _decode(data):
    return json.loads(data, object_pairs_hook=_unique_mapping,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError("invalid JSON number")))


@dataclass(frozen=True, slots=True)
class FurnaceSnapshot:
    snapshot_id: str
    generation: int
    kind: str
    scope_id: str
    parent_id: str | None = None
    # Only for validating wire evidence, never a caller-selectable model.
    vision_meter_route: tuple[str, str, str] | None = None
    tool_image_research: bool = False

    @property
    def scope(self):
        return {"kind": self.kind, "id": self.scope_id,
                **({"parent_id": self.parent_id} if self.parent_id is not None else {})}


@dataclass(frozen=True, slots=True)
class _UnreceivedSnapshot:
    scope: bytes
    body: bytes
    generation: int


class _Asset(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)
    asset_id: str = Field(pattern=_ID)
    size: int = Field(gt=0, le=512 * 1024 * 1024)
    sha256: str = Field(pattern=r"^[a-f0-9]{64}$")
    mime_type: str = Field(pattern=r"^[a-z0-9][a-z0-9!#$&^_.+-]{0,79}/[a-z0-9][a-z0-9!#$&^_.+-]{0,79}$")
    media_type: str = Field(pattern=r"^(image|audio|video|file)$")
    filename: str | None = Field(default=None, max_length=256)

    def display_name(self):
        name = self.filename
        if (not name or name != name.strip() or any(character in "/\\" or ord(character) < 32 for character in name)
                or len(name.encode("utf-8")) > 256):
            return "provider-" + self.media_type
        return name


class FurnaceTransport:
    """One client and one ephemeral checkpoint directory per Workbench worker."""

    def __init__(self, gateway):
        self._gateway = gateway
        self._lock = threading.Lock()
        self._invocations = {}
        self._release_changed = threading.Condition()
        # A foreground Bind or an admitted borrower owns each unscheduled entry.
        # The same slot transfers to the cleanup actor if the receipt is lost.
        self._deliveries: dict[FurnaceSnapshot | _UnreceivedSnapshot, tuple[float, float] | None] = {}
        self._delivery_generation = 0
        self._release_clock = time.monotonic
        self._release_worker: threading.Thread | None = None
        self._releases_closed = False

    def _call(self, action, scope, **body):
        try:
            return self._gateway.request(parent_request_id=HOST_ROUTE, operation="host.furnace." + action,
                                         payload={"version": 1, "scope": scope, **body}, timeout_seconds=2.25)
        except SidecarHostGatewayError as error:
            raise FurnaceTransportError(error.code) from None

    def catalog(self):
        scope = {"kind": "catalog", "id": "model-catalog"}
        result = self._call("catalog", scope)
        channels = result.get("channels")
        generation = result.get("furnace_generation")
        revision = result.get("catalog_generation")
        grants = result.get("channel_grants")
        if (not isinstance(channels, list) or len(channels) > 256 or type(generation) is not int or generation < 1
                or type(revision) is not int or revision < 1 or not isinstance(grants, dict)
                or not set(result) <= {"catalog_generation", "channel_grants", "channels", "next_cursor", "furnace_generation"}):
            raise FurnaceTransportError("furnace.invalid_catalog")
        while (cursor := result.get("next_cursor")) is not None:
            if type(cursor) is not int or cursor != len(channels) or not 0 < cursor < 256:
                raise FurnaceTransportError("furnace.invalid_catalog")
            page = self._call("catalog", scope, catalog_generation=revision, cursor=cursor, furnace_generation=generation)
            new = page.get("channels")
            if (page.get("catalog_generation") != revision
                    or page.get("furnace_generation") != generation
                    or page.get("channel_grants") != grants
                    or not isinstance(new, list) or not 0 < len(new) <= 256 - cursor):
                raise FurnaceTransportError("furnace.invalid_catalog")
            channels.extend(new)
            result["next_cursor"] = page.get("next_cursor")
        result.pop("next_cursor", None)
        with self._release_changed:
            if generation < self._delivery_generation:
                raise FurnaceTransportError("furnace.generation_changed")
            if generation > self._delivery_generation:
                # The authenticated Catalog now belongs to a replacement
                # worker. Retiring its predecessor's delivery does not prove
                # the outcome of any model that previously used it.
                self._delivery_generation = generation
                self._deliveries = {key: state for key, state in self._deliveries.items() if key.generation >= generation}
                self._release_changed.notify_all()
        return result

    def ocr_catalog(self):
        return self._call("catalog", {"kind": "catalog", "id": "ocr-catalog"})

    def cli_options(self) -> tuple[dict[str, str], int]:
        result = self._call("cli_options", {"kind": "interactive_cli", "id": "cli-options"})
        if type(result) is not dict or result.keys() != {"options", "furnace_generation"}:
            raise FurnaceTransportError("furnace.invalid_catalog")
        options, generation = result["options"], result["furnace_generation"]
        if (type(options) is not dict or not options.keys() <= CLI_IDS
                or any(not cli_text_valid(label, 128) or not label.isprintable() for label in options.values())
                or type(generation) is not int or generation < 1):
            raise FurnaceTransportError("furnace.invalid_catalog")
        return options, generation

    def bind_cli(self, *, cli_id, scope_id, parent_id, furnace_generation):
        if cli_id not in CLI_IDS or type(furnace_generation) is not int or furnace_generation < 1:
            raise FurnaceTransportError("furnace.request_invalid")
        return self._bind_scope({"kind": "interactive_cli", "id": scope_id, "parent_id": parent_id},
                                {"cli_id": cli_id, "furnace_generation": furnace_generation}, furnace_generation)

    def bind_cli_image(self, *, scope_id, parent_id, furnace_generation):
        if type(furnace_generation) is not int or furnace_generation < 1:
            raise FurnaceTransportError("furnace.request_invalid")
        return self._bind_scope({"kind": CLI_IMAGE_SCOPE, "id": scope_id, "parent_id": parent_id},
                                {"cli_id": "codex", "furnace_generation": furnace_generation}, furnace_generation)

    def run_cli_image(self, snapshot, attempt_id, prompt, *, current) -> FurnaceCliResult:
        return self._run_cli(snapshot, attempt_id, prompt, current=current, drawing=True)

    def run_cli(self, snapshot, attempt_id, prompt, *, current) -> FurnaceCliResult:
        return self._run_cli(snapshot, attempt_id, prompt, current=current, drawing=False)

    def _run_cli(self, snapshot, attempt_id, prompt, *, current, drawing):
        if (snapshot.kind != (CLI_IMAGE_SCOPE if drawing else "interactive_cli") or not _ID.fullmatch(attempt_id)
                or not cli_text_valid(prompt, CLI_IMAGE_PROMPT_BYTES if drawing else CLI_PROMPT_BYTES)):
            return FurnaceCliResult("failed", "external_cli_invalid_prompt")
        invocation = _CliInvocation(snapshot, current)
        key = (snapshot.snapshot_id, attempt_id)
        with self._lock:
            if key in self._invocations:
                return FurnaceCliResult("unknown")
            self._invocations[key] = invocation

        def call(action, **body):
            return self._call(action, snapshot.scope, snapshot_id=snapshot.snapshot_id, attempt_id=attempt_id, **body)

        submitted = terminal = cancel_sent = False

        def cancel():
            nonlocal cancel_sent
            if not cancel_sent:
                cancel_sent = True
                try:
                    call("cancel")
                except FurnaceTransportError:
                    pass

        try:
            if invocation.check_current() is not True:
                return (FurnaceCliResult("failed", "external_cli_not_started") if drawing
                        else FurnaceCliResult("cancelled"))
            submitted = True
            try:
                accept = call("submit", prompt=prompt)
            except FurnaceTransportError as error:
                if error.code in {"furnace.busy", "furnace.unavailable", "furnace.authority_revoked",
                                  "furnace.request_invalid"}:
                    terminal = True
                    return FurnaceCliResult("failed", "external_cli_not_started")
                if error.code not in _UNKNOWN:
                    return FurnaceCliResult("unknown")
            else:
                if accept != {"attempt_id": attempt_id, "state": "accepted"}:
                    return FurnaceCliResult("unknown")
            deadline = time.monotonic() + CLI_BRIDGE_SECONDS + 2
            read_failed_at = None
            while time.monotonic() < deadline:
                if not cancel_sent and invocation.check_current() is not True:
                    cancel()
                    deadline = min(deadline, time.monotonic() + 5)
                try:
                    reply = call("read", wait_ms=350)
                except FurnaceTransportError as error:
                    now = time.monotonic()
                    if error.code not in _TRANSIENT or (read_failed_at is not None and now - read_failed_at > 4):
                        return FurnaceCliResult("unknown")
                    read_failed_at = now if read_failed_at is None else read_failed_at
                    time.sleep(.08)
                    continue
                read_failed_at = None
                if type(reply) is not dict or reply.get("attempt_id") != attempt_id:
                    return FurnaceCliResult("unknown")
                state, keys = reply.get("state"), reply.keys() - {"attempt_id", "state"}
                if state == "running" and not keys:
                    continue
                if state == "failed" and keys == {"code"} and type(reply["code"]) is str and re.fullmatch(
                        r"external_cli_[a-z_]{1,45}", reply["code"]):
                    terminal = True
                    return FurnaceCliResult("failed", reply["code"])
                if state in ("cancelled", "unknown") and not keys:
                    terminal = True
                    return FurnaceCliResult(state)
                if state == "completed" and drawing and keys == {"image"}:
                    terminal = True
                    if cancel_sent or invocation.check_current() is not True:
                        return FurnaceCliResult("cancelled")
                    try:
                        png = _read_cli_png(call, reply["image"], invocation.check_current)
                    except (FurnaceTransportError, ValueError):
                        return FurnaceCliResult("unknown")
                    return FurnaceCliResult("cancelled") if png is None else FurnaceCliResult("completed", png=png)
                if not drawing and state == "completed" and keys == {"text"} and cli_text_valid(reply["text"], CLI_RESULT_BYTES):
                    terminal = True
                    if not cancel_sent and invocation.check_current() is True:
                        return FurnaceCliResult("completed", text=reply["text"])
                    return FurnaceCliResult("cancelled")
                return FurnaceCliResult("unknown")
            return FurnaceCliResult("unknown")
        finally:
            if submitted and not terminal:
                cancel()
            with self._lock:
                self._invocations.pop(key, None)

    def recognize_ocr(self, *, spec, source, cancellation, owner_revision=None):
        try:
            if owner_revision is None:
                catalog = self.ocr_catalog()
                owner_revision = (catalog["catalog_generation"], catalog["furnace_generation"])
            snapshot = self.bind(
                kind="ocr", scope_id="ocr-" + uuid4().hex,
                catalog_generation=owner_revision[0], furnace_generation=owner_revision[1],
                routes=[(builtin_ocr_channel_id(spec.model_id), spec.model_id, "ocr")],
            )
        except (FurnaceTransportError, KeyError, ValueError, TypeError):
            raise WorkbenchOcrError("llm.workbench.ocr.model_owner_unavailable") from None
        attempt = self.invocation(
            snapshot, request=None, channel=None, assets=None,
            timeout=spec.timeout_ms / 1000, request_timeout=30,
            cancelled=cancellation, authority=lambda: True,
        )
        key = (snapshot.snapshot_id, attempt.attempt_id)
        with self._lock:
            self._invocations[key] = attempt
        try:
            return attempt.recognize_ocr(spec, source)
        finally:
            with self._lock:
                self._invocations.pop(key, None)
            self.release(snapshot)

    def bind(self, *, kind, scope_id, parent_id=None, catalog_generation, furnace_generation, routes, review_proof=None,
             review_deadline_ns=None, tool_image_research=False):
        scope = {"kind": kind, "id": scope_id, **({"parent_id": parent_id} if parent_id else {})}
        exact = sorted({(channel, model, str(operation)) for channel, model, operation in routes})
        if not exact or type(furnace_generation) is not int or furnace_generation < 1:
            raise FurnaceTransportError("furnace.request_invalid")
        review = {}
        if kind == "approval":
            if review_proof is None or type(review_deadline_ns) is not int or not 0 < review_deadline_ns < (1 << 63):
                raise FurnaceTransportError("furnace.request_invalid")
            review = {"review_proof": review_proof, "review_deadline_ns": review_deadline_ns}
        elif review_proof is not None or review_deadline_ns is not None:
            raise FurnaceTransportError("furnace.request_invalid")
        if type(tool_image_research) is not bool or tool_image_research and kind != "task":
            raise FurnaceTransportError("furnace.request_invalid")
        body = dict(catalog_generation=catalog_generation, furnace_generation=furnace_generation, routes=[
            {"channel_id": channel, "model_id": model, "operation": operation} for channel, model, operation in exact
        ], **review, **({"tool_image_research": True} if tool_image_research else {}))
        return self._bind_scope(scope, body, furnace_generation)

    def _bind_scope(self, scope, body, furnace_generation):
        pending = _UnreceivedSnapshot(_encoded(scope), _encoded(body), furnace_generation)
        with self._release_changed:
            if self._releases_closed:
                raise FurnaceTransportError("furnace.unavailable")
            if furnace_generation < self._delivery_generation:
                raise FurnaceTransportError("furnace.generation_changed")
            if (len(self._deliveries) >= _MAX_DELIVERY_BINDINGS or any(
                    key.generation == furnace_generation and key.scope == (pending.scope if isinstance(key, _UnreceivedSnapshot) else scope)
                    for key in self._deliveries)):
                raise FurnaceTransportError("furnace.busy")
            self._deliveries[pending] = None

        ambiguous = False
        try:
            try:
                snapshot = self._bind_original(pending)
            except FurnaceTransportError as error:
                if error.code not in _UNKNOWN:
                    raise
                # The foreground still gets only one bounded attempt to read
                # the same admission. A later refusal proves nothing about
                # the first one while this generation remains live.
                ambiguous = True
                snapshot = self._bind_original(pending)
        except BaseException as error:
            with self._release_changed:
                if pending in self._deliveries:
                    if isinstance(error, FurnaceTransportError) and (not ambiguous or error.code in _OBSOLETE_DELIVERY):
                        self._deliveries.pop(pending)
                    else:
                        self._defer_release_locked(pending)
            raise

        with self._release_changed:
            if pending not in self._deliveries:
                raise FurnaceTransportError("furnace.unavailable" if self._releases_closed else "furnace.generation_changed")
            self._deliveries.pop(pending)
            self._deliveries[snapshot] = None
        return snapshot

    def _bind_original(self, pending: _UnreceivedSnapshot):
        scope = _decode(pending.scope)
        body = _decode(pending.body)
        result = self._call("bind", scope, **body)
        if not isinstance(result, dict):
            raise FurnaceTransportError("furnace.outcome_unknown")
        handle, generation = result.get("snapshot_id"), result.get("furnace_generation")
        if not isinstance(handle, str) or _ID.fullmatch(handle) is None or type(generation) is not int or generation != pending.generation:
            raise FurnaceTransportError("furnace.outcome_unknown")
        if scope["kind"] in ("interactive_cli", CLI_IMAGE_SCOPE) and result.keys() != {"snapshot_id", "furnace_generation"}:
            raise FurnaceTransportError("furnace.outcome_unknown")
        vision_route = None
        tool_image_research = body.get("tool_image_research") is True
        if "vision_meter_route" in result:
            row = result["vision_meter_route"]
            fields = ("provider", "channel_ref", "model_ref")
            if ((scope["kind"] != "interactive" and not tool_image_research) or type(row) is not dict or row.keys() != set(fields)
                    or not all(isinstance(row[k], str) and re.fullmatch(r"[\x21-\x7e]{1,128}", row[k]) for k in fields)):
                raise FurnaceTransportError("furnace.outcome_unknown")
            vision_route = tuple(row[k] for k in fields)
        return FurnaceSnapshot(handle, generation, scope["kind"], scope["id"], scope.get("parent_id"), vision_route,
                               tool_image_research)

    def release(self, snapshot):
        if snapshot is None:
            return True
        with self._release_changed:
            if self._releases_closed:
                return False
            if snapshot.generation < self._delivery_generation:
                return True
            if self._deliveries.get(snapshot) is not None:
                return False  # The cleanup actor already owns the exact release.
        result = self._release_original(snapshot)
        with self._release_changed:
            if result is True:
                self._deliveries.pop(snapshot, None)
                return True
            if snapshot in self._deliveries:
                self._defer_release_locked(snapshot)
        return False

    def _defer_release_locked(self, snapshot):
        if self._deliveries[snapshot] is None:
            self._deliveries[snapshot] = (self._release_clock() + 0.1, 0.1)
        if self._release_worker is None:
            self._release_worker = threading.Thread(target=self._retry_releases, daemon=True,
                                                    name="workbench-furnace-release")
            self._release_worker.start()
        self._release_changed.notify()

    def _release_original(self, snapshot):
        try:
            if isinstance(snapshot, _UnreceivedSnapshot):
                body = _decode(snapshot.body)
                del body["furnace_generation"]
                reply = self._call("release", _decode(snapshot.scope), furnace_generation=snapshot.generation, abandoned_bind=body)
                if (isinstance(reply, dict) and reply.keys() == {"released", "snapshot_id"} and reply["released"] is True
                        and (reply["snapshot_id"] is None or isinstance(reply["snapshot_id"], str) and _ID.fullmatch(reply["snapshot_id"]))):
                    return True
                return None
            reply = self._call("release", snapshot.scope, snapshot_id=snapshot.snapshot_id)
            return True if isinstance(reply, dict) and reply.keys() == {"released"} and reply["released"] is True else None
        except FurnaceTransportError as error:
            if error.code in _OBSOLETE_DELIVERY:
                return True  # Only native requester delivery authority is obsolete.
            return None
        except OSError:
            return None

    def _retry_releases(self):
        while True:
            with self._release_changed:
                pending = ((snapshot, state) for snapshot, state in self._deliveries.items() if state is not None)
                next_request = None if self._releases_closed else min(pending, key=lambda item: item[1][0], default=None)
                if next_request is None:
                    self._release_worker = None
                    return
                snapshot, (due, delay) = next_request
                remaining = due - self._release_clock()
                if remaining > 0:
                    self._release_changed.wait(remaining)
                    continue
            result = self._release_original(snapshot)
            with self._release_changed:
                if snapshot not in self._deliveries:
                    continue  # Retired concurrently by shutdown or a newer Catalog.
                if result is True:
                    self._deliveries.pop(snapshot)
                else:
                    delay = min(5, delay * 2)
                    self._deliveries[snapshot] = self._release_clock() + delay, delay

    def close_delivery(self):
        with self._release_changed:
            self._releases_closed = True
            self._deliveries.clear()
            self._release_changed.notify()

    def checkpoint(self, payload):
        if type(payload) is not dict or set(payload) != {"version", "binding", "snapshot_id", "attempt_id"} or payload["version"] != 1:
            return {"allowed": False}
        binding = payload["binding"]
        if not isinstance(binding, dict) or not isinstance(payload["snapshot_id"], str) or not isinstance(payload["attempt_id"], str):
            return {"allowed": False}
        with self._lock:
            invocation = self._invocations.get((payload["snapshot_id"], payload["attempt_id"]))
        if (invocation is None or binding.get("furnace_generation") != invocation.snapshot.generation
                or binding.get("scope") != invocation.snapshot.scope):
            return {"allowed": False}
        decision = invocation.check_current()
        if decision is None:
            return {"allowed": False, "unavailable": True}
        return {"allowed": decision}

    def invocation(self, snapshot, **options):
        return _FurnaceInvocation(self, snapshot, **options)


@dataclass(frozen=True, slots=True)
class _CliInvocation:
    snapshot: FurnaceSnapshot
    current: object = field(repr=False)

    def check_current(self) -> bool | None:
        try:
            return self.current() is True
        except Exception:
            return None


def _read_cli_png(call, metadata, current):
    if (type(metadata) is not dict or metadata.keys() != {"asset_id", "size", "sha256"}
            or metadata["asset_id"] != CLI_IMAGE_ASSET_ID or type(metadata["size"]) is not int
            or not 33 <= metadata["size"] <= CLI_IMAGE_PNG_BYTES or type(metadata["sha256"]) is not str
            or not re.fullmatch(r"[a-f0-9]{64}", metadata["sha256"])):
        raise ValueError("invalid Furnace drawing metadata")
    size = metadata["size"]
    data = bytearray()
    for offset in range(0, size, _CHUNK):
        if current() is not True:
            return None
        body = {"asset_id": CLI_IMAGE_ASSET_ID, "direction": "download", "offset": offset}
        try:
            reply = call("asset", **body)
        except FurnaceTransportError as error:
            if error.code not in _UNKNOWN or current() is not True:
                raise
            reply = call("asset", **body)  # Same read-only chunk; never a second Submit.
        length = min(size - offset, _CHUNK)
        end = offset + length
        if (type(reply) is not dict or reply.keys() != {"asset_id", "offset", "next_offset", "eof", "data_b64"}
                or reply["asset_id"] != CLI_IMAGE_ASSET_ID or type(reply["offset"]) is not int or reply["offset"] != offset
                or type(reply["next_offset"]) is not int or reply["next_offset"] != end or reply["eof"] is not (end == size)
                or type(reply["data_b64"]) is not str or len(reply["data_b64"]) != ((length + 2) // 3) * 4):
            raise ValueError("invalid Furnace drawing chunk")
        chunk = base64.b64decode(reply["data_b64"], validate=True)
        if len(chunk) != length:
            raise ValueError("Furnace drawing size differs")
        data.extend(chunk)
    if not data.startswith(CLI_IMAGE_PNG_HEADER) or hashlib.sha256(data).hexdigest() != metadata["sha256"]:
        raise ValueError("Furnace drawing digest differs")
    return bytes(data) if current() is True else None


@dataclass(slots=True)
class _FurnaceInvocation:
    transport: FurnaceTransport
    snapshot: FurnaceSnapshot
    request: object
    channel: object
    assets: object
    timeout: float
    request_timeout: float
    cancelled: threading.Event
    authority: object
    observer: object = None
    collector: object = None
    on_physical_start: object = None
    attempt_id: str = field(default_factory=lambda: "attempt-" + uuid4().hex)
    physical_done: bool = False
    physical_started: bool = False
    submitted: bool = False
    effect: str = "not_started"
    _sent_managed_chat_image: bool = False
    _expected_tool_image: tuple[str, str, str] | None = None
    _cancel_sent: threading.Event = field(default_factory=threading.Event)
    _checkpoint_failure: ProviderExecutionError | None = None
    _event_cursor: int = 0
    _terminal_event: dict | None = None
    _terminal_receipt: dict | None = None
    _transfer_until: float | None = None
    receipt_deadline: float | None = None
    delivery_obsolete: bool = False

    def _request(self, action, **body):
        return self.transport._call(action, self.snapshot.scope, snapshot_id=self.snapshot.snapshot_id,
                                    attempt_id=self.attempt_id, **body)

    def recognize_ocr(self, spec, source: bytes) -> dict:
        self._transfer_until = time.monotonic() + max(30, self.timeout)
        try:
            asset = _Asset(
                asset_id="ocr-image-" + uuid4().hex, size=len(source), sha256=spec.source_sha256,
                media_type="file", mime_type="application/octet-stream",
            )
            self._upload(asset, (source[offset:offset + _CHUNK] for offset in range(0, len(source), _CHUNK)))
        except (FurnaceTransportError, ValueError, TypeError):
            raise WorkbenchOcrError("llm.workbench.ocr.cancelled" if self.cancelled.is_set()
                                    else "llm.workbench.ocr.input_transfer_failed") from None
        if self.cancelled.is_set():
            raise WorkbenchOcrError("llm.workbench.ocr.cancelled")
        until = time.monotonic() + self.timeout
        try:
            accepted = self._request(
                "submit", route={"channel_id": builtin_ocr_channel_id(spec.model_id), "model_id": spec.model_id},
                operation="ocr", timeout_ms=spec.timeout_ms,
                input={"media": {"asset_id": asset.asset_id, "media_type": "file", "sources": []},
                       "ocr_request": spec.model_dump(mode="json", exclude={"input_path"})},
            )
            if accepted != {"attempt_id": self.attempt_id, "state": "accepted"}:
                raise FurnaceTransportError("furnace.outcome_unknown")
        except FurnaceTransportError as error:
            if error.code not in _UNKNOWN:
                raise WorkbenchOcrError("llm.workbench.ocr.model_owner_unavailable") from None
            # The original receipt may exist. Never submit this request again.
        try:
            status, terminal = self._read_terminal(until)
            if not self._accept_receipt(status, terminal):
                raise FurnaceTransportError("furnace.outcome_unknown")
            if terminal["type"] == "task.failed":
                error = terminal.get("error") or {}
                code = error.get("code")
                if code in _UNKNOWN:
                    raise FurnaceTransportError("furnace.outcome_unknown")
                detail = error.get("details", {}).get("worker_dispatch_state")
                dispatch = (OcrWorkerDispatchState(detail) if detail is not None
                            else OcrWorkerDispatchState.STARTED if self.physical_started
                            else OcrWorkerDispatchState.NOT_STARTED)
                self._ack()
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.cancelled" if self.cancelled.is_set() else
                    code if isinstance(code, str) and code.startswith("llm.workbench.ocr.") else
                    "llm.workbench.ocr.operation_failed",
                    worker_dispatch_state=dispatch,
                )
            data = terminal.get("data")
            if "data_ref" in terminal:
                reference = _Asset.model_validate(terminal["data_ref"])
                if (reference.media_type != "file" or reference.mime_type != "application/json"
                        or reference.size > DEFAULT_MAX_OUTPUT_BYTES + 1024):
                    raise ValueError("invalid OCR receipt data reference")
                self._transfer_until = time.monotonic() + 15
                data = _decode(b"".join(self._download(reference)))
            if not isinstance(data, dict) or data.keys() != {"ocr"} or terminal.get("assets"):
                raise ValueError("invalid OCR result shape")
            result = OcrExecutionResult.model_validate(data["ocr"])
            if (
                result.execution_kind != "local_ocr" or result.request_id != spec.request_id
                or result.source_sha256 != spec.source_sha256 or result.model_id != spec.model_id
                or result.engine_version != spec.expected_engine_version or result.model_revision != spec.expected_model_revision
                or result.model_digest_sha256 != spec.model_digest_sha256
                or result.dependency_digest_sha256 != spec.dependency_digest_sha256
            ):
                raise ValueError("OCR result does not belong to its original request")
            self._ack()
            if self.cancelled.is_set():
                raise WorkbenchOcrError("llm.workbench.ocr.cancelled",
                                        worker_dispatch_state=OcrWorkerDispatchState.STARTED)
            return result.model_dump(mode="json")
        except (FurnaceTransportError, KeyError, ValueError, TypeError):
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown", worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            ) from None

    def check_current(self) -> bool | None:
        """None means the recheck did not establish a verdict, not revocation."""
        try:
            if self.cancelled.is_set() or not self.authority():
                return False
            check = getattr(self.observer, "furnace_check", None)
            if check is not None:
                check()
            return not self.cancelled.is_set()
        except ProviderExecutionError as error:
            self._checkpoint_failure = error
        except Exception:
            pass
        return None

    def abort(self):
        self.cancelled.set()
        self._cancel()
        return ProviderAbortResult(provider_interrupted=False, resources_released=self.physical_done,
                                   diagnostic="llm.provider_cancel_requested")

    def _cancel(self):
        if self._cancel_sent.is_set():
            return
        self._cancel_sent.set()
        try:
            self._request("cancel")
        except FurnaceTransportError:
            pass

    def close(self):
        # The original transport stays with this attempt. No process-wide
        # cancellation or shared provider close is legal here.
        pass

    def _upload(self, asset, chunks):
        digest = hashlib.sha256()
        offset = 0
        for chunk in chunks:
            if self.cancelled.is_set() or time.monotonic() >= self._transfer_until:
                raise FurnaceTransportError("furnace.cancelled")
            if not chunk or len(chunk) > _CHUNK or offset + len(chunk) > asset.size:
                raise ValueError("invalid Furnace asset chunk")
            body = {"asset_id": asset.asset_id, "direction": "upload", "offset": offset,
                    "data_b64": base64.b64encode(chunk).decode("ascii")}
            if offset == 0:
                body["header"] = asset.model_dump(exclude={"asset_id"}, exclude_none=True)
            digest.update(chunk)
            try:
                result = self._request("asset", **body)
            except FurnaceTransportError as error:
                if error.code not in _UNKNOWN:
                    raise
                # An exact asset chunk is idempotent, never an invocation.
                result = self._request("asset", **body)
            end = offset + len(chunk)
            if result.get("asset_id") != asset.asset_id or result.get("next_offset") != end:
                raise ValueError("asset upload acknowledgement mismatch")
            offset = end
        if offset != asset.size or digest.hexdigest() != asset.sha256:
            raise ValueError("asset changed during Furnace upload")

    def _upload_file(self, file):
        asset = _Asset(asset_id=file.asset_id, size=file.size_bytes, sha256=file.sha256, mime_type=file.mime_type,
                       media_type=file.kind.value, filename=(file.display_name if len(file.display_name) <= 180
                           and ":" not in file.display_name else None))
        cursor = file.path
        root = self.assets.input_root
        if not cursor.is_relative_to(root):
            raise ValueError("input copy left the Workbench cache")
        first = cursor.lstat()
        while cursor.is_relative_to(root):
            info = cursor.lstat()
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400):
                raise ValueError("input copy is redirected")
            cursor = cursor.parent
        with file.path.open("rb") as source:
            opened = os.fstat(source.fileno())
            if (not stat.S_ISREG(opened.st_mode) or opened.st_size != asset.size
                    or (opened.st_dev, opened.st_ino) != (first.st_dev, first.st_ino)):
                raise ValueError("input copy changed before transfer")
            self._upload(asset, iter(lambda: source.read(_CHUNK), b""))

    def _download(self, asset):
        offset, digest = 0, hashlib.sha256()
        while offset < asset.size:
            if self.cancelled.is_set() or time.monotonic() >= self._transfer_until:
                raise FurnaceTransportError("furnace.cancelled")
            try:
                result = self._request("asset", asset_id=asset.asset_id, direction="download", offset=offset)
            except FurnaceTransportError as error:
                if error.code not in _TRANSIENT:
                    raise
                result = self._request("asset", asset_id=asset.asset_id, direction="download", offset=offset)
            if result.get("asset_id") != asset.asset_id or result.get("offset") != offset:
                raise ValueError("Furnace asset belongs to a different receipt")
            encoded = result.get("data_b64")
            if not isinstance(encoded, str) or len(encoded) > (_CHUNK + 2) // 3 * 4:
                raise ValueError("invalid Furnace asset chunk")
            chunk = base64.b64decode(encoded, validate=True)
            offset += len(chunk)
            if (not chunk or len(chunk) > _CHUNK or offset > asset.size or result.get("next_offset") != offset
                    or result.get("eof") is not (offset == asset.size)):
                raise ValueError("Furnace asset size or byte order mismatch")
            digest.update(chunk)
            yield chunk
        if digest.hexdigest() != asset.sha256:
            raise ValueError("Furnace asset digest mismatch")

    def _event(self, event):
        kind = event.get("type")
        if kind == "task.started":
            self.physical_started = True
            if self.on_physical_start is not None:
                self.on_physical_start()
            return
        preview = getattr(self.observer, "design_preview", None)
        if callable(preview) and self.snapshot.kind == "interactive" and self.request.operation is Operation.CHAT:
            if kind in {"stream.reset", "task.completed", "task.failed"} or self.cancelled.is_set():
                preview(None)
            elif kind == "stream.delta" and self.physical_started:
                data = event.get("data")
                if isinstance(data, dict) and "design_preview" in data:
                    from core.design_preview import validate_design_preview

                    preview(validate_design_preview(data["design_preview"]))
        interactive = getattr(self.observer, "interactive", None)
        if interactive is None or not interactive.expose_items or self.cancelled.is_set():
            return
        if kind == "stream.item_added":
            self._observe("interactive_item_added", event.get("data") or {})
        elif kind == "stream.delta":
            data = event.get("data") or {}
            if "completed_item" in data:
                self._observe("interactive_item_completed", data["completed_item"])
                return
            items = data.get("items")
            if isinstance(items, dict):
                self._observe("interactive_items", items)
        elif kind == "stream.reset":
            self._observe("interactive_items", {})

    def _observe(self, kind, payload):
        if self.observer is None:
            return
        try:
            self.observer(kind, payload)
        except Exception:
            # An observer failure after model start cannot undo the effect.
            # Revoke onward output/effects and retain the original receipt.
            self.cancelled.set()

    def _read(self, *, wait_ms=150, observe=True):
        try:
            result = self._request("read", cursor=self._event_cursor, wait_ms=wait_ms)
        except FurnaceTransportError as error:
            if error.code == "furnace.snapshot_unavailable":
                self.delivery_obsolete = True
            raise
        rows = result.get("events")
        cursor = result.get("next_cursor")
        if (not isinstance(rows, list) or type(cursor) is not int or type(result.get("terminal")) is not bool
                or type(result.get("physical_done")) is not bool or cursor < self._event_cursor):
            raise FurnaceTransportError("furnace.outcome_unknown")
        terminal = None
        for row in rows:
            if not isinstance(row, dict) or type(row.get("sequence")) is not int or row["sequence"] != self._event_cursor + 1:
                raise FurnaceTransportError("furnace.outcome_unknown")
            self._event_cursor = row["sequence"]
            if observe:
                self._event(row)
            elif row.get("type") == "task.started":
                self.physical_started = True
            if row.get("type") in ("task.completed", "task.failed"):
                terminal = row
        if cursor != self._event_cursor:
            raise FurnaceTransportError("furnace.outcome_unknown")
        return result, terminal

    def _read_terminal(self, until):
        cancel_until = None
        errors_until = None
        while True:
            now = time.monotonic()
            if cancel_until is None and (now >= until or self.cancelled.is_set()):
                self._cancel()
                cancel_until = time.monotonic() + 1.75
            if (cancel_until is not None and now >= cancel_until) or (errors_until is not None and now >= errors_until):
                raise FurnaceTransportError("furnace.outcome_unknown")
            try:
                status, latest = self._read()
            except FurnaceTransportError as error:
                if self.delivery_obsolete or error.code not in _TRANSIENT:
                    raise FurnaceTransportError("furnace.outcome_unknown") from None
                if errors_until is None:
                    errors_until = time.monotonic() + 2.0
                time.sleep(0.04)
                continue
            errors_until = None
            if latest is not None:
                self._terminal_event = latest
            if self._terminal_event is not None and status["terminal"] and status["physical_done"]:
                return status, self._terminal_event
            if not status["events"]:
                time.sleep(0.02)

    def _accept_asset(self, reference):
        asset = _Asset.model_validate(reference)
        kind = AssetKind(asset.media_type)
        artifact = self.assets.materialize_chunks(asset_id=asset.asset_id, kind=kind, mime_type=asset.mime_type,
            display_name=asset.display_name(), chunks=self._download(asset), maximum_bytes=asset.size)
        if artifact["size_bytes"] != asset.size or artifact["sha256"] != asset.sha256:
            self.assets.discard_outputs([artifact])
            raise ValueError("Furnace artifact copy differs from its receipt")
        return artifact

    def _accept_receipt(self, status, terminal):
        receipt = status.get("terminal_receipt")
        if (not isinstance(receipt, dict) or set(receipt) != {"sequence", "sha256", "assets"}
                or receipt["sequence"] != terminal.get("sequence")
                or not isinstance(receipt["sha256"], str) or not re.fullmatch(r"[a-f0-9]{64}", receipt["sha256"])
                or not isinstance(receipt["assets"], list)):
            return False
        else:
            refs = [*(terminal.get("assets") or []), *([terminal["data_ref"]] if terminal.get("data_ref") is not None else [])]
            try:
                facts = sorted((asset["asset_id"], asset["size"], asset["sha256"]) for asset in refs)
                proof = sorted((asset["asset_id"], asset["size"], asset["sha256"]) for asset in receipt["assets"])
                digest = hashlib.sha256(json.dumps([self.snapshot.snapshot_id, self.attempt_id, terminal], sort_keys=True,
                    ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")).hexdigest()
                if facts != proof or digest != receipt["sha256"]:
                    raise ValueError("terminal asset facts differ")
            except (KeyError, TypeError, ValueError):
                return False
            else:
                self._terminal_receipt = receipt
                return True

    def reconcile(self):
        """Read only the original accepted attempt; publish no late output."""
        status, latest = self._read(wait_ms=0, observe=False)
        if latest is not None:
            self._terminal_event = latest
        terminal = self._terminal_event
        self.physical_done |= status["physical_done"]
        if not status["terminal"] or not self.physical_done or terminal is None:
            return None
        error = terminal.get("error") or {}
        if error.get("code") in _UNKNOWN or not self._accept_receipt(status, terminal):
            return None
        self._observed_collection(status)
        effect = ("succeeded" if terminal["type"] == "task.completed" else "failed" if self.physical_started else "not_executed")
        if terminal["type"] == "task.failed" and not self._terminal_receipt["assets"]:
            self._ack()
        return {"effect": effect, "physical_finished": True, "physically_started": self.physical_started,
                "usage": _usage(terminal.get("usage"))}

    def _observed_collection(self, status):
        try:
            observed = ModelRequestCollection.model_validate_json(_encoded(status["model_requests"]))
            parent = self.channel.provider_id, self.request.channel_id, self.request.model_id
            vision = status.get("vision_request_ids", [])
            if (type(vision) is not list or len(vision) > len(observed.requests)
                    or any(type(uid) is not str for uid in vision) or len(set(vision)) != len(vision)
                    or not set(vision) <= {fact.request_id for fact in observed.requests}
                    or vision and (not self._sent_managed_chat_image or self.snapshot.vision_meter_route is None)):
                raise ValueError("unbound vision observations")
            if any((fact.provider, fact.channel_ref, fact.model_ref) != (
                    self.snapshot.vision_meter_route if fact.request_id in vision else parent) for fact in observed.requests):
                raise ValueError("model observations do not belong to this attempt")
            if observed.requests and not self.physical_started:
                self.physical_started = True
                if self.on_physical_start is not None:
                    self.on_physical_start()
            return observed
        except (KeyError, ValueError, TypeError):
            return None

    def _failure_code(self, code):
        # Keep a proved pre-dispatch expiry private to the approval reviewer.
        if code == REVIEW_DEADLINE_CODE and self.snapshot.kind == "approval" and not self.physical_started:
            return code
        return _public_code(code)

    def _settle(self, status, terminal):
        self.physical_done = True
        usage = _usage(terminal.get("usage"))
        error = terminal.get("error") or {}
        code = error.get("code")
        if code in _UNKNOWN or not self._accept_receipt(status, terminal):
            self.effect = "unknown"
        collection = self._observed_collection(status)
        if self.collector is not None:
            try:
                if collection is None:
                    self.collector.mark_partial()
                else:
                    self.collector.accept_collection(collection)
            except ValueError:
                self.collector.mark_partial()
        outcome = ("unknown" if self.effect == "unknown" else "succeeded" if terminal["type"] == "task.completed"
                   else "failed" if self.physical_started else "not_executed")
        self.effect = outcome
        sends = collection.requests if collection is not None else ()
        ancillary = set(status.get("vision_request_ids", ())) if collection is not None else set()
        tool_image_request_id = self._validated_tool_image_request_id(status, collection, ancillary) if outcome == "succeeded" else None
        # A revoked attempt may have only a specialist receipt. Never label
        # that exchange with the main request's outcome or token counts.
        wire = sends[-1] if sends and sends[-1].request_id not in ancillary else None
        for fact in sends:
            self._observe("model_request", {"transport": "furnace", "transport_call_id": fact.request_id,
                "provider_id": fact.provider, "channel_id": fact.channel_ref, "model_id": fact.model_ref,
                "operation": Operation.IMAGE_UNDERSTANDING.value if fact.request_id in ancillary else self.request.operation.value})
            if fact is not wire:
                self._observe("model_response", {"physical_outcome": fact.outcome, "status_code": fact.http_status,
                    "transport_call_id": fact.request_id,
                    "reported_usage": {name: getattr(fact, name) for name in ("input_tokens", "output_tokens", "total_tokens")
                                       if getattr(fact, name) is not None}})

        def response(timings=None):
            span = status.get("physical_span_ns")
            if not (isinstance(span, list) and len(span) == 2 and all(type(value) is int and value >= 0 for value in span)
                    and span[0] <= span[1] <= time.monotonic_ns()):
                span = None
            self._observe("model_response", {"physical_outcome": outcome, "reported_usage": usage,
                "timings": timings or _timings(terminal.get("timing")), "status_code": None if wire is None else wire.http_status,
                "transport_call_id": None if wire is None else wire.request_id, "body_complete": outcome in {"succeeded", "failed"},
                **({"tool_image_request_id": tool_image_request_id} if tool_image_request_id is not None else {}),
                **({"physical_span_ns": span} if span is not None else {})})

        if outcome == "unknown":
            response()
            raise ProviderExecutionError("llm.provider_result_unknown", "The original model outcome is not known.", usage=usage)
        if terminal["type"] == "task.failed":
            response()
            self._ack()
            if self._checkpoint_failure is not None and not self.physical_started:
                raise self._checkpoint_failure
            interactive = getattr(self.observer, "interactive", None)
            details = error.get("details")
            public_code = self._failure_code(code)
            if (outcome == "failed" and not self.cancelled.is_set() and self.snapshot.kind == "interactive"
                    and self.request.operation is Operation.CHAT and error.get("module") == "REMOTE"
                    and code == "llm.provider_context_length_unsupported"):
                public_code = code
            if (outcome == "failed" and not self.cancelled.is_set() and self.snapshot.kind == "interactive"
                    and self.request.operation is Operation.CHAT and type(interactive) is InteractiveWireOptions
                    and not interactive.compact and self.request.input.get(INTERNAL_NATIVE_TOOL_STATE_KEY) is True
                    and code == "REMOTE-006" and error.get("module") == "REMOTE"
                    and isinstance(details, dict) and details.get("tool_arguments_rejected") is True):
                interactive.tool_arguments_rejected = True
                if details.get("tool_arguments_truncated") is True:
                    public_code = "llm.provider_response_incomplete"
            raise ProviderExecutionError(public_code, "The shared model owner reported a failure.",
                                         retryable=error.get("retryable") is True, usage=usage)
        out = []
        self._transfer_until = time.monotonic() + max(30, self.request_timeout)
        try:
            data = terminal.get("data") or {}
            if terminal.get("data_ref") is not None:
                asset = _Asset.model_validate(terminal["data_ref"])
                if asset.media_type != "file" or asset.mime_type != "application/json" or asset.size > _RESULT_BLOB_LIMIT:
                    raise ValueError("Furnace result JSON has an invalid descriptor")
                data = _decode(b"".join(self._download(asset)))
            if not isinstance(data, dict):
                raise ValueError("Furnace result is not a typed object")
            refs = terminal.get("assets") or []
            if (not isinstance(refs, list) or len(refs) > MAX_OUTPUT_ARTIFACTS
                    or sum(_Asset.model_validate(ref).size for ref in refs) > MAX_TOTAL_OUTPUT_ARTIFACT_BYTES):
                raise ValueError("Furnace result has too many or too large artifacts")
            for ref in refs:
                out.append(self._accept_asset(ref))
            response(data.get("provider_timings"))
            decision = self.check_current()
            if decision is not True:
                self.assets.discard_outputs(out)
                self._ack()
                if decision is None:
                    raise self._checkpoint_failure or ProviderExecutionError(
                        "llm.workbench.channels.unavailable", "The original effect authority could not be rechecked.", usage=usage,
                    )
                raise ProviderExecutionError("llm.request_cancelled", "The original effect authority was withdrawn.", usage=usage)
            payload = _result_data(self.request.operation, data, self.observer, self.channel)
            if self.request.operation is Operation.TEXT_TO_SPEECH and self.snapshot.kind == "interactive":
                if (len(out) != 1 or out[0]["mime_type"] not in {"audio/wav", "audio/mpeg"}
                        or out[0]["size_bytes"] > VOICE_OUTPUT_MAX_BYTES):
                    raise ValueError("invalid speech output")
                encoded = base64.b64encode(Path(out[0]["sandbox_path"]).read_bytes()).decode("ascii")
                payload = {"audio_base64": encoded, "mime_type": out[0]["mime_type"]}
                self.assets.discard_outputs(out)
                out.clear()
            self._ack()
            return self.assets.private_output(data=payload, artifacts=out, usage=usage)
        except (ValueError, OSError, AssetResolutionError, FurnaceTransportError):
            self.assets.discard_outputs(out)
            # This is a local acceptance failure, not a new provider request.
            self._cancel()
            raise ProviderExecutionError("llm.provider_response_failed", "The shared result could not be accepted.", usage=usage) from None

    def _validated_tool_image_request_id(self, status, collection, ancillary):
        proof = status.get("tool_image_observation")
        if (self._expected_tool_image is None or collection is None or not collection.complete
                or type(proof) is not dict or proof.keys() != {"asset_id", "sha256", "media_type", "request_id"}
                or (proof["asset_id"], proof["sha256"], proof["media_type"]) != self._expected_tool_image
                or type(request_id := proof["request_id"]) is not str
                or (request_id in ancillary) != (self.snapshot.vision_meter_route is not None)):
            return None
        return next((fact.request_id for fact in collection.requests if fact.request_id == request_id
                     and fact.outcome == "succeeded" and fact.http_status is not None
                     and 200 <= fact.http_status < 300), None)

    def _ack(self):
        if self._terminal_receipt is None:
            return
        try:
            self._request("ack", terminal_receipt=self._terminal_receipt)
        except FurnaceTransportError as error:
            if error.code in _TRANSIENT:
                try:
                    self._request("ack", terminal_receipt=self._terminal_receipt)
                except FurnaceTransportError:
                    pass

    def _expire_continuations(self, continuations):
        expire = getattr(self.observer, "forget_furnace_continuations", None)
        if continuations and callable(expire):
            expire(tuple(continuations))

    def execute(self, _request, _model):
        key = (self.snapshot.snapshot_id, self.attempt_id)
        with self.transport._lock:
            self.transport._invocations[key] = self
        try:
            return self._execute()
        finally:
            with self.transport._lock:
                self.transport._invocations.pop(key, None)

    def _execute(self):
        try:
            self._transfer_until = time.monotonic() + max(30, self.request_timeout)
            assets = self.assets.resolve_request_assets(self.request)
            payload, referenced = _request_body(self.request, self.channel, assets, self.observer, self.timeout)
            research = getattr(self.observer, "tool_image_research", None)
            if research is not None:
                if not self.snapshot.tool_image_research or self.request.operation != Operation.CHAT or research.asset_id not in referenced:
                    raise ValueError("tool image research did not belong to the admitted attempt")
                asset = assets[research.asset_id]
                if ((asset.kind, asset.sha256, asset.mime_type, asset.size_bytes)
                        != (AssetKind.IMAGE, research.sha256, research.media_type, research.size_bytes)):
                    raise ValueError("tool image identity changed before Furnace upload")
                self._expected_tool_image = research.asset_id, research.sha256, research.media_type
                payload["tool_image_research"] = {"asset_id": research.asset_id, "prompt": research.prompt}
                if research.ocr_transcription:
                    payload["tool_image_research"]["ocr_transcription"] = True
            continuations = payload.get("continuations") or ()
            payload["request_timeout_ms"] = max(1, int(self.request_timeout * 1000))
            for ref in sorted(referenced):
                self._upload_file(assets[ref])
            self._sent_managed_chat_image = ((self.snapshot.kind == "interactive" or research is not None)
                                             and self.request.operation == Operation.CHAT
                                             and any(assets[ref].kind is AssetKind.IMAGE for ref in referenced))
            raw = _encoded(payload)
            if len(raw) > _REQUEST_LIMIT:
                raise ValueError("Furnace request exceeds Workbench request ceiling")
            if max(len(raw), len(json.dumps(payload, ensure_ascii=True, separators=(",", ":"), allow_nan=False))) > _FRAME_PAYLOAD:
                asset = _Asset(asset_id="request-" + uuid4().hex, size=len(raw), sha256=hashlib.sha256(raw).hexdigest(),
                               mime_type="application/json", media_type="file")
                self._upload(asset, (raw[offset:offset + _CHUNK] for offset in range(0, len(raw), _CHUNK)))
                payload = {"request_asset_id": asset.asset_id}
            if self.cancelled.is_set():
                raise FurnaceTransportError("furnace.cancelled")
        except (KeyError, OSError, TypeError, ValueError, AssetResolutionError, FurnaceTransportError) as error:
            self._cancel()
            self.physical_done = True  # This attempt never issued submit.
            code = _public_code(error.code) if isinstance(error, FurnaceTransportError) else "llm.request_invalid"
            raise ProviderExecutionError(code, "The admitted model input could not be staged.") from None
        self.receipt_deadline = time.monotonic() + self.timeout
        try:
            response = self._request("submit", **payload)
            if (set(response) == {"state", "code", "indices"} and response["state"] == "rejected"
                    and response["code"] == "furnace.continuation_stale"):
                indices = response["indices"]
                if (not isinstance(indices, list) or not 0 < len(indices) <= len(continuations) <= 128
                        or not all(type(index) is int and 0 <= index < len(continuations) for index in indices)
                        or indices != sorted(set(indices))):
                    raise FurnaceTransportError("furnace.outcome_unknown")
                self.physical_done = True
                self._cancel()
                self._expire_continuations(tuple(continuations[index] for index in indices))
                raise ProviderExecutionError("llm.interactive.provider_protocol_unavailable",
                                             "The original model continuation is no longer available.")
            if response.get("attempt_id") != self.attempt_id or response.get("state") != "accepted":
                raise FurnaceTransportError("furnace.outcome_unknown")
            self.submitted = True
        except FurnaceTransportError as error:
            if error.code not in _UNKNOWN:
                self.physical_done = True
                self._cancel()
                if error.code == "furnace.continuation_expired":
                    self._expire_continuations(continuations)
                raise ProviderExecutionError(self._failure_code(error.code), "Furnace did not admit the invocation.") from None
            # Never resubmit. The original scoped receipt may already exist.
            self.submitted = True
        try:
            status, terminal = self._read_terminal(self.receipt_deadline)
        except FurnaceTransportError:
            self.effect = "unknown"
            if self.collector is not None:
                self.collector.mark_partial()
            raise ProviderExecutionError("llm.provider_result_unknown", "The original model receipt could not be settled.") from None
        return self._settle(status, terminal)


def _public_code(code):
    mapped = {"furnace.busy": "llm.workbench.shared_channel_busy", "furnace.unavailable": "llm.workbench.channels.unavailable",
        "furnace.checkpoint_unavailable": "llm.workbench.channels.unavailable",
        "furnace.generation_changed": "llm.workbench.channels.unavailable",
        "furnace.continuation_expired": "llm.interactive.provider_protocol_unavailable",
        "furnace.authority_revoked": "llm.workbench.channels.revoked",
        "furnace.channel_deleted": "llm.workbench.channels.channel_revoked", "MANAGER-004": "llm.workbench.channels.channel_revoked",
        "furnace.cancelled": "llm.request_cancelled", "TASK-CANCELLED": "llm.request_cancelled",
        "furnace.request_invalid": "llm.request_invalid", "furnace.invalid_request": "llm.request_invalid",
        "furnace.route_unavailable": "llm.workbench.model_operation_unavailable",
        "furnace.tool_image_unavailable": "llm.task.tool_image_unavailable",
        "furnace.operation_unsupported": "llm.operation_unsupported", "furnace.outcome_unknown": "llm.provider_result_unknown"}
    return mapped.get(code, code if code in _SAFE_PROVIDER_CODES else "llm.provider_response_failed")


def _usage(value):
    if not isinstance(value, dict):
        return None
    result = {name: (number if type(number) is int and number >= 0 else None)
              for name in ("input_tokens", "output_tokens", "total_tokens") if (number := value.get(name)) is not None}
    if isinstance(value.get("provider_usage"), dict):
        result["provider_usage"] = value["provider_usage"]
    return result


def _timings(value):
    if not isinstance(value, dict):
        return None
    return {name: value[name] for name in ("queue_seconds", "total_seconds", "submitted_at", "started_at", "first_event_at", "completed_at")
            if name in value}


def _request_body(request, channel, assets, observer, timeout):
    operation = request.operation
    source = request.input
    parameters = request.parameters
    interactive = getattr(observer, "interactive", None)
    referenced = set()

    def media(ref):
        asset = assets[ref]
        referenced.add(ref)
        return {"asset_id": asset.asset_id, "media_type": asset.kind.value, "sources": []}

    continuations = []
    if operation in (Operation.CHAT, Operation.IMAGE_UNDERSTANDING):
        messages = []
        for row in source["messages"]:
            content = row.get("content")
            parts = [{"type": "text", "text": content}] if isinstance(content, str) else []
            if isinstance(content, list):
                for part in content:
                    if part.get("type") == "text" and isinstance(part.get("text"), str):
                        parts.append({"type": "text", "text": part["text"]})
                    elif part.get("type") == "asset_ref":
                        mark = media(part["asset_id"])
                        parts.append({"type": mark["media_type"], "media": mark})
                    else:
                        raise ValueError("unmanaged media source")
            message = {"role": row["role"], "content": parts}
            if row.get("tool_calls") or row.get("tool_call_id") is not None or row["role"] == "tool":
                if source.get(INTERNAL_NATIVE_TOOL_STATE_KEY) is not True:
                    raise ValueError("untrusted tool message")
                if row.get("tool_calls"):
                    message["tool_calls"] = [_tool_call(call) for call in row["tool_calls"]]
                if row.get("tool_call_id") is not None:
                    message["tool_call_id"] = row["tool_call_id"]
            uid = row.get("_interactive_item_id")
            if interactive is not None and isinstance(uid, str) and row["role"] == "assistant":
                phase = row.get("phase")
                if (not interactive.compact and operation is Operation.CHAT
                        and channel.options.get("api_variant") == "responses"
                        and phase in ("commentary", "final_answer")):
                    message.update(phase=phase, context_source_information_id=uid)
                material = (interactive.protocol_material or {}).get(uid, {})
                token = material.get("furnace_continuation") if isinstance(material, dict) else None
                if isinstance(token, str) and _HEX.fullmatch(token) and all(item["context_source_information_id"] != uid for item in continuations):
                    message["context_source_information_id"] = uid
                    continuations.append({"context_source_information_id": uid, "token": token})
            messages.append(message)
        input_data = {"messages": messages}
    elif operation is Operation.SPEECH_TO_TEXT:
        input_data = {"media": media(source["asset_id"])}
    else:
        fields = {Operation.EMBEDDING: ("texts",), Operation.RERANK: ("query", "documents"),
                  Operation.IMAGE_GENERATION: ("prompt",), Operation.VIDEO_GENERATION: ("prompt",),
                  Operation.TEXT_TO_SPEECH: ("text",)}[operation]
        if source.get("asset_ids"):
            raise ValueError("the standard operation does not accept input assets")
        input_data = {key: source[key] for key in fields}
    tools = []
    for row in parameters.get("tools") or []:
        if source.get(INTERNAL_NATIVE_TOOL_STATE_KEY) is not True:
            raise ValueError("untrusted model tools")
        function = row.get("function") if row.get("type") == "function" else None
        tools.append(ToolDefinition.model_validate(function).model_dump(exclude_none=True))
    raw_choice = parameters.get("tool_choice") or "auto"
    choice = ({"mode": "named", "name": raw_choice["function"]["name"]} if isinstance(raw_choice, dict)
              else {"mode": raw_choice})
    direct = {key: value for key, value in parameters.items() if value is not None
              and key in LLMParameters.model_fields and key != "provider_options"}
    options = parameters.get("provider_options") or {}
    if not isinstance(options, dict):
        raise ValueError("model options must be an object")
    portable = {**options, **{key: parameters[key] for key in ("thinking", "reasoning_effort", "parallel_tool_calls", "web_search_options")
                             if parameters.get(key) is not None}}
    if interactive is not None and interactive.output_limit is not None:
        direct["max_tokens"] = interactive.output_limit
    features = parameters.get("features") or {}
    if isinstance(features, dict) and "thinking" in features:
        portable["thinking"] = features["thinking"]
    if INTERNAL_NATIVE_WEB_SEARCH_KEY in source:
        native_search = channel.options.get("native_web_search_kind")
        if (operation is not Operation.CHAT or not channel.native_web_search_enabled or not native_search
                or source[INTERNAL_NATIVE_WEB_SEARCH_KEY] != native_search):
            raise ValueError("native model search is not authorized for this route")
        portable.setdefault("web_search_options", {})
    if tools:
        portable["parallel_tool_calls"] = False
    # The channel identifies a streaming transport; only the selected model can opt into it.
    stream = (operation is Operation.CHAT and interactive is not None and not interactive.compact
              and channel.options.get("interactive_stream") is True
              and any(model.model_id == request.model_id and "streaming" in model.capabilities for model in channel.models))
    payload = {"route": {"channel_id": request.channel_id, "model_id": request.model_id}, "operation": operation.value,
               "input": input_data, "parameters": LLMParameters(**direct, provider_options=portable).model_dump(mode="json", exclude_none=True),
               "tools": tools, "tool_choice": ToolChoice(**choice).model_dump(mode="json", exclude_none=True),
               "stream": stream, "timeout_ms": max(1, int(timeout * 1000))}
    if continuations:
        payload["continuations"] = continuations
    if payload["stream"] and interactive.expose_items:
        payload["observe_commentary"] = True
    return payload, referenced


def _tool_call(call):
    function = call["function"]
    arguments = function["arguments"]
    if isinstance(arguments, str):
        arguments = _decode(arguments)
    if not isinstance(arguments, dict):
        raise ValueError("invalid native tool arguments")
    return {"call_id": call["id"], "name": function["name"], "arguments": arguments}


def _result_data(operation, data, observer, channel):
    if operation not in (Operation.CHAT, Operation.IMAGE_UNDERSTANDING):
        return data
    result = {key: data[key] for key in ("text", "finish_reason", "status", "native_web_search", "web_sources") if key in data}
    calls = data.get("tool_calls") or []
    responses = channel.options.get("api_variant") == "responses"
    normalized = []
    for call in calls:
        function = {"name": call["name"], "arguments": call["arguments"]}
        normalized.append({"call_id": call["call_id"], **function} if responses else
                          {"id": call["call_id"], "type": "function", "function": function})
    if normalized:
        result["tool_calls"] = normalized
    interactive = getattr(observer, "interactive", None)
    if interactive is not None and interactive.expose_items and "provider_items" in data:
        result["interactive_items"] = data["provider_items"]
    if interactive is not None and not interactive.compact:
        token = data.get("continuation")
        if isinstance(token, str) and _HEX.fullmatch(token):
            interactive.protocol_output = {"furnace_continuation": token}
            sizes = data.get("continuation_meter")
            if (type(sizes) is dict and 0 < len(sizes) <= _MAX_CONTINUATION_BYTES
                    and all(type(tag) is str and _HEX.fullmatch(tag) and type(size) is int
                            and 0 < size <= _MAX_CONTINUATION_BYTES for tag, size in sizes.items())
                    and sum(sizes.values()) <= _MAX_CONTINUATION_BYTES):
                interactive.protocol_output["furnace_continuation_meter"] = sizes.copy()
    return result
