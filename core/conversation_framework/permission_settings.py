"""Local-owner settings for the framework, never a registry or a login route."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import Field, TypeAdapter, ValidationError

from core.yichen_llm_workbench.v2.agent_runtime.contracts import ObjectId

from .contracts import FrameworkActor, FrameworkError, PermissionMode, ProjectRight, SessionRight
from .permission_policy import (
    FEATURES, MAX_OPTIONS, MAX_SUBJECTS, PERMISSION_MODES, CustomDecision, PermissionModelOption, Ref,
    RegisteredRoster, ReviewRiskRules, Revision, SubjectCeiling, SubjectPolicy,
)
from .wire import StrictModel

GET_PERMISSIONS = "conversation.framework.permissions.get"
SET_PERMISSIONS = "conversation.framework.permissions.set"
GET_PERMISSION_DEFAULTS = "conversation.framework.permissions.defaults"
PERMISSION_OPERATIONS = frozenset({GET_PERMISSIONS, SET_PERMISSIONS, GET_PERMISSION_DEFAULTS})
_MODEL_OPTIONS = TypeAdapter(list[PermissionModelOption])


class GrantTarget(StrictModel):
    project_id: ObjectId
    conversation_id: ObjectId | None = None


class ReadPermissions(StrictModel):
    subject_id: Ref | None = None
    target: GrantTarget | None = None


class UpdateDefaults(StrictModel):
    kind: Literal["defaults"]
    expected_revision: Revision
    default_mode: PermissionMode
    custom_rules: dict[Ref, CustomDecision] = Field(max_length=MAX_OPTIONS)
    review_risk_rules: ReviewRiskRules | None = None


class UpdateSubject(StrictModel):
    kind: Literal["subject"]
    expected_revision: Revision
    subject_id: Ref
    ceiling: SubjectCeiling


class UpdateGrant(StrictModel):
    kind: Literal["grant"]
    expected_revision: Revision
    subject_id: Ref
    target: GrantTarget
    rights: list[ProjectRight | SessionRight] = Field(max_length=4)


_UPDATE = TypeAdapter(Annotated[UpdateDefaults | UpdateSubject | UpdateGrant, Field(discriminator="kind")])


class PermissionSettings:
    def __init__(self, framework, *, roster, model_options):
        self._framework = framework
        self._roster = roster
        self._model_options = model_options

    def dispatch(self, operation, payload):
        framework = self._framework
        actor = framework._actor()
        if operation == GET_PERMISSION_DEFAULTS:
            if payload != {}:
                raise FrameworkError("permission_request_invalid")
            return framework.permission_defaults(actor)
        if not actor.core_admin:
            raise FrameworkError("permission_settings_denied")
        try:
            request = (ReadPermissions.model_validate(payload) if operation == GET_PERMISSIONS
                       else _UPDATE.validate_python(payload))
        except ValidationError as error:
            raise FrameworkError("permission_request_invalid") from error
        if isinstance(request, ReadPermissions) and request.target is not None and request.subject_id is None:
            raise FrameworkError("permission_request_invalid")
        if isinstance(request, UpdateGrant) and len(request.rights) != len(set(request.rights)):
            raise FrameworkError("permission_request_invalid")

        # Host roster lookups can block on their own storage. Do not hold the framework lock across IPC.
        roster = self._read_roster(actor) if not isinstance(request, UpdateDefaults) else None
        subjects = {} if roster is None else {item.subject_id: item for item in roster.subjects}
        subject_id = getattr(request, "subject_id", None)
        registration = subjects.get(subject_id)
        if subject_id is not None and registration is None:
            raise FrameworkError("permission_subject_unavailable")
        models = self._read_model_options() if not isinstance(request, UpdateGrant) else []
        tools = self._tool_options(actor) if not isinstance(request, UpdateGrant) else ()

        with framework._guard:
            framework._open()
            if framework._actor() != actor:
                raise FrameworkError("actor_denied")
            policy = framework._workspace_permission_policy(actor.workspace_id)
            if isinstance(request, ReadPermissions):
                entry = None if registration is None else policy.subjects.get(subject_id)
                return {
                    "revision": policy.revision, "default_mode": policy.default_mode, "custom_rules": policy.custom_rules.copy(),
                    "review_risk_rules": policy.review_risk_rules.model_dump(mode="json"),
                    "features": list(FEATURES), "models": models, "tool_refs": list(tools),
                    "server_status": roster.server_status,
                    "subjects": [item.model_dump(mode="json", exclude={"registration_revision"}) for item in roster.subjects],
                    "subject": None if registration is None else {
                        "subject_id": subject_id, "revision": 0 if entry is None else entry.revision,
                        "ceiling": (SubjectCeiling() if entry is None else entry.ceiling).model_dump(mode="json"),
                    },
                    "grant": (None if request.target is None else
                              self._grant_view(actor, subject_id, request.target)),
                }
            if isinstance(request, UpdateDefaults):
                self._check_revision(policy.revision, request.expected_revision)
                self._check_refs(request.custom_rules.keys(), policy.custom_rules.keys(), tools)
                risk = request.review_risk_rules or policy.review_risk_rules
                risk_changed = risk != policy.review_risk_rules
                if policy.default_mode != request.default_mode or policy.custom_rules != request.custom_rules or risk_changed:
                    policy = policy.model_copy(update={
                        "revision": policy.revision + 1, "default_mode": request.default_mode,
                        "custom_rules": request.custom_rules,
                        "custom_revision": policy.custom_revision + int(policy.custom_rules != request.custom_rules),
                        "review_risk_rules": risk,
                        "review_risk_revision": policy.review_risk_revision + int(risk_changed),
                    })
                    self._commit(actor, policy)
                result = {"kind": "defaults", "revision": policy.revision, "default_mode": policy.default_mode,
                          "custom_rules": policy.custom_rules.copy(), "review_risk_rules": risk.model_dump(mode="json")}
            elif isinstance(request, UpdateSubject):
                self._require_editable(registration)
                entry = policy.subjects.get(subject_id)
                prior = entry.ceiling if entry is not None else SubjectCeiling()
                revision = entry.revision if entry is not None else 0
                self._check_revision(revision, request.expected_revision)
                self._check_refs(request.ceiling.model_refs, prior.model_refs, (item["ref"] for item in models))
                self._check_refs(request.ceiling.tool_refs, prior.tool_refs, tools)
                if request.ceiling != prior:
                    if entry is None and len(policy.subjects) >= MAX_SUBJECTS:
                        raise FrameworkError("permission_capacity")
                    revision += 1
                    entry = SubjectPolicy(revision=revision, ceiling=request.ceiling)
                    policy = policy.model_copy(update={"revision": policy.revision + 1,
                                                       "subjects": {**policy.subjects, subject_id: entry}})
                    self._commit(actor, policy)
                result = {"kind": "subject", "subject_id": subject_id, "revision": revision,
                          "ceiling": request.ceiling.model_dump(mode="json")}
            else:
                if request.rights:
                    self._require_editable(registration)
                elif registration.core_admin is True:
                    raise FrameworkError("permission_subject_denied")
                view = self._grant_view(actor, subject_id, request.target)
                self._check_revision(view["revision"], request.expected_revision)
                if sorted(request.rights) != view["rights"]:
                    framework.set_grant(**request.target.model_dump(), subject_id=subject_id, rights=frozenset(request.rights),
                                        expected_revision=request.expected_revision,
                                        registered_actor=policy.actor_for(registration, actor.workspace_id), invalidate=False)
                    view = self._grant_view(actor, subject_id, request.target)
                result = {"kind": "grant", **view}
        if isinstance(request, (UpdateDefaults, UpdateSubject)):
            framework._invalidate_stale_approvals(None, None)
        elif isinstance(request, UpdateGrant):
            framework._invalidate_stale_approvals(request.target.project_id, request.target.conversation_id)
        return result

    def _read_roster(self, actor: FrameworkActor) -> RegisteredRoster:
        try:
            roster = RegisteredRoster.model_validate(self._roster())
        except (ValueError, RuntimeError) as error:
            raise FrameworkError("permission_roster_unavailable") from error
        if not any(item.kind == "local_owner" and item.subject_id == actor.subject_id for item in roster.subjects):
            raise FrameworkError("permission_roster_unavailable")
        return roster

    def _read_model_options(self) -> list[dict]:
        try:
            options = _MODEL_OPTIONS.validate_python(self._model_options(), strict=True)
        except (ValueError, RuntimeError) as error:
            raise FrameworkError("permission_catalog_unavailable") from error
        if len(options) > MAX_OPTIONS or len({item.ref for item in options}) != len(options):
            raise FrameworkError("permission_catalog_unavailable")
        return [item.model_dump(mode="json") for item in options]

    def _tool_options(self, actor):
        tools = self._framework._visible_refs(actor, tool=True)
        if len(tools) > MAX_OPTIONS:
            raise FrameworkError("permission_catalog_unavailable")
        return tools

    @staticmethod
    def _check_revision(current, expected):
        if current != expected:
            raise FrameworkError("permission_revision_conflict")

    @staticmethod
    def _check_refs(values, previous, options):
        if not set(values) <= set(options) | set(previous):
            raise FrameworkError("permission_option_unavailable")

    @staticmethod
    def _require_editable(registration):
        if registration.status != "active" or registration.core_admin is not False:
            raise FrameworkError("permission_subject_denied")

    def _commit(self, actor, policy):
        framework = self._framework
        framework._catalog.commit(permission_policies={
            **framework._catalog.state.permission_policies, actor.workspace_id: policy,
        })
        framework._changes.notify_all()

    def _grant_view(self, actor, subject_id, target):
        framework = self._framework
        if target.conversation_id is None:
            record = framework._project(actor, target.project_id, "manage")
            if record.logical:
                raise FrameworkError("grant_denied")
        else:
            _, record = framework._session(actor, target.project_id, target.conversation_id, "manage")
        return {"target": target.model_dump(mode="json"), "subject_id": subject_id,
                "revision": record.revision, "rights": sorted(record.grants.get(subject_id, ()))}
