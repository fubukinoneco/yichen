import assert from "node:assert/strict";
import test from "node:test";

import {
  type AiAvatarRuntimeAdapter,
  type AiAvatarRuntimeCoordinatorOptions,
  type AiAvatarRuntimeSelection,
  AiAvatarSurfaceReadyGate,
  AiAvatarRuntimeCoordinator as BaseAiAvatarRuntimeCoordinator,
  isCurrentAiAvatarWindowClose,
} from "../src/modules/ai-avatar/index.js";

type Payload = Readonly<{ tag: string }>;
type CoordinatorOptions<TPayload> = Omit<
  AiAvatarRuntimeCoordinatorOptions<TPayload>,
  "forceCloseSharedBubbles"
> &
  Partial<
    Pick<AiAvatarRuntimeCoordinatorOptions<TPayload>, "forceCloseSharedBubbles">
  >;

class AiAvatarRuntimeCoordinator<
  TPayload,
> extends BaseAiAvatarRuntimeCoordinator<TPayload> {
  constructor(options: CoordinatorOptions<TPayload>) {
    super({
      ...options,
      forceCloseSharedBubbles:
        options.forceCloseSharedBubbles ??
        ((payload, context) => options.applySharedBubbles(payload, context)),
    });
  }
}

const OFF: AiAvatarRuntimeSelection = {
  effectiveMode: "off",
  backend: null,
};
const LIVE2D: AiAvatarRuntimeSelection = {
  effectiveMode: "live2d",
  backend: {
    requestedBackend: "gpu",
    effectiveBackend: "gpu",
    supportsHardwareGpu: true,
    fallbackReason: null,
  },
};
const VRM3D: AiAvatarRuntimeSelection = {
  effectiveMode: "vrm3d",
  backend: {
    requestedBackend: "cpu",
    effectiveBackend: "cpu",
    supportsHardwareGpu: true,
    fallbackReason: null,
  },
};

type FakeHooks = Partial<
  Pick<
    AiAvatarRuntimeAdapter<Payload>,
    "start" | "update" | "stop" | "release" | "forceStop"
  >
>;

function fakeAdapter(
  mode: "live2d" | "vrm3d" | "desktop_pet",
  events: string[],
  hooks: FakeHooks = {},
): AiAvatarRuntimeAdapter<Payload> {
  return {
    mode,
    start:
      hooks.start ??
      (async (payload) => {
        events.push(`${mode}:start:${payload.tag}`);
      }),
    update:
      hooks.update ??
      (async (payload) => {
        events.push(`${mode}:update:${payload.tag}`);
      }),
    stop:
      hooks.stop ??
      (async () => {
        events.push(`${mode}:stop`);
      }),
    release:
      hooks.release ??
      (async () => {
        events.push(`${mode}:release`);
      }),
    forceStop:
      hooks.forceStop ??
      (async () => {
        events.push(`${mode}:force-stop`);
      }),
  };
}

function request(
  runtime: AiAvatarRuntimeSelection,
  tag: string,
  rendererRevision = "default:v1",
): Readonly<{
  runtime: AiAvatarRuntimeSelection;
  rendererRevision: string;
  payload: Payload;
}> {
  return { runtime, rendererRevision, payload: { tag } };
}

test("runtime transitions stop and release the old model before starting another", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
  });

  assert.equal(
    (await coordinator.apply(request(LIVE2D, "first"))).status,
    "applied",
  );
  assert.equal(
    (await coordinator.apply(request(VRM3D, "second"))).status,
    "applied",
  );
  assert.deepEqual(events, [
    "bubbles:first",
    "live2d:start:first",
    "live2d:stop",
    "live2d:release",
    "bubbles:second",
    "vrm3d:start:second",
  ]);
  assert.equal(coordinator.snapshot().activeMode, "vrm3d");
});

test("same renderer updates in place without a second resident model", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
  });

  await coordinator.apply(request(LIVE2D, "first"));
  await coordinator.apply(request(LIVE2D, "updated"));
  assert.deepEqual(events, [
    "bubbles:first",
    "live2d:start:first",
    "bubbles:updated",
    "live2d:update:updated",
  ]);
});

test("a delayed close from an old host cannot match a remounted coordinator", async () => {
  let nextGeneration = 0;
  const allocateGeneration = () => {
    nextGeneration += 1;
    return nextGeneration;
  };
  const createCoordinator = () =>
    new AiAvatarRuntimeCoordinator<Payload>({
      adapters: { live2d: fakeAdapter("live2d", []) },
      applySharedBubbles: async () => undefined,
      allocateGeneration,
    });

  const oldCoordinator = createCoordinator();
  const oldResult = await oldCoordinator.apply(request(LIVE2D, "old-host"));
  assert.equal(oldResult.status, "applied");

  const newCoordinator = createCoordinator();
  const newResult = await newCoordinator.apply(request(LIVE2D, "new-host"));
  assert.equal(newResult.status, "applied");
  assert.ok(newResult.generation > oldResult.generation);
  assert.equal(
    isCurrentAiAvatarWindowClose(
      {
        sessionOwner: "native:3",
        generation: oldResult.generation,
      },
      {
        mode: "live2d",
        generation: newResult.generation,
      },
      true,
    ),
    false,
  );
});

test("a model revision change fully releases the old model before reload", async () => {
  const events: string[] = [];
  let residents = 0;
  let peakResidents = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async (payload) => {
          residents += 1;
          peakResidents = Math.max(peakResidents, residents);
          events.push(`live2d:start:${payload.tag}`);
        },
        release: async () => {
          residents -= 1;
          events.push("live2d:release");
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
  });

  await coordinator.apply(request(LIVE2D, "hiyori", "hiyori:v1"));
  await coordinator.apply(request(LIVE2D, "custom", "custom:v1"));
  assert.deepEqual(events, [
    "bubbles:hiyori",
    "live2d:start:hiyori",
    "live2d:stop",
    "live2d:release",
    "bubbles:custom",
    "live2d:start:custom",
  ]);
  assert.equal(residents, 1);
  assert.equal(peakResidents, 1);
  assert.equal(coordinator.snapshot().activeRendererRevision, "custom:v1");
});

test("a hung graceful stop times out and falls back to the real force-stop path", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        stop: async () => {
          events.push("live2d:stop-hung");
          await new Promise<void>(() => undefined);
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    operationTimeoutMs: 15,
    forceStopTimeoutMs: 15,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const startedAt = performance.now();
  const result = await coordinator.apply(request(OFF, "off"));
  assert.equal(result.status, "applied");
  assert.equal(result.forced, true);
  assert.ok(
    result.errors.includes("ai_avatar.runtime_timeout:stop_previous_renderer"),
  );
  assert.ok(performance.now() - startedAt < 500);
  assert.deepEqual(events, [
    "bubbles:on",
    "live2d:start:on",
    "live2d:stop-hung",
    "live2d:force-stop",
    "bubbles:off",
  ]);
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("a hung model release also falls back to force-stop", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        release: async () => {
          events.push("live2d:release-hung");
          await new Promise<void>(() => undefined);
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    operationTimeoutMs: 15,
    forceStopTimeoutMs: 15,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const result = await coordinator.apply(request(OFF, "off"));
  assert.equal(result.status, "applied");
  assert.equal(result.forced, true);
  assert.ok(
    result.errors.includes("ai_avatar.runtime_timeout:release_previous_model"),
  );
  assert.deepEqual(events, [
    "bubbles:on",
    "live2d:start:on",
    "live2d:stop",
    "live2d:release-hung",
    "live2d:force-stop",
    "bubbles:off",
  ]);
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("force disable bypasses graceful hooks and is idempotent", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        stop: async () => {
          throw new Error("graceful stop must not run");
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const first = await coordinator.forceDisable({ tag: "forced-off" });
  const second = await coordinator.forceDisable({ tag: "forced-off-again" });
  assert.equal(first.status, "applied");
  assert.equal(first.forced, true);
  assert.equal(second.status, "applied");
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.deepEqual(events, [
    "bubbles:on",
    "live2d:start:on",
    "live2d:force-stop",
    "bubbles:forced-off",
    "bubbles:forced-off-again",
  ]);
});

test("bursty force-disable requests coalesce to one cleanup and bubble update", async () => {
  let forceStops = 0;
  let bubbleUpdates = 0;
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          forceStops += 1;
        },
      }),
    },
    applySharedBubbles: async () => {
      bubbleUpdates += 1;
    },
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const results = await Promise.all(
    Array.from({ length: 1_000 }, (_, index) =>
      coordinator.forceDisable({ tag: `force-${index}` }),
    ),
  );
  assert.equal(forceStops, 1);
  assert.equal(bubbleUpdates, 2);
  assert.equal(
    results.filter((result) => result.status === "superseded").length,
    999,
  );
  assert.equal(results.at(-1)?.status, "applied");
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("normal, force, normal preserves the force barrier and only applies the latest normal request", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
  });
  await coordinator.apply(request(LIVE2D, "initial", "initial:v1"));

  const discarded = coordinator.apply(
    request(VRM3D, "discarded", "discarded:v1"),
  );
  const forced = coordinator.forceDisable({ tag: "forced-off" });
  const latest = coordinator.apply(request(LIVE2D, "latest", "latest:v1"));

  assert.ok(coordinator.snapshot().pendingTransitions <= 2);
  const [discardedResult, forcedResult, latestResult] = await Promise.all([
    discarded,
    forced,
    latest,
  ]);
  assert.equal(discardedResult.status, "superseded");
  assert.equal(forcedResult.status, "applied");
  assert.equal(latestResult.status, "applied");
  assert.equal(events.includes("vrm3d:start:discarded"), false);
  assert.deepEqual(events, [
    "bubbles:initial",
    "live2d:start:initial",
    "live2d:force-stop",
    "bubbles:forced-off",
    "bubbles:latest",
    "live2d:start:latest",
  ]);
  assert.equal(coordinator.snapshot().activeMode, "live2d");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("a native-length force close completes before a replacement renderer starts", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          events.push("live2d:force-close-start");
          await new Promise<void>((resolve) => setTimeout(resolve, 900));
          events.push("live2d:force-close-finished");
        },
      }),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    forceStopTimeoutMs: 3_000,
  });
  await coordinator.apply(request(LIVE2D, "initial", "initial:v1"));

  const startedAt = performance.now();
  const forced = coordinator.forceDisable({ tag: "forced-off" });
  const replacement = coordinator.apply(
    request(VRM3D, "replacement", "replacement:v1"),
  );
  const [forcedResult, replacementResult] = await Promise.all([
    forced,
    replacement,
  ]);
  const elapsedMs = performance.now() - startedAt;

  assert.equal(forcedResult.status, "applied");
  assert.equal(replacementResult.status, "applied");
  assert.ok(elapsedMs >= 850 && elapsedMs < 2_500, `${elapsedMs}`);
  assert.ok(
    events.indexOf("live2d:force-close-finished") <
      events.indexOf("vrm3d:start:replacement"),
    events.join(","),
  );
  assert.equal(coordinator.snapshot().activeMode, "vrm3d");
  assert.equal(coordinator.snapshot().cleanupRequired, false);
});

test("ten thousand requests stay bounded while renderer start is stalled", async () => {
  let starts = 0;
  let forceStops = 0;
  let markStarted: (() => void) | undefined;
  const started = new Promise<void>((resolve) => {
    markStarted = resolve;
  });
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async () => {
          starts += 1;
          markStarted?.();
          await new Promise<void>(() => undefined);
        },
        forceStop: async () => {
          forceStops += 1;
        },
      }),
    },
    applySharedBubbles: async () => undefined,
    startTimeoutMs: 60_000,
    forceStopTimeoutMs: 50,
  });

  const stalled = coordinator.apply(request(LIVE2D, "stalled", "stalled:v1"));
  await started;
  const rapid: ReturnType<typeof coordinator.apply>[] = [];
  let peakPending = coordinator.snapshot().pendingTransitions;
  for (let index = 0; index < 10_000; index += 1) {
    rapid.push(
      coordinator.apply(request(LIVE2D, `queued-${index}`, `queued:${index}`)),
    );
    peakPending = Math.max(
      peakPending,
      coordinator.snapshot().pendingTransitions,
    );
  }
  const forced = coordinator.forceDisable({ tag: "forced-off" });
  peakPending = Math.max(
    peakPending,
    coordinator.snapshot().pendingTransitions,
  );

  const [stalledResult, ...rest] = await Promise.all([
    stalled,
    ...rapid,
    forced,
  ]);
  const forcedResult = rest.at(-1);
  assert.equal(stalledResult.status, "superseded");
  assert.equal(
    rest.slice(0, -1).every((result) => result.status === "superseded"),
    true,
  );
  assert.equal(forcedResult?.status, "applied");
  assert.ok(peakPending <= 2);
  assert.equal(starts, 1);
  assert.equal(forceStops, 1);
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("a superseded hung start cannot reactivate after force disable", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async () => {
          events.push("live2d:start-hung");
          await new Promise<void>(() => undefined);
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    operationTimeoutMs: 5_000,
    forceStopTimeoutMs: 15,
  });

  const start = coordinator.apply(request(LIVE2D, "on"));
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  const startedAt = performance.now();
  const disable = coordinator.forceDisable({ tag: "forced-off" });
  const [startResult, disableResult] = await Promise.all([start, disable]);
  assert.equal(startResult.status, "superseded");
  assert.equal(disableResult.status, "applied");
  assert.ok(performance.now() - startedAt < 500);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
  assert.ok(events.includes("live2d:force-stop"));
});

test("force disable interrupts a hung update without graceful shutdown", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        update: async () => {
          events.push("live2d:update-hung");
          await new Promise<void>(() => undefined);
        },
        stop: async () => {
          throw new Error("graceful stop must not run");
        },
      }),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    operationTimeoutMs: 5_000,
    forceStopTimeoutMs: 50,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const update = coordinator.apply(request(LIVE2D, "update"));
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  const startedAt = performance.now();
  const disable = coordinator.forceDisable({ tag: "forced-off" });
  const [updateResult, disableResult] = await Promise.all([update, disable]);
  assert.equal(updateResult.status, "superseded");
  assert.equal(updateResult.forced, true);
  assert.equal(disableResult.status, "applied");
  assert.ok(performance.now() - startedAt < 500);
  assert.ok(events.includes("live2d:force-stop"));
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("force disable interrupts a hung graceful stop and prevents replacement startup", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        stop: async () => {
          events.push("live2d:stop-hung");
          await new Promise<void>(() => undefined);
        },
        release: async () => {
          throw new Error("release must not follow an interrupted stop");
        },
      }),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async (payload) => {
      events.push(`bubbles:${payload.tag}`);
    },
    operationTimeoutMs: 5_000,
    forceStopTimeoutMs: 50,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const replacement = coordinator.apply(request(VRM3D, "replacement"));
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  const startedAt = performance.now();
  const disable = coordinator.forceDisable({ tag: "forced-off" });
  const [replacementResult, disableResult] = await Promise.all([
    replacement,
    disable,
  ]);
  assert.equal(replacementResult.status, "superseded");
  assert.equal(disableResult.status, "applied");
  assert.ok(performance.now() - startedAt < 500);
  assert.equal(events.includes("vrm3d:start:replacement"), false);
  assert.ok(events.includes("live2d:force-stop"));
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("a request superseded during bubble work never starts its renderer", async () => {
  const events: string[] = [];
  let releaseFirstBubble: (() => void) | undefined;
  const firstBubble = new Promise<void>((resolve) => {
    releaseFirstBubble = resolve;
  });
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async (payload, context) => {
      events.push(`bubbles:${payload.tag}`);
      if (payload.tag === "first") {
        await Promise.race([
          firstBubble,
          new Promise<void>((resolve) => {
            context.operationSignal.addEventListener("abort", () => resolve(), {
              once: true,
            });
          }),
        ]);
      }
    },
    operationTimeoutMs: 5_000,
  });

  const first = coordinator.apply(request(LIVE2D, "first"));
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  const second = coordinator.apply(request(VRM3D, "second"));
  releaseFirstBubble?.();
  const [firstResult, secondResult] = await Promise.all([first, second]);
  assert.equal(firstResult.status, "superseded");
  assert.equal(secondResult.status, "applied");
  assert.equal(events.includes("live2d:start:first"), false);
  assert.ok(events.includes("vrm3d:start:second"));
});

test("bubble timeout fails closed without starting or retaining a renderer", async () => {
  const events: string[] = [];
  let releaseApply: (() => void) | undefined;
  const applyGate = new Promise<void>((resolve) => {
    releaseApply = resolve;
  });
  let closeAttempts = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async () => applyGate,
    forceCloseSharedBubbles: async () => {
      closeAttempts += 1;
    },
    operationTimeoutMs: 15,
  });

  const result = await coordinator.apply(request(LIVE2D, "on"));
  assert.equal(result.status, "failed");
  assert.ok(
    result.errors.includes("ai_avatar.runtime_timeout:apply_shared_bubbles"),
  );
  assert.equal(events.includes("live2d:start:on"), false);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
  assert.equal(closeAttempts, 1);
  releaseApply?.();
});

test("a timed-out first bubble close can be superseded by one successful retry", async () => {
  const events: string[] = [];
  let releaseFirstClose: (() => void) | undefined;
  const firstCloseGate = new Promise<void>((resolve) => {
    releaseFirstClose = resolve;
  });
  let closeAttempts = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async () => undefined,
    forceCloseSharedBubbles: async () => {
      closeAttempts += 1;
      if (closeAttempts === 1) await firstCloseGate;
    },
    operationTimeoutMs: 15,
    forceStopTimeoutMs: 15,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const result = await coordinator.forceDisable({ tag: "off" });
  assert.equal(result.status, "applied");
  assert.deepEqual(result.errors, []);
  assert.deepEqual(result.warnings, [
    "ai_avatar.runtime_timeout:force_close_shared_bubbles",
  ]);
  assert.equal(closeAttempts, 2);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().cleanupRequired, false);
  assert.equal(coordinator.snapshot().pendingBubbleCloseOperations, 1);
  releaseFirstClose?.();
  while (coordinator.snapshot().pendingBubbleCloseOperations !== 0) {
    await Promise.resolve();
  }
});

test("force disable closes bubbles with OFF context even when payload describes the old mode", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async (payload, context) => {
      events.push(`apply:${payload.tag}:${context.runtime.effectiveMode}`);
    },
    forceCloseSharedBubbles: async (payload, context) => {
      events.push(`close:${payload.tag}:${context.runtime.effectiveMode}`);
    },
  });
  await coordinator.apply(request(LIVE2D, "live-payload"));

  const result = await coordinator.forceDisable({ tag: "live-payload" });
  assert.equal(result.status, "applied");
  assert.deepEqual(events, [
    "apply:live-payload:live2d",
    "live2d:start:live-payload",
    "live2d:force-stop",
    "close:live-payload:off",
  ]);
});

test("renderer start failure force-stops the candidate and compensates shared bubbles", async () => {
  const events: string[] = [];
  let closes = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      vrm3d: fakeAdapter("vrm3d", events, {
        start: async () => {
          events.push("vrm3d:start-failed");
          throw new Error("vrm3d_start_failed");
        },
      }),
    },
    applySharedBubbles: async () => {
      events.push("bubbles:applied");
    },
    forceCloseSharedBubbles: async () => {
      closes += 1;
      events.push("bubbles:closed");
    },
  });

  const result = await coordinator.apply(request(VRM3D, "failed-start"));
  assert.equal(result.status, "failed");
  assert.equal(closes, 1);
  assert.deepEqual(events, [
    "bubbles:applied",
    "vrm3d:start-failed",
    "vrm3d:force-stop",
    "bubbles:closed",
  ]);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().cleanupRequired, false);
});

test("two failed bubble closes fail closed and a later dispose retries cleanup", async () => {
  let closes = 0;
  let failClose = true;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {},
    applySharedBubbles: async () => undefined,
    forceCloseSharedBubbles: async () => {
      closes += 1;
      if (failClose) throw new Error("bubble_close_failed");
    },
  });

  const first = await coordinator.dispose({ tag: "dispose-failed" });
  assert.equal(first.status, "failed");
  assert.equal(closes, 2);
  assert.equal(coordinator.snapshot().cleanupRequired, true);
  assert.equal(coordinator.snapshot().phase, "cleanup_failed");

  failClose = false;
  const retry = await coordinator.dispose({ tag: "dispose-retry" });
  assert.equal(retry.status, "applied");
  assert.equal(closes, 3);
  assert.equal(coordinator.snapshot().cleanupRequired, false);
  assert.equal(coordinator.snapshot().phase, "disposed");
});

test("permanently hung bubble closes are capped at two underlying operations", async () => {
  let closes = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {},
    applySharedBubbles: async () => undefined,
    forceCloseSharedBubbles: async () => {
      closes += 1;
      await new Promise<void>(() => undefined);
    },
    operationTimeoutMs: 15,
  });

  const first = await coordinator.forceDisable({ tag: "first" });
  assert.equal(first.status, "failed");
  assert.equal(closes, 2);
  assert.equal(coordinator.snapshot().pendingBubbleCloseOperations, 2);
  assert.equal(coordinator.snapshot().cleanupRequired, true);

  const second = await coordinator.forceDisable({ tag: "second" });
  assert.equal(second.status, "failed");
  assert.equal(closes, 2);
  assert.ok(
    second.errors.every(
      (error) => error === "ai_avatar.shared_bubbles_close_channel_blocked",
    ),
  );
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("a late start observes an expired lease after timeout cleanup", async () => {
  const events: string[] = [];
  let finishStart: (() => void) | undefined;
  let lateCurrent: boolean | undefined;
  const startGate = new Promise<void>((resolve) => {
    finishStart = resolve;
  });
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async (_payload, context) => {
          await startGate;
          lateCurrent = context.isCurrent();
        },
      }),
    },
    applySharedBubbles: async () => undefined,
    operationTimeoutMs: 15,
    forceStopTimeoutMs: 15,
  });

  const result = await coordinator.apply(request(LIVE2D, "late"));
  assert.equal(result.status, "failed");
  assert.equal(coordinator.snapshot().activeMode, "off");
  finishStart?.();
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.equal(lateCurrent, false);
});

test("cold renderer start has a bounded long timeout while hot update keeps the short deadline", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async () => {
          await new Promise<void>((resolve) => setTimeout(resolve, 60));
        },
        update: async () => {
          await new Promise<void>((resolve) => setTimeout(resolve, 60));
        },
      }),
    },
    applySharedBubbles: async () => undefined,
    operationTimeoutMs: 20,
    startTimeoutMs: 200,
    forceStopTimeoutMs: 20,
  });

  const started = await coordinator.apply(request(LIVE2D, "cold"));
  assert.equal(started.status, "applied");
  const updated = await coordinator.apply(request(LIVE2D, "hot"));
  assert.equal(updated.status, "failed");
  assert.ok(
    updated.errors.includes("ai_avatar.runtime_timeout:update_renderer"),
  );
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("repeated enable, switch, disable cycles leave no active renderer", async () => {
  const events: string[] = [];
  let residentModels = 0;
  let peakResidentModels = 0;
  const createTrackedAdapter = (
    mode: "live2d" | "vrm3d",
  ): AiAvatarRuntimeAdapter<Payload> =>
    fakeAdapter(mode, events, {
      start: async () => {
        residentModels += 1;
        peakResidentModels = Math.max(peakResidentModels, residentModels);
      },
      release: async () => {
        residentModels -= 1;
      },
      forceStop: async () => {
        residentModels = Math.max(0, residentModels - 1);
      },
    });
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: createTrackedAdapter("live2d"),
      vrm3d: createTrackedAdapter("vrm3d"),
    },
    applySharedBubbles: async () => undefined,
  });

  for (let cycle = 0; cycle < 100; cycle += 1) {
    await coordinator.apply(request(LIVE2D, `live2d-${cycle}`));
    await coordinator.apply(request(VRM3D, `vrm-${cycle}`));
    await coordinator.apply(request(OFF, `off-${cycle}`));
  }
  assert.equal(residentModels, 0);
  assert.equal(peakResidentModels, 1);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("one thousand rapid requests drain without dual residency or late activation", async () => {
  let residentModels = 0;
  let peakResidentModels = 0;
  const events: string[] = [];
  const createTrackedAdapter = (
    mode: "live2d" | "vrm3d",
  ): AiAvatarRuntimeAdapter<Payload> =>
    fakeAdapter(mode, events, {
      start: async () => {
        residentModels += 1;
        peakResidentModels = Math.max(peakResidentModels, residentModels);
      },
      release: async () => {
        residentModels -= 1;
      },
      forceStop: async () => {
        residentModels = Math.max(0, residentModels - 1);
      },
    });
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: createTrackedAdapter("live2d"),
      vrm3d: createTrackedAdapter("vrm3d"),
    },
    applySharedBubbles: async () => undefined,
  });
  await coordinator.apply(request(LIVE2D, "initial"));

  const startedAt = performance.now();
  const requests: Promise<unknown>[] = [];
  for (let index = 0; index < 1_000; index += 1) {
    requests.push(
      coordinator.apply(
        request(
          index % 2 === 0 ? VRM3D : LIVE2D,
          `rapid-${index}`,
          `model:${index % 7}`,
        ),
      ),
    );
  }
  requests.push(coordinator.forceDisable({ tag: "final-off" }));
  await Promise.all(requests);
  assert.ok(performance.now() - startedAt < 2_000);
  assert.equal(residentModels, 0);
  assert.equal(peakResidentModels, 1);
  assert.equal(coordinator.snapshot().activeMode, "off");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("failed force-stop is reported and never pretends the renderer is off", async () => {
  const events: string[] = [];
  let bubbleCloses = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          throw new Error("native_force_stop_failed");
        },
      }),
    },
    applySharedBubbles: async () => undefined,
    forceCloseSharedBubbles: async () => {
      bubbleCloses += 1;
    },
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const result = await coordinator.forceDisable({ tag: "off" });
  assert.equal(result.status, "failed");
  assert.equal(result.forced, true);
  assert.ok(result.errors.includes("native_force_stop_failed"));
  assert.equal(coordinator.snapshot().activeMode, "live2d");
  assert.equal(coordinator.snapshot().cleanupRequired, true);
  assert.equal(coordinator.snapshot().phase, "cleanup_failed");
  assert.equal(bubbleCloses, 1);
});

test("a partially started renderer remains owned when emergency cleanup fails", async () => {
  const events: string[] = [];
  let forceAttempts = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        start: async () => {
          throw new Error("partial_start_failed");
        },
        forceStop: async () => {
          forceAttempts += 1;
          throw new Error("partial_force_stop_failed");
        },
      }),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async () => undefined,
  });

  const failedStart = await coordinator.apply(request(LIVE2D, "partial"));
  assert.equal(failedStart.status, "failed");
  assert.equal(coordinator.snapshot().activeMode, "live2d");
  assert.equal(coordinator.snapshot().cleanupRequired, true);

  const blockedReplacement = await coordinator.apply(
    request(VRM3D, "must-not-start"),
  );
  assert.equal(blockedReplacement.status, "failed");
  assert.equal(events.includes("vrm3d:start:must-not-start"), false);
  assert.equal(coordinator.snapshot().activeMode, "live2d");
  assert.equal(forceAttempts, 2);
});

test("dispose force-cleans the renderer and rejects future activation", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async () => undefined,
  });
  await coordinator.apply(request(LIVE2D, "on"));
  const disposed = await coordinator.dispose({ tag: "dispose" });
  assert.equal(disposed.status, "applied");
  assert.equal(coordinator.snapshot().disposed, true);
  assert.equal(coordinator.snapshot().activeMode, "off");

  const lateStart = await coordinator.apply(request(LIVE2D, "late"));
  assert.equal(lateStart.status, "failed");
  assert.deepEqual(lateStart.errors, [
    "ai_avatar.runtime_coordinator_disposed",
  ]);
});

test("successful dispose and later force-disable are permanent no-ops", async () => {
  let bubbles = 0;
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: { live2d: fakeAdapter("live2d", events) },
    applySharedBubbles: async () => {
      bubbles += 1;
    },
  });
  await coordinator.apply(request(LIVE2D, "on"));
  const first = await coordinator.dispose({ tag: "dispose" });
  const generation = coordinator.snapshot().latestGeneration;
  const second = await coordinator.dispose({ tag: "dispose-again" });
  const afterForce = await coordinator.forceDisable({ tag: "force-after" });

  assert.equal(first.status, "applied");
  assert.equal(second, first);
  assert.equal(afterForce, first);
  assert.equal(bubbles, 2);
  assert.equal(coordinator.snapshot().latestGeneration, generation);
  assert.equal(coordinator.snapshot().phase, "disposed");
});

test("repeated force-disable calls are superseded by one non-droppable dispose", async () => {
  let forceStops = 0;
  let bubbles = 0;
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          forceStops += 1;
        },
      }),
    },
    applySharedBubbles: async () => {
      bubbles += 1;
    },
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const firstForce = coordinator.forceDisable({ tag: "force-1" });
  const secondForce = coordinator.forceDisable({ tag: "force-2" });
  const firstDispose = coordinator.dispose({ tag: "dispose" });
  const secondDispose = coordinator.dispose({ tag: "dispose-again" });

  assert.equal(firstDispose, secondDispose);
  assert.ok(coordinator.snapshot().pendingTransitions <= 1);
  const [firstForceResult, secondForceResult, disposeResult] =
    await Promise.all([firstForce, secondForce, firstDispose]);
  assert.equal(firstForceResult.status, "superseded");
  assert.equal(secondForceResult.status, "superseded");
  assert.equal(disposeResult.status, "applied");
  assert.equal(forceStops, 1);
  assert.equal(bubbles, 2);
  assert.equal(coordinator.snapshot().phase, "disposed");
  assert.equal(coordinator.snapshot().pendingTransitions, 0);
});

test("dispose rejects a concurrent activation before cleanup completes", async () => {
  const events: string[] = [];
  let finishForceStop: (() => void) | undefined;
  const forceStopGate = new Promise<void>((resolve) => {
    finishForceStop = resolve;
  });
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          events.push("live2d:force-stop-wait");
          await forceStopGate;
        },
      }),
    },
    applySharedBubbles: async () => undefined,
    forceStopTimeoutMs: 5_000,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const disposing = coordinator.dispose({ tag: "dispose" });
  const lateStart = await coordinator.apply(request(LIVE2D, "late"));
  assert.equal(lateStart.status, "failed");
  assert.equal(coordinator.snapshot().phase, "disposing");
  finishForceStop?.();
  assert.equal((await disposing).status, "applied");
  assert.equal(coordinator.snapshot().phase, "disposed");
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("dispose retries emergency cleanup after a failed first attempt", async () => {
  const events: string[] = [];
  let forceAttempts = 0;
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events, {
        forceStop: async () => {
          forceAttempts += 1;
          if (forceAttempts === 1) {
            throw new Error("first_force_stop_failed");
          }
        },
      }),
    },
    applySharedBubbles: async () => undefined,
  });
  await coordinator.apply(request(LIVE2D, "on"));

  const first = await coordinator.dispose({ tag: "first-dispose" });
  assert.equal(first.status, "failed");
  assert.equal(coordinator.snapshot().phase, "cleanup_failed");
  assert.equal(coordinator.snapshot().activeMode, "live2d");
  assert.equal(
    (await coordinator.apply(request(LIVE2D, "late"))).status,
    "failed",
  );

  const retry = await coordinator.dispose({ tag: "retry-dispose" });
  assert.equal(retry.status, "applied");
  assert.equal(forceAttempts, 2);
  assert.equal(coordinator.snapshot().phase, "disposed");
  assert.equal(coordinator.snapshot().activeMode, "off");
});

test("runtime identity is snapshotted before caller mutation", async () => {
  const events: string[] = [];
  const coordinator = new AiAvatarRuntimeCoordinator<Payload>({
    adapters: {
      live2d: fakeAdapter("live2d", events),
      vrm3d: fakeAdapter("vrm3d", events),
    },
    applySharedBubbles: async () => undefined,
  });
  const mutable = {
    runtime: {
      effectiveMode: "live2d",
      backend: {
        requestedBackend: "gpu",
        effectiveBackend: "gpu",
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
    rendererRevision: "hiyori:v1",
    payload: { tag: "snapshot" },
  } as unknown as Parameters<typeof coordinator.apply>[0];

  const applying = coordinator.apply(mutable);
  (
    mutable.runtime as unknown as {
      effectiveMode: "vrm3d";
    }
  ).effectiveMode = "vrm3d";
  (
    mutable as unknown as {
      rendererRevision: string;
    }
  ).rendererRevision = "mutated:v2";
  assert.equal((await applying).status, "applied");
  assert.ok(events.includes("live2d:start:snapshot"));
  assert.equal(events.includes("vrm3d:start:snapshot"), false);
  assert.equal(coordinator.snapshot().activeRendererRevision, "hiyori:v1");
});

test("surface-ready waiters fail closed at a fixed capacity", async () => {
  const gate = new AiAvatarSurfaceReadyGate();
  const waiters = Array.from({ length: 9 }, (_, generation) =>
    gate.wait({ sessionOwner: `surface-${generation}`, generation }),
  );

  assert.equal(gate.pendingCount(), 8);
  const evicted = waiters[0];
  assert.ok(evicted);
  await assert.rejects(evicted, /ai_avatar\.surface_render_capacity_reached/);
  for (let generation = 1; generation < waiters.length; generation += 1) {
    assert.equal(
      gate.accept({
        sessionOwner: `surface-${generation}`,
        generation,
        status: "ready",
      }),
      true,
    );
  }
  await Promise.all(waiters.slice(1));
  assert.equal(gate.pendingCount(), 0);
});
