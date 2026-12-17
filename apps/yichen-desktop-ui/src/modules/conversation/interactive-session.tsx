import { ArrowDown, ArrowUp } from "lucide-react";
import { memo, type ReactNode, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { ConversationTargets } from "../../ai/conversation-targets.js";
import { observeConversationLayout } from "../../ai/ai-conversation-scroll.js";
import type { InteractiveAttachmentRuntime, InteractiveAttachmentSelectionSource } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveVoiceRuntime } from "../../platform/interactive-voice-runtime.js";
import { useInteractiveVoice } from "../../speech/use-interactive-voice.js";
import { voiceAbort, voiceDelay } from "../../speech/interactive-voice-client.js";
import { workbenchVoiceError } from "../../speech/workbench-voice-status-text.js";
import {
  checkedInteractiveReceipt, interactiveScopeOf, isOfficialCliModelRef, type InteractiveAgent, type InteractiveApproval, type InteractiveApprovalChoice, type InteractiveConversationRuntime,
  type InteractiveSession as Session, type InteractiveSummaryBoundary, type InteractiveTurn, type InteractiveTurnCommand, type InteractiveTurnReceipt,
} from "../../platform/interactive-conversation-runtime.js";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { DesignWritingPreview } from "../../platform/interactive-items.js";
import { resolveWorkbenchModel } from "./conversation-model-picker.js";
import { InteractiveConversationComposer, type InteractiveConversationInput } from "./interactive-conversation-composer.js";
import { useInteractiveModelCatalog } from "./use-interactive-model-catalog.js";
import { InteractiveApprovalCard, type ApprovalDisplayLanguage } from "./interactive-approval-card.js";
import { InteractiveQuestionCard, type InteractiveQuestionAnswer, type InteractiveQuestionDraft } from "./interactive-question-card.js";
import { InteractiveContextIndicator } from "./interactive-context-indicator.js";
import { interactiveContextMetrics } from "./interactive-context-metrics.js";
import { interactiveAgentToolRef } from "./interactive-agents.js";
import { interactiveAttachmentActions } from "./interactive-attachment-actions.js";
import { useInteractiveCitations } from "./interactive-citations.js";
import { createInteractiveEventReader, interactiveReadRevoked } from "./interactive-event-reader.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import { interactiveMessageWindow, interactiveMessageWindowSize, interactiveReadingAnchor, interactiveRecordWindow,
  interactiveWheelStaysInChild, restoreInteractiveReadingAnchor, type InteractiveReadingAnchor } from "./interactive-message-window.js";
import { InteractiveActiveTools, InteractiveMessages, InteractiveTurnActivity } from "./interactive-messages.js";
import { InteractiveMessageActions, useInteractiveSummaryVoice } from "./interactive-message-actions.js";
import { interactiveCompletedRounds, interactiveRoundWindow, type InteractiveFinalRow } from "./interactive-rounds.js";
import { interactiveOriginalFileRead, useInteractiveDeliveredAttachments, useInteractiveOriginalOutputs } from "./interactive-original-outputs.js";
import { ComputerUsePreviewProvider } from "../../ai/computer-use-previews.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { InteractiveQueuePanel, type QueueSendTarget } from "./interactive-queue.js";
import { PrivateComposerRecordTooLarge } from "./private-composer.js";
import { emptyInteractiveAttachments, interactiveApprovalClosure, interactiveErrorCode, interactiveMutationRefusalReason, interactiveMutationUnconfirmed, privateComposerDenied,
  type InteractiveApprovalDecisionState, type InteractivePendingTurn, type InteractiveSessionState } from "./interactive-session-state.js";
import { currentInteractiveQuestion, currentInteractiveTurns, displayInteractiveRows, emptyInteractiveTranscript, hasInteractiveWork, hasNoInteractiveReceiptAtTail,
  hasVisibleInteractivePreview, interactiveApprovalKey, interactiveMessageKey, interactiveQuestionKey, interactiveReceipt, interactiveStopTarget, interactiveTurnKey, isInteractiveTurnActive, type InteractiveApprovalRow,
  isClosedUnconfirmedClick, type InteractiveQuestionRow, type InteractiveTranscript } from "./interactive-transcript.js";

const SessionMessages = memo(InteractiveMessages);
const nativeOriginalAccess = { read: interactiveOriginalFileRead };
type SendStatusCheck = Readonly<{
  pending: InteractivePendingTurn;
  status: "reading_receipt" | "reading_events" | "receipt_unavailable" | "no_receipt";
}>;

function turnRejection(command: InteractiveTurnCommand, cause: unknown): string | null {
  const code = interactiveErrorCode(cause);
  if (command.action === "start" && command.request.question_reply !== undefined && code === "llm.interactive.question_stale") {
    return "这条问题已不再接收回答，回答未发送。";
  }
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
      const receipt = interactiveReceipt(transcript, pending.command.request.request_id);
      if (receipt === undefined) continue;
      try {
        checkedInteractiveReceipt(pending.command, receipt);
        if (field === "compaction" && pending.state === "submitting") {
          // The original IPC reply can outlive this view; admission alone does not end compaction.
          const key = interactiveTurnKey(receipt);
          const terminal = transcript.history?.state?.terminal;
          const turn = transcript.turns.get(key) ?? (terminal !== undefined && interactiveTurnKey(terminal) === key ? terminal : undefined);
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
  if ("question_reply" in request && request.question_reply !== undefined) return {};
  const ids = "attachment_ids" in request ? request.attachment_ids ?? [] : [];
  return {
    ...(draft.revision === pending.draftRevision ? { text: "" } : {}),
    ...(ids.length === 0 ? {} : { attachments: { ...draft.attachments, items: draft.attachments.items.filter((item) => !ids.includes(item.id)) } }),
  };
}

export function InteractiveSession({ session, runtime, state, active, design, onDesignPreview, onChangePermission, onAgentActivity, onSiblingCreated,
  attachmentRuntime, onOpenAttachment, voiceRuntime, onInspectorProjection, agents, onOpenAgents, userAvatar, onBranch, branchPending,
  branchDisabledReason, renderBranchChoices, onOpenNewConversation, approvalLanguage = "zh", directoryWriteLocked = false,
  modelOptions, designSendBlocked = null, holdDesignTemplate }: Readonly<{
  session: Session; runtime: InteractiveConversationRuntime; state: InteractiveSessionState; active: boolean;
  design?: true;
  modelOptions?: ReactNode;
  designSendBlocked?: string | null | undefined;
  holdDesignTemplate?: (() => (() => void) | null) | undefined;
  onDesignPreview?: ((preview: DesignWritingPreview | null | undefined) => void) | undefined;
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
  renderBranchChoices?: (boundary: InteractiveSummaryBoundary) => ReactNode;
  onOpenNewConversation?: () => void;
  approvalLanguage?: ApprovalDisplayLanguage;
  directoryWriteLocked?: boolean;
}>) {
  const scope = useMemo(() => interactiveScopeOf(session), [session.project_id, session.session.conversation_id]);
  const openLink = useContext(ConversationTargets)?.openLink;
  const draft = useSyncExternalStore(state.subscribe, state.read, state.read);
  const [transcript, setTranscript] = useState(emptyInteractiveTranscript);
  const [readError, setReadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [validating, setValidating] = useState(false);
  const [confirmedDraftScope, setConfirmedDraftScope] = useState<InteractiveSessionState | null>(null);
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
  const readingAnchor = useRef<InteractiveReadingAnchor | null>(null);
  const advancingWindow = useRef(false);
  const previousScrollTop = useRef(0);
  const olderIntent = useRef(false);
  const [olderLoading, setOlderLoading] = useState(false);
  const [olderError, setOlderError] = useState<string | null>(null);
  const activityToPublish = useRef(0);
  const siblingToPublish = useRef(0);
  const [viewEnd, setViewEnd] = useState<number | null>(null);
  const [recordRequest, setRecordRequest] = useState<{ key: string } | null>(null);
  const [questionDraft, setQuestionDraft] = useState<{ key: string; input: InteractiveQuestionDraft } | null>(null);
  const consumedRecord = useRef<typeof recordRequest>(null);
  const returnToTail = useRef(false);
  const notifyPreview = useRef(onDesignPreview);
  notifyPreview.current = design ? onDesignPreview : undefined;
  const notifyAgentActivity = useRef(onAgentActivity);
  notifyAgentActivity.current = onAgentActivity;
  const notifySiblingCreated = useRef(onSiblingCreated);
  notifySiblingCreated.current = onSiblingCreated;
  const rounds = useMemo(() => interactiveCompletedRounds(transcript.rows, transcript.turns, transcript.receipts),
    [transcript.rows, transcript.turns, transcript.receipts]);
  const nativeHistory = runtime.readHistory !== undefined;
  const historyVerified = !nativeHistory || transcript.history?.confirmed === true;
  const historyPrefix = transcript.history?.startSequence ?? 0;
  const { start, end } = interactiveRoundWindow(interactiveMessageWindow(transcript.rows.length, viewEnd), rounds,
    nativeHistory ? interactiveMessageWindowSize + 16 : undefined);
  const displayedRows = useMemo(() => displayInteractiveRows(transcript, start, end, viewEnd === null),
    [transcript.rows, transcript.rowIndexes, transcript.live, transcript.hasMore, transcript.tailIncomplete, transcript.turns, start, end, viewEnd]);
  const visible = active && documentVisible;
  const readModels = useCallback(() => runtime.modelOptions(scope), [runtime, scope]);
  const revoked = useCallback((code: string) => interactiveReadRevoked(code) || state.hasPrivate && privateComposerDenied(code), [state]);
  const accessRevoked = readError !== null && revoked(readError);
  const { catalog, displayOnly, message: catalogMessage, retry: retryCatalog } = useInteractiveModelCatalog(visible && !accessRevoked && historyVerified, readModels, visibilityCheck);
  const modelNames = useMemo(() => new Map((catalog ?? displayOnly)?.models.map((model) => [model.modelRef, model.displayName])), [catalog, displayOnly]);

  useEffect(() => {
    setSendStatusCheck(null);
    if (!active) return;
    let readFailed = false;
    let hasConfirmedTail = latest.current.history?.confirmed === true;
    const captureAnchor = () => {
      if (messages.current !== null) readingAnchor.current = interactiveReadingAnchor(messages.current);
    };
    const rememberTerminals = (page: Awaited<ReturnType<InteractiveConversationRuntime["readEvents"]>>) => {
      for (const event of page.events) if (event.kind === "turn.state" && event.payload.final_item_id !== undefined) {
        terminalEventIds.current.set(event.payload, event.eventId);
      }
    };
    const eventReader = createInteractiveEventReader({
      runtime: { async readEvents(...args) {
        const page = await runtime.readEvents(...args);
        rememberTerminals(page);
        return page;
      }, ...(runtime.readHistory === undefined ? {} : { async readHistory(...args: Parameters<NonNullable<InteractiveConversationRuntime["readHistory"]>>) {
        const result = await runtime.readHistory!(...args);
        rememberTerminals(result.page);
        return result;
      } }) }, scope, ownerEpoch: session.owner_epoch, read: () => latest.current,
      readReceiptIds() {
        const current = state.read();
        return [...new Set([current.pending, current.stop, current.compaction].flatMap((operation) =>
          operation === null || operation.state === "preparing" ? [] : [operation.command.request.request_id]))];
      },
      onStart() {
        // Keep the last confirmed layout while revalidating the same session.
        // Only a first read is a loading view; neither path admits a mutation.
        if (!hasConfirmedTail) setLoading(true);
        setValidating(true);
        if (currentSendStatusCheck.current?.status === "no_receipt") setSendStatusCheck(null);
      },
      onBatch(next, activity, sibling) {
        const previous = latest.current;
        if (nativeHistory && !followTail.current && (next.rows !== previous.rows || next.approvals !== previous.approvals ||
          next.turns !== previous.turns || next.receipts !== previous.receipts)) captureAnchor();
        const verified = !nativeHistory || next.history?.confirmed === true;
        if (session.capabilities.send && session.state === "open" && verified && (!nativeHistory || !next.tailIncomplete)) {
          if (!next.hasMore && !next.tailIncomplete) setConfirmedDraftScope(state);
          state.openPrivate();
        }
        readFailed = false;
        setReadError(null);
        latest.current = next;
        setTranscript(next);
        if (notifyPreview.current) {
          const current = verified && !next.hasMore && !next.tailIncomplete && !document.hidden &&
            session.state === "open" && session.capabilities.send;
          // null is a confirmed empty live snapshot; detach/error carries no such guarantee.
          notifyPreview.current(current ? next.live.designPreview ?? null : undefined);
        }
        if (verified && (!nativeHistory || !next.tailIncomplete)) reconcileTurn(state, next);
        const check = currentSendStatusCheck.current;
        if (check !== null) {
          if (check.pending !== state.read()[check.pending.command.action === "interrupt" ? "stop" : "pending"] || next.tailIncomplete || document.hidden ||
              interactiveReceipt(next, check.pending.command.request.request_id) !== undefined) setSendStatusCheck(null);
          else if (check.status === "reading_events" && verified && !next.hasMore) setSendStatusCheck({ ...check,
            status: hasNoInteractiveReceiptAtTail(next, check.pending.command.request.request_id) ? "no_receipt" : "receipt_unavailable" });
        }
        activityToPublish.current = Math.max(activity, activityToPublish.current);
        siblingToPublish.current = Math.max(sibling, siblingToPublish.current);
        if (verified && !next.hasMore && !next.tailIncomplete && document.visibilityState !== "hidden") {
          hasConfirmedTail = true;
          if (activityToPublish.current > 0) notifyAgentActivity.current?.(activityToPublish.current);
          if (siblingToPublish.current > 0) notifySiblingCreated.current?.(siblingToPublish.current);
          activityToPublish.current = 0;
          siblingToPublish.current = 0;
        }
        setLoading(!verified || next.hasMore);
        if (verified && !next.hasMore) setValidating(false);
      },
      onOlder(next) {
        const previous = latest.current;
        if (next.tailIncomplete && !previous.tailIncomplete) setSendStatusCheck(null);
        if (olderIntent.current) {
          captureAnchor();
          const anchor = readingAnchor.current;
          followTail.current = false;
          setViewEnd((current) => {
            const { start } = interactiveMessageWindow(previous.rows.length, current);
            const fallback = previous.rows[start]?.key;
            const index = next.rowIndexes.get(anchor?.key ?? fallback ?? "");
            return index === undefined ? Math.min(interactiveMessageWindowSize, next.rows.length)
              : Math.min(next.rows.length, Math.max(interactiveMessageWindowSize, index + Math.floor(interactiveMessageWindowSize / 2)));
          });
        }
        olderIntent.current = false;
        latest.current = next;
        setTranscript(next);
      },
      onOlderStatus(busy, code) {
        setOlderLoading(busy);
        setOlderError(code ?? null);
        if (!busy) olderIntent.current = false;
      },
      onError(code) {
        readFailed = true;
        notifyPreview.current?.(undefined);
        setSendStatusCheck(null);
        if (revoked(code)) {
          setConfirmedDraftScope(null);
          state.revokePrivate();
          activityToPublish.current = 0;
          siblingToPublish.current = 0;
          latest.current = emptyInteractiveTranscript();
          setTranscript(latest.current);
          setViewEnd(null);
          setRecordRequest(null);
          setQuestionDraft(null);
          followTail.current = true;
          readingAnchor.current = null;
          advancingWindow.current = false;
          olderIntent.current = false;
          setOlderLoading(false);
          setOlderError(null);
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
        notifyPreview.current?.(undefined);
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
        if (event.type === "focus" && readerVisible && (!nativeHistory || current.history?.confirmed === true) && !current.hasMore && !current.tailIncomplete &&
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
      notifyPreview.current?.(undefined);
      reader.current = null;
    };
  }, [active, nativeHistory, revoked, runtime, scope, state, session.capabilities.send, session.owner_epoch, session.state, setSendStatusCheck]);

  useEffect(() => {
    if (!session.capabilities.send || session.state !== "open") state.revokePrivate();
  }, [state, session.capabilities.send, session.state]);

  useEffect(() => {
    if (!visible || nativeHistory) return;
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
  }, [visible, visibilityCheck, nativeHistory, runtime, scope, state, reloadEvents, draft.pending, draft.compaction]);

  // Hydration can complete after the initial transcript read. Reconcile the
  // original request against receipts already in memory, without sending it.
  useEffect(() => {
    if (!nativeHistory && draft.pending?.state === "unknown") reconcileTurn(state, latest.current);
  }, [draft.pending, nativeHistory, state]);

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
    const anchor = readingAnchor.current;
    const advanced = advancingWindow.current;
    readingAnchor.current = null;
    advancingWindow.current = false;
    if (!followTail.current && (anchor !== null || advanced)) {
      const restored = anchor !== null && restoreInteractiveReadingAnchor(surface, anchor);
      if (advanced && !restored) surface.scrollTop = 0;
      previousScrollTop.current = surface.scrollTop;
      return;
    }
    if (viewEnd === null && (followTail.current || returnToTail.current)) {
      surface.scrollTop = surface.scrollHeight;
      previousScrollTop.current = surface.scrollTop;
      returnToTail.current = false;
    }
  }, [displayedRows, recordRequest, rounds, transcript.approvals, transcript.turns, viewEnd]);

  useEffect(() => {
    const surface = messages.current;
    if (!visible || surface === null || viewEnd !== null) return;
    const content = surface.querySelector<HTMLElement>(".interactive-transcript");
    return observeConversationLayout(surface, content, () => {
      if (!followTail.current || readingAnchor.current !== null || surface !== messages.current) return;
      // Expanding a previous step or inspecting a card is not a request to leave it.
      if (content?.contains(surface.ownerDocument.activeElement)) return;
      const { scrollHeight, scrollTop, clientHeight } = surface;
      if (scrollHeight - scrollTop - clientHeight <= 1) return;
      surface.scrollTop = scrollHeight;
      previousScrollTop.current = surface.scrollTop;
    });
  }, [visible, viewEnd]);

  const tailState = transcript.history?.state;
  const turns = useMemo(() => currentInteractiveTurns(transcript), [transcript.turns, tailState]);
  const activeTurns = useMemo(() => turns.filter(isInteractiveTurnActive), [turns]);
  const turn = activeTurns.length === 1 ? activeTurns[0] : undefined;
  const stopTarget = useMemo(() => interactiveStopTarget(transcript), [transcript.turns, transcript.queue, tailState]);
  const status = turn ?? turns.at(-1) ?? tailState?.terminal;
  const physicallyIdle = useMemo(() => !hasInteractiveWork(transcript, false), [transcript.queue, transcript.turns, transcript.receipts, tailState]);
  const continuing = physicallyIdle && transcript.canContinue && status?.state !== "unknown";
  const working = useMemo(() => hasInteractiveWork(transcript, !continuing), [continuing, transcript.queue, transcript.turns, transcript.receipts, tailState]);
  const manualCompaction = useMemo(() => tailState?.compacting ?? [...transcript.receipts.values()].some((receipt) => {
    if (receipt.action !== "context.compact") return false;
    const admitted = transcript.turns.get(interactiveTurnKey(receipt));
    return admitted === undefined || admitted.state === "queued" || isInteractiveTurnActive(admitted);
  }), [transcript.receipts, transcript.turns, tailState]);
  const confirmedTail = visible && historyVerified && (!nativeHistory || tailState !== undefined) &&
    !loading && readError === null && !transcript.hasMore && !transcript.tailIncomplete &&
    (transcript.queue?.revision ?? 0) >= draft.queueReceiptRevision;
  const tailReady = confirmedTail && !validating;
  const writableSession = session.capabilities.send && session.state === "open";
  const allowed = tailReady && writableSession;
  const showDraftRecovery = confirmedTail && writableSession && !directoryWriteLocked;
  const canWrite = allowed && !directoryWriteLocked;
  const stopAccepted = useMemo(() => stopTarget !== undefined && [...transcript.receipts.values()].some((receipt) =>
    receipt.action === "interrupt" && interactiveTurnKey(receipt) === interactiveTurnKey(stopTarget)), [transcript.receipts, stopTarget]);
  const activeModelRef = useMemo(() => {
    if (turn === undefined) return null;
    const key = interactiveTurnKey(turn);
    if (transcript.activatedQueueModel?.turnKey === key) return transcript.activatedQueueModel.modelRef;
    for (const receipt of transcript.receipts.values()) {
      if ((receipt.action === "start" || receipt.action === "queue") && interactiveTurnKey(receipt) === key) return receipt.model_option_ref;
    }
    return null;
  }, [turn, transcript.receipts, transcript.activatedQueueModel]);
  const queueSendBlock = !session.capabilities.send || session.state !== "open" ? "此会话不可发送"
    : directoryWriteLocked ? "会话管理操作尚未确认"
      : (status?.state === "unknown" && !isClosedUnconfirmedClick(status)) || draft.pending?.state === "unknown" || draft.stop?.state === "unknown" ||
        draft.compaction?.state === "unknown" || draft.queueMutation?.state === "unknown" ? "上一项操作结果尚未确认"
        : manualCompaction || draft.compaction !== null ? "上下文压缩尚未结束"
          : !tailReady ? "会话记录尚未确认"
            : draft.stop !== null || turn?.state === "cancelling" || stopAccepted ? "本轮停止状态尚未确认"
              : draft.pending !== null || draft.queueMutation !== null ? "正在核对发送或队列回执"
                : isOfficialCliModelRef(activeModelRef) ? "官方 CLI 轮次不接收插话，可排队发送" : null;
  const queueSendTarget: QueueSendTarget = queueSendBlock !== null ? { kind: "blocked", reason: queueSendBlock }
    : turn !== undefined ? { kind: "steer", turn, modelRef: activeModelRef }
      : continuing ? { kind: "blocked", reason: "当前会话有一轮待接续" }
        : physicallyIdle ? designSendBlocked === null ? { kind: "start" } : { kind: "blocked", reason: designSendBlocked }
          : { kind: "blocked", reason: "尚未确认可接收插话的轮次" };
  const steerTarget = queueSendTarget.kind === "steer" ? queueSendTarget.turn : undefined;
  const steerUnavailable = queueSendBlock ?? (steerTarget === undefined ? "尚未确认可接收插话的轮次"
    : draft.attachments.items.length > 0 ? "带附件的消息不能插入本轮" : null);
  const selectedSteer = draft.followup.mode === "steer" ? draft.followup.turn : null;
  const selectedSteerUnavailable = queueSendBlock ?? (selectedSteer !== null && (physicallyIdle ||
    turn !== undefined && interactiveTurnKey(turn) !== interactiveTurnKey(selectedSteer))
    ? "原轮次已结束或已切换，草稿未发送。请重新选择发送方式。" : steerUnavailable);
  const sendAction = selectedSteer !== null ? "steer" : working ? "queue" : "start";
  const showFollowup = working || selectedSteer !== null && (draft.text.trim() !== "" || draft.attachments.items.length !== 0);
  const attachmentLocked = draft.attachments.operationId !== null || draft.attachments.pending !== null;
  const compactModel = resolveWorkbenchModel(draft.choice, catalog);
  const cliAttachments = compactModel?.model.officialCli === true && draft.attachments.items.length > 0;
  const composerReady = canWrite && draft.privateStatus === "ready" && !manualCompaction && activeTurns.length < 2 && draft.pending === null && draft.queueMutation === null && draft.compaction === null &&
    !attachmentLocked && (sendAction === "steer" ? selectedSteerUnavailable === null : catalog !== null && !cliAttachments);
  const canSend = composerReady && (sendAction === "steer" || designSendBlocked === null);
  const showDraft = !accessRevoked && session.state === "open" && session.capabilities.send && (!state.hasPrivate || confirmedDraftScope === state);
  const canEditDraft = visible && showDraft && state.canEditDraft();
  const files = attachmentRuntime === undefined ? null : interactiveAttachmentActions(attachmentRuntime, scope, state, canWrite);
  const canStop = allowed && stopTarget !== undefined && stopTarget.state !== "cancelling" && !stopAccepted && draft.stop === null;
  const hasFinalReply = useMemo(() => status?.state === "completed" && transcript.rows.some((row) =>
    row.kind === "message" && row.message.role === "assistant" && (row.message.channel === undefined || row.message.channel === "final_answer")
    && row.message.complete && !row.message.missingStart && status.final_item_id !== undefined && row.message.item_id === status.final_item_id
    && interactiveTurnKey(row.message) === interactiveTurnKey(status)), [status, transcript.rows]);
  const currentQuestion = currentInteractiveQuestion(transcript);
  const replyTo = draft.pending?.command.action === "start" ? draft.pending.command.request.question_reply : undefined;
  const pendingQuestion = replyTo !== undefined && currentQuestion?.question.question_id === replyTo.question_id &&
    interactiveTurnKey(currentQuestion.turn) === interactiveTurnKey(replyTo);
  const answeredQuestions = useMemo(() => {
    const answers = new Map<string, boolean>();
    for (const receipt of transcript.receipts.values()) {
      if (receipt.action === "start" && receipt.question_reply !== undefined) {
        const reply = receipt.question_reply;
        answers.set(interactiveQuestionKey(reply, reply.question_id), receipt.answer_source === "beichen");
      }
    }
    return answers;
  }, [transcript.receipts]);
  const canAnswerQuestion = currentQuestion !== undefined && canWrite && !working && !continuing && !manualCompaction && designSendBlocked === null &&
    draft.privateStatus === "ready" && draft.pending === null && draft.firstSend === null && draft.queueMutation === null &&
    draft.stop === null && draft.compaction === null && !attachmentLocked && compactModel !== null;
  const canCompact = runtime.readCompactionReceipt !== undefined && canWrite && !working && !continuing && draft.pending === null && draft.firstSend === null &&
    draft.compaction === null && draft.queueMutation === null && draft.stop === null && !attachmentLocked && compactModel !== null && !compactModel.model.officialCli;
  const compactAction = useRef(compact);
  compactAction.current = compact;
  const invokeCompact = useCallback(() => compactAction.current(), []);
  const openRecord = useCallback((key: string) => {
    const { rows, rowIndexes } = latest.current;
    const index = rowIndexes.get(key);
    if (index === undefined || messages.current === null || document.visibilityState === "hidden") return false;
    followTail.current = false;
    returnToTail.current = false;
    readingAnchor.current = null;
    advancingWindow.current = false;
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
    readingAnchor.current = null;
    advancingWindow.current = false;
    olderIntent.current = false;
    followTail.current = next === null;
    returnToTail.current = next === null;
    setViewEnd(next);
    if (messages.current !== null) {
      if (next === null && viewEnd === null) {
        messages.current.scrollTop = messages.current.scrollHeight;
        previousScrollTop.current = messages.current.scrollTop;
        returnToTail.current = false;
      }
      if (next !== null) messages.current.scrollTop = 0;
    }
  }
  function showNewerFromScroll(surface: HTMLDivElement) {
    if (end === transcript.rows.length) {
      showWindow(null);
      return;
    }
    if (advancingWindow.current) return;
    // Keep adjoining pages overlapped so a down-scroll continues from the same visible record.
    setRecordRequest(null);
    readingAnchor.current = interactiveReadingAnchor(surface);
    advancingWindow.current = true;
    olderIntent.current = false;
    setViewEnd(Math.min(transcript.rows.length, end + Math.floor(interactiveMessageWindowSize / 2)));
  }
  function showOlder() {
    if (!nativeHistory) {
      if (start > 0) showWindow(start);
      return;
    }
    if (!visible || olderLoading || !historyVerified || accessRevoked) return;
    if (start > 0 && messages.current !== null) {
      const anchor = interactiveReadingAnchor(messages.current);
      const index = anchor === null ? start : transcript.rowIndexes.get(anchor.key) ?? start;
      // Move the raw window's start back even if round alignment expands the next window again.
      const earlier = Math.max(interactiveMessageWindowSize, Math.min(start + interactiveMessageWindowSize - 1,
        index + Math.floor(interactiveMessageWindowSize / 2)));
      followTail.current = false;
      readingAnchor.current = anchor;
      advancingWindow.current = false;
      setViewEnd(earlier);
    } else if (historyPrefix > 0) {
      olderIntent.current = true;
      void reader.current?.readOlder();
    }
  }
  const readIncomplete = !historyVerified || loading || readError !== null || transcript.hasMore || transcript.tailIncomplete;
  const outputRevision = `${session.owner_epoch}/${session.revision}/${visibilityCheck}`;
  const { renderOriginals, originalDeliveryKeys } = useInteractiveOriginalOutputs(
    visible && !readIncomplete ? runtime.originalOutputs : undefined, scope, displayedRows, transcript.turns,
    outputRevision, attachmentRuntime === undefined ? undefined : nativeOriginalAccess);
  const renderDeliveries = useInteractiveDeliveredAttachments(
    visible && !readIncomplete ? attachmentRuntime : undefined, scope, displayedRows, transcript.turns, terminalEventIds.current,
    `${outputRevision}/${draft.attachments.revision}`);
  // Cold history can precede the model-options read that makes the current web tool grant visible.
  const citationsForMessage = useInteractiveCitations(
    visible && !readIncomplete && !validating && catalog !== null &&
      session.state === "open" && session.session.authority === "workbench" ? runtime.citations : undefined,
    scope, displayedRows, transcript.turns, terminalEventIds.current, `${outputRevision}/${session.permission_mode}`, openLink);
  const liveStatus = visible && !readIncomplete && viewEnd === null && status !== undefined &&
    !hasVisibleInteractivePreview(displayedRows, status) &&
    (status.state === "queued" || isInteractiveTurnActive(status) || status.state === "completed" && (!hasFinalReply && status.code !== null) ||
      status.state === "unknown" && !transcript.rowIndexes.has(`turn-issue/${interactiveTurnKey(status)}`))
    ? status : undefined;
  const coverage = readError !== null ? "unavailable" : transcript.hasMore || transcript.tailIncomplete || !visible || historyPrefix > 0
    ? "partial" : loading ? "loading" : "current";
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
  const canDictate = composerReady && !working && draft.firstSend === null && draft.attachments.items.length === 0;
  const voice = useInteractiveVoice({
    ...(voiceRuntime === undefined ? {} : { runtime: voiceRuntime }), scope, ownerEpoch: session.owner_epoch,
    active: active && session.capabilities.send && session.state === "open" && readError === null,
    canDictate, canStartLive: canDictate && designSendBlocked === null && !draft.text.trim() && resolveWorkbenchModel(draft.choice, catalog) !== null,
    append: (text) => {
      if (mount.current && canEditDraft && state.canEditDraft()) state.update((current) => ({ ...current,
        text: [current.text, text].filter(Boolean).join("\n"), revision: current.revision + 1 }));
    },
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
  function finalActions(row: InteractiveFinalRow, text: string) {
    const { turn_id, turn_epoch, item_id } = row.message;
    const point = item_id === undefined ? null : { turn_id, turn_epoch, final_item_id: item_id };
    return <InteractiveMessageActions text={text} readAloud={summaryVoice.forMessage(row.key, text)}
      {...(!onBranch || !point ? {} : { branch: { pending: branchPending === true,
        create: () => onBranch(point),
        ...(branchDisabledReason === undefined ? {} : { disabledReason: branchDisabledReason }) } })}>
      {point && renderBranchChoices?.(point)}
    </InteractiveMessageActions>;
  }

  function submit(command: InteractiveTurnCommand): ReturnType<typeof submitTurn> {
    if (!holdDesignTemplate || (command.action !== "start" && command.action !== "queue")) return submitTurn(command);
    // Keep the selected template committed through private draft persistence and native admission.
    const release = holdDesignTemplate();
    return release === null ? Promise.resolve({ state: "busy" }) : submitTurn(command).finally(release);
  }

  async function submitTurn(command: InteractiveTurnCommand): Promise<
    { state: "busy" | "unknown" | "rejected" } | { state: "accepted"; receipt: InteractiveTurnReceipt }> {
    const field = command.action === "interrupt" ? "stop" : command.action === "context.compact" ? "compaction" : "pending";
    const before = state.read();
    const preparing = field === "pending" && state.hasPrivate;
    if (document.visibilityState === "hidden" || before[field] !== null ||
        (preparing && (writableState.current !== state || before.privateStatus !== "ready")) ||
        (field !== "stop" && (directoryWriteLocked || before.queueMutation !== null || before.pending !== null || before.compaction !== null))) return { state: "busy" };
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
      const confirmed = state.read();
      if (writableState.current !== state || document.hidden || confirmed[field] !== operation ||
          confirmed.privateStatus !== "ready" || confirmed.revision !== operation.draftRevision) {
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
    const snapshot = state.read();
    const current = snapshot.attachments;
    if (!canSend || snapshot.followup !== draft.followup || current.operationId !== null || current.pending !== null ||
      (state.hasPrivate && input.text !== snapshot.text.trim()) ||
      (input.attachmentIds.length > 0 && (files === null || sendAction === "steer")) ||
      input.attachmentIds.length !== current.items.length || input.attachmentIds.some((id, index) => id !== current.items[index]?.id) ||
      (input.text === "" && input.attachmentIds.length === 0) || interactiveMessageTextError(input.text) !== null) return;
    const request = { ...scope, request_id: conversationSessionMutationId(), text: input.text };
    showWindow(null);
    if (sendAction === "steer") {
      if (selectedSteer === null || steerTarget === undefined || interactiveTurnKey(selectedSteer) !== interactiveTurnKey(steerTarget)) return;
      void submit({ action: "steer", request: { ...request, expected_turn_id: selectedSteer.turn_id, expected_turn_epoch: selectedSteer.turn_epoch } });
    } else {
      const body = { ...request, model_option_ref: input.modelRef, question_ui: true as const,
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
    if (!allowed || !state.canEditDraft() || current.hasMore || current.tailIncomplete) return;
    const index = current.rowIndexes.get(key);
    const row = index === undefined ? undefined : current.rows[index];
    if (row?.kind !== "steer" || row.status !== "not_included") return;
    state.update((draft) => draft.text !== "" || draft.pending !== null || draft.attachments.items.length > 0
      ? draft : { ...draft, text: row.receipt.text, revision: draft.revision + 1 });
  }, [allowed, state]);

  const decide = useCallback(async (approval: InteractiveApproval, choice: InteractiveApprovalChoice) => {
    if (!canWrite || writableState.current !== state || document.hidden ||
        latest.current.approvals.get(approval.approval_id) !== approval || !humanApproval(approval) ||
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
        permission_revision: approval.permission_revision, ...choice });
      update(receipt.status === "approved" && choice.decision === "approve" && choice.approval_feedback?.trim()
        ? "approved_with_feedback" : receipt.status);
    } catch (cause) {
      const closure = interactiveApprovalClosure(cause);
      if (closure !== null) update(closure);
      else if (interactiveMutationUnconfirmed(cause)) update("unknown");
      else update(null, approvalLanguage === "zh" ? `审批未接纳（${interactiveErrorCode(cause)}）。`
        : `Approval decision was not accepted (${interactiveErrorCode(cause)}).`);
    } finally { reloadEvents(); }
  }, [canWrite, approvalLanguage, reloadEvents, runtime, scope, state]);
  const renderApproval = useCallback((row: InteractiveApprovalRow) => {
    const turn = row.approval.turn === undefined ? undefined : transcript.turns.get(interactiveTurnKey(row.approval.turn));
    const ended = row.feedbackPending === true && turn !== undefined && turn.state !== "queued" && !isInteractiveTurnActive(turn);
    return <InteractiveApprovalCard key={row.key} row={ended ? { ...row, turnEnded: true } : row}
      allowed={canWrite && (!nativeHistory || transcript.approvals.get(row.approval.approval_id) === row.approval)}
      language={approvalLanguage} pending={draft.approvals.get(row.approval.approval_id)}
      onDecision={(approval, choice) => void decide(approval, choice)} />;
  }, [canWrite, approvalLanguage, decide, draft.approvals, nativeHistory, transcript.approvals, transcript.turns]);

  function answerQuestion(row: InteractiveQuestionRow, answer: InteractiveQuestionAnswer) {
    const projection = latest.current;
    const latestQuestion = currentInteractiveQuestion(projection);
    if (!canAnswerQuestion || compactModel === null || latestQuestion?.key !== row.key ||
        writableState.current !== state || projection.hasMore || projection.tailIncomplete || hasInteractiveWork(projection)) return;
    const { question_id } = latestQuestion.question;
    const text = "text" in answer ? answer.text.trim() : "";
    if ("optionId" in answer ? !latestQuestion.question.options.some(({ option_id }) => option_id === answer.optionId)
      : text === "" || interactiveMessageTextError(text) !== null) return;
    showWindow(null);
    void submit({ action: "start", request: { ...scope, request_id: conversationSessionMutationId(), text,
      model_option_ref: compactModel.modelRef, question_reply: { ...latestQuestion.turn, question_id,
        ...("optionId" in answer ? { option_id: answer.optionId } : {}) } } });
  }

  const renderQuestion = (row: InteractiveQuestionRow) => {
    const open = currentQuestion?.key === row.key && (!working || pendingQuestion);
    const display = open ? currentQuestion : row;
    const messageIndex = transcript.rowIndexes.get(interactiveMessageKey(row.turn, row.question.question_id));
    const source = messageIndex === undefined || messageIndex < start || messageIndex >= end ? undefined : transcript.rows[messageIndex];
    const promptAlreadyVisible = source?.kind === "message" && source.message.role === "assistant" && source.message.complete &&
      !source.message.missingStart && source.message.text.trim() === display.question.prompt;
    return <InteractiveQuestionCard key={row.key} row={display} current={open} allowed={open && canAnswerQuestion}
      answered={answeredQuestions.has(row.key) || (open && pendingQuestion && draft.pending?.state === "accepted")}
      answeredByBeichen={answeredQuestions.get(row.key) === true}
      language={approvalLanguage} promptAlreadyVisible={promptAlreadyVisible} onAnswer={(answer) => answerQuestion(display, answer)}
      {...(questionDraft?.key === row.key && open ? { draft: questionDraft.input } : {})}
      {...(!open ? {} : { onEdit: (input: InteractiveQuestionDraft) => setQuestionDraft({ key: row.key, input }) })} />;
  };
  const questionIndex = currentQuestion === undefined ? undefined : transcript.rowIndexes.get(currentQuestion.key);
  const showCurrentQuestion = currentQuestion !== undefined && visible && !readIncomplete && (!working || pendingQuestion);

  const unknown = draft.pending?.state === "unknown" || draft.stop?.state === "unknown" || draft.compaction?.state === "unknown";
  const checkingStop = draft.stop?.state === "unknown";
  const waitField = checkingStop ? "stop" : "pending";
  const unknownOperation = checkingStop ? draft.stop : draft.pending?.state === "unknown" ? draft.pending : null;
  const unknownEnqueue = unknownOperation?.command.action === "queue";
  const sendStatus = sendStatusCheck?.pending === unknownOperation ? sendStatusCheck.status : null;
  const checkingSend = sendStatus === "reading_receipt" || sendStatus === "reading_events";
  const canCheckSend = visible && session.capabilities.send && session.state === "open" && !accessRevoked && !loading && !validating &&
    !checkingSend && (nativeHistory || !unknownEnqueue || runtime.queue !== undefined);
  const canReleaseSend = allowed && sendStatus === "no_receipt" && draft.privateStatus === "ready";
  async function checkSendStatus() {
    const eventReader = reader.current;
    if (!canCheckSend || eventReader === null || document.hidden || unknownOperation === null || state.read()[waitField] !== unknownOperation) return;
    const running = currentSendStatusCheck.current?.status;
    if (running === "reading_receipt" || running === "reading_events") return;
    if (!nativeHistory && unknownOperation.command.action === "queue") {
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
  const supplementalApprovals: InteractiveApprovalRow[] = [];
  const offscreenApprovals = [...transcript.approvals].flatMap(([id, approval]) => {
    const key = interactiveApprovalKey(id);
    const index = transcript.rowIndexes.get(key);
    const row = index === undefined ? undefined : transcript.rows[index];
    if (nativeHistory && (row?.kind !== "approval" || row.approval !== approval)) {
      supplementalApprovals.push({ kind: "approval", key, approval });
      return [];
    }
    if (index === undefined || (index >= start && index < end)) return [];
    const pending = draft.approvals.get(id);
    return row?.kind === "approval" && row.approval.expires_at_unix_ms > Date.now() &&
      (pending === undefined || pending === "submitting" || pending === "unknown") ? [row] : [];
  });
  const unavailableText = !session.capabilities.send ? "此会话不可发送"
    : sendAction === "steer" && selectedSteerUnavailable !== null ? selectedSteerUnavailable
      : sendAction !== "steer" && designSendBlocked !== null ? designSendBlocked
      : cliAttachments ? "官方 CLI 只接收文字，请移除附件或更换模型"
      : unknown ? "操作结果未确认"
      : directoryWriteLocked ? "会话管理操作尚未确认"
        : validating && !readIncomplete ? null : !tailReady ? "会话记录尚未确认" : draft.pending !== null ? "正在核对发送回执"
        : manualCompaction || draft.compaction !== null ? "上下文压缩尚未结束"
          : draft.queueMutation !== null ? "队列操作尚未确认" : attachmentLocked ? "附件操作尚未结束" : catalogMessage;

  return <section ref={attachmentDropTarget} className="interactive-session" aria-label={session.title}>
    <div className="interactive-session__messages" ref={messages} data-history-window={nativeHistory ? "" : undefined} onWheel={(event) => {
      if (!nativeHistory || !visible || viewEnd === null || event.defaultPrevented || event.ctrlKey || event.shiftKey ||
        event.deltaY <= Math.abs(event.deltaX)) return;
      const surface = event.currentTarget;
      if (surface.scrollHeight - surface.scrollTop - surface.clientHeight > 1 ||
        interactiveWheelStaysInChild(surface, event.nativeEvent.composedPath())) return;
      // A wheel tick at the bottom of a pinned page may not cause a DOM scroll event.
      showNewerFromScroll(surface);
    }} onScroll={(event) => {
      const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
      const remaining = scrollHeight - scrollTop - clientHeight;
      const nearTail = remaining < 72;
      const upward = scrollTop < previousScrollTop.current;
      const downward = scrollTop > previousScrollTop.current;
      previousScrollTop.current = scrollTop;
      // A delayed scroll event after our own tail jump can see a taller transcript.
      // Only leaving the tail freezes a page, not the arrival of more content.
      if (nativeHistory && viewEnd === null && upward && !nearTail && transcript.rows.length > 0) {
        readingAnchor.current = interactiveReadingAnchor(event.currentTarget);
        setViewEnd(end);
      }
      if (viewEnd !== null && downward && (end === transcript.rows.length ? nearTail : nativeHistory && remaining <= 1)) {
        showNewerFromScroll(event.currentTarget);
        return;
      }
      if (!nativeHistory || upward || nearTail) followTail.current = viewEnd === null && nearTail;
      if (nativeHistory && upward && scrollTop <= 64 && !nearTail) showOlder();
    }}>
      {!visible || readIncomplete || currentTools.length === 0 ? null : <InteractiveActiveTools rows={currentTools} onOpen={openRecord} />}
      {start > 0 || historyPrefix > 0 ? <div className="interactive-session__message-pages" aria-label="消息分页">
        <button type="button" className="interactive-session__control"
          disabled={nativeHistory && (!visible || !historyVerified || olderLoading)} onClick={showOlder}>
          <ArrowUp size={14} aria-hidden="true" />查看更早消息
        </button>
      </div> : null}
      {displayedRows.length === 0 && !showCurrentQuestion && readError === null && !transcript.tailIncomplete ? <p className="interactive-session__empty" role="status">
        {loading ? "正在读取会话" : historyPrefix > 0 ? "近期没有可显示的消息" : "暂无消息"}</p> : null}
      <ComputerUsePreviewProvider scope={!visible || readIncomplete || !nativeHistory ? null :
        { host: "workbench", ...scope, owner_epoch: session.owner_epoch, ...(design ? { design } : {}) }}>
      <SessionMessages rows={displayedRows} turns={transcript.turns} rounds={rounds} rowOffset={start} finalActions={finalActions}
        timing={transcript.timing}
        attachments={draft.attachments.known} steerCoverage={!readIncomplete} userAvatar={userAvatar}
        expressionScope={scope.project_id + "/" + scope.conversation_id}
        onFollowUp={!canEditDraft || draft.pending !== null ? undefined : (excerpt) => {
          if (!mount.current || !state.canEditDraft()) return;
          state.update((current) => current.pending !== null ? current : { ...current,
            text: (current.text ? current.text + "\n" : "") + excerpt, revision: current.revision + 1 });
        }}
        agents={!visible || readIncomplete ? undefined : agents} onOpenAgents={onOpenAgents}
        renderApproval={renderApproval} renderQuestion={renderQuestion} renderOriginals={renderOriginals} originalDeliveryKeys={originalDeliveryKeys}
        renderDeliveries={renderDeliveries}
        citationsForMessage={citationsForMessage}
        {...(allowed && draft.text === "" && draft.pending === null && draft.attachments.items.length === 0 ? { onRetrieveSteer: retrieveSteer } : {})}
        {...(onOpenAttachment === undefined ? {} : { onOpenAttachment })} />
      </ComputerUsePreviewProvider>
      {!visible || readIncomplete ? null : supplementalApprovals.map(renderApproval)}
      {showCurrentQuestion && questionIndex === undefined ? renderQuestion(currentQuestion) : null}
      {loading && transcript.hasMore ? <p role="status" className="interactive-session__empty">正在追读会话记录</p> : null}
      {liveStatus === undefined ? null : <InteractiveTurnActivity key={`${interactiveTurnKey(liveStatus)}/${liveStatus.state}`}
        turn={liveStatus} hasFinalReply={hasFinalReply} context={context} />}
    </div>
    <div className="interactive-session__footer">
      <div className="interactive-session__return">
        {!visible || readIncomplete ? null : offscreenApprovals.map((row) => <button type="button" key={row.key}
          className="interactive-session__control interactive-session__approval-link" lang={approvalLanguage}
          onClick={() => openRecord(row.key)}>{approvalLanguage === "zh" ? "查看待审批操作" : "View pending approval"}</button>)}
        {showCurrentQuestion && questionIndex !== undefined && (questionIndex < start || questionIndex >= end)
          ? <button type="button" className="interactive-session__control interactive-session__approval-link"
            onClick={() => openRecord(currentQuestion.key)}>{approvalLanguage === "zh" ? "查看待回答的问题" : "View the question"}</button> : null}
        {viewEnd !== null && end < transcript.rows.length ? <button type="button" className="interactive-session__control"
          onClick={() => showWindow(end + interactiveMessageWindowSize)}><ArrowDown size={14} aria-hidden="true" />较新消息</button> : null}
        {viewEnd !== null ? <button type="button" className="interactive-session__control" onClick={() => showWindow(null)}>
          <ArrowDown size={14} aria-hidden="true" />回到最新
        </button> : null}
      </div>
      {readError ? <p role="alert" data-history-error={readError}>{accessRevoked
        ? "无法读取这段对话：会话已不存在，或当前没有访问权限。可以新建对话继续。"
        : "这段对话的记录暂时无法读取。可重新读取，或新建对话继续。"}</p> : null}
      {olderLoading ? <p role="status">正在读取更早消息</p> : null}
      {olderError ? <p role="alert" data-history-error={olderError}>暂时无法读取更早的消息。</p> : null}
      {readError && !accessRevoked ? <button type="button" className="interactive-session__control"
        disabled={loading || validating} onClick={reloadEvents}>重新读取会话</button> : null}
      {onOpenNewConversation !== undefined && (readError !== null || transcript.tailIncomplete) ?
        <button type="button" className="interactive-session__control" onClick={onOpenNewConversation}>新建对话</button> : null}
      {catalogMessage && unavailableText !== catalogMessage ? <p role="status">{catalogMessage}</p> : null}
      {retryCatalog ? <button type="button" className="interactive-session__control" onClick={retryCatalog}>重新读取模型目录</button> : null}
      {transcript.tailIncomplete ? <p role="alert">这段对话的最后一条记录不完整。可以新建对话继续，原记录会保留。</p> : null}
      {unknownOperation !== null ? <p role="alert">{checkingStop ? "停止结果未确认，请先核对停止状态。" : unknownEnqueue ? "本次入队结果未确认，草稿已保留。请先核对发送状态，避免重复入队。"
        : "本次发送结果未确认，草稿已保留。请先核对发送状态，避免重复发送。"}</p>
        : unknown ? <p role="alert">本次操作的结果未确认，请勿重复提交。可切回这里核对，或新建对话处理其他事情。</p>
          : awaiting ? <p role="status">已接纳，等待会话记录更新。</p> : null}
      {unknownOperation !== null && visible && !accessRevoked ? <>
        {checkingSend ? <p role="status">正在核对原请求的回执。</p> : null}
        {sendStatus === "receipt_unavailable" ? <p role="alert">未能读取原操作的回执，结果仍未确认。</p> : null}
        {sendStatus === "no_receipt" ? <p role="status">{checkingStop ? "未找到原停止回执。解除本地等待不会再次请求停止，也不代表本轮已停止。" : "未找到原请求的回执，仍不能确认是否已接纳。解除等待不会重新提交，草稿会保留。"}</p> : null}
        {unknownEnqueue && !nativeHistory && runtime.queue === undefined ? <p role="status">当前环境无法查询原入队请求的回执。</p> : null}
        <button type="button" className="interactive-session__control" disabled={!canCheckSend} onClick={() => void checkSendStatus()}>{checkingStop ? "核对停止状态" : "核对发送状态"}</button>
        <button type="button" className="interactive-session__control" disabled={!canReleaseSend} onClick={releaseSendWait}>已核对，解除等待</button>
      </> : null}
      {draft.error ? <p role="alert">{draft.error}</p> : null}
      {voice.error ? <p role="alert">{workbenchVoiceError(voice.error)}</p> : null}
      {voice.limitReached ? <p role="status">已达录音上限，识别结果已加入草稿。</p> : null}
      {draft.attachments.error ? <p role="alert">{draft.attachments.error}</p> : null}
      {draft.attachments.pending && files ? <button type="button" className="interactive-session__control"
        disabled={!canWrite || draft.attachments.operationId !== null} onClick={() => void files.reconcile()}>核对原附件操作</button> : null}
      {runtime.queue === undefined || !historyVerified ? null : <InteractiveQueuePanel runtime={runtime.queue} scope={scope} state={state} modelNames={modelNames}
        {...(transcript.queue === undefined ? {} : { projection: transcript.queue })}
        canManage={canWrite && draft.pending === null && draft.stop === null && draft.compaction === null && !manualCompaction}
        canReadReceipt={canWrite} sendTarget={queueSendTarget}
        holdStartTemplate={holdDesignTemplate}
        onChanged={reloadEvents} />}
      {draft.privateStatus === "unavailable" ? <p role="alert">{canEditDraft
        ? "未能确认本机私有草稿是否已保存。可以编辑或清空；发送前须重新核对。"
        : "暂时无法读取本机私有草稿，已暂停发送。"}</p> : null}
      {draft.privateStatus === "denied" ? <p role="alert">本机草稿的身份或会话权限已失效，已隐藏草稿并暂停发送。</p> : null}
      {draft.privateStatus === "conflict" ? <p role="alert">本机已保存的草稿版本已变化。当前编辑未覆盖已保存的草稿，已暂停发送。</p> : null}
      {draft.privateStatus === "checking" ? <p role="status">正在核对本机草稿。</p> : null}
      {showDraftRecovery && (draft.privateStatus === "unavailable" || draft.privateStatus === "conflict" || draft.privateStatus === "denied") ?
        <button type="button" className="interactive-session__control" disabled={!canWrite} onClick={() => void state.recoverPrivate()}>
          {draft.privateStatus === "denied" ? "重新核对草稿权限" : "核对本机草稿"}
        </button> : null}
      {showDraftRecovery && draft.privateStatus === "conflict" && draft.pending === null ?
        <button type="button" className="interactive-session__control" disabled={!canWrite} onClick={() => void state.recoverPrivate(true)}>放弃当前编辑并载入已保存草稿</button> : null}
      {draft.privateDraftTooLarge ? <p role="alert">草稿超过本机保存容量，当前修改尚未保存。请在退出前缩短或另存。</p> : null}
      <InteractiveConversationComposer value={showDraft ? draft.text : ""} readOnly={!canEditDraft} onChange={(text) => {
        if (mount.current && canEditDraft && state.canEditDraft()) state.update((current) => current.text === text ? current
          : { ...current, text, revision: current.revision + 1 });
      }}
        catalog={catalog} displayOnlyCatalog={displayOnly} choice={draft.choice} onSelectModel={(choice) => state.update((current) => ({ ...current, choice }))}
        submission={sendAction} continuing={continuing}
        sending={draft.firstSend !== null || draft.pending?.state === "preparing" || draft.pending?.state === "submitting"} unavailableText={unavailableText}
        modelOptions={modelOptions}
        dropTarget={attachmentDropTarget} shortcutActive={visible}
        contextIndicator={<InteractiveContextIndicator value={!readIncomplete && context !== undefined ? contextMetrics : undefined}
          {...(contextModel === undefined || channelCapacity === undefined ? {} : { capacity: {
            modelRef: contextModel.modelRef, conversation: channelCapacity.conversation_window_tokens,
            channel: channelCapacity.channel_window_tokens, source: channelCapacity.channel_window_source,
          } })} />}
        {...(!showFollowup ? {} : { followup: {
          canSteer: steerUnavailable === null, canStop, onStop: () => void stop(),
          queueMode: continuing ? "continue" as const : working ? "queue" as const : "start" as const,
          ...(steerUnavailable === null ? {} : { steerUnavailable }),
          ...(!canEditDraft ? {} : { onSelect: (mode: "queue" | "steer") => {
            if (mode === "queue") state.update((current) => ({ ...current, followup: { mode } }));
            else if (steerTarget !== undefined && steerUnavailable === null) {
              const { turn_id, turn_epoch } = steerTarget;
              state.update((current) => ({ ...current, followup: { mode, turn: { turn_id, turn_epoch } } }));
            }
          } }),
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

