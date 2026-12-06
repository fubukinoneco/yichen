from __future__ import annotations

from .contracts import (
    EventType,
    HubResponseKind,
    MessagePayload,
    ResponseTextItem,
    RunDirective,
    RunDirectiveKind,
    TextContentPart,
    new_invocation_id,
)
from .outbound_event_policy import trusted_outbound_terminal_identity
from .framework_channel import is_framework_delivery_feedback
from .information_control.self_identity import is_beichen_self_identity
from .speech_delivery import is_speech_delivery_feedback
from .automation_event_policy import is_trusted_automation_system_event
from .processor import RunContext, RunProcessor
from .recovery.self_repair_policy import self_repair_event_activation
from .xingshi_notice_policy import is_trusted_xingshi_notice, is_trusted_xingshi_task_boundary
from .xingshi_migration.request import trusted_migration_request
from .prompting import (
    PromptCommandParser,
    PromptInspectionService,
    PromptManager,
)


class CommandRoutingProcessor:
    def __init__(
        self,
        *,
        delegate: RunProcessor,
        prompt_manager: PromptManager,
        prompt_inspection: PromptInspectionService,
        parser: PromptCommandParser | None = None,
    ) -> None:
        self._delegate = delegate
        self._prompt_manager = prompt_manager
        self._prompt_inspection = prompt_inspection
        self._parser = parser or PromptCommandParser()

    def process(self, context: RunContext) -> RunDirective:
        if self._is_silent_event(context):
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        command = self._command_text(context)
        request = self._parser.parse(command) if command is not None else None
        if request is None:
            return self._delegate.process(context)
        invocation_id = new_invocation_id()
        assembly = self._prompt_manager.assemble(
            root_event=context.root_event,
            trigger_event=context.trigger_event,
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
        )
        result = self._prompt_inspection.inspect_scoped(
            request,
            control_mode=assembly.snapshot.control_mode,
            current_run_id=context.run_state.run_id,
            snapshot_id=assembly.snapshot.snapshot_id,
        )
        context.publish(
            HubResponseKind.FINAL,
            [ResponseTextItem(text=result)],
            emission_key=f"prompt-command:{context.trigger_event.event_id}",
        )
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    @staticmethod
    def _command_text(context: RunContext) -> str | None:
        event = context.trigger_event
        if event.event_type != EventType.MESSAGE:
            return None
        payload = event.payload
        if not isinstance(payload, MessagePayload):
            return None
        if len(payload.content) != 1:
            return None
        part = payload.content[0]
        return part.text if isinstance(part, TextContentPart) else None

    @staticmethod
    def _is_silent_event(context: RunContext) -> bool:
        event = context.trigger_event
        information = context.model_visible_information
        if information is not None and is_beichen_self_identity(information.identity):
            return True
        if is_trusted_xingshi_task_boundary(event):
            return True
        reply_policy = str(event.source.metadata.get("reply_policy", ""))
        if event.event_type == EventType.SYSTEM_EVENT:
            return (
                trusted_outbound_terminal_identity(event) is None
                and not is_framework_delivery_feedback(event)
                and not is_speech_delivery_feedback(event)
                and not is_trusted_automation_system_event(event)
                and self_repair_event_activation(event) is None
                and not is_trusted_xingshi_notice(event)
                and trusted_migration_request(event) is None
            )
        return reply_policy in {
            "no_reply",
            "silent_task",
        }
