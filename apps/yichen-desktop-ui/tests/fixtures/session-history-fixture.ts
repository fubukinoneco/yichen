export type FixtureHistoryFrame = Readonly<{
  version: number; sequence: number; event_id: string; kind: string; payload: unknown;
}>;

const payload = (frame: FixtureHistoryFrame) => frame.payload as Record<string, unknown>;

export function fixtureHistoryPage(input: Readonly<Record<string, unknown>>, source: readonly FixtureHistoryFrame[], {
  queue = { revision: 0, paused: false, entries: [] } as unknown,
  liveRevision = 0, liveItems = [] as unknown[],
  supplementalReceipt = (_requestId: string): unknown => null,
  knownMissing = true,
} = {}) {
  const limit = Number(input.limit);
  const end = input.mode === "before" ? Number(input.sequence) - 1 : source.length;
  const start = input.mode === "follow" ? Number(input.sequence) : Math.max(0, end - limit);
  const events = source.slice(start, input.mode === "follow" ? start + limit : end);
  const next = start + events.length;
  const page = { events, next_sequence: next, has_more: input.mode === "follow" && next < end, tail_incomplete: false };
  if (input.mode === "preview" || input.mode === "before") return page;
  if (page.has_more) return { ...page, queue, live_revision: liveRevision, live_items: liveItems };
  const active = new Map<unknown, FixtureHistoryFrame>();
  const approvals = new Map<unknown, FixtureHistoryFrame>();
  let terminal: FixtureHistoryFrame | null = null;
  let context: FixtureHistoryFrame | null = null;
  for (const event of source) {
    const value = payload(event);
    if (event.kind === "turn.state") {
      if (["completed", "failed", "interrupted", "unknown"].includes(String(value.state))) {
        terminal = event;
        active.delete(value.turn_id);
      } else active.set(value.turn_id, event);
    } else if (event.kind === "approval.requested") approvals.set(value.approval_id, event);
    else if (event.kind === "approval.resolved") approvals.delete(value.approval_id);
    else if (event.kind === "context.state") context = event;
  }
  return { ...page, queue, live_revision: liveRevision, live_items: liveItems, can_continue: false, window_state: {
    active_turns: [...active.values()].map(payload), approvals: [...approvals.values()], terminal, context, compacting: false,
    receipts: (input.receipt_ids as readonly string[]).map((requestId) => {
      const event = source.find((item) => item.kind === "turn.command" && payload(item).request_id === requestId);
      const receipt = event === undefined ? supplementalReceipt(requestId) : event.payload;
      return { request_id: requestId, receipt, missing: knownMissing && receipt === null };
    }),
  } };
}
