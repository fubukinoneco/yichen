import type { InteractiveConversationRef, InteractiveConversationRuntime, InteractiveEventPage } from "../../platform/interactive-conversation-runtime.js";
import { siblingCreationSequence } from "./interactive-directory.js";
import { interactiveErrorCode } from "./interactive-session-state.js";
import { advanceInteractiveLive, checkInteractivePageCursor, hasInteractiveWork, mergeInteractiveEventPages, type InteractiveTranscript } from "./interactive-transcript.js";

const pageSize = 50;
const burstSize = 6;
const pageDelay = 16;
const burstDelay = 160;
const idleDelay = 2_000;
const unavailableReadDelays = [500, 1_500, 3_000, 6_000] as const;

export function interactiveReadRevoked(code: string): boolean {
  return /[_.](denied|closed|not_found|scope_changed|context_changed)$/u.test(code) ||
    code === "identity.authentication_required" || code === "conversation.framework.local_owner_required" ||
    code === "validation.session_unavailable";
}

export function createInteractiveEventReader({ runtime, scope, read, onBatch, onError, onStart }: Readonly<{
  runtime: Pick<InteractiveConversationRuntime, "readEvents">;
  scope: InteractiveConversationRef;
  read: () => InteractiveTranscript;
  onBatch: (next: InteractiveTranscript, agentRevision: number, siblingRevision: number) => void;
  onError: (code: string) => void;
  onStart: () => void;
}>) {
  let visible = false;
  let closed = false;
  let inFlight = false;
  let generation = 0;
  let unavailableReads = 0;
  let timer: number | undefined;
  let batch: InteractiveEventPage[] = [];
  let cursor = 0;
  let live = read().live;

  function reset() {
    batch = [];
    cursor = read().cursor;
    live = read().live;
  }
  function publish(skipUnchanged = false) {
    if (batch.length === 0) return read();
    const pages = batch;
    batch = [];
    const previous = read();
    const next = mergeInteractiveEventPages(previous, pages);
    if (skipUnchanged && next === previous) return next;
    let agentRevision = 0;
    let siblingRevision = 0;
    for (const page of pages) {
      if (page.events.some((event) => event.kind === "turn.state" || event.kind === "tool.state" ||
        (event.kind === "queue.state" && event.payload.activated !== undefined))) agentRevision = page.nextSequence;
      siblingRevision = Math.max(siblingRevision, siblingCreationSequence(page.events));
    }
    onBatch(next, agentRevision, siblingRevision);
    return next;
  }
  function schedule(delay: number, waitMs = 0, idle = false) {
    if (timer !== undefined) window.clearTimeout(timer);
    if (!visible || closed) return;
    timer = window.setTimeout(() => { timer = undefined; void readNext(waitMs, idle); }, delay);
  }
  async function readNext(waitMs: number, idle = false) {
    if (!visible || closed || inFlight) return;
    const requested = generation;
    inFlight = true;
    try {
      const revision = live.revision;
      const page = await runtime.readEvents(scope, cursor, pageSize, waitMs, revision);
      if (!visible || closed || requested !== generation) return;
      checkInteractivePageCursor(cursor, page);
      unavailableReads = 0;
      cursor = page.nextSequence;
      live = advanceInteractiveLive(live, page.live);
      batch.push(page);
      if (page.hasMore && batch.length < burstSize) {
        schedule(pageDelay);
        return;
      }
      const next = publish(idle);
      if (next.hasMore) schedule(burstDelay);
      else if (!next.tailIncomplete && hasInteractiveWork(next)) {
        const changed = live.revision !== revision || page.events.length > 0;
        schedule(changed ? 75 : page.retryAfterMs ?? 250, 1_000);
      } else if (!next.tailIncomplete) {
        // Native and interconnect callers can start work after the visible UI is idle.
        schedule(idleDelay, 0, true);
      }
    } catch (cause) {
      if (!visible || closed || requested !== generation) return;
      const code = interactiveErrorCode(cause);
      if (!interactiveReadRevoked(code)) {
        try { publish(); } catch { /* Never publish a semantically invalid batch. */ }
      }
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
    reset();
    onStart();
    if (!inFlight) void readNext(0);
  }
  function invalidate() {
    generation += 1;
    unavailableReads = 0;
    if (timer !== undefined) window.clearTimeout(timer);
    timer = undefined;
  }
  return {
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
