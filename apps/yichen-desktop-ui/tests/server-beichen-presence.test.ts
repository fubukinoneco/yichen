import assert from "node:assert/strict";
import test from "node:test";

import type { BeichenActivitySnapshot } from "../../../.tmp/yichen-contracts/index.js";
import { initialOwnBeichenPresence, subscribeOwnBeichenPresence } from "../src/modules/pixel-room/server-beichen-presence.js";
import type { WorldSessionClock } from "../src/modules/pixel-room/world-session.js";
import type { ServerWorldPresenceInput } from "../src/platform/server-pixel-room-world-runtime.js";

test("explicit initialization has no invented activity or caller authority", () => {
  const input = initialOwnBeichenPresence({ mapId: "home", position: { column: 4, row: 5 } });
  assert.equal(input.beichenPlacementIntent, "initial");
  assert.equal(input.statusText, "");
  assert.doesNotMatch(JSON.stringify(input), /owner_id|member_id|workspace_id|休息|睡觉/);
});

test("guest activity publishes immediately from events, with fixed labels and no content", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  const subscription = subscribeOwnBeichenPresence({
    store,
    clock,
    position: () => ({ mapId: "public-home", position: { column: 4, row: 5 } }),
    publish: async (input) => {
      inputs.push(input);
    },
  });
  store.set(activity("tool"));
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 1);
  assert.deepEqual(inputs[0], {
    actorKind: "beichen",
    beichenPlacementIntent: "status",
    mapId: "public-home",
    position: { column: 4, row: 5 },
    pose: "standing",
    direction: "down",
    action: "work",
    statusText: "使用工具中",
    furnitureInstanceId: null,
    usePointId: null,
  });
  store.set({
    ...activity("thinking"),
    channels: [{ channel: "qq", phase: "thinking" }],
  });
  clock.advance(0);
  await flush();
  assert.equal(inputs[1]?.statusText, "正在聊 QQ");
  assert.doesNotMatch(
    JSON.stringify(inputs),
    /owner_id|workspace_id|member_id|request_id|reasoning|prompt|body_text/,
  );
  subscription.dispose();
});

test("unknown activity never invents idle; known empty channels can publish idle", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  const subscription = subscribeOwnBeichenPresence({
    store,
    clock,
    position: () => ({ mapId: "home", position: { column: 1, row: 2 } }),
    publish: async (input) => {
      inputs.push(input);
    },
  });
  subscription.refresh();
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 0);
  store.set({ ...activity("thinking"), channels: [] });
  clock.advance(0);
  await flush();
  assert.equal(inputs[0]?.action, "idle");
  assert.equal(inputs[0]?.statusText, "休息中");
  store.set(null);
  subscription.refresh();
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 1);
  subscription.dispose();
});

test("status events capture the initial map once and never follow owner movement", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  let position = { mapId: "home", position: { column: 1, row: 2 } };
  let reads = 0;
  const subscription = subscribeOwnBeichenPresence({ store, clock,
    position: () => { reads++; return position; },
    publish: async (input) => { inputs.push(input); } });
  store.set(activity("thinking"));
  clock.advance(0); await flush();
  position = { mapId: "other-room", position: { column: 9, row: 10 } };
  store.set(activity("tool"));
  clock.advance(0); await flush();
  assert.equal(reads, 1);
  assert.ok(inputs.every((input) => input.mapId === "home" && input.position.column === 1
    && input.position.row === 2 && input.beichenPlacementIntent === "status"));
  subscription.dispose();
});

test("burst events coalesce and in-flight changes keep only the latest status", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  const releases: Array<() => void> = [];
  const subscription = subscribeOwnBeichenPresence({
    store,
    clock,
    position: () => ({ mapId: "home", position: { column: 1, row: 2 } }),
    publish: async (input) => {
      inputs.push(input);
      await new Promise<void>((resolve) => {
        releases.push(resolve);
      });
    },
  });
  store.set(activity("thinking"));
  store.set(activity("tool"));
  store.set(activity("responding"));
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 1);
  assert.equal(inputs[0]?.statusText, "回复中");
  store.set(activity("tool"));
  store.set(activity("waiting"));
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 1);
  releases.shift()?.();
  await flush();
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 2);
  assert.equal(inputs[1]?.statusText, "等待回应");
  releases.shift()?.();
  await flush();
  store.set(activity("waiting"));
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 2);
  subscription.refresh();
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 3);
  releases.shift()?.();
  await flush();
  subscription.dispose();
});

test("a return to the in-flight state discards an obsolete queued state", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  let finish!: () => void;
  const subscription = subscribeOwnBeichenPresence({
    store,
    clock,
    position: () => ({ mapId: "home", position: { column: 1, row: 2 } }),
    publish: async (input) => {
      inputs.push(input);
      await new Promise<void>((resolve) => {
        finish = resolve;
      });
    },
  });
  store.set(activity("thinking"));
  clock.advance(0);
  await flush();
  store.set(activity("tool"));
  store.set(activity("thinking"));
  finish();
  await flush();
  clock.advance(0);
  await flush();
  assert.equal(inputs.length, 1);
  subscription.dispose();
});

test("closing or switching the view aborts publication and unsubscribes without retry", async () => {
  const store = new ActivityStore();
  const clock = new Clock();
  const inputs: ServerWorldPresenceInput[] = [];
  let signal: AbortSignal | undefined;
  const subscription = subscribeOwnBeichenPresence({
    store,
    clock,
    position: () => ({ mapId: "home", position: { column: 1, row: 2 } }),
    publish: async (input, publicationSignal) => {
      inputs.push(input);
      signal = publicationSignal;
      await new Promise<void>((_resolve, reject) => {
        publicationSignal.addEventListener(
          "abort",
          () => reject(new Error("cancelled")),
          { once: true },
        );
      });
    },
  });
  store.set(activity("tool"));
  clock.advance(0);
  await flush();
  subscription.dispose();
  assert.equal(signal?.aborted, true);
  assert.equal(store.listeners.size, 0);
  assert.equal(clock.timers.size, 0);
  store.set(activity("responding"));
  subscription.refresh();
  clock.advance(60_000);
  await flush();
  assert.equal(inputs.length, 1);
});

function activity(
  phase: BeichenActivitySnapshot["channels"][number]["phase"],
): BeichenActivitySnapshot {
  return {
    owner_id: "a".repeat(64),
    workspace_id: "b".repeat(32),
    stream_id: "isolated-stream",
    revision: 1,
    updated_at_unix_ms: 123,
    channels: [{ channel: "native", phase }],
  };
}

class ActivityStore {
  readonly listeners = new Set<() => void>();
  #snapshot: BeichenActivitySnapshot | null = null;
  snapshot = () => this.#snapshot;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  set(snapshot: BeichenActivitySnapshot | null): void {
    this.#snapshot = snapshot;
    for (const listener of this.listeners) listener();
  }
}

class Clock implements WorldSessionClock {
  readonly timers = new Map<number, { at: number; callback: () => void }>();
  #now = 0;
  #serial = 0;
  setTimeout(callback: () => void, delayMs: number): unknown {
    const id = ++this.#serial;
    this.timers.set(id, { at: this.#now + delayMs, callback });
    return id;
  }
  clearTimeout(handle: unknown): void {
    this.timers.delete(handle as number);
  }
  advance(ms: number): void {
    const target = this.#now + ms;
    for (;;) {
      const next = [...this.timers.entries()]
        .filter(([, timer]) => timer.at <= target)
        .sort((a, b) => a[1].at - b[1].at)[0];
      if (next === undefined) break;
      this.#now = next[1].at;
      this.timers.delete(next[0]);
      next[1].callback();
    }
    this.#now = target;
  }
}

async function flush(): Promise<void> {
  await new Promise<void>((resolve) => setImmediate(resolve));
}
