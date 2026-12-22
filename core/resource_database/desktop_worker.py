"""Private stdio resource owner worker; no network listener, model or identity runtime."""

from __future__ import annotations

import json
import logging
import re
import stat
import sys
from concurrent.futures import ThreadPoolExecutor
from itertools import count
from pathlib import Path
from queue import Empty, Queue
from threading import Event, Lock

from jsonschema import Draft202012Validator

from core.yichen_llm_workbench.ocr import OCR_TASK_START_OPERATION

from .db_collections import COLLECTION_COMMANDS, DatabaseCollections
from .db_material_common import MaterialError
from .db_ocr import RECOVER_OPERATION
from .db_ocr_document import EXTERNAL as OCR_EXTERNAL, READ as OCR_READ, ocr_declaration
from .db_slice import DATABASE_SLICE_FRAMEWORK
from .db_slice_tool import EXTERNAL, FEATURES, READ, SliceInputError, tool_declaration
from .index import PUBLIC_COMMANDS, DatabaseIndex
from .local_material import KnowledgeMaterialReader
from .publication import DatabaseIndexError, valid_sha256
from .settings import load_database_settings, save_database_settings
from .storage import ordinary
from .task_receipt import refused_submission


_FRAME_BYTES = 16 * 1024 * 1024
_CALL_TIMEOUT = 30.0
_INVALID = "resource_manager.invalid_arguments"
_OFFLINE = "resource.index_workspace.worker_unavailable"
_CODE = re.compile(r"[a-z0-9_.-]{4,160}\Z")
_LOG = logging.getLogger(__name__)


def _fault(exc):
    code = getattr(exc, "code", None)
    if isinstance(code, str) and _CODE.fullmatch(code):
        return code if "." in code else "resource_manager." + code
    return "resource_manager.database_operation_failed"


def _read_frame(source):
    raw = source.readline(_FRAME_BYTES + 1)
    if not raw:
        return None
    if len(raw) > _FRAME_BYTES or not raw.endswith(b"\n"):
        raise ValueError("invalid database worker frame size")
    frame = json.loads(raw)
    if not isinstance(frame, dict):
        raise ValueError("invalid database worker frame")
    return frame


class HostChannel:
    def __init__(self, sink):
        self._sink = sink
        self._writer = Lock()
        self._pending_lock = Lock()
        self._pending = {}
        self._requests = count(1)
        self._closed = Event()

    def send(self, frame):
        encoded = (json.dumps(frame, ensure_ascii=False, separators=(",", ":"), allow_nan=False) + "\n").encode("utf-8")
        if len(encoded) > _FRAME_BYTES:
            raise DatabaseIndexError("resource_manager.database_message_too_large")
        with self._writer:
            if self._closed.is_set():
                raise DatabaseIndexError(_OFFLINE)
            self._sink.write(encoded)
            self._sink.flush()

    def call(self, operation, args, *, timeout=_CALL_TIMEOUT):
        with self._pending_lock:
            if self._closed.is_set():
                raise DatabaseIndexError(_OFFLINE)
            identifier = next(self._requests)
            answer = self._pending[identifier] = Queue(maxsize=1)
        try:
            self.send({"type": "host", "id": identifier, "operation": operation, "args": args})
            try:
                frame = answer.get(timeout=timeout)
            except Empty as error:
                raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True) from error
            if frame is None:
                raise DatabaseIndexError(_OFFLINE, outcome_unknown=True)
            if frame.get("ok") is not True:
                code = frame.get("code")
                raise DatabaseIndexError(code if isinstance(code, str) and _CODE.fullmatch(code) else _OFFLINE)
            if "result" not in frame:
                raise DatabaseIndexError(_OFFLINE, outcome_unknown=True)
            return frame["result"]
        finally:
            with self._pending_lock:
                self._pending.pop(identifier, None)

    def deliver(self, frame):
        identifier = frame.get("id")
        if type(identifier) is not int:
            raise ValueError("missing host response ID")
        with self._pending_lock:
            answer = self._pending.pop(identifier, None)
            if answer is not None:
                answer.put_nowait(frame)

    def close(self):
        self._closed.set()
        with self._pending_lock:
            for answer in self._pending.values():
                answer.put_nowait(None)
            self._pending.clear()


class DesktopWorkbenchPort:
    """Bind only native-authorized callbacks to the one original live worksheet."""

    def __init__(self, channel, root):
        self._channel = channel
        self._root = root
        self._worksheets = {}
        self._lock = Lock()
        self._spec = tool_declaration()
        self._ocr_spec = ocr_declaration()
        self._validate = {
            is_ocr: {tool["handler_ref"]: Draft202012Validator(tool["argument_schema"])
                     for package in spec["packages"] for tool in package["tools"]}
            for is_ocr, spec in ((False, self._spec), (True, self._ocr_spec))
        }

    @property
    def runtime_instance_ref(self):
        value = self._channel.call("runtime_instance_ref", {})["runtime_instance_ref"]
        if not isinstance(value, str) or not value:
            raise DatabaseIndexError("resource_manager.database_slice_original_runtime_unavailable")
        return value

    def require_database_slice_submit(self):
        preflight = self._channel.call("database_slice_require", {})
        interrupted = preflight.get("interrupted_originals", {})
        current = preflight.get("runtime_instance_ref")
        if not isinstance(interrupted, dict) or not isinstance(current, str) or not current:
            return
        # Retire only callbacks tied to a native interruption proof. The original
        # receipt still records an unknown effect, not a successful ACK or return.
        with self._lock:
            for external, runtime in interrupted.items():
                original = self._worksheets.get(external)
                if original is not None and original[0] == runtime and runtime != current:
                    del self._worksheets[external]

    def database_slice_task(self, task, *, external_task_ref, worksheet=None, runtime_instance_ref=None):
        allowed = {feature.replace("terminal_report", "terminal-report") for feature in FEATURES}
        external = external_task_ref
        if (task.get("operation") not in allowed or not isinstance(external, str)
                or not (EXTERNAL.fullmatch(external) or OCR_EXTERNAL.fullmatch(external))):
            raise DatabaseIndexError("resource_manager.database_slice_request_invalid")
        wrapper = {"external_task_ref": external, "task": task}
        if worksheet is not None:
            if (not isinstance(runtime_instance_ref, str) or not runtime_instance_ref
                    or task["operation"] != "llm.task.submit" or task.get("caller_idempotency_key") != external
                    or task.get("external_task_ref") != external):
                raise DatabaseIndexError("resource_manager.database_slice_request_invalid")
            wrapper["runtime_instance_ref"] = runtime_instance_ref
            try:
                wrapper["material_ref"] = worksheet.material.relative_to(self._root).as_posix()
            except ValueError as error:
                raise DatabaseIndexError("resource_manager.database_slice_request_invalid") from error
            with self._lock:
                if external in self._worksheets:
                    raise DatabaseIndexError("resource_manager.database_slice_request_invalid")
                self._worksheets[external] = (runtime_instance_ref, worksheet)
        elif task["operation"] == "llm.task.submit" or runtime_instance_ref is not None:
            raise DatabaseIndexError("resource_manager.database_slice_request_invalid")
        try:
            reply = self._channel.call("database_slice_task", wrapper)
        except DatabaseIndexError as error:
            if worksheet is not None and refused_submission(error.code) and not error.outcome_unknown:
                with self._lock:
                    self._worksheets.pop(external, None)
            raise
        if worksheet is not None and reply.get("admitted") is False and reply.get("execution_ref") is None:
            with self._lock:
                self._worksheets.pop(external, None)
        return reply

    def database_slice_tool_status(self, external):
        result = self._channel.call("database_slice_tool_status", {"external_task_ref": external})
        if result.get("released") is True:
            with self._lock:
                self._worksheets.pop(external, None)
        return result

    def _ocr_task(self, operation, request, *, original_task_id=None):
        if operation in {OCR_TASK_START_OPERATION, RECOVER_OPERATION}:
            try:
                relative = Path(request["input_path"]).relative_to(self._root)
                if (len(relative.parts) != 6 or relative.parts[0] != "work" or relative.parts[2] != "pdf"
                        or not valid_sha256(relative.parts[1]) or not valid_sha256(relative.parts[3])
                        or relative.parts[4] != "material"
                        or not re.fullmatch(r"ocr-page-[1-9][0-9]*-[A-Za-z0-9_-]+\.png", relative.name)):
                    raise ValueError("unexpected OCR page locator")
            except (KeyError, TypeError, ValueError) as error:
                raise DatabaseIndexError("resource_manager.database_ocr_input_invalid") from error
            request = request | {"input_path": relative.as_posix()}
        payload = {"operation": operation, "request": request}
        if original_task_id is not None:
            payload["original_task_id"] = original_task_id
        # The native port has a 60-second START deadline; do not manufacture
        # an earlier unknown receipt by using the ordinary 30-second callback.
        return self._channel.call("ocr_task", payload, timeout=75.0)

    def ocr_task(self, operation, request):
        return self._ocr_task(operation, request)

    def local_ocr_enabled(self):
        route = self._channel.call("database_ocr_route", {})
        if not isinstance(route, dict) or type(route.get("enabled")) is not bool:
            raise DatabaseIndexError("resource.database_index.ocr_port_unavailable")
        return route["enabled"]

    def recover_ocr_task(self, request, *, task_id):
        return self._ocr_task(RECOVER_OPERATION, request, original_task_id=task_id)

    def declaration(self, *, ocr=False):
        return self._ocr_spec if ocr else self._spec

    @staticmethod
    def _validation_error(message, *, code="resource_manager.database_slice_tool_input"):
        return {"outcome": "validation_failed", "result": {"message": message, "code": code}, "written_bytes": 0}

    def execute(self, args):
        if args.keys() != {"external_task_ref", "handler", "arguments"}:
            raise DatabaseIndexError(_INVALID)
        external, handler, arguments = args["external_task_ref"], args["handler"], args["arguments"]
        if not isinstance(external, str) or not isinstance(handler, str):
            raise DatabaseIndexError(_INVALID)
        is_ocr = bool(OCR_EXTERNAL.fullmatch(external))
        if not is_ocr and not EXTERNAL.fullmatch(external):
            raise DatabaseIndexError(_INVALID)
        with self._lock:
            original = self._worksheets.get(external)
        if original is None:
            raise DatabaseIndexError("resource_manager.database_slice_draft_unavailable")
        _, worksheet = original
        check = self._validate[is_ocr].get(handler)
        if not isinstance(arguments, dict) or check is None or not check.is_valid(arguments):
            if is_ocr:
                return self._validation_error("请按当前页码读图或登记文字。", code="resource_manager.database_ocr_tool_input")
            return self._validation_error("工具参数与当前切片合同不符。")
        try:
            if handler in (READ, OCR_READ) and arguments.get("mode") == "image":
                result, attachment = worksheet.image(arguments)
                base = worksheet.material.relative_to(self._root)
                material_ref = {"relative_path": (base / attachment["relative_path"]).as_posix()}
                if "source_relative_path" in attachment:
                    material_ref["source_relative_path"] = (base / attachment["source_relative_path"]).as_posix()
                return {"outcome": "succeeded", "result": result, "written_bytes": 0,
                        "attachment": attachment | material_ref}
            result, written = worksheet.run(handler, arguments)
            return {"outcome": "succeeded", "result": result, "written_bytes": written}
        except SliceInputError as error:
            return self._validation_error(str(error))


class DesktopDatabaseWorker:
    def __init__(self, root, channel):
        self.channel = channel
        self.port = DesktopWorkbenchPort(channel, root)
        self.index = DatabaseIndex(root, channel, self.port, autostart=False)
        self.collections = DatabaseCollections(root, self.index)
        self.knowledge = KnowledgeMaterialReader(self.index)

    def dispatch(self, command, args):
        if command in PUBLIC_COMMANDS:
            return self.index.invoke(command, args)
        if command in COLLECTION_COMMANDS:
            return self.collections.invoke(command, args)
        if command == "database_settings_load" and not args:
            return load_database_settings(self.index.path)
        if command == "database_settings_save" and args.keys() == {"settings"}:
            return save_database_settings(self.index.path, args["settings"])
        if command == "database_settings_framework" and not args:
            return {"sections": [{"id": "slice", "text": DATABASE_SLICE_FRAMEWORK}]}
        if command == "database_slice_tool":
            return self.port.execute(args)
        if command == "database_slice_declaration" and not args:
            return self.port.declaration()
        if command == "database_ocr_declaration" and not args:
            return self.port.declaration(ocr=True)
        if command == "knowledge_local_items" and not args:
            return self.index.local_items()
        if command == "knowledge_prepare_document":
            return self.knowledge.prepare(args)
        if command == "knowledge_read_document":
            return self.knowledge.read(args)
        raise DatabaseIndexError(_INVALID)

    def answer(self, frame):
        identifier = frame["id"]
        try:
            result = self.dispatch(frame["command"], frame["args"])
            self.channel.send({"type": "result", "id": identifier, "ok": True, "result": result})
        except Exception as error:
            if not isinstance(error, (DatabaseIndexError, MaterialError, ValueError)):
                _LOG.exception("Resource database command could not complete")
            self.channel.send({"type": "result", "id": identifier, "ok": False, "code": _fault(error)})


def _serve(source, sink):
    init = _read_frame(source)
    if (not init or init.keys() != {"type", "root"} or init["type"] != "init" or not isinstance(init["root"], str)):
        raise ValueError("expected trusted init frame")
    root = Path(init["root"])
    if not root.is_absolute() or not stat.S_ISDIR(ordinary(root).st_mode):
        raise ValueError("expected the authenticated owner database root")
    root = root.resolve(strict=True)
    channel = HostChannel(sink)
    worker = DesktopDatabaseWorker(root, channel)
    with ThreadPoolExecutor(4, thread_name_prefix="resource-database-command") as commands, \
            ThreadPoolExecutor(1, thread_name_prefix="resource-database-draft") as drafts:
        try:
            channel.send({"type": "ready"})
            worker.index.worker.start()
            for frame in iter(lambda: _read_frame(source), None):
                if frame.get("type") == "result":
                    channel.deliver(frame)
                elif (frame.keys() == {"type", "id", "command", "args"} and frame["type"] == "command"
                      and type(frame["id"]) is int and 0 < frame["id"] < 1 << 64
                      and isinstance(frame["command"], str) and isinstance(frame["args"], dict)):
                    executor = drafts if frame["command"] in {
                        "database_slice_tool", "database_slice_declaration", "database_ocr_declaration"
                    } else commands
                    executor.submit(worker.answer, frame)
                else:
                    raise ValueError("invalid owner command frame")
        finally:
            worker.knowledge.close()
            channel.close()
            worker.index.close()


def main():
    try:
        _serve(sys.stdin.buffer, sys.stdout.buffer)
        return 0
    except (OSError, ValueError, RuntimeError):
        _LOG.exception("Resource database worker terminated")
        return 1
