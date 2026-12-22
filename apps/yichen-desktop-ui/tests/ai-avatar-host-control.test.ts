import assert from "node:assert/strict";
import test from "node:test";
import type { AiAvatarSettings } from "../src/modules/ai-avatar/contracts.js";
import {
  AI_AVATAR_CONTROL_CANCEL_EVENT,
  AI_AVATAR_CONTROL_REQUEST_EVENT,
  type AiAvatarHostControlPorts,
  type AiAvatarHostControlSnapshot,
  createAiAvatarHostControl,
  projectAiAvatarHostControlSnapshot,
  readAiAvatarHostControlSettings,
} from "../src/modules/ai-avatar/host-control.js";
import type { AiAvatarLive2dStorage } from "../src/modules/ai-avatar/live2d-compatibility.js";
import { managedAvatarModelId } from "../src/modules/ai-avatar/model-library.js";
import {
  aiAvatarRuntimeControlRevision,
  type AiAvatarRuntimeActivationSnapshot,
} from "../src/modules/ai-avatar/runtime-activation.js";
import {
  aiAvatarSettingsStorageKey,
  defaultAiAvatarSettings,
} from "../src/modules/ai-avatar/settings.js";
import {
  defaultLive2dSettings,
  live2dSettingsStorageKey,
} from "../src/modules/live2d/settings.js";

const PERSON_ID = "8".repeat(64), WORKSPACE_ID = "personal:fixture";
const AVATAR_KEY = aiAvatarSettingsStorageKey(PERSON_ID);
type Listener = (payload: unknown) => void | Promise<void>;
type NativeCall = { command: string; request: Record<string, unknown> };

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function settings(mode: AiAvatarSettings["selectedMode"] = "desktopPet"): AiAvatarSettings {
  return { ...structuredClone(defaultAiAvatarSettings), selectedMode: mode,
    alwaysOnTop: false, bubbles: { ...defaultAiAvatarSettings.bubbles, fontSize: 22 },
    modeSettings: { ...defaultAiAvatarSettings.modeSettings,
      live2d: { ...defaultAiAvatarSettings.modeSettings.live2d, modelId: managedAvatarModelId("fixture-live2d"), scale: 1.75 },
      vrm3d: { ...defaultAiAvatarSettings.modeSettings.vrm3d, scale: 1.25 },
      desktopPet: { ...defaultAiAvatarSettings.modeSettings.desktopPet, scale: 1.5, roamDesktop: false } } };
}

async function fixture(initial: AiAvatarSettings = settings(), trace?: string[]) {
  const values = new Map<string, string>([
    [AVATAR_KEY, JSON.stringify(initial)],
    [live2dSettingsStorageKey(PERSON_ID), JSON.stringify(defaultLive2dSettings)],
  ]);
  const calls: NativeCall[] = [], listeners = new Map<string, Listener>();
  const settingsListeners = new Set<(personId: string) => void>();
  const activationListeners = new Set<(personId: string) => void>();
  const timers = new Set<{ due: number; callback: () => void }>();
  let writes = 0, current = true, now = 100_000, sequence = 0;
  let activation: AiAvatarRuntimeActivationSnapshot | null = null;
  let snapshot: AiAvatarHostControlSnapshot | null = null, revision = 0;
  let activeRequest: Record<string, unknown> = {};
  let authorizationError: string | null = null, failWrite = false, failAck = false;
  let authorizationGate: Promise<void> | null = null;
  let authorizationStarted: (() => void) | null = null;
  const wakeSettings = () => { for (const callback of settingsListeners) callback(PERSON_ID); };
  const wakeActivation = () => { for (const callback of activationListeners) callback(PERSON_ID); };
  const storage: AiAvatarLive2dStorage = {
    getItem: (key) => values.get(key) ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem(key, value) {
      writes += 1;
      if (failWrite && key === AVATAR_KEY) { failWrite = false; throw new Error("fixture_write_failed"); }
      values.set(key, value);
      if (key === AVATAR_KEY) {
        activation = { personId: PERSON_ID, sequence: ++sequence, phase: "transitioning", effectiveMode: "off", controlRevision: null };
        wakeActivation();
        wakeSettings();
      }
    },
  };
  const subscribe = (callbacks: Set<(personId: string) => void>, listener: (personId: string) => void) => {
    callbacks.add(listener);
    return () => { callbacks.delete(listener); };
  };
  const ports: AiAvatarHostControlPorts = {
    storage,
    async invoke<T>(command: string, args: { request: object }): Promise<T> {
      const request = structuredClone(args.request) as Record<string, unknown>;
      calls.push({ command, request });
      trace?.push(command);
      assert.equal(request.owner_person_id, PERSON_ID);
      assert.equal(request.workspace_id, WORKSPACE_ID);
      if (command === "ai_avatar_control_snapshot_report") {
        const next = request.snapshot as AiAvatarHostControlSnapshot;
        if (JSON.stringify(snapshot) !== JSON.stringify(next)) { snapshot = next; revision += 1; }
        return { snapshot_revision: revision } as T;
      }
      if (command === "ai_avatar_control_authorize") {
        authorizationStarted?.();
        if (authorizationGate) await authorizationGate;
        if (authorizationError) throw new Error(authorizationError);
        return { authorized: true, deadline_unix_ms: activeRequest.deadline_unix_ms } as T;
      }
      if (command === "ai_avatar_control_ack") {
        if (failAck) throw new Error("fixture_ack_transport_unknown");
        return { acknowledged: true } as T;
      }
      assert.equal(command, "ai_avatar_control_release");
      return { released: true } as T;
    },
    async listen(event, listener) {
      listeners.set(event, listener);
      return () => { if (listeners.get(event) === listener) listeners.delete(event); };
    },
    readActivation: () => activation,
    subscribeActivation: (listener) => subscribe(activationListeners, listener),
    subscribeSettings: (listener) => subscribe(settingsListeners, listener),
    now: () => now,
    scheduleTimeout(callback, delayMs) {
      const timer = { due: now + delayMs, callback };
      timers.add(timer);
      return () => { timers.delete(timer); };
    },
  };
  const host = createAiAvatarHostControl({ personId: PERSON_ID, workspaceId: WORKSPACE_ID, isCurrent: () => current }, ports);
  await host.ready;
  const request = (enabled = true, expected = revision) => ({
    request_id: `avatar_${"1".repeat(64)}`, authority_token: "2".repeat(64),
    owner_person_id: PERSON_ID, workspace_id: WORKSPACE_ID, enabled,
    expected_snapshot_revision: expected, deadline_unix_ms: now + 15_000,
  });
  return {
    host, ports, values, calls, listeners, timers, settingsListeners, activationListeners,
    request, storage, wakeSettings, wakeActivation,
    get writes() { return writes; },
    get snapshot() { return snapshot; },
    get revision() { return revision; },
    set current(value: boolean) { current = value; },
    set activation(value: AiAvatarRuntimeActivationSnapshot | null) { activation = value; },
    set authorizationError(value: string | null) { authorizationError = value; },
    set failWrite(value: boolean) { failWrite = value; },
    set failAck(value: boolean) { failAck = value; },
    pauseAuthorization() {
      const started = deferred<void>(), resume = deferred<void>();
      authorizationStarted = () => started.resolve();
      authorizationGate = resume.promise;
      return { started: started.promise, resume: () => resume.resolve() };
    },
    advance(ms: number) {
      now += ms;
      for (const timer of [...timers]) if (timer.due <= now) timer.callback();
    },
    async send(payload: unknown) {
      activeRequest = payload as Record<string, unknown>;
      await listeners.get(AI_AVATAR_CONTROL_REQUEST_EVENT)?.(payload);
    },
    async cancel(payload: unknown) { await listeners.get(AI_AVATAR_CONTROL_CANCEL_EVENT)?.(payload); },
  };
}

function commands(f: Awaited<ReturnType<typeof fixture>>, command: string) {
  return f.calls.filter((call) => call.command === command);
}

test("host observation preserves configured on while an unready runtime stays off", async () => {
  const saved = { ...settings(), enabled: true };
  const projected = projectAiAvatarHostControlSnapshot(saved, null);
  assert.deepEqual(projected, { enabled: true, selected_mode: "desktop_pet", effective_mode: "off", runtime_phase: "inactive", control_profile: "off" });
  const active: AiAvatarRuntimeActivationSnapshot = { personId: PERSON_ID, sequence: 1,
    phase: "active", effectiveMode: "desktop_pet", controlRevision: aiAvatarRuntimeControlRevision(saved) };
  assert.equal(projectAiAvatarHostControlSnapshot(saved, active).effective_mode, "desktop_pet");
  assert.equal(projectAiAvatarHostControlSnapshot(saved, active).control_profile, "desktop_pet.codex_v2");
  assert.equal(projectAiAvatarHostControlSnapshot({ ...saved, enabled: false }, active).effective_mode, "off");
  const f = await fixture(saved);
  assert.equal(f.writes, 0);
  assert.equal(f.snapshot?.enabled, true);
  assert.equal(f.snapshot?.effective_mode, "off");
  f.host.dispose();
});

test("read-only legacy observation cannot migrate or repair persistent settings", () => {
  const values = new Map([[`yichen.live2d.settings.v10:${PERSON_ID}`, JSON.stringify({ enabled: true })]]);
  let writes = 0;
  const storage = { getItem: (key: string) => values.get(key) ?? null,
    setItem: () => { writes += 1; }, removeItem: () => { writes += 1; } };
  assert.equal(readAiAvatarHostControlSettings(PERSON_ID, storage).enabled, true);
  assert.equal(writes, 0);
  values.set(AVATAR_KEY, JSON.stringify({ ...settings("live2d"), enabled: true,
    modeSettings: { ...settings().modeSettings, live2d: { ...settings().modeSettings.live2d, useGpu: false } } }));
  assert.equal(readAiAvatarHostControlSettings(PERSON_ID, storage).enabled, true);
  assert.equal(writes, 0);
});

test("enable and disable commit only enabled and ACK configuration, not renderer readiness", async () => {
  for (const mode of ["live2d", "vrm3d", "desktopPet"] as const) {
    const saved = settings(mode), f = await fixture(saved);
    try {
      assert.equal(f.calls.length, 1);
      await f.send(f.request());
      const enabled = readAiAvatarHostControlSettings(PERSON_ID, f.storage);
      assert.deepEqual(enabled, { ...saved, enabled: true });
      assert.equal(JSON.parse(f.values.get(live2dSettingsStorageKey(PERSON_ID)) ?? "{}").scale, 2);
      assert.equal(f.writes, 2);
      const authorize = commands(f, "ai_avatar_control_authorize")[0];
      assert.deepEqual(Object.keys(authorize?.request ?? {}).sort(), ["authority_token", "expected_snapshot_revision", "owner_person_id", "request_id", "workspace_id"]);
      const ack = commands(f, "ai_avatar_control_ack")[0]?.request;
      assert.equal(ack?.ok, true);
      assert.equal((ack?.snapshot as AiAvatarHostControlSnapshot).enabled, true);
      assert.equal((ack?.snapshot as AiAvatarHostControlSnapshot).runtime_phase, "transitioning");
      assert.equal((ack?.snapshot as AiAvatarHostControlSnapshot).effective_mode, "off");
      await f.send(f.request(false));
      assert.deepEqual(readAiAvatarHostControlSettings(PERSON_ID, f.storage), saved);
      assert.equal(f.writes, 4);
      assert.equal(commands(f, "ai_avatar_control_ack").length, 2);
    } finally { f.host.dispose(); }
  }
});

test("authorized host enable cannot commit Live2D without a selected managed model", async () => {
  const saved = settings("live2d");
  const initial = { ...saved, modeSettings: { ...saved.modeSettings,
    live2d: { ...saved.modeSettings.live2d, modelId: defaultAiAvatarSettings.modeSettings.live2d.modelId } } };
  const f = await fixture(initial);
  try {
    await f.send(f.request());
    assert.equal(commands(f, "ai_avatar_control_authorize").length, 1);
    const acknowledgements = commands(f, "ai_avatar_control_ack");
    assert.equal(acknowledgements.length, 1);
    assert.equal(acknowledgements[0]!.request.ok, false);
    assert.equal(acknowledgements[0]!.request.snapshot, null);
    assert.equal(f.writes, 0);
    assert.deepEqual(readAiAvatarHostControlSettings(PERSON_ID, f.storage), initial);
  } finally { f.host.dispose(); }
});

test("current core authorization failure never writes either localStorage contract", async () => {
  const f = await fixture();
  try {
    const before = [...f.values];
    f.authorizationError = "ai_avatar.control.core_forbidden";
    await f.send(f.request());
    assert.equal(f.writes, 0);
    assert.deepEqual([...f.values], before);
    assert.deepEqual(commands(f, "ai_avatar_control_ack")[0]?.request, {
      request_id: f.request().request_id, authority_token: f.request().authority_token,
      owner_person_id: PERSON_ID, workspace_id: WORKSPACE_ID, ok: false, snapshot: null,
      error_code: "ai_avatar.control.core_forbidden",
    });
  } finally { f.host.dispose(); }
});

test("stale revision, malformed payload, other owner, and cleanup-failed enable cannot commit", async () => {
  const f = await fixture();
  try {
    await f.send({ ...f.request(), extra: true });
    await f.send({ ...f.request(), enabled: "true" });
    await f.send({ ...f.request(), owner_person_id: "9".repeat(64) });
    await f.send({ ...f.request(), workspace_id: "circle:fixture" });
    await f.send({ ...f.request(), deadline_unix_ms: 1 });
    assert.equal(f.calls.length, 1);
    await f.send(f.request(true, f.revision + 1));
    assert.equal(commands(f, "ai_avatar_control_authorize").length, 0);
    assert.equal(commands(f, "ai_avatar_control_ack")[0]?.request.error_code, "ai_avatar.control.snapshot_changed");
    f.activation = { personId: PERSON_ID, sequence: 1, phase: "cleanup_failed", effectiveMode: "off", controlRevision: null };
    await f.send(f.request());
    assert.equal(commands(f, "ai_avatar_control_authorize").length, 0);
    await f.send(f.request());
    assert.equal(commands(f, "ai_avatar_control_ack").at(-1)?.request.error_code, "ai_avatar.control.cleanup_required");
    assert.equal(f.writes, 0);
    await f.send(f.request(false));
    assert.equal(commands(f, "ai_avatar_control_authorize").length, 1);
    assert.equal(f.writes, 2);
  } finally { f.host.dispose(); }
});

test("cancel, deadline, scope change, and local changes invalidate an awaited authorization", async () => {
  for (const boundary of ["cancel", "timeout", "scope", "settings", "activation", "dispose"] as const) {
    const f = await fixture(), blocked = f.pauseAuthorization(), request = f.request();
    const running = f.send(request);
    await blocked.started;
    assert.equal(f.writes, 0);
    if (boundary === "cancel") {
      const { enabled: _enabled, expected_snapshot_revision: _revision, deadline_unix_ms: _deadline, ...identity } = request;
      await f.cancel(identity);
    } else if (boundary === "timeout") f.advance(15_000);
    else if (boundary === "scope") f.current = false;
    else if (boundary === "dispose") f.host.dispose();
    else if (boundary === "settings") {
      f.values.set(AVATAR_KEY, JSON.stringify({ ...settings(), bubbles: { ...settings().bubbles, fontSize: 30 } }));
      f.wakeSettings();
    } else {
      f.activation = { personId: PERSON_ID, sequence: 1, phase: "cleanup_failed", effectiveMode: "off", controlRevision: null };
      f.wakeActivation();
    }
    blocked.resume();
    await running;
    assert.equal(f.writes, 0, boundary);
    assert.equal(commands(f, "ai_avatar_control_ack").some((call) => call.request.ok === true), false, boundary);
    assert.equal(f.timers.size, 0, boundary);
    f.host.dispose();
  }
});

test("one pending request ignores duplicate requests and incorrectly scoped cancellations", async () => {
  const f = await fixture(), blocked = f.pauseAuthorization(), request = f.request();
  try {
    const running = f.send(request);
    await blocked.started;
    await f.send(request);
    const { enabled: _enabled, expected_snapshot_revision: _revision, deadline_unix_ms: _deadline, ...identity } = request;
    await f.cancel({ ...identity, authority_token: "3".repeat(64) });
    await f.cancel({ ...identity, owner_person_id: "9".repeat(64) });
    blocked.resume();
    await running;
    assert.equal(commands(f, "ai_avatar_control_authorize").length, 1);
    assert.equal(commands(f, "ai_avatar_control_ack").length, 1);
    assert.equal(f.writes, 2);
  } finally { blocked.resume(); f.host.dispose(); }
});

test("commit failure rolls back both stores and an unknown ACK is never contradicted by a retry", async () => {
  const failed = await fixture();
  try {
    const before = [...failed.values];
    failed.failWrite = true;
    await failed.send(failed.request());
    assert.deepEqual([...failed.values], before);
    assert.equal(commands(failed, "ai_avatar_control_ack").length, 1);
    assert.equal(commands(failed, "ai_avatar_control_ack")[0]?.request.ok, false);
  } finally { failed.host.dispose(); }
  const unknown = await fixture();
  try {
    unknown.failAck = true;
    await unknown.send(unknown.request());
    assert.equal(unknown.writes, 2);
    assert.equal(readAiAvatarHostControlSettings(PERSON_ID, unknown.storage).enabled, true);
    assert.equal(commands(unknown, "ai_avatar_control_ack").length, 1);
    assert.equal(commands(unknown, "ai_avatar_control_ack")[0]?.request.ok, true);
  } finally { unknown.host.dispose(); }
});

test("event reports reflect the latest activation and disposal removes every subscription", async () => {
  const f = await fixture({ ...settings(), enabled: true });
  f.activation = { personId: PERSON_ID, sequence: 1, phase: "active", effectiveMode: "desktop_pet",
    controlRevision: aiAvatarRuntimeControlRevision({ ...settings(), enabled: true }) };
  f.wakeActivation();
  await f.send(f.request(false));
  assert.equal(commands(f, "ai_avatar_control_snapshot_report").some((call) =>
    (call.request.snapshot as AiAvatarHostControlSnapshot).effective_mode === "desktop_pet"), true);
  f.host.dispose();
  assert.equal(f.listeners.size, 0);
  assert.equal(f.settingsListeners.size, 0);
  assert.equal(f.activationListeners.size, 0);
  assert.equal(f.timers.size, 0);
});

test("replacement owner reports only after the disposed owner's pending IPC and release", async () => {
  const trace: string[] = [], previous = await fixture(settings(), trace);
  const blocked = previous.pauseAuthorization();
  const running = previous.send(previous.request());
  await blocked.started;
  previous.host.dispose();
  const replacementReady = fixture(settings(), trace);
  blocked.resume();
  await running;
  const replacement = await replacementReady;
  try {
    const released = trace.indexOf("ai_avatar_control_release");
    assert.ok(released > trace.indexOf("ai_avatar_control_authorize"));
    assert.ok(trace.lastIndexOf("ai_avatar_control_snapshot_report") > released);
    assert.equal(previous.writes, 0);
    assert.equal(replacement.writes, 0);
  } finally { replacement.host.dispose(); }
});
