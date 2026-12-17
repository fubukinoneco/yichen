from __future__ import annotations

import base64
import hashlib
import hmac
import io
import json
import secrets
import threading
from pathlib import Path
from typing import Any, Callable

from PIL import Image, ImageOps

from .connectors.framework import (
    FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID, FrameworkConnector,
    FrameworkMessage, FrameworkNativeServerMessage, FrameworkNativeServerMessageV2, FrameworkPersonalSessionMessage,
    FrameworkPdiMessage, FrameworkPdiMessageV2, FrameworkSettingsStore, _NativeServerAdmission, _NativePdiAdmission,
    framework_mentions_display_name,
)
from .contracts import (
    ActorKind, ActorReference, EventType, HubResponse, HubResponseKind, InboundEvent,
    ResponseDeliveryStatus, ResponseTextItem, ResponseErrorItem,
    ResponseInputRequestItem, ResponseConfirmationRequestItem,
    ResponseStatusItem, ResponseAttachmentItem,
    HubRunStatus, InteractionKind, InteractionDecision, InteractionResponsePayload,
    SessionContext, SessionScope, SourceContext, SystemEventPayload, TextContentPart,
    OutboundIntentStatus, OutboundSegmentReceipt, OutboundSegmentStatus,
    utc_now,
)
from .conversation_history import ConversationHistoryStore, HISTORY_PAGE_SIZE
from .contracts.common import response_id_for_emission
from .contracts.runtime import SubmissionResult
from .errors import HUB_XINGSHI_TRACE_WRITE_FAILED
from .framework_sessions import FrameworkSessions, OPERATIONS as FRAMEWORK_SESSION_OPERATIONS
from .outbound import stable_outbound_route
from .framework_pdi import (
    PDI_ROUTE, PDI_ROUTE_KEY, PDI_PREPARATION_KEY, PDI_DELIVERY_ADAPTER, digest, route_for,
    publication_for, validate_receipt, session_for, matches_route,
    PDI_RECEIVER_KEY, native_receiver, receiver_scope_key, admission_ack_for,
    storage_route,
    PDI_ROUTE_V2, inbound_for,
)
from .conversation_expression import FRAMEWORK_EXPRESSION_BOUND
from .run_repository import AdmissionAckKey, AdmissionAckConfirmation
from .state_store.outbound import OutboundClaimAdmissionBusy
from .framework_content import contains_interaction_question, content_bundle, has_media, history_content, history_fields, interaction_question_text, legacy_body


FRAMEWORK_OPERATIONS = FRAMEWORK_SESSION_OPERATIONS | frozenset({
    "framework.profile.read", "framework.settings.read", "framework.settings.update",
    "framework.message.submit", "framework.responses.claim", "framework.responses.settle",
    "framework.server.message.submit",
    "framework.guest_media.message.submit",
    "framework.history.messages", "framework.content_history", "framework.content_media_snapshot",
    "framework.runs.observe", "framework.interaction.respond", "framework.run.cancel",
    "framework.media_retention.read",
    "framework.data_chart.maintain",
    "framework.live_poll", "framework.live_barrier",
    "framework.pdi.message.submit", "framework.pdi.responses.claim", "framework.pdi.responses.settle",
    "framework.pdi.acks.pending", "framework.pdi.acks.confirmed",
    "framework.pdi.activation.prepare", "framework.pdi.activation.inventory",
    "framework.pdi.activation.resume_v2",
    "framework.pdi.activation.restore_v3",
    "framework.pdi.activation.preflight",
    "framework.pdi.activation.resume_evidence",
    "framework.pdi.accepted.read", "framework.pdi.run.rebind",
    "framework.pdi.workbench.owner.read",
    "framework.pdi.workbench.run.rebind", "framework.pdi.workbench.accepted.read",
})

_RESPONSE_CLAIM_ADMISSION_SECONDS = 0.25
FRAMEWORK_FEEDBACK_EVENT = "framework.delivery_failed"
_NATIVE_GUEST_MEDIA = "native_guest_media_v1"
_GUEST_MEDIA_ARGUMENT_BYTES = 64 * 1024
_GUEST_PUBLICATION_PARTS_V1 = "guest_publication_parts_v1"
_QUESTION_TEXT_PREPARATION_KEY = "framework_question_text_v1"


def legacy_framework_status_is_display_only(response: HubResponse) -> bool:
    """Legacy framework renders status in the Run view, not its message body."""
    return response.reply_target.adapter == FRAMEWORK_ADAPTER and matches_route(response, "legacy")


def is_legacy_framework_status_only(response: HubResponse) -> bool:
    return legacy_framework_status_is_display_only(response) and all(
        isinstance(item, ResponseStatusItem) for item in response.items
    )


def is_framework_delivery_feedback(event: InboundEvent) -> bool:
    return (
        event.event_type == EventType.SYSTEM_EVENT
        and isinstance(event.payload, SystemEventPayload)
        and event.payload.event_name == FRAMEWORK_FEEDBACK_EVENT
        and event.source.adapter == "beichen_internal"
        and event.source.module_id == FRAMEWORK_CONNECTOR_ID
        and event.actor.kind == ActorKind.SERVICE
        and event.actor.external_id == FRAMEWORK_CONNECTOR_ID
        and event.session.scope == SessionScope.INTERNAL
        and event.reply_target is None
        and event.metadata.get("trusted_internal_event") is True
        and event.payload.data.get("status") in {"dead_letter", "publication_uncertain"}
        and event.deduplication_key == f"framework-feedback:{event.payload.data.get('response_id')}"
    )


class FrameworkChannelService:
    """Host-authenticated framework ingress and an existing-outbox consumer."""

    def __init__(self, application: Any, *, data_root: Path,
                 submit_connector_event: Callable | None,
                 verify_pdi_scope: Callable[[str], dict] | None = None) -> None:
        self.application = application
        self.connector = FrameworkConnector()
        self.settings = FrameworkSettingsStore(
            data_root / "runtime_state" / "beichen_hub" / "framework_settings.json"
        )
        self._submit = submit_connector_event
        self._verify_pdi_scope = verify_pdi_scope
        self._rebind_pdi_run = None
        self._rebind_pdi_feedback = None
        self._data_root = data_root
        self._history: ConversationHistoryStore | None = None
        self._sessions: FrameworkSessions | None = None
        self._profile_lock = threading.RLock()
        self._profile: dict | None = None
        self._profile_source: tuple | None = None
        self._mutation_lock = threading.RLock()
        self._handle_key = secrets.token_bytes(32)

    def bind_native_pdi_scope_verifier(self, verifier: Callable[[str], dict]) -> None:
        if self._verify_pdi_scope is not None or not callable(verifier):
            raise ValueError("framework.pdi_scope_verifier_invalid")
        self._verify_pdi_scope = verifier

    def bind_native_pdi_run_rebinder(self, rebinder:Callable) -> None:
        if self._rebind_pdi_run is not None or not callable(rebinder):
            raise ValueError("framework.pdi_rebinder_invalid")
        self._rebind_pdi_run=rebinder

    def bind_native_pdi_feedback_rebinder(self,rebinder:Callable) -> None:
        if self._rebind_pdi_feedback is not None or not callable(rebinder):
            raise ValueError("framework.pdi_rebinder_invalid")
        self._rebind_pdi_feedback=rebinder

    @property
    def history(self) -> ConversationHistoryStore:
        with self._profile_lock:
            if self._history is None:
                self._history = ConversationHistoryStore(
                    self._data_root, filename="framework_conversation_history.sqlite3"
                )
            return self._history

    @property
    def sessions(self) -> FrameworkSessions:
        with self._profile_lock:
            if self._sessions is None:
                self._sessions = FrameworkSessions(self.history)
            return self._sessions

    def profile(self, known_revision: str | None = None) -> dict:
        if known_revision is not None and not isinstance(known_revision, str):
            raise ValueError("framework.profile_revision_invalid")
        persona, revision = self.application.persona_store.snapshot_with_static_revision()
        appearance = (persona.appearance.model_dump() if persona.appearance is not None
                      else self.application.hub_settings.load_legacy_appearance())
        source = (appearance["ai_name"], appearance.get("avatar_data_url"), revision)
        with self._profile_lock:
            if source != self._profile_source:
                # Optional artwork from older profiles must not block registration.
                try:
                    avatar = _compressed_avatar(source[1])
                except (ValueError, OSError, SyntaxError, Image.DecompressionBombError):
                    avatar = None
                self._profile = {
                    "display_name": source[0], "avatar_data_url": avatar,
                    "revision": revision,
                }
                self._profile_source = source
            # Legacy settings are not covered by the governed persona revision.
            if persona.appearance is not None and known_revision == revision:
                return {"not_modified": True}
            return dict(self._profile)

    def handle(self, operation: str, payload: dict) -> dict:
        if operation in FRAMEWORK_SESSION_OPERATIONS:
            with self._mutation_lock:
                return self.sessions.handle(operation, payload)
        if operation == "framework.media_retention.read":
            from .framework_media_retention import read_media_retention
            return read_media_retention(self, payload)
        if operation == "framework.data_chart.maintain":
            from .framework_media_retention import maintain_chart_sources
            return maintain_chart_sources(self, payload)
        if operation == "framework.live_barrier":
            _keys(payload, set())
            return {"sequence": self.application.runtime.live_conversation.barrier()}
        if operation == "framework.live_poll":
            _keys(payload, {"workspace_id", "account_id", "conversation_id", "epoch"},
                  required={"workspace_id", "account_id", "conversation_id", "epoch"})
            workspace = _hex(payload["workspace_id"], 32)
            account = _hex(payload["account_id"], 64)
            conversation = _hex(payload["conversation_id"], 32)
            self.sessions.require(workspace, account, conversation)
            epoch = payload["epoch"]
            if not isinstance(epoch, str) or not 1 <= len(epoch) <= 128 or not epoch.isascii() or any(c.isspace() for c in epoch):
                raise ValueError("framework.live_epoch_invalid")
            return self.application.runtime.live_conversation.poll("personal_framework", workspace, conversation, epoch)
        if operation == "framework.profile.read":
            _keys(payload, {"known_revision"})
            return self.profile(payload.get("known_revision"))
        if operation == "framework.settings.read":
            _keys(payload, set())
            return self.settings.load().model_dump()
        if operation == "framework.settings.update":
            return self.settings.update(payload)
        if operation == "framework.message.submit":
            if "native_content" in payload:
                _keys(payload, {"message", "native_content"}, required={"message", "native_content"})
                message = FrameworkMessage.model_validate(payload["message"])
                if message.transport != "server":
                    raise ValueError("framework.native_content_invalid")
                return self.submit(message, native_content=payload["native_content"])
            if payload.get("transport") == "personal":
                if not _managed_personal_selector(_hex(payload.get("account_id"), 64), payload.get("conversation_id")):
                    raise ValueError("framework.session_closed")
                return self.submit(FrameworkPersonalSessionMessage.model_validate(payload))
            return self.submit(FrameworkMessage.model_validate(payload))
        if operation == "framework.guest_media.message.submit":
            _keys(payload, {"message", "native_content"}, required={"message"})
            message = FrameworkMessage.model_validate(payload["message"])
            if message.transport != "server":
                raise ValueError("framework.guest_media_scope_invalid")
            return self.submit(message, native_content=payload.get("native_content"), native_guest_media=True)
        if operation == "framework.server.message.submit":
            if "message" in payload or "native_proof_ref" in payload:
                _keys(payload, {"message", "native_proof_ref", "native_content"}, required={"message", "native_proof_ref"})
                proof_ref = _hex(payload["native_proof_ref"], 32)
                message = FrameworkNativeServerMessageV2.model_validate(payload["message"])
                return self.submit(message, native_server_admission=_NativeServerAdmission(proof_ref, message),
                                   native_content=payload.get("native_content"))
            if (not isinstance(payload.get("origin"), dict)
                    or type(payload["origin"].get("version")) is not int
                    or payload["origin"]["version"] != 1):
                raise ValueError("framework.native_creator_version_invalid")
            return self.submit(FrameworkNativeServerMessage.model_validate(payload))
        if operation == "framework.pdi.message.submit":
            _keys(payload, {"message", "native_proof_ref", "native_content"}, required={"message", "native_proof_ref"})
            model = FrameworkPdiMessageV2 if payload["message"].get("route_version")==PDI_ROUTE_V2 else FrameworkPdiMessage
            message = model.model_validate(payload["message"])
            return self.submit_pdi(message, native_pdi_admission=_NativePdiAdmission(
                _hex(payload["native_proof_ref"], 32), message), native_content=payload.get("native_content"))
        if operation=="framework.pdi.run.rebind":
            _keys(payload,{"message","native_proof_ref","run_id","native_content"},required={"message","native_proof_ref","run_id"})
            model=FrameworkPdiMessageV2 if payload["message"].get("route_version")==PDI_ROUTE_V2 else FrameworkPdiMessage
            message=model.model_validate(payload["message"])
            record=self.application.runtime.get_run_record(payload["run_id"])
            key=admission_ack_for(record.root_event)
            if key is None or record.root_event.metadata.get(PDI_ROUTE_KEY)!=route_for(message) or self._rebind_pdi_run is None:
                raise ValueError("framework.pdi_reproof_invalid")
            record=self.application.runtime.inspect_admitted_record(scope_key=key.scope_key,run_id=record.state.run_id)
            self._rebind_pdi_run(record,_NativePdiAdmission(_hex(payload["native_proof_ref"],32),message))
            return {"rebound":True,"run_id":str(record.state.run_id)}
        if operation.startswith("framework.pdi.workbench."):
            return self.pdi_workbench(operation,payload)
        if operation in {"framework.pdi.acks.pending", "framework.pdi.acks.confirmed",
                         "framework.pdi.activation.prepare", "framework.pdi.activation.inventory", "framework.pdi.activation.resume_v2",
                         "framework.pdi.activation.restore_v3"}:
            return self.pdi_recovery(operation, payload)
        if operation in {"framework.pdi.activation.preflight","framework.pdi.activation.resume_evidence"}:
            return self.pdi_recovery(operation,payload)
        if operation=="framework.pdi.accepted.read":
            return self.pdi_recovery(operation,payload)
        if operation == "framework.pdi.responses.claim":
            if payload.get("route_version")==PDI_ROUTE_V2:
                return self.claim_pdi_v2(payload)
            _keys(payload, {"workspace_id", "host_device_id", "limit"},
                  required={"workspace_id", "host_device_id"})
            return self.claim_pdi(**payload)
        if operation == "framework.pdi.responses.settle":
            if payload.get("route_version")==PDI_ROUTE_V2:
                return self.settle_pdi_v2(payload)
            _keys(payload, {"workspace_id", "host_device_id", "response_id", "lease_token", "status", "receipt"},
                  required={"workspace_id", "host_device_id", "response_id", "lease_token", "status"})
            return self.settle_pdi(**payload)
        if operation == "framework.responses.claim":
            _keys(payload, {"workspace_id", "limit", _GUEST_PUBLICATION_PARTS_V1})
            if _GUEST_PUBLICATION_PARTS_V1 in payload and type(payload[_GUEST_PUBLICATION_PARTS_V1]) is not bool:
                raise ValueError("framework.guest_publication_parts_invalid")
            return self.claim(
                _hex(payload.get("workspace_id"), 32), payload.get("limit", 32),
                guest_publication_parts_v1=payload.get(_GUEST_PUBLICATION_PARTS_V1),
                admission_timeout_seconds=_RESPONSE_CLAIM_ADMISSION_SECONDS,
            )
        if operation == "framework.responses.settle":
            _keys(payload, {"response_id", "lease_token", "status", "error_code", "segments"},
                  required={"response_id", "lease_token", "status"})
            return self.settle(**payload)
        if operation in {"framework.history.messages", "framework.content_history"}:
            _keys(payload, {"workspace_id", "account_id", "conversation_id", "cursor", "run_cursor", "run_request_ids"},
                  required={"workspace_id", "account_id", "conversation_id"})
            return self.messages(**payload, content_v1=operation == "framework.content_history")
        if operation == "framework.content_media_snapshot":
            _keys(payload, {"workspace_id", "account_id", "conversation_id", "message_id", "media_id"},
                  required={"workspace_id", "account_id", "conversation_id", "message_id", "media_id"})
            _hex(payload["workspace_id"], 32)
            _hex(payload["account_id"], 64)
            _hex(payload["media_id"], 32)
            if (not isinstance(payload["message_id"], str)
                    or not 1 <= len(payload["message_id"]) <= 128):
                raise ValueError("framework.history_scope_invalid")
            if _managed_personal_selector(payload["account_id"], payload["conversation_id"]):
                self.sessions.require(payload["workspace_id"], payload["account_id"], payload["conversation_id"])
            result = self.history.framework_media_reference(
                workspace_id=payload["workspace_id"], actor_id=payload["account_id"],
                session_id=payload["conversation_id"], message_id=payload["message_id"],
                media_id=payload["media_id"],
            )
            if result is None:
                raise ValueError("framework.media_not_found")
            return result
        if operation == "framework.runs.observe":
            _keys(payload, {"workspace_id", "account_id", "conversation_id", "transport", "message_ids", "include_runs", "request_ids", "run_cursor", "reserve_bytes"},
                  required={"workspace_id", "account_id", "conversation_id", "transport"})
            return self.observe(**payload)
        if operation in {"framework.interaction.respond", "framework.run.cancel"}:
            return self.mutate(operation, payload)
        raise ValueError("framework.operation_unknown")

    def pdi_workbench(self,operation,payload):
        runtime=self.application.runtime
        if operation=="framework.pdi.workbench.accepted.read":
            _keys(payload,{"native_scope_ref","route_version","cursor","limit"},required={"native_scope_ref","route_version"})
            if self._verify_pdi_scope is None:raise ValueError("framework.pdi_native_authority_required")
            receiver=native_receiver(self._verify_pdi_scope(_hex(payload["native_scope_ref"],32)))
            scope=receiver_scope_key(receiver,payload["route_version"])
            records,cursor=runtime.list_workbench_feedback_for_reproof(scope_key=scope,limit=payload.get("limit",40),cursor=payload.get("cursor"))
            return {"scope_key":scope,"records":[{"task_id":task.task_id,"owner_run_id":task.owner_run_id,
                "run_id":str(record.state.run_id),"route":owner.root_event.metadata[PDI_ROUTE_KEY],
                "owner_event":owner.root_event.model_dump(mode="json")} for task,owner,record in records],"next_cursor":cursor}
        reading=operation=="framework.pdi.workbench.owner.read"
        allowed={"task_id","owner_run_id"}
        if not reading:allowed|={"message","native_proof_ref"}
        if operation.endswith("run.rebind"):allowed|={"run_id"}
        _keys(payload,allowed,required=allowed)
        for field in ("task_id","owner_run_id"):
            if not isinstance(payload[field],str) or not 1<=len(payload[field])<=128:
                raise ValueError("framework.pdi_workbench_owner_invalid")
        task,owner,feedback=runtime.inspect_workbench_feedback_owner(payload["task_id"],payload["owner_run_id"])
        key=owner.admission_ack_key
        if reading:
            if key is None:return {"is_pdi":False}
            return {"is_pdi":True,"owner_event":owner.root_event.model_dump(mode="json"),
                "route":owner.root_event.metadata[PDI_ROUTE_KEY],"feedback_run_id":None if feedback is None else str(feedback.state.run_id)}
        if key is None or self._verify_pdi_scope is None:raise ValueError("framework.pdi_workbench_owner_invalid")
        receiver=native_receiver(self._verify_pdi_scope(_hex(payload["native_proof_ref"],32)))
        model=FrameworkPdiMessageV2 if payload["message"].get("route_version")==PDI_ROUTE_V2 else FrameworkPdiMessage
        message=model.model_validate(payload["message"])
        if (owner.root_event.source.metadata.get(PDI_RECEIVER_KEY)!=receiver
                or key.scope_key!=receiver_scope_key(receiver,message.route_version)
                or owner.root_event.metadata.get(PDI_ROUTE_KEY)!=route_for(message)):
            raise ValueError("framework.pdi_workbench_owner_invalid")
        if operation!="framework.pdi.workbench.run.rebind" or feedback is None or self._rebind_pdi_feedback is None or payload["run_id"]!=feedback.state.run_id:
            raise ValueError("framework.pdi_workbench_reproof_invalid")
        from .connectors.framework import _NativePdiWorkbenchFeedbackAdmission
        self._rebind_pdi_feedback(feedback,_NativePdiWorkbenchFeedbackAdmission(payload["native_proof_ref"],task.task_id,task.owner_run_id,owner.root_event))
        return {"rebound":True,"run_id":str(feedback.state.run_id)}

    def submit(self, message: FrameworkMessage, *, native_server_admission: _NativeServerAdmission | None = None,
               native_content: dict | None = None, native_guest_media: bool = False) -> dict:
        if isinstance(message, FrameworkPersonalSessionMessage):
            if native_server_admission is not None or native_content is not None or native_guest_media:
                raise ValueError("framework.session_invalid")
            # Both session close and the actual durable runtime admission are
            # serialized here, not merely a preflight before submission.
            with self._mutation_lock:
                return self._submit_message(message, managed=True)
        return self._submit_message(message, native_server_admission=native_server_admission,
                                    native_content=native_content, native_guest_media=native_guest_media)

    def _submit_message(self, message: FrameworkMessage, *, native_server_admission: _NativeServerAdmission | None = None,
                        native_content: dict | None = None, native_guest_media: bool = False,
                        managed: bool = False) -> dict:
        if self._submit is None:
            raise ValueError("framework.host_authority_unavailable")
        if isinstance(message, FrameworkNativeServerMessageV2) != (native_server_admission is not None):
            raise ValueError("framework.native_creator_authority_required")
        information = self.connector.information(
            message, display_name=self.profile()["display_name"], settings=self.settings.load(),
        )
        event = self.connector.bridge.to_inbound_event(information)
        if native_guest_media:
            if type(message) is not FrameworkMessage or message.transport != "server":
                raise ValueError("framework.guest_media_scope_invalid")
            # Only the protected native operation sets this before admission.
            # User text/metadata cannot opt an old or PDI Run into a new route.
            if event.reply_target is not None:
                event = event.model_copy(update={"reply_target": event.reply_target.model_copy(update={
                    "metadata": {**event.reply_target.metadata, _NATIVE_GUEST_MEDIA: 1}})})
        if native_content is not None:
            from .framework_content import attach_native_content
            event = attach_native_content(event, native_content, allowed_root=self._data_root)
        if managed:
            scope = (message.workspace_id, message.account_id, message.conversation_id)
            binding = self.sessions.require(*scope)
            prefix = f"{message.workspace_id}:{message.account_id}:"
            if not message.message_id.startswith(prefix):
                raise ValueError("framework.session_invalid")
            _hex(message.message_id.removeprefix(prefix), 32)
            fingerprint = digest([*scope, message.message_id, message.text])
            committed = self.application.runtime_state.run_repository.find_by_deduplication_key(event.deduplication_key)
            if committed is not None:
                if committed.root_event.metadata.get("framework_session_admission_v1") != fingerprint:
                    raise ValueError("framework.session_mutation_conflict")
                if committed.state.cancellation_reason == f"{HUB_XINGSHI_TRACE_WRITE_FAILED}: submission was not fully scheduled":
                    raise ValueError("framework.session_admission_failed")
                # The original run is already durable. Project it again to
                # repair an interrupted history write, but do not submit twice.
                self._remember_run(committed)
                self._record_personal_input(message, committed.root_event, publish=False)
                return SubmissionResult(event_id=committed.root_event.event_id, run_id=committed.state.run_id,
                                        accepted=True, duplicate=True, current_status=committed.state.status).model_dump(mode="json")
            if binding["state"] != "open":
                raise ValueError("framework.session_closed")
            event = event.model_copy(update={"metadata": {**event.metadata, "framework_session_admission_v1": fingerprint}})
        if event.reply_target is not None:
            event = event.model_copy(update={"metadata": {**event.metadata, FRAMEWORK_EXPRESSION_BOUND: True}})
        submission = (self._submit(event, native_server_admission=native_server_admission)
                      if native_server_admission is not None else self._submit(event))
        if submission.accepted:
            accepted_record = self.application.runtime.get_run_record(submission.run_id)
            self._remember_run(accepted_record)
            group = message.conversation_kind == "group"
            self.history.remember_framework_target(
                workspace_id=message.workspace_id, transport=message.transport,
                conversation_kind=message.conversation_kind, conversation_id=message.conversation_id,
                account_id=None if group else message.account_id,
                display_label=(f"易辰群聊 {message.conversation_id[:8]}" if group else message.account_name),
                observed_at_unix_ms=message.timestamp_ms,
            )
        if message.transport == "personal" and submission.accepted:
            self._record_personal_input(message, accepted_record.root_event, publish=not submission.duplicate)
        return submission.model_dump(mode="json")

    def _record_personal_input(self, message, accepted_event, *, publish):
        self.history.record_message(
            workspace_id=message.workspace_id, actor_id=message.account_id,
            session_id=message.conversation_id, message_id=f"user-{accepted_event.event_id}",
            request_id=str(accepted_event.event_id), role="user",
            text=accepted_event.payload.content[0].text,
            attachments=[], created_at_unix_ms=int(accepted_event.occurred_at.timestamp() * 1000),
        )
        if publish:
            self.application.runtime.live_conversation.publish(
                "personal_framework", message.workspace_id, message.conversation_id,
                f"user-{accepted_event.event_id}", accepted_event.payload.content[0].text, "user",
                author_id=message.account_id)

    def submit_pdi(self, message: FrameworkPdiMessage | FrameworkPdiMessageV2, *, native_pdi_admission: _NativePdiAdmission | None = None,
                   native_content: dict | None = None) -> dict:
        if self._submit is None:
            raise ValueError("framework.host_authority_unavailable")
        # The original settings owner serializes receive consent with admission.
        # No model execution or output publication runs inside this section.
        host=((message.host_source_ref.source_workspace_id,message.host_source_ref.device_id)
              if isinstance(message,FrameworkPdiMessageV2) else (message.workspace_id,message.host_device_id))
        with self.settings.native_receive_admission(host=host,route_version=message.route_version) as settings:
            if not isinstance(native_pdi_admission, _NativePdiAdmission) or native_pdi_admission.message != message:
                raise ValueError("framework.pdi_native_authority_required")
            route = route_for(message)
            event=inbound_for(self.connector,message,display_name=self.profile()["display_name"],settings=settings)
            if native_content is not None:
                from .framework_content import attach_native_content
                event = attach_native_content(event, native_content, allowed_root=self._data_root)
            submission = self._submit(event, native_pdi_admission=native_pdi_admission)
            if not submission.accepted:
                return {"accepted": False, "accepted_event_ids": []}
            # The original durable Run is the admission receipt. Checking its
            # frozen route also rejects a changed payload under the same event ID.
            accepted = self.application.runtime.get_run_record(submission.run_id).root_event
            if accepted.metadata.get(PDI_ROUTE_KEY) != route:
                raise ValueError("framework.pdi_event_conflict")
            key = admission_ack_for(accepted)
            if key is None:
                raise ValueError("framework.pdi_admission_unknown")
            # The native host pins received media to this durable Run, including on replay.
            return {"accepted": True, "accepted_event_ids": [message.event_id],
                    "run_id": str(submission.run_id), "duplicate": submission.duplicate}

    def pdi_recovery(self, operation: str, payload: dict) -> dict:
        allowed = ({"resume_ref"} if operation.endswith(".resume_v2") else
                   {"limit", "cursor"} if operation.endswith(".pending") or operation.endswith("accepted.read") else
                   {"confirmations"} if operation.endswith(".confirmed") else set())
        _keys(payload, allowed | {"native_scope_ref","route_version"}, required={"native_scope_ref"})
        if self._verify_pdi_scope is None:
            raise ValueError("framework.pdi_native_authority_required")
        receiver = native_receiver(self._verify_pdi_scope(_hex(payload["native_scope_ref"], 32)))
        version=payload.get("route_version",PDI_ROUTE)
        if operation.startswith("framework.pdi.activation.") and version!=PDI_ROUTE:
            raise ValueError("framework.pdi_version_invalid")
        scope_key = receiver_scope_key(receiver,version)
        host = (receiver["host_workspace_id"], receiver["host_device_id"])
        runtime = self.application.runtime
        if operation.endswith(".resume_v2"):
            self.settings.resume_pdi_v2(host,_hex(payload.get("resume_ref"),32))
            return {"admission_blocked":False,"scope_key":scope_key}
        if operation.endswith(".prepare"):
            self.settings.freeze_pdi_admission(host)
            return {"admission_blocked": True, "scope_key": scope_key}
        classified = runtime.classify_legacy_admission_acknowledgements(limit=128)
        if classified.remaining:
            raise ValueError("admission_ack.legacy_unclassified")
        relay_scope=receiver_scope_key(receiver,PDI_ROUTE_V2)

        def owner_selection(record):
            family={key:value for key,value in receiver.items() if key!="data_binding"}
            frozen=native_receiver(record.root_event.source.metadata.get(PDI_RECEIVER_KEY))
            if {key:value for key,value in frozen.items() if key!="data_binding"}!=family: return False
            if frozen!=receiver: raise ValueError("framework.pdi_receiver_data_mismatch")
            return True

        def output_is_settled(record,output):
            route,publication=publication_for(self.connector,output.response,record.root_event)
            return ((output.adapter,output.instance_id)==storage_route(output.response)
                and output.prepared_delivery=={PDI_ROUTE_KEY:route,PDI_PREPARATION_KEY:publication})

        def audit(*,settlement=False):
            return runtime.audit_admission_inventory(record_selector=owner_selection,
                settlement_scope_keys=frozenset({scope_key}) if settlement else frozenset(),
                output_is_settled=output_is_settled,
                candidate_event_prefixes=(FRAMEWORK_CONNECTOR_ID+":pdi-desktop:",FRAMEWORK_CONNECTOR_ID+":pdi-desktop-v2:"),
                candidate_output_adapters=(PDI_DELIVERY_ADAPTER,),quiescent=settlement)

        if operation.endswith(".resume_evidence"):
            self.settings.freeze_pdi_resume(host,payload["native_scope_ref"])
            snapshot=audit()
            if relay_scope in snapshot.admitted_scope_keys:
                raise ValueError("framework.pdi_v3_already_admitted")
            return {"scope_key":scope_key,"admission_blocked":True,"no_accepted_v3":True}
        restoring=operation.endswith(".restore_v3")
        if restoring:
            snapshot=audit()
            if relay_scope not in snapshot.admitted_scope_keys:
                return {"has_accepted_v3":False,"scope_key":scope_key}
            self.settings.freeze_pdi_admission(host)
        if operation.endswith(".pending") or operation.endswith("accepted.read"):
            reader=(runtime.list_admitted_for_reproof if operation.endswith("accepted.read") else runtime.list_pending_admission_acknowledgements)
            page = reader(scope_key=scope_key,
                limit=payload.get("limit", 40), cursor=payload.get("cursor"))
            return {"scope_key": scope_key, "admission_blocked": self.settings.pdi_admission_frozen(host),
                    "records": [{"run_id": str(item.state.run_id), "key": {
                        "scope_key": item.admission_ack_key.scope_key, "event_id": item.admission_ack_key.event_id,
                        "evidence_sha256": item.admission_ack_key.evidence_sha256},
                        "route": item.root_event.metadata[PDI_ROUTE_KEY]} for item in page.records],
                    "next_cursor": page.next_cursor}
        if operation.endswith(".confirmed"):
            values = payload.get("confirmations")
            if not isinstance(values, list) or not 1 <= len(values) <= 40:
                raise ValueError("framework.pdi_ack_subset_invalid")
            confirmations = []
            for value in values:
                _keys(value, {"run_id", "key"}, required={"run_id", "key"})
                _keys(value["key"], {"scope_key", "event_id", "evidence_sha256"},
                      required={"scope_key", "event_id", "evidence_sha256"})
                confirmations.append(AdmissionAckConfirmation(value["run_id"], AdmissionAckKey(**value["key"])))
            confirmed = runtime.confirm_admission_acknowledgements(scope_key=scope_key, confirmations=tuple(confirmations))
            return {"confirmed_run_ids": list(confirmed)}
        preflight=operation.endswith(".preflight")
        if not preflight and not self.settings.pdi_admission_frozen(host):
            raise ValueError("framework.pdi_activation_not_frozen")
        def unsettled():
            if preflight:
                return {"scope_key":scope_key,"legacy_clear":False,"admission_blocked":self.settings.pdi_admission_frozen(host),
                    "reason":"legacy_settlement_required"}
            raise ValueError("framework.pdi_legacy_settlement_required")
        try:
            snapshot=audit(settlement=True)
        except ValueError as error:
            if preflight and str(error)=="admission inventory producer is active": return unsettled()
            raise
        if restoring and relay_scope not in snapshot.admitted_scope_keys:
            raise ValueError("framework.pdi_restore_evidence_changed")
        if snapshot.unsettled_run_ids: return unsettled()
        return {"scope_key": scope_key, "admission_blocked": self.settings.pdi_admission_frozen(host), "legacy_clear": True,
                "accepted_run_count":snapshot.accepted_run_count,**({"has_accepted_v3":True} if restoring else {})}

    def _pdi_v2_scope(self,payload:dict) -> tuple[dict,dict,dict,str]:
        if self._verify_pdi_scope is None:
            raise ValueError("framework.pdi_native_authority_required")
        receiver=native_receiver(self._verify_pdi_scope(_hex(payload.get("native_scope_ref"),32)))
        host={"person_id":receiver["person_id"],"device_id":receiver["host_device_id"],
              "source_workspace_id":receiver["host_workspace_id"]}
        target={"person_id":receiver["person_id"],"device_id":receiver["device_id"],
                "source_workspace_id":receiver["source_workspace_id"],"software_id":"beichen"}
        return receiver,host,target,"framework:pdi.desktop.v2:"+digest([host,target])

    def claim_pdi_v2(self,payload:dict) -> dict:
        _keys(payload,{"native_scope_ref","route_version","limit"},required={"native_scope_ref","route_version"})
        receiver,host,target,consumer=self._pdi_v2_scope(payload)
        limit=payload.get("limit",4)
        if type(limit) is not int or not 1<=limit<=4: raise ValueError("framework.claim_limit_invalid")
        runtime=self.application.runtime
        deliveries=[]; used=0
        for delivery in runtime.claim_responses(adapter=FRAMEWORK_ADAPTER,instance_id=host["source_workspace_id"],
                consumer_id=consumer,limit=limit,lease_seconds=30,framework_route=PDI_ROUTE_V2,
                framework_host_source_ref=host,framework_target_source_ref=target):
            response=delivery.response
            kwargs={"consumer_id":delivery.consumer_id,"lease_id":delivery.lease_id}
            try:
                if delivery.prepared_delivery is None:
                    self._check_meme_channel(response)
                record=runtime.get_run_record(response.run_id)
                route,publication=publication_for(self.connector,response,record.root_event)
                if (route["host_source_ref"]!=host or route["delivery"]["target_source_ref"]!=target
                        or record.root_event.source.metadata.get(PDI_RECEIVER_KEY)!=receiver):
                    raise ValueError("framework.pdi_delivery_scope_invalid")
                preparation={PDI_ROUTE_KEY:route,PDI_PREPARATION_KEY:publication}
                if delivery.prepared_delivery is not None and delivery.prepared_delivery!=preparation:
                    raise ValueError("framework.pdi_publication_conflict")
                value={"response_id":str(response.response_id),"lease_token":delivery.lease_id,"route":route,"publication":publication}
                if has_media(response):
                    _, value["media_sources"] = content_bundle(response, publication["publication_id"])
                size=len(json.dumps(value,ensure_ascii=False).encode())
                if used+size>172*1024:
                    runtime.nack_response(response.response_id,**kwargs,retryable=True); continue
                runtime.save_response_preparation(response.response_id,**kwargs,prepared_delivery=preparation)
                self.application.response_delivery.mark_publication_started(response.response_id,**kwargs)
                deliveries.append(value); used+=size
            except (ValueError,TypeError) as error:
                runtime.nack_response(response.response_id,**kwargs,retryable=False,
                    error_code="beichen.memes.channel_disabled" if str(error)=="beichen.memes.channel_disabled"
                    else "framework.pdi_projection_rejected")
        return {"deliveries":deliveries}

    def settle_pdi_v2(self,payload:dict) -> dict:
        _keys(payload,{"native_scope_ref","route_version","response_id","lease_token","status","receipt"},
              required={"native_scope_ref","route_version","response_id","lease_token","status"})
        receiver,host,target,consumer=self._pdi_v2_scope(payload)
        response_id,lease_token,status=(payload.get(key) for key in ("response_id","lease_token","status"))
        if (not isinstance(response_id,str) or not 1<=len(response_id)<=256 or not isinstance(lease_token,str)
                or not 1<=len(lease_token)<=128 or status not in {"delivered","failed","publication_uncertain"}):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        runtime=self.application.runtime; inspected=runtime.inspect_response(response_id); response=inspected.response
        if response is None: raise ValueError("framework.pdi_delivery_scope_invalid")
        record=runtime.get_run_record(response.run_id)
        route,publication=publication_for(self.connector,response,record.root_event)
        if (route.get("route_version")!=PDI_ROUTE_V2 or route["host_source_ref"]!=host
                or route["delivery"]["target_source_ref"]!=target or record.root_event.source.metadata.get(PDI_RECEIVER_KEY)!=receiver
                or inspected.prepared_delivery!={PDI_ROUTE_KEY:route,PDI_PREPARATION_KEY:publication}):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        kwargs={"consumer_id":consumer,"lease_id":lease_token}
        self.application.response_delivery.mark_publication_started(response_id,**kwargs)
        if status=="delivered":
            validate_receipt(payload.get("receipt"),route,publication); result=runtime.ack_response(response_id,**kwargs)
        else:
            if payload.get("receipt") is not None: raise ValueError("framework.pdi_receipt_mismatch")
            result=(self.application.response_delivery.mark_publication_uncertain(response_id,**kwargs,
                    error_code="framework.pdi_publication_uncertain") if status=="publication_uncertain" else
                runtime.nack_response(response_id,**kwargs,retryable=False,error_code="framework.pdi_publication_rejected"))
        return {"response_id":str(result.response_id),"status":result.status.value}

    def claim_pdi(self, *, workspace_id: str, host_device_id: str, limit: int = 4) -> dict:
        workspace_id, host_device_id = _hex(workspace_id, 32), _hex(host_device_id, 32)
        if type(limit) is not int or not 1 <= limit <= 4:
            raise ValueError("framework.claim_limit_invalid")
        runtime = self.application.runtime
        deliveries, used = [], 0
        for delivery in runtime.claim_responses(
            adapter=FRAMEWORK_ADAPTER, instance_id=workspace_id,
            consumer_id=_pdi_consumer(workspace_id, host_device_id), limit=limit,
            lease_seconds=30, framework_route=PDI_ROUTE, framework_host_device_id=host_device_id,
        ):
            response = delivery.response
            kwargs = {"consumer_id": delivery.consumer_id, "lease_id": delivery.lease_id}
            try:
                if delivery.prepared_delivery is None:
                    self._check_meme_channel(response)
                record = runtime.get_run_record(response.run_id)
                route, publication = publication_for(self.connector, response, record.root_event)
                if route["host_device_id"] != host_device_id:
                    raise ValueError("framework.pdi_delivery_scope_invalid")
                preparation = {PDI_ROUTE_KEY: route, PDI_PREPARATION_KEY: publication}
                if delivery.prepared_delivery is not None and delivery.prepared_delivery != preparation:
                    raise ValueError("framework.pdi_publication_conflict")
                value = {"response_id": str(response.response_id), "lease_token": delivery.lease_id,
                         "route": route, "publication": publication}
                if has_media(response):
                    _, value["media_sources"] = content_bundle(response, publication["publication_id"])
                size = len(json.dumps(value, ensure_ascii=False).encode("utf-8"))
                if used + size > 172 * 1024:
                    runtime.nack_response(response.response_id, **kwargs, retryable=True)
                    continue
                runtime.save_response_preparation(response.response_id, **kwargs,
                                                   prepared_delivery=preparation)
                self.application.response_delivery.mark_publication_started(response.response_id, **kwargs)
                deliveries.append(value)
                used += size
            except (ValueError, TypeError) as error:
                runtime.nack_response(response.response_id, **kwargs, retryable=False,
                                      error_code="beichen.memes.channel_disabled" if str(error)=="beichen.memes.channel_disabled"
                                      else "framework.pdi_projection_rejected")
        return {"deliveries": deliveries}

    def settle_pdi(self, *, workspace_id: str, host_device_id: str, response_id: str,
                   lease_token: str, status: str, receipt: dict | None = None) -> dict:
        workspace_id, host_device_id = _hex(workspace_id, 32), _hex(host_device_id, 32)
        if (not isinstance(response_id, str) or not response_id or len(response_id) > 256
                or not isinstance(lease_token, str) or not lease_token or len(lease_token) > 128
                or status not in {"delivered", "failed", "publication_uncertain"}):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        runtime = self.application.runtime
        inspected = runtime.inspect_response(response_id)
        response = inspected.response
        if response is None:
            raise ValueError("framework.pdi_delivery_scope_invalid")
        route, publication = publication_for(self.connector, response,
            runtime.get_run_record(response.run_id).root_event)
        if (route["workspace_id"] != workspace_id or route["host_device_id"] != host_device_id
                or inspected.prepared_delivery != {PDI_ROUTE_KEY: route, PDI_PREPARATION_KEY: publication}):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        kwargs = {"consumer_id": _pdi_consumer(workspace_id, host_device_id), "lease_id": lease_token}
        self.application.response_delivery.mark_publication_started(response_id, **kwargs)
        if status == "delivered":
            validate_receipt(receipt, route, publication)
            result = runtime.ack_response(response_id, **kwargs)
        elif status == "failed":
            if receipt is not None:
                raise ValueError("framework.pdi_receipt_mismatch")
            result = runtime.nack_response(response_id, **kwargs, retryable=False,
                                          error_code="framework.pdi_publication_rejected")
        else:
            if receipt is not None:
                raise ValueError("framework.pdi_receipt_mismatch")
            result = self.application.response_delivery.mark_publication_uncertain(
                response_id, **kwargs, error_code="framework.pdi_publication_uncertain")
        return {"response_id": response_id, "status": result.status.value}

    def _remember_run(self, record) -> None:
        event = record.root_event
        target = event.reply_target
        if target is None or target.adapter != FRAMEWORK_ADAPTER:
            return
        address = target.address
        external_id = str(event.source.external_event_id or "")
        internal_account = _internal_framework_account(event)
        prefix = f"{target.instance_id}:{internal_account}:"
        self.history.remember_framework_run(
            run_id=str(record.state.run_id), workspace_id=target.instance_id,
            account_id=internal_account, conversation_id=address["conversation_id"],
            transport=address["transport"],
            request_id=(external_id.removeprefix(prefix) if address["transport"] == "server"
                        else str(event.event_id)),
            created_at_unix_ms=int(event.occurred_at.timestamp() * 1000),
        )

    def claim(
        self, workspace_id: str, limit: int = 32, *, local_history_only: bool = False,
        guest_publication_parts_v1: bool | None = None,
        admission_timeout_seconds: float | None = None,
    ) -> dict:
        if type(limit) is not int or not 1 <= limit <= 32:
            raise ValueError("framework.claim_limit_invalid")
        if guest_publication_parts_v1 is not None and (type(guest_publication_parts_v1) is not bool or local_history_only):
            raise ValueError("framework.guest_publication_parts_invalid")
        deliveries = []
        part_budget = limit
        runtime = self.application.runtime
        for delivery in runtime.claim_responses(
            adapter=FRAMEWORK_ADAPTER, instance_id=workspace_id,
            consumer_id=_consumer(workspace_id), limit=limit, lease_seconds=30,
            framework_route="legacy",
            **({"admission_timeout_seconds": admission_timeout_seconds} if admission_timeout_seconds is not None else {}),
        ):
            response = delivery.response
            if local_history_only and has_media(response):
                runtime.nack_response(response.response_id, consumer_id=delivery.consumer_id,
                                      lease_id=delivery.lease_id, retryable=True)
                continue
            if part_budget == 0:
                runtime.nack_response(response.response_id, consumer_id=delivery.consumer_id,
                                      lease_id=delivery.lease_id, retryable=True)
                continue
            try:
                target = _response_target(response, workspace_id)
                if target["transport"] == "personal" and _managed_personal_selector(target["account_id"], target["conversation_id"]):
                    self.sessions.require(workspace_id, target["account_id"], target["conversation_id"])
                record = runtime.get_run_record(response.run_id)
                self._remember_run(record)
                self.history.invalidate_framework_run(str(response.run_id))
                if record.state.status == HubRunStatus.CANCELLED:
                    runtime.nack_response(response.response_id, consumer_id=delivery.consumer_id,
                                          lease_id=delivery.lease_id, retryable=False,
                                          error_code="framework.run_cancelled")
                    continue
                progress = [item for item in response.items if isinstance(item, ResponseStatusItem)]
                if progress:
                    self.history.framework_progress(str(response.run_id), progress[-1].model_dump(mode="json"))
                if response.kind == HubResponseKind.PROGRESS and is_legacy_framework_status_only(response):
                    runtime.ack_response(response.response_id, consumer_id=delivery.consumer_id,
                                         lease_id=delivery.lease_id)
                    continue
                if delivery.prepared_delivery is None:
                    self._check_meme_channel(response)
                # Never change the chosen wire identity of a prepared reply's remaining suffix.
                prepared = delivery.prepared_delivery or {}
                guest_parts = prepared.get(_GUEST_PUBLICATION_PARTS_V1) is True
                if guest_parts and guest_publication_parts_v1 is None:
                    # Old native consumers ignore unknown delivery fields.
                    runtime.nack_response(response.response_id, consumer_id=delivery.consumer_id,
                                          lease_id=delivery.lease_id, retryable=True)
                    continue
                parts = _outbox_response_parts(response, prepared, include_questions=(delivery.prepared_delivery is None
                    or prepared.get(_QUESTION_TEXT_PREPARATION_KEY) is True))
                if not parts and response.kind == HubResponseKind.INTERACTION:
                    # A legacy control-only frame may have no public question body.
                    runtime.ack_response(response.response_id, consumer_id=delivery.consumer_id,
                                         lease_id=delivery.lease_id)
                    continue
                frontier = prepared.get("framework_next_ordinal", 0)
                completed = {part["ordinal"] for part in self.history.framework_response_parts(response.response_id)} | set(range(frontier))
                if (guest_publication_parts_v1 and delivery.prepared_delivery is None
                        and target["transport"] == "server" and not completed):
                    selected = _guest_publication_parts(parts, split_text=True)
                    if selected is not None:
                        parts, guest_parts = selected, True
                remaining_parts = [part for part in parts if part["ordinal"] not in completed]
                if not remaining_parts:
                    runtime.ack_response(response.response_id, consumer_id=delivery.consumer_id,
                                         lease_id=delivery.lease_id)
                    continue
                batch_size = prepared.get("framework_batch_size", min(part_budget, len(remaining_parts)))
                if min(batch_size, len(remaining_parts)) > part_budget:
                    runtime.nack_response(response.response_id, consumer_id=delivery.consumer_id,
                                          lease_id=delivery.lease_id, retryable=True)
                    continue
                has_question = any(interaction_question_text(item) is not None for item in response.items)
                if delivery.prepared_delivery is None and (len(parts) > 1 or has_question):
                    preparation = {"framework_next_ordinal": 0, "framework_segment_count": len(parts),
                                   "framework_batch_size": batch_size}
                    if has_question:
                        preparation[_QUESTION_TEXT_PREPARATION_KEY] = True
                    if guest_parts:
                        preparation[_GUEST_PUBLICATION_PARTS_V1] = True
                    runtime.save_response_preparation(response.response_id,
                        consumer_id=delivery.consumer_id, lease_id=delivery.lease_id,
                        prepared_delivery=preparation)
                remaining_parts = remaining_parts[:batch_size]
            except ValueError as error:
                self.settle(response_id=response.response_id, lease_token=delivery.lease_id,
                            status="failed", error_code=str(error))
                continue
            self.application.response_delivery.mark_publication_started(
                response.response_id, consumer_id=delivery.consumer_id, lease_id=delivery.lease_id,
            )
            if target["transport"] == "personal" and not has_media(response):
                try:
                    for part in remaining_parts:
                        part_id = _part_id(response.response_id, part["ordinal"], len(parts))
                        self._record_personal_response(response, target, part["text"], part_id)
                        self.history.record_framework_part(
                            part_id=part_id, response_id=response.response_id, run_id=str(response.run_id),
                            ordinal=part["ordinal"], segment_count=len(parts), platform_message_id=part_id,
                        )
                except Exception:
                    self.settle(response_id=response.response_id, lease_token=delivery.lease_id,
                                status="publication_uncertain", error_code="framework.history_write_failed")
                    continue
                self.settle(response_id=response.response_id, lease_token=delivery.lease_id,
                            status="delivered", segments=[])
            else:
                deliveries.append({"response_id": response.response_id,
                                   "lease_token": delivery.lease_id,
                                   "conversation_id": target["conversation_id"],
                                   **({"transport": "personal", "account_id": target["account_id"]}
                                      if target["transport"] == "personal" else {}),
                                   **({"guest_publication_segment_count": len(parts)} if guest_parts else {}),
                                   "live_body": _has_live_response_body(response),
                                   "text": remaining_parts[0]["text"] if len(parts) == 1 and not has_media(response) else "",
                                   "segments": [{**part, **({"text": ""} if "content" in part else {}),
                                                  "publication_id": _part_id(response.response_id, part["ordinal"], len(parts)),
                                                  "segment_count": len(parts)} for part in remaining_parts]})
            part_budget -= len(remaining_parts)
        remaining = part_budget
        if remaining:
            try:
                intents = self.application.outbound_messaging.claim(
                    connector_id=FRAMEWORK_CONNECTOR_ID, connector_instance=workspace_id,
                    consumer_id=_consumer(workspace_id), limit=remaining, lease_seconds=30,
                    **({"admission_timeout_seconds": admission_timeout_seconds} if admission_timeout_seconds is not None else {}),
                )
            except OutboundClaimAdmissionBusy:
                if admission_timeout_seconds is None:
                    raise
                # The response stage may already have crossed the publication boundary.
                # Return those deliveries and let the next poll claim the untouched intents.
                return {"deliveries": deliveries}
            for intent in intents:
                target = intent.physical_target
                try:
                    _delivery_target(target, workspace_id)
                    if target["transport"] == "personal" and _managed_personal_selector(target["account_id"], target["conversation_id"]):
                        self.sessions.require(workspace_id, target["account_id"], target["conversation_id"])
                    parts = _outbound_text_parts(intent)
                except ValueError as error:
                    self.application.outbound_messaging.fail_before_sending(
                        intent.intent_id, consumer_id=_consumer(workspace_id),
                        lease_id=intent.lease_id, error_code=str(error),
                    )
                    continue
                sending = self.application.outbound_messaging.begin_sending(
                    intent.intent_id, consumer_id=_consumer(workspace_id), lease_id=intent.lease_id,
                )
                if sending.origin_run_id is not None:
                    self.history.invalidate_framework_run(sending.origin_run_id)
                publication_id = f"intent:{sending.intent_id}"
                token = str(sending.revision)
                if target.get("transport") == "personal":
                    account = _hex(target.get("account_id"), 64)
                    try:
                        receipts = []
                        for part in parts:
                            part_id = _part_id(sending.intent_id, part["ordinal"], len(parts))
                            self.history.record_message(
                                workspace_id=workspace_id, actor_id=account, session_id=target["conversation_id"],
                                message_id=part_id, request_id=sending.intent_id,
                                role="assistant", text=part["text"], attachments=[],
                            )
                            self.history.record_framework_part(part_id=part_id, response_id=publication_id,
                                run_id=sending.origin_run_id or publication_id, ordinal=part["ordinal"],
                                segment_count=len(parts), platform_message_id=part_id)
                            receipts.append({"ordinal": part["ordinal"], "platform_message_id": part_id})
                    except Exception:
                        self._settle_intent(publication_id, token, "publication_uncertain",
                                            "framework.history_write_failed", receipts)
                        continue
                    self._settle_intent(publication_id, token, "delivered", None, receipts)
                else:
                    guest_parts = (guest_publication_parts_v1
                                   and _guest_publication_parts(parts, split_text=False) is not None)
                    deliveries.append({"response_id": publication_id, "lease_token": token,
                                       "live_body": bool(sending.text.strip()),
                                       "conversation_id": target["conversation_id"], "text": parts[0]["text"] if len(parts) == 1 else "",
                                       **({"guest_publication_segment_count": len(parts)} if guest_parts else {}),
                                       "segments": [{**part, "publication_id": _part_id(publication_id, part["ordinal"], len(parts)),
                                                      "segment_count": len(parts)} for part in parts]})
        return {"deliveries": deliveries}

    def _check_meme_channel(self, response) -> None:
        if (any(isinstance(item, ResponseAttachmentItem) and "meme" in item.attachment.metadata
                for item in response.items) and not self.settings.load().meme_enabled):
            raise ValueError("beichen.memes.channel_disabled")

    def outbound_routes(self, context, owner_id: str, principal_id: str):
        routes = []
        for item in self.history.list_framework_targets():
            workspace = _hex(item["workspace_id"], 32)
            kind = item["conversation_kind"]
            if kind not in {"group", "direct"} or item["transport"] not in {"server", "personal"}:
                raise ValueError("framework.target_invalid")
            conversation = item["conversation_id"]
            if item["transport"] == "personal":
                if _managed_personal_selector(item["account_id"], conversation):
                    try:
                        self.sessions.require(workspace, item["account_id"], conversation, opened=True)
                    except ValueError:
                        continue
            else:
                _hex(conversation, 32)
            target = {
                "workspace_id": workspace, "transport": item["transport"], "scope": kind,
                "conversation_id": conversation,
                "session_id": f"framework:{workspace}:{kind}:{conversation}",
                "origin_session_id": context.session.session_id,
            }
            if kind == "direct":
                target["account_id"] = item["account_id"]
            routes.append(stable_outbound_route(
                owner_id=owner_id, principal_id=principal_id,
                connector_id=FRAMEWORK_CONNECTOR_ID, connector_instance=workspace,
                display_label=item["display_label"][:128], channel_kind=f"framework_{kind}",
                route_revision=1, physical_target=target,
            ))
        return tuple(routes)

    def _settle_intent(self, publication_id: str, token: str, status: str, error_code: str | None,
                       segments: list[dict] | None = None) -> dict:
        intent_id = publication_id.removeprefix("intent:")
        intent = self.application.runtime_state.outbound_intents.inspect(intent_id)
        if intent is None or intent.connector_id != FRAMEWORK_CONNECTOR_ID:
            raise ValueError("framework.delivery_scope_invalid")
        if intent.status != OutboundIntentStatus.SENDING or token != str(intent.revision):
            raise ValueError("framework.delivery_lease_invalid")
        parts = _outbound_text_parts(intent)
        receipts = {}
        if segments is not None:
            if not isinstance(segments, list):
                raise ValueError("framework.delivery_segments_invalid")
            for segment in segments:
                _keys(segment, {"ordinal", "platform_message_id"}, required={"ordinal", "platform_message_id"})
                ordinal, message_id = segment["ordinal"], segment["platform_message_id"]
                if (type(ordinal) is not int or not 0 <= ordinal < len(parts) or ordinal in receipts
                        or not isinstance(message_id, str) or not message_id or len(message_id) > 256):
                    raise ValueError("framework.delivery_segments_invalid")
                receipts[ordinal] = message_id
                if intent.physical_target.get("transport") != "personal":
                    self.history.record_framework_part(part_id=_part_id(publication_id, ordinal, len(parts)),
                        response_id=publication_id, run_id=intent.origin_run_id or publication_id,
                        ordinal=ordinal, segment_count=len(parts), platform_message_id=message_id)
        elif len(parts) == 1 and status == "delivered":
            receipts[0] = publication_id
        if status == "delivered" and set(receipts) != set(range(len(parts))):
            raise ValueError("framework.delivery_segments_invalid")
        mapped = {"delivered": OutboundIntentStatus.ACKED, "failed": OutboundIntentStatus.FAILED,
                  "publication_uncertain": OutboundIntentStatus.PUBLICATION_UNCERTAIN}[status]
        receipt_status = {"delivered": OutboundSegmentStatus.ACKED, "failed": OutboundSegmentStatus.FAILED,
                          "publication_uncertain": OutboundSegmentStatus.PUBLICATION_UNCERTAIN}[status]
        error = None if status == "delivered" else (error_code or "framework.delivery_failed")
        result = self.application.outbound_messaging.settle_sending(
            intent_id, status=mapped, error_code=error,
            partial_delivery=bool(receipts) and status != "delivered",
            segments=tuple(OutboundSegmentReceipt(
                ordinal=part["ordinal"], status=(OutboundSegmentStatus.ACKED if part["ordinal"] in receipts else receipt_status),
                crossed_send_boundary=part["ordinal"] <= len(receipts),
                platform_receipt_id=receipts.get(part["ordinal"]),
                error_code=None if part["ordinal"] in receipts else error,
            ) for part in parts),
        )
        self.history.framework_publication_status(publication_id, status,
            _public_delivery_error(error) if error is not None else None)
        if intent.origin_run_id is not None:
            if status == "delivered":
                self.history.invalidate_framework_run(intent.origin_run_id)
            else:
                self.history.framework_delivery_error(intent.origin_run_id, error, status)
        return {"response_id": publication_id, "status": result.status.value}

    def settle(self, *, response_id: str, lease_token: str, status: str,
               error_code: str | None = None, segments: list[dict] | None = None) -> dict:
        if not isinstance(response_id, str) or not response_id or len(response_id) > 256:
            raise ValueError("framework.delivery_id_invalid")
        if status not in {"delivered", "failed", "publication_uncertain"}:
            raise ValueError("framework.delivery_status_invalid")
        if not isinstance(lease_token, str) or not lease_token or len(lease_token) > 128:
            raise ValueError("framework.delivery_lease_invalid")
        if error_code is not None and (not isinstance(error_code, str) or len(error_code) > 256):
            raise ValueError("framework.delivery_error_invalid")
        if response_id.startswith("intent:"):
            return self._settle_intent(response_id, lease_token, status, error_code, segments)
        runtime = self.application.runtime
        inspected = runtime.inspect_response(response_id)
        response = inspected.response
        if response is None or response.reply_target.adapter != FRAMEWORK_ADAPTER:
            raise ValueError("framework.delivery_scope_invalid")
        if PDI_ROUTE_KEY in response.reply_target.metadata:
            raise ValueError("framework.pdi_receipt_required")
        kwargs = {"consumer_id": _consumer(response.reply_target.instance_id), "lease_id": lease_token}
        self.history.invalidate_framework_run(str(response.run_id))
        prepared = inspected.prepared_delivery or {}
        # Validate the live lease before accepting any platform receipts.
        if segments is not None:
            self.application.response_delivery.mark_publication_started(response_id, **kwargs)
            if not isinstance(segments, list):
                raise ValueError("framework.delivery_segments_invalid")
        if segments is not None or status == "delivered":
            parts = _outbox_response_parts(response, prepared, include_questions=prepared.get(_QUESTION_TEXT_PREPARATION_KEY) is True)
        if segments is not None:
            frontier = prepared.get("framework_next_ordinal", 0)
            batch_end = min(frontier + prepared.get("framework_batch_size", len(parts)), len(parts))
            receipt_ordinals = set()
            accepted_segments = []
            for segment in segments:
                _keys(segment, {"ordinal", "platform_message_id"}, required={"ordinal", "platform_message_id"})
                ordinal = segment["ordinal"]
                message_id = segment["platform_message_id"]
                if (type(ordinal) is not int or not frontier <= ordinal < batch_end or ordinal in receipt_ordinals
                        or not isinstance(message_id, str) or not message_id or len(message_id) > 256):
                    raise ValueError("framework.delivery_segments_invalid")
                receipt_ordinals.add(ordinal)
                accepted_segments.append((ordinal, message_id))
            target = _response_target(response, response.reply_target.instance_id)
            if target["transport"] == "personal" and has_media(response):
                if any(message_id != _part_id(response_id, ordinal, len(parts))
                       for ordinal, message_id in accepted_segments):
                    raise ValueError("framework.delivery_segments_invalid")
                self.history.record_messages([
                    self._personal_message(response, target, parts[ordinal]["text"], message_id,
                                           part=parts[ordinal])
                    for ordinal, message_id in sorted(accepted_segments)
                ])
            for ordinal, message_id in accepted_segments:
                self.history.record_framework_part(
                    part_id=_part_id(response_id, ordinal, len(parts)), response_id=response_id,
                    run_id=str(response.run_id), ordinal=ordinal, segment_count=len(parts),
                    platform_message_id=message_id,
                )
        if status == "delivered":
            if segments is None and len(parts) == 1 and not has_media(response):
                # Older hosts can still acknowledge a single ordinary text response.
                pass
            elif len(self.history.framework_response_parts(response_id)) < len(parts):
                confirmed = {part["ordinal"] for part in self.history.framework_response_parts(response_id)}
                frontier = prepared.get("framework_next_ordinal", 0)
                batch_end = min(frontier + prepared.get("framework_batch_size", len(parts)), len(parts))
                if not set(range(frontier, batch_end)).issubset(confirmed):
                    raise ValueError("framework.delivery_segments_invalid")
                while frontier in confirmed:
                    frontier += 1
                result = self.application.response_delivery.checkpoint_framework_publication(response_id,
                    **kwargs, next_ordinal=frontier, segment_count=len(parts))
                return {"response_id": response_id, "status": result.status.value}
            result = runtime.ack_response(response_id, **kwargs)
        elif status == "failed":
            result = runtime.nack_response(response_id, **kwargs, retryable=False,
                                           error_code=error_code or "framework.delivery_failed")
        else:
            result = self.application.response_delivery.mark_publication_uncertain(
                response_id, **kwargs, error_code=error_code or "framework.publication_uncertain",
            )
        if result.status in {ResponseDeliveryStatus.DEAD_LETTER, ResponseDeliveryStatus.PUBLICATION_UNCERTAIN}:
            self.history.framework_delivery_error(str(response.run_id), error_code or "framework.delivery_failed",
                                                 "publication_uncertain" if result.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN else "failed")
            self._feedback(result)
        self.history.framework_publication_status(response_id, status,
            _public_delivery_error(error_code or "framework.delivery_failed") if status != "delivered" else None)
        return {"response_id": response_id, "status": result.status.value}

    def messages(self, *, workspace_id: str, account_id: str, conversation_id: str,
                 cursor: int | None = None, legacy_account_id: str | None = None, run_cursor: int | None = None,
                 run_request_ids: list[str] | None = None, content_v1: bool = False) -> dict:
        _hex(workspace_id, 32)
        _hex(account_id, 64)
        if cursor is not None and (type(cursor) is not int or cursor < 1):
            raise ValueError("framework.history_scope_invalid")
        if _managed_personal_selector(account_id, conversation_id):
            if legacy_account_id is not None:
                raise ValueError("framework.history_scope_invalid")
            self.sessions.require(workspace_id, account_id, conversation_id)
        if legacy_account_id is not None:
            _hex(legacy_account_id, 64)
        if run_cursor is None:
            self.claim(workspace_id, local_history_only=True)
        result = self.history.list_messages(workspace_id=workspace_id, actor_id=account_id,
                                           session_id=conversation_id, cursor=cursor,
                                           legacy_actor_id=legacy_account_id,
                                           max_payload_bytes=176 * 1024 - 4096) if run_cursor is None else {"messages": [], "next_cursor": None}
        latest_bytes = (len(json.dumps(result["messages"][-1], ensure_ascii=False).encode("utf-8"))
                        if result["messages"] else 0)
        observed = self.observe(workspace_id=workspace_id, account_id=account_id,
            conversation_id=conversation_id, transport="personal", run_cursor=run_cursor,
            message_ids=[item["message_id"] for item in result["messages"]],
            request_ids=run_request_ids if run_cursor is not None else list({item["request_id"] for item in result["messages"]}),
            payload_budget=(176 * 1024 - latest_bytes - 4096
                            if run_cursor is None else 176 * 1024 - 4096)) if cursor is None else {}
        if run_cursor is not None:
            result = {"messages": [], "next_cursor": None}
        parts = self.history.framework_message_parts([item["message_id"] for item in result["messages"]])
        for item in result["messages"]:
            item.update(parts.get(item["message_id"], {}))
            if content_v1:
                content = history_content(item)
                if content is not None:
                    item["content"] = content
            for attachment in item["attachments"]:
                for field in ("media_ref", "metadata", "part_id"):
                    attachment.pop(field, None)
            for block in item["blocks"]:
                block.pop("part_id", None)
        trimmed = False
        while len(result["messages"]) > 1 and len(json.dumps({**result, **observed}, ensure_ascii=False).encode("utf-8")) > 176 * 1024:
            result["messages"].pop(0)
            trimmed = True
        if trimmed:
            result["next_cursor"] = self.history.framework_message_cursor(result["messages"][0]["message_id"])
        return {**result, **observed}

    def _record_personal_response(self, response, target: dict, text: str, message_id: str) -> None:
        self.history.record_message(**self._personal_message(response, target, text, message_id))

    def _personal_message(self, response, target: dict, text: str, message_id: str,
                          *, part: dict | None = None) -> dict:
        account_id = _hex(target.get("account_id"), 64)
        if _managed_personal_selector(account_id, target["conversation_id"]):
            self.sessions.require(target["workspace_id"], account_id, target["conversation_id"])
        fields = (history_fields(part["content"], part["media_sources"]) if part is not None
                  else {"text": text, "attachments": []})
        return {"workspace_id": target["workspace_id"], "actor_id": account_id,
                "session_id": target["conversation_id"], "message_id": message_id,
                "request_id": response.inbound_event_id, "role": "assistant", **fields,
                "created_at_unix_ms": int(response.created_at.timestamp() * 1000)}

    def _scoped_record(self, *, run_id: str, workspace_id: str, account_id: str,
                       conversation_id: str, transport: str):
        _hex(workspace_id, 32)
        _hex(account_id, 64 if transport == "personal" else 32)
        _delivery_target({"workspace_id": workspace_id, "account_id": account_id,
                          "conversation_id": conversation_id, "transport": transport}, workspace_id)
        if transport == "personal" and _managed_personal_selector(account_id, conversation_id):
            self.sessions.require(workspace_id, account_id, conversation_id)
        if not isinstance(run_id, str) or not run_id or len(run_id) > 128:
            raise ValueError("framework.run_scope_invalid")
        try:
            record = self.application.runtime.get_run_record(run_id)
        except Exception as error:
            raise ValueError("framework.run_scope_invalid") from error
        event = record.root_event
        target = event.reply_target
        if (target is None or target.adapter != FRAMEWORK_ADAPTER
                or target.instance_id != workspace_id or _internal_framework_account(event) != account_id
                or target.address.get("conversation_id") != conversation_id
                or target.address.get("transport") != transport):
            raise ValueError("framework.run_scope_invalid")
        return record

    def _run_handle(self, record) -> str:
        target = record.root_event.reply_target
        return self._handle_for_scope(str(record.state.run_id), target.instance_id,
            _internal_framework_account(record.root_event), target.address["conversation_id"], target.address["transport"])

    def _handle_for_scope(self, run_id: str, workspace_id: str, account_id: str,
                          conversation_id: str, transport: str) -> str:
        payload = [run_id, workspace_id, account_id, conversation_id, transport]
        return hmac.new(self._handle_key, json.dumps(payload, sort_keys=True).encode("utf-8"), hashlib.sha256).hexdigest()

    def observe(self, *, workspace_id: str, account_id: str, conversation_id: str,
                transport: str, message_ids: list[str] | None = None, include_runs: bool = True,
                request_ids: list[str] | None = None, run_cursor: int | None = None,
                payload_budget: int = 176 * 1024 - 4096, reserve_bytes: int = 0) -> dict:
        _delivery_target({"workspace_id": workspace_id, "account_id": account_id,
                          "conversation_id": conversation_id, "transport": transport}, _hex(workspace_id, 32))
        _hex(account_id, 64 if transport == "personal" else 32)
        if message_ids is not None and (not isinstance(message_ids, list)
                or any(not isinstance(item, str) or not item or len(item) > 256 for item in message_ids)):
            raise ValueError("framework.request_invalid")
        if type(include_runs) is not bool:
            raise ValueError("framework.request_invalid")
        if run_cursor is not None and (type(run_cursor) is not int or run_cursor < 1):
            raise ValueError("framework.request_invalid")
        if request_ids is not None and (not isinstance(request_ids, list) or any(not isinstance(item, str) for item in request_ids)):
            raise ValueError("framework.request_invalid")
        if type(reserve_bytes) is not int or not 0 <= reserve_bytes < 176 * 1024 - 4096:
            raise ValueError("framework.request_invalid")
        if transport == "personal" and _managed_personal_selector(account_id, conversation_id):
            self.sessions.require(workspace_id, account_id, conversation_id)
            message_ids = self.sessions.visible_messages(workspace_id, account_id, conversation_id, message_ids)
        payload_budget -= reserve_bytes
        request_ids = sorted(set(request_ids or []) | set(self.history.framework_part_request_ids(message_ids or [])))
        if not include_runs:
            return {"message_parts": self.history.framework_message_parts(message_ids or [])}
        runs = []
        next_cursor = None
        consumed = 0
        scan_cursor = run_cursor
        links = self.history.framework_runs(workspace_id=workspace_id, account_id=account_id,
            conversation_id=conversation_id, request_ids=request_ids, cursor=scan_cursor)
        for link in links[:HISTORY_PAGE_SIZE]:
            projection = (json.loads(link["cached_projection_json"]) if not link["active"]
                          and link["cached_projection_json"] else self._project_run(link, workspace_id,
                              account_id, conversation_id, transport))
            projection["run_handle"] = self._handle_for_scope(link["run_id"], workspace_id, account_id,
                                                             conversation_id, transport)
            size = len(json.dumps(projection, ensure_ascii=False).encode("utf-8"))
            if size > 176 * 1024 - 4096:
                # A legal but oversized prompt must not hide peer runs or expose a partial approval.
                projection = {**projection, "interaction": None, "progress": None,
                              "error_code": "framework.state_projection_too_large"}
                size = len(json.dumps(projection, ensure_ascii=False).encode("utf-8"))
            if runs and consumed + size > payload_budget:
                next_cursor = scan_cursor
                break
            if not runs and size > payload_budget:
                if size <= 176 * 1024 - 4096:
                    next_cursor = link["run_sequence"] + 1
                    break
                raise ValueError("framework.state_projection_too_large")
            runs.append(projection)
            consumed += size
            scan_cursor = link["run_sequence"]
        if next_cursor is None and len(links) > HISTORY_PAGE_SIZE:
            next_cursor = scan_cursor
        return {"framework_runs": runs, "runs_next_cursor": next_cursor, "run_request_ids": request_ids,
                "message_parts": self.history.framework_message_parts(message_ids or [])}

    def _project_run(self, link: dict, workspace_id: str, account_id: str,
                     conversation_id: str, transport: str) -> dict:
        record = self._scoped_record(run_id=link["run_id"], workspace_id=workspace_id,
                                     account_id=account_id, conversation_id=conversation_id, transport=transport)
        state = record.state
        pending = state.pending_interaction
        responses = self.application.runtime.inspect_run_responses(state.run_id)
        failure = next((item for item in reversed(responses) if item.status in {
            ResponseDeliveryStatus.DEAD_LETTER, ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
        } and item.error_code != "framework.run_cancelled"), None)
        unsettled = any(item.status not in {ResponseDeliveryStatus.DELIVERED,
                        ResponseDeliveryStatus.DEAD_LETTER, ResponseDeliveryStatus.PUBLICATION_UNCERTAIN}
                        for item in responses)
        # Failed state and its durable error intent commit before outbox publication.
        intent = record.terminal_response_intent
        if intent is not None and response_id_for_emission(state.run_id, intent.emission_key) not in {item.response_id for item in responses}:
            unsettled = True
        delivery_failure = failure is not None or link["delivery_error"] is not None
        delivery_status = ("publication_uncertain" if link.get("delivery_failure_status") == "publication_uncertain"
                           or (failure is not None and failure.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN)
                           else "failed" if delivery_failure else "pending" if unsettled else "delivered")
        from .sidecar_application import _public_conversation_run_failure, _public_conversation_response_failure
        response_error = next((item.response for item in reversed(responses) if item.response is not None
                               and item.response.kind == HubResponseKind.ERROR), None)
        error_code = (_public_delivery_error(link["delivery_error"] or failure.error_code) if delivery_failure
                      else _public_conversation_response_failure(response_error)[0] if response_error is not None
                      else _public_conversation_run_failure(state)[0] if state.status in {HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}
                      else None)
        terminal = state.status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.CANCELLED, HubRunStatus.TIMED_OUT}
        projection = {
            "run_id": str(state.run_id), "request_id": link["request_id"],
            "status": "failed" if delivery_failure or response_error is not None else state.status.value,
            "phase": state.phase.value if state.phase else None, "revision": state.revision,
            "terminal": (terminal and not unsettled) or delivery_failure,
            "run_handle": self._run_handle(record), "delivery_status": delivery_status,
            "error_code": error_code,
            "progress": json.loads(link["progress_json"]) if link["progress_json"] else None,
            "interaction": None if pending is None else {
                "interaction_id": str(pending.interaction_id), "kind": pending.kind.value,
                "prompt": pending.prompt, "subject": pending.subject,
                "expected_format": pending.expected_format,
                "expires_at": pending.expires_at.isoformat() if pending.expires_at else None,
            },
        }
        if terminal and not unsettled:
            self.history.cache_framework_run(link["run_id"], projection)
        return projection

    def mutate(self, operation: str, payload: dict) -> dict:
        common = {"workspace_id", "account_id", "conversation_id", "transport", "mutation_id", "run_id", "run_handle"}
        respond = operation == "framework.interaction.respond"
        _keys(payload, common | ({"interaction_id", "kind", "text", "decision"} if respond else set()), required=common)
        mutation_id = _hex(payload["mutation_id"], 32)
        fingerprint = hashlib.sha256(json.dumps({"operation": operation, **payload}, sort_keys=True).encode("utf-8")).hexdigest()
        with self._mutation_lock:
            record = self._scoped_record(**{key: payload[key] for key in (
                "run_id", "workspace_id", "account_id", "conversation_id", "transport")})
            receipt_scope = {key: payload[key] for key in ("workspace_id", "account_id", "mutation_id")}
            replay = self.history.framework_mutation(**receipt_scope)
            if replay is not None:
                if replay["fingerprint"] != fingerprint:
                    raise ValueError("framework.mutation_conflict")
                return {**replay["result"], "duplicate": True}
            deduplication_key = f"framework-interaction:{payload['workspace_id']}:{payload['account_id']}:{mutation_id}"
            if respond:
                committed = next((event for event in record.interaction_events
                                  if event.deduplication_key == deduplication_key), None)
                if committed is not None:
                    if committed.metadata.get("framework_mutation_fingerprint") != fingerprint:
                        raise ValueError("framework.mutation_conflict")
                    if self._submit is None:
                        raise ValueError("framework.host_authority_unavailable")
                    result = self._submit(committed).model_dump(mode="json")
                    self.history.record_framework_mutation(**receipt_scope, fingerprint=fingerprint, result=result)
                    return result
            handle = payload["run_handle"]
            if not isinstance(handle, str) or not hmac.compare_digest(handle, self._run_handle(record)):
                raise ValueError("framework.run_handle_stale")
            if respond:
                if self._submit is None:
                    raise ValueError("framework.host_authority_unavailable")
                pending = record.state.pending_interaction
                if (pending is None or pending.interaction_id != payload.get("interaction_id")
                        or pending.kind.value != payload.get("kind")
                        or (pending.expires_at is not None and pending.expires_at <= utc_now())):
                    raise ValueError("framework.interaction_stale")
                if pending.kind == InteractionKind.INPUT:
                    if set(payload) != common | {"interaction_id", "kind", "text"}:
                        raise ValueError("framework.interaction_response_invalid")
                    text = payload["text"]
                    if not isinstance(text, str) or not text.strip() or len(text) > 4000 or len(text.encode("utf-8")) > 16000:
                        raise ValueError("framework.message_text_invalid")
                    content, decision = [TextContentPart(text=text)], None
                else:
                    if set(payload) != common | {"interaction_id", "kind", "decision"} or payload["decision"] not in {"approve", "reject"}:
                        raise ValueError("framework.interaction_response_invalid")
                    content = []
                    decision = InteractionDecision.ACCEPTED if payload["decision"] == "approve" else InteractionDecision.REJECTED
                root = record.root_event
                event = InboundEvent(
                    deduplication_key=deduplication_key,
                    occurred_at=utc_now(), event_type=EventType.INTERACTION_RESPONSE,
                    source=root.source, actor=root.actor, session=root.session,
                    direct_user_interaction=True, reply_target=root.reply_target,
                    payload=InteractionResponsePayload(run_id=record.state.run_id,
                        interaction_id=pending.interaction_id, interaction_kind=pending.kind,
                        content=content, decision=decision),
                    metadata={"framework_mutation_fingerprint": fingerprint},
                )
                submitted = self._submit(event)
                result = submitted.model_dump(mode="json")
                if not submitted.accepted:
                    return result
                if submitted.confirmation_authorization is not None and submitted.confirmation_authorization.value == "denied":
                    raise ValueError("framework.interaction_forbidden")
            else:
                state = self.application.runtime.cancel_run(record.state.run_id, reason="framework_user_cancelled")
                result = {"run_id": str(state.run_id), "status": state.status.value, "accepted": True}
            self.history.record_framework_mutation(**receipt_scope, fingerprint=fingerprint, result=result)
            return result

    def _feedback(self, result) -> None:
        response = result.response
        address = response.reply_target.address
        record = self.application.runtime.get_run_record(response.run_id)
        origin = record.root_event
        if (record.state.run_id != response.run_id
                or origin.source.adapter != FRAMEWORK_ADAPTER
                or origin.source.instance_id != response.reply_target.instance_id
                or origin.reply_target != response.reply_target
                or origin.session.session_id != address.get("session_id")
                or origin.execution is None):
            raise ValueError("framework.delivery_context_invalid")
        self.application.runtime.submit_event(InboundEvent(
            deduplication_key=f"framework-feedback:{response.response_id}",
            occurred_at=utc_now(),
            event_type=EventType.SYSTEM_EVENT,
            source=SourceContext(adapter="beichen_internal", instance_id=response.reply_target.instance_id,
                                 module_id=FRAMEWORK_CONNECTOR_ID),
            actor=ActorReference(kind=ActorKind.SERVICE, external_id=FRAMEWORK_CONNECTOR_ID,
                                 display_name="Framework delivery"),
            session=SessionContext(session_id=address["session_id"], scope=SessionScope.INTERNAL),
            execution=origin.execution.model_copy(deep=True),
            payload=SystemEventPayload(
                event_name=FRAMEWORK_FEEDBACK_EVENT,
                content=[TextContentPart(text="易辰框架消息未确认送达。这是系统投递反馈，不是用户消息。"
                                             "可能已送达时不要自动重发；必要时联系核心管理员报修。")],
                data={"response_id": response.response_id, "run_id": response.run_id,
                      "status": result.status.value, "error_code": result.error_code,
                      "workspace_id": response.reply_target.instance_id,
                      "conversation_id": address["conversation_id"]},
            ),
            metadata={"trusted_internal_event": True},
        ))


def _consumer(workspace_id: str) -> str:
    return f"framework:{workspace_id}"


def _pdi_consumer(workspace_id: str, device_id: str) -> str:
    return f"framework:pdi.desktop.v1:{workspace_id}:{device_id}"


def _keys(payload: dict, allowed: set[str], *, required: set[str] = frozenset()) -> None:
    if not isinstance(payload, dict) or set(payload) - allowed or required - set(payload):
        raise ValueError("framework.request_invalid")


def _hex(value: Any, length: int) -> str:
    if not isinstance(value, str) or len(value) != length or any(char not in "0123456789abcdef" for char in value):
        raise ValueError("framework.scope_invalid")
    return value


def _response_target(response, workspace_id: str) -> dict:
    target = response.reply_target.address
    _delivery_target(target, workspace_id)
    return target


def _internal_framework_account(event) -> str:
    """Keep Server run authority on member32, never on the public creator64."""
    target = event.reply_target
    if target is None or target.address.get("transport") != "server" or len(event.actor.external_id) == 32:
        return event.actor.external_id
    standard = event.metadata.get("standard_information")
    if not isinstance(standard, dict):
        raise ValueError("framework.run_scope_invalid")
    try:
        from .connectors.framework import native_server_origin_from_value
        origin = native_server_origin_from_value(standard["metadata"]["authenticated_server_origin"])
        source, actor, standard_target = standard["source"], standard["actor"], standard["target"]
        address = target.address
        account = (origin.verified_native_owner.native_principal_id if origin.version == 1
                   else origin.verified_native_owner.person_id)
        conversation = address["conversation_id"]
        kind = address["scope"]
        expected_source = f"{origin.workspace_id}:{origin.actor_ref}:"
        if (target.adapter != FRAMEWORK_ADAPTER or target.instance_id != origin.workspace_id
                or event.source.adapter != FRAMEWORK_ADAPTER or event.source.module_id != FRAMEWORK_CONNECTOR_ID
                or event.source.instance_id != origin.workspace_id
                or event.actor.kind.value != "user" or event.actor.external_id != account
                or standard["connector_id"] != FRAMEWORK_CONNECTOR_ID
                or source["platform"] != FRAMEWORK_ADAPTER or source["channel"] != "server"
                or source["external_event_id"] != event.source.external_event_id
                or not str(event.source.external_event_id).startswith(expected_source)
                or actor["kind"] != "user" or actor["external_id"] != account
                or standard_target["target_id"] != conversation
                or standard_target["kind"] != ("group_session" if kind == "group" else "direct_session")
                or kind not in {"direct", "group"}
                or event.session.session_id != f"framework:{origin.workspace_id}:{kind}:{conversation}"
                or any(address[key] != value or standard_target["address"][key] != value for key, value in {
                    "workspace_id": origin.workspace_id, "transport": "server", "account_id": account,
                    "conversation_id": conversation, "scope": kind,
                }.items())):
            raise ValueError("framework.run_scope_invalid")
    except (KeyError, TypeError, AttributeError, ValueError) as error:
        raise ValueError("framework.run_scope_invalid") from error
    return origin.actor_ref


def _delivery_target(target: dict, workspace_id: str) -> None:
    if (target.get("workspace_id") != workspace_id
            or target.get("transport") not in {"server", "personal"}):
        raise ValueError("framework.delivery_scope_invalid")
    if target["transport"] == "personal":
        account = _hex(target.get("account_id"), 64)
        _managed_personal_selector(account, target.get("conversation_id"))
    else:
        _hex(target.get("conversation_id"), 32)


def _managed_personal_selector(account: str, conversation: Any) -> bool:
    if conversation == account:
        _hex(conversation, 64)
        return False
    if not isinstance(conversation, str) or len(conversation) != 32:
        raise ValueError("framework.history_scope_invalid")
    _hex(conversation, 32)
    return True


def _has_live_response_body(response) -> bool:
    return response.kind != HubResponseKind.ERROR and not any(
        isinstance(item, ResponseErrorItem) for item in response.items
    ) and (has_media(response) or any(
        isinstance(item, ResponseTextItem) and item.text.strip()
        or bool(interaction_question_text(item)) for item in response.items))


def _response_parts(response, *, include_questions: bool = True) -> list[dict]:
    if not has_media(response):
        text = _response_text(response, include_questions=include_questions)
        return _text_parts(text) if text else []
    content, sources = content_bundle(response, response.response_id, include_questions=include_questions)
    metadata = getattr(response.reply_target, "metadata", {})
    guest_media = _NATIVE_GUEST_MEDIA in metadata
    if guest_media and (type(metadata[_NATIVE_GUEST_MEDIA]) is not int or metadata[_NATIVE_GUEST_MEDIA] != 1
                        or response.reply_target.adapter != FRAMEWORK_ADAPTER
                        or response.reply_target.address.get("transport") != "server" or PDI_ROUTE_KEY in metadata):
        raise ValueError("framework.guest_media_scope_invalid")
    if response.reply_target.address.get("transport") != "personal" and not guest_media:
        return [{"ordinal": 0, "text": legacy_body(content),
                 "content": content, "media_sources": sources}]
    # Local framework history retains its established bounded rows. All rows
    # still belong to this response and use the existing receipt frontier.
    result, group = [], []

    def append_group() -> None:
        value = {"version": 1, "parts": list(group)}
        media_ids = {part["attachment"]["media_ref"]["media_id"]
                     for part in group if part["kind"] == "attachment"}
        result.append({"ordinal": len(result), "text": legacy_body(value), "content": value,
                       "media_sources": [source for source in sources
                                         if source["media_ref"]["media_id"] in media_ids]})
        group.clear()

    for part in content["parts"]:
        chunks = ([{**part, "text": chunk,
                    "part_id": part["part_id"] + f"_{ordinal}"}
                   for ordinal, chunk in enumerate(_media_text_chunks(part["text"]))]
                  if part["kind"] == "text" and part["text"]
                  else [part])
        for chunk in chunks:
            candidate = legacy_body({"parts": [*group, chunk]})
            if group and (len(candidate.encode("utf-16-le")) // 2 > 4000
                          or guest_media and not _guest_media_part_fits(response, [*group, chunk], len(result))):
                append_group()
            if guest_media and not _guest_media_part_fits(response, [*group, chunk], len(result)):
                raise ValueError("framework.guest_media_projection_too_large")
            group.append(chunk)
    if group:
        append_group()
    return result


def _guest_publication_parts(parts: list[dict], *, split_text: bool) -> list[dict] | None:
    if not 2 <= len(parts) <= 40:
        return None
    selected = []
    for part in parts:
        if len(part["text"].encode("utf-16-le")) // 2 <= 4000:
            selected.append({**part, "ordinal": len(selected)})
        elif split_text and "content" not in part:
            # Legacy text counts code points. The new V1 wire body counts UTF-16.
            for chunk in _media_text_chunks(part["text"]):
                selected.append({"ordinal": len(selected), "text": chunk})
        else:
            return None
    if len(selected) > 40 or any(not part["text"].strip() for part in selected):
        return None
    return selected


def _outbox_response_parts(response, prepared: dict, *, include_questions: bool) -> list[dict]:
    parts = _response_parts(response, include_questions=include_questions)
    if prepared.get(_GUEST_PUBLICATION_PARTS_V1) is not True:
        return parts
    selected = _guest_publication_parts(parts, split_text=True)
    if selected is None or len(selected) != prepared.get("framework_segment_count"):
        raise ValueError("framework.guest_publication_parts_invalid")
    return selected


def _guest_media_part_fits(response, parts: list[dict], ordinal: int) -> bool:
    # Same public arguments as the existing Windows guest publisher, including
    # its injected mutation ID. No source path is part of this wire budget.
    content = {"version": 1, "parts": parts}
    arguments = {"version": 1, "mutation_id": "0" * 32, "source_workspace_id": "0" * 32,
                 "actor_id": "0" * 32, "conversation_id": response.reply_target.address["conversation_id"],
                 "publication_id": _part_id(response.response_id, ordinal, 2),
                 "text": legacy_body(content), "content": content}
    return len(json.dumps(arguments, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")) <= _GUEST_MEDIA_ARGUMENT_BYTES


def _media_text_chunks(text: str):
    start, used = 0, 0
    for index, char in enumerate(text):
        units = 2 if ord(char) > 0xFFFF else 1
        if used + units > 4000:
            yield text[start:index]
            start, used = index, 0
        used += units
    if start < len(text):
        yield text[start:]


def _response_text(response, *, include_questions: bool = True) -> str:
    parts = []
    for item in response.items:
        if isinstance(item, ResponseTextItem):
            parts.append(item.text)
        elif isinstance(item, ResponseErrorItem):
            from .sidecar_application import _public_conversation_error_failure
            code, _ = _public_conversation_error_failure(item)
            parts.append(f"本次对话失败（{code}）")
        elif isinstance(item, (ResponseInputRequestItem, ResponseConfirmationRequestItem)):
            if not include_questions:
                continue
            question = interaction_question_text(item)
            if question is not None and not contains_interaction_question("\n".join(parts), question):
                parts.append(question)
        elif isinstance(item, ResponseStatusItem):
            continue
        else:
            raise ValueError("framework.response_type_unsupported")
    text = "\n".join(parts)
    if not text and response.kind != HubResponseKind.INTERACTION:
        raise ValueError("framework.response_text_invalid")
    return text


def _outbound_text_parts(intent) -> list[dict]:
    # Claim and settlement must count the same parts, including the mention.
    text = intent.text
    name = intent.mention_target
    if name is not None and not framework_mentions_display_name(text, name):
        text = f"@{name} {text}"
    return _text_parts(text)


def _text_parts(text: str) -> list[dict]:
    if not isinstance(text, str) or not text:
        raise ValueError("framework.response_text_invalid")
    # These are the established server-message bounds, not a limit on the logical response.
    parts = []
    start = 0
    while start < len(text):
        end = min(start + 4000, len(text))
        while len(text[start:end].encode("utf-8")) > 16000:
            end -= 1
        parts.append({"ordinal": len(parts), "text": text[start:end]})
        start = end
    return parts


def _part_id(response_id: str, ordinal: int, count: int) -> str:
    return response_id if count == 1 else f"{response_id}:part:{ordinal}"


def _public_delivery_error(code: str | None) -> str:
    if code in {
        "framework.response_type_unsupported", "framework.response_text_invalid",
        "framework.history_write_failed", "framework.delivery_failed", "framework.publication_uncertain",
        "beichen.framework_publish_rejected", "beichen.framework_publish_failed",
        "response_lease_expired_after_publication_started", "response_retry_disallowed_after_publication_started",
        "beichen.memes.channel_disabled",
    }:
        return code
    return "framework.delivery_failed"


def _compressed_avatar(value: str | None) -> str | None:
    if value is None:
        return None
    if len(value) > 2_000_000 or not value.startswith("data:image/") or ";base64," not in value:
        raise ValueError("framework.avatar_invalid")
    data = base64.b64decode(value.split(";base64,", 1)[1], validate=True)
    with Image.open(io.BytesIO(data)) as source:
        if source.width * source.height > 16_000_000:
            raise ValueError("framework.avatar_too_large")
        avatar = ImageOps.exif_transpose(source).convert("RGBA")
        avatar.thumbnail((128, 128))
        background = Image.new("RGB", avatar.size, "white")
        background.paste(avatar, mask=avatar.getchannel("A"))
        output = io.BytesIO()
        background.save(output, format="JPEG", quality=75, optimize=True)
    result = "data:image/jpeg;base64," + base64.b64encode(output.getvalue()).decode("ascii")
    if len(result) > 32768:
        raise ValueError("framework.avatar_too_large")
    return result
