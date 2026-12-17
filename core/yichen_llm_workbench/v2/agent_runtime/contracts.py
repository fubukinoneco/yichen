"""The process-private conversation-framework to Workbench binding.

Only the host's registered authority can issue this object. None of the
callbacks, subject data, permission refs, or approval receipts are wire input.
"""

from __future__ import annotations

from collections.abc import Callable
from concurrent.futures import Future
from dataclasses import dataclass, field
import re
from typing import TYPE_CHECKING, Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator

if TYPE_CHECKING:
    from ..plugins.lifecycle import PluginMaterial


class InteractiveError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


HardDenialReason = Literal["protected_path", "backup_required"]
HARD_DENIAL_REASONS = frozenset({"protected_path", "backup_required"})
ApprovalDenialReason = Literal["approval_denied", "approval_expired", "approval_invalidated"]
APPROVAL_DENIAL_REASONS = frozenset({"approval_denied", "approval_expired", "approval_invalidated"})
APPROVAL_TEXT_LIMIT = 512


def bounded_approval_text(value: object) -> str | None:
    if (type(value) is not str or len(value) > APPROVAL_TEXT_LIMIT
            or any(ord(char) < 32 and char not in "\t\r\n" for char in value)):
        return None
    try:
        value.encode("utf-8")
    except UnicodeError:
        return None
    return value.strip() or None


@dataclass(frozen=True, slots=True)
class InteractiveHardDenial:
    """A fixed owner refusal or an exact action already refused by the user."""

    reason_code: HardDenialReason | Literal["approval_denied"]

    def __post_init__(self):
        if (type(self.reason_code) is not str or
                (self.reason_code not in HARD_DENIAL_REASONS and self.reason_code != "approval_denied")):
            raise ValueError("unsupported deterministic denial reason")


@dataclass(frozen=True, slots=True)
class InteractiveApprovalFeedback:
    """Process-local follow-up for a granted action that has not run yet."""

    text: str = field(repr=False)
    sample_received: Callable[[], None] = field(repr=False)


@dataclass(frozen=True, slots=True)
class InteractiveApprovalRequired:
    """A single host-owned decision for these exact authorized arguments.

    ``decision`` completes True/False or expires. ``consume`` revalidates the
    current actor, permissions and action and consumes the positive receipt
    once. Neither a completed Future nor a user-supplied value is permission.
    ``denial_reason`` only projects a settlement fact; ``denial_feedback`` is
    optional user text for the refused call. Neither is a grant.
    """

    decision: Future[bool]
    consume: Callable[[], bool]
    denial_reason: Callable[[], ApprovalDenialReason | None] | None = field(default=None, repr=False)
    denial_feedback: Callable[[], str | None] | None = field(default=None, repr=False)
    approval_feedback: Callable[[], InteractiveApprovalFeedback | None] | None = field(default=None, repr=False)
    reviewer_reason: Callable[[], str | None] | None = field(default=None, repr=False)


@dataclass(frozen=True, slots=True)
class InteractiveAgentTurn:
    agent_uid: str
    owner_epoch: int
    turn_id: str


@dataclass(frozen=True, slots=True)
class InteractiveChildExecution:
    """Exact active sponsor chain at admission, rooted in a real main turn."""

    ancestors: tuple[InteractiveAgentTurn, ...]
    role: Literal["general", "research", "execution", "vision"] = "general"


@dataclass(frozen=True, slots=True)
class InteractiveAgentMail:
    sender_uid: str
    text: str
    transfer_offer_id: str | None = None


@dataclass(frozen=True, slots=True, weakref_slot=True, eq=False)
class InteractiveBinding:
    subject_id: str
    project_id: str
    conversation_id: str
    agent_uid: str
    owner_epoch: int
    authorize: Callable[[str, str | None, dict | None], bool | InteractiveApprovalRequired | InteractiveHardDenial]
    model_refs: tuple[str, ...]
    tool_refs: tuple[str, ...]
    read_context: Callable[[int], tuple[tuple[str, str], ...]]
    lookup_receipt: Callable[[str], dict | None]
    append_event: Callable[[str, str, dict], int]
    transition: Callable[[str, str], None]
    resolve_attachment: Callable[[str], "InteractiveAttachmentSource"] | None = None
    child: InteractiveChildExecution | None = None
    take_agent_mail: Callable[[str, bool], tuple[InteractiveAgentMail, ...]] | None = field(default=None, repr=False)
    watch_agent_mail: Callable[[str, Future], bool] | None = field(default=None, repr=False)
    read_plugin_material: Callable[[str], tuple[str | None, tuple[str, ...]] | PluginMaterial] | None = field(default=None, repr=False)
    read_queue: Callable[[], dict] | None = field(default=None, repr=False)
    read_rollout: Callable[[], object] | None = field(default=None, repr=False)
    publish_live_items: Callable[[str, str, dict | None], None] | None = field(default=None, repr=False)
    authority_revision: str | None = field(default=None, repr=False)
    lookup_queue_receipt: Callable[[str], dict | None] | None = field(default=None, repr=False)
    lookup_context_receipt: Callable[[str], dict | None] | None = field(default=None, repr=False)
    read_provider_protocol: Callable[[str, str, tuple[str, ...]], dict] | None = field(default=None, repr=False)
    write_provider_protocol: Callable[[str, str, str, dict], None] | None = field(default=None, repr=False)
    read_agent_context: Callable[[str, object], object | None] | None = field(default=None, repr=False)
    verify_agent_context: Callable[[str, object], bool] | None = field(default=None, repr=False)
    read_plugin_mcp: Callable[[], object | None] | None = field(default=None, repr=False)
    check_plugin_mcp: Callable[[str, dict], bool] | None = field(default=None, repr=False)
    discover_sequence_skills: Callable[[str], tuple] | None = field(default=None, repr=False)
    check_sequence_skill_offers: Callable[[str], bool] | None = field(default=None, repr=False)
    open_sequence_skill: Callable[[str], object] | None = field(default=None, repr=False)
    open_disclosed_sequence_skill: Callable[[str, str], object] | None = field(default=None, repr=False)
    tool_review_revision: Callable[[], int | None] | None = field(default=None, repr=False)
    authorize_admitted_model: Callable[[str], bool] | None = field(default=None, repr=False)
    capture_plugin_material: Callable[[str, str, object | None], PluginMaterial] | None = field(default=None, repr=False)
    current_plugin_material: Callable[[object], object] | None = field(default=None, repr=False)
    read_child_model_notes: Callable[[tuple[str, ...]], tuple[tuple[str, str], ...]] | None = field(default=None, repr=False)
    read_compaction_retain_percent: Callable[[], int] | None = field(default=None, repr=False)
    _apply_steer_policy: Callable[[InteractiveBinding, str, str, str], bool] | None = field(default=None, repr=False)
    read_continuation: Callable[[], dict | None] | None = field(default=None, repr=False)
    read_interactive_limits: Callable[[], tuple[int, int]] | None = field(default=None, repr=False)
    _capture_compaction_owner: Callable[[], bool] | None = field(default=None, repr=False)
    _queue_promotion: Callable[[InteractiveBinding, InteractiveBinding, str, str, str,
                                tuple[str, dict] | None], bool | int] | None = field(default=None, repr=False)
    authorize_tool_with_explanation: Callable[[str, dict, str], bool | InteractiveApprovalRequired | InteractiveHardDenial] | None = field(default=None, repr=False)
    _authorize_tool_for_turn: Callable[[str, dict, str | None, InteractiveReviewInputs],
                                       bool | InteractiveApprovalRequired | InteractiveHardDenial] | None = field(default=None, repr=False)
    resolve_question_reply: Callable[[QuestionReply, str], str] | None = field(default=None, repr=False)
    _publish_design_preview: Callable[[str, str, tuple[str, ...], dict | None], None] | None = field(default=None, repr=False)
    _read_design_template: Callable[[], str] | None = field(default=None, repr=False)

    @property
    def agent_key(self) -> tuple[str, str, str]:
        return self.project_id, self.conversation_id, self.agent_uid


@dataclass(frozen=True, slots=True)
class InteractiveReviewInputs:
    """Current model input provenance from the private runtime, not tool arguments."""

    turn_id: str
    turn_epoch: str
    messages: tuple[tuple[InteractiveBinding, str], ...] = field(repr=False)
    complete: bool


@dataclass(frozen=True, slots=True)
class InteractiveAttachmentSource:
    """Framework-owned input; callbacks and paths are never renderer fields.

    References are deliberately path-only. They must not be promoted to a real
    upload by the materializer. Copies use a bounded, revocation-checked reader.
    """

    attachment_id: str
    name: str
    kind: Literal["copy", "reference"]
    size_bytes: int
    media_type: str
    sha256: str | None
    path_reference: str | None = field(repr=False)
    read_bytes: Callable[[], bytes] | None = field(default=None, repr=False, compare=False)
    current_user_document: bool = False


ObjectId = Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{32}$")]
ModelRef = Annotated[str, StringConstraints(min_length=1, max_length=256)]
_REQUEST_TEXT_MAX = 24 * 1024

QUESTION_STALE = "llm.interactive.question_stale"
QUESTION_OPTION_IDS = ("a", "b", "c")
QuestionOptionId = Literal["a", "b", "c"]


class QuestionPrompt(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    prompt: str = Field(min_length=1, max_length=2000)
    options: list[Annotated[str, StringConstraints(min_length=1, max_length=160)]] = Field(min_length=1, max_length=3)

    @model_validator(mode="after")
    def valid_labels(self):
        values = [self.prompt, *self.options]
        if any(not value.strip() or any((ord(char) < 32 and char not in "\t\r\n") or char in "\x7f\ufeff" for char in value)
               for value in values):
            raise ValueError("invalid question text")
        # Reject unencodable model text before it enters history.
        for value in values:
            value.encode("utf-8")
        labels = {value.strip().casefold() for value in self.options}
        if len(labels) != len(self.options):
            raise ValueError("question options must be distinct")
        return self

    def notice(self, item_id: str) -> dict:
        return {"question_id": item_id, "prompt": self.prompt.strip(), "options": [
            {"option_id": option_id, "label": label.strip()}
            for option_id, label in zip(QUESTION_OPTION_IDS, self.options)
        ]}

    @classmethod
    def read_notice(cls, value) -> QuestionPrompt | None:
        if (type(value) is not dict or not valid_object_id(value.get("question_id"))
                or type(value.get("options")) is not list or not 1 <= len(value["options"]) <= 3
                or any(type(option) is not dict for option in value["options"])):
            return None
        try:
            parsed = cls.model_validate({"prompt": value.get("prompt"),
                                         "options": [option.get("label") for option in value["options"]]})
        except ValueError:
            return None
        return parsed if parsed.notice(value["question_id"]) == value else None


class QuestionReply(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    question_id: ObjectId
    turn_id: ObjectId
    turn_epoch: ObjectId
    option_id: QuestionOptionId | None = None


class ConversationRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    project_id: ObjectId
    conversation_id: ObjectId


class TurnRequest(ConversationRequest):
    request_id: ObjectId


class SendTurnRequest(TurnRequest):
    text: str = Field(max_length=_REQUEST_TEXT_MAX)
    model_option_ref: ModelRef | None = None
    attachment_ids: list[ObjectId] = Field(default_factory=list, max_length=4)
    question_ui: bool = False

    @model_validator(mode="after")
    def valid_content(self):
        if not self.attachment_ids or self.text:
            check_text(self.text)
        if len(self.attachment_ids) != len(set(self.attachment_ids)):
            raise ValueError("attachment IDs must be unique")
        return self


class StartTurnRequest(SendTurnRequest):
    without_plugins: bool = False
    question_reply: QuestionReply | None = None

    @model_validator(mode="after")
    def valid_content(self):
        reply = self.question_reply
        if reply is not None:
            if self.attachment_ids:
                raise ValueError("a clarification answer has no attachments")
            if reply.option_id is not None:
                if self.text:
                    raise ValueError("the selected answer is supplied by the host")
                return self
        return super().valid_content()


class InterruptTurnRequest(TurnRequest):
    expected_turn_id: ObjectId
    expected_turn_epoch: ObjectId


class SteerTurnRequest(InterruptTurnRequest):
    text: str = Field(min_length=1, max_length=_REQUEST_TEXT_MAX)


class ReadEventsRequest(ConversationRequest):
    after_sequence: int = Field(default=0, ge=0)
    limit: int = Field(default=50, ge=1, le=100)
    wait_ms: int = Field(default=0, ge=0, le=1000)
    after_live_revision: int | None = Field(default=None, ge=0)


class QueueMutation(TurnRequest):
    expected_revision: int = Field(ge=0, le=2**53 - 1)


class QueueUpdate(QueueMutation):
    entry_id: ObjectId
    text: str = Field(max_length=_REQUEST_TEXT_MAX)
    model_option_ref: ModelRef | None = None
    attachment_ids: list[ObjectId] | None = Field(default=None, max_length=4)


class QueueRemove(QueueMutation):
    entry_id: ObjectId


class QueueReorder(QueueMutation):
    entry_ids: list[ObjectId] = Field(max_length=100)


class QueueStart(QueueMutation):
    entry_id: ObjectId | None = None
    expected_turn_id: ObjectId | None = None
    expected_turn_epoch: ObjectId | None = None

    @model_validator(mode="after")
    def paired_target(self):
        target_fields = {"expected_turn_id", "expected_turn_epoch"} & self.model_fields_set
        if target_fields and (self.expected_turn_id is None or self.expected_turn_epoch is None or self.entry_id is None):
            raise ValueError("active queue start requires an exact entry and turn")
        return self


class CompactContext(TurnRequest):
    model_option_ref: ModelRef | None = None
    without_plugins: bool = False


QUEUE_RECEIPT = "llm.interactive.queue.receipt"
CONTEXT_RECEIPT = "llm.interactive.context.receipt"
INTERACTIVE_RECEIPT_OPERATIONS = frozenset({QUEUE_RECEIPT, CONTEXT_RECEIPT})


TURN_OPERATIONS = {
    "llm.interactive.turn.start": StartTurnRequest,
    "llm.interactive.turn.queue": SendTurnRequest,
    "llm.interactive.turn.steer": SteerTurnRequest,
    "llm.interactive.turn.interrupt": InterruptTurnRequest,
    "llm.interactive.queue.list": ConversationRequest,
    QUEUE_RECEIPT: TurnRequest,
    "llm.interactive.queue.update": QueueUpdate,
    "llm.interactive.queue.remove": QueueRemove,
    "llm.interactive.queue.reorder": QueueReorder,
    "llm.interactive.queue.start": QueueStart,
    "llm.interactive.context.compact": CompactContext,
    CONTEXT_RECEIPT: TurnRequest,
}
MODEL_OPTIONS = "llm.interactive.model_options"
READ_EVENTS = "llm.interactive.events.read"


def check_text(value: str) -> None:
    try:
        valid = bool(value.strip()) and "\x00" not in value and len(value.encode("utf-8")) <= _REQUEST_TEXT_MAX
    except UnicodeError:
        valid = False
    if not valid:
        raise InteractiveError("llm.interactive.input_invalid")


def valid_object_id(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[a-f0-9]{32}", value) is not None
