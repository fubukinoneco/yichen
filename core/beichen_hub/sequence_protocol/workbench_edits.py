"""Exact, short-lived Workbench edit grants over the original Sequence author."""
from __future__ import annotations

import json
from collections.abc import Callable
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from threading import RLock
from time import monotonic
from uuid import uuid4

from core.shared.sequence_edit_wire import (
    EDIT_ARGUMENT_MODELS, EditApply, EditBase, EditCommit, EditIdentity, EditIssuer, EditPrepare, EditReference, EditScope, EditTarget,
)

from ..capabilities.tool_package_contracts import ToolBindingKind, ToolPackageDefinition
from ..capabilities.tool_package_storage import _verify_files, build_tool_candidate
from ..contracts import canonical_json_hash
from ..errors import HubRuntimeError
from .caller_access import CallerAccessTarget
from . import workbench_protocol_edits as passive_protocol
from .repo_install import RepositorySequenceError
from .package_archive import hash_bytes


DENIED = "beichen.sequence.edit_denied"
CHANGED = "beichen.sequence.edit_changed"
ORIGINAL_OWNER_REQUIRED = "beichen.sequence.edit_original_owner_required"
CAPACITY = "beichen.sequence.edit_busy"
PENDING_SECONDS = 600.0
GRANT_SECONDS = 180.0
MAX_PROPOSALS = 24
STAGED_SECONDS = 2.0


def _base(head):
    return EditBase(revision=head.revision, version=head.definition.version, manifest_sha256=head.manifest.manifest_hash)


def _error(code=DENIED):
    return HubRuntimeError(code, "The original Sequence edit scope or evidence is not current.")


def _replacement(head, request: EditPrepare):
    from .managed_script_worker import script_execution_pin
    from .package_archive import material_path
    from .standard_skill_package import (from_standard_skill_archive, owned_skill_digest, owned_skill_tree,
        read_owned_standard_skill, uses_standard_skill_namespace)

    old = head.definition
    owned = {path: data for path, data in head.materials.items() if path.startswith("materials/")}
    updates = {key: value for key in ("display_name", "description") if (value := getattr(request, key)) is not None}
    standard = uses_standard_skill_namespace(old.package_id)
    anchor = old.binding.material_path
    replacement = None if request.material_text is None else request.material_text.encode("utf-8")
    previous_sha = None
    member_changes = []
    required = set(head.manifest.required_paths)
    if replacement is not None:
        if anchor is None or anchor not in owned or old.binding.kind not in {ToolBindingKind.SCRIPT, ToolBindingKind.SKILL}:
            raise _error(ORIGINAL_OWNER_REQUIRED)
        previous_sha = hash_bytes(owned[anchor])
        if owned[anchor] == replacement:
            raise _error(CHANGED)
        owned[anchor] = replacement
    if request.skill_materials and not standard:
        raise _error(ORIGINAL_OWNER_REQUIRED)
    if standard:
        if (replacement is None and not request.skill_materials) or updates or request.new_version is not None or anchor is None:
            # Standard Skills have an owner-derived identity and version. All
            # metadata edits must go through the original SKILL.md parser.
            raise _error(ORIGINAL_OWNER_REQUIRED)
        prefix = anchor.removesuffix("SKILL.md")
        name = prefix.rstrip("/").rsplit("/", 1)[-1]
        for edit in request.skill_materials:
            relative = material_path(edit.path)
            if relative != edit.path or relative.casefold() == "skill.md":
                raise _error(ORIGINAL_OWNER_REQUIRED)
            member = prefix + relative
            data, previous = edit.text.encode("utf-8"), owned.get(member)
            if previous == data:
                raise _error(CHANGED)
            owned[member] = data
            required.add(member)
            member_changes.append({"path": relative, "previous_sha256": None if previous is None else hash_bytes(previous),
                                   "sha256": hash_bytes(data)})
        definition, carried = from_standard_skill_archive({
            name + "/" + path.removeprefix(prefix): data
            for path, data in owned_skill_tree(anchor, owned).items()
        })
        if carried != owned or definition.package_id != old.package_id or definition.llm_name != old.llm_name:
            raise _error(CHANGED)
        standard_skill = read_owned_standard_skill(definition, carried)
        if (standard_skill.metadata.get("metadata", {}).get("yichen-flow") is not None
                and standard_skill.graph()["status"] != "available"):
            raise _error(ORIGINAL_OWNER_REQUIRED)
    else:
        if request.new_version is None:
            raise _error(CHANGED)
        binding = old.binding.model_dump(mode="json")
        if replacement is not None:
            if old.binding.kind == ToolBindingKind.SCRIPT:
                binding["definition_hash"] = script_execution_pin(
                    {path: data for path, data in owned.items() if path.endswith(".py")},
                    anchor, old.binding.entrypoint,
                )["definition_hash"]
            else:
                binding["definition_hash"] = owned_skill_digest(owned_skill_tree(anchor, owned))
            binding["version"] = request.new_version
        definition = ToolPackageDefinition.model_validate({
            **old.model_dump(mode="json"), **updates, "version": request.new_version, "binding": binding,
        })
    if (definition.version == old.version or (replacement is None and not member_changes
            and definition.display_name == old.display_name and definition.description == old.description)):
        raise _error(CHANGED)
    manifest, files = build_tool_candidate(definition, materials=owned,
        required_paths=sorted(required), requirements=head.manifest.requirements)
    _verify_files(files)
    preview = {"version": definition.version, "display_name": definition.display_name, "description": definition.description,
               "previous_display_name": old.display_name, "previous_description": old.description,
               "previous_material_sha256": previous_sha,
               "material_sha256": None if replacement is None else hash_bytes(replacement), "members": member_changes}
    return manifest.manifest_hash, files, preview


@dataclass(frozen=True, slots=True)
class _Grant:
    issuer: EditIssuer
    expires: float
    operation_id: str | None


@dataclass(slots=True)
class _Proposal:
    reference: EditReference
    scope: EditScope
    request: EditPrepare
    visibility_revision: tuple[int, int]
    preview: dict
    expires: float
    grant: _Grant | None = None
    entered: bool = False
    staged: _Stage | None = None


@dataclass(frozen=True, slots=True)
class _Stage:
    key: str
    dispatch_id: str
    base: object
    candidate: object
    expires: float


class WorkbenchSequenceEdits:
    """No durable permission registry. Restart revokes offers, not owner receipts."""

    def __init__(self, author, access, *, protocol_author=None, clock=monotonic):
        self.author = author
        self.protocol_author = protocol_author
        self.access = access
        self._clock = clock
        self._lock = RLock()
        self._pending: dict[str, _Proposal] = {}

    def _visibility(self, target):
        before = self.access.visibility_revision()
        if target.kind == "ability":
            skill = CallerAccessTarget(kind="skill", id=target.package_id)
            ability = self.access.passive_protocol_workbench_alias(skill)
            if (self.protocol_author is None or ability is None
                    or not all(self.access.allows("workbench", item, "modify") for item in (skill, ability))
                    or before != self.access.visibility_revision()):
                raise _error()
            return before, self.protocol_author.registry.generation
        if target.kind in {"mcp", "skill"}:
            # Their physical owners expose their own flags. The capability
            # wrapper's directory placement is not a material owner group.
            allowed = self.access.allows("workbench", CallerAccessTarget(kind=target.kind, id=target.package_id), "modify")
            if not allowed or self.access.visibility_revision() != before:
                raise _error()
            return before, 0
        placement = self.access.workbench_edit_placement(target.package_id)
        if placement is None or self.access.visibility_revision() != before:
            raise _error()
        return before, placement

    def _head(self, target: EditTarget, expected_visibility: tuple[int, int] | None = None):
        revision = self._visibility(target)
        if expected_visibility not in {None, revision}:
            raise _error()
        if target.kind == "ability":
            try:
                head = passive_protocol.current_passive_head(self.protocol_author, target.package_id)
            except (ValueError, RepositorySequenceError):
                raise _error(ORIGINAL_OWNER_REQUIRED) from None
            if head is None or revision != self._visibility(target):
                raise _error(CHANGED)
            return head, revision
        kinds = (ToolBindingKind(target.kind),) if target.kind in {"mcp", "skill"} else (
            ToolBindingKind.TOOL, ToolBindingKind.SCRIPT, ToolBindingKind.PROTOCOL,
        )
        for kind in kinds:
            head = self.author.read_current_owned_head(target.package_id, kind)
            if head is not None:
                if not head.manifest.content_complete or revision != self._visibility(target):
                    raise _error(CHANGED)
                return head, revision
        raise _error()

    @staticmethod
    def _replacement(head, request):
        if request.target.kind != "ability":
            return _replacement(head, request)
        try:
            digest, candidate, preview = passive_protocol.replacement(head, request)
            return digest, candidate, {**preview, "graph": passive_protocol.graph_for_preview(candidate)}
        except RepositorySequenceError:
            raise _error(ORIGINAL_OWNER_REQUIRED) from None

    def _purge(self) -> None:
        now = self._clock()
        for key, proposal in tuple(self._pending.items()):
            if (proposal.expires <= now or (proposal.grant is not None and proposal.grant.expires <= now)
                    or (proposal.staged is not None and proposal.staged.expires <= now)):
                self._pending.pop(key)

    def _match(self, reference: EditReference, *, allow_entered=False) -> _Proposal:
        self._purge()
        proposal = self._pending.get(reference.proposal_id)
        if proposal is None or proposal.reference != reference or (proposal.entered and not allow_entered):
            raise _error()
        return proposal

    @staticmethod
    def _projection(proposal: _Proposal, *, admin=False, detail=False) -> dict:
        result = {**proposal.reference.model_dump(), "target": proposal.request.target.model_dump(),
                  "base": proposal.request.base.model_dump(), "new_version": proposal.preview["version"],
                  "state": "publishing" if proposal.entered else "granted" if proposal.grant else "awaiting_authority"}
        if admin:
            result.update(conversation_id=proposal.scope.conversation_id, project_id=proposal.scope.project_id,
                          issuer=proposal.grant.issuer.kind if proposal.grant else None,
                          display_name=proposal.preview["display_name"])
        if detail:
            preview = dict(proposal.preview)
            graph = preview.pop("graph", None)
            result.update(reason=proposal.request.reason, preview=preview,
                material_text=(json.dumps(graph, ensure_ascii=False, indent=2) if graph is not None else proposal.request.material_text),
                skill_materials=[item.model_dump() for item in proposal.request.skill_materials])
        return result

    @staticmethod
    def _operation(scope: EditScope, reference: EditReference, target: EditTarget) -> tuple[str, str]:
        fingerprint = canonical_json_hash([scope.receipt_scope(), reference.model_dump(), target.model_dump()])
        return "workbench-sequence:" + fingerprint, fingerprint

    def workbench(self, action: str, arguments: dict, scope: EditScope, *,
                  current: Callable[[], bool], authorize_issuer: Callable[[str, EditScope, str | None], EditIssuer | None],
                  dispatch_id: str | None = None) -> dict:
        model = ({"authorize": EditApply, "stage": EditApply, "commit": EditCommit}
                 | EDIT_ARGUMENT_MODELS)[action].model_validate(arguments)
        if not current():
            raise _error()
        if action == "receipt":
            return self._receipt(model, scope, current)
        if action == "inspect":
            head, _ = self._head(model.target)
            if not current():
                raise _error()
            if model.target.kind == "ability":
                graph = passive_protocol.graph_for_preview(head.definition)
                return {"state": "current", "target": model.target.model_dump(), "base": _base(head).model_dump(),
                        "display_name": head.definition.protocol_name, "description": head.definition.description,
                        "profile": "definition_only_ability", "material_editable": False,
                        **({"protocol_graph": graph} if len(json.dumps(graph, ensure_ascii=False).encode("utf-8")) <= 8192 else {})}
            return {"state": "current", "target": model.target.model_dump(), "base": _base(head).model_dump(),
                    "display_name": head.definition.display_name, "description": head.definition.description,
                    "profile": head.definition.binding.kind.value,
                    "material_editable": head.definition.binding.kind in {ToolBindingKind.SCRIPT, ToolBindingKind.SKILL}
                        and head.definition.binding.material_path is not None}
        if action == "prepare":
            return self._prepare(model, scope, current)
        if action == "authorize":
            _, _, authorize, _ = self._authorize_apply(model, scope, current, authorize_issuer)
            authorize(None)
            return {"state": "authorized"}
        if dispatch_id is None:
            raise _error()
        if action == "stage":
            return self._stage(model, scope, current, authorize_issuer, dispatch_id)
        if action == "commit":
            return self._commit(model, scope, current, dispatch_id)
        raise _error()

    def _prepare(self, request: EditPrepare, scope: EditScope, current) -> dict:
        head, revision = self._head(request.target)
        if _base(head) != request.base:
            raise _error(CHANGED)
        digest, _, preview = self._replacement(head, request)
        if not current() or self._head(request.target, revision)[0] != head:
            raise _error(CHANGED)
        with self._lock:
            self._purge()
            for proposal in self._pending.values():
                if (not proposal.entered and proposal.scope == scope and proposal.request == request
                        and proposal.reference.candidate_sha256 == digest and proposal.visibility_revision == revision):
                    return self._projection(proposal)
            if len(self._pending) >= MAX_PROPOSALS:
                raise _error(CAPACITY)
            reference = EditReference(proposal_id=uuid4().hex, candidate_sha256=digest)
            proposal = _Proposal(reference, scope, request, revision, preview, self._clock() + PENDING_SECONDS)
            self._pending[reference.proposal_id] = proposal
            return self._projection(proposal)

    def administration(self, action, arguments, *, viewer: EditIdentity | None, current, authorize_issuer,
                       software_operation_id: str | None = None) -> dict:
        kind = "beichen" if software_operation_id is not None else "person"
        if viewer is None and (kind != "beichen" or action != "grant"):
            raise _error()
        reference = None if action == "list" else EditReference.model_validate(arguments)
        if action == "list" and arguments:
            raise _error()
        if reference is None:
            issuer = authorize_issuer(kind, viewer)
            if not current() or issuer is None or issuer.kind != kind:
                raise _error()
            with self._lock:
                self._purge()
                rows = [self._projection(proposal, admin=True) for proposal in self._pending.values()
                        if proposal.scope.key() == viewer.key()]
                return {"proposals": rows, "grant_seconds": int(GRANT_SECONDS)}

        allow_entered = action in {"preview", "revoke"}
        with self._lock:
            self._purge()
            proposal = self._match(reference, allow_entered=allow_entered)
            if viewer is not None and proposal.scope.key() != viewer.key():
                raise _error()
        # Native authorization may wait for a publication's PG fence to release.
        issuer = authorize_issuer(kind, proposal.scope)
        if action == "grant":
            head, _ = self._head(proposal.request.target, proposal.visibility_revision)
            digest, _, _ = self._replacement(head, proposal.request)
            if _base(head) != proposal.request.base or digest != reference.candidate_sha256:
                raise _error(CHANGED)
        with self._lock:
            if self._match(reference, allow_entered=allow_entered) is not proposal:
                raise _error()
            if not current() or issuer is None or issuer.kind != kind:
                raise _error()
            if action == "revoke":
                self._pending.pop(reference.proposal_id)
                return {"state": "revoked"}
            if action == "preview":
                return self._projection(proposal, admin=True, detail=True)
            if action != "grant" or proposal.grant is not None:
                raise _error()
            if self._visibility(proposal.request.target) != proposal.visibility_revision:
                raise _error(CHANGED)
            proposal.grant = _Grant(issuer, min(self._clock() + GRANT_SECONDS, proposal.expires), software_operation_id)
            return self._projection(proposal)

    def _authorize_apply(self, request, scope, current, authorize_issuer):
        reference = EditReference(proposal_id=request.proposal_id, candidate_sha256=request.candidate_sha256)
        with self._lock:
            proposal = self._match(reference)
            grant, edit = proposal.grant, proposal.request
            if proposal.scope != scope or grant is None or edit.target != request.target:
                raise _error()

        def check_pending() -> None:
            if (self._pending.get(reference.proposal_id) is not proposal or self._clock() >= grant.expires
                    or not current() or self._visibility(edit.target) != proposal.visibility_revision):
                raise _error()

        def authorize(phase) -> None:
            with self._lock:
                check_pending()
            if (self._head(edit.target, proposal.visibility_revision)[0] != head
                    or authorize_issuer(grant.issuer.kind, scope, phase) != grant.issuer):
                raise _error()
            with self._lock:
                check_pending()

        head, _ = self._head(edit.target, proposal.visibility_revision)
        if _base(head) != edit.base:
            raise _error(CHANGED)
        return proposal, head, authorize, check_pending

    def _stage(self, reference, scope, current, authorize_issuer, dispatch_id) -> dict:
        proposal, head, authorize, check_pending = self._authorize_apply(reference, scope, current, authorize_issuer)
        request, grant = proposal.request, proposal.grant
        digest, payload, _ = self._replacement(head, request)
        if digest != reference.candidate_sha256:
            raise _error(CHANGED)
        # The request is never resubmitted after entering the original author.
        # Unknown publication is read only via its exact durable receipt.
        with self._lock:
            check_pending()
            if proposal.entered:
                raise _error()
            proposal.entered = True
        try:
            if request.target.kind == "ability":
                staged = passive_protocol.stage(self.protocol_author, head, payload, digest, lambda: authorize("stage"))
            else:
                staged = self.author._stage_workbench_revision(base=head, files=payload,
                    candidate_sha256=digest, authorize=lambda: authorize("stage"))
            with self._lock:
                check_pending()
                key = uuid4().hex
                proposal.staged = _Stage(key, dispatch_id, head, staged, self._clock() + STAGED_SECONDS)
            return {"state": "staged", "stage_id": key, "issuer": grant.issuer.model_dump()}
        except Exception:
            with self._lock:
                self._pending.pop(reference.proposal_id, None)
            raise

    def _commit(self, request: EditCommit, scope: EditScope, current, dispatch_id) -> dict:
        reference = EditReference(proposal_id=request.proposal_id, candidate_sha256=request.candidate_sha256)
        with self._lock:
            proposal = self._match(reference, allow_entered=True)
            staged, grant = proposal.staged, proposal.grant
            if (proposal.scope != scope or staged is None or grant is None or request.stage_id != staged.key
                    or grant.issuer != request.issuer or staged.dispatch_id != dispatch_id
                    or request.target != proposal.request.target or not current()):
                raise _error()
            proposal.staged = None  # Only this commit dispatch can present the stage.
        base, edit = staged.base, proposal.request
        if self._head(edit.target, proposal.visibility_revision)[0] != base:
            raise _error(CHANGED)
        operation, fingerprint = self._operation(scope, reference, edit.target)

        def check_commit():
            if (self._pending.get(reference.proposal_id) is not proposal
                    or self._visibility(edit.target) != proposal.visibility_revision or not current()
                    or self._clock() >= min(staged.expires, grant.expires)):
                raise _error()

        @contextmanager
        def commit_scope():
            directory = self.author.registry.disclosure_directory if edit.target.kind == "tool" else None
            with (self._lock, self.access.workbench_edit_visibility_fence(),
                  directory.workbench_edit_fence if directory is not None else nullcontext()):
                check_commit()
                yield

        try:
            if edit.target.kind == "ability":
                @contextmanager
                def authorized_ability_commit():
                    check_commit()
                    yield

                # The availability owner also reads the protocol author to
                # validate targets, so take its fence before the author lock.
                with self._lock, self.access.workbench_edit_visibility_fence():
                    original = passive_protocol.publish(self.protocol_author, base, staged.candidate,
                        operation, fingerprint, authorized_ability_commit)
            else:
                original = self.author._publish_workbench_revision(
                    base=base, staged=staged.candidate, operation=operation, fingerprint=fingerprint,
                    revision_source={"base": edit.base.model_dump(), "base_candidate_id": base.candidate_id,
                        "base_registration_id": base.registration_id, "reason": edit.reason,
                        "issuer": grant.issuer.model_dump(exclude={"authority_sha256"}), "issuer_operation_id": grant.operation_id,
                        "proposal_id": reference.proposal_id, "source_scope_sha256": canonical_json_hash(scope.receipt_scope())},
                    commit_scope=commit_scope,
                )
        finally:
            with self._lock:
                self._pending.pop(reference.proposal_id, None)
        return self._published(original)

    def _receipt(self, request: EditApply, scope: EditScope, current) -> dict:
        # The live flag is still a hard retrieval gate, even for a known proposal.
        before = self._visibility(request.target)
        operation, fingerprint = self._operation(scope,
            EditReference(proposal_id=request.proposal_id, candidate_sha256=request.candidate_sha256), request.target)
        if request.target.kind == "ability":
            result = passive_protocol.receipt(self.protocol_author, request.target.package_id, request.candidate_sha256, operation, fingerprint)
        else:
            result = self.author._read_workbench_revision_receipt(operation, fingerprint)
        if not current() or self._visibility(request.target) != before:
            raise _error()
        return {"state": "unconfirmed"} if result is None else self._published(result)

    @staticmethod
    def _published(result: dict) -> dict:
        return {"state": "published", "target_id": result["package_id"], "version": result["version"],
                "revision": result["revision"], "candidate_sha256": result["manifest_hash"],
                "registration_id": result["registration_id"], "operation_id": result["operation_id"],
                "runtime_revalidated": False,
                **({"catalog_loaded": result["catalog_loaded"]} if "catalog_loaded" in result else {})}
