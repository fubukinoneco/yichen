import assert from "node:assert/strict";
import test from "node:test";

import {
  AI_AVATAR_MODE_CAPABILITIES,
  AI_AVATAR_SETTINGS_EVENT,
  AI_AVATAR_SETTINGS_STORAGE_PREFIX,
  aiAvatarSettingsStorageKey,
  createAiAvatarCommitPayload,
  createAiAvatarSettingsDraft,
  defaultAiAvatarSettings,
  hasAiAvatarSettingsChanges,
  legacyLive2dSettingsStorageKey,
  loadAiAvatarSettings,
  normalizeAiAvatarSettings,
  resolveAiAvatarBackend,
  resolveAiAvatarRuntimeAvailability,
  resolveAiAvatarRuntimeSelection,
  resolveAiAvatarSelectedUseGpu,
  saveAiAvatarSettings,
} from "../src/modules/ai-avatar/index.js";

const PERSON_A = "a".repeat(64);
const PERSON_B = "b".repeat(64);

class MemoryStorage implements Storage {
  readonly values = new Map<string, string>();

  get length() {
    return this.values.size;
  }

  clear() {
    this.values.clear();
  }

  getItem(key: string) {
    return this.values.get(key) ?? null;
  }

  key(index: number) {
    return [...this.values.keys()][index] ?? null;
  }

  removeItem(key: string) {
    this.values.delete(key);
  }

  setItem(key: string, value: string) {
    this.values.set(key, value);
  }
}

test("AI avatar defaults to disabled WebGL GPU Live2D with isolated mode settings", () => {
  assert.equal(
    AI_AVATAR_SETTINGS_STORAGE_PREFIX,
    "yichen.ai-avatar.settings.v1",
  );
  assert.equal(defaultAiAvatarSettings.enabled, false);
  assert.equal(defaultAiAvatarSettings.selectedMode, "live2d");
  assert.equal(defaultAiAvatarSettings.modeSettings.live2d.useGpu, true);
  assert.equal(defaultAiAvatarSettings.modeSettings.vrm3d.useGpu, false);
  assert.equal(defaultAiAvatarSettings.modeSettings.desktopPet.useGpu, false);
  assert.equal(defaultAiAvatarSettings.alwaysOnTop, true);
  assert.equal(defaultAiAvatarSettings.modeSettings.live2d.modelId, "hiyori");
  assert.equal(
    defaultAiAvatarSettings.modeSettings.vrm3d.modelId,
    "vrm1-constraint-twist-sample",
  );
  assert.equal(
    defaultAiAvatarSettings.modeSettings.desktopPet.modelId,
    "xiaochen",
  );
  assert.deepEqual(resolveAiAvatarRuntimeSelection(defaultAiAvatarSettings), {
    effectiveMode: "off",
    backend: null,
  });
});

test("backend capabilities preserve explicit requests and current availability", () => {
  assert.deepEqual(
    Object.fromEntries(
      Object.entries(AI_AVATAR_MODE_CAPABILITIES).map(([mode, capability]) => [
        mode,
        [capability.supportsCpu, capability.supportsGpu],
      ]),
    ),
    {
      live2d: [false, true],
      vrm3d: [true, true],
      desktopPet: [true, false],
    },
  );
  assert.throws(
    () => resolveAiAvatarBackend("live2d", false),
    /ai_avatar\.runtime_not_ready:mode_cpu_unsupported/u,
  );
  assert.deepEqual(resolveAiAvatarBackend("vrm3d", true), {
    requestedBackend: "gpu",
    effectiveBackend: "gpu",
    supportsHardwareGpu: true,
    fallbackReason: null,
  });
  assert.throws(
    () => resolveAiAvatarBackend("desktopPet", true),
    /ai_avatar\.runtime_not_ready:mode_gpu_unsupported/u,
  );
  assert.deepEqual(resolveAiAvatarRuntimeAvailability("live2d", true), {
    ready: true,
    reason: null,
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability("live2d", false), {
    ready: false,
    reason: "mode_cpu_unsupported",
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability("desktopPet", true), {
    ready: false,
    reason: "mode_gpu_unsupported",
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability("desktopPet", false), {
    ready: true,
    reason: null,
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability("vrm3d", true), {
    ready: true,
    reason: null,
  });

  const liveGpu = normalizeAiAvatarSettings({
    enabled: true,
    selectedMode: "live2d",
    modeSettings: {
      live2d: { useGpu: true, modelId: "managed.fixture" },
      vrm3d: { useGpu: false },
    },
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability(liveGpu), {
    ready: true,
    reason: null,
  });
  assert.deepEqual(resolveAiAvatarRuntimeSelection(liveGpu), {
    effectiveMode: "live2d",
    backend: {
      requestedBackend: "gpu",
      effectiveBackend: "gpu",
      supportsHardwareGpu: true,
      fallbackReason: null,
    },
  });
  const selectedVrm = normalizeAiAvatarSettings({
    ...liveGpu,
    selectedMode: "vrm3d",
  });
  assert.deepEqual(resolveAiAvatarRuntimeAvailability(selectedVrm), {
    ready: true,
    reason: null,
  });
  assert.equal(resolveAiAvatarSelectedUseGpu(selectedVrm), false);
});

test("normalization rejects hostile identifiers and repairs corrupt nested settings", () => {
  const normalized = normalizeAiAvatarSettings({
    schemaVersion: 999,
    enabled: "yes",
    selectedMode: "../../vrm",
    useGpu: 1,
    alwaysOnTop: null,
    bubbles: {
      replyGeometry: {
        x: 500_000,
        y: -500_000,
        width: 1,
        height: Number.POSITIVE_INFINITY,
      },
      statusGeometry: { x: -50, y: 40, width: 8000, height: 2 },
      fontSize: 999,
      fontStyle: "<script>",
      opacity: -2,
      borderColor: "url(file:///secret)",
      backgroundColor: "#ABCDEF",
      durationMs: -1,
      __proto__: { opacity: 1 },
    },
    modeSettings: {
      live2d: {
        modelId: "../../private",
        useGpu: "yes",
        quality: "ultra",
        scale: 99,
        idleMotion: "true",
        fixedMouthAnimation: false,
      },
      vrm3d: {
        modelId: "valid_vrm-01",
        useGpu: true,
        scale: -50,
        pointerTracking: true,
        springBones: true,
      },
      desktopPet: {
        modelId: "<script>",
        useGpu: true,
        scale: 99,
        climbWindows: false,
      },
    },
    ignored: { executable: "payload.js" },
  });

  assert.equal(normalized.schemaVersion, 1);
  assert.equal(normalized.enabled, false);
  assert.equal(normalized.selectedMode, "live2d");
  assert.equal("useGpu" in normalized, false);
  assert.deepEqual(normalized.bubbles.replyGeometry, null);
  assert.deepEqual(normalized.bubbles.statusGeometry, {
    x: -50,
    y: 40,
    width: 2400,
    height: 64,
  });
  assert.equal(normalized.bubbles.fontSize, 32);
  assert.equal(normalized.bubbles.opacity, 0.2);
  assert.equal(normalized.bubbles.borderColor, "#78c8ed");
  assert.equal(normalized.bubbles.backgroundColor, "#abcdef");
  assert.equal(normalized.modeSettings.live2d.modelId, "hiyori");
  assert.equal(normalized.modeSettings.live2d.useGpu, true);
  assert.equal(normalized.modeSettings.live2d.scale, 4);
  assert.equal(normalized.modeSettings.live2d.idleMotion, true);
  assert.equal(normalized.modeSettings.live2d.fixedMouthAnimation, false);
  assert.equal(normalized.modeSettings.vrm3d.modelId, "valid_vrm-01");
  assert.equal(normalized.modeSettings.vrm3d.useGpu, true);
  assert.equal(normalized.modeSettings.vrm3d.scale, 0.25);
  assert.equal(normalized.modeSettings.vrm3d.pointerTracking, false);
  assert.equal(normalized.modeSettings.vrm3d.springBones, false);
  assert.equal(normalized.modeSettings.desktopPet.modelId, "xiaochen");
  assert.equal(normalized.modeSettings.desktopPet.useGpu, false);
  assert.equal(normalized.modeSettings.desktopPet.scale, 2.25);
  assert.equal(normalized.modeSettings.desktopPet.climbWindows, false);
  assert.equal("ignored" in normalized, false);

  const hostile = new Proxy(
    {},
    {
      get() {
        throw new Error("hostile getter");
      },
    },
  );
  assert.deepEqual(normalizeAiAvatarSettings(hostile), defaultAiAvatarSettings);
});

test("draft comparison is pure and keeps all three mode settings independent", () => {
  const committed = normalizeAiAvatarSettings({
    enabled: true,
    selectedMode: "live2d",
    modeSettings: {
      live2d: { modelId: "hiyori", scale: 1 },
      vrm3d: { modelId: "vrm-user-a", useGpu: true, scale: 0.75 },
      desktopPet: { modelId: "pet-user-a", useGpu: true, scale: 1.5 },
    },
  });
  const draft = createAiAvatarSettingsDraft({
    ...committed,
    selectedMode: "vrm3d",
    modeSettings: {
      ...committed.modeSettings,
      vrm3d: {
        ...committed.modeSettings.vrm3d,
        modelId: "vrm-user-b",
      },
    },
  });

  assert.equal(hasAiAvatarSettingsChanges(draft, committed), true);
  assert.notEqual(draft.modeSettings.live2d, committed.modeSettings.live2d);
  assert.deepEqual(draft.modeSettings.live2d, committed.modeSettings.live2d);
  assert.deepEqual(
    draft.modeSettings.desktopPet,
    committed.modeSettings.desktopPet,
  );
  assert.equal(draft.modeSettings.live2d.useGpu, true);
  assert.equal(draft.modeSettings.vrm3d.useGpu, true);
  assert.equal(draft.modeSettings.desktopPet.useGpu, false);
  assert.equal(committed.modeSettings.vrm3d.modelId, "vrm-user-a");
  assert.equal(draft.modeSettings.vrm3d.modelId, "vrm-user-b");
  assert.equal(hasAiAvatarSettingsChanges(committed, committed), false);
});

test("draft creation disables raw unsupported selected backends", () => {
  const live2d = createAiAvatarSettingsDraft({
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "live2d",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        useGpu: false,
      },
    },
  });
  assert.equal(live2d.enabled, false);
  assert.equal(live2d.modeSettings.live2d.useGpu, true);

  const desktopPet = createAiAvatarSettingsDraft({
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "desktopPet",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      desktopPet: {
        ...defaultAiAvatarSettings.modeSettings.desktopPet,
        useGpu: true,
      },
    },
  });
  assert.equal(desktopPet.enabled, false);
  assert.equal(desktopPet.modeSettings.desktopPet.useGpu, false);
});

test("legacy top-level GPU preference migrates only to its selected mode", () => {
  const migratedVrm = normalizeAiAvatarSettings({
    enabled: false,
    selectedMode: "vrm3d",
    useGpu: true,
    modeSettings: {
      live2d: { modelId: "hiyori" },
      vrm3d: { modelId: "vrm-user-a" },
      desktopPet: { modelId: "xiaochen" },
    },
  });
  assert.equal("useGpu" in migratedVrm, false);
  assert.equal(migratedVrm.modeSettings.live2d.useGpu, true);
  assert.equal(migratedVrm.modeSettings.vrm3d.useGpu, true);
  assert.equal(migratedVrm.modeSettings.desktopPet.useGpu, false);

  const migratedPet = normalizeAiAvatarSettings({
    selectedMode: "desktopPet",
    useGpu: true,
    modeSettings: {
      live2d: { useGpu: true },
      vrm3d: { useGpu: true },
      desktopPet: {},
    },
  });
  assert.equal(migratedPet.modeSettings.live2d.useGpu, true);
  assert.equal(migratedPet.modeSettings.vrm3d.useGpu, true);
  assert.equal(migratedPet.modeSettings.desktopPet.useGpu, false);
});

test("mode round trips retain each independent GPU preference", () => {
  const committed = normalizeAiAvatarSettings({
    enabled: false,
    selectedMode: "live2d",
    modeSettings: {
      live2d: { useGpu: true },
      vrm3d: { useGpu: false },
      desktopPet: { useGpu: true },
    },
  });
  assert.equal(resolveAiAvatarSelectedUseGpu(committed), true);

  const vrmDraft = createAiAvatarSettingsDraft({
    ...committed,
    selectedMode: "vrm3d",
  });
  assert.equal(resolveAiAvatarSelectedUseGpu(vrmDraft), false);
  assert.equal(vrmDraft.modeSettings.live2d.useGpu, true);
  assert.equal(vrmDraft.modeSettings.vrm3d.useGpu, false);

  const returned = createAiAvatarSettingsDraft({
    ...vrmDraft,
    selectedMode: "live2d",
  });
  assert.equal(resolveAiAvatarSelectedUseGpu(returned), true);
  assert.equal(returned.modeSettings.live2d.useGpu, true);
  assert.equal(returned.modeSettings.vrm3d.useGpu, false);
  assert.equal(returned.modeSettings.desktopPet.useGpu, false);
});

test("settings are scoped by validated person id", () => {
  const storage = new MemoryStorage();
  const a = {
    ...defaultAiAvatarSettings,
    enabled: false,
    selectedMode: "vrm3d" as const,
  };
  const b = {
    ...defaultAiAvatarSettings,
    enabled: false,
    selectedMode: "desktopPet" as const,
  };

  saveAiAvatarSettings(PERSON_A, a, storage);
  saveAiAvatarSettings(PERSON_B, b, storage);
  assert.equal(loadAiAvatarSettings(PERSON_A, storage).selectedMode, "vrm3d");
  assert.equal(
    loadAiAvatarSettings(PERSON_B, storage).selectedMode,
    "desktopPet",
  );
  assert.equal(
    aiAvatarSettingsStorageKey(PERSON_A),
    `yichen.ai-avatar.settings.v1:${PERSON_A}`,
  );
  assert.throws(
    () => aiAvatarSettingsStorageKey("../shared"),
    /ai_avatar\.person_id_invalid/u,
  );
});

test("stored Live2D CPU placeholders migrate to the fixed WebGL renderer", () => {
  const storage = new MemoryStorage();
  const invalidCpuSettings = {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "live2d",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        useGpu: false,
      },
    },
  };
  storage.setItem(
    aiAvatarSettingsStorageKey(PERSON_A),
    JSON.stringify(invalidCpuSettings),
  );

  const loaded = loadAiAvatarSettings(PERSON_A, storage);
  assert.equal(loaded.enabled, false);
  assert.equal(loaded.modeSettings.live2d.useGpu, true);
  assert.deepEqual(
    JSON.parse(storage.getItem(aiAvatarSettingsStorageKey(PERSON_A)) ?? "null"),
    loaded,
  );
  const saved = saveAiAvatarSettings(PERSON_A, loaded, storage);
  assert.equal(saved.settings.enabled, false);
  assert.equal(saved.settings.modeSettings.live2d.useGpu, true);
  assert.throws(
    () => saveAiAvatarSettings(PERSON_A, invalidCpuSettings, storage),
    /ai_avatar\.runtime_not_ready:mode_cpu_unsupported/u,
  );
});

test("stored or submitted desktop-pet GPU placeholders fail closed", () => {
  const storage = new MemoryStorage();
  const invalidGpuSettings = {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "desktopPet",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      desktopPet: {
        ...defaultAiAvatarSettings.modeSettings.desktopPet,
        useGpu: true,
      },
    },
  };
  storage.setItem(
    aiAvatarSettingsStorageKey(PERSON_A),
    JSON.stringify(invalidGpuSettings),
  );

  const loaded = loadAiAvatarSettings(PERSON_A, storage);
  assert.equal(loaded.enabled, false);
  assert.equal(loaded.modeSettings.desktopPet.useGpu, false);
  assert.deepEqual(
    JSON.parse(storage.getItem(aiAvatarSettingsStorageKey(PERSON_A)) ?? "null"),
    loaded,
  );
  assert.throws(
    () => saveAiAvatarSettings(PERSON_A, invalidGpuSettings, storage),
    /ai_avatar\.runtime_not_ready:mode_gpu_unsupported/u,
  );
});

test("person-scoped Live2D v10 migrates once into the isolated Live2D mode", () => {
  const storage = new MemoryStorage();
  storage.setItem(
    legacyLive2dSettingsStorageKey(PERSON_A),
    JSON.stringify({
      enabled: true,
      modelId: "hiyori",
      alwaysOnTop: false,
      quality: "high",
      scale: 2,
      idleMotion: false,
      pointerTracking: true,
      replyMotion: false,
      textLipSync: true,
      replyBubbleGeometry: { x: -1920, y: 100, width: 520, height: 260 },
      bubbleOpacity: 0.75,
    }),
  );
  let dispatches = 0;
  const previousDispatch = Object.getOwnPropertyDescriptor(
    globalThis,
    "dispatchEvent",
  );
  Object.defineProperty(globalThis, "dispatchEvent", {
    configurable: true,
    value: () => {
      dispatches += 1;
      return true;
    },
  });
  try {
    const migrated = loadAiAvatarSettings(PERSON_A, storage);
    assert.equal(migrated.enabled, true);
    assert.equal(migrated.selectedMode, "live2d");
    assert.equal("useGpu" in migrated, false);
    assert.equal(migrated.modeSettings.live2d.useGpu, true);
    assert.equal(migrated.modeSettings.vrm3d.useGpu, false);
    assert.equal(migrated.modeSettings.desktopPet.useGpu, false);
    assert.equal(migrated.alwaysOnTop, false);
    assert.equal(migrated.modeSettings.live2d.quality, "high");
    assert.equal(migrated.modeSettings.live2d.scale, 2);
    assert.equal(migrated.modeSettings.live2d.idleMotion, false);
    assert.equal(migrated.modeSettings.live2d.pointerTracking, true);
    assert.equal(
      migrated.modeSettings.vrm3d.modelId,
      "vrm1-constraint-twist-sample",
    );
    assert.equal(migrated.modeSettings.desktopPet.modelId, "xiaochen");
    assert.deepEqual(migrated.bubbles.replyGeometry, {
      x: -1920,
      y: 100,
      width: 520,
      height: 260,
    });
    assert.equal(migrated.bubbles.opacity, 0.75);
    assert.deepEqual(
      JSON.parse(
        storage.getItem(aiAvatarSettingsStorageKey(PERSON_A)) ?? "null",
      ),
      migrated,
    );
    assert.notEqual(
      storage.getItem(legacyLive2dSettingsStorageKey(PERSON_A)),
      null,
    );
    assert.equal(dispatches, 0);
  } finally {
    restoreGlobal("dispatchEvent", previousDispatch);
  }
});

test("only save persists and emits the committed effective runtime payload", () => {
  const storage = new MemoryStorage();
  const events: Event[] = [];
  const previousDispatch = Object.getOwnPropertyDescriptor(
    globalThis,
    "dispatchEvent",
  );
  Object.defineProperty(globalThis, "dispatchEvent", {
    configurable: true,
    value: (event: Event) => {
      events.push(event);
      return true;
    },
  });
  try {
    const draft = createAiAvatarSettingsDraft({
      ...defaultAiAvatarSettings,
      enabled: true,
      selectedMode: "desktopPet",
      modeSettings: {
        live2d: {
          ...defaultAiAvatarSettings.modeSettings.live2d,
          useGpu: true,
        },
        vrm3d: {
          ...defaultAiAvatarSettings.modeSettings.vrm3d,
          useGpu: true,
        },
        desktopPet: {
          ...defaultAiAvatarSettings.modeSettings.desktopPet,
          useGpu: false,
        },
      },
    });
    assert.equal(draft.enabled, true);
    assert.equal(draft.modeSettings.live2d.useGpu, true);
    assert.equal(draft.modeSettings.vrm3d.useGpu, true);
    assert.equal(draft.modeSettings.desktopPet.useGpu, false);
    assert.equal(resolveAiAvatarSelectedUseGpu(draft), false);
    const purePayload = createAiAvatarCommitPayload(PERSON_A, draft);
    assert.equal(storage.length, 0);
    assert.equal(events.length, 0);
    assert.deepEqual(purePayload.runtime, {
      effectiveMode: "desktop_pet",
      backend: {
        requestedBackend: "cpu",
        effectiveBackend: "cpu",
        supportsHardwareGpu: false,
        fallbackReason: null,
      },
    });

    const active = saveAiAvatarSettings(PERSON_A, draft, storage);
    assert.equal(active.settings.enabled, true);
    assert.equal(active.settings.modeSettings.live2d.useGpu, true);
    assert.equal(active.settings.modeSettings.vrm3d.useGpu, true);
    assert.equal(active.settings.modeSettings.desktopPet.useGpu, false);
    assert.equal(storage.length, 1);
    assert.equal(events.length, 1);

    const saved = saveAiAvatarSettings(
      PERSON_A,
      { ...draft, enabled: false },
      storage,
    );
    assert.equal(storage.length, 1);
    assert.equal(events.length, 2);
    assert.equal(events[1]?.type, AI_AVATAR_SETTINGS_EVENT);
    assert.deepEqual((events[1] as CustomEvent).detail, saved);
  } finally {
    restoreGlobal("dispatchEvent", previousDispatch);
  }
});

test("corrupt current or legacy bytes normalize safely without cross-person fallback", () => {
  const storage = new MemoryStorage();
  storage.setItem(aiAvatarSettingsStorageKey(PERSON_A), "{broken");
  storage.setItem(
    legacyLive2dSettingsStorageKey(PERSON_A),
    JSON.stringify({ enabled: true }),
  );
  storage.setItem(legacyLive2dSettingsStorageKey(PERSON_B), "[]");

  assert.deepEqual(
    loadAiAvatarSettings(PERSON_A, storage),
    defaultAiAvatarSettings,
  );
  assert.deepEqual(
    loadAiAvatarSettings(PERSON_B, storage),
    defaultAiAvatarSettings,
  );
});

function restoreGlobal(
  key: "dispatchEvent",
  descriptor: PropertyDescriptor | undefined,
) {
  if (descriptor === undefined) {
    Reflect.deleteProperty(globalThis, key);
  } else {
    Object.defineProperty(globalThis, key, descriptor);
  }
}
