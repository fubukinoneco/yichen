import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { loadLive2dSettings } from "../live2d/settings.js";
import type { AiAvatarEffectiveMode, AiAvatarSettings } from "./contracts.js";
import {
  commitAiAvatarAndLive2dSettings,
  type AiAvatarLive2dStorage,
} from "./live2d-compatibility.js";
import { resolveAiAvatarRuntimeSelection } from "./mode-capabilities.js";
import {
  type AiAvatarControlProfile,
  resolveAiAvatarControlProfile,
} from "./prompt-contract.js";
import {
  aiAvatarRuntimeControlRevision,
  type AiAvatarRuntimeActivationSnapshot,
  readAiAvatarRuntimeActivation,
  subscribeAiAvatarRuntimeActivation,
} from "./runtime-activation.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  aiAvatarSettingsStorageKey,
  loadAiAvatarSettings,
  normalizeAiAvatarSettings,
} from "./settings.js";

export const AI_AVATAR_CONTROL_REQUEST_EVENT =
  "yichen://ai-avatar-control-request";
export const AI_AVATAR_CONTROL_CANCEL_EVENT =
  "yichen://ai-avatar-control-cancel";

export type AiAvatarHostControlScope = Readonly<{
  personId: string;
  workspaceId: string;
  isCurrent: () => boolean;
}>;

export type AiAvatarHostControlSnapshot = Readonly<{
  enabled: boolean;
  selected_mode: Exclude<AiAvatarEffectiveMode, "off">;
  effective_mode: AiAvatarEffectiveMode;
  runtime_phase: AiAvatarRuntimeActivationSnapshot["phase"];
  control_profile: AiAvatarControlProfile;
}>;

type ControlAuthority = Readonly<{
  request_id: string;
  authority_token: string;
  owner_person_id: string;
  workspace_id: string;
}>;
type ControlRequest = ControlAuthority & Readonly<{
  enabled: boolean;
  expected_snapshot_revision: number;
  deadline_unix_ms: number;
}>;

export type AiAvatarHostControlPorts = Readonly<{
  storage: AiAvatarLive2dStorage;
  invoke: <T>(command: string, args: { request: object }) => Promise<T>;
  listen: (
    event: string,
    listener: (payload: unknown) => void | Promise<void>,
  ) => Promise<() => void>;
  readActivation: (personId: string) => AiAvatarRuntimeActivationSnapshot | null;
  subscribeActivation: (listener: (personId: string) => void) => () => void;
  subscribeSettings: (listener: (personId: string) => void) => () => void;
  now: () => number;
  scheduleTimeout: (callback: () => void, delayMs: number) => () => void;
}>;

type Observation = Readonly<{
  settings: AiAvatarSettings;
  activation: AiAvatarRuntimeActivationSnapshot | null;
  snapshot: AiAvatarHostControlSnapshot;
  epoch: number;
}>;
type Pending = {
  request: ControlRequest;
  deadline: number;
  cancelTimer: () => void;
  cancelled: boolean;
};

// Serial IPC also orders a StrictMode release before the replacement owner reports.
let nativeQueue: Promise<unknown> = Promise.resolve();
function enqueue<T>(operation: () => Promise<T>): Promise<T> {
  const result = nativeQueue.then(operation);
  nativeQueue = result.catch(() => undefined);
  return result;
}

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null;
}

function authority(value: unknown): ControlAuthority | null {
  const source = record(value);
  if (source === null || ![
    "request_id", "authority_token", "owner_person_id", "workspace_id",
  ].every((key) => typeof source[key] === "string" && source[key].length > 0 && source[key].length <= 256)) return null;
  return {
    request_id: source.request_id as string,
    authority_token: source.authority_token as string,
    owner_person_id: source.owner_person_id as string,
    workspace_id: source.workspace_id as string,
  };
}

function controlRequest(value: unknown): ControlRequest | null {
  const source = record(value), identity = authority(value);
  if (source === null || identity === null || Object.keys(source).length !== 7 ||
    typeof source.enabled !== "boolean" ||
    !Number.isSafeInteger(source.expected_snapshot_revision) || (source.expected_snapshot_revision as number) < 1 ||
    !Number.isSafeInteger(source.deadline_unix_ms) || (source.deadline_unix_ms as number) < 1) return null;
  return { ...identity, enabled: source.enabled,
    expected_snapshot_revision: source.expected_snapshot_revision as number,
    deadline_unix_ms: source.deadline_unix_ms as number };
}

function errorCode(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  return message.match(/ai_avatar\.control\.[a-z_]+/u)?.[0] ?? "ai_avatar.control.commit_failed";
}

/** This observation path must never migrate, repair, or persist before authorization. */
export function readAiAvatarHostControlSettings(
  personId: string,
  storage: AiAvatarLive2dStorage,
): AiAvatarSettings {
  const saved = storage.getItem(aiAvatarSettingsStorageKey(personId));
  if (saved !== null) return normalizeAiAvatarSettings(JSON.parse(saved));
  return loadAiAvatarSettings(personId, {
    getItem: (key) => storage.getItem(key),
    setItem: () => undefined,
  });
}

export function projectAiAvatarHostControlSnapshot(
  settings: AiAvatarSettings,
  activation: AiAvatarRuntimeActivationSnapshot | null,
): AiAvatarHostControlSnapshot {
  const selection = resolveAiAvatarRuntimeSelection(settings);
  const ready = activation?.phase === "active" &&
    activation.effectiveMode === selection.effectiveMode &&
    activation.controlRevision === aiAvatarRuntimeControlRevision(settings);
  const effectiveMode = ready ? selection.effectiveMode : "off";
  return {
    enabled: settings.enabled,
    selected_mode: settings.selectedMode === "desktopPet" ? "desktop_pet" : settings.selectedMode,
    effective_mode: effectiveMode,
    runtime_phase: activation?.phase ?? "inactive",
    control_profile: effectiveMode === "off" ? "off" : resolveAiAvatarControlProfile(settings),
  };
}

function defaultPorts(): AiAvatarHostControlPorts {
  return {
    storage: {
      getItem: (key) => globalThis.localStorage.getItem(key),
      setItem: (key, value) => globalThis.localStorage.setItem(key, value),
      removeItem: (key) => globalThis.localStorage.removeItem(key),
    },
    invoke,
    listen: (event, listener) => listen<unknown>(event, ({ payload }) => {
      void listener(payload);
    }),
    readActivation: readAiAvatarRuntimeActivation,
    subscribeActivation: subscribeAiAvatarRuntimeActivation,
    subscribeSettings(listener) {
      const changed = (event: Event) => {
        const personId = record((event as CustomEvent<unknown>).detail)?.personId;
        if (typeof personId === "string") listener(personId);
      };
      globalThis.addEventListener(AI_AVATAR_SETTINGS_EVENT, changed);
      return () => globalThis.removeEventListener(AI_AVATAR_SETTINGS_EVENT, changed);
    },
    now: Date.now,
    scheduleTimeout(callback, delayMs) {
      const timer = globalThis.setTimeout(callback, delayMs);
      return () => globalThis.clearTimeout(timer);
    },
  };
}

export function createAiAvatarHostControl(
  scope: AiAvatarHostControlScope,
  ports: AiAvatarHostControlPorts = defaultPorts(),
): Readonly<{ ready: Promise<void>; dispose: () => void }> {
  let active = true, epoch = 0, reportQueued = false;
  let pending: Pending | null = null;
  const stops: (() => void)[] = [];
  const current = () => active && scope.isCurrent();
  const identity = { owner_person_id: scope.personId, workspace_id: scope.workspaceId };
  const scoped = (request: ControlAuthority) => request.owner_person_id === scope.personId && request.workspace_id === scope.workspaceId;
  const capture = (): Observation => {
    const settings = readAiAvatarHostControlSettings(scope.personId, ports.storage);
    const activation = ports.readActivation(scope.personId);
    return { settings, activation, snapshot: projectAiAvatarHostControlSnapshot(settings, activation), epoch };
  };
  const reportNow = async () => {
    if (!current()) throw new Error("ai_avatar.control.scope_mismatch");
    const observed = capture();
    const result = await ports.invoke<{ snapshot_revision: number }>("ai_avatar_control_snapshot_report", {
      request: { ...identity, snapshot: observed.snapshot },
    });
    if (!Number.isSafeInteger(result?.snapshot_revision) || result.snapshot_revision < 1)
      throw new Error("ai_avatar.control.snapshot_unavailable");
    return { observed, revision: result.snapshot_revision };
  };
  const changed = (personId: string) => {
    if (!current() || personId !== scope.personId) return;
    epoch += 1;
    if (reportQueued) return;
    reportQueued = true;
    void enqueue(async () => {
      reportQueued = false;
      if (current()) await reportNow();
    }).catch(() => undefined);
  };
  const validPending = (operation: Pending) => current() && pending === operation &&
    !operation.cancelled && ports.now() < operation.deadline;
  const assertPending = (operation: Pending) => {
    if (!validPending(operation)) throw new Error("ai_avatar.control.request_expired");
  };
  const assertUnchanged = (observed: Observation) => {
    const latest = capture();
    if (latest.epoch !== observed.epoch ||
      JSON.stringify(latest.settings) !== JSON.stringify(observed.settings) ||
      latest.activation?.sequence !== observed.activation?.sequence ||
      JSON.stringify(latest.snapshot) !== JSON.stringify(observed.snapshot))
      throw new Error("ai_avatar.control.snapshot_changed");
    return latest;
  };
  const cancelPending = () => {
    if (pending === null) return;
    pending.cancelled = true;
    pending.cancelTimer();
    pending = null;
  };
  const dispose = () => {
    if (!active) return;
    active = false;
    cancelPending();
    for (const stop of stops.splice(0)) {
      try { stop(); } catch {
        // One failed native unlisten must not retain the remaining subscriptions.
      }
    }
    void enqueue(async () => {
      await ports.invoke("ai_avatar_control_release", { request: identity });
    }).catch(() => undefined);
  };
  const handleRequest = async (payload: unknown) => {
    const request = controlRequest(payload);
    if (request === null || !scoped(request) || !current() || pending !== null || request.deadline_unix_ms <= ports.now()) return;
    const operation: Pending = { request, deadline: Math.min(request.deadline_unix_ms, ports.now() + 15_000), cancelled: false, cancelTimer: () => undefined };
    pending = operation;
    operation.cancelTimer = ports.scheduleTimeout(() => {
      if (pending === operation) cancelPending();
    }, operation.deadline - ports.now());
    let committed = false;
    try {
      const baseline = await enqueue(reportNow);
      assertPending(operation);
      if (baseline.revision !== request.expected_snapshot_revision)
        throw new Error("ai_avatar.control.snapshot_changed");
      if (request.enabled && baseline.observed.snapshot.runtime_phase === "cleanup_failed")
        throw new Error("ai_avatar.control.cleanup_required");
      assertUnchanged(baseline.observed);
      const authorization = await enqueue(async () => {
        assertPending(operation);
        return ports.invoke<{ authorized: boolean; deadline_unix_ms: number }>("ai_avatar_control_authorize", {
          request: { ...authority(request), expected_snapshot_revision: request.expected_snapshot_revision },
        });
      });
      assertPending(operation);
      if (authorization?.authorized !== true || authorization.deadline_unix_ms !== request.deadline_unix_ms)
        throw new Error("ai_avatar.control.authority_invalid");
      const latest = assertUnchanged(baseline.observed);
      const draft = { ...latest.settings, enabled: request.enabled };
      const readonlyStorage = { getItem: (key: string) => ports.storage.getItem(key), setItem: () => undefined, removeItem: () => undefined };
      const live2dDraft = loadLive2dSettings(scope.personId, readonlyStorage);
      // No await between the final scope/deadline check and the synchronous commit.
      assertPending(operation);
      commitAiAvatarAndLive2dSettings(scope.personId, draft, live2dDraft, ports.storage, "avatar");
      committed = true;
      await enqueue(async () => {
        assertPending(operation);
        const snapshot = capture().snapshot;
        if (snapshot.enabled !== request.enabled) throw new Error("ai_avatar.control.snapshot_changed");
        const receipt = await ports.invoke<{ acknowledged: boolean }>("ai_avatar_control_ack", {
          request: { ...authority(request), ok: true, snapshot, error_code: null },
        });
        if (receipt?.acknowledged !== true) throw new Error("ai_avatar.control.ack_invalid");
      });
    } catch (error) {
      if (!committed && validPending(operation)) {
        await enqueue(async () => {
          if (!validPending(operation)) return;
          await ports.invoke("ai_avatar_control_ack", {
            request: { ...authority(request), ok: false, snapshot: null, error_code: errorCode(error) },
          });
        }).catch(() => undefined);
      }
    } finally {
      if (pending === operation) cancelPending();
    }
  };
  const handleCancel = (payload: unknown) => {
    const cancel = authority(payload);
    if (cancel === null || record(payload) === null || Object.keys(payload as object).length !== 4 || !scoped(cancel) || pending === null) return;
    if (cancel.request_id === pending.request.request_id && cancel.authority_token === pending.request.authority_token) cancelPending();
  };
  const register = async (event: string, listener: (payload: unknown) => void | Promise<void>) => {
    const stop = await ports.listen(event, listener);
    if (current()) stops.push(stop);
    else stop();
  };
  stops.push(ports.subscribeSettings(changed), ports.subscribeActivation(changed));
  const ready = Promise.all([
    register(AI_AVATAR_CONTROL_REQUEST_EVENT, handleRequest),
    register(AI_AVATAR_CONTROL_CANCEL_EVENT, handleCancel),
  ]).catch((error: unknown) => {
    dispose();
    throw error;
  }).then(async () => {
    if (current()) await enqueue(reportNow);
  });
  return { ready, dispose };
}
