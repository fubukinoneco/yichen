import assert from "node:assert/strict";
import test from "node:test";
import {
  createTerminalDeliveryAcknowledger,
  listenForDesktopForeground,
  startBeichenTerminalCatchUp,
} from "../src/platform/beichen-terminal-catch-up.js";

const settle = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

test("foreground and native hints coalesce into at most one extra terminal read", async () => {
  const focus = new EventTarget();
  const visibility = Object.assign(new EventTarget(), {
    visibilityState: "hidden" as DocumentVisibilityState,
  });
  const finish: Array<() => void> = [];
  const reader = startBeichenTerminalCatchUp({
    isCurrent: () => true,
    read: () => new Promise<void>((resolve) => finish.push(resolve)),
  });
  finish[0]!();
  await settle();
  const stop = listenForDesktopForeground(focus, visibility, reader.wake);

  focus.dispatchEvent(new Event("focus"));
  visibility.dispatchEvent(new Event("visibilitychange"));
  assert.equal(finish.length, 1, "background presentation does not trigger a read");

  visibility.visibilityState = "visible";
  visibility.dispatchEvent(new Event("visibilitychange"));
  focus.dispatchEvent(new Event("focus"));
  for (let index = 0; index < 5; index += 1) reader.wake();
  assert.equal(finish.length, 2, "the foreground read owns the one flight");
  finish[1]!();
  await settle();
  assert.equal(finish.length, 3, "a burst requests only one trailing read");
  finish[2]!();
  await settle();

  stop();
  focus.dispatchEvent(new Event("focus"));
  visibility.dispatchEvent(new Event("visibilitychange"));
  assert.equal(finish.length, 3);
  reader.dispose();
});

test("an in-flight terminal result is not delivered after an owner change", async () => {
  let current = true;
  let finish: (() => void) | undefined;
  let reads = 0;
  const delivered: string[] = [];
  const reader = startBeichenTerminalCatchUp({
    isCurrent: () => current,
    read: async (isCurrent) => {
      reads += 1;
      await new Promise<void>((resolve) => { finish = resolve; });
      if (isCurrent()) delivered.push("original-terminal-receipt");
    },
  });
  reader.wake();
  current = false;
  finish!();
  await settle();
  assert.deepEqual(delivered, []);
  assert.equal(reads, 1, "a pending hint must not start an old-owner read");
  reader.dispose();
});

test("a failed read leaves the original inbox available for the next hint", async () => {
  let reads = 0;
  const delivered: string[] = [];
  const reader = startBeichenTerminalCatchUp({
    isCurrent: () => true,
    read: async (isCurrent) => {
      reads += 1;
      if (reads === 1) throw new Error("inbox temporarily unavailable");
      if (isCurrent()) delivered.push("original-terminal-receipt");
    },
  });
  await settle();
  assert.equal(reads, 1, "no timer or synthetic send retries the failed read");
  reader.wake();
  await settle();
  assert.deepEqual(delivered, ["original-terminal-receipt"]);
  reader.dispose();
});

test("terminal ACK joins only the same owner epoch and delivery flight", async () => {
  const firstOwner = {};
  const nextOwner = {};
  let owner = firstOwner;
  const sent: string[] = [];
  const pending: Array<{ resolve: (receipt: { acknowledged: boolean }) => void; reject: (cause: Error) => void }> = [];
  const acknowledge = createTerminalDeliveryAcknowledger((deliveryId) => {
    sent.push(deliveryId);
    return new Promise<{ acknowledged: boolean }>((resolve, reject) => pending.push({ resolve, reject }));
  });
  const first = acknowledge(firstOwner, "fixture-delivery", () => owner === firstOwner);
  const duplicate = acknowledge(firstOwner, "fixture-delivery", () => owner === firstOwner);
  assert.equal(first, duplicate);
  await settle();
  assert.deepEqual(sent, ["fixture-delivery"]);
  owner = nextOwner;
  assert.equal(await acknowledge(firstOwner, "fixture-delivery", () => owner === firstOwner), null);
  const next = acknowledge(nextOwner, "fixture-delivery", () => owner === nextOwner);
  assert.notEqual(next, first);
  await settle();
  assert.deepEqual(sent, ["fixture-delivery", "fixture-delivery"]);
  pending[0]!.resolve({ acknowledged: true });
  assert.deepEqual(await first, { acknowledged: true });

  const failure = assert.rejects(next, /fixture temporarily unavailable/);
  pending[1]!.reject(new Error("fixture temporarily unavailable"));
  await failure;
  const retry = acknowledge(nextOwner, "fixture-delivery", () => owner === nextOwner);
  await settle();
  pending[2]!.resolve({ acknowledged: false });
  assert.deepEqual(await retry, { acknowledged: false }, "native absence is not a positive acknowledgement");
  assert.equal(sent.length, 3, "a settled failure may use the existing idempotent route again");
});

test("a revoked epoch before the native ACK is sent does not admit the request", async () => {
  const scope = {};
  let current = true;
  const acknowledge = createTerminalDeliveryAcknowledger(async () => {
    assert.fail("old epoch must not dispatch");
  });
  const pending = acknowledge(scope, "fixture-delivery", () => current);
  current = false;
  assert.equal(await pending, null);
});
