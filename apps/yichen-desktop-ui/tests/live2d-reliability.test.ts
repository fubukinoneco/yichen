import assert from "node:assert/strict";
import test from "node:test";
import { Live2dControlPump } from "../src/modules/live2d/control-pump.js";
import {
  createLive2dReplyExpiryController,
  live2dReplyOwnsActivityCue,
} from "../src/modules/live2d/reply-coalescing.js";

test("Live2D reply expiry pauses for bubble editing and resumes the remainder", () => {
  let nowMs = 1_000;
  let nextTimerId = 1;
  const timers = new Map<
    number,
    Readonly<{ callback: () => void; deadlineMs: number }>
  >();
  let expirations = 0;
  const expiry = createLive2dReplyExpiryController(
    {
      now: () => nowMs,
      schedule: (callback, delayMs) => {
        const timerId = nextTimerId;
        nextTimerId += 1;
        timers.set(timerId, { callback, deadlineMs: nowMs + delayMs });
        return timerId;
      },
      cancel: (timerId) => {
        timers.delete(timerId);
      },
    },
    () => {
      expirations += 1;
    },
  );
  const advance = (durationMs: number) => {
    nowMs += durationMs;
    for (const [timerId, timer] of [...timers]) {
      if (timer.deadlineMs > nowMs) continue;
      timers.delete(timerId);
      timer.callback();
    }
  };

  expiry.show(120);
  advance(45);
  expiry.pause();
  advance(2_000);
  assert.equal(expirations, 0);

  expiry.resume();
  advance(74);
  assert.equal(expirations, 0);
  advance(1);
  assert.equal(expirations, 1);
});

test("Live2D replies received during editing start expiry after editing", () => {
  let nowMs = 0;
  let scheduledDelay: number | null = null;
  const expiry = createLive2dReplyExpiryController(
    {
      now: () => nowMs,
      schedule: (_callback, delayMs) => {
        scheduledDelay = delayMs;
        return 1;
      },
      cancel: () => undefined,
    },
    () => undefined,
  );

  expiry.pause();
  expiry.show(800);
  nowMs = 5_000;
  assert.equal(scheduledDelay, null);
  expiry.resume();
  assert.equal(scheduledDelay, 800);
});

test("Live2D reply cue owns its active request but not the next request", () => {
  assert.equal(live2dReplyOwnsActivityCue("request-1", "request-1"), true);
  assert.equal(live2dReplyOwnsActivityCue("request-1", "request-2"), false);
  assert.equal(live2dReplyOwnsActivityCue("request-1", null), false);
  assert.equal(live2dReplyOwnsActivityCue(null, "request-1"), false);
});

test("Live2D control pump keeps browser timer receivers bound", async () => {
  const scheduleDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "setTimeout",
  );
  const cancelDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "clearTimeout",
  );
  let nextTimerId = 0;
  let cancelCount = 0;
  Object.defineProperty(globalThis, "setTimeout", {
    configurable: true,
    value: function receiverSensitiveSetTimeout(this: unknown) {
      if (this !== globalThis) throw new TypeError("Illegal invocation");
      nextTimerId += 1;
      return nextTimerId;
    },
  });
  Object.defineProperty(globalThis, "clearTimeout", {
    configurable: true,
    value: function receiverSensitiveClearTimeout(this: unknown) {
      if (this !== globalThis) throw new TypeError("Illegal invocation");
      cancelCount += 1;
    },
  });

  try {
    const pump = new Live2dControlPump({ publish: async () => undefined });
    assert.equal(
      await pump.enqueue({ kind: "status", phase: null, text: null }),
      "published",
    );
    while (pump.snapshot().inFlight !== 0) await Promise.resolve();
    assert.equal(nextTimerId, 2);
    assert.equal(cancelCount, 2);
  } finally {
    if (scheduleDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "setTimeout");
    } else {
      Object.defineProperty(globalThis, "setTimeout", scheduleDescriptor);
    }
    if (cancelDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "clearTimeout");
    } else {
      Object.defineProperty(globalThis, "clearTimeout", cancelDescriptor);
    }
  }
});

test("Live2D control pump stays at one in-flight plus one latest item under a hung IPC", async () => {
  let releaseFirst: (() => void) | null = null;
  const firstGate = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });
  let publishCount = 0;
  const pump = new Live2dControlPump({
    timeoutMs: 20,
    publish: async () => {
      publishCount += 1;
      if (publishCount === 1) await firstGate;
    },
  });
  pump.reset(1);
  const first = pump.enqueue({
    kind: "status",
    phase: "thinking",
    text: "first",
  });
  const firstRejected = assert.rejects(
    first,
    /live2d\.control_publish_timeout/,
  );
  const burst = Array.from({ length: 10_000 }, (_, index) =>
    pump.enqueue(
      index % 2 === 0
        ? {
            kind: "status" as const,
            phase: "thinking" as const,
            text: `status-${index}`,
          }
        : {
            kind: "reply" as const,
            text: `reply-${index}`,
            animate: false,
          },
    ),
  );
  const burstSettled = Promise.allSettled(burst);
  assert.deepEqual(pump.snapshot(), {
    epoch: 1,
    inFlight: 1,
    pending: 1,
    timedOut: false,
  });

  pump.reset(2);
  const replacement = pump.enqueue({
    kind: "status",
    phase: null,
    text: null,
  });
  const replacementSettled = Promise.allSettled([replacement]);
  assert.equal(pump.snapshot().pending, 1);
  await firstRejected;
  await burstSettled;
  const [replacementResult] = await replacementSettled;
  assert.equal(replacementResult?.status, "rejected");
  assert.deepEqual(pump.snapshot(), {
    epoch: 2,
    inFlight: 1,
    pending: 0,
    timedOut: true,
  });
  await assert.rejects(
    pump.enqueue({ kind: "reply", text: "blocked", animate: false }),
    /live2d\.control_channel_blocked/,
  );
  assert.equal(publishCount, 1);

  (releaseFirst as (() => void) | null)?.();
  while (pump.snapshot().inFlight !== 0) await Promise.resolve();
  const recovered = await pump.enqueue({
    kind: "status",
    phase: null,
    text: null,
  });
  assert.equal(recovered, "published");
  assert.equal(publishCount, 2);
  assert.equal(
    await pump.enqueue({ kind: "status", phase: null, text: "old epoch" }, 1),
    "stale",
  );
});

test("Live2D control pump escalates one hard hang and cancels escalation after settlement", async () => {
  type ScheduledTimer = Readonly<{
    callback: () => void;
    delayMs: number;
  }>;
  let nextTimer = 0;
  const timers = new Map<number, ScheduledTimer>();
  const schedule = (callback: () => void, delayMs: number) => {
    const timer = ++nextTimer;
    timers.set(timer, { callback, delayMs });
    return timer as unknown as ReturnType<typeof setTimeout>;
  };
  const cancel = (timer: ReturnType<typeof setTimeout>) => {
    timers.delete(timer as unknown as number);
  };
  const fireDelay = (delayMs: number) => {
    for (const [timer, scheduled] of [...timers]) {
      if (scheduled.delayMs !== delayMs) continue;
      timers.delete(timer);
      scheduled.callback();
    }
  };
  let releasePublish: (() => void) | null = null;
  const publishGate = new Promise<void>((resolve) => {
    releasePublish = resolve;
  });
  const hardHangs: number[] = [];
  const pump = new Live2dControlPump({
    timeoutMs: 20,
    hardHangTimeoutMs: 60,
    schedule,
    cancel,
    onHardHang: (_control, epoch) => hardHangs.push(epoch),
    publish: async () => publishGate,
  });
  pump.reset(7);
  const publishing = pump.enqueue({
    kind: "status",
    phase: "thinking",
    text: "hung",
  });

  fireDelay(20);
  await assert.rejects(publishing, /live2d\.control_publish_timeout/);
  assert.equal(hardHangs.length, 0);
  fireDelay(60);
  fireDelay(60);
  assert.equal(hardHangs.length, 1);
  assert.equal(hardHangs[0], 7);

  (releasePublish as (() => void) | null)?.();
  while (pump.snapshot().inFlight !== 0) await Promise.resolve();
  assert.equal(timers.size, 0);
  assert.equal(hardHangs.length, 1);

  let releaseRecovered: (() => void) | null = null;
  const recoveredGate = new Promise<void>((resolve) => {
    releaseRecovered = resolve;
  });
  const recovered = new Live2dControlPump({
    timeoutMs: 20,
    hardHangTimeoutMs: 60,
    schedule,
    cancel,
    onHardHang: (_control, epoch) => hardHangs.push(epoch),
    publish: async () => recoveredGate,
  });
  recovered.reset(8);
  const recoveredPublishing = recovered.enqueue({
    kind: "status",
    phase: null,
    text: null,
  });
  (releaseRecovered as (() => void) | null)?.();
  assert.equal(await recoveredPublishing, "published");
  while (recovered.snapshot().inFlight !== 0) await Promise.resolve();
  fireDelay(60);
  assert.equal(hardHangs.length, 1);
  assert.equal(hardHangs[0], 7);
});

test("Live2D control pump preserves a pending critical control from status churn", async () => {
  let releaseFirst: (() => void) | null = null;
  const firstGate = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });
  const published: string[] = [];
  const pump = new Live2dControlPump({
    timeoutMs: 1_000,
    publish: async (control) => {
      published.push(control.kind);
      if (published.length === 1) await firstGate;
    },
  });
  pump.reset(1);
  const first = pump.enqueue({
    kind: "status",
    phase: "thinking",
    text: "busy",
  });
  const critical = pump.enqueue({ kind: "cue", cue: "tool" });
  assert.equal(
    await pump.enqueue({
      kind: "status",
      phase: "thinking",
      text: "newer but noncritical",
    }),
    "dropped",
  );
  assert.equal(pump.snapshot().pending, 1);
  (releaseFirst as (() => void) | null)?.();
  assert.equal(await first, "published");
  assert.equal(await critical, "published");
  while (pump.snapshot().inFlight !== 0) await Promise.resolve();
  assert.deepEqual(published, ["status", "cue"]);
  assert.deepEqual(pump.snapshot(), {
    epoch: 1,
    inFlight: 0,
    pending: 0,
    timedOut: false,
  });
});
