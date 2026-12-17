import type { InteractiveTurn, InteractiveTurnReceipt, InteractiveTurnRef } from "../../platform/interactive-conversation-runtime.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "./interactive-transcript.js";

export type InteractiveFinalRow = Extract<InteractiveTranscriptRow, { kind: "message" }>;
export type InteractiveCompletedRound = Readonly<{
  key: string; first: number; last: number; workIndexes: readonly number[];
  finalIndex?: number; summaryIndexes?: readonly number[]; workingMs?: number;
}>;

function rowTurn(row: InteractiveTranscriptRow): InteractiveTurnRef | undefined {
  switch (row.kind) {
    case "message": return row.message;
    case "tool": return row.tool;
    case "approval": return row.approval.turn;
    case "compaction": return row.compaction;
    case "steer": return row.receipt;
    default: return row.turn;
  }
}

function isFinalChannel(row: InteractiveFinalRow): boolean {
  const { role, channel } = row.message;
  return role === "assistant" && (channel === undefined || channel === "final_answer");
}

function isWorkRecord(row: InteractiveTranscriptRow, finals: ReadonlySet<string>): boolean {
  switch (row.kind) {
    case "message": {
      const { role, channel, complete, item_id, message_id, attachmentIds } = row.message;
      return role === "assistant" && attachmentIds.length === 0 && !finals.has(item_id ?? message_id) &&
        !(channel === "final_answer" && complete);
    }
    case "steer": return row.status === "included";
    case "approval": return row.settlement !== undefined || row.turnEnded === true;
    case "compaction": return row.compaction.state === "completed";
    case "tool": return row.tool.state !== "unknown" && row.tool.state !== "failed" && row.tool.state !== "denied" &&
      (row.tool.command_exit_code ?? 0) === 0;
    case "plugin_notice": return true;
    default: return false;
  }
}

export function interactiveCompletedRounds(rows: readonly InteractiveTranscriptRow[], turns?: ReadonlyMap<string, InteractiveTurn>,
  receipts?: ReadonlyMap<string, InteractiveTurnReceipt>): InteractiveCompletedRound[] {
  if (turns === undefined) return [];
  const roots = new Map<string, string>();
  for (const receipt of receipts?.values() ?? []) {
    if (receipt.action !== "start" || receipt.continuation_of === undefined) continue;
    const previous = interactiveTurnKey(receipt.continuation_of);
    // The owner validates the continuation receipt before persisting it. A tail read may omit the predecessor.
    const predecessor = turns.get(previous);
    if (predecessor === undefined || predecessor.continuable === true) roots.set(interactiveTurnKey(receipt), roots.get(previous) ?? previous);
  }
  const attempts = new Map<string, { turn: InteractiveTurn; indexes: number[]; ids: ReadonlySet<string>;
    items: Map<string, { index: number; row: InteractiveFinalRow }> }>();
  rows.forEach((row, index) => {
    const ref = rowTurn(row);
    if (ref === undefined) return;
    const key = interactiveTurnKey(ref);
    const turn = turns.get(key);
    if (turn === undefined || !(turn.state === "failed" || turn.state === "interrupted" ||
      (turn.state === "completed" && turn.code === null && turn.final_item_id !== undefined))) return;
    let attempt = attempts.get(key);
    if (attempt === undefined) {
      attempt = { turn, indexes: [], ids: new Set(turn.final_item_ids ?? (turn.final_item_id === undefined ? [] : [turn.final_item_id])), items: new Map() };
      attempts.set(key, attempt);
    }
    attempt.indexes.push(index);
    if (row.kind !== "message") return;
    const itemId = row.message.item_id ?? row.message.message_id;
    if (attempt.ids.has(itemId)) attempt.items.set(itemId, { index, row });
  });
  const groups = new Map<string, { first: number; last: number; workIndexes: number[]; attempts: Set<string>;
    finalIndex?: number; summaryIndexes?: number[] }>();
  for (const [key, { turn, indexes, ids, items }] of attempts) {
    const final = turn.final_item_id === undefined ? undefined : items.get(turn.final_item_id);
    if (final !== undefined && !isFinalChannel(final.row)) continue;
    const root = roots.get(key) ?? key;
    const first = indexes[0]!;
    const last = indexes.at(-1)!;
    let group = groups.get(root);
    if (group === undefined) {
      group = { first, last, workIndexes: [], attempts: new Set() };
      groups.set(root, group);
    }
    group.first = Math.min(group.first, first);
    group.last = Math.max(group.last, last);
    group.attempts.add(key);
    for (const index of indexes) if (isWorkRecord(rows[index]!, ids)) group.workIndexes.push(index);
    if (final !== undefined) {
      group.finalIndex = final.index;
      const summaryIndexes = [...ids].flatMap((id) => {
        const item = items.get(id);
        return item !== undefined && isFinalChannel(item.row) && item.row.message.complete &&
          !item.row.message.missingStart && item.row.message.text.trim() !== "" ? [item.index] : [];
      });
      if (summaryIndexes.length === ids.size) group.summaryIndexes = summaryIndexes;
    }
  }
  return [...groups.entries()].flatMap(([key, { first, last, workIndexes, attempts: members, finalIndex, summaryIndexes }]) => {
    if (workIndexes.length === 0 && finalIndex === undefined) return [];
    // An unobserved root or attempt has no measured duration. Never substitute zero for it.
    const durations = [...new Set([key, ...members])].map((attempt) => turns.get(attempt)?.working_ms);
    const workingMs = durations.every((value): value is number => value !== undefined) ? durations.reduce((total, value) => total + value, 0) : undefined;
    return [{ key, first, last, workIndexes: workIndexes.sort((a, b) => a - b), ...(finalIndex === undefined ? {} : { finalIndex }),
      ...(summaryIndexes === undefined ? {} : { summaryIndexes }), ...(workingMs === undefined ? {} : { workingMs }) }];
  });
}

export function interactiveRoundWindow(window: Readonly<{ start: number; end: number }>, rounds: readonly InteractiveCompletedRound[], maximum = Infinity) {
  let { start, end } = window;
  let changed: boolean;
  do {
    changed = false;
    for (const { first, last } of rounds) {
      if (last + 1 - first > maximum) continue;
      if (first < start && last >= start && end - first <= maximum) { start = first; changed = true; }
      if (first < end && last >= end && last + 1 - start <= maximum) { end = last + 1; changed = true; }
    }
  } while (changed);
  return { start, end };
}

