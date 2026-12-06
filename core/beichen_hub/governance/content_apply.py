from __future__ import annotations

import hashlib
import json
import os
import re
from collections.abc import Callable
from pathlib import Path
from typing import Any, Literal, Protocol

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    ValidationInfo,
    ValidationError,
    field_validator,
    model_validator,
)
from pydantic_core import PydanticCustomError

from ..contracts import WorkModeDefinition
from ..contracts.work_mode import PersonaAppearance
from ..errors import HubRuntimeError
from ..prompting.persona_store import GovernedPersonaApply, GovernedPersonaApplyConflict, PersonaStateStore


MAX_GOVERNANCE_CANDIDATE_BYTES = 4 * 1024 * 1024
CONTENT_APPLY_OPERATION = "governance.content_apply"
CONTENT_FREEZE_OPERATION = "governance.content_freeze"
CONTENT_READ_OPERATION = "governance.content_read"
_SHA256 = re.compile(r"^[0-9a-f]{64}$")
_IDENTIFIER = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$")


def safe_candidate_error(error: Exception) -> str:
    prefix = "beichen.governance.candidate_input_invalid"
    if isinstance(error, ValidationError):
        first = error.errors(include_url=False, include_input=False)[0]
        fields = {"appearance", "ai_name", "avatar_data_url", "personality", "work_modes",
                  "mode_id", "title", "prompt", "work_mode_selection", "scope_key",
                  "expected_base_revision"}
        path = first["loc"]
        if path and all((isinstance(part, int) and part >= 0) or part in fields for part in path):
            field = ".".join(str(part) for part in path)
        else:
            field = "basic_persona"
        kind = str(first["type"])
        if re.fullmatch(r"[a-z0-9_]{1,48}", kind) is None:
            kind = "invalid"
        return f"{prefix}.{field}.{kind}"
    code = str(error)
    if code in {
        "beichen.governance.base_revision_mismatch",
        "beichen.governance.context_scope_mismatch",
        "beichen.governance.candidate_too_large",
        "beichen.governance.candidate_storage_unavailable",
    }:
        return code
    return prefix


class GovernanceApplyCommand(BaseModel):
    """Exact wire shape returned by Rust ``prepare_content_apply``."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    proposal_id: str
    kind: Literal["persona_update", "work_mode_update", "canvas_replace"]
    candidate_ref: str = Field(min_length=1, max_length=1_024)
    candidate_sha256: str
    candidate_byte_length: int = Field(ge=1, le=MAX_GOVERNANCE_CANDIDATE_BYTES)
    base_revision: str = Field(min_length=1, max_length=256)
    governance_revision: int = Field(ge=1)

    @field_validator("proposal_id")
    @classmethod
    def validate_proposal_id(cls, value: str) -> str:
        if _IDENTIFIER.fullmatch(value) is None:
            raise ValueError("proposal ID is invalid")
        return value

    @field_validator("candidate_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if _SHA256.fullmatch(value) is None:
            raise ValueError("candidate SHA-256 is invalid")
        return value


class ContentApplyOwnerReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    proposal_id: str
    executor_kind: Literal["persona_update", "work_mode_update", "canvas_replace"]
    applied: bool
    owner_receipt_sha256: str
    failure_code: str | None = None

    @model_validator(mode="after")
    def validate_outcome(self) -> "ContentApplyOwnerReceipt":
        if self.applied == (self.failure_code is not None):
            raise ValueError("content apply receipt outcome is inconsistent")
        return self


class _StaticWorkModeTarget(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    mode_id: int = Field(ge=1, le=65535, strict=True)
    title: str = Field(min_length=1, max_length=128)
    prompt: str = Field(default="", max_length=32768)


class _WorkModeSelection(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    scope_key: str = Field(min_length=1, max_length=1024, strict=True)
    mode_id: int = Field(ge=1, le=65535, strict=True)

    @field_validator("scope_key")
    @classmethod
    def validate_desktop_scope(cls, value: str) -> str:
        from ..settings_projection import desktop_work_mode_scope

        if value != desktop_work_mode_scope():
            raise PydanticCustomError("context_scope_mismatch", "Desktop context changed")
        return value


class _PersonaStaticTarget(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0", "2.0", "migration-static-v1"] = "1.0"
    personality: str = Field(default="", max_length=32768)
    work_modes: list[_StaticWorkModeTarget]
    appearance: PersonaAppearance | None = None
    work_mode_selection: _WorkModeSelection | None = None

    @model_validator(mode="after")
    def validate_modes(self) -> "_PersonaStaticTarget":
        ids = [mode.mode_id for mode in self.work_modes]
        if len(ids) != len(set(ids)) or 1 not in ids:
            raise ValueError("static work mode IDs are invalid")
        if self.schema_version == "2.0":
            if self.appearance is None or self.work_mode_selection is None:
                raise ValueError("basic persona fields are required")
            if self.work_mode_selection.mode_id not in ids:
                raise ValueError("selected work mode is not in candidate")
        elif self.schema_version == "migration-static-v1":
            if self.work_mode_selection is not None:
                raise ValueError("migration static content cannot import a runtime selection")
        elif self.appearance is not None or self.work_mode_selection is not None:
            raise ValueError("legacy candidate cannot change appearance or selection")
        return self


class _BasicPersonaInput(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    appearance: PersonaAppearance
    personality: str = Field(max_length=32768, strict=True)
    work_modes: list[_StaticWorkModeTarget]
    work_mode_selection: _WorkModeSelection
    expected_base_revision: str = Field(pattern=r"^[0-9a-f]{64}$", strict=True)

    @field_validator("work_modes")
    @classmethod
    def validate_work_mode_ids(cls, value: list[_StaticWorkModeTarget]) -> list[_StaticWorkModeTarget]:
        ids = [mode.mode_id for mode in value]
        if len(ids) != len(set(ids)) or 1 not in ids:
            raise ValueError("work mode IDs must be unique and include mode 1")
        return value

    @field_validator("work_mode_selection")
    @classmethod
    def validate_selected_mode(cls, value: _WorkModeSelection, info: ValidationInfo) -> _WorkModeSelection:
        modes = info.data.get("work_modes")
        if modes is not None and value.mode_id not in {mode.mode_id for mode in modes}:
            raise ValueError("selected work mode must exist in the submitted definitions")
        return value


class PersonalitySwitchBarrier(Protocol):
    def begin_personality_model_switch(self) -> None: ...

    def finish_personality_model_switch(self) -> None: ...


class ContentApplyTransportError(RuntimeError):
    """No durable owner outcome is known, so the host must retry."""

    def __init__(self, code: str, *, retryable: bool = True) -> None:
        super().__init__(code)
        self.code = code
        self.retryable = retryable


class _ContentApplyRejected(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


class ContentApplyOwner:
    """Narrow content owner used by both sidecar and governance capability paths."""

    def __init__(
        self,
        *,
        candidate_root: Path,
        persona_store: PersonaStateStore,
        switch_barrier: PersonalitySwitchBarrier,
        design_workspace: object | None = None,
        on_applied: Callable[[GovernanceApplyCommand], None] | None = None,
    ) -> None:
        root = Path(candidate_root)
        if root.is_symlink():
            raise ValueError("content apply candidate root cannot be a symlink")
        self._candidate_root = root.resolve()
        self._persona_store = persona_store
        self._switch_barrier = switch_barrier
        self._design_workspace = design_workspace
        self._on_applied = on_applied

    def freeze_candidate(
        self,
        *,
        kind: Literal["persona_update", "work_mode_update"],
        personality: str | None = None,
        work_mode_id: int | None = None,
        work_mode_prompt: str | None = None,
        work_mode_title: str | None = None,
        expected_prompt_sha256: str | None = None,
        basic_persona: dict[str, object] | None = None,
    ) -> dict[str, object]:
        """Freeze a governed persona candidate from simple public inputs.

        Candidate paths, hashes, byte counts, and base revisions are internal
        integrity bindings.  Callers provide only the content they intend to
        govern; they never manufacture those bindings themselves.
        """

        current, base_revision = self._persona_store.snapshot_with_static_revision()
        if expected_prompt_sha256 is not None:
            previous = current.personality if kind == "persona_update" else next(
                (mode.prompt for mode in current.work_modes if mode.mode_id == work_mode_id), None
            )
            if previous is None or hashlib.sha256(previous.encode("utf-8")).hexdigest() != expected_prompt_sha256:
                raise ValueError("beichen.governance.reflection_target_changed")
        if basic_persona is not None:
            if kind != "persona_update" or any(value is not None for value in (
                personality, work_mode_id, work_mode_prompt, work_mode_title, expected_prompt_sha256
            )):
                raise ValueError("beichen.governance.candidate_input_invalid")
            unified = _BasicPersonaInput.model_validate(basic_persona)
            if unified.expected_base_revision != base_revision:
                raise ValueError("beichen.governance.base_revision_mismatch")
            target = _PersonaStaticTarget(
                schema_version="2.0",
                **unified.model_dump(exclude={"expected_base_revision"}),
            )
        elif kind == "persona_update":
            if (
                personality is None
                or work_mode_id is not None
                or work_mode_prompt is not None
                or work_mode_title is not None
            ):
                raise ValueError("beichen.governance.candidate_input_invalid")
            target = _PersonaStaticTarget(
                personality=personality,
                work_modes=[
                    _StaticWorkModeTarget(
                        mode_id=mode.mode_id,
                        title=mode.title,
                        prompt=mode.prompt,
                    )
                    for mode in current.work_modes
                ],
            )
        else:
            if personality is not None or work_mode_id is None or work_mode_prompt is None:
                raise ValueError("beichen.governance.candidate_input_invalid")
            if (
                isinstance(work_mode_id, bool)
                or not isinstance(work_mode_id, int)
                or not 1 <= work_mode_id <= 65535
            ):
                raise ValueError("beichen.governance.candidate_input_invalid")
            modes = [
                _StaticWorkModeTarget(
                    mode_id=mode.mode_id,
                    title=(
                        work_mode_title
                        if mode.mode_id == work_mode_id and work_mode_title is not None
                        else mode.title
                    ),
                    prompt=(
                        work_mode_prompt if mode.mode_id == work_mode_id else mode.prompt
                    ),
                )
                for mode in current.work_modes
            ]
            if not any(mode.mode_id == work_mode_id for mode in modes):
                modes.append(
                    _StaticWorkModeTarget(
                        mode_id=work_mode_id,
                        title=(
                            work_mode_title
                            if work_mode_title is not None
                            else f"Work state {work_mode_id}"
                        ),
                        prompt=work_mode_prompt,
                    )
                )
            target = _PersonaStaticTarget(
                personality=current.personality,
                work_modes=sorted(modes, key=lambda mode: mode.mode_id),
            )

        content = json.dumps(
            target.model_dump(mode="json", exclude_none=True),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        content_limit = 3 * 1024 * 1024 if basic_persona is not None else MAX_GOVERNANCE_CANDIDATE_BYTES
        if not content or len(content) > content_limit:
            raise ValueError("beichen.governance.candidate_too_large")
        digest = hashlib.sha256(content).hexdigest()
        candidate_name = (
            f"work-mode-{work_mode_id}-{digest}.json"
            if kind == "work_mode_update"
            else f"{digest}.json"
        )
        relative = Path("governance") / "candidates" / candidate_name
        path = self._candidate_root.joinpath(*relative.parts)
        parent = path.parent
        parent.mkdir(parents=True, exist_ok=True)
        if parent.is_symlink() or path.is_symlink():
            raise ValueError("beichen.governance.candidate_ref_invalid")
        try:
            with path.open("xb") as handle:
                handle.write(content)
                handle.flush()
                os.fsync(handle.fileno())
        except FileExistsError:
            if path.read_bytes() != content:
                raise ValueError("beichen.governance.candidate_integrity_conflict")
        return {
            "candidate_ref": relative.as_posix(),
            "candidate_sha256": digest,
            "candidate_byte_length": len(content),
            "base_revision": base_revision,
        }

    def freeze_migration_static_candidate(self, snapshot: dict[str, Any]) -> dict[str, Any]:
        """Freeze current static source data; governance still owns approval/apply."""
        if (not isinstance(snapshot, dict) or snapshot.get("schema_version") != "1.0"
            or set(snapshot) - {"schema_version", "personality", "work_modes", "appearance"}
            or not {"schema_version", "personality", "work_modes"} <= set(snapshot)):
            raise ValueError("beichen.governance.migration_static_source_invalid")
        current, base_revision = self._persona_store.snapshot_with_static_revision()
        appearance = snapshot.get("appearance")
        if appearance is None:
            appearance = current.appearance
        target = _PersonaStaticTarget.model_validate({**snapshot, "schema_version": "migration-static-v1",
            "appearance": appearance})
        if set(current.active_work_modes.values()) - {mode.mode_id for mode in target.work_modes}:
            raise ValueError("beichen.governance.active_work_mode_delete_forbidden")
        target = target.model_copy(update={"work_modes": sorted(target.work_modes, key=lambda mode: mode.mode_id)})
        content = json.dumps(target.model_dump(mode="json", exclude_none=True), ensure_ascii=False,
            sort_keys=True, separators=(",", ":"), allow_nan=False).encode("utf-8")
        if not content or len(content) > MAX_GOVERNANCE_CANDIDATE_BYTES:
            raise ValueError("beichen.governance.candidate_too_large")
        digest = hashlib.sha256(content).hexdigest()
        relative = Path("governance") / "candidates" / f"{digest}.json"
        path = self._candidate_root.joinpath(*relative.parts)
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.parent.is_symlink() or path.is_symlink():
            raise ValueError("beichen.governance.candidate_ref_invalid")
        try:
            with path.open("xb") as handle:
                handle.write(content)
                handle.flush()
                os.fsync(handle.fileno())
        except FileExistsError:
            if path.read_bytes() != content:
                raise ValueError("beichen.governance.candidate_integrity_conflict")
        readback = {"schema_version": current.schema_version, "personality": target.personality,
            "work_modes": [mode.model_dump(mode="json") for mode in target.work_modes]}
        if target.appearance is not None:
            readback["appearance"] = target.appearance.model_dump(mode="json")
        expected = hashlib.sha256(json.dumps(readback, ensure_ascii=False, sort_keys=True,
            separators=(",", ":"), allow_nan=False).encode("utf-8")).hexdigest()
        return {"frozen": {"candidate_ref": relative.as_posix(), "candidate_sha256": digest,
            "candidate_byte_length": len(content), "base_revision": base_revision},
            "target_static_sha256": expected}

    def read_migration_static_receipt(self, *, command: dict[str, Any], owner_receipt_sha256: str,
                                      target_static_sha256: str) -> dict[str, Any]:
        original = parse_governance_apply_command(command)
        if (original.kind != "persona_update" or _SHA256.fullmatch(target_static_sha256) is None
            or _SHA256.fullmatch(owner_receipt_sha256) is None):
            raise ValueError("beichen.governance.migration_static_receipt_invalid")
        expected = _owner_receipt_hash(original, applied=True, owner_revision=target_static_sha256, failure_code=None)
        if owner_receipt_sha256 != expected:
            raise ValueError("beichen.governance.migration_static_receipt_changed")
        _, revision = self._persona_store.snapshot_with_static_revision()
        return {"proposal_id": original.proposal_id, "owner_receipt_sha256": expected,
            "owner_revision": revision, "target_static_sha256": target_static_sha256,
            "matched": revision == target_static_sha256}

    def execute(self, command: GovernanceApplyCommand) -> ContentApplyOwnerReceipt:
        apply = None if command.kind == "canvas_replace" else GovernedPersonaApply(
            proposal_id=command.proposal_id,
            command_sha256=_canonical_json_sha256(command.model_dump(mode="json")),
        )
        try:
            owner_revision = self._read_persona_apply_revision(apply) if apply is not None else None
            if owner_revision is not None:
                receipt = self._success_receipt(command, owner_revision=owner_revision)
            else:
                candidate = self._read_verified_candidate(command)
                candidate_payload = self._validate_json_object(candidate)
                if apply is None:
                    return self._apply_canvas_target(command, candidate_payload)
                target = self._parse_persona_static_target(candidate_payload)
                receipt = self._apply_persona_target(command, target, apply)
        except _ContentApplyRejected as error:
            # A concurrent exact invocation may have finished while this one
            # was inspecting the candidate or the (now newer) active content.
            owner_revision = self._read_persona_apply_revision(apply) if apply is not None else None
            if owner_revision is None:
                return self._failure_receipt(command, error.code)
            receipt = self._success_receipt(command, owner_revision=owner_revision)
        if self._on_applied is not None:
            self._on_applied(command)
        return receipt

    def _read_persona_apply_revision(self, apply: GovernedPersonaApply) -> str | None:
        try:
            return self._persona_store.governed_apply_revision(apply)
        except GovernedPersonaApplyConflict as error:
            raise ContentApplyTransportError(
                "beichen.governance.persona_apply_command_conflict", retryable=False,
            ) from error
        except (HubRuntimeError, OSError, ValidationError) as error:
            raise ContentApplyTransportError("beichen.governance.content_apply_unavailable") from error

    def read_frozen_candidate(
        self,
        *,
        candidate_ref: str,
        candidate_sha256: str,
        candidate_byte_length: int,
    ) -> dict[str, object]:
        """Read only a verified persona/work-mode candidate from the fixed root."""

        try:
            content = self._read_verified_candidate_fields(
                candidate_ref=candidate_ref,
                candidate_sha256=candidate_sha256,
                candidate_byte_length=candidate_byte_length,
            )
            payload = self._validate_json_object(content)
            return self._parse_persona_static_target(payload).model_dump(mode="json", exclude_none=True)
        except _ContentApplyRejected as error:
            raise ValueError(error.code) from error

    def _apply_persona_target(
        self,
        command: GovernanceApplyCommand,
        candidate: _PersonaStaticTarget,
        apply: GovernedPersonaApply,
    ) -> ContentApplyOwnerReceipt:
        current = self._persona_store.snapshot()
        if candidate.schema_version == "migration-static-v1":
            if command.kind != "persona_update" or candidate.work_mode_selection is not None:
                raise _ContentApplyRejected("beichen.governance.persona_candidate_scope_mismatch")
            if set(current.active_work_modes.values()) - {mode.mode_id for mode in candidate.work_modes}:
                raise _ContentApplyRejected("beichen.governance.active_work_mode_delete_forbidden")
            current_modes = {mode.mode_id: mode for mode in current.work_modes}
            target = current.model_copy(update={
                "personality": candidate.personality,
                "appearance": candidate.appearance,
                "work_modes": [
                    current_modes[mode.mode_id].model_copy(update={"title": mode.title, "prompt": mode.prompt})
                    if mode.mode_id in current_modes else WorkModeDefinition(**mode.model_dump())
                    for mode in sorted(candidate.work_modes, key=lambda item: item.mode_id)
                ],
            })
        elif candidate.schema_version == "2.0":
            if command.kind != "persona_update":
                raise _ContentApplyRejected("beichen.governance.persona_candidate_scope_mismatch")
            assert candidate.work_mode_selection is not None
            current_modes = {mode.mode_id: mode for mode in current.work_modes}
            active = dict(current.active_work_modes)
            active[candidate.work_mode_selection.scope_key] = candidate.work_mode_selection.mode_id
            if set(active.values()) - {mode.mode_id for mode in candidate.work_modes}:
                raise _ContentApplyRejected("beichen.governance.active_work_mode_delete_forbidden")
            target = current.model_copy(update={
                "personality": candidate.personality,
                "appearance": candidate.appearance,
                "active_work_modes": active,
                "work_modes": [
                    current_modes[mode.mode_id].model_copy(update={"title": mode.title, "prompt": mode.prompt})
                    if mode.mode_id in current_modes else WorkModeDefinition(**mode.model_dump())
                    for mode in sorted(candidate.work_modes, key=lambda item: item.mode_id)
                ],
            })
        elif command.kind == "persona_update":
            current_static_modes = [
                _StaticWorkModeTarget(
                    mode_id=mode.mode_id,
                    title=mode.title,
                    prompt=mode.prompt,
                )
                for mode in current.work_modes
            ]
            if candidate.work_modes != current_static_modes:
                raise _ContentApplyRejected(
                    "beichen.governance.persona_candidate_scope_mismatch"
                )
            target = current.model_copy(update={"personality": candidate.personality})
        elif command.kind == "work_mode_update":
            if candidate.personality != current.personality:
                raise _ContentApplyRejected(
                    "beichen.governance.work_mode_candidate_scope_mismatch"
                )
            current_modes = {mode.mode_id: mode for mode in current.work_modes}
            candidate_modes = {mode.mode_id: mode for mode in candidate.work_modes}
            active_mode_ids = set(current.active_work_modes.values())
            if active_mode_ids - candidate_modes.keys():
                raise _ContentApplyRejected(
                    "beichen.governance.active_work_mode_delete_forbidden"
                )
            target = current.model_copy(
                update={
                    "work_modes": [
                        (
                            current_modes[definition.mode_id].model_copy(
                                update={
                                    "title": definition.title,
                                    "prompt": definition.prompt,
                                }
                            )
                            if definition.mode_id in current_modes
                            else WorkModeDefinition(
                                mode_id=definition.mode_id,
                                title=definition.title,
                                prompt=definition.prompt,
                            )
                        )
                        for definition in sorted(
                            candidate.work_modes,
                            key=lambda item: item.mode_id,
                        )
                    ]
                }
            )
        else:  # pragma: no cover - the command model closes this branch
            raise _ContentApplyRejected("beichen.governance.content_kind_invalid")

        began_switch = False
        try:
            self._switch_barrier.begin_personality_model_switch()
            began_switch = True
            try:
                _, _, owner_revision = (
                    self._persona_store.replace_governed_static_state(
                        target,
                        expected_base_revision=command.base_revision,
                        apply=apply,
                        **({"work_mode_selection": (
                            candidate.work_mode_selection.scope_key,
                            candidate.work_mode_selection.mode_id,
                        )} if candidate.work_mode_selection is not None else {}),
                    )
                )
            except ValueError as error:
                code = str(error)
                if code in {
                    "persona.base_revision_mismatch",
                    "persona.active_work_modes_change_forbidden",
                    "persona.work_mode_set_change_forbidden",
                    "persona.capability_switch_change_forbidden",
                }:
                    raise _ContentApplyRejected(
                        f"beichen.governance.{code}"
                    ) from error
                raise
        except _ContentApplyRejected:
            raise
        except GovernedPersonaApplyConflict as error:
            raise ContentApplyTransportError(
                "beichen.governance.persona_apply_command_conflict", retryable=False,
            ) from error
        except Exception as error:
            raise ContentApplyTransportError(
                "beichen.governance.content_apply_unavailable"
            ) from error
        finally:
            if began_switch:
                try:
                    self._switch_barrier.finish_personality_model_switch()
                except Exception as error:
                    raise ContentApplyTransportError(
                        "beichen.governance.persona_fence_release_failed"
                    ) from error

        return self._success_receipt(
            command,
            owner_revision=owner_revision,
        )

    def _apply_canvas_target(
        self,
        command: GovernanceApplyCommand,
        candidate_payload: dict[str, Any],
    ) -> ContentApplyOwnerReceipt:
        publish = getattr(
            self._design_workspace,
            "validate_and_publish_governed_candidate",
            None,
        )
        if not callable(publish):
            raise ContentApplyTransportError(
                "beichen.governance.canvas_owner_adapter_unavailable",
                retryable=False,
            )
        try:
            graph = publish(
                candidate_payload,
                expected_base_graph_hash=command.base_revision,
                proposal_id=command.proposal_id,
                candidate_sha256=command.candidate_sha256,
                governance_revision=command.governance_revision,
            )
        except ValueError as error:
            code = str(error)
            if code == "xingshi.formal.canvas_owner_unavailable":
                raise ContentApplyTransportError(
                    "beichen.governance.canvas_owner_adapter_unavailable",
                    retryable=False,
                ) from error
            if not code.startswith("xingshi.formal."):
                raise ContentApplyTransportError(
                    "beichen.governance.canvas_owner_unavailable"
                ) from error
            raise _ContentApplyRejected(f"beichen.governance.{code}") from error
        except Exception as error:
            raise ContentApplyTransportError(
                "beichen.governance.canvas_owner_unavailable"
            ) from error
        graph_hash = getattr(graph, "graph_hash", None)
        if not isinstance(graph_hash, str) or _SHA256.fullmatch(graph_hash) is None:
            raise ContentApplyTransportError(
                "beichen.governance.canvas_owner_receipt_invalid"
            )
        return self._success_receipt(command, owner_revision=graph_hash)

    def _read_verified_candidate(self, command: GovernanceApplyCommand) -> bytes:
        return self._read_verified_candidate_fields(
            candidate_ref=command.candidate_ref,
            candidate_sha256=command.candidate_sha256,
            candidate_byte_length=command.candidate_byte_length,
        )

    def _read_verified_candidate_fields(
        self,
        *,
        candidate_ref: str,
        candidate_sha256: str,
        candidate_byte_length: int,
    ) -> bytes:
        path = self._resolve_candidate_path(candidate_ref)
        try:
            with path.open("rb") as handle:
                content = handle.read(candidate_byte_length + 1)
        except FileNotFoundError as error:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_not_found"
            ) from error
        except OSError as error:
            raise ContentApplyTransportError(
                "beichen.governance.candidate_read_unavailable"
            ) from error
        if len(content) != candidate_byte_length:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_byte_length_mismatch"
            )
        if hashlib.sha256(content).hexdigest() != candidate_sha256:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_sha256_mismatch"
            )
        return content

    def _resolve_candidate_path(self, candidate_ref: str) -> Path:
        relative = Path(candidate_ref)
        if relative.is_absolute() or not relative.parts or ".." in relative.parts:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_ref_invalid"
            )
        candidate = self._candidate_root.joinpath(*relative.parts)
        current = self._candidate_root
        try:
            for part in relative.parts:
                current = current / part
                if not current.is_symlink():
                    continue
                raise _ContentApplyRejected(
                    "beichen.governance.candidate_symlink_forbidden"
                )
        except (OSError, ValueError) as error:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_ref_invalid"
            ) from error
        try:
            resolved = candidate.resolve(strict=True)
            resolved.relative_to(self._candidate_root)
        except FileNotFoundError as error:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_not_found"
            ) from error
        except (OSError, ValueError) as error:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_ref_invalid"
            ) from error
        if not resolved.is_file():
            raise _ContentApplyRejected(
                "beichen.governance.candidate_ref_invalid"
            )
        return resolved

    def _parse_persona_static_target(
        self,
        payload: dict[str, Any],
    ) -> _PersonaStaticTarget:
        try:
            return _PersonaStaticTarget.model_validate(payload)
        except ValidationError as error:
            raise _ContentApplyRejected(
                "beichen.governance.persona_candidate_invalid"
            ) from error

    @staticmethod
    def _validate_json_object(content: bytes) -> dict[str, Any]:
        try:
            text = content.decode("utf-8")
            payload = json.loads(
                text,
                object_pairs_hook=_reject_duplicate_json_keys,
                parse_constant=_reject_non_finite_json,
            )
        except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
            raise _ContentApplyRejected(
                "beichen.governance.candidate_json_invalid"
            ) from error
        if not isinstance(payload, dict):
            raise _ContentApplyRejected(
                "beichen.governance.candidate_json_invalid"
            )
        return payload

    @staticmethod
    def _success_receipt(
        command: GovernanceApplyCommand,
        *,
        owner_revision: str,
    ) -> ContentApplyOwnerReceipt:
        receipt_hash = _owner_receipt_hash(
            command,
            applied=True,
            owner_revision=owner_revision,
            failure_code=None,
        )
        return ContentApplyOwnerReceipt(
            proposal_id=command.proposal_id,
            executor_kind=command.kind,
            applied=True,
            owner_receipt_sha256=receipt_hash,
        )

    @staticmethod
    def _failure_receipt(
        command: GovernanceApplyCommand,
        failure_code: str,
    ) -> ContentApplyOwnerReceipt:
        receipt_hash = _owner_receipt_hash(
            command,
            applied=False,
            owner_revision=None,
            failure_code=failure_code,
        )
        return ContentApplyOwnerReceipt(
            proposal_id=command.proposal_id,
            executor_kind=command.kind,
            applied=False,
            owner_receipt_sha256=receipt_hash,
            failure_code=failure_code,
        )


def parse_governance_apply_command(payload: object) -> GovernanceApplyCommand:
    try:
        return GovernanceApplyCommand.model_validate(payload)
    except ValidationError as error:
        raise ContentApplyTransportError(
            "beichen.governance.content_apply_command_invalid"
        ) from error


def default_governance_candidate_root(project_root: Path) -> Path:
    return (
        Path(project_root)
        / "runtime_state"
        / "beichen_hub"
        / "governance"
        / "candidates"
    )


def _owner_receipt_hash(
    command: GovernanceApplyCommand,
    *,
    applied: bool,
    owner_revision: str | None,
    failure_code: str | None,
) -> str:
    return _canonical_json_sha256({
        "schema_version": 1,
        "owner": "beichen.content_apply.v1",
        "command": command.model_dump(mode="json"),
        "applied": applied,
        "owner_revision": owner_revision,
        "failure_code": failure_code,
    })


def _canonical_json_sha256(payload: dict[str, Any]) -> str:
    encoded = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _reject_duplicate_json_keys(values: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in values:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def _reject_non_finite_json(value: str) -> Any:
    raise ValueError(f"non-finite JSON value: {value}")
