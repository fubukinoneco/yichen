"""Private, message-scoped references to confirmed originals, never attachment copies."""

from base64 import b64encode
from dataclasses import dataclass, field
from hashlib import sha256
import os
from pathlib import Path
import re
from time import time_ns
from typing import Literal
from urllib.parse import unquote

from markdown_it import MarkdownIt
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import ConversationRequest, ObjectId
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, _regular, _signature, require_id

from .attachment_port import Preview, VisualPreview
from .attachments import ATTACHMENT_COPY_LIMIT, MAX_READ_BYTES
from .contracts import FrameworkError
from .engineering_files import ProjectFiles, comparison_path, safe_parts
from .engineering_tools import NOTE_ENGINEERING_OPERATIONS
from .owner import _BindingContext
from .storage import STORAGE_FAILURES, digest


LIST_OUTPUTS = "conversation.framework.engineering.originals.list"
REVEAL_OUTPUT = "conversation.framework.engineering.original.reveal"
OPEN_OUTPUT = "conversation.framework.engineering.original.open"
OPERATIONS = frozenset({LIST_OUTPUTS, REVEAL_OUTPUT, OPEN_OUTPUT})
ORIGINAL_ATTACHMENT_OPERATIONS = {
    "conversation.framework.attachment.preview": Preview,
    "conversation.framework.attachment.visual_preview": VisualPreview,
}
_MAX_LINKS = 16
_MAX_TEXT = 256 * 1024
# Older readers dispatch on kind before decoding their strict project-only payload.
_ADDITIONAL_NOTE = "original.additional-note.created"
_CREATED = frozenset({"original.created", _ADDITIONAL_NOTE})
_MARKDOWN = MarkdownIt("commonmark")
_UNSAFE_LABEL = re.compile(r"[/\\:\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]")


class _Anchor(BaseModel):
    model_config = ConfigDict(strict=True, extra="forbid")
    kind: Literal["tool", "message"]
    turn_id: ObjectId
    turn_epoch: ObjectId
    item_id: ObjectId


class _List(ConversationRequest):
    anchors: list[_Anchor] = Field(default_factory=list, max_length=96)


class _Reveal(ConversationRequest):
    output_ref: ObjectId


class _Open(_Reveal):
    # Supplied by the authenticated desktop ingress, not the renderer.
    admission_ref: ObjectId


class _Output(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    subject: str
    workspace: str
    project: ObjectId
    conversation: ObjectId
    owner_epoch: int
    turn_id: ObjectId
    turn_epoch: ObjectId
    tool_id: ObjectId
    grant_ref: str
    root_path: Path
    root_identity: tuple[int, int]
    relative: Path
    proof: tuple[int, int, int, int]
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    additional_note_operation: Literal["convert", "export"] | None = None

    @property
    def scope(self):
        return self.subject, self.workspace, self.project, self.conversation, self.owner_epoch


def _scope(actor, project, session):
    return actor.subject_id, actor.workspace_id, project.project_id, session.conversation_id, session.owner_epoch


def _key(kind, turn, epoch, item=""):
    return digest(["conversation.original.v1", kind, turn, epoch, item])[:32]


def _linked(text, sources):
    # Link syntax selects among existing proofs. Never open, resolve, or grant the link target.
    matched = []
    if "]" not in text or "[" not in text:
        return matched
    for block in _MARKDOWN.parse(text):
        for token in block.children or ():
            if token.type != "link_open" or token.info == "auto":
                continue
            href = token.attrGet("href") or ""
            if not href or len(href) > 12288 or any(char in href for char in "?#"):
                continue
            try:
                target = unquote(href, errors="strict")
                if target.replace("\\", "/").endswith(("/", "/.")):
                    continue
                if re.match(r"^/[a-zA-Z]:/", target):
                    target = target[1:]
                path = safe_parts(target)
            except (FrameworkError, UnicodeError, ValueError):
                continue
            matches = [ref for ref, entry in sources.items()
                       if comparison_path(entry.root_path / entry.relative) == path or entry.relative == path]
            if len(matches) == 1 and matches[0] not in matched:
                matched.append(matches[0])
                if len(matched) == _MAX_LINKS:
                    return matched
    return matched


@dataclass(slots=True)
class _Pending:
    turn: tuple[str, str]
    sources: dict[str, _Output] = field(default_factory=dict)
    notes: dict[str, str] = field(default_factory=dict)
    completed_notes: dict[str, str] = field(default_factory=dict)
    sequence: int = 0
    item: str | None = None
    channel: str | None = None
    parts: list[str] = field(default_factory=list)
    length: int = 0
    final: tuple[str, bool] | None = None

    def clear_item(self):
        self.item, self.parts, self.length = None, [], 0


class OriginalOutputs:
    def __init__(self, host, engineering):
        self.host = host
        self.engineering = engineering
        self._root = host.root / "original-output-refs"
        self._pending: dict[str, _Pending] = {}
        self._ledger: ConversationHistory | None = None

    def _store(self):
        if self._ledger is None:
            self._ledger = ConversationHistory(self._root)
        return self._ledger

    def _put(self, conversation, ref, kind, value):
        store = self._store()
        try:
            _regular(store.root / require_id(conversation), directory=True)
        except FileNotFoundError:
            store.create(conversation)
        sequence, incomplete, prior = store.locate(conversation, event_id=ref)
        if not incomplete and prior is None:
            store.append(conversation, event_id=ref, kind=kind, payload=value, expected_sequence=sequence)
            return True
        return not incomplete and prior is not None and prior["kind"] == kind and prior["payload"] == value

    def _get(self, conversation, refs):
        if not refs:
            return {}
        try:
            _regular(self._root / require_id(conversation), directory=True)
        except FileNotFoundError:
            return {}
        return {event["event_id"]: event for event in self._store().events_by_id(conversation, tuple(refs))}

    @staticmethod
    def _project_grants(context, project):
        # Logical conversations already own an internal project grant. This
        # never promotes additional, borrowed, or command-only directories.
        return set(context.scope.directory_grant_refs).intersection(grant.grant_ref for grant in project.directory_grants())

    def _original_grants(self, context, project, session, *, include_additional=True):
        grants = dict.fromkeys(self._project_grants(context, project), "project")
        if not include_additional or not session.additional_directories:
            return grants
        try:
            additional = self.host._additional_directory_refs(context, access="write")
        except (FrameworkError, *STORAGE_FAILURES):
            # An unavailable extra grant cannot authorize a reference or affect project proofs.
            return grants
        return dict.fromkeys(additional, "additional") | grants

    def record_created(self, context, turn_id, attempt, root, relative, proof, sha256, *, note_operation=None):
        if os.name != "nt" or not self.host._local_host_command_context(context):
            return
        if _UNSAFE_LABEL.search(relative.name):
            return
        with self.host._guard:
            try:
                project, session = self.engineering._assert_current(context, turn_id)
                actor = context.actor
                if (project.workspace_id != actor.workspace_id or project.owner_id != actor.subject_id
                        or session.owner_id != actor.subject_id):
                    return
                grants = self._original_grants(context, project, session, include_additional=note_operation in {"convert", "export"})
                grant = grants.get(root.ref)
                if grant is None or (grant == "additional" and root.scope_version is not None):
                    return
                spans = [span for span in self.host._history.open_timing(context.history_id) if span["kind"] == "tool"
                         and "lane_agent_uid" not in span and span["turn_id"] == turn_id and "attempt-" + span["tool_attempt_id"] == attempt]
                if len(spans) != 1:
                    return
                span = spans[0]
                output = _Output(subject=actor.subject_id, workspace=actor.workspace_id, project=project.project_id,
                    conversation=session.conversation_id, owner_epoch=session.owner_epoch, turn_id=turn_id,
                    turn_epoch=span["turn_epoch"], tool_id=span["tool_effect_id"], grant_ref=root.ref, root_path=root.path,
                    root_identity=root.identity, relative=relative, proof=proof, sha256=sha256,
                    additional_note_operation=note_operation if grant == "additional" else None)
                ref = _key("tool", turn_id, output.turn_epoch, output.tool_id)
                kind = _ADDITIONAL_NOTE if grant == "additional" else "original.created"
                if not self._put(output.conversation, ref, kind, output.model_dump(mode="json", exclude_none=True)):
                    return
                turn = (turn_id, output.turn_epoch)
                pending = self._pending.get(output.conversation)
                if pending is None or pending.turn != turn:
                    self._pending[output.conversation] = pending = _Pending(turn)
                pending.sources[ref] = output
                if note_operation in {"convert", "export"}:
                    pending.notes[ref] = note_operation
            except (FrameworkError, ValueError, *STORAGE_FAILURES):
                # The file effect has committed. A missing optional proof must not trigger a retry.
                return

    def _turn(self, context, payload):
        pending = self._pending.get(context.history_id)
        if (pending is not None and pending.turn == (payload.get("turn_id"), payload.get("turn_epoch"))
                and self.host._local_host_command_context(context)):
            return pending
        return None

    def observe(self, context, sequence, kind, payload):
        pending = self._turn(context, payload)
        if pending is None or sequence <= pending.sequence:
            return
        pending.sequence = sequence
        state = payload.get("state")
        if kind == "turn.state" and state in {"completed", "failed", "interrupted", "unknown"}:
            self._pending.pop(context.history_id, None)
            return
        if kind == "tool.state" and state == "completed" and pending.notes:
            effect_id, descriptor = payload.get("effect_id"), payload.get("descriptor_ref")
            if isinstance(effect_id, str) and isinstance(descriptor, str):
                ref = _key("tool", *pending.turn, effect_id)
                operation = pending.notes.get(ref)
                if operation is not None and NOTE_ENGINEERING_OPERATIONS.get(descriptor) == operation:
                    pending.completed_notes[ref] = operation
        if (kind == "turn.state" and state in {"waiting_tool", "waiting_model", "cancelling"}
                or kind in {"tool.state", "rollout.exchange"}
                or kind in {"item.started", "item.completed"} and payload.get("item_type") in {"user_message", "tool_call", "tool_result"}):
            pending.clear_item()
            pending.final = None
        if kind != "item.completed" or payload.get("item_type") != "assistant_message":
            return
        uid, channel, part = payload["item_id"], payload.get("channel"), payload.get("part_index", 0)
        if channel in (None, "final_answer"):
            pending.final = None
        if part == 0:
            pending.clear_item()
            pending.item, pending.channel = uid, channel
        text = payload.get("text")
        if (pending.item != uid or pending.channel != channel or part != len(pending.parts) or not isinstance(text, str)
                or pending.length + len(text) > _MAX_TEXT):
            pending.clear_item()
            return
        pending.parts.append(text)
        pending.length += len(text)
        if payload.get("complete", True):
            try:
                refs = _linked("".join(pending.parts), pending.sources)
                has_links = bool(refs and self._put(context.history_id, _key("message", *pending.turn, uid),
                                                    "original.links", {"refs": refs}))
                if channel in (None, "final_answer"):
                    pending.final = uid, has_links
            except (FrameworkError, RecursionError, ValueError, *STORAGE_FAILURES):
                pass
            finally:
                pending.clear_item()

    def prepare_final(self, context, event_id, payload):
        pending = self._turn(context, payload)
        if pending is not None and pending.final is not None and not payload.get("code"):
            item_id, has_links = pending.final
            if payload.get("final_item_id", item_id) != item_id:
                return
            # A conversion feeding a successful export is intermediate, not a
            # second final deliverable unless the reply explicitly links it.
            edition = "export" if "export" in pending.completed_notes.values() else "convert"
            note_refs = [ref for ref, operation in pending.completed_notes.items() if operation == edition][:_MAX_LINKS]
            if not has_links and not note_refs:
                return
            # Write before terminal publication. Reads also verify this precise terminal event,
            # so a crash on either side can never promote an interrupted or unrelated reply.
            try:
                self._put(context.history_id, _key("final", *pending.turn), "original.final",
                          {"item_id": item_id, "terminal": event_id, **({"note_refs": note_refs} if note_refs else {})})
            except (ValueError, *STORAGE_FAILURES):
                pass

    def forget(self, conversation_id):
        with self.host._guard:
            self._pending.pop(conversation_id, None)
            try:
                _regular(self._root / require_id(conversation_id), directory=True)
            except FileNotFoundError:
                return
            self._store().delete_records(conversation_id)

    def close(self):
        if self._ledger is not None:
            self._ledger.close()

    def _context(self, actor, request):
        host = self.host
        if not actor.core_admin or host._request_actor() is not actor:
            raise FrameworkError("engineering_original_denied")
        host._open()
        project, session = host._session(actor, request.project_id, request.conversation_id, "send")
        agent = host._agents.owner_record(session.agent_uid)
        if (project.workspace_id != actor.workspace_id or project.owner_id != actor.subject_id
                or session.owner_id != actor.subject_id or agent is None or agent.manager_uid is not None
                or agent.owner_epoch != session.owner_epoch):
            raise FrameworkError("engineering_original_denied")
        context = _BindingContext(actor, host._scope(actor, project, session), agent.uid,
                                  host._permission_stamp(actor, project, session), (), (), agent.uid, agent.owner_epoch)
        return project, session, context

    def dispatch(self, operation, payload):
        try:
            request = {LIST_OUTPUTS: _List, REVEAL_OUTPUT: _Reveal, OPEN_OUTPUT: _Open}[operation].model_validate(payload)
        except ValidationError as error:
            raise FrameworkError("engineering_original_request_invalid") from error
        actor = self.host._actor()
        with self.host._guard:
            project, session, context = self._context(actor, request)
            scope = _scope(actor, project, session)
            grants = self._original_grants(context, project, session)
            try:
                if operation == LIST_OUTPUTS:
                    return {"outputs": self._list(session.conversation_id, request.anchors, scope, grants, context)}
                entry = self._require_source(session.conversation_id, request.output_ref, scope, grants)
            except (ValueError, *STORAGE_FAILURES) as error:
                raise FrameworkError("engineering_original_unavailable") from error
            return self._desktop_action(entry, context, request)

    def _require_source(self, conversation, ref, scope, grants):
        entry = self._source(self._get(conversation, [ref]).get(ref), scope, grants)
        if entry is None:
            raise FrameworkError("engineering_original_denied")
        return entry

    def attachment(self, operation, payload):
        try:
            request = ORIGINAL_ATTACHMENT_OPERATIONS[operation].model_validate({
                key: value for key, value in payload.items() if key != "original"
            })
        except ValidationError as error:
            raise FrameworkError("engineering_original_request_invalid") from error
        actor = self.host._actor()
        with self.host._guard:
            project, session, context = self._context(actor, request)
            grants = self._original_grants(context, project, session)
            try:
                entry = self._require_source(session.conversation_id, request.attachment_id, _scope(actor, project, session), grants)
            except (ValueError, *STORAGE_FAILURES) as error:
                raise FrameworkError("engineering_original_unavailable") from error
            size = entry.proof[2]
            if isinstance(request, VisualPreview):
                offset, limit = request.offset, MAX_READ_BYTES
                if (offset >= size or offset % MAX_READ_BYTES != 0
                        or request.expected_sha256 != (entry.sha256 if offset else None)):
                    raise FrameworkError("engineering_original_request_invalid")
            else:
                offset, limit = 0, request.max_bytes
            try:
                files = self._files(entry, context)
                content = files._read(files.path, lambda handle, size: self._capture(entry, handle, size, offset, limit))
            except (FrameworkError, *STORAGE_FAILURES) as error:
                raise FrameworkError("engineering_original_unavailable") from error
        if isinstance(request, Preview):
            return {"attachment_id": request.attachment_id, "bytes_base64": b64encode(content).decode(),
                    "truncated": size > len(content)}
        return {"attachment_id": request.attachment_id, "offset": offset, "size_bytes": size,
                "sha256": entry.sha256, "bytes_base64": b64encode(content).decode()}

    @staticmethod
    def _capture(entry, handle, size, offset, limit):
        if size > ATTACHMENT_COPY_LIMIT or _signature(os.fstat(handle.fileno())) != entry.proof:
            raise FrameworkError("engineering_original_unavailable")
        checksum, content = sha256(), b""
        for start in range(0, size, MAX_READ_BYTES):
            length = min(MAX_READ_BYTES, size - start)
            chunk = handle.read(length)
            if len(chunk) != length:
                raise FrameworkError("engineering_original_unavailable")
            checksum.update(chunk)
            if start == offset:
                content = chunk[:limit]
        if handle.read(1) or checksum.hexdigest() != entry.sha256:
            raise FrameworkError("engineering_original_unavailable")
        return content

    @staticmethod
    def _source(event, scope, grants):
        if event is None or event["kind"] not in _CREATED:
            return None
        try:
            entry = _Output.model_validate(event["payload"])
        except ValidationError:
            return None
        additional = event["kind"] == _ADDITIONAL_NOTE
        if additional != (entry.additional_note_operation is not None):
            return None
        kind = "additional" if additional else "project"
        if (entry.scope == scope and grants.get(entry.grant_ref) == kind and 0 <= entry.proof[2] <= ATTACHMENT_COPY_LIMIT
                and not entry.relative.is_absolute()
                and safe_parts(entry.relative.as_posix()) == entry.relative and not _UNSAFE_LABEL.search(entry.relative.name)
                and event["event_id"] == _key("tool", entry.turn_id, entry.turn_epoch, entry.tool_id)):
            return entry
        return None

    def _list(self, conversation, anchors, scope, grants, context):
        if not anchors or not grants:
            return []
        keys = [_key(a.kind, a.turn_id, a.turn_epoch, a.item_id) for a in anchors]
        finals = [_key("final", a.turn_id, a.turn_epoch) for a in anchors]
        if len(set(keys)) != len(keys):
            raise FrameworkError("engineering_original_request_invalid")
        found = self._get(conversation, set(keys + finals))
        refs_by_anchor, bindings = [], []
        for key, final in zip(keys, finals, strict=True):
            event = found.get(key)
            refs = [key] if event and event["kind"] in _CREATED else (
                event["payload"]["refs"] if event and event["kind"] == "original.links" else [])
            refs_by_anchor.append(refs)
            binding = found[final] if final in found and found[final]["kind"] == "original.final" else None
            bindings.append(binding["payload"] if binding else {})
        terminals = {binding["terminal"] for anchor, binding in zip(anchors, bindings, strict=True)
                     if anchor.kind == "message" and binding.get("item_id") == anchor.item_id}
        states = {e["event_id"]: e for e in self.host._history.events_by_id(conversation, tuple(terminals))} if terminals else {}
        deliveries = []
        for index, (anchor, binding) in enumerate(zip(anchors, bindings, strict=True)):
            event = states.get(binding.get("terminal"))
            delivered = bool(anchor.kind == "message" and binding.get("item_id") == anchor.item_id and event
                and event["kind"] == "turn.state" and event["payload"].get("state") == "completed"
                and not event["payload"].get("code") and event["payload"].get("final_item_id", anchor.item_id) == anchor.item_id
                and (event["payload"].get("turn_id"), event["payload"].get("turn_epoch")) == (anchor.turn_id, anchor.turn_epoch))
            deliveries.append(delivered)
            if delivered and "note_refs" in binding:
                refs_by_anchor[index] = list(dict.fromkeys([*binding["note_refs"], *refs_by_anchor[index]]))[:_MAX_LINKS]
        refs = {ref for group in refs_by_anchor for ref in group}
        found.update(self._get(conversation, refs.difference(found)))
        sources = {}
        for ref in refs:
            entry = self._source(found.get(ref), scope, grants)
            if entry is None:
                continue
            if entry.additional_note_operation is not None:
                # Hide stale extra-directory cards. Native actions and byte reads
                # still verify the content digest at the point of use.
                try:
                    with self._files(entry, context).pin_created_original(entry.proof):
                        pass
                except (FrameworkError, *STORAGE_FAILURES):
                    continue
            sources[ref] = entry
        rows = []
        for index, (anchor, refs, delivered) in enumerate(zip(anchors, refs_by_anchor, deliveries, strict=True)):
            for ref in refs:
                entry = sources.get(ref)
                if entry is not None and (entry.turn_id, entry.turn_epoch) == (anchor.turn_id, anchor.turn_epoch):
                    rows.append({"anchor": index, "delivery": delivered, "output_ref": ref,
                                 "display_name": entry.relative.name, "size_bytes": entry.proof[2]})
        return rows

    def _files(self, entry, context):
        engineering = self.engineering
        access = "write" if entry.additional_note_operation is not None else "read"
        roots, other_projects, ancestor = engineering._projects(context, access=access)
        root = next((root for root in roots if root.ref == entry.grant_ref), None)
        if root is None or (root.path, root.identity) != (entry.root_path, entry.root_identity):
            raise FrameworkError("engineering_original_unavailable")
        engineering._local(root.path)
        blocked = engineering._blocked_paths(other_projects, ancestor, root)
        engineering._protect(root.path / entry.relative, grant=root, other_projects=blocked)
        return ProjectFiles(root.path, root_identity=root.identity, relative=entry.relative,
                            assert_current=lambda: engineering._assert_current(context),
                            protect=lambda path: engineering._protect(path, grant=root, other_projects=blocked))

    def _desktop_action(self, entry, context, request):
        opening = isinstance(request, _Open)
        action = "open" if opening else "reveal"
        unknown = "engineering_original_" + action + "_unknown"
        try:
            files = self._files(entry, context)
            with files.pin_created_original(entry.proof):
                original = {
                    "project_root": str(files.root), "relative_file": entry.relative.as_posix(),
                    "size_bytes": entry.proof[2], "sha256": entry.sha256,
                    "expires_at_unix_ms": time_ns() // 1_000_000 + 3000,
                }
                # Only the native callback sees the pinned original. An open
                # also consumes the one-use admission for this specific click.
                wire = ({"target": request.model_dump(exclude={"admission_ref"}),
                         "admission_ref": request.admission_ref, "original": original} if opening else original)
                result = self.host._native_request("engineering.original." + action, wire, timeout=5.0)
        except SidecarHostGatewayError as error:
            raise FrameworkError(unknown) from error
        except (FrameworkError, *STORAGE_FAILURES) as error:
            raise FrameworkError("engineering_original_unavailable") from error
        if result == {"status": "dispatched"}:
            return result
        if result == {"status": "unavailable"}:
            raise FrameworkError("engineering_original_unavailable")
        raise FrameworkError(unknown)
