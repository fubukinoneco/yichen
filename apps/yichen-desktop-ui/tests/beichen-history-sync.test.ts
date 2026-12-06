import assert from "node:assert/strict";
import test from "node:test";
import {
  loadNewBeichenHistoryMessages,
  startBeichenHistorySync,
} from "../src/platform/beichen-history-sync.js";

const settle = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

const message = (id: string) => ({
  message_id: id,
  request_id: id,
  session_id: "desktop-conversation",
  role: "assistant" as const,
  text: id,
  attachments: [],
  progress: [],
  blocks: [],
  created_at_unix_ms: 1,
});

test("catch-up follows older cursors until overlap without dropping intervening messages", async () => {
  const cursors: (number | null)[] = [];
  const result = await loadNewBeichenHistoryMessages(
    "workspace",
    "desktop-conversation",
    "known",
    () => true,
    async (_, session, cursor) => {
      assert.equal(session, "desktop-conversation");
      cursors.push(cursor);
      return cursor === null
        ? { messages: [message("new-2"), message("new-3")], next_cursor: 40 }
        : { messages: [message("known"), message("new-1")], next_cursor: 20 };
    },
  );
  assert.deepEqual(cursors, [null, 40]);
  assert.deepEqual(
    result?.map((row) => row.message_id),
    ["known", "new-1", "new-2", "new-3"],
  );
});

test("a newer live row cannot replace the last fully read durable boundary", async () => {
  const cursors: (number | null)[] = [];
  const result = await loadNewBeichenHistoryMessages(
    "workspace",
    "desktop-conversation",
    "durable-anchor",
    () => true,
    async (_, __, cursor) => {
      cursors.push(cursor);
      if (cursor === null)
        return {
          messages: [
            message("new-proactive-2"),
            message("already-visible-live"),
          ],
          next_cursor: 80,
        };
      if (cursor === 80)
        return {
          messages: [message("previously-missed-proactive-1")],
          next_cursor: 40,
        };
      return { messages: [message("durable-anchor")], next_cursor: 20 };
    },
  );
  assert.deepEqual(cursors, [null, 80, 40]);
  assert.deepEqual(
    result?.map((row) => row.message_id),
    [
      "durable-anchor",
      "previously-missed-proactive-1",
      "new-proactive-2",
      "already-visible-live",
    ],
  );
});

test("enabling CoT reloads only the already loaded history window", async () => {
  const cursors: (number | null)[] = [];
  let enabled = false;
  const result = await loadNewBeichenHistoryMessages(
    "workspace",
    "desktop-conversation",
    "latest-known",
    () => true,
    async (_, __, cursor) => {
      cursors.push(cursor);
      enabled = true;
      return cursor === null
        ? { messages: [message("latest-known")], next_cursor: 40 }
        : { messages: [message("oldest-loaded")], next_cursor: 20 };
    },
    () => (enabled ? "oldest-loaded" : "latest-known"),
  );
  assert.deepEqual(cursors, [null, 40]);
  assert.deepEqual(
    result?.map((row) => row.message_id),
    ["oldest-loaded", "latest-known"],
  );
});

test("ordinary history sync retains its latest boundary without a debug view change", async () => {
  let calls = 0;
  const result = await loadNewBeichenHistoryMessages(
    "workspace",
    "desktop-conversation",
    "latest-known",
    () => true,
    async () => {
      calls += 1;
      return { messages: [message("latest-known")], next_cursor: 40 };
    },
    () => "latest-known",
  );
  assert.equal(calls, 1);
  assert.equal(result?.[0]?.message_id, "latest-known");
});

test("catch-up drops a late response after scope changes and does not walk a fresh session", async () => {
  let current = true;
  assert.equal(
    await loadNewBeichenHistoryMessages(
      "workspace",
      "desktop-conversation",
      "known",
      () => current,
      async () => {
        current = false;
        return { messages: [message("stale")], next_cursor: 40 };
      },
    ),
    null,
  );
  let calls = 0;
  const result = await loadNewBeichenHistoryMessages(
    "workspace",
    "desktop-conversation",
    null,
    () => true,
    async () => {
      calls += 1;
      return { messages: [message("latest")], next_cursor: 40 };
    },
  );
  assert.equal(calls, 1);
  assert.equal(result?.[0]?.message_id, "latest");
});

test("history sync coalesces wakes and schedules only after the active read completes", async () => {
  let calls = 0;
  let resolve!: () => void;
  let timer: (() => void) | null = null;
  const delays: number[] = [];
  const sync = startBeichenHistorySync({
    isCurrent: () => true,
    load: async () => {
      calls += 1;
      await new Promise<void>((done) => {
        resolve = done;
      });
    },
    schedule: (callback, delay) => {
      delays.push(delay);
      timer = callback;
      return () => {
        timer = null;
      };
    },
  });
  sync.wake();
  sync.wake();
  assert.equal(calls, 1);
  assert.deepEqual(delays, []);
  resolve();
  await settle();
  assert.deepEqual(delays, [0]);
  assert.ok(timer);
  (timer as () => void)();
  assert.equal(calls, 2);
  resolve();
  await settle();
  assert.deepEqual(delays, [0, 5_000]);
  sync.dispose();
  assert.equal(timer, null);
});

test("a lost wake is recovered by the next read and a busy read is deferred", async () => {
  let calls = 0;
  let timer!: () => void;
  const visible: string[] = [];
  const sync = startBeichenHistorySync({
    isCurrent: () => true,
    load: async () => {
      calls += 1;
      if (calls === 1) throw new Error("beichen.conversation_history_busy");
      visible.push("durable-message-without-wake");
    },
    schedule: (callback, delay) => {
      assert.equal(delay, 5_000);
      timer = callback;
      return () => {};
    },
  });
  await settle();
  timer();
  await settle();
  assert.deepEqual(visible, ["durable-message-without-wake"]);
  sync.dispose();
});

test("disposing or changing scope prevents follow-up reads", async () => {
  let current = true;
  let complete!: () => void;
  let scheduled = 0;
  const sync = startBeichenHistorySync({
    isCurrent: () => current,
    load: () =>
      new Promise<void>((resolve) => {
        complete = resolve;
      }),
    schedule: () => {
      scheduled += 1;
      return () => {};
    },
  });
  current = false;
  sync.dispose();
  complete();
  await settle();
  sync.wake();
  assert.equal(scheduled, 0);
});
