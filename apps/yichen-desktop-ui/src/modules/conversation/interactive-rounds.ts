import type { InteractiveTurn, InteractiveTurnReceipt, InteractiveTurnRef } from "../../platform/interactive-conversation-runtime.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "./interactive-transcript.js";

type MessageRow = Extract<InteractiveTranscriptRow, { kind: "message" }>;
export type InteractiveCompletedRound = Readonly<{
  first: number; last: number; finalIndex: number; workIndexes: readonly number[]; final: MessageRow;
  summary: readonly MessageRow[]; summaryIndexes: readonly number[]; workingMs?: number;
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

export function interactiveCompletedRounds(rows: readonly InteractiveTranscriptRow[], turns?: ReadonlyMap<string, InteractiveTurn>,
  receipts?: ReadonlyMap<string, InteractiveTurnReceipt>): InteractiveCompletedRound[] {
  if (turns === undefined) return [];
  const roots = new Map<string, string>();
  for (const receipt of receipts?.values() ?? []) {
    if (receipt.action !== "start" || receipt.continuation_of === undefined) continue;
    const previous = interactiveTurnKey(receipt.continuation_of);
    if (turns.get(previous)?.continuable === true) roots.set(interactiveTurnKey(receipt), roots.get(previous) ?? previous);
  }
  const groups = new Map<string, { indexes: number[]; promptIndex?: number; final?: { index: number; row: MessageRow; ids: readonly string[] };
    candidates: Map<string, { index: number; row: MessageRow }>; attempts: Set<string> }>();
  rows.forEach((row, index) => {
    const ref = rowTurn(row);
    if (ref === undefined) return;
    const key = interactiveTurnKey(ref);
    const root = roots.get(key) ?? key;
    let group = groups.get(root);
    if (group === undefined) {
      group = { indexes: [], candidates: new Map(), attempts: new Set() };
      groups.set(root, group);
    }
    group.attempts.add(key);
    group.indexes.push(index);
    if (row.kind !== "message" || !row.message.complete) return;
    if (key === root && row.message.role === "user" && group.promptIndex === undefined) group.promptIndex = index;
    const turn = turns.get(key);
    if (turn?.state === "completed" && turn.code === null && turn.final_item_id !== undefined && row.message.role === "assistant" &&
        row.message.item_id !== undefined && (row.message.channel === undefined || row.message.channel === "final_answer") && row.message.text.trim() !== "") {
      const ids = turn.final_item_ids ?? [turn.final_item_id];
      if (ids.includes(row.message.item_id)) group.candidates.set(row.message.item_id, { index, row });
      if (row.message.item_id === turn.final_item_id) group.final = { index, row, ids };
    }
  });
  const completed: InteractiveCompletedRound[] = [];
  for (const group of groups.values()) {
    if (group.final === undefined) continue;
    const summary = group.final.ids.map((id) => group.candidates.get(id));
    if (!summary.every((item) => item !== undefined)) continue;
    const summaryIndexes = summary.map((item) => item.index);
    const durations = [...group.attempts].map((attempt) => turns.get(attempt)?.working_ms);
    const workingMs = durations.every((value): value is number => value !== undefined) ? durations.reduce((total, value) => total + value, 0) : undefined;
    const finalIndex = group.final.index;
    completed.push({ first: group.indexes[0]!, last: group.indexes.at(-1)!, finalIndex, final: group.final.row,
      summary: summary.map((item) => item.row), summaryIndexes,
      workIndexes: group.indexes.filter((index) => index !== group.promptIndex && !summaryIndexes.includes(index)),
      ...(workingMs === undefined ? {} : { workingMs }) });
  }
  return completed;
}

export function interactiveRoundWindow(window: Readonly<{ start: number; end: number }>, rounds: readonly InteractiveCompletedRound[]) {
  let { start, end } = window;
  let changed: boolean;
  do {
    changed = false;
    for (const { first, last } of rounds) {
      if (first < start && last >= start) { start = first; changed = true; }
      if (first < end && last >= end) { end = last + 1; changed = true; }
    }
  } while (changed);
  return { start, end };
}

