"""Host-owned paths and bounded execution for the fixed chart renderer."""

from __future__ import annotations

from dataclasses import dataclass
from hashlib import sha256
import json
import logging
import os
from pathlib import Path
import re
import sys
from threading import Lock
from time import time_ns
from collections.abc import Callable
from typing import Any

from core.shared.data_chart_contracts import chart_forms

from ..capabilities.engineering.config import EngineeringConfig
from ..capabilities.engineering.process import ControlledProcessRunner, MAX_PROCESS_INPUT_BYTES
from ..capabilities.provider import ToolExecutionContext
from ..contracts import AttachmentReference
from ..errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
    HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_FAILED,
    HUB_ENGINEERING_PROCESS_TIMEOUT,
    HubRuntimeError,
)
from .schema import CHART_TYPES, DOCUMENT_TYPES, SUPPORTED_TYPES, design_input_schema, render_input_schema
from .source_registry import (
    ChartSourceRegistry,
    DEFAULT_SOURCE_RETENTION_MS,
    EXTERNAL_CHART_EXECUTION,
    EXTERNAL_CHART_SCOPE,
    ExternalChartSourceLifecycle,
    inspect_png,
    owned_path as _owned_path,
)


PACKAGE_ROOT = Path(__file__).resolve().parent
ASSET_ROOT = PACKAGE_ROOT / "assets"
MAX_OUTPUT_BYTES = 512 * 1024
MAX_DIAGNOSTIC_BYTES = 16 * 1024
_SHORT_NATIVE_PATH_LIMIT = 240
_VERBATIM_DRIVE = re.compile(r"\\\\\?\\[A-Za-z]:")
_NONORDINARY_WINDOWS_PART = re.compile(
    r'[<>:"|?*\x00-\x1f]|[. ]$|^(?:con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[1-9\u00b9\u00b2\u00b3]) *(?:\.|$)',
    re.IGNORECASE,
)
_FAILURE_MESSAGE = "The fixed chart renderer failed; existing outputs were not replayed or overwritten."
_ERROR_REPAIRS = {
    **dict.fromkeys(("input/object", "input/array", "input/number"), "Use the selected form's JSON types, nonempty arrays and finite numbers."),
    "input/text": "Use a nonempty title of at most 180 characters and prototype/purpose/limits of at most 4000; follow the selected data field limits.",
    "input/id": "Use a portable lower-case chart identifier without dots or reserved device names.",
    "input/type": "Choose one of the fixed chart types.",
    "input/native-type": "Make data.diagram_type match the registration type.",
    "ERR_ASSERTION": "Check the current action, session stage and required fields; selected roles must remain exactly unchanged.",
    **dict.fromkeys((
        "graph/duplicate-id", "graph/missing-reference", "graph/main-path", "graph/cycle",
        "graph/tree-root", "graph/span-range", "graph/span-parent", "graph/foreign-key",
        "graph/depth", "graph/id", "graph/size", "graph/children", "graph/duplicate-label",
    ), "Check the selected form's IDs, references, graph structure and size limits."),
    **dict.fromkeys((
        "chart/x-type", "chart/duplicate-x", "chart/negative-pie", "chart/date", "chart/order",
        "chart/no-values", "chart/denominator", "chart/pie-scope", "chart/pie-total", "chart/line-gap",
    ), "Check the selected statistical contract: values, ordering, missing values, units and denominator."),
    "native/schema": "Use the selected native form's exact field names, required fields and enum values.",
    "native/render": "Inspect the native chart's safe diagnostics and selected form before repairing unfinished figures.",
    **dict.fromkeys(("runtime/data-root", "runtime/renderer", "runtime/browser", "runtime/template", "audit/native-meter"), "The fixed bundled runtime needs host-side inspection; do not substitute paths or download another runtime."),
    **dict.fromkeys(("render/timeout", "render/size", "render/geometry", "render/browser", "render/blank-pixels"), "Inspect existing receipts before recovery; do not blindly replay or overwrite an uncertain render."),
    "output/exists": "Inspect the existing output receipt; do not overwrite or blindly replay it.",
    "document/invalid": "Repair all reported document fields and references. Preserve the original text and remove unsupported markup or unrelated chart registration fields.",
    "document/integrity": "Repair all reported layout overflows without changing or dropping source content. Do not shrink text below the readable fixed minimum.",
    "document/too-large": "The complete document does not fit one or two readable images within the existing budgets. Keep the original text; do not truncate, shrink text, or enlarge budgets.",
    "document/bytes": "The complete document exceeds the final image byte budget even after bounded pagination. Keep the original text instead of truncating it.",
    **dict.fromkeys(("safety/brand-disabled", "safety/path", "safety/path-escape", "safety/path-name", "safety/path-link", "safety/path-hardlink", "safety/cleanup"), "Use only host-owned output locations and the selected form; do not provide paths, links, brand capture or code."),
}
_SCHEMA_REPAIRS = {
    "required": "Add the selected form's required field.",
    "additionalProperties": "Remove the unsupported field and use the selected form's field names.",
    "type": "Use the selected field's documented JSON type.",
    "enum": "Choose a value from the selected field's fixed enum.",
    "const": "Use the selected chart's fixed schema version and diagram type.",
    "pattern": "Use the selected field's documented format.",
    **dict.fromkeys(("minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf"), "Use a value within the selected field's documented numeric bounds."),
    **dict.fromkeys(("minItems", "maxItems", "minLength", "maxLength"), "Use the selected field's documented item or text length limits."),
    **dict.fromkeys(("oneOf", "anyOf", "not", "unevaluatedProperties"), "Use one supported structure from the selected form."),
}


@dataclass(frozen=True, slots=True)
class ExternalChartExecution:
    """Trusted Sequence-owned chart scope; not a Beichen Run or reply target."""

    scope_ref: str
    execution_ref: str
    cancelled: Callable[[], bool]
    publish_image: Callable[[Path, dict], None]
_NATIVE_REPAIRS = {
    "class/realization-target": "Point realization from a non-interface type to its implemented interface.",
    "class/inheritance-kind": "Use inheritance within the class or interface family; use realization to implement an interface.",
    "class/inheritance-cycle": "Remove the inheritance cycle; a type cannot be its own supertype.",
    "lifecycle/unknown-main-path-state": "Use existing state IDs in mainPath.",
    "lifecycle/repeated-main-path-state": "List each main-path state once and express returns as transitions.",
    "lifecycle/main-path-gap": "Connect every consecutive mainPath pair with a transition.",
}
_FIXED_ENUMS = {
    ("class", "/types/*/kind"): ("class", "abstract", "interface", "enum", "record"),
    ("class", "/relationships/*/kind"): ("dependency", "association", "inheritance", "realization", "composition", "aggregation"),
    ("class", "/types/*/attributes/*/visibility"): ("public", "protected", "package", "private"),
    ("class", "/types/*/methods/*/visibility"): ("public", "protected", "package", "private"),
    ("lifecycle", "/states/*/type"): ("start", "active", "waiting", "decision", "success", "failure", "neutral", "external"),
    ("timeline", "/meta/evidence"): ("observed", "illustrative"),
    ("timeline", "/events/*/kind"): ("default", "change", "alert", "action", "recovery"),
    ("waterfall", "/meta/evidence"): ("measured", "illustrative"),
    ("waterfall", "/meta/unit"): ("us", "ms", "s"),
}
_PROCESS_FAILURES = {
    HUB_ENGINEERING_PROCESS_FAILED, HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_TIMEOUT, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
}


def _ordinary_drive_spelling(path: Path) -> Path:
    """Recognize only verbatim drive paths with equivalent ordinary spelling."""
    if (os.name == "nt" and path.is_absolute() and _VERBATIM_DRIVE.fullmatch(path.drive)
            and not any(_NONORDINARY_WINDOWS_PART.search(part) for part in path.parts[1:])):
        return Path(str(path)[4:])
    return path


def _schema_fields(value: Any) -> set[str]:
    if isinstance(value, dict):
        return set(value.get("properties", {})) | set().union(*(_schema_fields(item) for item in value.values()))
    if isinstance(value, list):
        return set().union(*(_schema_fields(item) for item in value))
    return set()


_DIAGNOSTIC_FIELDS = _schema_fields(design_input_schema()) | _schema_fields(render_input_schema())
# Fixed vendor fields described, rather than expanded, in the compact tool schema.
_DIAGNOSTIC_FIELDS.update({
    "attributes", "methods", "name", "parameters", "returns", "visibility", "static", "abstract",
    "row", "col", "sublabel", "output", "locale", "subtitle", "animation", "quality_profile",
})

# These are the complete assertion messages emitted by the design adapter.
# Return only values from this host-owned table, never substrings of stderr.
_ASSERTION_HINTS = {
    f"{field} requires nonempty text of at most {limit} characters":
        (field, f"Provide nonempty text of at most {limit} characters for {field}.")
    for field, limit in (
        ("title", 180), ("purpose", 4000), ("limits", 4000), ("prototype", 4000),
        *((key, 8000) for key in ("need", "trigger_evidence", "expected_gain", "confusion_evidence",
                                   "reason", "single_insufficient", "object", "angle", "pairwise.distinction",
                                   "note_id", "audience", "question", "source")),
        *((f"semantics.{key}", 8000) for form in chart_forms().values()
          for key in form["semanticFields"] if re.fullmatch(r"[a-z][a-z0-9_]*", key)),
    )
}
_ASSERTION_HINTS.update({
    "data object required": ("data", "Provide the selected form's data object."),
    "note_version positive integer": ("note_version", "Provide a positive integer for note_version."),
})


def _unique_json_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate diagnostic key")
        result[key] = value
    return result


def _invalid_json_constant(_value: str) -> None:
    raise ValueError("Invalid diagnostic JSON number")


def _diagnostic_json(text: Any) -> Any:
    if not isinstance(text, str) or len(text) > MAX_DIAGNOSTIC_BYTES:
        return None
    try:
        if len(text.encode("utf-8")) > MAX_DIAGNOSTIC_BYTES:
            return None
        # The entire stream is one host receipt; log tails are never receipts.
        return json.loads(text, object_pairs_hook=_unique_json_object, parse_constant=_invalid_json_constant)
    except (TypeError, ValueError, RecursionError, UnicodeError):
        return None


def _field_path(value: Any) -> str | None:
    if not isinstance(value, str) or len(value) > 320 or not value.startswith("/"):
        return None
    if value == "/":
        return value
    fields = value[1:].split("/")
    if len(fields) > 16 or any(field not in _DIAGNOSTIC_FIELDS and re.fullmatch(r"0|[1-9][0-9]{0,5}", field) is None for field in fields):
        return None
    return value


def _safe_diagnostics(entries: Any) -> list[dict[str, Any]]:
    if not isinstance(entries, list):
        return []
    result = []
    for item in entries[:16]:
        if not isinstance(item, dict) or not isinstance(subject := item.get("subject"), dict):
            continue
        kind, field = subject.get("diagramType"), _field_path(subject.get("path"))
        code = item.get("code")
        if kind not in CHART_TYPES[:10] or field is None or not isinstance(code, str):
            continue
        evidence: dict[str, Any] = {}
        if code.startswith("schema/") and (keyword := code[7:]) in _SCHEMA_REPAIRS:
            repair = _SCHEMA_REPAIRS[keyword]
            raw = item.get("evidence", {})
            if not isinstance(raw, dict) or raw.get("keyword") != keyword:
                continue
            evidence["keyword"] = keyword
            if keyword in {"required", "additionalProperties"}:
                key = "missingProperty" if keyword == "required" else "additionalProperty"
                if isinstance(raw.get(key), str) and raw[key] in _DIAGNOSTIC_FIELDS:
                    evidence[key] = raw[key]
            if keyword == "type" and isinstance(raw.get("type"), str) and raw["type"] in {"object", "array", "string", "number", "integer", "boolean", "null"}:
                evidence["type"] = raw["type"]
            if keyword == "enum":
                values = _FIXED_ENUMS.get((kind, re.sub(r"/[0-9]+(?=/|$)", "/*", field)))
                if values is not None:
                    evidence["allowedValues"] = list(values)
        elif code in _NATIVE_REPAIRS and code.startswith(kind + "/"):
            repair = _NATIVE_REPAIRS[code]
        else:
            continue
        result.append({"code": code, "severity": "error", "message": repair,
                       "subject": {"diagramType": kind, "path": field}, "evidence": evidence,
                       "supportedFixes": [repair]})
    return result


def _renderer_failure(result: Any) -> HubRuntimeError:
    stdout = getattr(result, "stdout", None)
    payload = (_diagnostic_json(getattr(result, "stderr", None))
               if isinstance(stdout, str) and not stdout.strip() else None)
    known = (isinstance(payload, dict) and set(payload) == {"code", "message", "details"}
             and isinstance(payload["code"], str) and payload["code"] in _ERROR_REPAIRS
             and isinstance(payload["message"], str) and isinstance(payload["details"], dict))
    code = payload["code"] if known else "unrecognized_receipt"
    details: dict[str, Any] = {"renderer_code": code}
    # POSIX signal exits may be negative; Windows also returns unsigned DWORD status.
    exit_code = getattr(result, "exit_code", None)
    if type(exit_code) is int and -(2**31) <= exit_code < 2**32 and exit_code != 0:
        details["exit_code"] = exit_code
    logging.getLogger(__name__).warning("Chart renderer failed: renderer_code=%s exit_code=%s",
                                        code, details.get("exit_code"))
    if not known:
        return HubRuntimeError("data_chart.execution_failed", _FAILURE_MESSAGE, details=details)
    raw = payload["details"]
    details["repair"] = _ERROR_REPAIRS[code]
    if code == "ERR_ASSERTION" and (hint := _ASSERTION_HINTS.get(payload["message"])) is not None:
        details["field"], details["repair"] = hint
    if code == "input/type":
        details["allowed_values"] = list(SUPPORTED_TYPES)
    if code.startswith('document/'):
        details['text_preserved'] = True
        allowed = {'object', 'unsupported-field', 'array', 'text', 'id', 'type', 'width', 'height', 'duplicate-id',
                   'boolean', 'cell-count', 'cell-value', 'source-size', 'position-axis', 'empty-source', 'layout-number',
                   'alignment', 'accent', 'role', 'block-bounds', 'overlap', 'missing-reference', 'range', 'duplicate',
                   'order', 'omission', 'text-overflow'}
        entries = raw.get('diagnostics')
        if isinstance(entries, list):
            diagnostics = []
            for item in entries[:128]:
                if not isinstance(item, dict):
                    continue
                kind, path = item.get('code'), _field_path(item.get('path'))
                if isinstance(kind, str) and kind.removeprefix('document/') in allowed and kind.startswith('document/') and path is not None:
                    diagnostics.append({'code': kind, 'path': path})
            if diagnostics:
                details['diagnostics'] = diagnostics
        if type(raw.get('error_count')) is int and 0 <= raw['error_count'] <= 100000:
            details['error_count'] = raw['error_count']
            details['truncated'] = raw.get('truncated') is True
    diagnostics = _safe_diagnostics(raw.get("diagnostics")) if code == "native/schema" else []
    if code == "native/render":
        nested = _diagnostic_json(raw.get("stderr"))
        if (isinstance(nested, dict) and set(nested) == {"schemaVersion", "ok", "source", "error", "diagnostics"}
                and type(nested["schemaVersion"]) is int and nested["schemaVersion"] == 1
                and nested["ok"] is False and nested["source"] == "renderer" and isinstance(nested["error"], str)):
            diagnostics = _safe_diagnostics(nested["diagnostics"])
    if diagnostics:
        details["diagnostics"] = diagnostics
    return HubRuntimeError("data_chart.execution_failed", _FAILURE_MESSAGE, details=details)


@dataclass(frozen=True, slots=True)
class ChartRuntime:
    node: Path
    renderer: Path
    program_root: Path

    @classmethod
    def bundled(cls) -> ChartRuntime:
        if getattr(sys, "frozen", False):
            executable = Path(sys.executable).resolve()
            if (executable.name.lower() != "beichen-sidecar.exe"
                    or executable.parent.name.lower() != "beichen-sidecar"
                    or executable.parent.parent.name.lower() != "runtime"):
                raise HubRuntimeError("data_chart.runtime_unavailable", "The installed chart program root is unavailable.")
            program = executable.parent.parent.parent
        else:
            program = PACKAGE_ROOT.parents[2]
        relative_root = Path("runtime/data-chart")
        renderer = "yichen-data-chart-renderer.exe"
        ordinary = _ordinary_drive_spelling(program)
        # This spelling is sent through the native host to WebView2.
        if len(str(ordinary / relative_root / renderer).encode("utf-16-le", "surrogatepass")) < 2 * _SHORT_NATIVE_PATH_LIMIT:
            program = ordinary
        root = program / relative_root
        return cls(root / "node" / "node.exe", root / renderer, program)

    def require_available(self) -> None:
        if not all(path.is_absolute() and path.is_file() for path in (
            self.node, self.renderer,
        )) or not self.program_root.is_absolute() or not self.program_root.is_dir():
            raise HubRuntimeError("data_chart.runtime_unavailable", "The bundled chart runtime is unavailable.")


class DataChartService:
    def __init__(self, artifact_root: Path, *, runtime: ChartRuntime | None = None,
                 runner: ControlledProcessRunner | None = None,
                 source_retention_ms: int = DEFAULT_SOURCE_RETENTION_MS,
                 clock_ms: Callable[[], int] | None = None) -> None:
        if type(source_retention_ms) is not int or source_retention_ms < 1:
            raise ValueError("Chart source retention must be a positive number of milliseconds")
        self.root = Path(artifact_root).absolute() / "data-chart"
        self.runtime = runtime or ChartRuntime.bundled()
        self.runner = runner or ControlledProcessRunner(EngineeringConfig())
        self.source_retention_ms = source_retention_ms
        self._clock_ms = clock_ms or (lambda: time_ns() // 1_000_000)
        self._materializer: Callable[[dict[str, Any]], dict[str, Any]] | None = None
        self._external_source_lock = Lock()

    def bind_native_materializer(self, materializer: Callable[[dict[str, Any]], dict[str, Any]]) -> None:
        self._materializer = materializer

    def owns_source_retention(self, payload: dict[str, Any]) -> bool:
        run_id = payload.get("run_id")
        if not isinstance(run_id, str) or not 1 <= len(run_id) <= 128:
            return False
        try:
            work = _owned_path(self.root, sha256(run_id.encode("utf-8")).hexdigest())
            registry = ChartSourceRegistry(work, run_id, now_ms=self._clock_ms())
            return not registry.state["uncertain"] and registry.owns_retention(payload)
        except (OSError, ValueError, HubRuntimeError):
            return False

    def outgoing_path(self, attachment: Any) -> Path:
        value = attachment.model_dump(mode="json")
        producer = value["metadata"].get("_native_generated_chart_producer_v1")
        run_id = producer.get("run_id") if isinstance(producer, dict) else None
        if not isinstance(run_id, str) or not 1 <= len(run_id) <= 128:
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart attachment has no original producer.")
        work = _owned_path(self.root, sha256(run_id.encode("utf-8")).hexdigest())
        registry = ChartSourceRegistry(work, run_id, now_ms=self._clock_ms())
        if not registry.owns_attachment(value):
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart attachment is not its producer's frozen descriptor.")
        path = Path(value["locators"][0]["value"])
        person_root = self.root.parent.parent
        try:
            relative = _ordinary_drive_spelling(path).relative_to(_ordinary_drive_spelling(person_root))
        except ValueError:
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart attachment is outside its original owner.") from None
        _owned_path(person_root, relative.as_posix())
        return path

    def _external_scope(self, scope_ref: str, execution_ref: str) -> Path:
        if (not isinstance(scope_ref, str) or EXTERNAL_CHART_SCOPE.fullmatch(scope_ref) is None
                or not isinstance(execution_ref, str) or EXTERNAL_CHART_EXECUTION.fullmatch(execution_ref) is None):
            raise HubRuntimeError("data_chart.source_scope_invalid", "A verified external chart scope is required.")
        _owned_path(self.root.parent, self.root.name)
        return _owned_path(self.root, sha256(scope_ref.encode("utf-8")).hexdigest())

    def admit_external_source(self, scope_ref: str, execution_ref: str) -> bool:
        with self._external_source_lock:
            work = self._external_scope(scope_ref, execution_ref)
            if _owned_path(work, ".execute.lock").exists():
                raise HubRuntimeError("data_chart.execution_busy", "The external chart source is in use.")
            lifecycle = ExternalChartSourceLifecycle(work)
            if lifecycle.state is None:
                # Historical scopes have no durable delivery proof. Do not
                # adopt them merely because a new stage was admitted.
                if work.exists():
                    if any(work.iterdir()):
                        return False
                else:
                    work.mkdir(parents=True)
            lifecycle.admit(execution_ref, self._clock_ms())
            return True

    def settle_external_source(self, scope_ref: str, execution_ref: str, *, used: bool) -> None:
        # The native profile writer lease excludes a second sidecar. This
        # short lock does not wait for another stage's renderer or file scan.
        with self._external_source_lock:
            work = self._external_scope(scope_ref, execution_ref)
            ExternalChartSourceLifecycle(work).settle(execution_ref, self._clock_ms(), used=used)

    def maintain_sources(self, releasable: Callable[[str], bool], *, cursor: str | None = None,
                         now_ms: int | None = None) -> dict[str, Any]:
        """Called by native's existing maintenance, never by retention reads."""
        if cursor is not None and (not isinstance(cursor, str) or re.fullmatch(r"[0-9a-f]{64}", cursor) is None):
            raise ValueError("data_chart.maintenance_cursor_invalid")
        now = self._clock_ms() if now_ms is None else now_ms
        result: dict[str, Any] = {"version": 1, "cursor": None, "examined": 0, "removed": 0, "protected": 0}
        if not self.root.exists():
            return result
        _owned_path(self.root.parent, self.root.name)
        scopes = sorted(item.name for item in self.root.iterdir()
                        if re.fullmatch(r"[0-9a-f]{64}", item.name) is not None
                        and (cursor is None or item.name > cursor))
        for scope in scopes[:8]:
            result["examined"] += 1
            descriptor = None
            lock = None
            try:
                work = _owned_path(self.root, scope)
                if not work.is_dir():
                    raise ValueError("unowned chart scope")
                with self._external_source_lock:
                    lifecycle = ExternalChartSourceLifecycle(work)
                    if lifecycle.state is not None and lifecycle.state["pending"]:
                        result["protected"] += 1
                        continue
                    # Once held, no new external admission can change the
                    # release decision until the exact source scan is done.
                    lock = _owned_path(work, ".execute.lock")
                    descriptor = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
                registry = ChartSourceRegistry(work, now_ms=now)
                outcome = (registry.maintain_external(lifecycle, now_ms=now, retention_ms=self.source_retention_ms)
                           if EXTERNAL_CHART_SCOPE.fullmatch(registry.run_id) is not None else
                           registry.maintain(releasable, now_ms=now, retention_ms=self.source_retention_ms))
                result["removed"] += outcome["removed"]
                result["protected"] += outcome["status"] == "protected"
            except (OSError, ValueError, HubRuntimeError):
                result["protected"] += 1
            finally:
                if descriptor is not None:
                    os.close(descriptor)
                    lock.unlink()
        if len(scopes) > 8:
            result["cursor"] = scopes[7]
        return result

    def execute(self, operation: str, arguments: dict[str, Any],
                context: ToolExecutionContext) -> dict[str, Any]:
        execution_id = getattr(context, "current_execution_id", None)
        return self._execute_scoped(
            operation, arguments, scope_ref=str(context.run_id),
            execution_id=str(execution_id) if execution_id is not None else None,
            cancellation_check=context.is_cancelled,
        )

    def execute_external_design(self, arguments: dict[str, Any], context: ExternalChartExecution) -> dict[str, Any]:
        if type(context) is not ExternalChartExecution or not callable(context.publish_image):
            raise HubRuntimeError("data_chart.source_scope_invalid", "A verified external chart scope is required.")
        self._external_scope(context.scope_ref, context.execution_ref)
        return self._execute_scoped(
            "design_stage", arguments, scope_ref=context.scope_ref, execution_id=context.execution_ref,
            cancellation_check=context.cancelled, external_image_sink=context.publish_image,
        )

    def _execute_scoped(self, operation: str, arguments: dict[str, Any], *,
                        scope_ref: str, execution_id: str | None,
                        cancellation_check: Callable[[], bool],
                        external_image_sink: Callable[[Path, dict], None] | None = None) -> dict[str, Any]:
        key = {"design_stage": "request", "render": "registration"}.get(operation)
        if key is None or set(arguments) != {key} or not isinstance(arguments[key], dict):
            raise HubRuntimeError("data_chart.invalid_request", "The chart request does not match its tool contract.")
        payload = json.dumps({"operation": operation, key: arguments[key]},
                             ensure_ascii=False, allow_nan=False).encode("utf-8")
        if len(payload) > MAX_PROCESS_INPUT_BYTES:
            raise HubRuntimeError("data_chart.input_limit", "The chart request exceeds the 1 MiB input budget.")
        self.runtime.require_available()
        if cancellation_check():
            raise HubRuntimeError("data_chart.cancelled", "The chart operation was cancelled before starting.")
        if self._materializer is not None and execution_id is None:
            raise HubRuntimeError("data_chart.source_scope_invalid", "Chart publication requires its original tool execution owner.")
        # The trusted owner supplies the namespace, never the renderer request.
        scope = sha256(scope_ref.encode("utf-8")).hexdigest()
        work = _owned_path(self.root, scope)
        work.mkdir(parents=True, exist_ok=True)
        _owned_path(self.root, scope)
        lock = work / ".execute.lock"
        try:
            descriptor = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError as exc:
            raise HubRuntimeError("data_chart.execution_busy", "This chart run is busy or has an unconfirmed interrupted operation. Inspect the original receipt before recovery; do not replay it in a new run.") from exc
        try:
            now = self._clock_ms()
            registry = ChartSourceRegistry(work, scope_ref, now_ms=now, create=True)
            if external_image_sink is not None and registry.state["retired"]:
                with self._external_source_lock:
                    lifecycle = ExternalChartSourceLifecycle(work)
                if lifecycle.state is not None and execution_id in lifecycle.state["pending"]:
                    registry.reopen_external(now_ms=now, action=arguments[key].get("action"),
                                             session=arguments[key].get("session"))
            registry.require_unchanged()
            fingerprint = sha256(payload).hexdigest()
            confirmed = registry.resume_completed(execution_id, fingerprint)
            if confirmed is not None:
                self._attach_images(confirmed, work, registry, execution_id, external_image_sink)
                return confirmed
            environment = {name: value for name, value in os.environ.items()
                           if name.upper() in {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC"}}
            temporary = _owned_path(work, "temporary")
            temporary.mkdir(exist_ok=True)
            render_scratch = _owned_path(self.root, ".toolkit-scratch")
            try:
                render_scratch.mkdir(exist_ok=True)
            except FileExistsError:
                raise HubRuntimeError("data_chart.unsafe_path", "The chart scratch path is not an owned directory.") from None
            _owned_path(self.root, ".toolkit-scratch")
            environment.update({
                "TEMP": str(temporary), "TMP": str(temporary),
                "CHART_TOOLKIT_DATA_ROOT": str(work),
                "CHART_TOOLKIT_RENDER_SCRATCH_ROOT": str(render_scratch),
                "CHART_TOOLKIT_RENDERER": str(self.runtime.renderer),
                "CHART_TOOLKIT_PROGRAM_ROOT": str(self.runtime.program_root),
                "ARCHIFY_UPDATE_CHECK_DISABLED": "1",
            })
            mutable_sources = ["disclosure.jsonl"] if operation == "design_stage" else []
            document_source = None
            if operation == 'render' and arguments[key].get('type') in DOCUMENT_TYPES:
                sources = _owned_path(work, 'sources')
                sources.mkdir(exist_ok=True)
                relative_source = f'sources/{fingerprint}.json'
                source = _owned_path(work, relative_source)
                if source.exists():
                    if relative_source not in registry.state['files'] or source.read_bytes() != payload:
                        raise HubRuntimeError('data_chart.source_conflict', 'The original document source changed outside its producer.')
                else:
                    with source.open('xb') as stream:
                        stream.write(payload)
                document_source = relative_source
            session = arguments[key].get("session")
            if (operation == "design_stage" and isinstance(session, str)
                    and re.fullmatch(r"[a-z][a-z0-9_-]{0,63}", session) is not None):
                mutable_sources.append(f"sessions/{session}.json")
            # Only exact fixed-tool paths created under this producer are
            # inventoried. Historical unregistered files remain protected.
            mutable_sources = [relative for relative in mutable_sources if (
                relative in registry.state["files"] or not _owned_path(work, relative).exists())]
            if document_source is not None:
                mutable_sources.append(document_source)
            operation_token = registry.begin_execution(execution_id, fingerprint)
            try:
                result = self.runner.run(
                    [str(self.runtime.renderer), "--tool-host"], cwd=work,
                    timeout_seconds=600, output_limit_bytes=MAX_OUTPUT_BYTES,
                    cancellation_check=cancellation_check, environment=environment,
                    environment_mode="replace", input_bytes=payload,
                )
            except HubRuntimeError as exc:
                if exc.code not in _PROCESS_FAILURES:
                    raise
                details = {}
                if isinstance(outcome := exc.details.get("outcome"), str) and outcome in {
                    "not_started", "launch_failed", "cancelled", "output_limit_exceeded", "timed_out", "io_incomplete",
                }:
                    details["outcome"] = outcome
                if type(exit_code := exc.details.get("exit_code")) is int and -(2**31) <= exit_code < 2**31:
                    details["exit_code"] = exit_code
                raise HubRuntimeError(exc.code, "The controlled chart process did not complete; inspect existing receipts before recovery and do not blindly replay.", details=details) from None
            finally:
                registry.observe_files(mutable_sources)
            if result.exit_code != 0:
                raise _renderer_failure(result)
            try:
                output = json.loads(result.stdout)
            except (TypeError, ValueError) as exc:
                raise HubRuntimeError("data_chart.invalid_result", "The chart renderer did not return a JSON object.") from exc
            if not isinstance(output, dict):
                raise HubRuntimeError("data_chart.invalid_result", "The chart renderer did not return a JSON object.")
            registry.completed(execution_id, fingerprint, output, operation_token=operation_token)
            self._attach_images(output, work, registry, execution_id, external_image_sink)
            return output
        finally:
            os.close(descriptor)
            lock.unlink()

    def _attach_images(self, output: dict[str, Any], work: Path, registry: ChartSourceRegistry,
                       execution_id: str | None,
                       external_image_sink: Callable[[Path, dict], None] | None = None) -> None:
        images = output.get("images", output.get("completed", []))
        if not isinstance(images, list) or len(images) > 14:
            raise HubRuntimeError("data_chart.invalid_result", "The chart image receipt is invalid.")
        attachments = []
        for item in images:
            if (not isinstance(item, dict) or not isinstance(item.get("png"), str)
                    or not isinstance(item.get("id"), str)
                    or re.fullmatch(r"[a-z][a-z0-9_-]{0,79}", item["id"]) is None):
                raise HubRuntimeError("data_chart.invalid_result", "The chart image reference is invalid.")
            png = _owned_path(work, item["png"])
            if png.suffix != ".png" or not png.is_file():
                raise HubRuntimeError("data_chart.missing_image", "The rendered chart image is missing.")
            record = registry.image(item["png"], item["id"], inspect_png(png), execution_id)
            receipt = item.get("receipt")
            if receipt is not None:
                if receipt != item["png"][:-4] + ".receipt.json":
                    raise HubRuntimeError("data_chart.invalid_result", "The chart image receipt does not match its source.")
                registry.observe_files([receipt])
            if external_image_sink is not None:
                external_image_sink(png, record)
                continue
            if self._materializer is not None and record["retention"] is None:
                record = self._materialize_image(registry, item["png"], record)
            attachments.append(record["attachment"])
        if attachments:
            output["_response_attachments"] = attachments
            output["delivery"] = (
                "仅已完成的图片交给原回复附件链，未确认送达；按recovery处理剩余项，不重画已完成项。"
                if output.get("status") == "failed" else
                "图片已交给原回复附件链，未确认送达；继续正文，不另调render或发送工具。"
            )

    def _materialize_image(self, registry: ChartSourceRegistry, relative: str,
                           record: dict[str, Any]) -> dict[str, Any]:
        attachment = record["attachment"]
        metadata = attachment["metadata"]
        parts = relative.split("/")
        if (len(parts) != 3 or parts[0] != "outputs" or parts[2] != record["chart_id"] + ".png"
                or re.fullmatch(r"[a-z][a-z0-9_-]{0,63}", parts[1]) is None):
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart source is outside the fixed producer output scope.")
        media_ref = {"version": 1, "media_id": attachment["attachment_id"][4:],
                     "sha256": metadata["sha256"], "byte_length": attachment["size_bytes"],
                     "mime_type": "image/png", "width": metadata["width"], "height": metadata["height"],
                     "animated": metadata["animated"]}
        request = {"version": 1, "request_id": record["request_id"], "attachment_id": attachment["attachment_id"],
                   "display_name": attachment["filename"], "media_ref": media_ref,
                   "producer": {"run_id": registry.run_id, "tool_execution_id": record["tool_execution_id"]},
                   "source": {"scope": registry.work.name, "relative_path": relative, "chart_id": record["chart_id"]}}
        result = self._materializer(request)
        ref = result.get("generated_chart_ref") if isinstance(result, dict) else None
        person_root = self.root.parent.parent
        if (not isinstance(result, dict) or set(result) != {"version", "generated_chart_ref", "local_path"}
                or type(result["version"]) is not int or result["version"] != 1
                or not isinstance(ref, dict) or set(ref) != {
                    "version", "owner", "person_id", "request_id", "snapshot_id", "attachment_id", "sha256"}
                or type(ref["version"]) is not int or ref["version"] != 1
                or ref["owner"] != "yichen.conversation.generated-chart.v1" or ref["person_id"] != person_root.name
                or not isinstance(ref["person_id"], str) or re.fullmatch(r"[0-9a-f]{64}", ref["person_id"]) is None
                or ref["request_id"] != record["request_id"] or ref["attachment_id"] != attachment["attachment_id"]
                or ref["sha256"] != metadata["sha256"] or not isinstance(ref["snapshot_id"], str)
                or re.fullmatch(r"[0-9a-f]{32}", ref["snapshot_id"]) is None
                or not isinstance(result["local_path"], str)):
            raise HubRuntimeError("data_chart.source_receipt_invalid", "The native chart source receipt does not match its producer.")
        target = Path(result["local_path"])
        transfer_id = "transfer-" + sha256(
            f"{person_root.name}:{attachment['attachment_id']}:{metadata['sha256']}".encode("utf-8")).hexdigest()[:32]
        expected = person_root / "submitted-media" / f"{attachment['attachment_id']}--{transfer_id}--generated-chart.png"
        expected_snapshot = sha256(json.dumps([
            "yichen.conversation.generated-chart.v1", person_root.name, record["request_id"],
            attachment["attachment_id"], metadata["sha256"]], separators=(",", ":")).encode("utf-8")).hexdigest()[:32]
        _owned_path(person_root, expected.relative_to(person_root).as_posix())
        try:
            same_file = target.is_absolute() and os.path.samefile(target, expected)
        except OSError:
            same_file = False
        if not same_file or ref["snapshot_id"] != expected_snapshot:
            raise HubRuntimeError("data_chart.source_receipt_invalid", "The native chart source path does not match its owner.")
        # Rust canonical paths may carry Windows' long-path prefix. Only the
        # exact expected file is accepted, and that host-derived path is kept.
        target = expected
        frozen = inspect_png(target)
        if any(frozen[key] != metadata[key] for key in ("sha256", "width", "height", "animated")) or frozen["size_bytes"] != attachment["size_bytes"]:
            raise HubRuntimeError("data_chart.source_receipt_invalid", "The native chart bytes do not match their source.")
        attachment = {**attachment, "locators": [{"kind": "local_path", "value": str(target), "temporary": True}],
                      "metadata": {**metadata, "_native_generated_chart_v1": ref,
                                   "_native_generated_chart_producer_v1": request["producer"]}}
        attachment = AttachmentReference.model_validate(attachment).model_dump(mode="json")
        retention = {"version": 2, "kind": "generated_chart", "run_id": registry.run_id,
                     "tool_execution_id": record["tool_execution_id"], "request_id": record["request_id"],
                     "snapshot_id": ref["snapshot_id"], "attachment_id": attachment["attachment_id"],
                     "sha256": metadata["sha256"]}
        registry.materialized(relative, attachment, retention)
        return registry.state["images"][relative]
