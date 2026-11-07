import assert from "node:assert/strict";
import test from "node:test";
import { refreshModStoreInstalledViews } from "../src/platform/mod-store-review-runtime.js";

test("confirmed activation refreshes both pending and the original local projection once", async () => {
  const events: string[] = [];
  const originalLocalWorkspace = "workspace:original-local";
  const refreshProjection = async (workspaceId: string) => {
    events.push(workspaceId);
  };
  await refreshModStoreInstalledViews(
    async () => {
      events.push("pending");
    },
    () => refreshProjection(originalLocalWorkspace),
  );
  assert.deepEqual(events, ["pending", originalLocalWorkspace]);
});

test("a pending refresh rejection does not suppress the local projection refresh", async () => {
  const events: string[] = [];
  const failure = new Error("pending_unavailable");
  await assert.rejects(
    refreshModStoreInstalledViews(
      async () => {
        events.push("pending");
        throw failure;
      },
      async () => {
        events.push("original-local-projection");
      },
    ),
    (error: unknown) => error === failure,
  );
  assert.deepEqual(events, ["pending", "original-local-projection"]);
});

test("projection failure waits for pending refresh and never reinvokes activation", async () => {
  const events: string[] = [];
  let finishPending: (() => void) | undefined;
  const failed = refreshModStoreInstalledViews(
    async () => {
      await new Promise<void>((resolve) => {
        finishPending = resolve;
      });
      events.push("pending-done");
    },
    async () => {
      events.push("projection-failed");
      throw new Error("projection_unavailable");
    },
  );
  let settled = false;
  const result = assert.rejects(failed, /projection_unavailable/).then(() => {
    settled = true;
  });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(settled, false);
  assert.ok(finishPending);
  finishPending();
  await result;
  assert.deepEqual(events, ["projection-failed", "pending-done"]);
});

test("a synchronous view refresh fault still runs the other refresh", async () => {
  const events: string[] = [];
  await assert.rejects(
    refreshModStoreInstalledViews(
      () => {
        events.push("pending-fault");
        throw new Error("synchronous_refresh_fault");
      },
      async () => {
        events.push("projection");
      },
    ),
    /synchronous_refresh_fault/,
  );
  assert.deepEqual(events, ["pending-fault", "projection"]);
});
