import assert from "node:assert/strict";
import test from "node:test";
import {
  needsEarlierFrameworkOutput,
  presentFrameworkOutputs,
} from "../src/modules/conversation/framework-conversation-state.js";
import {
  continuousDisplayedThreadSequence,
  readConversationHistoryWindow,
} from "../src/platform/conversation-history-window.js";
import { frameworkMessageKey } from "../src/platform/framework-conversation-runtime.js";

function rows(first: number, last: number) {
  return Array.from({ length: last - first + 1 }, (_, index) => ({
    message_id: String(first + index),
    thread_sequence: first + index,
    role: "assistant" as const,
    text: String(first + index),
    created_at_unix_ms: first + index,
  }));
}

test("personal recovery bridges the latest 30 rows to its durable anchor, not a send-result UI row", async () => {
  const calls: Array<number | null> = [];
  const original = rows(1, 30);
  const anchor = original.at(-1);
  assert.ok(anchor);
  const liveUiRows = [...original, ...rows(80, 80)];
  const history = await readConversationHistoryWindow(
    frameworkMessageKey(anchor),
    async (cursor) => {
      calls.push(cursor);
      return cursor === null
        ? { messages: rows(51, 80), nextCursor: 51 }
        : { messages: rows(21, 50), nextCursor: 21 };
    },
    frameworkMessageKey,
    () => true,
  );
  assert.ok(history);
  assert.deepEqual(calls, [null, 51]);
  const merged = new Map(
    [...liveUiRows, ...history.messages].map((row) => [row.message_id, row]),
  );
  assert.equal(merged.size, 80);
  const latest = rows(80, 80)[0];
  assert.ok(latest);
  assert.equal(history.anchorKey, frameworkMessageKey(latest));
  assert.equal(history.oldestPage.nextCursor, 21);
});

test("server recovery bridges an arbitrarily large gap only until the previously read latest page", async () => {
  const calls: Array<number | null> = [];
  const history = await readConversationHistoryWindow(
    "60",
    async (cursor) => {
      calls.push(cursor);
      return cursor === null
        ? { messages: rows(101, 160), nextCursor: 101 }
        : { messages: rows(41, 100), nextCursor: 41 };
    },
    (row: ReturnType<typeof rows>[number]) => row.message_id,
    () => true,
  );
  assert.ok(history);
  assert.deepEqual(calls, [null, 101]);
  const merged = [
    ...new Map(
      [...rows(1, 60), ...history.messages].map((row) => [row.message_id, row]),
    ).values(),
  ];
  assert.equal(continuousDisplayedThreadSequence(merged, 0), 160);
  let reads = 0;
  await readConversationHistoryWindow(
    history.anchorKey,
    async () => {
      reads += 1;
      return { messages: rows(101, 160), nextCursor: 101 };
    },
    (row: ReturnType<typeof rows>[number]) => row.message_id,
    () => true,
  );
  assert.equal(reads, 1);
});

test("recovery rejects a non-advancing cursor and discards late pages after scope invalidation", async () => {
  await assert.rejects(
    readConversationHistoryWindow(
      "1",
      async () => ({
        messages: rows(51, 80),
        nextCursor: 51,
      }),
      (row: ReturnType<typeof rows>[number]) => row.message_id,
      () => true,
    ),
    /cursor did not advance/,
  );
  let current = true;
  let reads = 0;
  const result = await readConversationHistoryWindow(
    "1",
    async (cursor) => {
      reads += 1;
      if (cursor !== null) current = false;
      return { messages: rows(51, 80), nextCursor: 51 };
    },
    (row: ReturnType<typeof rows>[number]) => row.message_id,
    () => current,
  );
  assert.equal(result, null);
  assert.equal(reads, 2);
});

test("history anchors distinguish same message IDs from different compatibility sessions", async () => {
  let reads = 0;
  const row = rows(30, 30)[0];
  assert.ok(row);
  const original = { ...row, session_id: "native" };
  const result = await readConversationHistoryWindow(
    frameworkMessageKey(original),
    async (cursor) => {
      reads += 1;
      return cursor === null
        ? { messages: [{ ...original, session_id: "legacy" }], nextCursor: 30 }
        : { messages: [original], nextCursor: null };
    },
    frameworkMessageKey,
    () => true,
  );
  assert.ok(result);
  assert.equal(reads, 2);
});

test("read acknowledgements advance only through contiguous actually displayed durable rows", () => {
  assert.equal(continuousDisplayedThreadSequence(rows(51, 80), 30), 30);
  assert.equal(
    continuousDisplayedThreadSequence([...rows(1, 30), ...rows(51, 80)], 30),
    30,
  );
  assert.equal(continuousDisplayedThreadSequence(rows(1, 80), 30), 80);
  assert.equal(continuousDisplayedThreadSequence(rows(51, 80), 50), 80);
  assert.equal(continuousDisplayedThreadSequence(rows(51, 80), 80), 80);
});

test("Human PDI recovery walks opaque before cursors until the received message anchor", async () => {
  const calls: Array<string | null> = [];
  const history = await readConversationHistoryWindow<
    ReturnType<typeof rows>[number],
    { messages: ReturnType<typeof rows>; nextCursor: string | null },
    string
  >("40", async (cursor) => {
    calls.push(cursor);
    if (cursor === null) return { messages: rows(81, 120), nextCursor: "before-latest" };
    if (cursor === "before-latest") return { messages: rows(41, 80), nextCursor: "before-middle" };
    return { messages: rows(1, 40), nextCursor: null };
  }, (row) => row.message_id, () => true);
  assert.ok(history);
  assert.deepEqual(calls, [null, "before-latest", "before-middle"]);
  assert.equal(history.anchorKey, "120");
  assert.equal(history.messages.length, 120);
});

test("opaque Human history cursors cannot loop while looking for a missing anchor", async () => {
  await assert.rejects(readConversationHistoryWindow<
    ReturnType<typeof rows>[number],
    { messages: ReturnType<typeof rows>; nextCursor: string | null },
    string
  >("1", async () => ({ messages: rows(81, 120), nextCursor: "repeat" }),
  (row) => row.message_id, () => true), /cursor did not advance/);
});

test("an initial latest page completes the prefix of a long reply without rereading it on later refreshes", async () => {
  const segments = rows(1, 40).map((row, ordinal) => ({
    ...row,
    text: `part-${ordinal}:${"x".repeat(900)}`,
    response_id: "long-response",
    response_ordinal: ordinal,
    response_segment_count: 40,
    response_delivery_status: "delivered" as const,
  }));
  const calls: Array<number | null> = [];
  const prefixes = new Set<string>();
  const reader = async (cursor: number | null) => {
    calls.push(cursor);
    return cursor === null
      ? { messages: segments.slice(10), nextCursor: 11 }
      : { messages: segments.slice(0, 10), nextCursor: null };
  };
  const first = await readConversationHistoryWindow(
    null,
    reader,
    (row: (typeof segments)[number]) => row.message_id,
    () => true,
    (messages) => needsEarlierFrameworkOutput(messages, prefixes),
  );
  assert.ok(first);
  assert.deepEqual(calls, [null, 11]);
  assert.equal(first.oldestPage.nextCursor, null);
  const presented = presentFrameworkOutputs(
    first.messages,
    (row) => row.text,
    () => true,
  );
  assert.equal(presented.length, 1);
  assert.equal(presented[0]?.text, segments.map((row) => row.text).join(""));
  assert.equal(presented[0]?.complete, true);
  prefixes.add("long-response");
  calls.length = 0;
  await readConversationHistoryWindow(
    first.anchorKey,
    reader,
    (row: (typeof segments)[number]) => row.message_id,
    () => true,
    (messages) => needsEarlierFrameworkOutput(messages, prefixes),
  );
  assert.deepEqual(calls, [null]);
});
