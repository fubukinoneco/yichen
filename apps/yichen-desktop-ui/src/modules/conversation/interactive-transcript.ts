import type {
  ApprovalSettlement, InteractiveApproval, InteractiveEvent, InteractiveEventPage, InteractiveMessagePart, InteractiveQuestion, InteractiveTool, InteractiveTurn,
  InteractiveTurnReceipt, InteractiveTurnRef, InteractiveWindowState, PluginNotice,
} from "../../platform/interactive-conversation-runtime.js";
import type { InteractiveItem, InteractiveLiveSnapshot } from "../../platform/interactive-items.js";
import type { InteractiveCompaction, InteractiveContext } from "../../platform/interactive-context.js";
import { usageStepKey, type InteractiveRequestDuration, type InteractiveUsage } from "../../platform/interactive-usage.js";
import type { InteractiveQueue, QueuePromotion } from "../../platform/interactive-queue-runtime.js";
import { validInteractiveTimingUpdate, type InteractiveTimingSegment } from "../../platform/interactive-timing.js";
import { publicInteractivePlan, type InteractivePlan } from "./interactive-plan.js";

type Message = Omit<InteractiveMessagePart, "part_index"> & Readonly<{ nextPart: number; typed?: true; missingStart?: true;
  inputSource?: "beichen" | "unconfirmed" }>;
type MessageRow = Readonly<{ kind: "message"; key: string; message: Message }>;
type ToolRow = Readonly<{ kind: "tool"; key: string; tool: Omit<InteractiveTool, "state"> & { state: InteractiveTool["state"] | "proposed" } }>;
type ReasoningRow = Readonly<{ kind: "reasoning"; key: string; turn: InteractiveTurnRef; complete: boolean }>;
type CompactionRow = Readonly<{ kind: "compaction"; key: string; compaction: InteractiveCompaction }>;
type TurnIssueRow = Readonly<{ kind: "turn_issue"; key: string; turn: InteractiveTurn; context?: InteractiveContext }>;
type SteerReceipt = Extract<InteractiveTurnReceipt, { action: "steer" }> | QueuePromotion;
export type InteractiveSteerRow = Readonly<{ kind: "steer"; key: string; receipt: SteerReceipt;
  status: "accepted" | "included" | "not_included" | "unknown" }>;
type PluginNoticeRow = Readonly<{ kind: "plugin_notice"; key: string; notice: PluginNotice; turn?: InteractiveTurnRef }>;
export type InteractiveApprovalRow = Readonly<{ kind: "approval"; key: string; approval: InteractiveApproval;
  settlement?: ApprovalSettlement["status"]; decisionSource?: ApprovalSettlement["decision_source"];
  reviewerReason?: string; feedbackPending?: boolean; turnEnded?: true }>;
export type InteractiveQuestionRow = Readonly<{ kind: "question"; key: string; question: InteractiveQuestion; turn: InteractiveTurnRef }>;
export type InteractiveTranscriptRow = MessageRow | ToolRow | ReasoningRow | CompactionRow | TurnIssueRow | InteractiveSteerRow |
  PluginNoticeRow | InteractiveApprovalRow | InteractiveQuestionRow;
export type InteractiveHistoryBuffer = Readonly<{
  startSequence: number; events: readonly InteractiveEvent[]; confirmed: boolean; state?: InteractiveWindowState;
}>;
export type InteractiveTranscript = Readonly<{
  cursor: number;
  hasMore: boolean;
  tailIncomplete: boolean;
  inspectorIncomplete: boolean;
  canContinue: boolean;
  rows: readonly InteractiveTranscriptRow[];
  rowIndexes: ReadonlyMap<string, number>;
  turns: ReadonlyMap<string, InteractiveTurn>;
  receipts: ReadonlyMap<string, InteractiveTurnReceipt>;
  pendingSteers: ReadonlyMap<string, readonly string[]>;
  approvals: ReadonlyMap<string, InteractiveApproval>;
  usage: ReadonlyMap<string, InteractiveUsage>;
  timing: ReadonlyMap<string, InteractiveTimingSegment>;
  requestDurations: ReadonlyMap<string, InteractiveRequestDuration | null>;
  toolNames: ReadonlyMap<string, string>;
  activeTools: ReadonlyMap<string, ToolRow>;
  plans: ReadonlyMap<string, InteractivePlan>;
  queue?: InteractiveQueue;
  activatedQueueModel?: Readonly<{ turnKey: string; modelRef: string }> | null;
  context?: InteractiveContext;
  compacting: ReadonlyMap<string, string>;
  live: InteractiveLiveSnapshot;
  history?: InteractiveHistoryBuffer;
}>;

export function emptyInteractiveTranscript(): InteractiveTranscript {
  return { cursor: 0, hasMore: false, tailIncomplete: false, inspectorIncomplete: false, canContinue: false, rows: [], rowIndexes: new Map(), turns: new Map(),
    receipts: new Map(), approvals: new Map(), usage: new Map(), timing: new Map(), toolNames: new Map(), activeTools: new Map(), plans: new Map(),
    pendingSteers: new Map(), compacting: new Map(), requestDurations: new Map(), live: { revision: 0, items: [] } };
}

export function interactiveTurnKey(turn: InteractiveTurnRef): string {
  return `${turn.turn_id}/${turn.turn_epoch}`;
}

export function interactiveToolKey(turn: InteractiveTurnRef, effectId: string): string {
  return "tool/" + interactiveTurnKey(turn) + "/" + effectId;
}

export function isInteractiveTurnActive(turn: InteractiveTurn): boolean {
  return ["running", "waiting_model", "waiting_tool", "waiting_approval", "cancelling"].includes(turn.state);
}

export function hasNoInteractiveReceiptAtTail(transcript: InteractiveTranscript, requestId: string): boolean {
  return !transcript.hasMore && !transcript.tailIncomplete && !interactiveReceipt(transcript, requestId) &&
    (transcript.history === undefined || transcript.history.state?.receipts.get(requestId)?.missing === true);
}

export function interactiveReceipt(transcript: InteractiveTranscript, requestId: string): InteractiveTurnReceipt | undefined {
  const lookup = transcript.history?.state?.receipts.get(requestId);
  return lookup === undefined ? transcript.receipts.get(requestId) : lookup.receipt ?? undefined;
}

export function currentInteractiveTurns(transcript: InteractiveTranscript): readonly InteractiveTurn[] {
  const snapshot = transcript.history?.state;
  if (snapshot === undefined) return [...transcript.turns.values()];
  return snapshot.activeTurns.map((turn) => {
    const detail = transcript.turns.get(interactiveTurnKey(turn));
    return detail?.state === turn.state ? detail : turn;
  });
}

export function withInteractiveHistory(transcript: InteractiveTranscript, history: InteractiveHistoryBuffer): InteractiveTranscript {
  const snapshot = history.state;
  if (snapshot === undefined) return { ...transcript, history };
  const approvals = new Map(snapshot.approvals.map((approval) => {
    const index = transcript.rowIndexes.get(interactiveApprovalKey(approval.approval_id));
    const row = index === undefined ? undefined : transcript.rows[index];
    const current = row?.kind === "approval" && JSON.stringify(row.approval) === JSON.stringify(approval) ? row.approval : approval;
    return [approval.approval_id, current];
  }));
  const context = snapshot.context ?? transcript.context;
  return { ...transcript, history, approvals, ...(context === undefined ? {} : { context }) };
}

export function interactiveStopTarget(transcript: InteractiveTranscript): InteractiveTurn | undefined {
  const turns = currentInteractiveTurns(transcript);
  const active = turns.filter(isInteractiveTurnActive);
  if (active.length) return active.length === 1 ? active[0] : undefined;
  const waiting = new Set(transcript.queue?.entries.map(interactiveTurnKey));
  const admitted = turns.filter(turn => turn.state === "queued" && !waiting.has(interactiveTurnKey(turn)));
  return admitted.length === 1 ? admitted[0] : undefined;
}

export function isInteractiveTurnIssue(turn: InteractiveTurn): boolean {
  return turn.state === "failed" || turn.state === "unknown";
}

export function isClosedUnconfirmedClick(turn: InteractiveTurn): boolean {
  return turn.state === "unknown" && turn.code === "llm.interactive.browser_click_outcome_unknown";
}

export function isInteractiveReplyRepair(turn: InteractiveTurn): boolean {
  return turn.state === "waiting_model" && (turn.code === "llm.interactive.tool_arguments_repairing" ||
    turn.code?.startsWith("llm.interactive.reply_repairing.") === true);
}

export function hasInteractiveWork(transcript: InteractiveTranscript, includeUnclaimedQueue = true): boolean {
  const queue = transcript.queue;
  const waitingCountsAsWork = includeUnclaimedQueue && queue?.paused !== true;
  if (waitingCountsAsWork && queue !== undefined && queue.entries.length > 0) return true;
  const waiting = new Set(queue?.entries.map(interactiveTurnKey));
  for (const turn of currentInteractiveTurns(transcript)) {
    if (isInteractiveTurnActive(turn) || (turn.state === "queued" && (waitingCountsAsWork || !waiting.has(interactiveTurnKey(turn))))) return true;
  }
  if (transcript.history?.state !== undefined) return false;
  for (const receipt of transcript.receipts.values()) {
    if ((receipt.action === "start" || receipt.action === "context.compact" || (receipt.action === "queue" && queue === undefined)) &&
        !transcript.turns.has(interactiveTurnKey(receipt))) return true;
  }
  return false;
}

export function interactiveMessageKey(item: InteractiveTurnRef, id: string): string { return "message/" + interactiveTurnKey(item) + "/" + id; }
function steerKey(item: InteractiveTurnRef, id: string): string { return "steer/" + interactiveTurnKey(item) + "/" + id; }
export function interactiveApprovalKey(id: string): string { return "approval/" + id; }
export function interactiveQuestionKey(turn: InteractiveTurnRef, questionId: string): string { return "question/" + interactiveTurnKey(turn) + "/" + questionId; }

function terminal(turn: InteractiveTurn): boolean { return turn.state !== "queued" && !isInteractiveTurnActive(turn); }

function questionRow(turn: InteractiveTurn | undefined): InteractiveQuestionRow | undefined {
  const question = turn?.workbench_question;
  if (turn === undefined || turn.state !== "completed" || question === undefined || turn.final_item_id !== question.question_id) return undefined;
  const { turn_id, turn_epoch } = turn;
  return { kind: "question", key: interactiveQuestionKey(turn, question.question_id), question, turn: { turn_id, turn_epoch } };
}

export function currentInteractiveQuestion(transcript: InteractiveTranscript): InteractiveQuestionRow | undefined {
  if (transcript.history !== undefined) return questionRow(transcript.history.confirmed ? transcript.history.state?.terminal : undefined);
  // The legacy event port retains the turn map in admission order.
  return questionRow(Array.from(transcript.turns.values()).at(-1));
}

function messageFromItem(item: InteractiveItem, text: string, complete: boolean, nextPart: number): Message {
  return { turn_id: item.turn_id, turn_epoch: item.turn_epoch, item_id: item.item_id, message_id: item.item_id,
    role: item.item_type === "user_message" ? "user" : "assistant", text,
    attachmentIds: item.attachment_ids ?? [], complete, nextPart, typed: true,
    ...(item.channel === undefined ? {} : { channel: item.channel }) };
}

export function displayInteractiveRows(transcript: InteractiveTranscript, start = 0, end = transcript.rows.length,
  followLive = true): readonly InteractiveTranscriptRow[] {
  const window = start === 0 && end === transcript.rows.length ? transcript.rows : transcript.rows.slice(start, end);
  if (!followLive || transcript.hasMore || transcript.tailIncomplete || transcript.live.items.length === 0) return window;
  const rows = [...window];
  for (const item of transcript.live.items) {
    const turn = transcript.turns.get(interactiveTurnKey(item));
    if (turn !== undefined && turn.state !== "queued" && !isInteractiveTurnActive(turn)) continue;
    const key = interactiveMessageKey(item, item.item_id);
    const absolute = transcript.rowIndexes.get(key);
    if (absolute !== undefined && (absolute < start || absolute >= end)) continue;
    const index = absolute === undefined ? undefined : absolute - start;
    const current = index === undefined ? undefined : rows[index];
    // The live snapshot is a full, transient preview of this item, not another message part.
    if (current?.kind === "message" && (current.message.complete || current.message.text.length >= (item.text?.length ?? 0))) continue;
    const row: MessageRow = { kind: "message", key, message: messageFromItem(item, item.text ?? "", false, 0) };
    if (index === undefined) rows.push(row);
    else rows[index] = row;
  }
  return rows;
}

// The provider remains in waiting_model while the visible answer grows.
// Keep the message's own progress label instead of a second waiting timer.
export function hasVisibleInteractivePreview(rows: readonly InteractiveTranscriptRow[], turn: InteractiveTurn): boolean {
  if (turn.state !== "waiting_model" || turn.code != null) return false;
  const key = interactiveTurnKey(turn);
  return rows.some((row) => row.kind === "message" && row.message.role === "assistant" &&
    !row.message.complete && !row.message.missingStart && row.message.nextPart === 0 &&
    interactiveTurnKey(row.message) === key && /\S/u.test(row.message.text));
}

export function mergeInteractiveEvents(previous: InteractiveTranscript, page: InteractiveEventPage): InteractiveTranscript {
  return mergeInteractiveEventPages(previous, [page]);
}

export function checkInteractivePageCursor(cursor: number, page: InteractiveEventPage): void {
  if (page.nextSequence !== cursor + page.events.length ||
      page.events.some((event, index) => event.sequence !== cursor + index + 1) || (page.hasMore && page.events.length === 0)) {
    throw new Error("llm.interactive.event_gap");
  }
}

export function advanceInteractiveLive(before: InteractiveLiveSnapshot, next?: InteractiveLiveSnapshot): InteractiveLiveSnapshot {
  return next !== undefined && (next.revision > before.revision || (next.revision === 0 && before.revision > 0)) ? next : before;
}

export function mergeInteractiveEventPages(previous: InteractiveTranscript, pages: readonly InteractiveEventPage[]): InteractiveTranscript {
  const accepted: InteractiveEventPage[] = [];
  let cursor = previous.cursor;
  let hasMore = previous.hasMore;
  let tailIncomplete = previous.tailIncomplete;
  let canContinue = previous.canContinue;
  let live = previous.live;
  for (const page of pages) {
    // Old cursor responses can arrive after a newer read; never project their rows twice.
    if (page.nextSequence < cursor || (page.events.length > 0 && page.nextSequence === cursor)) continue;
    checkInteractivePageCursor(cursor, page);
    cursor = page.nextSequence;
    hasMore = page.hasMore;
    tailIncomplete = page.tailIncomplete;
    canContinue = page.canContinue ?? canContinue;
    live = advanceInteractiveLive(live, page.live);
    accepted.push(page);
  }
  let rows: InteractiveTranscriptRow[] | undefined;
  let rowIndexes: Map<string, number> | undefined;
  let turns: Map<string, InteractiveTurn> | undefined;
  let receipts: Map<string, InteractiveTurnReceipt> | undefined;
  let pendingSteers: Map<string, readonly string[]> | undefined;
  let approvals: Map<string, InteractiveApproval> | undefined;
  let usage: Map<string, InteractiveUsage> | undefined;
  let timing: Map<string, InteractiveTimingSegment> | undefined;
  let requestDurations: Map<string, InteractiveRequestDuration | null> | undefined;
  let toolNames: Map<string, string> | undefined;
  let activeTools: Map<string, ToolRow> | undefined;
  let plans: Map<string, InteractivePlan> | undefined;
  let compacting: Map<string, string> | undefined;
  let queue = previous.queue;
  let activatedQueueModel = previous.activatedQueueModel ?? null;
  let context = previous.context;
  let inspectorIncomplete = previous.inspectorIncomplete;

  function find(key: string) {
    const index = (rowIndexes ?? previous.rowIndexes).get(key);
    return index === undefined ? undefined : (rows ?? previous.rows)[index];
  }
  function inputSource(message: Message, prior?: InteractiveTranscriptRow): Message["inputSource"] {
    const ledger = receipts ?? previous.receipts;
    const turn = interactiveTurnKey(message);
    const receipt = ledger.get(message.message_id);
    // The initial reply item uses its start request ID. A later input in the same turn need not share its author.
    if (receipt !== undefined && interactiveTurnKey(receipt) === turn) {
      return receipt.action === "start" && receipt.question_reply !== undefined ? receipt.answer_source : undefined;
    }
    if (prior?.kind === "message") return prior.message.inputSource;
    if (!message.typed || (previous.history?.startSequence ?? 0) === 0 ||
        find(steerKey(message, message.message_id))?.kind === "steer") return undefined;
    // A cold suffix can omit the first input's receipt. Do not guess its author until the older page is read.
    for (const command of ledger.values()) {
      if ((command.action === "start" || command.action === "queue") && interactiveTurnKey(command) === turn) return undefined;
    }
    if (!(rows ?? previous.rows).some((row) => row.kind === "message" && row.message.role === "user" &&
        interactiveTurnKey(row.message) === turn)) return "unconfirmed";
    return undefined;
  }
  function put(row: InteractiveTranscriptRow, finalUserItem = false) {
    rows ??= [...previous.rows];
    const index = (rowIndexes ?? previous.rowIndexes).get(row.key);
    if (row.kind === "message" && row.message.role === "user") {
      const source = inputSource(row.message, index === undefined ? undefined : rows[index]);
      if (source !== undefined) row = { ...row, message: { ...row.message, inputSource: source } };
    }
    if (index === undefined) { (rowIndexes ??= new Map(previous.rowIndexes)).set(row.key, rows.length); rows.push(row); }
    else rows[index] = row;
    if (row.kind === "message" && row.message.role === "user" && row.message.complete && !row.message.missingStart) {
      const steer = find(steerKey(row.message, row.message.message_id));
      if (steer?.kind === "steer" && steer.status === "accepted" &&
          (!("entry_id" in steer.receipt) || (finalUserItem && row.message.attachmentIds.length === 0))) {
        put({ ...steer, status: steer.receipt.text === row.message.text ? "included" : "unknown" });
      }
    } else if (row.kind === "message" && row.message.role === "assistant" && row.message.complete && !row.message.missingStart) {
      const key = interactiveTurnKey(row.message);
      const plan = publicInteractivePlan(row.message.text);
      if (plan !== undefined) (plans ??= new Map(previous.plans)).set(key, { rowKey: row.key, text: plan });
      else if ((plans ?? previous.plans).get(key)?.rowKey === row.key) (plans ??= new Map(previous.plans)).delete(key);
    }
  }
  function admitSteer(receipt: SteerReceipt) {
    const turnKey = interactiveTurnKey(receipt);
    const key = steerKey(receipt, receipt.request_id);
    const existing = find(key);
    if (existing !== undefined) {
      if (existing.kind !== "steer" || existing.receipt.text !== receipt.text ||
          ("entry_id" in existing.receipt ? existing.receipt.entry_id : null) !== ("entry_id" in receipt ? receipt.entry_id : null)) {
        throw new Error("llm.interactive.receipt_conflict");
      }
      return;
    }
    const turn = (turns ?? previous.turns).get(turnKey);
    const outOfOrder = (turn !== undefined && terminal(turn)) || find(interactiveMessageKey(receipt, receipt.request_id)) !== undefined;
    put({ kind: "steer", key, receipt, status: outOfOrder ? "unknown" : "accepted" });
    if (!outOfOrder) {
      const pending = pendingSteers ??= new Map(previous.pendingSteers);
      pending.set(turnKey, [...(pending.get(turnKey) ?? []), key]);
    }
  }
  function putTool(tool: ToolRow["tool"], typed = false) {
    const key = interactiveToolKey(tool, tool.effect_id);
    const old = find(key);
    if (old !== undefined && (old.kind !== "tool" || old.tool.descriptor_ref !== tool.descriptor_ref)) throw new Error("llm.interactive.event_conflict");
    if (typed && old?.kind === "tool" && (tool.state === "proposed" || old.tool.state === tool.state)) return;
    if (old === undefined) (toolNames ??= new Map(previous.toolNames)).set(key, tool.descriptor_ref);
    const row: ToolRow = { kind: "tool", key, tool };
    const turn = (turns ?? previous.turns).get(interactiveTurnKey(tool));
    if ((tool.state === "proposed" || tool.state === "waiting_approval" || tool.state === "running") &&
      (turn === undefined || turn.state === "queued" || isInteractiveTurnActive(turn))) {
      (activeTools ??= new Map(previous.activeTools)).set(key, row);
    } else if ((activeTools ?? previous.activeTools).has(key)) {
      (activeTools ??= new Map(previous.activeTools)).delete(key);
    }
    put(row);
  }

  function apply(event: InteractiveEvent) {
    inspectorIncomplete ||= event.inspectorIncomplete === true;
    const spans = event.kind === "timing.segment" ? [event.payload] : "timing" in event ? event.timing : undefined;
    for (const span of spans ?? []) {
      if (span.lane_agent_uid !== undefined) continue;
      const before = (timing ?? previous.timing).get(span.segment_id);
      if (before !== undefined && !validInteractiveTimingUpdate(before, span)) {
        inspectorIncomplete = true;
        continue;
      }
      (timing ??= new Map(previous.timing)).set(span.segment_id, span);
      if (span.state === "completed" && span.duration_ms !== null && span.model_step_id !== undefined &&
          (span.kind === "model" || span.kind === "compaction")) {
        const key = interactiveTurnKey(span) + "/" + span.model_step_id;
        const current = requestDurations ?? previous.requestDurations;
        const kind = span.kind === "model" && span.approval_id !== undefined ? "approval_review" : span.kind;
        // Ambiguous physical spans cannot stand in for a request's usage clock.
        (requestDurations ??= new Map(previous.requestDurations)).set(key,
          current.has(key) ? null : { kind, durationMs: span.duration_ms });
      }
    }
    if (event.kind === "item.started" || event.kind === "item.completed") {
      const item = event.payload;
      const started = event.kind === "item.started";
      if (item.item_type === "reasoning") {
        const key = "reasoning/" + interactiveTurnKey(item) + "/" + item.item_id;
        put({ kind: "reasoning", key, turn: { turn_id: item.turn_id, turn_epoch: item.turn_epoch }, complete: !started && item.complete !== false });
      } else if (item.item_type === "tool_call" || item.item_type === "tool_result") {
        if (item.call_id === undefined || item.descriptor_ref === undefined) throw new Error("llm.interactive.event_conflict");
        putTool({ turn_id: item.turn_id, turn_epoch: item.turn_epoch, effect_id: item.call_id,
          descriptor_ref: item.descriptor_ref, state: item.status ?? "proposed" }, true);
      } else {
        const key = interactiveMessageKey(item, item.item_id);
        const old = find(key);
        const prior = old?.kind === "message" && old.message.typed ? old.message : undefined;
        const part = item.part_index ?? 0;
        const message = messageFromItem(item, (prior?.text ?? "") + (item.text ?? ""), !started && item.complete !== false, started ? 0 : part + 1);
        const missingStart = prior?.missingStart === true || (prior === undefined && part > 0 && (previous.history?.startSequence ?? 0) > 0);
        if (prior?.complete || (started && prior !== undefined) || (!started && part !== (prior?.nextPart ?? (missingStart ? part : 0))) ||
            (prior !== undefined && (prior.role !== message.role ||
              (prior.nextPart > 0 && prior.channel !== message.channel) ||
              (prior.channel !== undefined && message.channel !== undefined && prior.channel !== message.channel)))) {
          throw new Error("llm.interactive.message_gap");
        }
        put({ kind: "message", key, message: { ...message, ...(missingStart ? { missingStart: true } : {}),
          ...(prior === undefined || item.attachment_ids !== undefined ? {} : { attachmentIds: prior.attachmentIds }) } },
          !started && item.complete === true);
      }
    } else if (event.kind === "queue.state") {
      const { activated, promotion, ...snapshot } = event.payload;
      if (promotion !== undefined) admitSteer(promotion);
      if (activated !== undefined) {
        const key = interactiveTurnKey(activated);
        // Activation removes the entry. Only its immediately preceding revision identifies the selected model.
        const entry = queue && queue.revision + 1 === snapshot.revision
          ? queue.entries.find((item) => interactiveTurnKey(item) === key) : undefined;
        activatedQueueModel = entry?.model_option_ref ? { turnKey: key, modelRef: entry.model_option_ref } : null;
        if (!(turns ?? previous.turns).has(key)) (turns ??= new Map(previous.turns)).set(key, { ...activated, state: "queued", code: null });
      }
      if (snapshot.revision >= (queue?.revision ?? -1)) queue = snapshot;
    } else if (event.kind === "model.usage") {
      // A later observation updates, rather than counts, the same physical request.
      const key = usageStepKey(event.payload);
      const before = (usage ?? previous.usage).get(key);
      if (before !== undefined && (before.kind !== event.payload.kind || before.approval_id !== event.payload.approval_id)) inspectorIncomplete = true;
      else (usage ??= new Map(previous.usage)).set(key, event.payload);
    } else if (event.kind === "context.state") {
      context = event.payload;
    } else if (event.kind === "compaction.state") {
      const compaction = event.payload;
      const turn = interactiveTurnKey(compaction);
      const current = (compacting ?? previous.compacting).get(turn);
      const key = current ?? ("compaction/" + event.eventId);
      put({ kind: "compaction", key, compaction });
      if (compaction.state === "started") (compacting ??= new Map(previous.compacting)).set(turn, key);
      else if (current !== undefined) (compacting ??= new Map(previous.compacting)).delete(turn);
    } else if (event.kind === "turn.command") {
      const receipt = event.payload;
      const before = (receipts ?? previous.receipts).get(receipt.request_id);
      if (before !== undefined && JSON.stringify(before) !== JSON.stringify(receipt)) throw new Error("llm.interactive.receipt_conflict");
      (receipts ??= new Map(previous.receipts)).set(receipt.request_id, receipt);
      if (receipt.action === "steer" && before === undefined) admitSteer(receipt);
    } else if (event.kind === "turn.state") {
      const key = interactiveTurnKey(event.payload);
      (turns ??= new Map(previous.turns)).set(key, event.payload);
      const question = questionRow(event.payload);
      if (question !== undefined) put(question);
      if (terminal(event.payload)) {
        if (activatedQueueModel?.turnKey === key) activatedQueueModel = null;
        const unresolved = (pendingSteers ?? previous.pendingSteers).get(key);
        if (unresolved !== undefined) {
          // A contiguous receipt-to-terminal range proves which steers never became a complete user item.
          for (const steerKey of unresolved) {
            const row = find(steerKey);
            if (row?.kind === "steer" && row.status === "accepted") put({ ...row, status: "not_included" });
          }
          (pendingSteers ??= new Map(previous.pendingSteers)).delete(key);
        }
        for (const [id, row] of activeTools ?? previous.activeTools) {
          if (interactiveTurnKey(row.tool) === key) (activeTools ??= new Map(previous.activeTools)).delete(id);
        }
        for (const [id, approval] of approvals ?? previous.approvals) {
          if (approval.turn === undefined || interactiveTurnKey(approval.turn) !== key) continue;
          const row = find(interactiveApprovalKey(id));
          if (row?.kind === "approval") put({ ...row, turnEnded: true });
          (approvals ??= new Map(previous.approvals)).delete(id);
        }
      }
    } else if (event.kind === "approval.requested") {
      const incoming = event.payload;
      const key = interactiveApprovalKey(incoming.approval_id);
      const row = find(key);
      const before = row?.kind === "approval" ? row.approval : undefined;
      const renewedForHuman = before?.mode === "auto_review" && incoming.mode === "user_approval" &&
        incoming.reason_code !== undefined && incoming.expires_at_unix_ms > before.expires_at_unix_ms;
      if (before !== undefined && (before.action_sha256 !== incoming.action_sha256 || before.permission_revision !== incoming.permission_revision ||
        (!renewedForHuman && before.expires_at_unix_ms !== incoming.expires_at_unix_ms) || before.action !== incoming.action || before.ref !== incoming.ref ||
        (before.turn !== undefined && incoming.turn !== undefined && interactiveTurnKey(before.turn) !== interactiveTurnKey(incoming.turn)) ||
        (before.mode === "user_approval" && incoming.mode !== before.mode))) throw new Error("llm.interactive.approval_conflict");
      if (row?.kind === "approval" && row.settlement !== undefined) return;
      const approval = incoming.turn === undefined && before?.turn !== undefined ? { ...incoming, turn: before.turn } : incoming;
      const turn = approval.turn === undefined ? undefined : (turns ?? previous.turns).get(interactiveTurnKey(approval.turn));
      const turnEnded = (row?.kind === "approval" && row.turnEnded === true) || (turn !== undefined && terminal(turn));
      put({ kind: "approval", key, approval, ...(turnEnded ? { turnEnded: true } : {}) });
      if (!turnEnded) (approvals ??= new Map(previous.approvals)).set(approval.approval_id, approval);
    } else if (event.kind === "approval.resolved") {
      const key = interactiveApprovalKey(event.payload.approval_id);
      // A decision can settle an owner-projected approval older than the visible suffix.
      const prior = find(key);
      const supplied = previous.history?.state?.approvals.find((approval) => approval.approval_id === event.payload.approval_id);
      const row: InteractiveApprovalRow | undefined = prior?.kind === "approval" ? prior
        : supplied === undefined ? undefined : { kind: "approval", key, approval: supplied };
      if (row !== undefined) {
        if (row.approval.action_sha256 !== event.payload.action_sha256 ||
          row.approval.permission_revision !== event.payload.permission_revision) throw new Error("llm.interactive.approval_conflict");
        const { settlement, decisionSource: earlierDecisionSource, ...card } = row;
        if (settlement === undefined || settlement === "approved") {
          const { status, decision_source, feedback_pending, reviewer_reason } = event.payload;
          const decisionSource = status === "approved" || status === "denied" ? decision_source : earlierDecisionSource;
          put({ ...card, settlement: status, feedbackPending: feedback_pending === true,
            ...(decisionSource === undefined ? {} : { decisionSource }),
            ...(reviewer_reason === undefined ? {} : { reviewerReason: reviewer_reason }) });
        }
        if ((approvals ?? previous.approvals).has(event.payload.approval_id))
          (approvals ??= new Map(previous.approvals)).delete(event.payload.approval_id);
      }
    } else if (event.kind === "message") {
      const part = event.payload;
      const key = interactiveMessageKey(part, part.item_id ?? part.message_id);
      const before = find(key);
      if (before !== undefined && before.kind !== "message") throw new Error("llm.interactive.event_conflict");
      const message = before?.message;
      if (message?.typed === true) return;
      const missingStart = message?.missingStart === true ||
        (message === undefined && part.part_index > 0 && (previous.history?.startSequence ?? 0) > 0);
      if (part.part_index !== (message?.nextPart ?? (missingStart ? part.part_index : 0)) || message?.complete === true ||
        (message !== undefined && message.role !== part.role)) throw new Error("llm.interactive.message_gap");
      const { part_index, ...fields } = part;
      const entry: MessageRow = { kind: "message", key, message: { ...fields, attachmentIds: message?.attachmentIds ?? part.attachmentIds,
        text: `${message?.text ?? ""}${part.text}`, nextPart: part_index + 1, ...(missingStart ? { missingStart: true } : {}) } };
      put(entry);
    } else if (event.kind === "tool.state") {
      putTool(event.payload);
    }
    if (event.kind === "tool.state" || event.kind === "turn.state") {
      for (const notice of event.pluginNotices ?? []) {
        put({ kind: "plugin_notice", key: `plugin-notice/${event.eventId}/${notice.plugin_id}/${notice.hook_id}`, notice, turn: event.payload });
      }
    }
    if (event.kind === "turn.state" && (isInteractiveTurnIssue(event.payload) || isInteractiveReplyRepair(event.payload) ||
        event.payload.state === "interrupted")) {
      const turn = event.payload;
      const key = interactiveTurnKey(turn);
      // Keep the budget explanation tied to this turn when later context arrives.
      const relevantContext = turn.code === "llm.interactive.context_limit_reached" && context !== undefined && interactiveTurnKey(context) === key
        ? context : undefined;
      const rowKey = isInteractiveReplyRepair(turn) ? `reply-repair/${event.eventId}` : `turn-issue/${key}`;
      put({ kind: "turn_issue", key: rowKey, turn, ...(relevantContext === undefined ? {} : { context: relevantContext }) });
    }
  }
  for (const page of accepted) {
    for (const event of page.events) apply(event);
    const currentRevision = queue?.revision ?? -1;
    if (page.queue !== undefined && (page.queue.revision > currentRevision ||
      (page.events.length > 0 && page.queue.revision === currentRevision))) queue = page.queue;
  }
  if (cursor === previous.cursor && hasMore === previous.hasMore && tailIncomplete === previous.tailIncomplete && canContinue === previous.canContinue &&
      live === previous.live && queue === previous.queue) return previous;
  return { ...previous, cursor, hasMore, tailIncomplete, inspectorIncomplete, canContinue, rows: rows ?? previous.rows, rowIndexes: rowIndexes ?? previous.rowIndexes, turns: turns ?? previous.turns,
    receipts: receipts ?? previous.receipts, pendingSteers: pendingSteers ?? previous.pendingSteers,
    approvals: approvals ?? previous.approvals, usage: usage ?? previous.usage, timing: timing ?? previous.timing,
    requestDurations: requestDurations ?? previous.requestDurations, toolNames: toolNames ?? previous.toolNames,
    activeTools: activeTools ?? previous.activeTools, plans: plans ?? previous.plans,
    live, activatedQueueModel, compacting: compacting ?? previous.compacting, ...(queue === undefined ? {} : { queue }), ...(context === undefined ? {} : { context }) };
}
