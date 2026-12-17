import type { InteractiveConversationRef, InteractiveConversationRuntime, InteractiveEventPage, InteractiveHistoryPage, InteractiveWindowState } from "../../platform/interactive-conversation-runtime.js";
import { siblingCreationSequence } from "./interactive-directory.js";
import { interactiveErrorCode } from "./interactive-session-state.js";
import { advanceInteractiveLive, checkInteractivePageCursor, emptyInteractiveTranscript, hasInteractiveWork, mergeInteractiveEventPages,
  withInteractiveHistory, type InteractiveHistoryBuffer, type InteractiveTranscript } from "./interactive-transcript.js";

const pageSize = 50;
const burstSize = 6;
const pageDelay = 16;
const burstDelay = 160;
const idleDelay = 2_000;
const unavailableReadDelays = [500, 1_500, 3_000, 6_000] as const;

export function interactiveReadRevoked(code: string): boolean {
  return /[_.](denied|closed|not_found|scope_changed|context_changed|identity_changed)$/u.test(code) ||
    code === "identity.authentication_required" || code === "conversation.framework.local_owner_required" ||
    code === "validation.session_unavailable";
}

function equivalentState(first?: InteractiveWindowState, second?: InteractiveWindowState): boolean {
  if (first === undefined || second === undefined) return first === second;
  return JSON.stringify({ ...first, receipts: [...first.receipts] }) === JSON.stringify({ ...second, receipts: [...second.receipts] });
}

export function createInteractiveEventReader({ runtime, scope, ownerEpoch = 0, read, onBatch, onError, onStart,
  readReceiptIds = () => [], onOlder, onOlderStatus }: Readonly<{
  runtime: Pick<InteractiveConversationRuntime, "readEvents" | "readHistory">;
  scope: InteractiveConversationRef;
  ownerEpoch?: number;
  read: () => InteractiveTranscript;
  readReceiptIds?: () => readonly string[];
  onBatch: (next: InteractiveTranscript, agentRevision: number, siblingRevision: number) => void;
  onError: (code: string) => void;
  onStart: () => void;
  onOlder?: (next: InteractiveTranscript) => void;
  onOlderStatus?: (loading: boolean, error?: string) => void;
}>) {
  let visible = false;
  let closed = false;
  let inFlight = false;
  let revoked = false;
  let generation = 0;
  let unavailableReads = 0;
  let timer: number | undefined;
  let batch: InteractiveEventPage[] = [];
  let batchState: InteractiveWindowState | undefined;
  let olderFlight: number | null = null;
  let cursor = 0;
  let live = read().live;

  function reset() {
    batch = [];
    batchState = undefined;
    cursor = read().cursor;
    live = read().live;
  }
  function notify(next: InteractiveTranscript, pages: readonly InteractiveEventPage[]) {
    let agentRevision = 0;
    let siblingRevision = 0;
    for (const page of pages) {
      if (page.events.some((event) => event.kind === "turn.state" || event.kind === "tool.state" ||
        (event.kind === "queue.state" && event.payload.activated !== undefined))) agentRevision = page.nextSequence;
      siblingRevision = Math.max(siblingRevision, siblingCreationSequence(page.events));
    }
    onBatch(next, agentRevision, siblingRevision);
  }
  function publish(skipUnchanged = false) {
    if (batch.length === 0) return read();
    const pages = batch;
    batch = [];
    const state = batchState;
    batchState = undefined;
    const previous = read();
    const projected = mergeInteractiveEventPages(previous, pages);
    const history = previous.history;
    let next = projected;
    if (history !== undefined && (projected !== previous || !equivalentState(history.state, state))) {
      const events = pages.flatMap((page) => page.events);
      next = withInteractiveHistory(projected, { startSequence: history.startSequence, confirmed: true,
        events: events.length === 0 ? history.events : history.events.concat(events), ...(state === undefined ? {} : { state }) });
    }
    if (skipUnchanged && next === previous) return next;
    notify(next, pages);
    return next;
  }
  function install({ startSequence, page, state }: InteractiveHistoryPage, confirmed: boolean) {
    checkInteractivePageCursor(startSequence, page);
    const history = { startSequence, events: page.events, confirmed, ...(state === undefined ? {} : { state }) };
    const next = withInteractiveHistory(mergeInteractiveEventPages({ ...emptyInteractiveTranscript(), cursor: startSequence, history }, [page]), history);
    cursor = next.cursor;
    live = next.live;
    notify(next, [page]);
    return next;
  }
  function pollTail(next: InteractiveTranscript, changed: boolean, retryAfterMs: number | null) {
    if (next.hasMore) schedule(burstDelay);
    else if (!next.tailIncomplete && hasInteractiveWork(next)) schedule(changed ? 75 : retryAfterMs ?? 250, 1_000);
    // Native and interconnect callers can start work after the visible UI is idle.
    else if (!next.tailIncomplete) schedule(idleDelay, 0, true);
  }
  function schedule(delay: number, waitMs = 0, idle = false) {
    if (timer !== undefined) window.clearTimeout(timer);
    if (!visible || closed || revoked) return;
    timer = window.setTimeout(() => { timer = undefined; void readNext(waitMs, idle); }, delay);
  }
  async function readNext(waitMs: number, idle = false) {
    if (!visible || closed || inFlight || revoked) return;
    const requested = generation;
    inFlight = true;
    try {
      const native = runtime.readHistory;
      if (native !== undefined && read().history?.confirmed !== true) {
        const preview = read().history === undefined;
        const window = await native(scope, ownerEpoch, preview ? { mode: "preview", limit: pageSize } :
          { mode: "current", limit: pageSize, receiptIds: readReceiptIds() });
        if (!visible || closed || requested !== generation) return;
        unavailableReads = 0;
        const next = install(window, !preview);
        if (preview) schedule(pageDelay);
        else pollTail(next, true, window.page.retryAfterMs);
        return;
      }
      const revision = live.revision;
      const window = native === undefined ? undefined : await native(scope, ownerEpoch,
        { mode: "follow", limit: pageSize, sequence: cursor, waitMs, afterLiveRevision: revision, receiptIds: readReceiptIds() });
      const page = window?.page ?? await runtime.readEvents(scope, cursor, pageSize, waitMs, revision);
      if (!visible || closed || requested !== generation) return;
      checkInteractivePageCursor(cursor, page);
      unavailableReads = 0;
      cursor = page.nextSequence;
      live = advanceInteractiveLive(live, page.live);
      batch.push(page);
      batchState = window?.state;
      if (page.hasMore && batch.length < burstSize) {
        schedule(pageDelay);
        return;
      }
      const next = publish(idle);
      pollTail(next, live.revision !== revision || page.events.length > 0, page.retryAfterMs);
    } catch (cause) {
      if (!visible || closed || requested !== generation) return;
      const code = interactiveErrorCode(cause);
      if (!interactiveReadRevoked(code)) {
        try { publish(); } catch { /* Never publish a semantically invalid batch. */ }
      } else revoked = true;
      reset();
      onError(code);
      if (code === "llm.workbench.not_ready" || code === "llm.workbench.runtime_unavailable") {
        const delay = unavailableReadDelays[unavailableReads++];
        // An unchanged successful read still revalidates the composer.
        if (delay !== undefined) schedule(delay);
      }
    } finally {
      inFlight = false;
      // A refresh or resume may invalidate the reply but never overlaps its flight.
      if (visible && !closed && requested !== generation) schedule(0);
    }
  }

  function resume() {
    revoked = false;
    reset();
    onStart();
    onOlderStatus?.(false);
    if (!inFlight) void readNext(0);
  }
  function invalidate() {
    generation += 1;
    unavailableReads = 0;
    if (timer !== undefined) window.clearTimeout(timer);
    timer = undefined;
  }
  return {
    async readOlder() {
      const history = read().history;
      const native = runtime.readHistory;
      if (!visible || closed || revoked || olderFlight !== null || history === undefined ||
        !history.confirmed || history.startSequence === 0 || native === undefined) return;
      const requested = generation;
      olderFlight = requested;
      onOlderStatus?.(true);
      try {
        const { startSequence, page } = await native(scope, ownerEpoch,
          { mode: "before", limit: pageSize, sequence: history.startSequence + 1 });
        if (!visible || closed || requested !== generation) return;
        const previous = read();
        const current = previous.history;
        if (current === undefined || current.startSequence !== history.startSequence) return;
        checkInteractivePageCursor(startSequence, page);
        if (page.nextSequence !== current.startSequence || startSequence >= current.startSequence) throw new Error("llm.interactive.event_gap");
        const lostTailProof = page.tailIncomplete && !previous.tailIncomplete;
        const tailIncomplete = page.tailIncomplete || previous.tailIncomplete;
        const { state, ...window } = current;
        const buffer: InteractiveHistoryBuffer = { ...window, startSequence, events: page.events.concat(current.events),
          ...(!tailIncomplete && state !== undefined ? { state } : {}) };
        const rebuilt = mergeInteractiveEventPages({ ...emptyInteractiveTranscript(), cursor: startSequence, history: buffer }, [
          { nextSequence: previous.cursor, hasMore: previous.hasMore, tailIncomplete,
            events: buffer.events, canContinue: !tailIncomplete && previous.canContinue, live: previous.live, retryAfterMs: null,
            ...(previous.queue === undefined ? {} : { queue: previous.queue }) },
        ]);
        if (lostTailProof) invalidate();
        onOlder?.(withInteractiveHistory(rebuilt, buffer));
        if (lostTailProof) reset();
        onOlderStatus?.(false);
      } catch (cause) {
        if (!visible || closed || requested !== generation) return;
        const code = interactiveErrorCode(cause);
        if (interactiveReadRevoked(code)) { revoked = true; onOlderStatus?.(false); invalidate(); onError(code); }
        else onOlderStatus?.(false, code);
      } finally {
        if (olderFlight === requested) olderFlight = null;
      }
    },
    setVisible(next: boolean) {
      if (closed || visible === next) return;
      visible = next;
      invalidate();
      if (visible) resume();
      else {
        try { publish(); } catch { /* Retry from the last safe cursor on resume. */ }
        reset();
      }
    },
    refresh() {
      if (closed) return;
      invalidate();
      if (visible) resume();
    },
    close() {
      closed = true;
      invalidate();
      batch = [];
    },
  };
}
