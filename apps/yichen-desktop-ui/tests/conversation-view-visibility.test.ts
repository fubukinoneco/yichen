import assert from "node:assert/strict";
import test from "node:test";
import { createConversationVisibilityRegistry } from "../src/ai/conversation-view-visibility.js";
import { startBeichenHistorySync } from "../src/platform/beichen-history-sync.js";

test("room, desktop and floating chats share a visibility lease without duplicate reads", async () => {
  let reads = 0;
  let readersStarted = 0;
  let activeScopes: ReadonlySet<string> = new Set();
  let sync: ReturnType<typeof startBeichenHistorySync> | undefined;
  const registry = createConversationVisibilityRegistry((scopes) => {
    activeScopes = scopes;
    if (!scopes.has("owner")) {
      sync?.dispose();
      sync = undefined;
      return;
    }
    readersStarted += 1;
    sync = startBeichenHistorySync({
      isCurrent: () => activeScopes.has("owner"),
      load: async () => {
        reads += 1;
      },
      schedule: () => () => undefined,
    });
  });
  const closeRoom = registry.acquire("owner");
  const closeDesktop = registry.acquire("owner");
  const closeFloat = registry.acquire("owner");
  await Promise.resolve();
  assert.equal(readersStarted, 1);
  assert.equal(reads, 1);
  closeDesktop();
  closeFloat();
  assert.ok(activeScopes.has("owner"));
  closeRoom();
  assert.equal(activeScopes.size, 0);
  closeRoom();
  assert.equal(readersStarted, 1);
});

test("late cleanup cannot remove a reopened chat or a different identity", () => {
  const snapshots: string[][] = [];
  const registry = createConversationVisibilityRegistry((scopes) => {
    snapshots.push([...scopes].sort());
  });
  const closeOld = registry.acquire("old");
  closeOld();
  const closeReopened = registry.acquire("old");
  const closeNew = registry.acquire("new");
  closeOld();
  assert.deepEqual(snapshots.at(-1), ["new", "old"]);
  closeReopened();
  assert.deepEqual(snapshots.at(-1), ["new"]);
  closeNew();
  assert.deepEqual(snapshots.at(-1), []);
});
