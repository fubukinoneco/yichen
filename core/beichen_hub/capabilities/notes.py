"""Local note conversion with the existing Beichen file authority."""
from __future__ import annotations

import base64
from contextlib import contextmanager
from hashlib import sha256
from io import BytesIO
import os
from pathlib import Path
import stat
from tempfile import TemporaryDirectory
import time
from uuid import uuid4

from core.shared.note_preferences import NoteFormatPreference
from core.shared.note_skill_contract import NOTE_TOOLS_GROUP, NOTE_TOOL_DESCRIPTIONS, note_format, note_tool_schema
from core.shared.note_skill_documents import (
    MAX_NOTE_RESULT_BYTES, MAX_NOTE_SOURCE_BYTES, NoteToolError, copy_note_bytes,
    prepare_note_result, safe_source_name, validate_note_arguments,
)
from core.shared.windows_mxc_paths import pinned_directory

from ..capture_evidence import trusted_desktop_capture_scope
from ..contracts import (
    ActorKind,
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference,
    CapabilityDefinition, CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect,
    EventType, InteractionDecision, InteractionKind, InteractionResponsePayload, SessionScope, new_attachment_id, utc_now,
)
from ..contracts.capability import (
    MAX_TOOL_MODEL_ATTACHMENT_BYTES, NOTE_PAGE_IMAGE_DIGEST, ToolModelAttachment, canonical_json_hash,
)
from ..errors import HubRuntimeError
from ..historical_attachments import _not_transient
from ..note_input import NATIVE_NOTE_RANGE_BYTES, NATIVE_NOTE_SIGNATURE
from ..sequence_protocol.package_archive import read_owned_file
from .engineering.directory_access import validate_path_spelling
from .engineering.scope import EngineeringScopeResolver
from .execution_evidence import ToolExecutionOriginKind
from .provider import CapabilityHandlerResult, CapabilityRegistration


_MAX_EXPORT_ATTACHMENT_BYTES = 64 * 1024 * 1024  # Native conversation file limit.
_EXPORT_MIME = {
    "docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "ycnote": "application/vnd.yichen.notebook+json",
}


def _signature(info):
    # Windows fstat and path stat disagree on creation time for a written file.
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def _error(code, message, *, published=False):
    return HubRuntimeError(code, message, details={
        "disposition": "unknown" if published else "no_effect",
        "resource_effect_started": published,
    })


@contextmanager
def _hold_parent(path, resolver):
    if os.name == "nt":
        with pinned_directory(path) as verify:
            yield verify, None
        return
    resolver._validate_existing_chain(path, Path(path.anchor))
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(path, flags)
    try:
        proof = os.fstat(fd)

        def verify():
            resolver._validate_existing_chain(path, Path(path.anchor))
            if not os.path.samestat(proof, path.stat(follow_symlinks=False)):
                raise NoteToolError("note_directory_changed")

        verify()
        yield verify, fd
    finally:
        os.close(fd)


class _NoteHandler:
    def __init__(self, provider, operation, definition):
        self.provider, self.operation, self.definition = provider, operation, definition

    def execute(self, arguments, context):
        return self.provider.execute(self.operation, self.definition, arguments, context)

    def evaluate(self, request, definition, context):
        if self.operation != "set_default":
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        try:
            authority = self.provider.resolver.directory_access.require_authority(context, write=True)
            scope = _preference_scope(context, authority)
            if scope is None or self.provider.preferences.get(scope).revision != request.arguments["expected_revision"]:
                raise ValueError("note_preference_denied")
        except (HubRuntimeError, OSError, ValueError):
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY,
                code="note_preference_denied", message="Read the current preference in the original native local conversation.")
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code="note_preference_confirmation", message="Saving a note format default requires native confirmation.",
            confirmation_subject=f"今后本北辰用户和工作区的笔记成稿默认格式：{request.arguments['format']}")


def _event_scope(event):
    if (event is None or event.source.adapter != "native_frontend" or event.source.instance_id != "native-default"
            or event.source.module_id != "native.interaction.main" or event.actor.kind != ActorKind.USER
            or event.session.scope != SessionScope.DIRECT or not event.direct_user_interaction):
        return None
    raw = event.source.metadata.get("beichen_trusted_host_scope")
    scope = trusted_desktop_capture_scope(raw)
    source = event.source.metadata.get("source")
    source_metadata = source.get("metadata") if isinstance(source, dict) else None
    if (scope is None or raw["principal_id"] != event.actor.external_id
            or raw["desktop_session_id"] != event.session.session_id
            or not isinstance(source_metadata, dict) or source_metadata.get("workspace_id") != scope[1]):
        return None
    return *scope, raw["principal_id"], raw["desktop_session_id"]


def _preference_scope(context, authority):
    event = getattr(context, "root_event", None)
    trusted = _event_scope(event)
    if (trusted is not None and event.event_type == EventType.MESSAGE and event.event_id == context.event_id
            and event.actor == context.actor and event.source == context.source and event.session == context.session):
        return authority["actor_person_id"], trusted[1]
    return None


def _native_note_caller(context):
    root, trigger = context.root_event, context.trigger_event or context.root_event
    scope = _event_scope(root)
    if (scope is None or _event_scope(trigger) != scope or root.event_type != EventType.MESSAGE
            or root.event_id != context.event_id or root.actor != context.actor
            or root.source != context.source or root.session != context.session
            or context.current_execution_id is None
            or context.execution_caller_binding().origin_kind != ToolExecutionOriginKind.MODEL):
        return None
    return root


def _native_note_reply(context):
    root = _native_note_caller(context)
    target = context.reply_target
    return (root is not None and target is not None and target == root.reply_target
            and (target.adapter, target.instance_id) == (root.source.adapter, root.source.instance_id)
            and target.address.get("session_id") == root.session.session_id)


def _native_confirmation(context, definition, arguments):
    grant, trigger = context.confirmation_grant, context.trigger_event
    request = context.current_execution_request
    if (grant is None or grant.expires_at is None or grant.expires_at <= utc_now()
            or context.automatic_confirmation_approved or trigger is None
            or trigger.event_type != EventType.INTERACTION_RESPONSE
            or _event_scope(trigger) != _event_scope(context.root_event)
            or request is None or grant.session_id != context.session.session_id
            or grant.tool_call_id != request.tool_call_id or grant.capability_id != definition.capability_id
            or grant.arguments_hash != request.arguments_hash or grant.arguments_hash != canonical_json_hash(arguments)):
        return False
    payload = trigger.payload
    return (isinstance(payload, InteractionResponsePayload) and payload.interaction_kind == InteractionKind.CONFIRMATION
            and payload.decision == InteractionDecision.ACCEPTED and payload.run_id == context.run_id == grant.run_id
            and payload.interaction_id == grant.interaction_id)


class NoteCapabilityProvider:
    provider_id = "beichen.notes"

    def __init__(self, resolver, resource_policy, *, historical_inputs=None, page_cache=None,
                 model_image_max_bytes=MAX_TOOL_MODEL_ATTACHMENT_BYTES, response_artifact_root: Path | None = None):
        self.resolver = resolver
        self.resources = resource_policy
        self.historical_inputs = historical_inputs
        self.page_cache = page_cache
        self.model_image_max_bytes = min(model_image_max_bytes, MAX_TOOL_MODEL_ATTACHMENT_BYTES)
        self.response_artifact_root = response_artifact_root
        self._native_reader = None
        self.home_files = EngineeringScopeResolver(resolver.config, project_root=resolver.project_root,
                                                   directory_access=resolver.directory_access)
        home = resolver.project_root / resolver.config.managed_state_directory
        self.preferences = NoteFormatPreference(home, read=self._read_preference, write=self._write_preference)

    def bind_native_note_reader(self, reader):
        if not callable(reader) or self._native_reader is not None:
            raise ValueError("native note attachment reader must be bound once")
        self._native_reader = reader

    def _read_preference(self, path):
        self.resolver._validate_existing_chain(path, self.resolver.project_root)
        with _hold_parent(path.parent, self.resolver):
            before = path.stat(follow_symlinks=False)
            if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= 1024:
                raise OSError("note preference path invalid")
            with path.open("rb") as reader:
                opened = os.fstat(reader.fileno())
                if _signature(before) != _signature(opened):
                    raise OSError("note preference path changed")
                content = reader.read(1025)
                if len(content) != before.st_size or _signature(opened) != _signature(os.fstat(reader.fileno())):
                    raise OSError("note preference path changed")
                return content

    def _write_preference(self, path, content, *, create, commit):
        with _hold_parent(path.parent, self.resolver) as (verify, directory_fd):
            self.resolver._validate_existing_chain(path, self.resolver.project_root)
            temporary = path.with_name(f".note-format-{uuid4().hex}.tmp")
            filename = temporary.name if directory_fd is not None else temporary
            flags = (os.O_RDWR | os.O_CREAT | os.O_EXCL
                     | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
            created = os.open(filename, flags, 0o600, dir_fd=directory_fd)
            expected = os.fstat(created)
            try:
                with os.fdopen(created, "w+b") as writer:
                    writer.write(content)
                    writer.flush()
                    os.fsync(writer.fileno())
                    writer.seek(0)
                    if writer.read(1025) != content:
                        raise NoteToolError("note_preference_readback_failed")
                verify()
                current = os.stat(filename, dir_fd=directory_fd, follow_symlinks=False)
                if not os.path.samestat(expected, current) or current.st_nlink != 1 or current.st_size != len(content):
                    raise NoteToolError("note_file_changed")
                commit()
                if create:
                    if directory_fd is None:
                        temporary.rename(path)
                    else:
                        os.link(temporary.name, path.name, src_dir_fd=directory_fd, dst_dir_fd=directory_fd,
                                follow_symlinks=False)
                elif directory_fd is None:
                    os.replace(temporary, path)
                else:
                    os.replace(temporary.name, path.name, src_dir_fd=directory_fd, dst_dir_fd=directory_fd)
            finally:
                try:
                    if os.path.samestat(expected, os.stat(filename, dir_fd=directory_fd, follow_symlinks=False)):
                        os.unlink(filename, dir_fd=directory_fd)
                except FileNotFoundError:
                    pass
            if directory_fd is not None:
                os.fsync(directory_fd)

    def _output_scope(self, destination, fmt, control_mode):
        if destination is None:
            path = self.home_files.workspace_root / f"notes-{uuid4().hex}.{fmt}"
        elif Path(destination).is_absolute():
            path = validate_path_spelling(destination)
        else:
            path = self.resolver.active_root(control_mode) / self.resolver._normalize_relative(destination)
        home = self.home_files.workspace_root
        if self.home_files._is_within(path, home):
            destination = self.home_files.managed_relative_path(path, control_mode)
            return self.home_files, destination
        relative = self.home_files._managed_verbatim_relative(path, home, destination or str(path))
        if relative is not None:
            destination = self.home_files.managed_relative_path(home / relative, control_mode)
            return self.home_files, destination
        return self.resolver, destination

    def load(self):
        registrations = []
        for operation, description in NOTE_TOOL_DESCRIPTIONS.items():
            write = operation in {"convert", "export", "set_default"}
            if operation == "export" and self.response_artifact_root is not None:
                description += ("已核验的成稿会附到当前本机易辰对话，不再重复发送。"
                                "若 delivery.status 为 not_queued，文件已保存但未附上，不要重做导出。")
            definition = CapabilityDefinition(
                capability_id=f"beichen.notes.{operation}", llm_name=f"notes_{operation}",
                description=description, package_id=NOTE_TOOLS_GROUP, strict=False,
                side_effect=CapabilitySideEffect.WRITE if write else CapabilitySideEffect.READ,
                canonical_action_ref="workspace.write" if write else None,
                timeout_seconds=200 if operation in {"convert", "read_page"} else 30,
                input_schema=note_tool_schema(operation), output_schema={"type": "object"},
            )
            handler = _NoteHandler(self, operation, definition)
            settings = operation == "set_default"
            registrations.append(CapabilityRegistration(definition, handler, guard=handler if settings else None,
                                                        manual_confirmation_only=settings))
        return tuple(registrations)

    def _attachment(self, reference, context):
        native = _native_note_caller(context)
        trigger = context.trigger_event or context.root_event
        visible = None
        if native is None:
            if (trigger is None or trigger.source != context.source or trigger.actor != context.actor
                    or trigger.session != context.session
                    or (context.trigger_event is None and trigger.event_id != context.event_id)):
                raise NoteToolError("note_attachment_scope_denied")
            events = (trigger,)
        else:
            events = (trigger, native) if trigger.event_id != native.event_id else (native,)
        attachment = None
        for event in events:
            matches = [part.attachment for part in getattr(event.payload, "content", ())
                       if isinstance(part, AttachmentContentPart) and part.attachment.attachment_id == reference]
            if matches:
                if len(matches) != 1:
                    raise NoteToolError("note_attachment_unavailable")
                attachment = matches[0]
                break
        if attachment is None and native is not None and self.historical_inputs is not None:
            selected = self.historical_inputs.native_note_input(reference, caller=native)
            if selected is not None:
                attachment, visible = selected
        if (attachment is None or attachment.media_type not in {AttachmentMediaType.IMAGE, AttachmentMediaType.FILE}
                or not _not_transient(attachment)):
            raise NoteToolError("note_attachment_unavailable")
        if len(attachment.locators) != 1:
            raise NoteToolError("note_attachment_not_materialized")
        locator, = attachment.locators
        native_range = (locator.kind == AttachmentLocatorKind.NATIVE_BORROWED_FILE
                        or NATIVE_NOTE_SIGNATURE in locator.metadata)
        if native_range and (native is None or self._native_reader is None):
            raise NoteToolError("note_attachment_scope_denied")
        if not native_range and (visible is not None
                or (native is not None and locator.kind == AttachmentLocatorKind.LOCAL_PATH)
                or locator.kind not in {AttachmentLocatorKind.LOCAL_PATH, AttachmentLocatorKind.BASE64}):
            raise NoteToolError("note_attachment_not_materialized")
        return attachment, locator, native_range, visible

    def _copy_native_attachment(self, context, item, destination, *, limit, assert_current):
        size = item.size_bytes
        if type(size) is not int or not 0 < size <= limit:
            raise NoteToolError("note_file_size_limit")

        def revalidate():
            assert_current()
            if self._native_reader(context, item, size, 0) != b"":
                raise NoteToolError("note_attachment_unavailable")

        with destination.open("xb") as writer:
            for offset in range(0, size, NATIVE_NOTE_RANGE_BYTES):
                assert_current()
                count = min(size - offset, NATIVE_NOTE_RANGE_BYTES)
                chunk = self._native_reader(context, item, offset, count)
                if not isinstance(chunk, bytes) or len(chunk) != count:
                    raise NoteToolError("note_attachment_unavailable")
                if writer.write(chunk) != count:
                    raise OSError("incomplete note write")
        return size, revalidate

    def _copy_path(self, source, destination, *, limit, assert_current, expected_size=None):
        if not source.is_absolute():
            raise NoteToolError("note_input_path_invalid")
        self.resolver._validate_existing_chain(source, Path(source.anchor))
        before = source.stat(follow_symlinks=False)
        if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                or (expected_size is not None and before.st_size != expected_size)):
            raise NoteToolError("note_input_path_invalid")
        with _hold_parent(source.parent, self.resolver) as (verify, directory_fd):
            flags = (os.O_RDONLY | getattr(os, "O_BINARY", 0)
                     | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
            descriptor = os.open(source.name if directory_fd is not None else source, flags, dir_fd=directory_fd)
            with os.fdopen(descriptor, "rb") as reader, destination.open("xb") as writer:
                if _signature(before) != _signature(os.fstat(reader.fileno())):
                    raise NoteToolError("note_file_changed")
                copy_note_bytes(reader, writer, before.st_size, limit=limit, assert_current=assert_current)
                if _signature(before) != _signature(os.fstat(reader.fileno())):
                    raise NoteToolError("note_file_changed")
                verify()
        return before

    def _verify_path(self, source, proof):
        self.resolver._validate_existing_chain(source, Path(source.anchor))
        if _signature(source.stat(follow_symlinks=False)) != _signature(proof):
            raise NoteToolError("note_file_changed")

    def _stage(self, sources, directory, context, assert_current):
        paths, checks, display_names = [], [], []
        remaining = MAX_NOTE_SOURCE_BYTES
        for index, source in enumerate(sources):
            assert_current()
            folder = directory / str(index)
            folder.mkdir()
            relative = source.get("path")
            if relative is not None:
                admitted = self.resolver.resolve(relative, context.control_mode)
                if admitted.root_kind == "attachment_root" or any(
                    root in admitted.path.parents for root in (self.resolver.project_root / name for name in (
                        "uploads", "conversation-receive-cache", "submitted-media", "favorites",
                    ))
                ):
                    raise NoteToolError("note_attachment_reference_required")
                name = admitted.path.name
                destination = folder / safe_source_name(name)
                proof = self._copy_path(admitted.path, destination, limit=remaining, assert_current=assert_current)
                size = proof.st_size
                def check_path(admitted=admitted, proof=proof):
                    self.resolver.revalidate(admitted)
                    self._verify_path(admitted.path, proof)
                checks.append(check_path)
            else:
                attachment, locator, native_range, visible = self._attachment(source["attachment_id"], context)
                fallback = {"image/png": "note.png", "image/jpeg": "note.jpg", "image/webp": "note.webp"}
                name = attachment.filename or fallback.get(attachment.mime_type, "note")
                destination = folder / safe_source_name(name)
                if visible is not None:
                    def check_visibility(visible=visible):
                        if not visible():
                            raise NoteToolError("note_attachment_unavailable")
                    check_visibility()
                    checks.append(check_visibility)
                if native_range:
                    size, check_attachment = self._copy_native_attachment(
                        context, attachment, destination, limit=remaining, assert_current=assert_current)
                    checks.append(check_attachment)
                elif locator.kind == AttachmentLocatorKind.BASE64:
                    data = base64.b64decode(locator.value, validate=True)
                    size = len(data)
                    if attachment.size_bytes is not None and size != attachment.size_bytes:
                        raise NoteToolError("note_file_changed")
                    with destination.open("xb") as writer:
                        copy_note_bytes(BytesIO(data), writer, size, limit=remaining, assert_current=assert_current)
                else:
                    path = Path(locator.value)
                    proof = self._copy_path(path, destination, limit=remaining,
                                            assert_current=assert_current, expected_size=attachment.size_bytes)
                    size = proof.st_size
                    checks.append(lambda path=path, proof=proof: self._verify_path(path, proof))
            remaining -= size
            paths.append(destination)
            display_names.append(name[:256])
        return paths, checks, display_names

    def _model_page(self, arguments, sources, assert_current, revalidate):
        if self.page_cache is None:
            raise NoteToolError("note_page_transport_unavailable")
        _, slot = self.page_cache.new()
        try:
            output = slot / "page.png"
            receipt = prepare_note_result("read_page", arguments, sources=sources, target=output,
                                          assert_current=assert_current)
            if not 0 < output.stat().st_size <= self.model_image_max_bytes:
                raise NoteToolError("note_page_model_image_limit")
            raw = read_owned_file(output, max_bytes=self.model_image_max_bytes)
            if not raw.startswith(b"\x89PNG\r\n\x1a\n"):
                raise NoteToolError("note_page_image_invalid")
            revalidate()
            digest = sha256(raw).hexdigest()
            attachment = AttachmentReference(media_type=AttachmentMediaType.IMAGE, mime_type="image/png",
                filename=f"note-page-{receipt['page']}.png", size_bytes=len(raw),
                locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(output), temporary=True)],
                metadata={NOTE_PAGE_IMAGE_DIGEST: digest})
            result = CapabilityHandlerResult(
                output={**receipt, "attachment_id": attachment.attachment_id, "size_bytes": len(raw), "sha256": digest},
                model_attachments=(ToolModelAttachment(attachment=attachment,
                    description=f"Note page {receipt['page']}, {receipt['width']} x {receipt['height']} pixels",
                    expires_at_unix_ms=time.time_ns() // 1_000_000 + 120_000),),
            )
            self.page_cache.establish(slot, {"kind": "note_model_page"})
            return result
        except BaseException:
            self.page_cache.discard(slot)
            raise

    def _export_attachment(self, source, result, display_name, fmt, assert_current):
        # Snapshot the tool's own bytes, not a reread of the user-selected destination.
        size = result["size_bytes"]
        if not 0 < size <= _MAX_EXPORT_ATTACHMENT_BYTES:
            raise NoteToolError("note_attachment_delivery_size_limit")
        raw = read_owned_file(source, max_bytes=size)
        if len(raw) != size or sha256(raw).hexdigest() != result["sha256"]:
            raise NoteToolError("note_attachment_delivery_source_changed")

        root = self.response_artifact_root
        self.resolver._validate_existing_chain(root, self.resolver.project_root)
        attachment_id = new_attachment_id()
        target = root / f"{attachment_id}.{fmt}"
        attachment = AttachmentReference(attachment_id=attachment_id, media_type=AttachmentMediaType.FILE,
            filename=display_name, mime_type=_EXPORT_MIME[fmt], size_bytes=size,
            locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(target), temporary=True)])
        with _hold_parent(root, self.resolver) as (verify, directory_fd):
            assert_current()
            verify()
            filename = target.name if directory_fd is not None else target
            flags = (os.O_WRONLY | os.O_CREAT | os.O_EXCL
                     | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
            owned = None
            try:
                with os.fdopen(os.open(filename, flags, 0o600, dir_fd=directory_fd), "wb") as stream:
                    owned = os.fstat(stream.fileno())
                    if stream.write(raw) != size:
                        raise OSError("incomplete attachment write")
                    stream.flush()
                    os.fsync(stream.fileno())
                verify()
                saved = os.stat(filename, dir_fd=directory_fd, follow_symlinks=False)
                if not os.path.samestat(owned, saved) or saved.st_nlink != 1 or saved.st_size != size:
                    raise NoteToolError("note_attachment_delivery_source_changed")
            except BaseException:
                if owned is not None:
                    try:
                        if os.path.samestat(owned, os.stat(filename, dir_fd=directory_fd, follow_symlinks=False)):
                            os.unlink(filename, dir_fd=directory_fd)
                    except OSError:
                        pass
                raise
        return attachment

    def execute(self, operation, definition, arguments, context):
        write = operation in {"convert", "export", "set_default"}
        published = False

        def running():
            if context.is_cancelled():
                raise NoteToolError("note_cancelled")

        def require_write():
            self.resources.require_write(context.current_execution_request, definition, context)

        def authorize():
            running()
            current = self.resolver.directory_access.require_authority(context, write=write)
            if (current["actor_person_id"] != authority["actor_person_id"]
                    or current["governance_revision"] != authority["governance_revision"]
                    or arguments.get("sources") and current.get("read_allowed") is not True):
                raise NoteToolError("note_authority_changed")
            return current

        def check_sources():
            for check in source_checks:
                check()

        def commit():
            nonlocal published
            use.authority = authorize()
            require_write()
            output_files.revalidate(output, for_write=True)
            check_sources()
            if choice is not None and self.preferences.get(preference_scope) != choice:
                raise NoteToolError("note_preference_revision_changed")
            if context.begin_effect() is not None:
                raise NoteToolError("note_write_denied")
            if directory_fd is None:
                temporary.rename(output.path)
            else:
                os.link(temporary.name, output.path.name, src_dir_fd=directory_fd, dst_dir_fd=directory_fd,
                        follow_symlinks=False)
            published = True

        try:
            running()
            authority = self.resolver.directory_access.require_authority(context, write=write)
            authorize()
            preference_scope = _preference_scope(context, authority)
            if operation in {"get_default", "set_default"}:
                validate_note_arguments(operation, arguments)
                if preference_scope is None:
                    raise NoteToolError("note_preference_scope_denied")
                if operation == "get_default":
                    return {"status": "current", **self.preferences.get(preference_scope).payload()}

                def commit_preference():
                    nonlocal published
                    if _preference_scope(context, authorize()) != preference_scope:
                        raise NoteToolError("note_preference_scope_denied")
                    if not _native_confirmation(context, definition, arguments):
                        raise NoteToolError("note_preference_confirmation")
                    require_write()
                    if context.begin_effect() is not None:
                        raise NoteToolError("note_preference_denied")
                    published = True  # A subsequent I/O failure must not be reported as no effect.

                if not _native_confirmation(context, definition, arguments):
                    raise NoteToolError("note_preference_confirmation")
                self.home_files.ensure_workspace()
                value, changed = self.preferences.save(preference_scope, arguments["format"],
                                                      arguments["expected_revision"], commit=commit_preference)
                return {"status": "saved" if changed else "unchanged", **value.payload()}
            choice = (self.preferences.get(preference_scope) if operation == "export"
                      and "format" not in arguments and preference_scope is not None else None)
            if choice is not None:
                arguments = {**arguments, "format": choice.format}
            validate_note_arguments(operation, arguments)
            if operation == "read_page" and _native_note_caller(context) is None:
                raise NoteToolError("note_attachment_scope_denied")
            with self.resolver.operation(context, resource_check=require_write) as use:
                use.authority = authority
                self.home_files.ensure_workspace()
                output = None
                if write:
                    require_write()
                    fmt = note_format(operation, arguments)
                    output_files, destination = self._output_scope(arguments.get("output_path"), fmt, context.control_mode)
                    output = output_files.resolve(destination, context.control_mode, for_write=True)
                    if self.resolver.is_sensitive_write(output.relative_path):
                        raise NoteToolError("note_output_path_denied")
                    if output.path.exists():
                        raise FileExistsError("output exists")
                scratch_parent = self.home_files.workspace_root.parent
                self.resolver._validate_existing_chain(scratch_parent, self.resolver.project_root)
                with TemporaryDirectory(prefix=".notes-", dir=scratch_parent) as scratch:
                    directory = Path(scratch)
                    sources = [arguments["source"]] if operation == "read_page" else arguments.get("sources", [])
                    staged, source_checks, display_names = self._stage(sources, directory, context, running)
                    if operation == "read_page":
                        def revalidate_page():
                            use.authority = authorize()
                            check_sources()
                        result = self._model_page(arguments, staged, running, revalidate_page)
                        self.resolver.directory_access.finish_use(use, successful=True)
                        return result
                    result_path = directory / ("result." + fmt) if write else None
                    result = prepare_note_result(operation, arguments, sources=staged, target=result_path,
                                                 assert_current=running)
                    running()
                    if not write:
                        use.authority = authorize()
                        check_sources()
                        for row, name in zip(result.get("inputs", []), display_names, strict=True):
                            row["name"] = name
                    else:
                        # Keep the final parent fixed and publish one complete file without replacing anything.
                        with _hold_parent(output.path.parent, self.resolver) as (verify, directory_fd):
                            size = result_path.stat().st_size
                            temporary = output.path.with_name(f".notes-{uuid4().hex}.tmp")
                            flags = (os.O_RDWR | os.O_CREAT | os.O_EXCL
                                     | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
                            filename = temporary.name if directory_fd is not None else temporary
                            created = os.open(filename, flags, 0o600, dir_fd=directory_fd)
                            expected = os.fstat(created)
                            try:
                                with os.fdopen(created, "r+b") as writer, result_path.open("rb") as reader:
                                    sha = copy_note_bytes(reader, writer, size, limit=MAX_NOTE_RESULT_BYTES,
                                                          assert_current=running)
                                    writer.flush()
                                    os.fsync(writer.fileno())
                                # Reopen the exact file with final timestamps, and verify every byte before publication.
                                flags = (os.O_RDONLY | getattr(os, "O_BINARY", 0)
                                         | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
                                with os.fdopen(os.open(filename, flags, dir_fd=directory_fd), "rb") as stored:
                                    readback = os.fstat(stored.fileno())
                                    if not os.path.samestat(readback, expected) or readback.st_size != size:
                                        raise NoteToolError("note_file_changed")
                                    found = sha256()
                                    for chunk in iter(lambda: stored.read(1024 * 1024), b""):
                                        running()
                                        found.update(chunk)
                                    if found.hexdigest() != sha:
                                        raise NoteToolError("note_output_readback_failed")
                                    proof = _signature(readback)
                                    if proof != _signature(os.fstat(stored.fileno())):
                                        raise NoteToolError("note_file_changed")
                                verify()
                                if proof != _signature(temporary.stat(follow_symlinks=False)):
                                    raise NoteToolError("note_file_changed")
                                commit()
                                if proof != _signature(output.path.stat(follow_symlinks=False)):
                                    raise NoteToolError("note_output_readback_failed")
                            finally:
                                try:
                                    if os.path.samestat(expected, os.stat(filename, dir_fd=directory_fd,
                                                                          follow_symlinks=False)):
                                        os.unlink(filename, dir_fd=directory_fd)
                                except FileNotFoundError:
                                    pass
                        result.update(output_path=str(output.path), sha256=sha, size_bytes=size)
                        if operation == "export" and self.response_artifact_root is not None and _native_note_reply(context):
                            default_name = "笔记审阅单" if result["edition"] == "review_checklist" else "笔记清稿"
                            display_name = output.path.name if arguments.get("output_path") else f"{default_name}.{fmt}"
                            try:
                                attachment = self._export_attachment(result_path, result, display_name, fmt, authorize)
                            except (OSError, ValueError, HubRuntimeError) as error:
                                code = error.code if isinstance(error, NoteToolError) else "note_attachment_delivery_unavailable"
                                result["delivery"] = {"status": "not_queued", "code": code}
                            else:
                                result["delivery"] = {"status": "queued_for_delivery"}
                                result["_response_attachments"] = [attachment.model_dump(mode="json")]
                self.resolver.directory_access.finish_use(use, successful=True)
                return result
        except FileExistsError as error:
            raise _error("note_output_exists", "Choose a fresh output path. Existing files are not overwritten.",
                         published=published) from error
        except NoteToolError as error:
            message = "The note operation could not complete for the authorized source and destination."
            if not published and operation == "export":
                if error.code == "note_table_header_span_invalid":
                    message = ("表格的 rowspan 跨过表头和正文。header_rows 默认 1；"
                               "两行表头设 2，无表头设 0。保留原合并，续格不要占位。")
                elif error.code == "note_table_shape_invalid":
                    message = ("核对 rows：每行算入 rowspan、colspan 后须与首行等宽，不能越界或重叠。"
                               "略去被覆盖的格，真实空白用 runs: []。column_weights 按实际列数给出，"
                               "header_rows 不超过总行数。")
            raise _error(error.code, message, published=published) from error
        except (OSError, ValueError) as error:
            raise _error("note_io_failed", "The note file result could not be verified.", published=published) from error
