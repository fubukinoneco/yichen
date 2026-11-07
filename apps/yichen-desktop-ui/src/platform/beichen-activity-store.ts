import { listen } from "@tauri-apps/api/event";
import { useSyncExternalStore } from "react";
import type { BeichenActivitySnapshot } from "../../../../.tmp/yichen-contracts/index.js";
import { beichenRuntime } from "./beichen-runtime.js";
import type { ConversationLiveActivity } from "./conversation-live-runtime.js";

type Listener = () => void;
type ActivityStorePorts = Readonly<{
  read: () => Promise<BeichenActivitySnapshot | null>;
  listen: (
    listener: (snapshot: BeichenActivitySnapshot) => void,
  ) => Promise<() => void>;
  setTimeout: (callback: () => void, delayMs: number) => unknown;
  clearTimeout: (handle: unknown) => void;
}>;
const defaultPorts: ActivityStorePorts = {
  read: () => beichenRuntime.activitySnapshot(),
  listen: async (listener) =>
    listen<BeichenActivitySnapshot>("beichen-activity-update", ({ payload }) =>
      listener(payload),
    ),
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (handle) =>
    globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};
const idleIntervals = [60_000, 120_000, 180_000, 300_000] as const;

/** One read-only host cache for all visual projections, independent of conversation selection. */
export class BeichenActivityStore {
  readonly #listeners = new Set<Listener>();
  readonly #retiredStreams = new Set<string>();
  readonly #ports: ActivityStorePorts;
  readonly #ownerId: string;
  readonly #workspaceId: string;
  #snapshot: BeichenActivitySnapshot | null = null;
  #generation = 0;
  #eventRevision = 0;
  #idleSamples = 0;
  #timer: unknown;
  #stopEvents: (() => void) | undefined;
  #flight: Promise<BeichenActivitySnapshot | null> | null = null;

  constructor(
    ownerId: string,
    workspaceId: string,
    ports: ActivityStorePorts = defaultPorts,
  ) {
    this.#ownerId = ownerId;
    this.#workspaceId = workspaceId;
    this.#ports = ports;
  }

  snapshot = (): BeichenActivitySnapshot | null => this.#snapshot;
  subscribe = (listener: Listener): (() => void) => {
    this.#listeners.add(listener);
    if (this.#listeners.size === 1) this.#start();
    return () => {
      this.#listeners.delete(listener);
      if (this.#listeners.size === 0) this.#stop();
    };
  };

  read = (): Promise<BeichenActivitySnapshot | null> => {
    if (this.#flight !== null) return this.#flight;
    const generation = this.#generation;
    const eventRevision = this.#eventRevision;
    let flight: Promise<BeichenActivitySnapshot | null>;
    flight = this.#ports
      .read()
      .then((snapshot) => {
        if (
          generation === this.#generation &&
          eventRevision === this.#eventRevision
        ) {
          if (snapshot === null) this.#publish(null);
          else this.#accept(snapshot);
        }
        return this.#snapshot;
      })
      .finally(() => {
        if (this.#flight === flight) this.#flight = null;
      });
    this.#flight = flight;
    return flight;
  };

  dispose(): void {
    this.#stop();
    this.#listeners.clear();
    this.#snapshot = null;
    this.#retiredStreams.clear();
  }

  #accept(snapshot: BeichenActivitySnapshot): boolean {
    if (
      !validActivitySnapshot(snapshot) ||
      snapshot.owner_id !== this.#ownerId ||
      snapshot.workspace_id !== this.#workspaceId ||
      this.#retiredStreams.has(snapshot.stream_id)
    )
      return false;
    if (
      this.#snapshot?.stream_id === snapshot.stream_id &&
      this.#snapshot.revision >= snapshot.revision
    )
      return false;
    if (
      this.#snapshot !== null &&
      this.#snapshot.stream_id !== snapshot.stream_id
    )
      this.#retiredStreams.add(this.#snapshot.stream_id);
    this.#publish(snapshot);
    return true;
  }

  #publish(snapshot: BeichenActivitySnapshot | null): void {
    if (this.#snapshot === snapshot) return;
    this.#snapshot = snapshot;
    for (const listener of this.#listeners) listener();
  }

  #start(): void {
    const generation = ++this.#generation;
    this.#idleSamples = 0;
    void this.#ports
      .listen((snapshot) => {
        if (generation !== this.#generation || !this.#accept(snapshot)) return;
        this.#eventRevision += 1;
        this.#idleSamples = 0;
        this.#schedule(60_000, generation);
      })
      .then((stop) => {
        if (generation !== this.#generation) stop();
        else this.#stopEvents = stop;
      })
      .catch(() => undefined);
    void this.#poll(generation);
  }

  #stop(): void {
    this.#generation += 1;
    this.#stopEvents?.();
    this.#stopEvents = undefined;
    if (this.#timer !== undefined) this.#ports.clearTimeout(this.#timer);
    this.#timer = undefined;
    this.#flight = null;
  }

  #schedule(delayMs: number, generation: number): void {
    if (this.#timer !== undefined) this.#ports.clearTimeout(this.#timer);
    this.#timer = this.#ports.setTimeout(() => {
      this.#timer = undefined;
      void this.#poll(generation);
    }, delayMs);
  }

  async #poll(generation: number): Promise<void> {
    const eventRevision = this.#eventRevision;
    try {
      await this.read();
      if (eventRevision === this.#eventRevision)
        this.#idleSamples =
          (this.#snapshot?.channels.length ?? 0) === 0
            ? this.#idleSamples + 1
            : 0;
    } catch {
      this.#idleSamples = 0;
    }
    if (generation !== this.#generation || this.#listeners.size === 0) return;
    this.#schedule(
      idleIntervals[Math.min(3, Math.floor(this.#idleSamples / 3))] ?? 300_000,
      generation,
    );
  }
}

export function validActivitySnapshot(value: BeichenActivitySnapshot): boolean {
  if (
    typeof value !== "object" ||
    value === null ||
    Object.keys(value).some(
      (key) =>
        ![
          "owner_id",
          "workspace_id",
          "stream_id",
          "revision",
          "updated_at_unix_ms",
          "channels",
        ].includes(key),
    )
  )
    return false;
  if (
    ![value.owner_id, value.workspace_id, value.stream_id].every(
      (item) =>
        typeof item === "string" && item.length > 0 && item.length <= 256,
    ) ||
    !Number.isSafeInteger(value.revision) ||
    value.revision < 1 ||
    !Number.isSafeInteger(value.updated_at_unix_ms) ||
    !Array.isArray(value.channels) ||
    value.channels.length > 5
  )
    return false;
  const channels = new Set<string>();
  return value.channels.every((item) => {
    if (
      typeof item !== "object" ||
      item === null ||
      Object.keys(item).some((key) => key !== "channel" && key !== "phase") ||
      ![
        "native",
        "personal_framework",
        "server_framework",
        "qq",
        "other",
      ].includes(item.channel) ||
      !["queued", "thinking", "tool", "responding", "waiting"].includes(
        item.phase,
      ) ||
      channels.has(item.channel) ||
      (item.channel === "qq" && item.phase !== "thinking")
    )
      return false;
    channels.add(item.channel);
    return true;
  });
}

export function useBeichenActivitySnapshot(
  store: BeichenActivityStore | null,
): BeichenActivitySnapshot | null {
  return useSyncExternalStore(
    store?.subscribe ?? noSubscription,
    store?.snapshot ?? emptySnapshot,
    emptySnapshot,
  );
}
const noSubscription = (): (() => void) => () => undefined;
const emptySnapshot = (): null => null;

export class RemoteBeichenActivityStore {
  readonly #listeners = new Set<Listener>();
  readonly #retiredStreams = new Set<string>();
  #snapshot: BeichenActivitySnapshot | null = null;
  constructor(
    readonly ownerId: string,
    readonly workspaceId: string,
  ) {}
  snapshot = (): BeichenActivitySnapshot | null => this.#snapshot;
  subscribe = (listener: Listener): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };
  receive = (activity: ConversationLiveActivity | null): void => {
    if (activity === null) {
      if (this.#snapshot === null) return;
      this.#snapshot = null;
      for (const listener of this.#listeners) listener();
      return;
    }
    const snapshot = {
      ...activity,
      owner_id: this.ownerId,
      workspace_id: this.workspaceId,
      updated_at_unix_ms: Date.now(),
    };
    if (
      !validActivitySnapshot(snapshot) ||
      this.#retiredStreams.has(snapshot.stream_id) ||
      (snapshot.stream_id === this.#snapshot?.stream_id &&
        snapshot.revision <= this.#snapshot.revision)
    )
      return;
    if (
      this.#snapshot !== null &&
      this.#snapshot.stream_id !== snapshot.stream_id
    )
      this.#retiredStreams.add(this.#snapshot.stream_id);
    this.#snapshot = snapshot;
    for (const listener of this.#listeners) listener();
  };
}
const remoteStores = new WeakMap<
  object,
  Map<string, RemoteBeichenActivityStore>
>();
export function remoteBeichenActivityStore(
  runtime: object,
  ownerId: string,
  workspaceId: string,
): RemoteBeichenActivityStore {
  let scopes = remoteStores.get(runtime);
  if (scopes === undefined) {
    scopes = new Map();
    remoteStores.set(runtime, scopes);
  }
  const key = JSON.stringify([ownerId, workspaceId]);
  let store = scopes.get(key);
  if (store === undefined) {
    store = new RemoteBeichenActivityStore(ownerId, workspaceId);
    scopes.set(key, store);
  }
  return store;
}

export function coarseBeichenActivity(
  snapshot: BeichenActivitySnapshot | null,
): { phase: "thinking" | "working" | "speaking"; text: string } | null {
  const channel =
    snapshot?.channels.find((item) => item.channel !== "qq") ??
    snapshot?.channels[0];
  if (channel === undefined) return null;
  if (channel.channel === "qq") return { phase: "thinking", text: "正在聊 QQ" };
  if (channel.channel === "server_framework")
    return { phase: "working", text: "正在处理服务器对话" };
  if (channel.channel === "other")
    return { phase: "working", text: "正在处理其他渠道" };
  if (channel.phase === "tool") return { phase: "working", text: "使用工具中" };
  if (channel.phase === "responding")
    return { phase: "speaking", text: "回复中" };
  if (channel.phase === "waiting")
    return { phase: "thinking", text: "等待回应" };
  return {
    phase: "thinking",
    text: channel.phase === "queued" ? "等待处理" : "思考中",
  };
}
