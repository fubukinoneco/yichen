from __future__ import annotations

import hashlib
import json
from datetime import datetime
from enum import StrEnum
from typing import Any
from uuid import uuid4

from pydantic import Field, field_validator, model_validator

from ..contracts.common import (
    ContractModel,
    ensure_json_serializable,
    ensure_utc,
    utc_now,
)


def xsy_canonical_hash(value: Any) -> str:
    payload = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def new_xsy_id(prefix: str) -> str:
    return f"{prefix}_{uuid4().hex}"


class XsyDataNature(StrEnum):
    EVIDENCE = "evidence"
    INTERPRETIVE = "interpretive"
    MAPPING = "mapping"
    STATE = "state"
    CONFIGURATION = "configuration"
    LOG = "log"


class XsyStorageBackend(StrEnum):
    POSTGRESQL_TARGET = "postgresql_target"
    SQLITE_RUNTIME = "sqlite_runtime"
    JSON_WORKSPACE = "json_workspace"
    LOG_FILE = "log_file"
    MATERIAL_NAVIGATION = "material_navigation"


class XsyDocumentFormat(StrEnum):
    JSON = "json"
    YAML = "yaml"
    TOML = "toml"
    MARKDOWN = "markdown"
    TEXT = "text"


class YanxianNodeType(StrEnum):
    FIELD_SELECT = "field_select"
    FREE = "free"
    FIELD_CLASSIFY = "field_classify"
    FIELD_SUMMARY = "field_summary"
    FIELD_TRANSFORM = "field_transform"
    FIELD_FILTER = "field_filter"
    STORAGE = "storage"
    TIME_TRIGGER = "time_trigger"
    CHAT_BOX = "chat_box"
    TABLE_IO = "table_io"
    FILE_READ = "file_read"
    FIELD_COMPARE = "field_compare"
    FIELD_SCORE = "field_score"
    FIELD_JUDGE = "field_judge"
    MEMORY_QUERY = "memory_query"
    TABLE_READ = "table_read"
    TABLE_WRITE = "table_write"
    DOCUMENT_READ = "document_read"
    DOCUMENT_WRITE = "document_write"
    TOOL_CALL = "tool_call"
    LLM_ANALYSIS = "llm_analysis"
    FILTER = "filter"
    SUMMARY = "summary"
    CLASSIFY = "classify"
    JUDGE = "judge"
    COMPARE = "compare"
    SCORE = "score"
    BRANCH = "branch"
    MERGE = "merge"
    REVIEW = "review"
    USER_CONFIRM = "user_confirm"
    OUTPUT = "output"


class YanxianPortDirection(StrEnum):
    INPUT = "input"
    OUTPUT = "output"


class YanxianPortDataType(StrEnum):
    TEXT = "Text"
    TEXT_LIST = "TextList"
    RECORD = "Record"
    RECORD_LIST = "RecordList"
    TABLE_REF = "TableRef"
    DOC_REF = "DocRef"
    MATERIAL_REF = "MaterialRef"
    MEMORY_REF = "MemoryRef"
    KNOWLEDGE_REF = "KnowledgeRef"
    ETHICS_REF = "EthicsRef"
    RELATION_REF = "RelationRef"
    TAG_REF = "TagRef"
    SCORE = "Score"
    BOOLEAN = "Boolean"
    JSON = "JSON"
    PROMPT = "Prompt"
    TOOL_RESULT = "ToolResult"
    USER_DECISION = "UserDecision"


class YanxianParameterControl(StrEnum):
    TEXT = "text"
    TEXTAREA = "textarea"
    PROMPT = "prompt"
    NUMBER = "number"
    SELECT = "select"
    CHECKBOX = "checkbox"


class YanxianGraphStatus(StrEnum):
    DRAFT = "draft"
    PUBLISHED = "published"
    DISABLED = "disabled"


class XsyTableDeclaration(ContractModel):
    table_name: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)?$",
        max_length=128,
    )
    display_name: str = Field(min_length=1, max_length=128)
    purpose: str = Field(default="", max_length=4096)
    data_nature: XsyDataNature
    logical_views: list[str] = Field(default_factory=list)
    storage_backend: XsyStorageBackend = XsyStorageBackend.POSTGRESQL_TARGET
    structure_version: int = Field(default=1, ge=1)
    is_evidence_layer: bool = False
    llm_query_enabled: bool = True
    llm_edit_enabled: bool = False
    user_edit_enabled: bool = True
    query_modes: list[str] = Field(default_factory=list)
    write_modes: list[str] = Field(default_factory=list)
    index_strategy: str = Field(default="", max_length=4096)
    backup_strategy: str = Field(default="", max_length=4096)
    migration_strategy: str = Field(default="", max_length=4096)
    cleanup_strategy: str = Field(default="", max_length=4096)
    linked_tools: list[str] = Field(default_factory=list)
    linked_graphs: list[str] = Field(default_factory=list)
    recommended_fields: list[dict[str, Any]] = Field(default_factory=list)
    notes: str = Field(default="", max_length=8192)
    is_test_table: bool = True
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator(
        "logical_views",
        "query_modes",
        "write_modes",
        "linked_tools",
        "linked_graphs",
    )
    @classmethod
    def validate_text_list(cls, value: list[str]) -> list[str]:
        result = [item.strip() for item in value if item.strip()]
        if len(result) != len(set(result)):
            raise ValueError("text list values must be unique")
        return result

    @field_validator("recommended_fields")
    @classmethod
    def validate_fields(cls, value: list[dict[str, Any]]) -> list[dict[str, Any]]:
        return ensure_json_serializable(
            value,
            field_name="recommended_fields",
        )

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_evidence_permissions(self) -> "XsyTableDeclaration":
        if self.data_nature == XsyDataNature.EVIDENCE and not self.is_evidence_layer:
            raise ValueError("evidence tables must set is_evidence_layer")
        if self.is_evidence_layer and self.llm_edit_enabled:
            raise ValueError("evidence layer tables cannot enable LLM edits")
        protected = {"xsy_test_sequence_memory", "xsy_test_archive_memory"}
        if self.table_name in protected and self.llm_edit_enabled:
            raise ValueError("protected memory tables cannot enable LLM edits")
        return self


class XsyDocumentDeclaration(ContractModel):
    doc_id: str = Field(
        default_factory=lambda: new_xsy_id("xdoc"),
        pattern=r"^xdoc_[0-9a-f]{32}$",
    )
    title: str = Field(min_length=1, max_length=128)
    doc_format: XsyDocumentFormat = XsyDocumentFormat.MARKDOWN
    purpose: str = Field(default="", max_length=2048)
    storage_path: str | None = Field(default=None, max_length=512)
    logical_views: list[str] = Field(default_factory=list)
    llm_read_enabled: bool = True
    llm_edit_enabled: bool = False
    requires_user_confirmation: bool = True
    linked_graphs: list[str] = Field(default_factory=list)
    content: str = Field(default="", max_length=65536)
    version: int = Field(default=1, ge=1)
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("logical_views", "linked_graphs")
    @classmethod
    def validate_text_list(cls, value: list[str]) -> list[str]:
        result = [item.strip() for item in value if item.strip()]
        if len(result) != len(set(result)):
            raise ValueError("text list values must be unique")
        return result

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class XsyTableRecord(ContractModel):
    record_id: str = Field(
        default_factory=lambda: new_xsy_id("xrec"),
        pattern=r"^xrec_[0-9a-f]{32}$",
    )
    table_name: str = Field(max_length=128)
    summary: str = Field(default="", max_length=2048)
    content: dict[str, Any] = Field(default_factory=dict)
    source_ref: str | None = Field(default=None, max_length=256)
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("content")
    @classmethod
    def validate_content(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="content")

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class YanxianPosition(ContractModel):
    x: int = Field(default=80, ge=0, le=20000)
    y: int = Field(default=80, ge=0, le=20000)


class YanxianSize(ContractModel):
    width: int = Field(default=260, ge=120, le=2000)
    height: int = Field(default=160, ge=80, le=2000)


class YanxianPort(ContractModel):
    port_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:[.-][a-z0-9_]+)*$",
        max_length=96,
    )
    name: str = Field(min_length=1, max_length=128)
    direction: YanxianPortDirection
    data_type: YanxianPortDataType = YanxianPortDataType.JSON
    required: bool = False
    allow_multiple: bool = False
    default_value: Any = None
    description: str = Field(default="", max_length=1024)

    @field_validator("default_value")
    @classmethod
    def validate_default(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="default_value")


class YanxianNodeParameter(ContractModel):
    param_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:[.-][a-z0-9_]+)*$",
        max_length=96,
    )
    name: str = Field(min_length=1, max_length=128)
    control: YanxianParameterControl = YanxianParameterControl.TEXT
    required: bool = False
    default_value: Any = None
    current_value: Any = None
    options: list[str] = Field(default_factory=list)
    description: str = Field(default="", max_length=1024)

    @field_validator("default_value", "current_value")
    @classmethod
    def validate_value(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="parameter_value")

    @field_validator("options")
    @classmethod
    def validate_options(cls, value: list[str]) -> list[str]:
        return [item.strip() for item in value if item.strip()]


class YanxianLLMRoute(ContractModel):
    channel_id: str = Field(default="", max_length=128)
    model_id: str = Field(default="", max_length=128)

    @model_validator(mode="after")
    def validate_route_pair(self) -> "YanxianLLMRoute":
        if bool(self.channel_id) != bool(self.model_id):
            raise ValueError("LLM route requires both channel_id and model_id")
        return self


class YanxianNode(ContractModel):
    node_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:[.-][a-z0-9_]+)*$",
        max_length=128,
    )
    node_type: YanxianNodeType
    title: str = Field(min_length=1, max_length=128)
    description: str = Field(default="", max_length=4096)
    code_text: str = Field(default="", max_length=65536)
    prompt_template: str = Field(default="", max_length=65536)
    target_table: str | None = Field(default=None, max_length=128)
    target_document: str | None = Field(default=None, max_length=128)
    llm_route: YanxianLLMRoute | None = None
    callable_tools: list[str] = Field(default_factory=list)
    input_ports: list[YanxianPort] = Field(default_factory=list)
    output_ports: list[YanxianPort] = Field(default_factory=list)
    parameters: list[YanxianNodeParameter] = Field(default_factory=list)
    failure_policy: str = Field(default="stop", max_length=128)
    manual: str = Field(default="", max_length=65536)
    build_prompt: str = Field(default="", max_length=65536)
    build_cache: str = Field(default="", max_length=65536)
    build_locked: bool = False
    review_cache: str = Field(default="", max_length=65536)
    last_review_at: datetime | None = None
    test_output_cache: str = Field(default="", max_length=65536)
    last_test_run_at: datetime | None = None
    version: int = Field(default=1, ge=1)
    position: YanxianPosition = Field(default_factory=YanxianPosition)
    size: YanxianSize = Field(default_factory=YanxianSize)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("callable_tools")
    @classmethod
    def validate_tools(cls, value: list[str]) -> list[str]:
        result = [item.strip() for item in value if item.strip()]
        if len(result) != len(set(result)):
            raise ValueError("callable_tools must be unique")
        return result

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @field_validator("last_review_at", "last_test_run_at")
    @classmethod
    def validate_review_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_ports(self) -> "YanxianNode":
        input_ids = [item.port_id for item in self.input_ports]
        output_ids = [item.port_id for item in self.output_ports]
        if len(input_ids) != len(set(input_ids)):
            raise ValueError("input port IDs must be unique per node")
        if len(output_ids) != len(set(output_ids)):
            raise ValueError("output port IDs must be unique per node")
        if any(
            item.direction != YanxianPortDirection.INPUT for item in self.input_ports
        ):
            raise ValueError("input_ports must use input direction")
        if any(
            item.direction != YanxianPortDirection.OUTPUT for item in self.output_ports
        ):
            raise ValueError("output_ports must use output direction")
        return self


class YanxianEdge(ContractModel):
    edge_id: str = Field(
        default_factory=lambda: new_xsy_id("xedge"),
        pattern=r"^xedge_[0-9a-f]{32}$",
    )
    from_node: str = Field(min_length=1, max_length=128)
    from_port: str = Field(min_length=1, max_length=96)
    to_node: str = Field(min_length=1, max_length=128)
    to_port: str = Field(min_length=1, max_length=96)
    data_type: YanxianPortDataType = YanxianPortDataType.JSON
    label: str | None = Field(default=None, max_length=128)
    condition: str | None = Field(default=None, max_length=2048)
    allow_multicast: bool = False
    allow_merge: bool = False
    merge_strategy: str | None = Field(default=None, max_length=128)
    build_status: str = Field(default="pending", pattern=r"^(pending|built)$")
    build_prompt: str = Field(default="", max_length=8192)
    build_cache: str = Field(default="", max_length=65536)
    built_at: datetime | None = None

    @field_validator("built_at")
    @classmethod
    def validate_built_at(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None


class YanxianAnnotationBox(ContractModel):
    annotation_id: str = Field(
        default_factory=lambda: new_xsy_id("xanno"),
        pattern=r"^xanno_[0-9a-f]{32}$",
    )
    title: str = Field(default="", max_length=128)
    text: str = Field(default="", max_length=8192)
    position: YanxianPosition = Field(default_factory=YanxianPosition)
    size: YanxianSize = Field(default_factory=YanxianSize)
    border_color: str = Field(default="#3157d5", pattern=r"^#[0-9a-fA-F]{6}$")
    included_nodes: list[str] = Field(default_factory=list)
    included_tables: list[str] = Field(default_factory=list)
    included_text_boxes: list[str] = Field(default_factory=list)


class YanxianViewGroup(ContractModel):
    view_id: str = Field(
        default_factory=lambda: new_xsy_id("xview"),
        pattern=r"^xview_[0-9a-f]{32}$",
    )
    name: str = Field(min_length=1, max_length=128)
    description: str = Field(default="", max_length=4096)
    included_tables: list[str] = Field(default_factory=list)
    included_documents: list[str] = Field(default_factory=list)
    included_nodes: list[str] = Field(default_factory=list)
    included_edges: list[str] = Field(default_factory=list)
    canvas_position: YanxianPosition = Field(default_factory=YanxianPosition)
    size: YanxianSize = Field(default_factory=YanxianSize)
    color: str = Field(default="#3157d5", pattern=r"^#[0-9a-fA-F]{6}$")
    user_notes: str = Field(default="", max_length=8192)


class YanxianGraphDraft(ContractModel):
    draft_id: str = Field(
        default_factory=lambda: new_xsy_id("xgraph"),
        pattern=r"^xgraph_[0-9a-f]{32}$",
    )
    title: str = Field(min_length=1, max_length=128)
    purpose: str = Field(default="", max_length=4096)
    status: YanxianGraphStatus = YanxianGraphStatus.DRAFT
    revision: int = Field(default=1, ge=1)
    nodes: list[YanxianNode] = Field(default_factory=list)
    edges: list[YanxianEdge] = Field(default_factory=list)
    annotations: list[YanxianAnnotationBox] = Field(default_factory=list)
    view_groups: list[YanxianViewGroup] = Field(default_factory=list)
    max_loop_count: int = Field(default=8, ge=1, le=100)
    notes: str = Field(default="", max_length=16384)
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    def summary(self) -> dict[str, Any]:
        return {
            "draft_id": self.draft_id,
            "title": self.title,
            "status": self.status.value,
            "revision": self.revision,
            "node_count": len(self.nodes),
            "edge_count": len(self.edges),
            "annotation_count": len(self.annotations),
            "view_group_count": len(self.view_groups),
            "updated_at": self.updated_at.isoformat(),
        }


class YanxianPublishedGraph(ContractModel):
    graph_id: str = Field(
        default_factory=lambda: new_xsy_id("xpub"),
        pattern=r"^xpub_[0-9a-f]{32}$",
    )
    source_draft_id: str = Field(pattern=r"^xgraph_[0-9a-f]{32}$")
    title: str = Field(min_length=1, max_length=128)
    version: int = Field(default=1, ge=1)
    enabled: bool = True
    trigger_conditions: list[str] = Field(default_factory=list)
    graph_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    draft_snapshot: YanxianGraphDraft
    published_at: datetime = Field(default_factory=utc_now)
    governance_proposal_id: str | None = Field(
        default=None,
        pattern=r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$",
    )
    governance_candidate_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    governance_base_graph_hash: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    governance_revision: int | None = Field(default=None, ge=1)

    @field_validator("published_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_governance_provenance(self) -> "YanxianPublishedGraph":
        values = (
            self.governance_proposal_id,
            self.governance_candidate_sha256,
            self.governance_base_graph_hash,
            self.governance_revision,
        )
        if any(value is not None for value in values) and any(
            value is None for value in values
        ):
            raise ValueError("governed formal graph provenance is incomplete")
        return self

    @property
    def has_governance_provenance(self) -> bool:
        return self.governance_proposal_id is not None


class YanxianValidationResult(ContractModel):
    valid: bool
    errors: list[str] = Field(default_factory=list)
    warnings: list[str] = Field(default_factory=list)


class XingshiDesignWorkspaceState(ContractModel):
    workspace_layout_version: int = Field(default=5, ge=4)
    revision: int = Field(default=1, ge=1)
    tables: list[XsyTableDeclaration] = Field(default_factory=list)
    documents: list[XsyDocumentDeclaration] = Field(default_factory=list)
    records: list[XsyTableRecord] = Field(default_factory=list)
    drafts: list[YanxianGraphDraft] = Field(default_factory=list)
    published_graphs: list[YanxianPublishedGraph] = Field(default_factory=list)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)
