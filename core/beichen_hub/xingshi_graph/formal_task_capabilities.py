from __future__ import annotations

import hashlib
import json
import copy
import sqlite3
from collections.abc import Callable, Mapping
from typing import Any, Protocol
from uuid import uuid4

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityCatalogSnapshot, CapabilityDefinition, CapabilitySideEffect, ControlMode
from ..capabilities.yichen_gateway import _normalize_xingshi_modified_at, _xingshi_modified_at_schema
from ..errors import HUB_CAPABILITY_ARGUMENTS_INVALID, HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from ..identity_channels import MACHINE_IDENTITY_ATTRIBUTE_KEYS
from .formal_analysis import (
    MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS,
    MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
    XingshiCognitionOldRef,
    XingshiCognitionOperation,
    XingshiCognitionPayload,
    XingshiCognitionProposal,
    XingshiCognitionRevisionProposal,
    XingshiRelatedCognitionSnapshot,
    XingshiEventProposal,
    XingshiFormalProposalEnvelope,
    XingshiFormalTaskKind,
    XingshiJournalProposal,
    XingshiOrganizationMembershipProposal,
    XingshiOrganizationProposal,
    XingshiRelationshipProposal,
    XingshiTemporaryKnowledgeProposal,
    XingshiTargetJournalBinding,
    _daily_period_iso_week,
    _expected_journal_binding,
    _model_visible_formal_value,
    _structure_model_visible_evidence_text,
    _replace_model_source_refs,
    _paginate_model_visible_evidence_batches,
    _sha256_json,
    _formal_source_end_notice,
)
from .formal_material_index import FormalMaterialIndex

_COGNITION_PREPARE_OPERATION = "xingshi.formal.task_bound.cognition.prepare"
_COGNITION_CHANNELS = (
    "tag",
    "synonym",
    "near_synonym",
    "antonym_or_reverse",
)

_REFLECTION_DISPOSITIONS = (
    "no_change",
    "update_reference",
    "replace_persona_prompt",
    "replace_work_mode_prompt",
)
_REFLECTION_ELIGIBILITIES = (
    "empty",
    "not_mature",
    "already_reviewed",
    "evidence_unavailable",
    "due",
)
_REFLECTION_CONTEXT_KEYS = (
    "reflection_context",
    "reflection_task_context",
    "reflection",
)
_REFLECTION_TECHNICAL_KEYS = frozenset(
    {
        "preview_receipt_sha256",
        "evidence_coverage_sha256",
        "coverage_sha256",
        "source_fingerprint_sha256",
        "content_sha256",
        "target_receipt_sha256",
        "input_sha256",
        "daily_source_manifest_sha256",
        "daily_commit_receipt_sha256",
        "formal_run_id",
        "formal_step_id",
        "execution_id",
        "target_revision",
        "revision",
        "run_id",
        "step_id",
    }
)


class _FormalHostBridge(Protocol):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]: ...


_COLLECTION_MODELS = {
    "events": XingshiEventProposal,
    "cognitions": XingshiCognitionProposal,
    "relationships": XingshiRelationshipProposal,
    "temporary_knowledge": XingshiTemporaryKnowledgeProposal,
    "organizations": XingshiOrganizationProposal,
    "organization_memberships": XingshiOrganizationMembershipProposal,
    "journals": XingshiJournalProposal,
}

_TASK_COLLECTIONS = {
    XingshiFormalTaskKind.DAILY_EVENT: frozenset({"events"}),
    XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE: frozenset(
        {"cognitions", "temporary_knowledge"}
    ),
    XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION: frozenset(
        {"relationships", "organizations", "organization_memberships"}
    ),
    XingshiFormalTaskKind.WEEKLY_JOURNAL: frozenset({"journals"}),
    XingshiFormalTaskKind.MONTHLY_JOURNAL: frozenset({"journals"}),
    XingshiFormalTaskKind.YEARLY_JOURNAL: frozenset({"journals"}),
}

_FORM_FIELD_HELP = {
    "events": {
        "summary": "required: the smallest meaningful event statement",
        "source_refs": "required: frozen source aliases supporting this row",
        "notes": "optional: useful context or interpretation",
        "score": "optional: importance score; omit it when there is no supported value",
        "existing_event_id": "optional: stable selector for an existing row",
    },
    "cognitions": {
        "operation": (
            "required: create/replace/merge/split/retag/reweight/retire/no_change; "
            "no_change is a decision about one trusted version-bound cognition "
            "and requires its old_ref, not a task-level empty result"
        ),
        "old_refs": (
            "required: existing cognition selectors from this task's revision-bound "
            "frozen table or successful candidate result; fast map or remembered "
            "IDs cannot replace a trusted row and revision"
        ),
        "outputs": (
            "required: create accepts exactly one output; submit multiple new "
            "cognitions as separate create operations; other output counts follow "
            "the selected operation"
        ),
        "judgment": "required: concise autonomous decision",
        "reasoning": "optional: supporting comparison or boundary notes",
        "outputs[].content": "required for each output",
        "outputs[].source_refs": "optional: actual frozen source aliases, when useful",
        "outputs[].other_fields": "optional: retrieval and interpretation attributes",
    },
    "temporary_knowledge": {
        "operation": "optional: create (default), update, or delete; action=remove only discards a staged draft",
        "knowledge_id": "optional for create; required actual target ID from this task's frozen table for update/delete",
        "expected_modified_at": "required for update/delete: copy modified_at exactly from the frozen target row; the host binds its internal revision",
        "content": "required for create/update: knowledge worth retaining temporarily; omit for delete",
        "source_refs": "optional: actual frozen source aliases, when useful",
        "classification_basis": "optional: why this remains temporary rather than self cognition",
        "notes": "optional: nonempty supporting context",
        "tags": "optional: one or more concise retrieval tags",
    },
    "relationships": {
        "new_local_person": (
            "optional true: explicitly create a new local person without a communication channel; "
            "omit subject_alias on this first call and supply every core field. The host returns "
            "a stable task-local subject_alias for later edits, withdrawal and links. "
            "Never merge people by a name or kinship label"
        ),
        "subject_alias": (
            "required except for explicit new_local_person: host-provided writable subject selector; "
            "never a QQ number, channel account ID, or invented PID. If existing_person=false, "
            "create the complete relationship row before referring to this new person"
        ),
        "source_refs": "optional: actual frozen source aliases supporting the changed row",
        "new_subject_core_fields": (
            "required when creating a person: objective_identity_attributes, "
            "objective_relationships, subjective_relationships, subjective_affinity, "
            "knowledge_and_experiences, and long_term_summary; later updates may omit "
            "unchanged fields. The host adds only confirmed channel identities when present; "
            "a person does not require a communication channel"
        ),
        "objective_identity_attributes": (
            "optional objective-label-to-string map, required (and possibly {}) for a new person; "
            "at most 64 labels, each nonempty and not all whitespace, up to 160 UTF-8 bytes, "
            "with no Unicode control characters (Cc). Custom labels such as 姓名, 职业, "
            "外号, 字号 and nickname are allowed; do not infer provenance from a label's spelling. "
            "Values must be nonempty strings up to 2048 UTF-8 bytes. An explicitly sourced "
            "real name or general personal alias belongs here; a name seen only as a platform "
            "nickname belongs to that channel's nicknames/attributes, not an inferred real name. "
            "Machine person/account IDs and endpoints remain host-owned selectors; a server "
            "owner role or a matching nickname does not establish the native workspace owner"
        ),
        "person_relationship_patches": (
            "optional: upsert/remove only the directed edges that changed; "
            "use host-provided target selectors for real people, never channel account IDs; "
            "inside each patch, relation_labels and source_refs are direct JSON "
            "arrays, never objects such as {item: [...]}"
        ),
        "person_relationship_patches[].relation_labels": (
            "required for an upsert patch: direct JSON string array"
        ),
        "person_relationship_patches[].source_refs": (
            "optional for an upsert patch: direct JSON source-alias array"
        ),
        "person_relationships": "optional: only [] is accepted to explicitly clear every outgoing edge",
        "channel_identity_patches": "optional on an existing person: attach or remove only a frozen channel alias",
        "temporary_notes": "optional: short-lived person notes",
        "clear_temporary_notes": (
            "optional update-only true flag: remove expired temporary notes; "
            "do not send it with temporary_notes"
        ),
    },
    "organizations": {
        "organization_kind": "required: organization type",
        "title": "required: stable organization name",
        "source_refs": "optional: actual frozen source aliases, when useful",
        "other_fields": "optional: interpretation and notes",
    },
    "organization_memberships": {
        "operation": "required: upsert a supported membership or remove a former one",
        "organization_id": "required: selected organization",
        "person_subject_alias": (
            "required: host-provided person selector; when its relationship row says "
            "existing_person=false, stage that person's complete relationship row first; "
            "never substitute QQ numbers or channel account IDs for real people"
        ),
        "relation_label": "required only for upsert: explicitly supported membership relation",
        "source_refs": "optional: actual frozen source aliases, when useful",
        "notes": "optional: supporting context",
    },
    "journals": {
        "title": "required: journal title",
        "content": "required: journal body",
        "source_refs": (
            "optional, usually omitted: use actual whole-record aliases from this task; "
            "never expand an upstream journal's historical references or reuse historical "
            "aliases from the target snapshot/table; old references are not merged automatically"
        ),
        "last_month_plan_review": "optional monthly field",
        "new_month_plan": "optional monthly field",
    },
}


def _source_refs_schema() -> dict[str, Any]:
    return {
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": 1024},
        "uniqueItems": True,
        "maxItems": 128,
    }


def _required_source_refs_schema() -> dict[str, Any]:
    return {**_source_refs_schema(), "minItems": 1}


def _search_terms_schema() -> dict[str, Any]:
    return {
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": 512},
        "minItems": 1,
        "uniqueItems": True,
        "maxItems": 64,
    }


def _reflection_form_schema() -> dict[str, Any]:
    """Expose only the semantic reflection form; bindings stay host-owned."""
    return {
        "action": {
            "type": "string",
            "enum": ["overview", "read", "submit", "remove"],
        },
        "page": {"type": "integer", "minimum": 0},
        "disposition": {
            "type": "string",
            "enum": list(_REFLECTION_DISPOSITIONS),
        },
        "score": {"type": "integer", "minimum": 1, "maximum": 10},
        "rationale": {"type": "string", "minLength": 1, "maxLength": 16384},
        "thought": {"type": "string", "maxLength": 16384},
        "reference_content": {"type": "string", "minLength": 1, "maxLength": 16384},
        "reference_reason": {"type": "string", "maxLength": 4096},
        "work_mode_id": {"type": "integer", "minimum": 1, "maximum": 65535},
        "replacement_utf8": {
            "type": "string",
            "minLength": 1,
            "maxLength": 262144,
        },
    }


def _row_schema(
    title: str,
    properties: dict[str, Any],
    required: tuple[str, ...],
) -> dict[str, Any]:
    return {
        "title": title,
        "type": "object",
        "properties": properties,
        "required": list(required),
        "additionalProperties": False,
    }


def _stage_item_schema(task_kind: XingshiFormalTaskKind | None = None) -> dict[str, Any]:
    text = {"type": "string", "minLength": 1, "maxLength": 262144}
    content = {**text, "maxLength": MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS}
    short_text = {"type": "string", "minLength": 1, "maxLength": 8192}
    tags = {
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": 160},
        "minItems": 1,
        "maxItems": 32,
        "uniqueItems": True,
    }
    cognition_row = _row_schema(
        "cognition output row",
        {
            "cognition_id": {"type": "string", "maxLength": 160},
            "content": content,
            "notes": text,
            "score": {"type": "integer", "minimum": 1, "maximum": 100},
            "tags": tags,
            "short_summary": short_text,
            "domain": {"type": "string", "maxLength": 512},
            "action_hint": short_text,
            "classification_basis": short_text,
            "source_refs": _source_refs_schema(),
        },
        (
            "content",
        ),
    )
    cognition_operation = _row_schema(
        "cognition operation form",
        {
            "operation": {
                "type": "string",
                "enum": [
                    "create",
                    "replace",
                    "merge",
                    "split",
                    "retag",
                    "reweight",
                    "retire",
                    "no_change",
                ],
            },
            "old_refs": {
                "type": "array",
                "description": (
                    "使用本任务冻结表或成功的候选结果中具有可信 revision 的完整认知行；快速映射或记忆中的认知 ID 不能代替版本绑定。只填写 cognition_id，宿主绑定真实 revision。"
                ),
                "items": _row_schema(
                    "existing cognition selector",
                    {
                        "cognition_id": {"type": "string", "maxLength": 160},
                    },
                    ("cognition_id",),
                ),
                "maxItems": 10000,
            },
            "outputs": {"type": "array", "items": cognition_row, "maxItems": 128},
            "judgment": short_text,
            "reasoning": text,
        },
        ("operation", "old_refs", "outputs", "judgment"),
    )
    channel_selector = _row_schema(
        "channel selector",
        {
            "key": {"type": "string", "maxLength": 160},
            "value": {"type": "string", "maxLength": 2048},
        },
        ("key", "value"),
    )
    relation_labels = {
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": 2048},
        "minItems": 1,
        "maxItems": 32,
        "uniqueItems": True,
    }

    def relationship_target_forms(
        title: str,
        properties: dict[str, Any],
        required: tuple[str, ...],
    ) -> list[dict[str, Any]]:
        selectors = (
            (
                "target_subject_alias",
                {"type": "string", "pattern": "^P[0-9]{6}$"},
            ),
            (
                "target_person_id",
                {"type": "string", "minLength": 1, "maxLength": 160},
            ),
            ("target_channel_identity", channel_selector),
        )
        return [
            _row_schema(
                title,
                {selector: schema, **properties},
                (selector, *required),
            )
            for selector, schema in selectors
        ]

    relationship_patch = {
        "oneOf": [
            *relationship_target_forms(
                "upsert directed relation A --[R]--> B",
                {
                    "operation": {"const": "upsert"},
                    "relation_labels": relation_labels,
                    "source_refs": _source_refs_schema(),
                },
                ("operation", "relation_labels"),
            ),
            *relationship_target_forms(
                "remove directed relation A --[R]--> B",
                {"operation": {"const": "remove"}},
                ("operation",),
            ),
        ]
    }
    channel_identity_patch = _row_schema(
        "change one confirmed channel identity",
        {
            "operation": {"type": "string", "enum": ["upsert", "remove"]},
            "channel_alias": {"type": "string", "pattern": "^C[0-9]{6}$"},
        },
        ("operation", "channel_alias"),
    )
    knowledge_fields = {
        "knowledge_id": {"type": "string", "maxLength": 160},
        "content": content,
        "classification_basis": short_text,
        "notes": text,
        "tags": tags,
        "source_refs": _source_refs_schema(),
    }
    return {
        "oneOf": [
            _row_schema(
                "event row",
                {
                    "existing_event_id": {"type": "string", "maxLength": 160},
                    "summary": short_text,
                    "notes": text,
                    "score": {"type": "integer", "minimum": 1, "maximum": 100},
                    "source_refs": _required_source_refs_schema(),
                },
                ("summary", "source_refs"),
            ),
            cognition_operation,
            {"oneOf": [
                _row_schema("create temporary knowledge", {
                    "operation": {"const": "create"}, **knowledge_fields,
                }, ("content",)),
                _row_schema("update temporary knowledge", {
                    "operation": {"const": "update"}, **knowledge_fields,
                    "expected_modified_at": _xingshi_modified_at_schema(),
                }, ("operation", "knowledge_id", "expected_modified_at", "content")),
                _row_schema("delete temporary knowledge", {
                    "operation": {"const": "delete"},
                    "knowledge_id": knowledge_fields["knowledge_id"],
                    "expected_modified_at": _xingshi_modified_at_schema(),
                    "source_refs": _source_refs_schema(),
                }, ("operation", "knowledge_id", "expected_modified_at")),
            ]},
            {
                **_row_schema(
                    "relationship row",
                    {
                        "subject_alias": {"type": "string", "pattern": "^P[0-9]{6}$"},
                        "new_local_person": {"const": True},
                        "objective_identity_attributes": {
                            "type": "object",
                            "maxProperties": 64,
                            "propertyNames": {
                                "minLength": 1,
                                "maxLength": 160,
                                "pattern": r"^(?!\s*$)[^\x00-\x1f\x7f-\x9f]+$",
                                "not": {"enum": sorted(MACHINE_IDENTITY_ATTRIBUTE_KEYS)},
                            },
                            "additionalProperties": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 2048,
                                "pattern": r"\S",
                            },
                            "description": "最多64项客观属性，标签自定义，可用姓名、职业、外号、字号或nickname等；标签非空且不全为空白，UTF-8不超过160字节，不含Unicode控制字符（Cc），值为非空且不全为空白的字符串，UTF-8不超过2048字节。不重命名旧标签，不凭标签词名猜归属：来源明确的真实姓名或通用外号可登记在此，仅来自QQ等平台昵称的值归对应渠道nicknames/attributes，不能推成真实姓名。PID、账号、域和endpoint是宿主机器身份选择器，不写入本字段；服务器owner角色或同名昵称不等于原生工作区主人。",
                        },
                        "objective_relationships": {
                            "type": "array",
                            "items": short_text,
                        },
                        "subjective_relationships": {
                            "type": "array",
                            "items": short_text,
                        },
                        "subjective_affinity": {
                            "type": "integer",
                            "minimum": -100,
                            "maximum": 200,
                        },
                        "knowledge_and_experiences": {
                            "type": "array",
                            "items": short_text,
                        },
                        "long_term_summary": {"type": "string", "maxLength": 1024},
                        "temporary_notes": {**text, "minLength": 1},
                        "clear_temporary_notes": {"const": True},
                        "person_relationships": {
                            "type": "array",
                            "maxItems": 0,
                        },
                        "person_relationship_patches": {
                            "type": "array",
                            "items": relationship_patch,
                            "minItems": 1,
                            "maxItems": 1024,
                        },
                        "channel_identity_patches": {
                            "type": "array",
                            "items": channel_identity_patch,
                            "minItems": 1,
                            "maxItems": 64,
                        },
                        "source_refs": _source_refs_schema(),
                    },
                    (),
                ),
                "allOf": [{"oneOf": [
                    {"required": ["subject_alias"],
                     "not": {"required": ["new_local_person"]}},
                    {"required": [
                        "new_local_person", "objective_identity_attributes",
                        "objective_relationships", "subjective_relationships",
                        "subjective_affinity", "knowledge_and_experiences",
                        "long_term_summary",
                    ], "not": {"anyOf": [
                        {"required": ["subject_alias"]},
                        {"required": ["channel_identity_patches"]},
                        {"required": ["clear_temporary_notes"]},
                    ]}},
                ]}],
                "not": {
                    "required": [
                        "person_relationships",
                        "person_relationship_patches",
                    ]
                },
            },
            _row_schema(
                "organization row",
                {
                    "organization_id": {"type": "string", "maxLength": 160},
                    "organization_kind": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 160,
                    },
                    "title": {"type": "string", "maxLength": 2048},
                    "perception": text,
                    "member_notes": text,
                    "acquaintance_notes": text,
                    "memo": text,
                    "tags": tags,
                    "source_refs": _source_refs_schema(),
                },
                ("organization_kind", "title"),
            ),
            {
                "oneOf": [
                    _row_schema(
                        "upsert organization membership",
                        {
                            "operation": {"const": "upsert"},
                            "organization_id": {"type": "string", "maxLength": 160},
                            "person_subject_alias": {"type": "string", "pattern": "^P[0-9]{6}$"},
                            "relation_label": {"type": "string", "minLength": 1, "maxLength": 2048},
                            "notes": text,
                            "source_refs": _source_refs_schema(),
                        },
                        ("operation", "organization_id", "person_subject_alias", "relation_label"),
                    ),
                    _row_schema(
                        "remove organization membership",
                        {
                            "operation": {"const": "remove"},
                            "organization_id": {"type": "string", "maxLength": 160},
                            "person_subject_alias": {"type": "string", "pattern": "^P[0-9]{6}$"},
                            "source_refs": _source_refs_schema(),
                        },
                        ("operation", "organization_id", "person_subject_alias"),
                    ),
                ]
            },
            _row_schema(
                "journal row",
                {
                    "title": {"type": "string", "maxLength": 2048},
                    "content": content,
                    **({"last_month_plan_review": text, "new_month_plan": text}
                       if task_kind in {None, XingshiFormalTaskKind.MONTHLY_JOURNAL} else {}),
                    "source_refs": _source_refs_schema(),
                },
                ("title", "content"),
            ),
        ]
    }


def _action_form(
    title: str,
    action: str,
    properties: dict[str, Any] | None = None,
    required: tuple[str, ...] = (),
) -> dict[str, Any]:
    return _row_schema(
        title,
        {"action": {"const": action}, **(properties or {})},
        ("action", *required),
    )


def _source_input_schema(task_kind: XingshiFormalTaskKind | None = None) -> dict[str, Any]:
    return {
        "type": "object",
        "oneOf": [
            _action_form("source overview", "overview"),
            _action_form("read complete formal tool result byte range", "result", {
                "result_ref": {"type": "string", "minLength": 1, "maxLength": 128},
                "byte_start": {"type": "integer", "minimum": 0},
            }, ("result_ref", "byte_start")),
            _action_form("read legacy formal tool result page", "result", {
                "result_ref": {"type": "string", "minLength": 1, "maxLength": 128},
                "page": {"type": "integer", "minimum": 0},
            }, ("result_ref", "page")),
            _action_form(
                "read current table form",
                "table",
                {
                    "collection": {
                        "type": "string",
                        "enum": [collection for collection in _COLLECTION_MODELS
                                 if task_kind is None or collection in _TASK_COLLECTIONS[task_kind]],
                    },
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                },
                ("collection",),
            ),
            _action_form(
                "read frozen source page",
                "page",
                {"page": {"type": "integer", "minimum": 0}},
                ("page",),
            ),
            _action_form(
                "reread one frozen source",
                "read",
                {
                    "source_alias": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 1024,
                    },
                    "page": {"type": "integer", "minimum": 0},
                    "page_bytes": {"type": "integer", "minimum": 4096, "maximum": MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES},
                },
                ("source_alias",),
            ),
        ],
    }


def _cognition_input_schema() -> dict[str, Any]:
    candidate_alias = {
        "type": "string",
        "pattern": "^C[0-9]{6}$",
        "description": (
            "仅复用本工具在当前正式任务返回的别名。新建候选省略 candidate_alias，由宿主分配；不得编造 C000001。"
        ),
    }
    return {
        "type": "object",
        "description": (
            "仅支持 list/read/remove/upsert，无 overview 或独立 describe 工具。仅有必要认知候选时才 upsert；新候选需 candidate_statement、四组非空搜索词，source_refs 可省略，并省略 candidate_alias。暂存 old_refs 可选本任务具有可信 revision 的冻结表行或成功候选结果的完整认知。"
        ),
        "oneOf": [
            _action_form(
                "list task-local cognition candidates (not overview)", "list"
            ),
            _action_form(
                "read one task-local cognition candidate returned earlier",
                "read",
                {"candidate_alias": candidate_alias},
                ("candidate_alias",),
            ),
            _action_form(
                "remove one task-local cognition candidate returned earlier",
                "remove",
                {"candidate_alias": candidate_alias},
                ("candidate_alias",),
            ),
            _action_form(
                "create a new cognition candidate or refresh a returned candidate",
                "upsert",
                {
                    "candidate_alias": candidate_alias,
                    "candidate_statement": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 32768,
                        "description": (
                            "稳定候选陈述，upsert 时必填。"
                        ),
                    },
                    "synonym_terms": {
                        **_search_terms_schema(),
                        "description": (
                            "必填的非空直接同义搜索词。"
                        ),
                    },
                    "near_synonym_terms": {
                        **_search_terms_schema(),
                        "description": (
                            "必填的非空邻近或相关搜索词，独立于直接同义词。"
                        ),
                    },
                    "antonym_or_reverse_terms": {
                        **_search_terms_schema(),
                        "description": (
                            "必填的非空反例、逆向或对立搜索词。"
                        ),
                    },
                    "tags": {
                        **_search_terms_schema(),
                        "description": (
                            "必填的非空宽泛主题、领域或方法线索，不只复述候选句。"
                        ),
                    },
                    "source_refs": {
                        **_source_refs_schema(),
                        "description": (
                            "可选：实际支持此候选的冻结来源别名。"
                        ),
                    },
                },
                (
                    "candidate_statement",
                    "synonym_terms",
                    "near_synonym_terms",
                    "antonym_or_reverse_terms",
                    "tags",
                ),
            ),
        ],
    }


def _flat_stage_upsert_forms(
    collection: str,
    form: dict[str, Any],
) -> list[dict[str, Any]]:
    variants = form.get("oneOf")
    if variants is None:
        variants = [form]
    if not isinstance(variants, list) or not variants:
        raise ValueError("xingshi.formal.stage_schema_invalid")

    flattened: list[dict[str, Any]] = []
    for variant in variants:
        if not isinstance(variant, dict):
            raise ValueError("xingshi.formal.stage_schema_invalid")
        properties = variant.get("properties")
        required = variant.get("required")
        if not isinstance(properties, dict) or not isinstance(required, list):
            raise ValueError("xingshi.formal.stage_schema_invalid")
        if {"action", "collection"}.intersection(properties):
            raise ValueError("xingshi.formal.stage_schema_invalid")
        flattened.append(
            {
                **variant,
                "title": f"upsert {collection}: {variant.get('title', 'row')}",
                "properties": {
                    "action": {"const": "upsert"},
                    "collection": {"const": collection},
                    **properties,
                },
                "required": ["action", "collection", *required],
            }
        )
    return flattened


def _stage_input_schema(task_kind: XingshiFormalTaskKind | None = None) -> dict[str, Any]:
    forms = _stage_item_schema(task_kind)["oneOf"]
    collections = (
        "events",
        "cognitions",
        "temporary_knowledge",
        "relationships",
        "organizations",
        "organization_memberships",
        "journals",
    )
    if len(forms) != len(collections):
        raise ValueError("xingshi.formal.stage_schema_invalid")
    upsert_forms = [
        upsert_form
        for collection, form in zip(collections, forms, strict=True)
        if task_kind is None or collection in _TASK_COLLECTIONS[task_kind]
        for upsert_form in _flat_stage_upsert_forms(collection, form)
    ]
    return {
        "type": "object",
        "oneOf": [
            *upsert_forms,
            _action_form(
                "remove one staged item",
                "remove",
                {
                    "collection": {
                        "type": "string",
                        "enum": [collection for collection in collections
                                 if task_kind is None or collection in _TASK_COLLECTIONS[task_kind]],
                    },
                    "item_key": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 256,
                    },
                },
                ("collection", "item_key"),
            ),
        ],
    }


def _reflection_input_schema() -> dict[str, Any]:
    form = _reflection_form_schema()
    submit_fields = {
        key: value for key, value in form.items() if key not in {"action", "page"}
    }
    return {
        "type": "object",
        "oneOf": [
            _action_form("reflection overview", "overview"),
            _action_form(
                "read reflection context or one evidence page",
                "read",
                {"page": form["page"]},
            ),
            _action_form("remove reflection draft", "remove"),
            _action_form(
                "submit reflection draft",
                "submit",
                submit_fields,
                ("disposition", "rationale"),
            ),
        ],
    }


def project_formal_task_tools(
    catalog: CapabilityCatalogSnapshot,
    task_kind: XingshiFormalTaskKind | str,
) -> CapabilityCatalogSnapshot:
    """Narrow model forms while retaining the authoritative capability definitions."""
    kind = XingshiFormalTaskKind(task_kind)
    hidden = (
        frozenset()
        if kind == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE
        else frozenset({"beichen.xingshi.formal_task.cognition", "beichen.xingshi.formal_task.reflection"})
    )
    projected = CapabilityCatalogSnapshot.create(
        generation=catalog.generation,
        work_mode_id=catalog.work_mode_id,
        control_mode=catalog.control_mode,
        capabilities=list(catalog.capabilities),
        packages=list(catalog.packages),
        disclosure_directory=catalog.disclosure_directory,
        provider_capability_ids=[item for item in catalog.provider_capability_ids if item not in hidden],
    )
    schemas = {
        "beichen.xingshi.formal_task.source": _source_input_schema(kind),
        "beichen.xingshi.formal_task.stage": _stage_input_schema(kind),
    }
    stage_description = (
        "按本链表单暂存业务成果。upsert 的 action、collection 与业务字段都放顶层，不包装 item；数组直接传 JSON 数组。"
        "action=remove 仅撤销一项草案，不删除已保存记录。自选 source_refs 使用本任务返回的实际来源短别名。"
    )
    if kind == XingshiFormalTaskKind.DAILY_EVENT:
        stage_description += "事件保留少量支持整件事的实际直接来源，source_refs 必填，不需逐句配证或列出全部已读来源。"
    elif kind == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE:
        stage_description += (
            "认知与临时知识 source_refs 可省略。认知 old_refs 仅填写本任务冻结表或成功候选结果的真实 cognition_id，由宿主绑定版本。"
            "临时知识 operation 默认为 create；update/delete 使用冻结表真实 knowledge_id，并原样使用该行 modified_at 作为 expected_modified_at，内部版本由宿主绑定。delete 不填正文或内容属性。"
        )
    elif kind == XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION:
        stage_description += (
            "source_refs 可省略。人物、有向边和成员必须使用真实宿主选择器，QQ号或渠道账号不是人物ID。existing_person=false 时先暂存完整人物关系行，由宿主分配 PID_。"
            "没有现成别名的新人物首次填 new_local_person=true 和完整核心字段，不填 subject_alias；宿主返回可复用别名，人物可无渠道且不按同名或称谓合并。"
            "person_relationship_patches 内的 relation_labels/source_refs 必须直接传 JSON 数组，不用 {item:[...]} 包装。"
            "人物行省略有向边即保留旧边，局部修改用 person_relationship_patches，只有清空全部出向边才用 person_relationships=[]。既有人物 channel_identity_patches 只改冻结渠道别名。暂存成员前先暂存组织，新人物还须先有完整关系行。"
        )
    else:
        stage_description += (
            "日记 source_refs 可省略且通常不填；自选引用使用实际整体来源别名，不展开下级日记历史引用或复用目标表历史别名，旧稿引用不自动累加。"
        )
    for definition in projected.capabilities:
        schema = schemas.get(definition.capability_id)
        if schema is not None and definition.capability_id in projected.provider_capability_ids:
            projected = projected.with_provider_tool_projection(
                capability_id=definition.capability_id,
                tool=definition.to_tool_definition().model_copy(update={
                    "parameters": schema,
                    **({"description": stage_description} if definition.capability_id.endswith(".stage") else {}),
                }),
            )
    return projected


class _FormalArtifactStore(Protocol):
    def material_resolver(self, binding: dict[str, Any]) -> FormalMaterialIndex: ...
    def ensure_formal_task_binding(self, beichen_run_id: str, source_metadata: dict[str, Any]) -> dict[str, Any]: ...
    def load_formal_reflection_state(self, binding: dict[str, Any]) -> dict[str, Any]: ...
    def save_formal_tool_result(self, beichen_run_id: str, value: dict[str, Any]) -> dict[str, Any]: ...
    def read_formal_tool_result(self, beichen_run_id: str, result_ref: str, page: int | None = None, *, byte_start: int | None = None, maximum_payload_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES) -> dict[str, Any]: ...
    def ensure_formal_task_state(
        self, beichen_run_id: str, source_metadata: dict[str, Any]
    ) -> dict[str, Any]: ...

    def load_reading_view(self, view_sha256: str) -> dict[str, Any]: ...

    def mutate_formal_task_state(
        self,
        beichen_run_id: str,
        source_metadata: dict[str, Any],
        mutate: Any,
    ) -> dict[str, Any]: ...

    def finish_formal_task_state(
        self,
        beichen_run_id: str,
        source_metadata: dict[str, Any],
        mutate: Any,
    ) -> dict[str, Any]: ...


class _SourceAliasResolver:
    def __init__(self, index: FormalMaterialIndex, *, to_alias: bool = False):
        self.index, self.to_alias = index, to_alias

    def get(self, value: str, default: Any = None) -> Any:
        result = self.index.source_alias(value) if self.to_alias else self.index.source_ref(value)
        return default if result is None else result

    def __contains__(self, value: str) -> bool:
        return self.get(value) is not None

    def __getitem__(self, value: str) -> str:
        result = self.get(value)
        if result is None:
            raise KeyError(value)
        return result


class _ResultRead(dict):
    """A budgeted result range must never be spilled into another result."""


class _PersistedMutationResult(dict):
    """The callback has durably changed task state before publication."""


class _Handler:
    def __init__(
        self, callback: Callable[[dict[str, Any], ToolExecutionContext], Any],
        bound_result: Callable[[Any, ToolExecutionContext], Any],
        *, side_effect: CapabilitySideEffect,
    ) -> None:
        self._callback = callback
        self._bound_result = bound_result
        self._side_effect = side_effect

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> Any:
        value = self._callback(arguments, context)
        try:
            return self._bound_result(value, context)
        except (OSError, ValueError, sqlite3.Error) as error:
            if self._side_effect != CapabilitySideEffect.WRITE or not isinstance(value, _PersistedMutationResult):
                raise
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                "The formal mutation completed, but its result could not be published durably.",
                details={"side_effect_persisted": True, "result_publication_failed": True,
                         **{key: value[key] for key in ("collection", "candidate_alias", "finished", "decision", "counts") if isinstance(value, dict) and key in value}},
            ) from error


class XingshiFormalTaskCapabilityProvider:
    """Task-local tools for one autonomous formal cognition Run."""

    provider_id = "xingshi.formal_task"

    def __init__(
        self,
        artifact_store_provider: Callable[[], _FormalArtifactStore | None],
        bridge: _FormalHostBridge | None = None,
        *,
        notebook_repository_provider: Callable[[], Any] | None = None,
    ) -> None:
        self._artifact_store_provider = artifact_store_provider
        self._bridge = bridge
        self._notebook_repository_provider = notebook_repository_provider

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            self._cap(
                "beichen.xingshi.formal_task.source",
                "xingshi_formal_source",
                (
                    "读取本次正式任务冻结的来源：overview 列来源部分，page 读有序批次，read 按短别名读有界片段页，table 返回本链允许集合的可填表单和冻结业务行。fragment_index/count 是展示顺序，source_fragment_index/count 保留原始冻结顺序；content_serialized_json=true 表示有序文本是序列化 JSON。周期任务的 journals 表为同周期目标基线，不是本次增量或上游来源；按需使用冻结来源。read/stage 仅使用本工具返回的短 source_alias，source_selection 摘要不是别名。任务身份与产物绑定均来自当前 Run。"
                ),
                {},
                self._source,
                strict=False,
                input_schema=_source_input_schema(),
            ),
            self._cap(
                "beichen.xingshi.formal_task.cognition",
                "xingshi_formal_cognition",
                (
                    "管理本次正式任务的临时认知候选，仅支持 list/read/remove/upsert，无 overview 或另一个 describe 工具。upsert 向可信宿主提交候选和模型选择的四组独立非空搜索词；tags 应为更宽的主题、领域或方法，不只是复述候选句。宿主保存去重后的完整旧认知及命中渠道；复用本次返回的 candidate_alias 可更新搜索词并刷新候选。list/read 查看任务内工作区，read 返回完整候选，remove 丢弃候选。本工具不决定最终认知操作，也不写认知表。task_bound_cognition_query_too_broad 时在同任务内缩窄或改写四组词再试。创建候选需 candidate_statement 和四组非空词，source_refs 可省略，并省略 candidate_alias，由宿主返回别名；不得猜测 C000001。暂存 old_refs 可选本任务具有可信 revision 的冻结表行或成功候选结果返回的完整旧认知行；只有业务 ID 而没有本轮可信版本绑定的普通上文、快速映射或旧任务线索不能充当 old_refs。"
                ),
                {},
                self._cognition_workspace,
                side_effect=CapabilitySideEffect.WRITE,
                strict=False,
                input_schema=_cognition_input_schema(),
            ),
            self._cap(
                "beichen.xingshi.formal_task.stage",
                "xingshi_formal_stage",
                (
                    "使用本链表单显示的业务字段暂存一项业务变更，action=remove 仅撤销草案。upsert 的 action、collection 和业务字段都放顶层，不包装 item，所有数组直接传 JSON 数组。事件保留少量实际直接来源；非事件 source_refs 可省略，日记通常不填。自选来源只用本任务返回的整体来源短别名，不展开下级日记历史来源，不猜别名或复用目标表历史别名，日记旧引用不自动累加。临时知识 operation 默认为 create；update/delete 用冻结表真实 knowledge_id 并原样使用该行 modified_at 作为 expected_modified_at，内部版本由宿主绑定；delete 不填正文和内容属性。人物、有向边与成员使用真实宿主选择器，QQ号或渠道账号不是人物ID。没有现成别名的新人物首次填 new_local_person=true 和完整核心字段，不填 subject_alias；宿主返回可复用别名，人物可无渠道且不按同名或称谓合并。existing_person=false 时先暂存完整人物关系行，由宿主分配 PID_；人物行省略有向边即保留旧边，局部修改用 person_relationship_patches，只有清空全部出向边才用 person_relationships=[]。person_relationship_patches 内的 relation_labels/source_refs 必须直接传 JSON 数组，不用 {item:[...]} 包装。既有人物 channel_identity_patches 只改冻结渠道别名。暂存成员前先暂存组织，新人物还须先有完整关系行。"
                ),
                {},
                self._stage,
                side_effect=CapabilitySideEffect.WRITE,
                strict=False,
                input_schema=_stage_input_schema(),
            ),
            self._cap(
                "beichen.xingshi.formal_task.review",
                "xingshi_formal_review",
                (
                    "按需读取本任务已暂存的业务内容及封存状态，用于自主复查或续跑。本工具不要求固定调用顺序。动态注入的账本表示当前工作，正常执行不必先查账本。"
                ),
                {},
                self._review,
                side_effect=CapabilitySideEffect.READ,
            ),
            self._cap(
                "beichen.xingshi.formal_task.reflection",
                "xingshi_formal_reflection",
                (
                    "处理本次正式任务附带的自我反思表单。按需用 overview/read 读取宿主反思上下文和冻结证据页，再提交表单要求的语义决定或删除草稿。需要反思时，必须留下有效草稿才可完成任务；无需修改时也应提交 no_change。"
                ),
                {},
                self._reflection,
                side_effect=CapabilitySideEffect.WRITE,
                strict=False,
                input_schema=_reflection_input_schema(),
            ),
            self._cap(
                "beichen.xingshi.formal_task.finish",
                "xingshi_formal_finish",
                (
                    "业务表工作完成后封存本次正式任务成果。任务账可用于当前工作记忆并在完成后清理；是否使用及研究顺序自主。封存不是正式表提交；宿主通过原有交付和提交回执确认真实成功，无需再调用模型生成自然报告。旧 finished 结果只读兼容。"
                ),
                {},
                self._finish,
                side_effect=CapabilitySideEffect.WRITE,
            ),
        )

    @staticmethod
    def _search_terms_schema() -> dict[str, Any]:
        return _search_terms_schema()

    def _bound(
        self, context: ToolExecutionContext
    ) -> tuple[_FormalArtifactStore, str, dict[str, Any], dict[str, Any]]:
        store, beichen_run_id, metadata, binding = self._bound_binding(context)
        state = store.ensure_formal_task_state(beichen_run_id, metadata)
        if state["binding"] != binding:
            raise ValueError("xingshi.formal.task_binding_mismatch")
        return store, beichen_run_id, metadata, state

    def _bound_binding(
        self, context: ToolExecutionContext
    ) -> tuple[_FormalArtifactStore, str, dict[str, Any], dict[str, Any]]:
        root_event = context.root_event
        if root_event is None:
            raise ValueError("xingshi.formal.task_context_missing")
        metadata = dict(root_event.source.metadata)
        if (
            root_event.source.adapter != "xingshi_formal"
            or metadata.get("tool_policy") != "formal_long_task"
        ):
            raise ValueError("xingshi.formal.task_context_invalid")
        actor = getattr(root_event, "actor", None)
        owner_id = str(getattr(actor, "external_id", "") or "").strip()
        if owner_id:
            if metadata.get("formal_artifact_owner_id", owner_id) != owner_id:
                raise ValueError("xingshi.formal.task_owner_binding_invalid")
            metadata["formal_artifact_owner_id"] = owner_id
        store = self._artifact_store_provider()
        if store is None:
            raise ValueError("xingshi.formal.task_store_unavailable")
        beichen_run_id = str(context.run_id)
        binding = store.ensure_formal_task_binding(beichen_run_id, metadata)
        return store, beichen_run_id, metadata, binding

    def _reading_workset(
        self,
        store: _FormalArtifactStore,
        state: Mapping[str, Any],
    ) -> dict[str, Any]:
        return {"reading_view": store.material_resolver(dict(state["binding"]))}

    @staticmethod
    def _aliases(
        reading_view: FormalMaterialIndex,
    ) -> tuple[_SourceAliasResolver, _SourceAliasResolver]:
        return _SourceAliasResolver(reading_view), _SourceAliasResolver(reading_view, to_alias=True)

    @staticmethod
    def _visible_batch(
        batch: Mapping[str, Any],
        ref_to_alias: Mapping[str, str],
        *,
        page: int,
        page_count: int,
    ) -> dict[str, Any]:
        del ref_to_alias
        records = [
            XingshiFormalTaskCapabilityProvider._visible_source_record(record)
            for record in batch.get("records") or []
            if isinstance(record, Mapping)
        ]
        return {
            "page": page,
            "page_count": page_count,
            "next_page": page + 1 if page + 1 < page_count else None,
            "has_more": page + 1 < page_count,
            "records": records,
        }

    @staticmethod
    def _visible_source_record(record: Mapping[str, Any]) -> dict[str, Any]:
        source_aliases = [
            str(value) for value in record.get("allowed_source_refs") or []
        ]
        value: dict[str, Any] = {"source_aliases": source_aliases}
        if "content" in record:
            value["content"] = record["content"]
        else:
            value.update(
                fragment_index=record.get("fragment_index"),
                fragment_count=record.get("fragment_count"),
                text=record.get("text", ""),
            )
            for field in (
                "source_fragment_index",
                "source_fragment_count",
                "content_serialized_json",
            ):
                if field in record:
                    value[field] = record[field]
        if not source_aliases:
            value["structural_context"] = True
        return value

    @staticmethod
    def _source_read_pages(
        alias: str,
        records: list[dict[str, Any]],
        *, page_budget_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
    ) -> list[list[dict[str, Any]]]:
        pages: list[list[dict[str, Any]]] = []
        current: list[dict[str, Any]] = []
        for record in records:
            candidate = {
                "source_alias": alias,
                "page": 999999,
                "page_count": 999999,
                "next_page": 999999,
                "has_more": True,
                "notice": _formal_source_end_notice(whole_source=False),
                "records": [*current, record],
                "page_bytes": page_budget_bytes,
                "next_read_request": {"action": "read", "source_alias": alias, "page": 999999, "page_bytes": page_budget_bytes},
            }
            candidate_bytes = len(
                json.dumps(
                    candidate,
                    ensure_ascii=False,
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
            if not current and candidate_bytes > page_budget_bytes:
                raise ValueError("xingshi.formal.model_source_read_page_too_large")
            if current and candidate_bytes > page_budget_bytes:
                pages.append(current)
                current = [record]
            else:
                current.append(record)
        if current:
            pages.append(current)
        return pages

    def _exact_source_pages(
        self, reading_view: FormalMaterialIndex, alias: str, source_ref: str,
        *, page_budget_bytes: int,
    ) -> dict[str, int]:
        stored = reading_view.exact_metadata(alias, page_budget_bytes)
        if stored is not None:
            return stored
        raw = reading_view.source_records(source_ref)
        canonical_to_alias = _SourceAliasResolver(reading_view, to_alias=True)
        projected = _model_visible_formal_value({"selected_evidence_batches": [{"records": raw}]})
        _structure_model_visible_evidence_text(projected, canonical_to_alias)
        projected = _replace_model_source_refs(projected, canonical_to_alias)
        _paginate_model_visible_evidence_batches(projected, page_budget_bytes=page_budget_bytes)
        records = [self._visible_source_record(record) for batch in projected.get("selected_evidence_batches") or [] for record in batch.get("records") or []]
        pages = self._source_read_pages(alias, records, page_budget_bytes=page_budget_bytes)
        return reading_view.save_exact_pages(alias, page_budget_bytes, pages)

    @staticmethod
    def _source_budget(context: ToolExecutionContext) -> int:
        budget = getattr(context, "read_budget", None)
        if budget is None:
            return MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES
        if budget.run_id != context.run_id or budget.invocation_id != context.invocation_id:
            raise ValueError("xingshi.formal.source_budget_binding_invalid")
        return min(MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES, budget.maximum_payload_bytes)

    @staticmethod
    def _source_overflow(status: str, *, context: ToolExecutionContext, threshold: int, request: dict[str, Any], total_bytes: int | None = None) -> dict[str, Any]:
        budget = getattr(context, "read_budget", None)
        return {
            "status": status, "records": [], "total_bytes": total_bytes,
            "threshold_bytes": threshold,
            "budget_version": budget.budget_version if budget is not None else None,
            "read_request": request, "requires_explicit_paging": True,
            "requires_ledger_checkpoint": False,
        }

    def _source(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        store, run_id, metadata, binding = self._bound_binding(context)
        if arguments.get("action") == "result":
            if set(arguments) not in ({"action", "result_ref", "page"}, {"action", "result_ref", "byte_start"}):
                raise ValueError("xingshi.formal.source_arguments_invalid")
            result = store.read_formal_tool_result(
                run_id, str(arguments["result_ref"]),
                int(arguments["page"]) if "page" in arguments else None,
                byte_start=int(arguments["byte_start"]) if "byte_start" in arguments else None,
                maximum_payload_bytes=self._source_budget(context),
            )
            if len(json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) > self._source_budget(context):
                result = {"status": "context_budget_exceeded", "threshold_bytes": self._source_budget(context)}
            return _ResultRead(result)
        state = {"binding": binding}
        workset = self._reading_workset(store, state)
        reading_view = workset["reading_view"]
        alias_to_ref, ref_to_alias = self._aliases(reading_view)
        threshold = self._source_budget(context)
        action = str(arguments["action"])
        if action == "overview":
            if set(arguments) != {"action"}:
                raise ValueError("xingshi.formal.source_arguments_invalid")
            return self._source_overview(state, reading_view)
        if action == "table":
            if (
                set(arguments) - {"action", "collection", "offset", "limit"}
                or "collection" not in arguments
            ):
                raise ValueError("xingshi.formal.source_arguments_invalid")
            collection = str(arguments["collection"])
            task_kind = XingshiFormalTaskKind(str(state["binding"]["formal_task_kind"]))
            if collection not in _TASK_COLLECTIONS.get(task_kind, frozenset()):
                raise ValueError("xingshi.formal.stage_collection_not_allowed")
            return copy.deepcopy(
                self._table_view(
                    collection,
                    reading_view,
                    state=(store.ensure_formal_task_state(run_id, metadata)
                           if collection == "relationships" else state),
                    task_kind=task_kind,
                    offset=int(arguments.get("offset", 0)),
                    limit=int(arguments.get("limit", 50)),
                )
            )
        if action == "page":
            if set(arguments) - {"action", "page"} or "page" not in arguments:
                raise ValueError("xingshi.formal.source_arguments_invalid")
            page = int(arguments["page"])
            page_count = reading_view.page_count("projected")
            if page < 0:
                raise ValueError("xingshi.formal.source_page_invalid")
            if page >= page_count:
                payload = {
                    "page": page,
                    "page_count": page_count,
                    "next_page": None,
                    "has_more": False,
                    "records": [],
                }
            else:
                payload = self._visible_batch(
                    reading_view.page("projected", page),
                    ref_to_alias,
                    page=page,
                    page_count=page_count,
                )
        elif action == "read":
            if (
                set(arguments) - {"action", "source_alias", "page", "page_bytes"}
                or "source_alias" not in arguments
            ):
                raise ValueError("xingshi.formal.source_arguments_invalid")
            alias = str(arguments["source_alias"])
            source_ref = alias_to_ref.get(alias)
            if source_ref is None:
                raise ValueError("xingshi.formal.source_alias_unknown")
            page_bytes = int(arguments.get("page_bytes", min(threshold, MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES)))
            if "page" in arguments and "page_bytes" not in arguments:
                page_bytes = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES
            if threshold < 4096 or page_bytes > threshold:
                return self._source_overflow("context_budget_exceeded", context=context, threshold=threshold, request={"action": "read", "source_alias": alias, "page": 0, "page_bytes": max(4096, min(threshold, MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES))})
            if page_bytes < 4096 or page_bytes > MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES:
                raise ValueError("xingshi.formal.source_page_budget_invalid")
            pages = self._exact_source_pages(reading_view, alias, source_ref, page_budget_bytes=page_bytes)
            if not pages["page_count"]:
                raise ValueError("xingshi.formal.source_alias_not_in_frozen_pages")
            page = int(arguments.get("page", 0))
            if page < 0:
                raise ValueError("xingshi.formal.source_page_invalid")
            page_count = pages["page_count"]
            if "page" not in arguments and page_count > 1:
                overflow = self._source_overflow("too_long", context=context, threshold=threshold, request={"action": "read", "source_alias": alias, "page": 0, "page_bytes": page_bytes}, total_bytes=pages["total_bytes"])
                overflow.update(source_alias=alias, page_count=page_count, next_page=0)
                return overflow
            payload = {
                "source_alias": alias,
                "page": page,
                "page_count": page_count,
                "next_page": page + 1 if page + 1 < page_count else None,
                "has_more": page + 1 < page_count,
                "records": reading_view.exact_page(alias, page_bytes, page) if page < page_count else [],
                "page_bytes": page_bytes,
                "next_read_request": {"action": "read", "source_alias": alias, "page": page + 1, "page_bytes": page_bytes} if page + 1 < page_count else None,
            }
        else:
            raise ValueError("xingshi.formal.source_action_invalid")
        if not payload["has_more"]:
            payload["notice"] = _formal_source_end_notice(
                whole_source=action == "page", no_content=not payload.get("records"),
            )
        payload_bytes = len(json.dumps(payload, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8"))
        if payload.get("records") and payload_bytes > threshold:
            return self._source_overflow("context_budget_exceeded", context=context, threshold=threshold, request=dict(arguments), total_bytes=payload_bytes)
        return copy.deepcopy(payload)

    def _source_overview(
        self, state: Mapping[str, Any], reading_view: FormalMaterialIndex
    ) -> dict[str, Any]:
        page_count = reading_view.page_count("projected")
        task_kind = XingshiFormalTaskKind(str(state["binding"]["formal_task_kind"]))
        return {
            "task_kind": task_kind.value,
            "period_key": state["binding"]["formal_period_key"],
            "source_kind": reading_view.header("source_kind"),
            "fillable_tables": sorted(_TASK_COLLECTIONS.get(task_kind, frozenset())),
            "page_count": page_count,
            "initial_pages": [0] if page_count else [],
            "record_fragments": reading_view.header("record_fragments", 0),
        }

    def _table_view(
        self,
        collection: str,
        reading_view: FormalMaterialIndex,
        *,
        state: Mapping[str, Any],
        task_kind: XingshiFormalTaskKind,
        offset: int,
        limit: int,
    ) -> dict[str, Any]:
        if offset < 0 or limit < 1 or limit > 50:
            raise ValueError("xingshi.formal.table_page_invalid")
        forms = _stage_item_schema(task_kind)["oneOf"]
        form_index = {
            "events": 0,
            "cognitions": 1,
            "temporary_knowledge": 2,
            "relationships": 3,
            "organizations": 4,
            "organization_memberships": 5,
            "journals": 6,
        }[collection]
        rows: list[dict[str, Any]] = []
        supplied = reading_view.has_table(collection)
        row_count = reading_view.row_count(collection)
        if supplied:
            rows = reading_view.row_page(collection, offset, limit) if offset < row_count else []
        elif collection == "journals":
            target = reading_view.header("target_journal_binding")
            if isinstance(target, dict) and isinstance(target.get("snapshot"), dict):
                row_count = 1
                rows = [dict(target["snapshot"])] if offset == 0 else []
        if collection == "relationships":
            frozen_count = row_count
            local_rows = self._local_person_rows(state)
            row_count += len(local_rows)
            if offset + limit > frozen_count:
                start = max(0, offset - frozen_count)
                rows.extend(local_rows[start:start + limit - len(rows)])
        if collection == "cognitions":
            rows = [
                self._visible_cognition_record(row)
                for row in rows
                if isinstance(row, Mapping)
            ]
        elif collection == "temporary_knowledge":
            rows = [{key: row[key] for key in (
                "knowledge_id", "modified_at", "content", "classification_basis",
                "notes", "tags", "source_refs", "restore_error",
            ) if key in row and row[key] is not None} for row in rows]
        elif collection == "journals":
            rows = [
                {
                    key: row[key]
                    for key in (
                        "title",
                        "content",
                        "last_month_plan_review",
                        "new_month_plan",
                        "source_refs",
                    )
                    if key in row and row[key] is not None
                    and (task_kind == XingshiFormalTaskKind.MONTHLY_JOURNAL
                         or key not in {"last_month_plan_review", "new_month_plan"})
                }
                for row in rows
            ]
        _, ref_to_alias = self._aliases(reading_view)
        rows = self._alias_source_refs(rows, ref_to_alias)
        page_rows = rows
        next_offset = offset + len(page_rows) if offset + len(page_rows) < row_count else None
        return {
            "collection": collection,
            "form": forms[form_index],
            "field_help": {key: value for key, value in _FORM_FIELD_HELP[collection].items()
                           if collection != "journals" or task_kind == XingshiFormalTaskKind.MONTHLY_JOURNAL
                           or key not in {"last_month_plan_review", "new_month_plan"}},
            "current_rows": page_rows,
            "row_count": row_count,
            "offset": offset,
            "next_offset": next_offset,
            "frozen_selector_set_complete": supplied,
            "query_guidance": (
                "Use xingshi_query and the exact record readers when the frozen rows "
                "are incomplete or a possible existing row needs verification."
            ),
        }

    @staticmethod
    def _project_local_person_selectors(value: Any, state: Mapping[str, Any]) -> Any:
        aliases = {candidate_id: alias for alias, candidate_id in
                   (state.get("local_person_subjects") or {}).items()}
        selector_names = {
            "candidate_id": "subject_alias",
            "target_candidate_id": "target_subject_alias",
            "person_candidate_id": "person_subject_alias",
        }
        def project(item: Any) -> Any:
            if isinstance(item, list):
                return [project(row) for row in item]
            if not isinstance(item, dict):
                return item
            return {
                selector_names[key] if key in selector_names and isinstance(entry, str) and entry in aliases else key:
                aliases[entry] if key in selector_names and isinstance(entry, str) and entry in aliases else project(entry)
                for key, entry in item.items()
            }
        return project(value)

    @staticmethod
    def _local_person_rows(state: Mapping[str, Any]) -> list[dict[str, Any]]:
        relationships = (state.get("staged") or {}).get("relationships") or {}
        rows = []
        for alias, candidate_id in sorted((state.get("local_person_subjects") or {}).items()):
            draft = relationships.get(candidate_id)
            rows.append({
                "subject_alias": alias,
                "names": sorted(set((draft or {}).get("objective_identity_attributes", {}).values())),
                "channel_identities": [],
                "existing_person": False,
                "can_stage_relationship": True,
                "staged": draft is not None,
                "current_values": XingshiFormalTaskCapabilityProvider._project_local_person_selectors({
                    key: value for key, value in (draft or {}).items()
                    if key not in {"candidate_id", "channel_identity_index", "expected_revision"}
                }, state),
            })
        return rows

    @staticmethod
    def _person_subject(
        alias: str, state: Mapping[str, Any], reading_view: FormalMaterialIndex,
    ) -> dict[str, Any] | None:
        candidate_id = (state.get("local_person_subjects") or {}).get(alias)
        if candidate_id is not None:
            return {
                "candidate_id": candidate_id, "person_id": None,
                "expected_revision": None, "channel_identity_index": {},
                "current_channel_identity_index": {}, "channel_identity_aliases": {},
                "relationship_writable": True,
            }
        return reading_view.subject(alias)

    @staticmethod
    def _membership_selector(
        subject: Mapping[str, Any],
        state: Mapping[str, Any],
    ) -> dict[str, Any]:
        if subject.get("person_id"):
            return {"person_id": subject["person_id"]}
        candidate_id = subject.get("candidate_id")
        staged = state.get("staged")
        relationships = staged.get("relationships") if isinstance(staged, Mapping) else None
        if isinstance(relationships, Mapping):
            for relationship in relationships.values():
                if not isinstance(relationship, Mapping):
                    continue
                if relationship.get("candidate_id") != candidate_id:
                    continue
                channels = relationship.get("channel_identity_index")
                if isinstance(channels, Mapping) and channels:
                    key, value = sorted(channels.items())[0]
                    return {"person_channel_identity": {"key": str(key), "value": str(value)}}
                return {"person_candidate_id": candidate_id}
        raise ValueError("xingshi.formal.membership_person_requires_relationship")

    @classmethod
    def _validate_membership_dependencies(
        cls,
        state: Mapping[str, Any],
        reading_view: FormalMaterialIndex,
    ) -> None:
        staged = state.get("staged")
        if not isinstance(staged, Mapping):
            raise ValueError("xingshi.formal.task_state_invalid")
        memberships = staged.get("organization_memberships")
        if not isinstance(memberships, Mapping):
            raise ValueError("xingshi.formal.task_state_invalid")
        organizations = staged.get("organizations")
        known_organizations: set[str] = set()
        if isinstance(organizations, Mapping):
            known_organizations.update(
                str(row.get("organization_id"))
                for row in organizations.values()
                if isinstance(row, Mapping) and row.get("organization_id")
            )
        known_identities: set[tuple[str, str]] = set()
        known_candidates: set[str] = set()
        local_candidates = set((state.get("local_person_subjects") or {}).values())
        for relationship in (staged.get("relationships") or {}).values():
            if not isinstance(relationship, Mapping):
                raise ValueError("xingshi.formal.task_state_invalid")
            candidate_id = relationship.get("candidate_id")
            channels = relationship.get("channel_identity_index")
            if isinstance(candidate_id, str):
                if candidate_id not in local_candidates and not reading_view.has_candidate(candidate_id):
                    raise ValueError("xingshi.formal.relationship_subject_unknown")
                known_candidates.add(candidate_id)
                if isinstance(channels, Mapping) and channels:
                    key, value = sorted(channels.items())[0]
                    known_identities.add((str(key), str(value)))
        for relationship in (staged.get("relationships") or {}).values():
            for patch in relationship.get("person_relationship_patches") or []:
                candidate_id = patch.get("target_candidate_id")
                if candidate_id is not None and candidate_id not in known_candidates:
                    raise ValueError("xingshi.formal.relationship_target_requires_relationship")
        for membership in memberships.values():
            if not isinstance(membership, Mapping):
                raise ValueError("xingshi.formal.task_state_invalid")
            organization_id = str(membership.get("organization_id"))
            if organization_id not in known_organizations and reading_view.row("organizations", organization_id) is None:
                raise ValueError("xingshi.formal.membership_organization_unknown")
            identity = membership.get("person_channel_identity")
            if membership.get("person_id") is not None:
                if not reading_view.has_relationship_target(("person", membership["person_id"])):
                    raise ValueError("xingshi.formal.membership_person_requires_relationship")
                continue
            if membership.get("person_candidate_id") is not None:
                if membership["person_candidate_id"] not in known_candidates:
                    raise ValueError("xingshi.formal.membership_person_requires_relationship")
                continue
            if not isinstance(identity, Mapping):
                raise ValueError("xingshi.formal.task_state_invalid")
            pair = (str(identity.get("key")), str(identity.get("value")))
            if pair not in known_identities and not reading_view.has_membership_identity(*pair):
                raise ValueError("xingshi.formal.membership_person_requires_relationship")

    def _cognition_workspace(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        store, beichen_run_id, metadata, state = self._bound(context)
        if (
            state["binding"]["formal_task_kind"]
            != XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE.value
        ):
            raise ValueError("xingshi.formal.cognition_workspace_not_allowed")
        candidates = state.get("cognition_candidates") or {}
        action = str(arguments["action"])
        if action == "list":
            if set(arguments) != {"action"}:
                raise ValueError("xingshi.formal.cognition_workspace_arguments_invalid")
            return {
                "candidates": [
                    {
                        "candidate_alias": alias,
                        "candidate_statement": item["result"]["candidate"][
                            "candidate_statement"
                        ],
                        "related_cognition_count": len(
                            item["result"].get("cognitions") or []
                        ),
                        "channels": item["result"].get("channel_counts") or {},
                    }
                    for alias, item in sorted(candidates.items())
                ]
            }
        if action in {"read", "remove"}:
            if set(arguments) != {"action", "candidate_alias"}:
                raise ValueError("xingshi.formal.cognition_workspace_arguments_invalid")
            alias = str(arguments["candidate_alias"])
            if alias not in candidates:
                raise ValueError("xingshi.formal.cognition_candidate_unknown")
            if action == "read":
                return self._visible_cognition_candidate(
                    alias,
                    candidates[alias],
                    self._reading_workset(store, state)["reading_view"],
                )

            def remove(current: dict[str, Any]) -> dict[str, Any]:
                current.setdefault("cognition_candidates", {}).pop(alias, None)
                return current

            store.mutate_formal_task_state(beichen_run_id, metadata, remove)
            return _PersistedMutationResult(removed=True, candidate_alias=alias)
        if action != "upsert":
            raise ValueError("xingshi.formal.cognition_workspace_action_invalid")
        allowed = {
            "action",
            "candidate_alias",
            "candidate_statement",
            "synonym_terms",
            "near_synonym_terms",
            "antonym_or_reverse_terms",
            "tags",
            "source_refs",
        }
        if (
            set(arguments) - allowed
            or "candidate_statement" not in arguments
        ):
            raise ValueError("xingshi.formal.cognition_workspace_arguments_invalid")
        if any(
            field not in arguments
            for field in (
                "synonym_terms",
                "near_synonym_terms",
                "antonym_or_reverse_terms",
                "tags",
            )
        ):
            raise ValueError("xingshi.formal.cognition_workspace_arguments_invalid")
        requested_alias = arguments.get("candidate_alias")
        if requested_alias is not None and str(requested_alias) not in candidates:
            raise ValueError("xingshi.formal.cognition_candidate_unknown")
        statement = str(arguments["candidate_statement"]).strip()
        if not statement or len(statement.encode("utf-8")) > 32_768:
            raise ValueError("xingshi.formal.cognition_candidate_invalid")
        semantic = {
            "candidate_statement": statement,
            "synonym_terms": self._normalize_search_terms(
                arguments.get("synonym_terms")
            ),
            "near_synonym_terms": self._normalize_search_terms(
                arguments.get("near_synonym_terms")
            ),
            "antonym_or_reverse_terms": self._normalize_search_terms(
                arguments.get("antonym_or_reverse_terms")
            ),
            "tags": self._normalize_search_terms(arguments.get("tags")),
        }
        reading_view = self._reading_workset(store, state)["reading_view"]
        alias_to_ref, _ = self._aliases(reading_view)
        expanded = self._expand_aliases(
            {"source_refs": list(arguments.get("source_refs") or [])},
            alias_to_ref,
        )
        request = {
            "schema_version": 1,
            "formal_run_id": state["binding"]["formal_run_id"],
            "formal_step_id": state["binding"]["formal_step_id"],
            "source_manifest_sha256": state["binding"]["formal_source_manifest_sha256"],
            **semantic,
            "source_refs": expanded["source_refs"],
        }
        candidate_aliases = (
            [str(requested_alias)]
            if requested_alias is not None
            else sorted(candidates)
        )
        for alias in candidate_aliases:
            stored = candidates.get(alias)
            if not isinstance(stored, dict) or stored.get("request") != request:
                continue
            cached_result = stored.get("result")
            if not isinstance(cached_result, dict):
                continue
            return self._visible_cognition_candidate(
                alias,
                stored,
                reading_view,
            )
        if self._bridge is None:
            raise ValueError("xingshi.formal.task_host_bridge_unavailable")
        result = dict(
            self._bridge.request(
                str(context.run_id),
                _COGNITION_PREPARE_OPERATION,
                request,
            )
        )
        prepared = self._normalize_cognition_prepare_result(result, request)
        visible_result = self._visible_cognition_candidate("", {"request": request, "result": prepared}, reading_view)
        chosen: dict[str, str] = {}

        def persist(current: dict[str, Any]) -> dict[str, Any]:
            rows = current.setdefault("cognition_candidates", {})
            if requested_alias is None:
                used = {
                    int(alias[1:])
                    for alias in rows
                    if len(alias) == 7 and alias.startswith("C") and alias[1:].isdigit()
                }
                ordinal = next(
                    value for value in range(1, 1_000_000) if value not in used
                )
                alias = f"C{ordinal:06d}"
            else:
                alias = str(requested_alias)
            rows[alias] = {
                "request": request,
                "result": prepared,
            }
            chosen["alias"] = alias
            return current

        store.mutate_formal_task_state(
            beichen_run_id,
            metadata,
            persist,
        )
        alias = chosen["alias"]
        return _PersistedMutationResult({**visible_result, "candidate_alias": alias})

    @staticmethod
    def _normalize_search_terms(value: Any) -> list[str]:
        terms = [str(item).strip() for item in (value or [])]
        normalized_terms = {item.casefold() for item in terms}
        if (
            not terms
            or any(not item or len(item.encode("utf-8")) > 512 for item in terms)
            or len(terms) > 64
            or len(terms) != len(normalized_terms)
        ):
            raise ValueError("xingshi.formal.cognition_search_terms_invalid")
        return terms

    @staticmethod
    def _normalize_cognition_prepare_result(
        result: Mapping[str, Any], request: Mapping[str, Any]
    ) -> dict[str, Any]:
        if (
            result.get("schema_version") != 1
            or result.get("formal_run_id") != request["formal_run_id"]
            or result.get("formal_step_id") != request["formal_step_id"]
            or result.get("source_manifest_sha256") != request["source_manifest_sha256"]
            or result.get("source_refs") != request["source_refs"]
            or result.get("candidate")
            != {
                key: request[key]
                for key in (
                    "candidate_statement",
                    "synonym_terms",
                    "near_synonym_terms",
                    "antonym_or_reverse_terms",
                    "tags",
                )
            }
        ):
            raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
        rows = result.get("cognitions")
        if not isinstance(rows, list):
            raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
        counts = {channel: 0 for channel in _COGNITION_CHANNELS}
        cognition_ids: list[str] = []
        visible_rows: list[dict[str, Any]] = []
        for row in rows:
            if not isinstance(row, dict):
                raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
            cognition = XingshiRelatedCognitionSnapshot.model_validate(
                row.get("cognition")
            )
            cognition_ids.append(cognition.cognition_id)
            channels = row.get("channels")
            if (
                not isinstance(channels, list)
                or any(channel not in _COGNITION_CHANNELS for channel in channels)
                or channels != sorted(set(channels), key=_COGNITION_CHANNELS.index)
            ):
                raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
            for channel in channels:
                counts[channel] += 1
            for score_key in (
                "synonym_score_micros",
                "near_synonym_score_micros",
                "antonym_or_reverse_score_micros",
            ):
                score = row.get(score_key)
                if score is not None and (
                    not isinstance(score, int)
                    or isinstance(score, bool)
                    or not 0 <= score <= 1_000_000
                ):
                    raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
            visible_row = {
                "cognition": cognition.model_dump(mode="json"),
                "channels": list(channels),
            }
            for score_key in (
                "synonym_score_micros",
                "near_synonym_score_micros",
                "antonym_or_reverse_score_micros",
            ):
                if row.get(score_key) is not None:
                    visible_row[score_key] = row[score_key]
            visible_rows.append(visible_row)
        if (
            cognition_ids != sorted(set(cognition_ids))
            or result.get("channel_counts") != counts
        ):
            raise ValueError("xingshi.formal.cognition_prepare_result_invalid")
        return {
            "candidate": {
                key: request[key]
                for key in (
                    "candidate_statement",
                    "synonym_terms",
                    "near_synonym_terms",
                    "antonym_or_reverse_terms",
                    "tags",
                )
            },
            "source_refs": list(request["source_refs"]),
            "channel_counts": dict(counts),
            "cognitions": visible_rows,
        }

    def _visible_cognition_candidate(
        self,
        alias: str,
        stored: Mapping[str, Any],
        reading_view: Mapping[str, Any],
    ) -> dict[str, Any]:
        prepared = stored["result"]
        _, ref_to_alias = self._aliases(reading_view)
        source_refs = [
            ref_to_alias[source_ref]
            for source_ref in prepared.get("source_refs") or []
            if source_ref in ref_to_alias
        ]
        return {
            "candidate_alias": alias,
            "candidate": json.loads(
                json.dumps(prepared["candidate"], ensure_ascii=False)
            ),
            "source_refs": source_refs,
            "channel_counts": dict(prepared.get("channel_counts") or {}),
            "cognitions": [
                {
                    **{
                        key: value
                        for key, value in row.items()
                        if key != "cognition"
                    },
                    "cognition": self._visible_cognition_record(
                        row.get("cognition") or {}
                    ),
                }
                for row in prepared.get("cognitions") or []
                if isinstance(row, Mapping)
            ],
        }

    @staticmethod
    def _visible_cognition_record(value: Mapping[str, Any]) -> dict[str, Any]:
        return {
            key: value[key]
            for key in (
                "cognition_id",
                "content",
                "notes",
                "score",
                "tags",
                "short_summary",
                "domain",
                "action_hint",
            )
            if key in value and value[key] is not None
        }

    def _stage(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        store, beichen_run_id, metadata, state = self._bound(context)
        collection = str(arguments["collection"])
        task_kind = XingshiFormalTaskKind(str(state["binding"]["formal_task_kind"]))
        if collection not in _TASK_COLLECTIONS.get(task_kind, frozenset()):
            raise ValueError("xingshi.formal.stage_collection_not_allowed")
        action = str(arguments["action"])
        if action == "upsert":
            if "item" in arguments:
                if set(arguments) != {"action", "collection", "item"} or not isinstance(
                    arguments["item"], Mapping
                ):
                    raise ValueError("xingshi.formal.stage_arguments_invalid")
                raw_item = dict(arguments["item"])
            else:
                raw_item = {
                    key: value
                    for key, value in arguments.items()
                    if key not in {"action", "collection"}
                }
        elif action == "remove":
            if set(arguments) != {"action", "collection", "item_key"}:
                raise ValueError("xingshi.formal.stage_arguments_invalid")
            item_key = str(arguments["item_key"])
            if not item_key:
                raise ValueError("xingshi.formal.stage_item_key_invalid")
        else:
            raise ValueError("xingshi.formal.stage_action_invalid")

        reading_view = self._reading_workset(store, state)["reading_view"]
        alias_to_ref, _ = self._aliases(reading_view)
        result: dict[str, Any] = {}

        def change(current: dict[str, Any]) -> dict[str, Any]:
            collection_state = current["staged"][collection]
            if action == "remove":
                selected_key = item_key
                if collection == "relationships":
                    selected_key = (current.get("local_person_subjects") or {}).get(item_key, item_key)
                collection_state.pop(selected_key, None)
                result["item_key"] = item_key
                return current
            selected_item = dict(raw_item)
            has_create_intent = "new_local_person" in selected_item
            new_local_person = selected_item.pop("new_local_person", None)
            if has_create_intent:
                if (collection != "relationships" or new_local_person is not True
                        or "subject_alias" in selected_item):
                    raise ValueError("xingshi.formal.relationship_create_intent_invalid")
                local_subjects = current.setdefault("local_person_subjects", {})
                ordinal = max(
                    reading_view.next_subject_ordinal(),
                    max((int(alias[1:]) + 1 for alias in local_subjects), default=1),
                )
                if ordinal > 999_999:
                    raise ValueError("xingshi.formal.relationship_subject_limit")
                alias = f"P{ordinal:06d}"
                local_subjects[alias] = "candidate_local_" + uuid4().hex
                selected_item["subject_alias"] = alias
            subject_alias = selected_item.get("subject_alias")
            item = self._normalize_item(
                collection, selected_item, alias_to_ref=alias_to_ref,
                state=current, reading_view=reading_view,
            )
            selected_key = self._item_key(collection, item)
            collection_state[selected_key] = item
            result["item_key"] = selected_key
            if collection == "relationships":
                result["subject_alias"] = subject_alias
                if subject_alias in (current.get("local_person_subjects") or {}):
                    result["item_key"] = subject_alias
            return current

        next_state = store.mutate_formal_task_state(beichen_run_id, metadata, change)
        return _PersistedMutationResult({
            "staged": action == "upsert",
            "removed": action == "remove",
            "collection": collection,
            **result,
            "counts": self._staged_counts(next_state),
        })

    @staticmethod
    def _relationship_edge_key(edge: Mapping[str, Any]) -> tuple[str, ...]:
        person_id = edge.get("target_person_id")
        candidate_id = edge.get("target_candidate_id")
        channel = edge.get("target_channel_identity")
        if sum(value is not None for value in (person_id, candidate_id, channel)) != 1:
            raise ValueError("xingshi.formal.relationship_target_invalid")
        if person_id is not None:
            value = str(person_id).strip()
            if not value:
                raise ValueError("xingshi.formal.relationship_target_invalid")
            return ("person", value)
        if candidate_id is not None:
            if not isinstance(candidate_id, str) or not candidate_id:
                raise ValueError("xingshi.formal.relationship_target_invalid")
            return ("candidate", candidate_id)
        if not isinstance(channel, Mapping):
            raise ValueError("xingshi.formal.relationship_target_invalid")
        key = str(channel.get("key", "")).strip()
        value = str(channel.get("value", "")).strip()
        if not key or not value or set(channel) != {"key", "value"}:
            raise ValueError("xingshi.formal.relationship_target_invalid")
        return ("channel", key, value)

    @classmethod
    def _resolve_relationship_target(
        cls,
        value: Mapping[str, Any],
        subjects: FormalMaterialIndex,
        state: Mapping[str, Any],
    ) -> tuple[dict[str, Any], bool]:
        edge = dict(value)
        target_alias = edge.pop("target_subject_alias", None)
        has_person = edge.get("target_person_id") is not None
        has_candidate = edge.get("target_candidate_id") is not None
        has_channel = edge.get("target_channel_identity") is not None
        if has_candidate:
            raise ValueError("xingshi.formal.relationship_target_invalid")
        if target_alias is not None:
            if has_person or has_channel:
                raise ValueError("xingshi.formal.relationship_target_invalid")
            target = cls._person_subject(str(target_alias), state, subjects)
            if target is None:
                raise ValueError("xingshi.formal.relationship_target_unknown")
            if target.get("person_id"):
                edge["target_person_id"] = target["person_id"]
            else:
                channel_index = target.get("channel_identity_index") or {}
                if not isinstance(channel_index, Mapping):
                    raise ValueError("xingshi.formal.relationship_target_unknown")
                if not channel_index:
                    candidate_id = target["candidate_id"]
                    if candidate_id not in ((state.get("staged") or {}).get("relationships") or {}):
                        raise ValueError("xingshi.formal.relationship_target_requires_relationship")
                    edge["target_candidate_id"] = candidate_id
                elif len(channel_index) != 1:
                    raise ValueError("xingshi.formal.relationship_target_ambiguous")
                else:
                    key, channel_value = sorted(channel_index.items())[0]
                    edge["target_channel_identity"] = {"key": key, "value": channel_value}
            cls._relationship_edge_key(edge)
            return edge, True
        cls._relationship_edge_key(edge)
        return edge, False

    def _normalize_item(
        self,
        collection: str,
        item: dict[str, Any],
        *,
        alias_to_ref: Mapping[str, str],
        state: Mapping[str, Any],
        reading_view: Mapping[str, Any],
    ) -> dict[str, Any]:
        item = self._expand_aliases(item, alias_to_ref)
        task_kind = XingshiFormalTaskKind(str(state["binding"]["formal_task_kind"]))
        period_key = str(state["binding"]["formal_period_key"])
        if collection == "events":
            existing_id = item.get("existing_event_id")
            if existing_id is not None:
                current = self._frozen_table_row(
                    reading_view, "events", "event_id", str(existing_id)
                )
                revision = current.get("revision") if current is not None else None
                if not isinstance(revision, int) or revision < 1:
                    raise ValueError("xingshi.formal.event_selector_unknown")
                item["expected_revision"] = revision
        elif collection == "cognitions":
            return self._normalize_cognition_operation(item, state, reading_view)
        elif collection == "temporary_knowledge":
            return self._normalize_temporary_knowledge(item, reading_view)
        elif collection == "organizations":
            if item.get("organization_id"):
                current = self._frozen_table_row(
                    reading_view,
                    "organizations",
                    "organization_id",
                    str(item["organization_id"]),
                )
                if current is not None:
                    revision = current.get("revision")
                    if not isinstance(revision, int) or revision < 1:
                        raise ValueError(
                            "xingshi.formal.organization_selector_unknown"
                        )
                    item["expected_revision"] = revision
            else:
                item["organization_id"] = (
                    "organization_" + self._semantic_digest(item)[:32]
                )
        elif collection == "relationships":
            subjects = reading_view
            subject_alias = str(item.pop("subject_alias", ""))
            subject = self._person_subject(subject_alias, state, subjects)
            if subject is None or not subject.get("relationship_writable"):
                raise ValueError("xingshi.formal.relationship_subject_unknown")
            inherited_edge_patches = False
            local_candidate = (state.get("local_person_subjects") or {}).get(subject_alias)
            if local_candidate is not None:
                draft = ((state.get("staged") or {}).get("relationships") or {}).get(local_candidate)
                if isinstance(draft, Mapping):
                    inherited_edge_patches = (
                        "person_relationship_patches" not in item
                        and "person_relationships" not in item
                        and "person_relationship_patches" in draft
                    )
                    retained = {key: value for key, value in draft.items() if key not in {
                        "candidate_id", "channel_identity_index", "expected_revision",
                    }}
                    if "clear_temporary_notes" in item:
                        retained.pop("temporary_notes", None)
                    if "temporary_notes" in item:
                        retained.pop("clear_temporary_notes", None)
                    if "person_relationships" in item:
                        retained.pop("person_relationship_patches", None)
                    if "person_relationship_patches" in item:
                        retained.pop("person_relationships", None)
                    item = {**retained, **item}
                if item.pop("clear_temporary_notes", None) is True:
                    item.pop("temporary_notes", None)
            raw_channel_patches = item.pop("channel_identity_patches", None)
            if raw_channel_patches is not None:
                if subject.get("expected_revision") is None:
                    raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                if not isinstance(raw_channel_patches, list) or not raw_channel_patches:
                    raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                current_channels = dict(
                    subject.get("current_channel_identity_index") or {}
                )
                final_channels = dict(current_channels)
                changed_keys: set[str] = set()
                normalized_channel_patches: list[dict[str, Any]] = []
                for raw_patch in raw_channel_patches:
                    if not isinstance(raw_patch, Mapping) or set(raw_patch) != {
                        "operation",
                        "channel_alias",
                    }:
                        raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                    operation = raw_patch.get("operation")
                    channel = subjects.channel_alias(str(raw_patch.get("channel_alias", "")))
                    if operation not in {"upsert", "remove"} or channel is None:
                        raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                    key = channel.get("key")
                    value = channel.get("value")
                    if (
                        not isinstance(key, str)
                        or not key
                        or not isinstance(value, str)
                        or not value
                        or key in changed_keys
                    ):
                        raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                    if (len(value) == 64 and all(character in "0123456789abcdef" for character in value)
                            and key == "account_" + hashlib.sha256(
                                f"yichen_native\0beichen-global\0{value}".encode("utf-8")
                            ).hexdigest()[:32]):
                        raise ValueError("xingshi.formal.relationship_native_channel_patch_forbidden")
                    changed_keys.add(key)
                    if operation == "remove":
                        if current_channels.get(key) != value:
                            raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                        final_channels.pop(key, None)
                    else:
                        if bool(channel.get("attached")) and current_channels.get(key) != value:
                            raise ValueError("xingshi.formal.relationship_channel_patch_invalid")
                        final_channels[key] = value
                    normalized_channel_patches.append(
                        {
                            "operation": operation,
                            "channel_identity": {"key": key, "value": value},
                        }
                    )
                item["channel_identity_patches"] = normalized_channel_patches
            if subject.get("expected_revision") is None:
                required_create_fields = {
                    "objective_identity_attributes",
                    "objective_relationships",
                    "subjective_relationships",
                    "subjective_affinity",
                    "knowledge_and_experiences",
                    "long_term_summary",
                }
                if not required_create_fields <= set(item) or not isinstance(item.get(
                    "objective_identity_attributes"
                ), dict):
                    raise ValueError(
                        "xingshi.formal.relationship_create_core_fields_required"
                    )
                if subject.get("channel_identities"):
                    item["channel_identities"] = dict(subject["channel_identities"])
            has_full_edges = "person_relationships" in item
            patches = item.get("person_relationship_patches")
            if has_full_edges and patches is not None:
                raise ValueError("xingshi.formal.relationship_edge_mode_conflict")
            if has_full_edges:
                if item["person_relationships"] != []:
                    raise ValueError("xingshi.formal.relationship_full_edges_forbidden")
            elif patches is not None and not inherited_edge_patches:
                if not isinstance(patches, list) or not patches:
                    raise ValueError("xingshi.formal.relationship_patch_invalid")
                self_targets = {("channel", key, value) for key, value in (subject.get("channel_identity_index") or {}).items()}
                if subject.get("person_id"):
                    self_targets.add(("person", subject["person_id"]))
                else:
                    self_targets.add(("candidate", subject["candidate_id"]))
                normalized_patches: list[dict[str, Any]] = []
                changed_targets: set[tuple[str, ...]] = set()
                for raw_patch in patches:
                    if not isinstance(raw_patch, Mapping):
                        raise ValueError("xingshi.formal.relationship_patch_invalid")
                    patch, _ = self._resolve_relationship_target(
                        dict(raw_patch), subjects, state
                    )
                    operation = patch.get("operation")
                    target = self._relationship_edge_key(patch)
                    if (
                        operation not in {"upsert", "remove"}
                        or (target[0] != "candidate" and not subjects.has_relationship_target(target))
                        or target in self_targets
                        or target in changed_targets
                    ):
                        raise ValueError("xingshi.formal.relationship_patch_invalid")
                    changed_targets.add(target)
                    target_fields = {
                        "target_person_id"
                        if patch.get("target_person_id") is not None
                        else "target_candidate_id"
                        if patch.get("target_candidate_id") is not None
                        else "target_channel_identity"
                    }
                    if operation == "upsert":
                        patch.setdefault("source_refs", [])
                        expected_fields = target_fields | {
                            "operation",
                            "relation_labels",
                            "source_refs",
                        }
                    else:
                        expected_fields = target_fields | {"operation"}
                    if set(patch) != expected_fields:
                        raise ValueError("xingshi.formal.relationship_patch_invalid")
                    normalized_patches.append(patch)
                item["person_relationship_patches"] = normalized_patches
            if subject.get("expected_revision") is None:
                item["candidate_id"] = subject["candidate_id"]
                channel_index = subject.get("channel_identity_index")
                if not isinstance(channel_index, Mapping):
                    raise ValueError("xingshi.formal.relationship_subject_unknown")
                item["channel_identity_index"] = dict(channel_index)
            else:
                person_id = subject.get("person_id")
                if not isinstance(person_id, str) or not person_id:
                    raise ValueError("xingshi.formal.relationship_subject_unknown")
                item["person_id"] = person_id
            item["expected_revision"] = subject["expected_revision"]
            item.setdefault("occurred_week", _daily_period_iso_week(period_key))
        elif collection == "organization_memberships":
            subjects = reading_view
            subject_alias = str(item.pop("person_subject_alias", ""))
            subject = self._person_subject(subject_alias, state, subjects)
            if subject is None:
                raise ValueError("xingshi.formal.relationship_subject_unknown")
            staged = state.get("staged")
            organizations = staged.get("organizations") if isinstance(staged, Mapping) else None
            organization_id = str(item.get("organization_id", ""))
            if reading_view.row("organizations", organization_id) is None and not (
                isinstance(organizations, Mapping)
                and any(
                    isinstance(row, Mapping)
                    and str(row.get("organization_id")) == organization_id
                    for row in organizations.values()
                )
            ):
                raise ValueError("xingshi.formal.membership_organization_unknown")
            if any(key in item for key in {"person_channel_identity", "person_id", "person_candidate_id"}):
                raise ValueError("xingshi.formal.relationship_subject_unknown")
            item.update(self._membership_selector(subject, state))
        elif collection == "journals":
            kind, journal_id, period_start, period_end = _expected_journal_binding(
                task_kind, period_key
            )
            target = reading_view.header("target_journal_binding") or {}
            item.update(
                kind=kind,
                journal_id=journal_id,
                period_start=period_start,
                period_end=period_end,
                expected_revision=target.get("expected_revision"),
            )
        model = _COLLECTION_MODELS[collection].model_validate(item)
        return model.model_dump(mode="json", exclude_none=True)

    def _normalize_temporary_knowledge(
        self, item: dict[str, Any], reading_view: FormalMaterialIndex,
    ) -> dict[str, Any]:
        if "expected_revision" in item:
            raise ValueError("xingshi.formal.knowledge_revision_host_owned")
        operation = item.get("operation", "create")
        if operation not in {"create", "update", "delete"}:
            raise ValueError("xingshi.formal.knowledge_operation_invalid")
        expected_modified_at = item.pop("expected_modified_at", None)
        item.setdefault("source_refs", [])
        if operation == "create":
            if expected_modified_at is not None:
                raise ValueError("xingshi.formal.knowledge_create_version_forbidden")
            item.pop("operation", None)
            if not item.get("knowledge_id"):
                item["knowledge_id"] = "knowledge_" + self._semantic_digest(item)[:32]
        elif not item.get("knowledge_id"):
            raise ValueError("xingshi.formal.knowledge_selector_unknown")
        current = reading_view.row("temporary_knowledge", str(item["knowledge_id"]))
        if current is not None and current.get("restore_error") is not None:
            raise ValueError("xingshi.formal.knowledge_selector_unavailable")
        if operation != "create":
            expected_modified_at = _normalize_xingshi_modified_at(expected_modified_at)
            revision = current.get("revision") if current is not None else None
            if (current is None or isinstance(revision, bool) or not isinstance(revision, int)
                    or revision < 1 or current.get("modified_at") != expected_modified_at):
                raise ValueError("xingshi.formal.knowledge_revision_mismatch")
            item["expected_revision"] = revision
        model = XingshiTemporaryKnowledgeProposal.model_validate(item)
        normalized = model.model_dump(mode="json", exclude_none=True)
        if operation == "create" and current is not None:
            fields = ("content", "classification_basis", "notes", "tags")
            if (any(normalized.get(key) != current.get(key) for key in fields)
                    or sorted(normalized["source_refs"]) != sorted(current.get("source_refs") or [])):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "Temporary knowledge ID already exists with different content or metadata; use update with the returned target and modified_at.",
                    details={"reason": "temporary_knowledge_create_conflict", "knowledge_id": model.knowledge_id},
                )
        return normalized

    @staticmethod
    def _frozen_table_row(
        reading_view: FormalMaterialIndex,
        collection: str,
        id_field: str,
        identifier: str,
    ) -> dict[str, Any] | None:
        del id_field
        return reading_view.row(collection, identifier)

    def _normalize_cognition_operation(
        self,
        item: dict[str, Any],
        state: Mapping[str, Any],
        reading_view: Mapping[str, Any],
    ) -> dict[str, Any]:
        operation = str(item.get("operation", ""))
        if operation not in {
            "create",
            "replace",
            "merge",
            "split",
            "retag",
            "reweight",
            "retire",
            "no_change",
        }:
            raise ValueError("xingshi.formal.cognition_operation_invalid")
        recalled: dict[str, dict[str, Any]] = {}
        selected_ids = [str(value.get("cognition_id", "")) for value in item.get("old_refs") or [] if isinstance(value, Mapping)]
        for cognition_id in selected_ids:
            row = self._frozen_table_row(reading_view, "cognitions", "cognition_id", cognition_id)
            if (isinstance(row, dict) and row.get("cognition_id")
                    and isinstance(row.get("revision"), int) and row["revision"] > 0):
                recalled[str(row["cognition_id"])] = row
        for candidate in (state.get("cognition_candidates") or {}).values():
            result = candidate.get("result") if isinstance(candidate, dict) else None
            if not isinstance(result, dict):
                continue
            for match in result.get("cognitions") or []:
                cognition = match.get("cognition") if isinstance(match, dict) else None
                if isinstance(cognition, dict) and cognition.get("cognition_id"):
                    recalled[str(cognition["cognition_id"])] = cognition
        old_ids = [
            str(value.get("cognition_id", ""))
            for value in item.get("old_refs") or []
            if isinstance(value, Mapping)
        ]
        if any(
            not isinstance(value, Mapping) or set(value) != {"cognition_id"}
            for value in item.get("old_refs") or []
        ):
            raise ValueError("xingshi.formal.cognition_selector_invalid")
        if old_ids != sorted(set(old_ids)) or any(
            cognition_id not in recalled for cognition_id in old_ids
        ):
            raise ValueError("xingshi.formal.cognition_revision_mismatch")
        old_refs = [
            XingshiCognitionOldRef(
                cognition_id=cognition_id,
                revision=int(recalled[cognition_id]["revision"]),
            )
            for cognition_id in old_ids
        ]
        old_by_id = {value.cognition_id: value.revision for value in old_refs}
        raw_outputs = item.get("outputs") or []
        outputs: list[XingshiCognitionProposal] = []
        for raw in raw_outputs:
            value = dict(raw)
            selected_id = str(value.get("cognition_id", ""))
            if selected_id and selected_id not in old_by_id:
                raise ValueError("xingshi.formal.cognition_selector_unknown")
            cognition_id = str(
                value.pop("cognition_id", "")
                or "cognition_" + self._semantic_digest(value)[:32]
            )
            expected_revision = old_by_id.get(cognition_id)
            classification_basis = value.pop("classification_basis", None)
            source_refs = value.pop("source_refs", [])
            outputs.append(
                XingshiCognitionProposal.model_validate(
                    {
                        "expected_revision": expected_revision,
                        "payload": {"cognition_id": cognition_id, **value},
                        "classification_basis": classification_basis,
                        "source_refs": source_refs,
                    }
                )
            )
        old_count = len(old_refs)
        output_count = len(outputs)
        shape_valid = {
            "create": old_count == 0 and output_count == 1,
            "replace": old_count == 1 and output_count == 1,
            "retag": old_count == 1 and output_count == 1,
            "reweight": old_count == 1 and output_count == 1,
            "merge": old_count >= 2 and output_count == 1,
            "split": old_count == 1 and output_count >= 2,
            "retire": old_count == 1 and output_count == 0,
            "no_change": old_count == 1 and output_count == 0,
        }[operation]
        if not shape_valid:
            expected_counts = {
                "create": "0 old_refs and exactly 1 output",
                "replace": "exactly 1 old_ref and exactly 1 output",
                "retag": "exactly 1 old_ref and exactly 1 output",
                "reweight": "exactly 1 old_ref and exactly 1 output",
                "merge": "at least 2 old_refs and exactly 1 output",
                "split": "exactly 1 old_ref and at least 2 outputs",
                "retire": "exactly 1 old_ref and 0 outputs",
                "no_change": "exactly 1 old_ref and 0 outputs",
            }[operation]
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                (
                    f"Cognition operation '{operation}' received {old_count} "
                    f"old_refs and {output_count} outputs; it requires "
                    f"{expected_counts}."
                ),
                details={
                    "reason": "cognition_operation_shape_invalid",
                    "operation": operation,
                    "old_ref_count": old_count,
                    "output_count": output_count,
                },
            )
        if operation in {"replace", "retag", "reweight"}:
            output = outputs[0]
            expected = old_by_id.get(output.payload.cognition_id)
            if expected is None or output.expected_revision != expected:
                raise ValueError("xingshi.formal.cognition_revision_mismatch")
        elif operation == "merge":
            output = outputs[0]
            expected = old_by_id.get(output.payload.cognition_id)
            if expected is None:
                if output.expected_revision is not None:
                    raise ValueError("xingshi.formal.cognition_revision_mismatch")
            elif output.expected_revision != expected:
                raise ValueError("xingshi.formal.cognition_revision_mismatch")
        elif operation == "split":
            old_id = old_refs[0].cognition_id
            for output in outputs:
                expected = old_by_id.get(output.payload.cognition_id)
                if output.payload.cognition_id == old_id:
                    if output.expected_revision != expected:
                        raise ValueError("xingshi.formal.cognition_revision_mismatch")
                elif output.expected_revision is not None:
                    raise ValueError("xingshi.formal.cognition_revision_mismatch")
        return {
            "operation": operation,
            "old_refs": [value.model_dump(mode="json") for value in old_refs],
            "outputs": [
                value.model_dump(mode="json", exclude_none=True) for value in outputs
            ],
            "judgment": str(item.get("judgment", "")).strip(),
            **(
                {"reasoning": str(item["reasoning"]).strip()}
                if item.get("reasoning") is not None
                else {}
            ),
        }

    @classmethod
    def _expand_aliases(
        cls, value: Any, alias_to_ref: Mapping[str, str], *, key: str | None = None
    ) -> Any:
        if isinstance(value, dict):
            return {
                item_key: cls._expand_aliases(item, alias_to_ref, key=item_key)
                for item_key, item in value.items()
            }
        if isinstance(value, list):
            if key == "source_refs":
                refs = []
                for alias in value:
                    source_ref = alias_to_ref.get(str(alias))
                    if source_ref is None:
                        raise ValueError("xingshi.formal.stage_source_alias_unknown")
                    refs.append(source_ref)
                return refs
            return [cls._expand_aliases(item, alias_to_ref) for item in value]
        return value

    @classmethod
    def _alias_source_refs(
        cls,
        value: Any,
        ref_to_alias: Mapping[str, str],
        *,
        key: str | None = None,
    ) -> Any:
        if isinstance(value, dict):
            return {
                item_key: cls._alias_source_refs(
                    item,
                    ref_to_alias,
                    key=item_key,
                )
                for item_key, item in value.items()
            }
        if isinstance(value, list):
            if key == "source_refs":
                return [ref_to_alias.get(str(item), str(item)) for item in value]
            return [cls._alias_source_refs(item, ref_to_alias) for item in value]
        return value

    @staticmethod
    def _semantic_digest(value: Any) -> str:
        raw = json.dumps(
            value, ensure_ascii=False, sort_keys=True, separators=(",", ":")
        ).encode("utf-8")
        return hashlib.sha256(raw).hexdigest()

    @classmethod
    def _item_key(cls, collection: str, item: Mapping[str, Any]) -> str:
        if collection == "events":
            return str(
                item.get("existing_event_id")
                or "new_" + cls._semantic_digest(item)[:32]
            )
        if collection == "cognitions":
            old_ids = ",".join(value["cognition_id"] for value in item["old_refs"])
            new_ids = ",".join(
                value["payload"]["cognition_id"] for value in item["outputs"]
            )
            return f"{item['operation']}:{old_ids}:{new_ids}"
        if collection == "relationships":
            return str(item.get("person_id") or item["candidate_id"])
        if collection == "temporary_knowledge":
            return str(item["knowledge_id"])
        if collection == "organizations":
            return str(item["organization_id"])
        if collection == "organization_memberships":
            if item.get("person_id") is not None:
                return f"{item['organization_id']}:person:{item['person_id']}"
            if item.get("person_candidate_id") is not None:
                return f"{item['organization_id']}:candidate:{item['person_candidate_id']}"
            identity = item["person_channel_identity"]
            return f"{item['organization_id']}:{identity['key']}:{identity['value']}"
        if collection == "journals":
            return str(item["journal_id"])
        raise ValueError("xingshi.formal.stage_collection_invalid")

    def _reflection(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        _, _, _, binding = self._bound_binding(context)
        if binding["formal_task_kind"] != XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE.value:
            raise ValueError("xingshi.formal.reflection_task_not_allowed")
        action = arguments.get("action")
        if action not in {"overview", "read", "submit", "remove"}:
            raise ValueError("xingshi.formal.reflection_action_invalid")
        if action in {"overview", "read"}:
            if set(arguments) - ({"action"} if action == "overview" else {"action", "page"}):
                raise ValueError("xingshi.formal.reflection_arguments_invalid")
            store, beichen_run_id, _, binding = self._bound_binding(context)
            state = store.load_formal_reflection_state(binding)
            index = store.material_resolver(binding)
            page = arguments.get("page")
            if action == "overview" or page is None:
                state["reflection_context"] = index.reflection_context(beichen_run_id)
                return self._reflection_overview(state) if action == "overview" else self._reflection_read_context(state)
            if isinstance(page, bool) or not isinstance(page, int) or page < 0:
                raise ValueError("xingshi.formal.reflection_page_invalid")
            page_count = index.reflection_page_count(beichen_run_id)
            result = {
                "page": page,
                "page_count": page_count,
                "next_page": page + 1 if page + 1 < page_count else None,
                "has_more": page + 1 < page_count,
                "content": self._visible_reflection_value(index.reflection_page(beichen_run_id, page)) if page < page_count else None,
            }
            if not result["has_more"]:
                prefix = "本次反思证据没有更多内容，无需继续请求后续页。" if page >= page_count else "本次反思证据已到末尾。"
                result["notice"] = prefix + "末尾不代表本任务其他来源已读完或业务已完成；可按需检查已填结果，整体工作完成后按需清理当前任务账本并调用 xingshi_formal_finish。"
            return result
        store, beichen_run_id, metadata, state = self._bound(context)
        if action == "remove":
            if set(arguments) != {"action"}:
                raise ValueError("xingshi.formal.reflection_arguments_invalid")

            reflection_context = self._reflection_context(state)

            def remove(current: dict[str, Any]) -> dict[str, Any]:
                self._carry_reflection_context(current, reflection_context)
                current["reflection_draft"] = None
                return current

            store.mutate_formal_task_state(beichen_run_id, metadata, remove)
            return _PersistedMutationResult(removed=True, draft=None)

        if "page" in arguments:
            raise ValueError("xingshi.formal.reflection_arguments_invalid")
        draft = self._validate_reflection_draft(arguments, state)
        reflection_context = self._reflection_context(state)

        def submit(current: dict[str, Any]) -> dict[str, Any]:
            self._carry_reflection_context(current, reflection_context)
            current["reflection_draft"] = draft
            return current

        next_state = store.mutate_formal_task_state(beichen_run_id, metadata, submit)
        return _PersistedMutationResult({
            "submitted": True,
            "eligibility": self._reflection_eligibility(
                self._reflection_context(next_state)
            ),
            "draft": self._visible_draft(next_state.get("reflection_draft")),
        })

    @staticmethod
    def _reflection_context(state: Mapping[str, Any]) -> Mapping[str, Any] | None:
        for key in _REFLECTION_CONTEXT_KEYS:
            value = state.get(key)
            if isinstance(value, Mapping):
                return value
        return None

    @classmethod
    def _carry_reflection_context(
        cls,
        state: dict[str, Any],
        context: Mapping[str, Any] | None,
    ) -> None:
        if cls._reflection_context(state) is None and isinstance(context, Mapping):
            state["reflection_context"] = json.loads(
                json.dumps(context, ensure_ascii=False)
            )

    @classmethod
    def _reflection_eligibility(cls, context: Mapping[str, Any] | None) -> str:
        if not isinstance(context, Mapping):
            return "evidence_unavailable"
        for key in ("eligibility", "status"):
            value = context.get(key)
            if isinstance(value, str):
                normalized = value.strip().lower()
                aliases = {
                    "blank": "empty",
                    "empty_target": "empty",
                    "not_due": "not_mature",
                    "not_matured": "not_mature",
                    "reviewed": "already_reviewed",
                    "unavailable": "evidence_unavailable",
                    "eligible": "due",
                    "mature": "due",
                }
                normalized = aliases.get(normalized, normalized)
                if normalized in _REFLECTION_ELIGIBILITIES:
                    return normalized
        preview = context.get("preview")
        if isinstance(preview, Mapping):
            nested = cls._reflection_eligibility(preview)
            if nested != "evidence_unavailable":
                return nested
        if context.get("evidence_available") is False:
            return "evidence_unavailable"
        if context.get("already_reviewed") is True:
            return "already_reviewed"
        if context.get("blank") is True:
            return "empty"
        if context.get("due") is True or context.get("mature_strictly_over_7d") is True:
            return "due"
        if context:
            return "not_mature"
        return "evidence_unavailable"

    @classmethod
    def _visible_reflection_value(cls, value: Any, key: str | None = None) -> Any:
        del key
        if isinstance(value, Mapping):
            visible: dict[str, Any] = {}
            for item_key, item in value.items():
                normalized = str(item_key).lower()
                if (
                    normalized in _REFLECTION_TECHNICAL_KEYS
                    or normalized.endswith("_sha256")
                    or normalized.endswith("_revision")
                    or normalized
                    in {
                        "beichen_run_id",
                        "formal_job_id",
                        "formal_run_id",
                        "formal_step_id",
                        "execution_id",
                        "target_revision",
                        "revision",
                    }
                ):
                    continue
                visible[str(item_key)] = cls._visible_reflection_value(item)
            return visible
        if isinstance(value, list):
            return [cls._visible_reflection_value(item) for item in value]
        return value

    @classmethod
    def _reflection_target(
        cls, context: Mapping[str, Any] | None
    ) -> dict[str, Any] | None:
        if not isinstance(context, Mapping):
            return None
        target = context.get("target")
        if not isinstance(target, Mapping):
            preview = context.get("preview")
            target = preview.get("target") if isinstance(preview, Mapping) else None
        if not isinstance(target, Mapping):
            return None
        return cls._visible_reflection_value(target)

    @classmethod
    def _visible_draft(cls, draft: Any) -> dict[str, Any] | None:
        if not isinstance(draft, Mapping):
            return None
        return cls._visible_reflection_value(draft)

    @classmethod
    def _reflection_overview(cls, state: Mapping[str, Any]) -> dict[str, Any]:
        context = cls._reflection_context(state)
        eligibility = cls._reflection_eligibility(context)
        return {
            "available": eligibility != "evidence_unavailable",
            "eligibility": eligibility,
            "target": cls._reflection_target(context),
            "draft": cls._visible_draft(state.get("reflection_draft")),
        }

    @classmethod
    def _reflection_read_context(cls, state: Mapping[str, Any]) -> dict[str, Any]:
        context = cls._reflection_context(state)
        return {
            "eligibility": cls._reflection_eligibility(context),
            "target": cls._reflection_target(context),
            "draft": cls._visible_draft(state.get("reflection_draft")),
        }

    @classmethod
    def _validate_reflection_draft(
        cls, arguments: Mapping[str, Any], state: Mapping[str, Any]
    ) -> dict[str, Any]:
        allowed = {
            "action",
            "disposition",
            "score",
            "rationale",
            "thought",
            "reference_content",
            "reference_reason",
            "work_mode_id",
            "replacement_utf8",
        }
        if set(arguments) - allowed:
            raise ValueError("xingshi.formal.reflection_arguments_invalid")
        disposition = arguments.get("disposition")
        if (
            not isinstance(disposition, str)
            or disposition not in _REFLECTION_DISPOSITIONS
        ):
            raise ValueError("xingshi.formal.reflection_disposition_invalid")

        def text_field(
            key: str, *, required: bool = False, max_length: int
        ) -> str | None:
            raw = arguments.get(key)
            if raw is None:
                if required:
                    raise ValueError(f"xingshi.formal.reflection_{key}_required")
                return None
            if not isinstance(raw, str):
                raise ValueError(f"xingshi.formal.reflection_{key}_invalid")
            value = raw.strip()
            if not value or len(value.encode("utf-8")) > max_length:
                if required:
                    raise ValueError(f"xingshi.formal.reflection_{key}_required")
                raise ValueError(f"xingshi.formal.reflection_{key}_invalid")
            return value

        rationale = text_field("rationale", required=True, max_length=16_384)
        thought = text_field("thought", max_length=16_384)
        reference_content = text_field(
            "reference_content",
            required=disposition == "update_reference",
            max_length=16_384,
        )
        reference_reason = text_field("reference_reason", max_length=4_096)
        raw_work_mode_id = arguments.get("work_mode_id")
        if raw_work_mode_id is None:
            work_mode_id = None
            if disposition == "replace_work_mode_prompt":
                raise ValueError("xingshi.formal.reflection_work_mode_id_required")
        elif (
            isinstance(raw_work_mode_id, bool)
            or not isinstance(raw_work_mode_id, int)
            or not 1 <= raw_work_mode_id <= 65_535
        ):
            raise ValueError("xingshi.formal.reflection_work_mode_id_invalid")
        else:
            work_mode_id = raw_work_mode_id
        replacement_utf8 = text_field(
            "replacement_utf8",
            required=disposition
            in {
                "replace_persona_prompt",
                "replace_work_mode_prompt",
            },
            max_length=262_144,
        )
        score = arguments.get("score")
        if score is not None and (
            isinstance(score, bool)
            or not isinstance(score, int)
            or not 1 <= score <= 10
        ):
            raise ValueError("xingshi.formal.reflection_score_invalid")

        fields = {
            "reference_content": reference_content,
            "reference_reason": reference_reason,
            "work_mode_id": work_mode_id,
            "replacement_utf8": replacement_utf8,
        }
        if disposition == "no_change" and any(
            value is not None for value in fields.values()
        ):
            raise ValueError("xingshi.formal.reflection_fields_invalid")
        if disposition == "update_reference" and any(
            fields[key] is not None for key in ("work_mode_id", "replacement_utf8")
        ):
            raise ValueError("xingshi.formal.reflection_fields_invalid")
        if disposition == "replace_persona_prompt" and any(
            fields[key] is not None
            for key in ("reference_content", "reference_reason", "work_mode_id")
        ):
            raise ValueError("xingshi.formal.reflection_fields_invalid")
        if disposition == "replace_work_mode_prompt" and any(
            fields[key] is not None for key in ("reference_content", "reference_reason")
        ):
            raise ValueError("xingshi.formal.reflection_fields_invalid")

        draft: dict[str, Any] = {
            "schema_version": 1,
            "disposition": disposition,
            "rationale": rationale,
        }
        if score is not None:
            draft["score"] = score
        for key, value in fields.items():
            if value is not None:
                draft[key] = value
        if thought is not None:
            draft["thought"] = thought
        return draft

    @classmethod
    def _validate_stored_reflection_draft(
        cls, state: Mapping[str, Any]
    ) -> dict[str, Any] | None:
        draft = state.get("reflection_draft")
        if draft is None:
            return None
        if not isinstance(draft, Mapping):
            raise ValueError("xingshi.formal.reflection_draft_invalid")
        form = dict(draft)
        if form.pop("schema_version", None) != 1 or "action" in form:
            raise ValueError("xingshi.formal.reflection_draft_invalid")
        form = {"action": "submit", **form}
        try:
            return cls._validate_reflection_draft(form, state)
        except ValueError as exc:
            raise ValueError("xingshi.formal.reflection_draft_invalid") from exc

    @classmethod
    def _validate_reflection_for_finish(cls, state: Mapping[str, Any]) -> None:
        context = cls._reflection_context(state)
        if context is None:
            return
        eligibility = cls._reflection_eligibility(context)
        draft = cls._validate_stored_reflection_draft(state)
        if eligibility == "evidence_unavailable":
            raise ValueError("xingshi.formal.reflection_context_unavailable")
        if eligibility == "due" and draft is None:
            raise ValueError("xingshi.formal.required_reflection_missing")

    @classmethod
    def _bound_reflection_draft(cls, state: Mapping[str, Any]) -> dict[str, Any] | None:
        draft = cls._validate_stored_reflection_draft(state)
        if draft is None:
            return None
        context = cls._reflection_context(state)
        if not isinstance(context, Mapping):
            raise ValueError("xingshi.formal.reflection_context_unavailable")
        preview = context.get("preview")
        if not isinstance(preview, Mapping):
            raise ValueError("xingshi.formal.reflection_context_unavailable")
        preview_receipt = preview.get("preview_receipt_sha256")
        if not isinstance(preview_receipt, str) or not preview_receipt:
            raise ValueError("xingshi.formal.reflection_context_unavailable")
        bound = dict(draft)
        bound["preview_receipt_sha256"] = preview_receipt
        evidence_coverage = context.get("evidence_coverage_sha256")
        if evidence_coverage is not None:
            bound["evidence_coverage_sha256"] = evidence_coverage
        return bound

    def _review(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        if arguments:
            raise ValueError("xingshi.formal.review_arguments_invalid")
        store, _, _, state = self._bound(context)
        reading_view = self._reading_workset(store, state)["reading_view"]
        self._validate_membership_dependencies(state, reading_view)
        _, ref_to_alias = self._aliases(reading_view)
        finish = state.get("finish")
        result: dict[str, Any] = {
            "finished": isinstance(finish, Mapping),
            "counts": self._staged_counts(state),
            "staged": self._alias_source_refs(
                self._project_local_person_selectors(self._staged_lists(state), state),
                ref_to_alias,
            ),
        }
        if state.get("local_person_subjects"):
            result["local_person_subjects"] = self._alias_source_refs(
                self._local_person_rows(state), ref_to_alias,
            )
        if isinstance(finish, Mapping):
            result["decision"] = finish.get("decision")
        return result

    def _finish(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        if arguments:
            raise ValueError("xingshi.formal.finish_arguments_invalid")
        store, beichen_run_id, metadata, bound_state = self._bound(context)
        reflection_context = self._reflection_context(bound_state)

        def finish(current: dict[str, Any]) -> dict[str, Any]:
            self._carry_reflection_context(current, reflection_context)
            self._validate_reflection_for_finish(current)
            reading_view = self._reading_workset(store, current)["reading_view"]
            self._validate_membership_dependencies(current, reading_view)
            task_kind = XingshiFormalTaskKind(
                str(current["binding"]["formal_task_kind"])
            )
            if (
                task_kind
                in {
                    XingshiFormalTaskKind.WEEKLY_JOURNAL,
                    XingshiFormalTaskKind.MONTHLY_JOURNAL,
                    XingshiFormalTaskKind.YEARLY_JOURNAL,
                }
                and len(current["staged"]["journals"]) != 1
            ):
                raise ValueError("xingshi.formal.required_journal_missing")
            count = sum(self._staged_counts(current).values())
            decision = "noop" if count == 0 else "completed"
            proposal = self._proposal(current, store)
            current["finish"] = {
                "decision": decision,
                "proposal": proposal,
                "proposal_sha256": _sha256_json(proposal),
            }
            return current

        state = store.finish_formal_task_state(beichen_run_id, metadata, finish)
        result = {
            "finished": True,
            "decision": state["finish"]["decision"],
            "counts": self._staged_counts(state),
        }
        return result if bound_state.get("finish") is not None else _PersistedMutationResult(result)

    def _proposal(
        self,
        state: Mapping[str, Any],
        store: _FormalArtifactStore,
    ) -> dict[str, Any]:
        staged = self._staged_lists(state)
        cognitions: list[XingshiCognitionProposal] = []
        revisions: list[XingshiCognitionRevisionProposal] = []
        for staged_operation in staged["cognitions"]:
            kind = staged_operation["operation"]
            old_refs = [
                XingshiCognitionOldRef.model_validate(value)
                for value in staged_operation["old_refs"]
            ]
            outputs = [
                XingshiCognitionProposal.model_validate(value)
                for value in staged_operation["outputs"]
            ]
            operation_digest = _sha256_json(staged_operation)
            candidate_id = f"direct_{operation_digest[:32]}"
            judgment = staged_operation["judgment"]
            reasoning = staged_operation.get("reasoning")
            old_ids = [value.cognition_id for value in old_refs]
            if not outputs:
                revisions.append(
                    XingshiCognitionRevisionProposal(
                        revision_id=f"revision_{operation_digest[:32]}",
                        candidate_id=candidate_id,
                        new_cognition=None,
                        all_old_refs=old_refs,
                        model_judgment=judgment,
                        model_reasoning=reasoning,
                        operations=[
                            XingshiCognitionOperation(
                                operation_id=f"operation_{operation_digest[:32]}",
                                kind=kind,
                                old_cognition_ids=old_ids,
                                note=judgment,
                            )
                        ],
                    )
                )
                continue
            for ordinal, cognition in enumerate(outputs):
                payload = cognition.payload
                digest = _sha256_json(
                    {
                        "operation": staged_operation,
                        "output_ordinal": ordinal,
                    }
                )
                cognitions.append(cognition)
                revisions.append(
                    XingshiCognitionRevisionProposal(
                        revision_id=f"revision_{digest[:32]}",
                        candidate_id=candidate_id,
                        new_cognition=XingshiCognitionPayload.model_validate(payload),
                        all_old_refs=old_refs,
                        model_judgment=judgment,
                        model_reasoning=reasoning,
                        operations=[
                            XingshiCognitionOperation(
                                operation_id=f"operation_{digest[:32]}",
                                kind=kind,
                                old_cognition_ids=old_ids,
                                note=judgment,
                            )
                        ],
                    )
                )
        binding = state["binding"]
        envelope_payload = {
            "schema_version": 1,
            "proposal_mode": "task_bound_direct",
            "run_id": binding["formal_run_id"],
            "step_id": binding["formal_step_id"],
            "source_manifest_sha256": binding["formal_source_manifest_sha256"],
            "events": staged["events"],
            "cognitions": [
                item.model_dump(mode="json", exclude_none=True) for item in cognitions
            ],
            "cognition_revisions": [
                item.model_dump(mode="json", exclude_none=True) for item in revisions
            ],
            "relationships": staged["relationships"],
            "temporary_knowledge": staged["temporary_knowledge"],
            "organizations": staged["organizations"],
            "organization_memberships": staged["organization_memberships"],
            "journals": staged["journals"],
            "self_reflection": self._bound_reflection_draft(state),
        }
        envelope = XingshiFormalProposalEnvelope.model_validate(envelope_payload)
        proposal = envelope.model_dump(mode="json", exclude_none=True)
        reflection = proposal.get("self_reflection")
        if isinstance(reflection, dict):
            # The current wire form omits semantic fields the model did not fill.
            proposal["self_reflection"] = {
                key: value for key, value in reflection.items() if value is not None
            }
        else:
            # The host wire contract deliberately requires an explicit null so
            # missing reflection data cannot be confused with an older schema.
            proposal["self_reflection"] = None
        return proposal

    @staticmethod
    def _staged_counts(state: Mapping[str, Any]) -> dict[str, int]:
        return {collection: len(items) for collection, items in state["staged"].items()}

    @staticmethod
    def _staged_lists(state: Mapping[str, Any]) -> dict[str, list[dict[str, Any]]]:
        return {
            collection: [items[key] for key in sorted(items)]
            for collection, items in state["staged"].items()
        }

    def _cap(
        self,
        capability_id: str,
        llm_name: str,
        description: str,
        properties: dict[str, Any],
        callback: Callable[[dict[str, Any], ToolExecutionContext], Any],
        *,
        required: tuple[str, ...] = (),
        side_effect: CapabilitySideEffect = CapabilitySideEffect.READ,
        strict: bool = True,
        input_schema: dict[str, Any] | None = None,
    ) -> CapabilityRegistration:
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=capability_id,
                llm_name=llm_name,
                description=description,
                input_schema=input_schema
                or {
                    "type": "object",
                    "properties": properties,
                    "required": list(required),
                    "additionalProperties": False,
                },
                output_schema={"type": "object"},
                strict=strict,
                side_effect=side_effect,
                allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT),
            ),
            handler=_Handler(callback, self._bounded_result, side_effect=side_effect),
        )

    def _bounded_result(self, value: Any, context: ToolExecutionContext) -> Any:
        if not isinstance(value, dict):
            return value
        if value.get("status") == "context_budget_exceeded" and not isinstance(value, _ResultRead):
            return value
        serialized = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        threshold = self._source_budget(context)
        if isinstance(value, _ResultRead):
            if len(serialized) > threshold:
                raise ValueError("xingshi.formal.tool_result_budget_too_small")
            return value
        if len(serialized) <= threshold:
            return value
        store, run_id, _, _ = self._bound_binding(context)
        locator = store.save_formal_tool_result(run_id, value)
        result = {"status": "result_requires_paging", "complete": False,
                  "content_type": "application/json; charset=utf-8", **locator,
                  "read_request": {"action": "result", "result_ref": locator["result_ref"], "byte_start": 0}}
        for key in ("finished", "decision", "counts", "collection", "candidate_alias", "offset", "next_offset", "row_count"):
            if key in value:
                result[key] = value[key]
        if len(json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) > threshold:
            raise ValueError("xingshi.formal.tool_result_budget_too_small")
        return result


__all__ = ["XingshiFormalTaskCapabilityProvider"]
