"""Bind note artifacts to the conversation's existing file and attachment grants."""
from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from io import BytesIO
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

from core.shared.note_preferences import NoteDefault, NoteFormatPreference
from core.shared.note_skill_contract import note_format
from core.shared.note_skill_documents import (
    MAX_NOTE_SOURCE_BYTES, NoteToolError, copy_note_bytes, prepare_note_result,
    safe_source_name, validate_note_arguments,
)

from .attachments import AttachmentError
from .contracts import ToolCapability
from .engineering_files import (
    ProjectFiles, _create_windows_temporary, _open_leaf, _regular, _signature,
    _temporary_is_current, _write_bytes, inspect_target, pinned_root,
)
from .engineering_tools import EngineeringUncertain, EngineeringUnavailable, READ_TEXT_REF, WRITE_TEXT_REF
from .note_page_delivery import MAX_NOTE_PAGE_IMAGE_BYTES, NoteInlinePage
from .storage import STORAGE_FAILURES, digest


def workbench_note_preferences(directory):
    def read(path):
        with pinned_root(path.parent) as (parent, fd):
            previous = inspect_target(path)
            if previous is None:
                raise FileNotFoundError(path)
            with _open_leaf(path, parent, fd) as (reader, opened):
                if previous != ("file", _signature(opened)) or not 0 < opened.st_size <= 1024:
                    raise ValueError("note_preference_invalid")
                content = reader.read(1025)
                if len(content) != opened.st_size or _signature(os.fstat(reader.fileno())) != previous[1]:
                    raise OSError("note preference changed during read")
                return content

    def write(path, content, *, create, commit):
        # Stage a complete replacement before entering the authorized effect.
        with pinned_root(path.parent) as (parent, fd):
            previous = inspect_target(path)
            if (previous is None) != create or (previous is not None and previous[0] != "file"):
                raise ValueError("note_preference_revision_changed")
            temporary = path.with_name(f".note-format-{uuid4().hex}.tmp")
            proof = None
            flags = os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
            try:
                handle = (_create_windows_temporary(temporary) if fd is None else
                          os.fdopen(os.open(temporary.name, flags, 0o600, dir_fd=fd), "r+b", buffering=0))
                with handle as staged:
                    proof = _signature(os.fstat(staged.fileno()))
                    _write_bytes(staged, content)
                    proof = _signature(os.fstat(staged.fileno()))
                parent.verify_live_epoch_hold()
                if inspect_target(path) != previous or inspect_target(temporary) != ("file", proof):
                    raise ValueError("note_preference_revision_changed")
                commit()
                if fd is None and create:
                    os.rename(temporary, path)
                elif fd is None:
                    os.replace(temporary, path)
                elif create:
                    os.link(temporary.name, path.name, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
                    os.unlink(temporary.name, dir_fd=fd)
                else:
                    os.replace(temporary.name, path.name, src_dir_fd=fd, dst_dir_fd=fd)
                if fd is not None:
                    os.fsync(fd)
            finally:
                if proof is not None and _temporary_is_current(temporary, proof, fd):
                    if fd is None:
                        temporary.unlink(missing_ok=True)
                    else:
                        os.unlink(temporary.name, dir_fd=fd)

    return NoteFormatPreference(directory, read=read, write=write)


def _user_workspace(context):
    return context.actor.subject_id, context.actor.workspace_id


@dataclass(frozen=True, slots=True)
class NotePlan:
    operation: str
    sources: tuple
    output: object | None
    default: NoteDefault | None = None
    format: str | None = None

    def revision(self):
        choice = None if self.default is None else self.default.payload()
        return digest(["conversation.note.v1", self.operation, [plan.revision() for plan in self.sources],
                       None if self.output is None else self.output.revision(), choice, self.format])


def plan_notes(engineering, context, operation, arguments):
    if not engineering.host._note_engineering_context(context):
        raise EngineeringUnavailable("engineering_denied")
    read_default = operation in {"get_default", "set_default"} or operation == "export" and "format" not in arguments
    default = engineering.note_preferences.get(_user_workspace(context)) if read_default else None
    if operation in {"get_default", "set_default"}:
        validate_note_arguments(operation, arguments)
        if operation == "set_default" and (context.child is not None or default.revision != arguments["expected_revision"]):
            raise EngineeringUnavailable("note_preference_denied")
        return NotePlan(operation, (), None, default)
    fmt = default.format if default is not None else note_format(operation, arguments)
    if operation == "export":
        arguments = {**arguments, "format": fmt}
    validate_note_arguments(operation, arguments)
    plans = []
    total = 0
    sources = (arguments["source"],) if operation == "read_page" else arguments.get("sources", [])
    for source in sources:
        path = source["path"] if "path" in source else f"attachment:{source['attachment_id']}"
        plan = engineering.plan(context, READ_TEXT_REF, {"path": path})
        if (plan.target is None or plan.target[0] != "file"
                or (plan.root is not None and plan.root.scope_version is not None)):
            raise EngineeringUnavailable("note_source_unavailable")
        if plan.target[1][2] <= 0:
            raise EngineeringUnavailable("note_file_size_limit")
        total += plan.target[1][2]
        if total > MAX_NOTE_SOURCE_BYTES:
            raise EngineeringUnavailable("note_file_size_limit")
        plans.append(plan)
    output = None
    if operation in {"convert", "export"}:
        output = engineering.plan(context, WRITE_TEXT_REF, {"path": arguments["output_path"],
                                                             "content": "", "expected_sha256": None})
    return NotePlan(operation, tuple(plans), output, default, fmt)


def policy_notes(plan, arguments):
    if plan.operation == "get_default":
        return ToolCapability("covered", preview={"operation": "notes_get_default"}, custom="allow",
                              effect_revision=plan.revision(), review_risk="low",
                              review_risk_reason="current_note_preference_only")
    if plan.operation == "set_default":
        return ToolCapability("approvable", preview={"operation": "notes_set_default",
            "previous_format": plan.default.format, "new_format": arguments["format"],
            "scope": "current_host_user_workspace"}, custom="user_approval", requires_human_approval=True,
            effect_revision=plan.revision(), review_risk="medium", review_risk_reason="changes_note_preference")
    read = plan.output is None
    inputs = [source.attachment.name if source.attachment else str(source.path) for source in plan.sources]
    preview = {"operation": "notes_" + plan.operation, "source_names": inputs, "uses_model_or_ocr": False}
    reason = "authorized_file_type_inspection" if read else "creates_new_note_file"
    if plan.operation == "read_page":
        preview.update(page=arguments["page"], box=arguments.get("box"), returns_image_to_current_turn=True)
        reason = "authorized_note_page_read"
    if not read:
        preview.update(target=str(plan.output.path), format=plan.format,
                       approval_binds_exact_arguments=True, overwrites_existing_file=False)
    if plan.operation == "export":
        preview.update(title=arguments["title"], edition="separate_review_checklist" if "review_items" in arguments
                       else "final_notes")
    return ToolCapability("covered" if read else "approvable", preview=preview,
                          custom="allow" if read else "user_approval", effect_revision=plan.revision(),
                          review_risk="low" if read else "medium", review_risk_reason=reason)


def _project_files(engineering, plan, running):
    root = plan.root
    return ProjectFiles(root.path, root_identity=root.identity, relative=plan.path.relative_to(root.path),
                        assert_current=running,
                        protect=lambda path: engineering._protect(path, grant=root, other_projects=plan.other_projects))


def _stage(engineering, context, plan, target, *, running):
    signature = plan.target[1]
    size = signature[2]

    def copy(reader, actual_size):
        if _signature(os.fstat(reader.fileno())) != signature or actual_size != size:
            raise EngineeringUnavailable("engineering_path_changed")
        with target.open("xb") as writer:
            copy_note_bytes(reader, writer, size, limit=MAX_NOTE_SOURCE_BYTES, assert_current=running)

    attachment = plan.attachment
    if attachment is None:
        _project_files(engineering, plan, running)._read(plan.path, copy)
        return
    if attachment.copied:
        host = engineering.host
        token = host._native_context.set(context.actor)
        try:
            # The exact copied record's hash is checked by its owner, not by a path alias.
            content = host.attachments.owner.read_for_tool(context.scope.conversation_id, attachment.attachment_id,
                                                           signature=signature, offset=0, limit=size)
        finally:
            host._native_context.reset(token)
        with target.open("xb") as writer:
            copy_note_bytes(BytesIO(content), writer, size, limit=MAX_NOTE_SOURCE_BYTES, assert_current=running)
        return
    with pinned_root(plan.path.parent) as (authority, fd):
        with _open_leaf(plan.path, authority, fd) as (reader, opened):
            copy(reader, opened.st_size)
            if _signature(os.fstat(reader.fileno())) != signature:
                raise EngineeringUnavailable("engineering_path_changed")


def execute_notes(engineering, result_type, binding, *, turn_id, ref, arguments, plan, approved_mode, effect_id,
                  is_cancelled, approval_revision, risk_revision, sequence_revision, sequence_observation):
    if type(plan) is not NotePlan or approved_mode not in {"allow", "user_approval", "auto_review"}:
        raise EngineeringUnavailable("engineering_denied")
    host = engineering.host

    def running():
        if is_cancelled():
            raise EngineeringUnavailable("engineering_cancelled")

    def reauthorize():
        running()
        context = engineering._context(binding, ref, turn_id)
        if not host._note_engineering_context(context):
            raise EngineeringUnavailable("engineering_denied")
        if ((current := host.engineering_sequence_visibility(binding)) is None or current.revision != sequence_revision):
            raise EngineeringUnavailable("engineering_denied")
        policy, _ = host._tool_policy(context, ref, arguments)
        if (policy.disposition == "denied" or policy.effect_revision != plan.revision()
                or policy.review_risk_revision != risk_revision
                or host._effect_approval_revision(policy) != approval_revision
                or host._tool_approval_mode(context.scope.permission_mode, policy, context=context) != approved_mode):
            raise EngineeringUnavailable("engineering_path_changed")
        return context

    def assert_page_current():
        with host._guard:
            reauthorize()

    @contextmanager
    def commit_guard():
        with host._guard:
            reauthorize()
            parent = _regular(plan.output.path.parent, directory=True)
            if (parent.st_dev, parent.st_ino) != plan.output.parent_identity:
                raise EngineeringUnavailable("engineering_path_changed")
            yield

    committed = False
    try:
        with host._guard:
            context = reauthorize()
        if sequence_observation is not None:
            sequence_observation()
        if plan.operation == "get_default":
            return result_type({"status": "current", **plan.default.payload()})
        if plan.operation == "set_default":
            if approved_mode != "user_approval":
                raise EngineeringUnavailable("note_preference_denied")

            def commit_preference():
                nonlocal committed
                reauthorize()
                committed = True

            with host._guard:
                reauthorize()
                value, changed = engineering.note_preferences.save(_user_workspace(context), arguments["format"],
                    arguments["expected_revision"], commit=commit_preference)
            return result_type({"status": "saved" if changed else "unchanged", **value.payload()},
                               "engineering-note-default:" + digest([effect_id, value.revision]) if changed else None)
        with TemporaryDirectory(prefix=".notes-", dir=engineering.backups.root) as scratch:
            work = Path(scratch)
            staged, names = [], []
            for index, source in enumerate(plan.sources):
                name = source.attachment.name if source.attachment else source.path.name
                folder = work / str(index)
                folder.mkdir()
                target = folder / safe_source_name(name)
                _stage(engineering, context, source, target, running=running)
                staged.append(target)
                names.append(name)
            with host._guard:
                reauthorize()
            page = plan.operation == "read_page"
            document = work / "page.png" if page else work / ("result." + plan.format) if plan.output else None
            effective = {**arguments, "format": plan.format} if plan.operation == "export" else arguments
            result = prepare_note_result(plan.operation, effective, sources=staged, target=document, assert_current=running)
            if page:
                assert_page_current()
                with document.open("rb") as image:
                    png = image.read(MAX_NOTE_PAGE_IMAGE_BYTES + 1)
                if len(png) > MAX_NOTE_PAGE_IMAGE_BYTES:
                    raise EngineeringUnavailable("note_page_image_size_limit")
                if len(png) < 33 or not png.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"):
                    raise EngineeringUnavailable("note_page_image_invalid")
                return NoteInlinePage(result, png, assert_page_current)
            if plan.output is None:
                with host._guard:
                    reauthorize()
                for row, name in zip(result.get("inputs", []), names, strict=True):
                    row["name"] = name
                return result_type(result)
            files = _project_files(engineering, plan.output, running)
            proof, checksum, size = files.create_note_output(document, running=running, commit_guard=commit_guard)
            committed = True
            host.original_outputs.record_created(context, turn_id, effect_id, plan.output.root, files.relative,
                                                 proof, checksum, note_operation=plan.operation)
            result.update(output_path=str(plan.output.path), relative_file=files.relative.as_posix(),
                          sha256=checksum, size_bytes=size)
        return result_type(result, "engineering-file:" + digest([effect_id, str(plan.output.path), checksum]))
    except NoteToolError as error:
        raise EngineeringUnavailable(error.code) from error
    except (AttachmentError, EngineeringUnavailable, *STORAGE_FAILURES, ValueError) as error:
        if committed:
            # Once a real file is visible, do not turn lost readback into a retryable denial.
            raise EngineeringUncertain() from error
        if isinstance(error, EngineeringUnavailable):
            raise
        raise EngineeringUnavailable("note_io_failed") from error
