import { ArrowDown, ArrowUp } from "lucide-react";
import { memo, type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { InteractiveAttachmentRuntime, InteractiveAttachmentSelectionSource } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveVoiceRuntime } from "../../platform/interactive-voice-runtime.js";
import { useInteractiveVoice } from "../../speech/use-interactive-voice.js";
import { voiceAbort, voiceDelay } from "../../speech/interactive-voice-client.js";
import { workbenchVoiceError } from "../../speech/workbench-voice-status-text.js";
import {
  checkedInteractiveReceipt, interactiveScopeOf, type InteractiveAgent, type InteractiveApproval, type InteractiveConversationRuntime,
  type InteractiveSession as Session, type InteractiveSummaryBoundary, type InteractiveTurn, type InteractiveTurnCommand, type InteractiveTurnReceipt,
} from "../../platform/interactive-conversation-runtime.js";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import { resolveWorkbenchModel } from "./conversation-model-picker.js";
import { InteractiveConversationComposer, type InteractiveConversationInput } from "./interactive-conversation-composer.js";
import { useInteractiveModelCatalog } from "./use-interactive-model-catalog.js";
import { InteractiveApprovalCard, type ApprovalDisplayLanguage } from "./interactive-approval-card.js";
import { InteractiveContextIndicator } from "./interactive-context-indicator.js";
import { interactiveContextMetrics } from "./interactive-context-metrics.js";
import { interactiveAgentToolRef } from "./interactive-agents.js";
import { interactiveAttachmentActions } from "./interactive-attachment-actions.js";
import { createInteractiveEventReader, interactiveReadRevoked } from "./interactive-event-reader.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import { interactiveMessageWindow, interactiveMessageWindowSize, interactiveRecordWindow } from "./interactive-message-window.js";
import { InteractiveActiveTools, InteractiveMessages, InteractiveTurnActivity } from "./interactive-messages.js";
import { InteractiveMessageActions, useInteractiveSummaryVoice } from "./interactive-message-actions.js";
import { interactiveCompletedRounds, interactiveRoundWindow, type InteractiveCompletedRound } from "./interactive-rounds.js";
import { interactiveOriginalFileRead, useInteractiveDeliveredAttachments, useInteractiveOriginalOutputs } from "./interactive-original-outputs.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { InteractiveQueuePanel } from "./interactive-queue.js";
import { PrivateComposerRecordTooLarge } from "./private-composer.js";
import { emptyInteractiveAttachments, interactiveApprovalClosure, interactiveErrorCode, interactiveMutationRefusalReason, interactiveMutationUnconfirmed,
  type InteractiveApprovalDecisionState, type InteractivePendingTurn, type InteractiveSessionState } from "./interactive-session-state.js";
import { displayInteractiveRows, emptyInteractiveTranscript, hasInteractiveWork, hasNoInteractiveReceiptAtTail, interactiveApprovalKey, interactiveStopTarget, interactiveTurnKey, isInteractiveTurnActive, type InteractiveApprovalRow, type InteractiveTranscript } from "./interactive-transcript.js";

const SessionMessages = memo(InteractiveMessages);
const nativeOriginalAccess = { read: interactiveOriginalFileRead };
type SendStatusCheck = Readonly<{
  pending: InteractivePendingTurn;
  status: "reading_receipt" | "reading_events" | "receipt_unavailable" | "no_receipt";
}>;

function turnRejection(command: InteractiveTurnCommand, cause: unknown): string | null {
  const code = interactiveErrorCode(cause);
  if (code.startsWith("llm.interactive.attachment_")) {
    if ((command.action !== "start" && command.action !== "queue") || !command.request.attachment_ids?.length) return null;
    switch (code) {
      case "llm.interactive.attachment_model_unsupported": return "当前模型不支持所选附件，消息未发送。可更换模型或移除附件，草稿已保留。";
      case "llm.interactive.attachment_media_unsupported": return "所选附件的格式或内容不支持作为模型输入，消息未发送。可更换或移除附件，草稿已保留。";
      case "llm.interactive.attachment_too_large": return "所选文本附件超过模型输入大小限制，消息未发送。可减少附件，草稿已保留。";
      case "llm.interactive.attachment_unavailable": return "所选附件不可用，消息未发送。可移除或重新选择附件，草稿已保留。";
      default: return null;
    }
  }
  const reason = interactiveMutationRefusalReason(cause);
  if (reason === null) return null;
  if (command.action === "start" || command.action === "steer") return `${reason}，消息未发送，草稿已保留。`;
  if (command.action === "queue") return `${reason}，消息未加入队列，草稿已保留。`;
  return `${reason}，本次操作未接纳。`;
}

function reconcileTurn(state: InteractiveSessionState, transcript: InteractiveTranscript) {
  state.update((draft) => {
    let next = draft;
    for (const field of ["pending", "stop", "compaction"] as const) {
      const pending = draft[field];
      if (pending === null || pending.state === "preparing") continue;
      const receipt = transcript.receipts.get(pending.command.request.request_id);
      if (receipt === undefined) continue;
      try {
        checkedInteractiveReceipt(pending.command, receipt);
        if (field === "compaction" && pending.state === "submitting") {
          // The original IPC reply can outlive this view; admission alone does not end compaction.
          const turn = transcript.turns.get(interactiveTurnKey(receipt));
          if (turn === undefined || turn.state === "queued" || isInteractiveTurnActive(turn)) continue;
        }
        next = { ...next, [field]: null, ...(field === "pending" ? clearSubmittedDraft(draft, pending) : {}),
          queueReceiptRevision: queueRevision(draft.queueReceiptRevision, receipt), error: null };
      } catch {
        next = { ...next, error: "请求回执与原操作不一致，不能确认结果。" };
      }
    }
    return next;
  });
}

function confirmReadReceipt(state: InteractiveSessionState, field: "pending" | "compaction", pending: InteractivePendingTurn, receipt: unknown) {
  const verified = checkedInteractiveReceipt(pending.command, receipt);
  state.update((current) => current[field] !== pending ? current :
    { ...current, ...(field === "pending" ? clearSubmittedDraft(current, pending) : {}),
      queueReceiptRevision: queueRevision(current.queueReceiptRevision, verified),
      [field]: field === "compaction" ? { ...pending, state: "accepted" } : null, error: null });
}

function queueRevision(before: number, receipt: InteractiveTurnReceipt): number {
  return receipt.action === "queue" && receipt.revision !== undefined ? Math.max(before, receipt.revision) : before;
}

function clearSubmittedDraft(draft: ReturnType<InteractiveSessionState["read"]>, pending: InteractivePendingTurn) {
  const { request } = pending.command;
  const ids = "attachment_ids" in request ? request.attachment_ids ?? [] : [];
  return {
    ...(draft.revision === pending.draftRevision ? { text: "" } : {}),
    ...(ids.length === 0 ? {} : { attachments: { ...draft.attachments, items: draft.attachments.items.filter((item) => !ids.includes(item.id)) } }),
  };
}

export function InteractiveSession({ session, runtime, state, active, onChangePermission, onAgentActivity, onSiblingCreated,
  attachmentRuntime, onOpenAttachment, voiceRuntime, onInspectorProjection, agents, onOpenAgents, userAvatar, onBranch, branchPending,
  branchDisabledReason, approvalLanguage = "zh", directoryWriteLocked = false }: Readonly<{
  session: Session; runtime: InteractiveConversationRuntime; state: InteractiveSessionState; active: boolean;
  onChangePermission?: () => void;
  onAgentActivity?: (revision: number) => void;
  onSiblingCreated?: (sequence: number) => void;
  attachmentRuntime?: InteractiveAttachmentRuntime;
  voiceRuntime?: InteractiveVoiceRuntime;
  onOpenAttachment?: (id: string) => void;
  onInspectorProjection?: (projection: InteractiveInspectorProjection | null) => void;
  agents?: readonly InteractiveAgent[];
  onOpenAgents?: () => void;
  userAvatar?: ReactNode;
  onBranch?: (boundary: InteractiveSummaryBoundary) => void;
  branchPending?: boolean;
  branchDisabledReason?: string;
  approvalLanguage?: ApprovalDisplayLanguage;
  directoryWriteLocked?: boolean;
}>) {
  const scope = useMemo(() => interactiveScopeOf(session), [session.project_id, session.session.conversation_id]);
  const draft = useSyncExternalStore(state.subscribe, state.read, state.read);
  const [transcript, setTranscript] = useState(emptyInteractiveTranscript);
  const [readError, setReadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [validating, setValidating] = useState(false);
  const [sendStatusCheck, renderSendStatusCheck] = useState<SendStatusCheck | null>(null);
  const currentSendStatusCheck = useRef<SendStatusCheck | null>(null);
  const setSendStatusCheck = useCallback((check: SendStatusCheck | null) => {
    if (currentSendStatusCheck.current === check) return;
    currentSendStatusCheck.current = check;
    renderSendStatusCheck(check);
  }, []);
  const [documentVisible, setDocumentVisible] = useState(() => typeof document !== "undefined" && document.visibilityState !== "hidden");
  const [visibilityCheck, setVisibilityCheck] = useState(0);
  const latest = useRef(transcript);
  const mount = useRef(false);
  useLayoutEffect(() => { mount.current = true; return () => { mount.current = false; }; }, []);
  const writableState = useRef<InteractiveSessionState | null>(null);
  useLayoutEffect(() => {
    writableState.current = active && session.state === "open" && session.capabilities.send && !directoryWriteLocked ? state : null;
    return () => { writableState.current = null; };
  }, [active, session.state, session.capabilities.send, state, directoryWriteLocked]);
  const reader = useRef<ReturnType<typeof createInteractiveEventReader> | null>(null);
  const terminalEventIds = useRef(new WeakMap<InteractiveTurn, string>());
  const reloadEvents = useCallback(() => reader.current?.refresh(), []);
  const seenQueueRevision = useRef(draft.queueReceiptRevision);
  const messages = useRef<HTMLDivElement>(null);
  const attachmentDropTarget = useRef<HTMLElement>(null);
  const followTail = useRef(true);
  const activityToPublish = useRef(0);
  const siblingToPublish = useRef(0);
  const [viewEnd, setViewEnd] = useState<number | null>(null);
  const [recordRequest, setRecordRequest] = useState<{ key: string } | null>(null);
  const consumedRecord = useRef<typeof recordRequest>(null);
  const returnToTail = useRef(false);
  const notifyAgentActivity = useRef(onAgentActivity);
  notifyAgentActivity.current = onAgentActivity;
  const notifySiblingCreated = useRef(onSiblingCreated);
  notifySiblingCreated.current = onSiblingCreated;
  const rounds = useMemo(() => interactiveCompletedRounds(transcript.rows, transcript.turns, transcript.receipts),
    [transcript.rows, transcript.turns, transcript.receipts]);
  const { start, end } = interactiveRoundWindow(interactiveMessageWindow(transcript.rows.length, viewEnd), rounds);
  const displayedRows = useMemo(() => displayInteractiveRows(transcript, start, end, viewEnd === null),
    [transcript.rows, transcript.rowIndexes, transcript.live, transcript.hasMore, transcript.tailIncomplete, transcript.turns, start, end, viewEnd]);
  const visible = active && documentVisible;
  const readModels = useCallback(() => runtime.modelOptions(scope), [runtime, scope]);
  const accessRevoked = readError !== null && interactiveReadRevoked(readError);
  const { catalog, message: catalogMessage, retry: retryCatalog } = useInteractiveModelCatalog(visible && !accessRevoked, readModels, visibilityCheck);
  const modelNames = useMemo(() => new Map(catalog?.models.map((model) => [model.modelRef, model.displayName])), [catalog]);

  useEffect(() => {
    setSendStatusCheck(null);
    if (!active) return;
    let readFailed = false;
    let hasConfirmedTail = false;
    const eventReader = createInteractiveEventReader({
      runtime: { async readEvents(...args) {
        const page = await runtime.readEvents(...args);
        // The transcript only keeps the turn objects from pages it accepts.
        for (const event of page.events) {
          if (event.kind === "turn.state" && event.payload.final_item_id !== undefined) {
            terminalEventIds.current.set(event.payload, event.eventId);
          }
        }
        return page;
      } }, scope, read: () => latest.current,
      onStart() {
        // Keep the last confirmed layout while revalidating the same session.
        // Only a first read is a loading view; neither path admits a mutation.
        if (!hasConfirmedTail) setLoading(true);
        setValidating(true);
        if (currentSendStatusCheck.current?.status === "no_receipt") setSendStatusCheck(null);
      },
      onBatch(next, activity, sibling) {
        if (session.capabilities.send && session.state === "open") state.openPrivate();
        readFailed = false;
        setReadError(null);
        latest.current = next;
        setTranscript(next);
        reconcileTurn(state, next);
        const check = currentSendStatusCheck.current;
        if (check !== null) {
          if (check.pending !== state.read()[check.pending.command.action === "interrupt" ? "stop" : "pending"] || next.tailIncomplete || document.hidden ||
              next.receipts.has(check.pending.command.request.request_id)) setSendStatusCheck(null);
          else if (check.status === "reading_events" && !next.hasMore) setSendStatusCheck({ ...check, status: "no_receipt" });
        }
        activityToPublish.current = Math.max(activity, activityToPublish.current);
        siblingToPublish.current = Math.max(sibling, siblingToPublish.current);
        if (!next.hasMore && !next.tailIncomplete && document.visibilityState !== "hidden") {
          hasConfirmedTail = true;
          if (activityToPublish.current > 0) notifyAgentActivity.current?.(activityToPublish.current);
          if (siblingToPublish.current > 0) notifySiblingCreated.current?.(siblingToPublish.current);
          activityToPublish.current = 0;
          siblingToPublish.current = 0;
        }
        setLoading(next.hasMore);
        if (!next.hasMore) setValidating(false);
      },
      onError(code) {
        readFailed = true;
        setSendStatusCheck(null);
        if (interactiveReadRevoked(code)) {
          state.revokePrivate();
          activityToPublish.current = 0;
          siblingToPublish.current = 0;
          latest.current = emptyInteractiveTranscript();
          setTranscript(latest.current);
          setViewEnd(null);
          setRecordRequest(null);
          followTail.current = true;
          state.update((current) => ({ ...current, attachments: emptyInteractiveAttachments() }));
        }
        setReadError(code);
        setLoading(false);
        setValidating(false);
      },
    });
    reader.current = eventReader;
    let readerVisible = document.visibilityState !== "hidden";
    let resumeTimer: number | undefined;
    const resume = (event: Event) => {
      window.clearTimeout(resumeTimer);
      if (document.visibilityState === "hidden") {
        readerVisible = false;
        setDocumentVisible(false);
        setSendStatusCheck(null);
        eventReader.setVisible(false);
        return;
      }
      resumeTimer = window.setTimeout(() => {
        if (document.visibilityState === "hidden") return;
        // A foreground window can regain focus under the pointer. Its existing
        // active-turn reader already follows approvals; don't disable a button mid-click.
        const current = latest.current;
        if (event.type === "focus" && readerVisible && !current.hasMore && !current.tailIncomplete &&
            hasInteractiveWork(current) && !readFailed) return;
        setDocumentVisible(true);
        setVisibilityCheck((value) => value + 1);
        if (readerVisible) eventReader.refresh();
        else eventReader.setVisible(true);
        readerVisible = true;
      }, 0);
    };
    document.addEventListener("visibilitychange", resume);
    window.addEventListener("focus", resume);
    setDocumentVisible(readerVisible);
    eventReader.setVisible(readerVisible);
    return () => {
      window.clearTimeout(resumeTimer);
      document.removeEventListener("visibilitychange", resume);
      window.removeEventListener("focus", resume);
      eventReader.close();
      reader.current = null;
    };
  }, [active, runtime, scope, state, session.capabilities.send, session.state, setSendStatusCheck]);

  useEffect(() => {
    if (!session.capabilities.send || session.state !== "open") state.revokePrivate();
  }, [state, session.capabilities.send, session.state]);

  useEffect(() => {
    if (!visible) return;
    const draft = state.read();
    const field = draft.compaction?.state === "unknown" ? "compaction" : "pending";
    const pending = draft[field];
    if (pending?.state !== "unknown") return;
    let live = true;
    // Returning to a conversation only looks up an existing receipt; it never resubmits the operation.
    void (async () => {
      try {
        const id = pending.command.request.request_id;
        const receipt = pending.command.action === "queue" ? await runtime.queue?.readReceipt(scope, id)
          : pending.command.action === "context.compact" ? await runtime.readCompactionReceipt?.(scope, id) : undefined;
        if (!live || receipt == null) return;
        confirmReadReceipt(state, field, pending, receipt);
        if (field === "compaction") reloadEvents();
      } catch {
        if (live) state.update((current) => current[field] !== pending ? current : { ...current, error: "原操作回执暂未确认。" });
      }
    })();
    return () => { live = false; };
  }, [visible, visibilityCheck, runtime, scope, state, reloadEvents, draft.pending, draft.compaction]);

  // Hydration can complete after the initial transcript read. Reconcile the
  // original request against receipts already in memory, without sending it.
  useEffect(() => {
    if (draft.pending?.state === "unknown") reconcileTurn(state, latest.current);
  }, [draft.pending, state]);

  useEffect(() => {
    if (seenQueueRevision.current === draft.queueReceiptRevision) return;
    seenQueueRevision.current = draft.queueReceiptRevision;
    reloadEvents();
  }, [draft.queueReceiptRevision, reloadEvents]);

  useLayoutEffect(() => {
    const surface = messages.current;
    if (surface === null) return;
    if (recordRequest !== null && consumedRecord.current !== recordRequest) {
      consumedRecord.current = recordRequest;
      const row = surface.querySelector<HTMLElement>('[data-interactive-record="' + CSS.escape(recordRequest.key) + '"]');
      if (row) {
        const disclosure = row.closest("details");
        if (disclosure) disclosure.open = true;
        row.focus({ preventScroll: true });
        row.scrollIntoView({ block: "nearest", inline: "nearest" });
        return;
      }
    }
    if (viewEnd === null && (followTail.current || returnToTail.current)) {
      surface.scrollTop = surface.scrollHeight;
      returnToTail.current = false;
    }
  }, [displayedRows, recordRequest, transcript.turns, viewEnd]);

  const turns = useMemo(() => [...transcript.turns.values()], [transcript.turns]);
  const activeTurns = useMemo(() => turns.filter(isInteractiveTurnActive), [turns]);
  const turn = activeTurns.length === 1 ? activeTurns[0] : undefined;
  const stopTarget = useMemo(() => interactiveStopTarget(transcript), [transcript.turns, transcript.queue]);
  const status = turn ?? turns.at(-1);
  const physicallyIdle = useMemo(() => !hasInteractiveWork(transcript, false), [transcript.queue, transcript.turns, transcript.receipts]);
  const continuing = physicallyIdle && transcript.canContinue && status?.state !== "unknown";
  const working = useMemo(() => hasInteractiveWork(transcript, !continuing), [continuing, transcript.queue, transcript.turns, transcript.receipts]);
  const queueIdle = useMemo(() => !hasInteractiveWork(transcript, false), [transcript.queue, transcript.turns, transcript.receipts]);
  const manualCompaction = useMemo(() => [...transcript.receipts.values()].some((receipt) => {
    if (receipt.action !== "context.compact") return false;
    const admitted = transcript.turns.get(interactiveTurnKey(receipt));
    return admitted === undefined || admitted.state === "queued" || isInteractiveTurnActive(admitted);
  }), [transcript.receipts, transcript.turns]);
  const canSteer = !manualCompaction && turn !== undefined && turn.state !== "cancelling";
  const sendAction = working ? draft.followup === "steer" && canSteer ? "steer" : "queue" : "start";
  const tailReady = visible && !loading && !validating && readError === null && !transcript.hasMore && !transcript.tailIncomplete &&
    (transcript.queue?.revision ?? 0) >= draft.queueReceiptRevision;
  const allowed = tailReady && session.capabilities.send && session.state === "open";
  const canWrite = allowed && !directoryWriteLocked;
  const attachmentLocked = draft.attachments.operationId !== null || draft.attachments.pending !== null;
  const canSend = canWrite && draft.privateStatus === "ready" && !manualCompaction && activeTurns.length < 2 && draft.pending === null && draft.queueMutation === null && draft.compaction === null &&
    !attachmentLocked && (sendAction === "steer" || catalog !== null);
  const files = attachmentRuntime === undefined ? null : interactiveAttachmentActions(attachmentRuntime, scope, state, canWrite);
  const stopAccepted = useMemo(() => stopTarget !== undefined && [...transcript.receipts.values()].some((receipt) =>
    receipt.action === "interrupt" && interactiveTurnKey(receipt) === interactiveTurnKey(stopTarget)), [transcript.receipts, stopTarget]);
  const canStop = allowed && stopTarget !== undefined && stopTarget.state !== "cancelling" && !stopAccepted && draft.stop === null;
  const hasFinalReply = useMemo(() => status?.state === "completed" && transcript.rows.some((row) =>
    row.kind === "message" && row.message.role === "assistant" && (row.message.channel === undefined || row.message.channel === "final_answer")
    && row.message.complete && status.final_item_id !== undefined && row.message.item_id === status.final_item_id
    && interactiveTurnKey(row.message) === interactiveTurnKey(status)), [status, transcript.rows]);
  const compactModel = resolveWorkbenchModel(draft.choice, catalog);
  const canCompact = runtime.readCompactionReceipt !== undefined && canWrite && !working && !continuing && draft.pending === null && draft.firstSend === null &&
    draft.compaction === null && draft.queueMutation === null && draft.stop === null && !attachmentLocked && compactModel !== null;
  const compactAction = useRef(compact);
  compactAction.current = compact;
  const invokeCompact = useCallback(() => compactAction.current(), []);
  const openRecord = useCallback((key: string) => {
    const { rows, rowIndexes } = latest.current;
    const index = rowIndexes.get(key);
    if (index === undefined || messages.current === null || document.visibilityState === "hidden") return false;
    followTail.current = false;
    returnToTail.current = false;
    setViewEnd((current) => {
      const { start, end } = interactiveMessageWindow(rows.length, current);
      return index >= start && index < end ? current : interactiveRecordWindow(rows.length, index);
    });
    setRecordRequest({ key });
    return true;
  }, []);
  const currentTools = useMemo(() => [...transcript.activeTools.values()].filter((row) => {
    const index = transcript.rowIndexes.get(row.key);
    return row.tool.descriptor_ref !== interactiveAgentToolRef && index !== undefined && (index < start || index >= end);
  }), [end, start, transcript.activeTools, transcript.rowIndexes]);
  function showWindow(next: number | null) {
    setRecordRequest(null);
    followTail.current = next === null;
    returnToTail.current = next === null;
    setViewEnd(next);
    if (messages.current !== null) {
      if (next === null && viewEnd === null) {
        messages.current.scrollTop = messages.current.scrollHeight;
        returnToTail.current = false;
      }
      if (next !== null) messages.current.scrollTop = 0;
    }
  }
  const readIncomplete = loading || readError !== null || transcript.hasMore || transcript.tailIncomplete;
  const outputRevision = `${session.owner_epoch}/${session.revision}/${visibilityCheck}`;
  const renderOriginals = useInteractiveOriginalOutputs(
    visible && !readIncomplete && !session.logical_project ? runtime.originalOutputs : undefined, scope, displayedRows, transcript.turns,
    outputRevision, attachmentRuntime === undefined ? undefined : nativeOriginalAccess);
  const renderDeliveries = useInteractiveDeliveredAttachments(
    visible && !readIncomplete ? attachmentRuntime : undefined, scope, displayedRows, transcript.turns, terminalEventIds.current,
    `${outputRevision}/${draft.attachments.revision}`);
  const liveStatus = visible && !readIncomplete && viewEnd === null && status !== undefined &&
    (status.state === "queued" || isInteractiveTurnActive(status) || status.state === "completed" && (!hasFinalReply && status.code !== null))
    ? status : undefined;
  const coverage = readError !== null ? "unavailable" : transcript.hasMore || transcript.tailIncomplete || !visible ? "partial" : loading ? "loading" : "current";
  const { context, usage, timing, toolNames, requestDurations, inspectorIncomplete } = transcript;
  const contextMetrics = useMemo(() => interactiveContextMetrics(context, usage.values()), [context, usage]);
  const contextModel = resolveWorkbenchModel(draft.choice, catalog)?.model;
  const channelCapacity = contextModel?.capacity;
  const plan = status === undefined ? undefined : transcript.plans.get(interactiveTurnKey(status));
  useLayoutEffect(() => {
    if (!active || onInspectorProjection === undefined) return;
    onInspectorProjection({ coverage, turns: transcript.turns, usage, timing, toolNames, openRecord, contextMetrics, requestDurations, inspectorIncomplete,
      ...(context === undefined ? {} : { context }),
      ...(plan === undefined ? {} : { plan }),
      ...(runtime.readCompactionReceipt === undefined ? {} : { compact: { allowed: canCompact, invoke: invokeCompact } }) });
  }, [active, canCompact, context, contextMetrics, coverage, inspectorIncomplete, invokeCompact, onInspectorProjection, openRecord, plan, requestDurations,
    runtime.readCompactionReceipt, timing, toolNames, transcript.turns, usage]);
  useLayoutEffect(() => () => onInspectorProjection?.(null), [onInspectorProjection]);
  const canDictate = canSend && !working && draft.firstSend === null && draft.attachments.items.length === 0;
  const voice = useInteractiveVoice({
    ...(voiceRuntime === undefined ? {} : { runtime: voiceRuntime }), scope, ownerEpoch: session.owner_epoch,
    active: active && session.capabilities.send && session.state === "open" && readError === null,
    canDictate, canStartLive: canDictate && !draft.text.trim() && resolveWorkbenchModel(draft.choice, catalog) !== null,
    append: (text) => state.update((current) => ({ ...current,
      text: [current.text, text].filter(Boolean).join("\n"), revision: current.revision + 1 })),
    exchange: async (text, signal) => {
      voiceAbort(signal);
      const currentDraft = state.read();
      const model = resolveWorkbenchModel(currentDraft.choice, catalog);
      if (!canSend || hasInteractiveWork(latest.current) || model === null || currentDraft.text.trim() || currentDraft.attachments.items.length > 0)
        throw new Error("speech.conversation_busy");
      const body = text.trim();
      if (!body || interactiveMessageTextError(body) !== null)
        throw new Error("speech.voice_text_invalid");
      const requestId = conversationSessionMutationId();
      const command = { action: "start", request: { ...scope, request_id: requestId, text: body, model_option_ref: model.modelRef } } as const;
      showWindow(null);
      const admission = await submit(command);
      voiceAbort(signal);
      if (admission.state === "busy") throw new Error("speech.conversation_busy");
      if (admission.state === "rejected") throw new Error("speech.conversation_not_admitted");
      let admitted = admission.state === "accepted" ? admission.receipt : undefined;
      // The existing event reader is the only network reader; voice waits on its projection.
      for (let attempt = 0; attempt < 900; attempt += 1) {
        voiceAbort(signal);
        const current = latest.current;
        const receipt = current.receipts.get(requestId);
        if (receipt !== undefined) {
          checkedInteractiveReceipt(command, receipt);
          if (admitted !== undefined && (interactiveTurnKey(admitted) !== interactiveTurnKey(receipt) ||
              admitted.request_sha256 !== receipt.request_sha256)) throw new Error("speech.voice_response_unconfirmed");
          admitted = receipt;
        }
        if (current.tailIncomplete || (admitted === undefined && attempt >= 4))
          throw new Error("speech.voice_response_unconfirmed");
        const result = admitted === undefined ? undefined : current.turns.get(interactiveTurnKey(admitted));
        if (result !== undefined && result.state !== "queued" && !isInteractiveTurnActive(result)) {
          if (result.state === "unknown") throw new Error("speech.voice_response_unconfirmed");
          if (result.state !== "completed") throw new Error("speech.conversation_not_completed");
          const finals = result.final_item_id === undefined ? [] : result.final_item_ids ?? [result.final_item_id];
          const messages = new Map(current.rows.flatMap((row) => row.kind === "message" && row.message.role === "assistant" &&
            row.message.complete && interactiveTurnKey(row.message) === interactiveTurnKey(result) ? [[row.message.item_id, row.message.text]] : []));
          const summary = finals.map((id) => messages.get(id));
          if (summary.length === 0 || summary.some((text) => text === undefined)) throw new Error("speech.conversation_not_completed");
          return summary.join("\n\n");
        }
        await voiceDelay(1000, signal);
      }
      throw new Error("speech.conversation_result_pending");
    },
  });
  const summaryVoice = useInteractiveSummaryVoice({ runtime: voiceRuntime, scope, ownerEpoch: session.owner_epoch,
    active: visible && !readIncomplete, blocked: voice.liveVoice?.active === true || voice.dictation?.active === true || voice.dictation?.busy === true });
  function finalActions(row: InteractiveCompletedRound["final"], text: string) {
    const { turn_id, turn_epoch, item_id } = row.message;
    return <InteractiveMessageActions text={text} readAloud={summaryVoice.forMessage(row.key, text)}
      {...(!onBranch || item_id === undefined ? {} : { branch: { pending: branchPending === true,
        create: () => onBranch({ turn_id, turn_epoch, final_item_id: item_id }),
        ...(branchDisabledReason === undefined ? {} : { disabledReason: branchDisabledReason }) } })} />;
  }

  async function submit(command: InteractiveTurnCommand): Promise<
    { state: "busy" | "unknown" | "rejected" } | { state: "accepted"; receipt: InteractiveTurnReceipt }> {
    const field = command.action === "interrupt" ? "stop" : command.action === "context.compact" ? "compaction" : "pending";
    const before = state.read();
    if (document.visibilityState === "hidden" || before[field] !== null ||
        (field !== "stop" && (directoryWriteLocked || before.queueMutation !== null || before.pending !== null || before.compaction !== null))) return { state: "busy" };
    const preparing = field === "pending" && state.hasPrivate;
    let operation: InteractivePendingTurn = { command, state: preparing ? "preparing" : "submitting", draftRevision: before.revision };
    state.update((current) => ({ ...current, [field]: operation, error: null }));
    if (preparing) {
      try { await state.flush(); } catch (cause) {
        const error = cause instanceof PrivateComposerRecordTooLarge
          ? "草稿和发送记录超出本机保存容量，消息未发送。请缩短草稿后重试。"
          : "无法保存本机草稿，消息未发送。";
        state.update((current) => current[field] !== operation ? current : { ...current, [field]: null, error });
        return { state: "rejected" };
      }
      if (writableState.current !== state || document.hidden || state.read()[field] !== operation) {
        state.update((current) => current[field] !== operation ? current : { ...current, [field]: null,
          error: "发送前会话已切换或不可用，消息未发送；草稿已保留。" });
        return { state: "rejected" };
      }
      operation = { ...operation, state: "submitting" };
      state.update((current) => ({ ...current, [field]: operation }));
    }
    try {
      const receipt = checkedInteractiveReceipt(command, await runtime.turn(command));
      state.update((current) => current[field] === operation
        ? { ...current, [field]: receipt.action === "queue" && receipt.revision !== undefined ? null : { ...operation, state: "accepted" },
          queueReceiptRevision: queueRevision(current.queueReceiptRevision, receipt),
          ...(field === "pending" ? clearSubmittedDraft(current, operation) : {}) }
        : current);
      return { state: "accepted", receipt };
    } catch (cause) {
      const error = turnRejection(command, cause);
      state.update((current) => current[field] === operation
        ? { ...current, [field]: error === null ? { ...operation, state: "unknown" } : null, error }
        : current);
      return { state: error === null ? "unknown" : "rejected" };
    } finally {
      if (mount.current) reloadEvents();
    }
  }

  function send(input: InteractiveConversationInput) {
    const current = state.read().attachments;
    if (!canSend || current.operationId !== null || current.pending !== null ||
      (input.attachmentIds.length > 0 && (files === null || sendAction === "steer")) ||
      input.attachmentIds.length !== current.items.length || input.attachmentIds.some((id, index) => id !== current.items[index]?.id) ||
      (input.text === "" && input.attachmentIds.length === 0) || interactiveMessageTextError(input.text) !== null) return;
    const request = { ...scope, request_id: conversationSessionMutationId(), text: input.text };
    showWindow(null);
    if (sendAction === "steer") {
      if (turn === undefined) return;
      void submit({ action: "steer", request: { ...request, expected_turn_id: turn.turn_id, expected_turn_epoch: turn.turn_epoch } });
    } else {
      const body = { ...request, model_option_ref: input.modelRef,
        ...(input.attachmentIds.length === 0 ? {} : { attachment_ids: input.attachmentIds }) };
      if (sendAction === "start") void submit({ action: "start", request: body });
      else void submit({ action: "queue", request: body });
    }
  }

  useEffect(() => {
    const first = draft.firstSend;
    const current = state.read();
    if (first === null || current.firstSend !== first) return;
    const abandoned = !first.isCurrent() || !visible || readError !== null || retryCatalog !== undefined || transcript.tailIncomplete || directoryWriteLocked ||
      session.state !== "open" || !session.capabilities.send || current.revision !== first.draftRevision || current.choice !== first.choice;
    if (!abandoned && !canSend) return;
    // The draft catalog is a preview. Only the created conversation's current scope can admit the first turn.
    const target = abandoned ? null : resolveWorkbenchModel(first.choice, catalog);
    const matches = target?.model.modelRef === first.modelRef && sendAction === "start" && current.attachments.items.length === 0 &&
      transcript.receipts.size === 0 && transcript.rows.length === 0;
    state.update((current) => ({ ...current, firstSend: null,
      error: !abandoned && !matches ? "会话状态或可用模型已变化，已保留原消息。" : current.error }));
    if (matches && target !== null) send({ text: current.text, modelRef: target.modelRef, attachmentIds: [] });
  });

  function stop() {
    if (!canStop || stopTarget === undefined) return;
    void submit({ action: "interrupt", request: { ...scope, request_id: conversationSessionMutationId(),
      expected_turn_id: stopTarget.turn_id, expected_turn_epoch: stopTarget.turn_epoch } });
  }

  function compact() {
    if (!canCompact || compactModel === null || hasInteractiveWork(latest.current)) return;
    showWindow(null);
    void submit({ action: "context.compact", request: { ...scope, request_id: conversationSessionMutationId(), model_option_ref: compactModel.modelRef } });
  }

  const retrieveSteer = useCallback((key: string) => {
    const current = latest.current;
    if (!allowed || current.hasMore || current.tailIncomplete) return;
    const index = current.rowIndexes.get(key);
    const row = index === undefined ? undefined : current.rows[index];
    if (row?.kind !== "steer" || row.status !== "not_included") return;
    state.update((draft) => draft.text !== "" || draft.pending !== null || draft.attachments.items.length > 0
      ? draft : { ...draft, text: row.receipt.text, revision: draft.revision + 1 });
  }, [allowed, state]);

  const decide = useCallback(async (approval: InteractiveApproval, decision: "approve" | "deny") => {
    if (!allowed || latest.current.approvals.get(approval.approval_id) !== approval || !humanApproval(approval) ||
        state.read().approvals.has(approval.approval_id)) return;
    if (approval.expires_at_unix_ms <= Date.now()) { reloadEvents(); return; }
    const update = (value: InteractiveApprovalDecisionState | null, error: string | null = null) => {
      state.update((current) => {
        const approvals = new Map(current.approvals);
        if (value === null) approvals.delete(approval.approval_id);
        else approvals.set(approval.approval_id, value);
        return { ...current, approvals, error };
      });
    };
    update("submitting");
    try {
      const receipt = await runtime.resolveApproval({ ...scope, approval_id: approval.approval_id, action_sha256: approval.action_sha256,
        permission_revision: approval.permission_revision, decision });
      update(receipt.status);
    } catch (cause) {
      const closure = interactiveApprovalClosure(cause);
      if (closure !== null) update(closure);
      else if (interactiveMutationUnconfirmed(cause)) update("unknown");
      else update(null, approvalLanguage === "zh" ? `审批未接纳（${interactiveErrorCode(cause)}）。`
        : `Approval decision was not accepted (${interactiveErrorCode(cause)}).`);
    } finally { reloadEvents(); }
  }, [allowed, approvalLanguage, reloadEvents, runtime, scope, state]);
  const renderApproval = useCallback((row: InteractiveApprovalRow) => <InteractiveApprovalCard key={row.key} row={row} allowed={allowed}
    language={approvalLanguage} pending={draft.approvals.get(row.approval.approval_id)}
    onDecision={(approval, decision) => void decide(approval, decision)} />,
    [allowed, approvalLanguage, decide, draft.approvals]);

  const unknown = draft.pending?.state === "unknown" || draft.stop?.state === "unknown" || draft.compaction?.state === "unknown";
  const checkingStop = draft.stop?.state === "unknown";
  const waitField = checkingStop ? "stop" : "pending";
  const unknownOperation = checkingStop ? draft.stop : draft.pending?.state === "unknown" ? draft.pending : null;
  const unknownEnqueue = unknownOperation?.command.action === "queue";
  const sendStatus = sendStatusCheck?.pending === unknownOperation ? sendStatusCheck.status : null;
  const checkingSend = sendStatus === "reading_receipt" || sendStatus === "reading_events";
  const canCheckSend = visible && session.capabilities.send && session.state === "open" && !accessRevoked && !loading && !validating &&
    !checkingSend && (!unknownEnqueue || runtime.queue !== undefined);
  const canReleaseSend = allowed && sendStatus === "no_receipt" && draft.privateStatus === "ready";
  async function checkSendStatus() {
    const eventReader = reader.current;
    if (!canCheckSend || eventReader === null || document.hidden || unknownOperation === null || state.read()[waitField] !== unknownOperation) return;
    const running = currentSendStatusCheck.current?.status;
    if (running === "reading_receipt" || running === "reading_events") return;
    if (unknownOperation.command.action === "queue") {
      const queue = runtime.queue;
      if (queue === undefined) return;
      const check: SendStatusCheck = { pending: unknownOperation, status: "reading_receipt" };
      const isCurrent = () => currentSendStatusCheck.current === check && reader.current === eventReader &&
        !document.hidden && state.read().pending === unknownOperation;
      setSendStatusCheck(check);
      try {
        const receipt = await queue.readReceipt(scope, unknownOperation.command.request.request_id);
        if (!isCurrent()) return;
        if (receipt !== null) {
          confirmReadReceipt(state, "pending", unknownOperation, receipt);
          setSendStatusCheck(null);
          return;
        }
      } catch {
        if (isCurrent()) setSendStatusCheck({ ...check, status: "receipt_unavailable" });
        return;
      }
    }
    setSendStatusCheck({ pending: unknownOperation, status: "reading_events" });
    eventReader.refresh();
  }
  function releaseSendWait() {
    const check = currentSendStatusCheck.current;
    const currentTranscript = latest.current;
    if (!canReleaseSend || check?.status !== "no_receipt" || check.pending !== unknownOperation || document.hidden ||
        !hasNoInteractiveReceiptAtTail(currentTranscript, check.pending.command.request.request_id)) return;
    // Drop only the local lock. An absent receipt is not proof that the write failed.
    state.update((current) => current[waitField] !== check.pending || current.privateStatus !== "ready" ? current : { ...current, [waitField]: null, error: null });
    setSendStatusCheck(null);
  }
  const awaiting = draft.pending?.state === "accepted" || draft.stop?.state === "accepted" || draft.compaction?.state === "accepted";
  const offscreenApprovals = [...transcript.approvals.keys()].flatMap((id) => {
    const key = interactiveApprovalKey(id);
    const index = transcript.rowIndexes.get(key);
    if (index === undefined || (index >= start && index < end)) return [];
    const row = transcript.rows[index];
    const pending = draft.approvals.get(id);
    return row?.kind === "approval" && row.approval.expires_at_unix_ms > Date.now() &&
      (pending === undefined || pending === "submitting" || pending === "unknown") ? [row] : [];
  });
  const unavailableText = !session.capabilities.send ? "此会话不可发送"
    : unknown ? "操作结果未确认"
      : directoryWriteLocked ? "会话管理操作尚未确认"
        : validating && !readIncomplete ? null : !tailReady ? "会话记录尚未确认" : draft.pending !== null ? "正在核对发送回执"
        : manualCompaction || draft.compaction !== null ? "上下文压缩尚未结束"
          : draft.queueMutation !== null ? "队列操作尚未确认" : attachmentLocked ? "附件操作尚未结束" : catalogMessage;

  return <section ref={attachmentDropTarget} className="interactive-session" aria-label={session.title}>
    <div className="interactive-session__messages" ref={messages} onScroll={(event) => {
      const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
      followTail.current = viewEnd === null && scrollHeight - scrollTop - clientHeight < 72;
    }}>
      {!visible || readIncomplete || currentTools.length === 0 ? null : <InteractiveActiveTools rows={currentTools} onOpen={openRecord} />}
      {!visible || readIncomplete ? null : offscreenApprovals.map((row) => <button type="button" key={row.key}
        className="interactive-session__control interactive-session__approval-link"
        lang={approvalLanguage} onClick={() => openRecord(row.key)}>{approvalLanguage === "zh" ? "查看待审批操作" : "View pending approval"}</button>)}
      {start > 0 || viewEnd !== null ? <div className="interactive-session__message-pages" aria-label="消息分页">
        {start > 0 ? <button type="button" className="interactive-session__control" onClick={() => showWindow(start)}>
          <ArrowUp size={14} aria-hidden="true" />查看更早消息
        </button> : null}
        {viewEnd !== null && end + interactiveMessageWindowSize < transcript.rows.length ? <button type="button" className="interactive-session__control"
          onClick={() => showWindow(end + interactiveMessageWindowSize)}><ArrowDown size={14} aria-hidden="true" />较新消息</button> : null}
        {viewEnd !== null ? <button type="button" className="interactive-session__control" onClick={() => showWindow(null)}>
          <ArrowDown size={14} aria-hidden="true" />回到最新
        </button> : null}
      </div> : null}
      {displayedRows.length === 0 && readError === null ? <p className="interactive-session__empty" role="status">{loading ? "正在读取会话" : "暂无消息"}</p> : null}
      <SessionMessages rows={displayedRows} turns={transcript.turns} rounds={rounds} rowOffset={start} finalActions={finalActions}
        attachments={draft.attachments.known} steerCoverage={!readIncomplete} userAvatar={userAvatar}
        agents={!visible || readIncomplete ? undefined : agents} onOpenAgents={onOpenAgents}
        renderApproval={renderApproval} renderOriginals={renderOriginals} renderDeliveries={renderDeliveries}
        {...(allowed && draft.text === "" && draft.pending === null && draft.attachments.items.length === 0 ? { onRetrieveSteer: retrieveSteer } : {})}
        {...(onOpenAttachment === undefined ? {} : { onOpenAttachment })} />
      {loading && transcript.hasMore ? <p role="status" className="interactive-session__empty">正在追读会话记录</p> : null}
      {liveStatus === undefined ? null : <InteractiveTurnActivity key={`${interactiveTurnKey(liveStatus)}/${liveStatus.state}`}
        turn={liveStatus} hasFinalReply={hasFinalReply} context={context} />}
    </div>
    <div className="interactive-session__footer">
      {readError ? <p role="alert">会话读取失败（{readError}）。</p> : null}
      {readError && !accessRevoked ? <button type="button" className="interactive-session__control"
        disabled={loading || validating} onClick={reloadEvents}>重新读取会话</button> : null}
      {catalogMessage && unavailableText !== catalogMessage ? <p role="status">{catalogMessage}</p> : null}
      {retryCatalog ? <button type="button" className="interactive-session__control" onClick={retryCatalog}>重新读取模型目录</button> : null}
      {transcript.tailIncomplete ? <p role="alert">这段对话的最后一条记录不完整。可以新建对话继续，原记录会保留。</p> : null}
      {unknownOperation !== null ? <p role="alert">{checkingStop ? "停止结果未确认，请先核对停止状态。" : unknownEnqueue ? "本次入队结果未确认，草稿已保留。请先核对发送状态，避免重复入队。"
        : "本次发送结果未确认，草稿已保留。请先核对发送状态，避免重复发送。"}</p>
        : unknown ? <p role="alert">本次操作的结果未确认，请勿重复提交。可切回这里核对，或新建对话处理其他事情。</p>
          : awaiting ? <p role="status">已接纳，等待会话记录更新。</p> : null}
      {unknownOperation !== null && visible && !accessRevoked ? <>
        {checkingSend ? <p role="status">正在核对原请求的回执。</p> : null}
        {sendStatus === "receipt_unavailable" ? <p role="alert">未能读取原入队请求的回执，结果仍未确认。</p> : null}
        {sendStatus === "no_receipt" ? <p role="status">{checkingStop ? "未找到原停止回执。解除本地等待不会再次请求停止，也不代表本轮已停止。" : "未找到原请求的回执，仍不能确认是否已接纳。解除等待不会重新提交，草稿会保留。"}</p> : null}
        {unknownEnqueue && runtime.queue === undefined ? <p role="status">当前环境无法查询原入队请求的回执。</p> : null}
        <button type="button" className="interactive-session__control" disabled={!canCheckSend} onClick={() => void checkSendStatus()}>{checkingStop ? "核对停止状态" : "核对发送状态"}</button>
        <button type="button" className="interactive-session__control" disabled={!canReleaseSend} onClick={releaseSendWait}>已核对，解除等待</button>
      </> : null}
      {draft.error ? <p role="alert">{draft.error}</p> : null}
      {voice.error ? <p role="alert">{workbenchVoiceError(voice.error)}</p> : null}
      {voice.limitReached ? <p role="status">已达录音上限，识别结果已加入草稿。</p> : null}
      {draft.attachments.error ? <p role="alert">{draft.attachments.error}</p> : null}
      {draft.attachments.pending && files ? <button type="button" className="interactive-session__control"
        disabled={!canWrite || draft.attachments.operationId !== null} onClick={() => void files.reconcile()}>核对原附件操作</button> : null}
      {runtime.queue === undefined ? null : <InteractiveQueuePanel runtime={runtime.queue} scope={scope} state={state} modelNames={modelNames}
        {...(transcript.queue === undefined ? {} : { projection: transcript.queue })}
        canManage={canWrite && draft.pending === null && draft.stop === null && draft.compaction === null && !manualCompaction}
        idle={queueIdle && !continuing && draft.pending === null}
        onChanged={reloadEvents} />}
      {draft.privateStatus === "unavailable" ? <p role="alert">未能确认本机私有草稿，已暂停发送。</p> : null}
      {draft.privateDraftTooLarge ? <p role="alert">草稿超过本机保存容量，当前修改尚未保存。请在退出前缩短或另存。</p> : null}
      <InteractiveConversationComposer value={!accessRevoked && session.capabilities.send && (!state.hasPrivate || (!loading && readError === null)) ? draft.text : ""} onChange={(text) => {
        if (!accessRevoked && session.capabilities.send && draft.privateStatus === "ready") state.update((current) => ({ ...current, text, revision: current.revision + 1 }));
      }}
        catalog={catalog} choice={draft.choice} onSelectModel={(choice) => state.update((current) => ({ ...current, choice }))}
        submission={sendAction} continuing={continuing}
        sending={draft.firstSend !== null || draft.pending?.state === "preparing" || draft.pending?.state === "submitting"} unavailableText={unavailableText}
        dropTarget={attachmentDropTarget} shortcutActive={visible}
        contextIndicator={<InteractiveContextIndicator value={coverage === "current" && context !== undefined ? contextMetrics : undefined}
          {...(contextModel === undefined || channelCapacity === undefined ? {} : { capacity: {
            modelRef: contextModel.modelRef, conversation: channelCapacity.conversation_window_tokens,
            channel: channelCapacity.channel_window_tokens, source: channelCapacity.channel_window_source,
          } })} />}
        {...(!working ? {} : { followup: {
          canSteer, canStop, onStop: () => void stop(),
          ...(manualCompaction || !session.capabilities.send || session.state !== "open" ? {} : { onSelect: (mode: "queue" | "steer") =>
            state.update((current) => ({ ...current, followup: mode })) }),
        } })}
        permission={{ mode: session.permission_mode, ...(onChangePermission ? { onChange: onChangePermission } : {}) }}
        {...(voice.dictation === undefined ? {} : { dictation: voice.dictation })}
        {...(voice.liveVoice === undefined ? {} : { liveVoice: voice.liveVoice })}
        {...(files === null ? {} : { files: {
          items: draft.attachments.items.map((item) => ({ id: item.id, displayName: item.name, sizeBytes: item.size })),
          choosing: !canWrite || attachmentLocked || draft.pending !== null, canChoose: canWrite,
          onChoose: () => void files.choose(), onShortcut: (source: InteractiveAttachmentSelectionSource) => void files.choose(source),
          onRemove: (id: string) => void files.remove(id),
        } })}
        {...(canSend ? { onSend: send } : {})} />
    </div>
  </section>;
}

function humanApproval(approval: InteractiveApproval): boolean {
  return approval.mode === "user_approval";
}

