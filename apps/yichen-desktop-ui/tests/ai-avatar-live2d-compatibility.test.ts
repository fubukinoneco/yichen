import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AiAvatarSettingsPanel } from "../src/modules/ai-avatar/ai-avatar-panel.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  aiAvatarSettingsStorageKey,
  defaultAiAvatarSettings,
} from "../src/modules/ai-avatar/index.js";
import {
  commitAiAvatarAndLive2dSettings,
  deriveLive2dSettingsFromAiAvatar,
  LIVE2D_SETTINGS_DRAFT_EVENT,
  LIVE2D_SETTINGS_EVENT,
  mergeLive2dSettingsIntoAiAvatar,
  publishLive2dBubbleLayoutDraftAndRestore,
  publishLive2dSettingsDraft,
  shouldDisableAiAvatarOnLive2dClose,
} from "../src/modules/live2d/ai-avatar-compatibility.js";
import type { Live2dSettings } from "../src/modules/live2d/contracts.js";
import {
  defaultLive2dSettings,
  live2dSettingsStorageKey,
} from "../src/modules/live2d/settings.js";

const PERSON_ID = "c".repeat(64);
const managedLive2dSettings = { ...defaultLive2dSettings, modelId: "managed.fixture" };

class FailingStorage implements Storage {
  readonly values = new Map<string, string>();
  writes = 0;
  failOnWrite: number | null = null;
  readonly failOnWrites = new Set<number>();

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
    this.writes += 1;
    if (
      this.writes === this.failOnWrite ||
      this.failOnWrites.has(this.writes)
    ) {
      throw new Error("storage.write_failed");
    }
    this.values.set(key, value);
  }
}

test("AI avatar panel owns canonical settings and exposes no legacy quick-save path", () => {
  const storage = new FailingStorage();
  const canonical = {
    ...defaultAiAvatarSettings,
    bubbles: {
      ...defaultAiAvatarSettings.bubbles,
      fontSize: 24,
    },
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        quality: "high" as const,
        scale: 3,
      },
    },
  };
  storage.values.set(
    aiAvatarSettingsStorageKey(PERSON_ID),
    JSON.stringify(canonical),
  );
  storage.values.set(
    live2dSettingsStorageKey(PERSON_ID),
    JSON.stringify({
      ...defaultLive2dSettings,
      bubbleFontSize: 10,
      quality: "low",
      scale: 0.5,
    }),
  );
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    const markup = renderToStaticMarkup(
      createElement(AiAvatarSettingsPanel, { personId: PERSON_ID }),
    );
    assert.match(
      markup,
      /<option value="high" selected="">精细 · 45 FPS<\/option>/u,
    );
    assert.match(
      markup,
      /<input type="range" min="0.5" max="4" step="0.5" value="3"\/>/u,
    );
    assert.match(markup, /data-settings-dirty="false"/u);
    const savebar = markup.match(/<footer class="settings-savebar">(.+?)<\/footer>/su)?.[1];
    assert.ok(savebar);
    assert.match(savebar, /role="status"[^>]*>无未保存的修改</u);
    assert.match(savebar, /<button\b[^>]*\bdisabled=""[^>]*>(?:(?!<\/button>).)*保存设置<\/button>/su);
    assert.equal(storage.writes, 0);
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", previous);
    }
  }

  const live2dSourceRoot = resolve("apps/yichen-desktop-ui/src/modules/live2d");
  assert.equal(
    existsSync(resolve(live2dSourceRoot, "live2d-quick-settings.tsx")),
    false,
  );
  for (const fileName of ["live2d-overlay.tsx", "live2d-bubble-surface.tsx"]) {
    assert.doesNotMatch(
      readFileSync(resolve(live2dSourceRoot, fileName), "utf8"),
      /live2d-quick-settings|Live2d(?:Bubble|Model)QuickSettings/u,
    );
  }
  const panelSource = readFileSync(
    resolve("apps/yichen-desktop-ui/src/modules/ai-avatar/ai-avatar-panel.tsx"),
    "utf8",
  );
  const enableControl = panelSource
    .split("<span>启用 AI 形象</span>", 2)[1]
    ?.split("<span>形象模式</span>", 1)[0];
  assert.ok(enableControl);
  assert.match(enableControl, /onChange=\{\(event\) => \{/u);
  assert.match(enableControl, /commitDraft\(/u);
});

test("each avatar mode owns its renderer setting without a global backend control", () => {
  const storage = new FailingStorage();
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  const renderMode = (selectedMode: "live2d" | "vrm3d" | "desktopPet") => {
    storage.values.set(
      aiAvatarSettingsStorageKey(PERSON_ID),
      JSON.stringify({ ...defaultAiAvatarSettings, selectedMode }),
    );
    return renderToStaticMarkup(
      createElement(AiAvatarSettingsPanel, { personId: PERSON_ID }),
    );
  };
  try {
    const live2d = renderMode("live2d");
    assert.match(
      live2d,
      /<output aria-label="Live2D 渲染方案">WebGL 2 \/ GPU（固定）<\/output>/u,
    );
    assert.doesNotMatch(live2d, /aria-label="3D 模型渲染方案"/u);

    const vrm3d = renderMode("vrm3d");
    assert.match(vrm3d, /<select aria-label="3D 模型渲染方案"/u);
    assert.match(vrm3d, /<option value="cpu" selected="">CPU<\/option>/u);
    assert.match(vrm3d, /<option value="gpu">GPU<\/option>/u);
    assert.doesNotMatch(vrm3d, /Live2D 渲染方案|桌宠渲染方案/u);

    const desktopPet = renderMode("desktopPet");
    assert.match(
      desktopPet,
      /<output aria-label="桌宠渲染方案">Canvas2D（固定，无独立 GPU 方案）<\/output>/u,
    );
    assert.doesNotMatch(desktopPet, /aria-label="3D 模型渲染方案"/u);
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", previous);
    }
  }
});

test("enabling each avatar mode commits canonical settings and publishes one runtime event", () => {
  const storage = new FailingStorage();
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
    for (const selectedMode of ["live2d", "vrm3d", "desktopPet"] as const) {
      events.length = 0;
      const committed = commitAiAvatarAndLive2dSettings(
        PERSON_ID,
        {
          ...defaultAiAvatarSettings,
          enabled: true,
          selectedMode,
        },
        managedLive2dSettings,
        storage,
      );
      const persisted = storage.getItem(aiAvatarSettingsStorageKey(PERSON_ID));
      assert.ok(persisted);
      assert.deepEqual(JSON.parse(persisted), committed.payload.settings);
      assert.equal(committed.payload.settings.enabled, true);
      assert.equal(committed.payload.settings.selectedMode, selectedMode);
      const avatarEvents = events.filter(
        (event) => event.type === AI_AVATAR_SETTINGS_EVENT,
      );
      assert.equal(avatarEvents.length, 1);
      assert.deepEqual(
        (avatarEvents[0] as CustomEvent).detail,
        committed.payload,
      );
    }
  } finally {
    if (previousDispatch === undefined) {
      Reflect.deleteProperty(globalThis, "dispatchEvent");
    } else {
      Object.defineProperty(globalThis, "dispatchEvent", previousDispatch);
    }
  }
});

test("canonical AI settings are the Live2D runtime enablement owner", () => {
  const gpuLive2d = {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "live2d" as const,
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        modelId: "managed.fixture",
        useGpu: true,
      },
    },
  };
  assert.equal(
    deriveLive2dSettingsFromAiAvatar(gpuLive2d, defaultLive2dSettings).enabled,
    true,
  );
  assert.equal(
    deriveLive2dSettingsFromAiAvatar(
      {
        ...gpuLive2d,
        modeSettings: {
          ...gpuLive2d.modeSettings,
          live2d: { ...gpuLive2d.modeSettings.live2d, useGpu: false },
        },
      },
      defaultLive2dSettings,
    ).enabled,
    true,
  );
  assert.equal(
    deriveLive2dSettingsFromAiAvatar(
      { ...gpuLive2d, selectedMode: "vrm3d" as const },
      defaultLive2dSettings,
    ).enabled,
    false,
  );

  const storage = new FailingStorage();
  assert.throws(
    () =>
      commitAiAvatarAndLive2dSettings(
        PERSON_ID,
        {
          ...gpuLive2d,
          modeSettings: {
            ...gpuLive2d.modeSettings,
            live2d: { ...gpuLive2d.modeSettings.live2d, useGpu: false },
          },
        },
        defaultLive2dSettings,
        storage,
      ),
    /ai_avatar\.runtime_not_ready:mode_cpu_unsupported/u,
  );
  assert.equal(storage.length, 0);
});

test("a legacy enabled selection never starts or writes a model without a managed package", () => {
  const storage = new FailingStorage();
  const avatar = { ...defaultAiAvatarSettings, enabled: true };
  const key = aiAvatarSettingsStorageKey(PERSON_ID);
  const saved = JSON.stringify(avatar);
  storage.values.set(key, saved);
  const projection = deriveLive2dSettingsFromAiAvatar(avatar, defaultLive2dSettings);
  assert.equal(projection.modelId, "hiyori");
  assert.equal(projection.enabled, false);
  assert.throws(
    () => commitAiAvatarAndLive2dSettings(PERSON_ID, avatar, defaultLive2dSettings, storage),
    /model_selection_required/u,
  );
  assert.equal(storage.writes, 0);
  assert.equal(storage.values.get(key), saved);
});

test("legacy Live2D edits update only their isolated mode and shared settings", () => {
  const source = {
    ...defaultAiAvatarSettings,
    enabled: true,
    alwaysOnTop: false,
    selectedMode: "vrm3d" as const,
  };
  const merged = mergeLive2dSettingsIntoAiAvatar(source, {
    ...defaultLive2dSettings,
    modelId: "hiyori",
    scale: 1.5,
    bubbleFontSize: 18,
  });
  assert.equal(merged.selectedMode, "vrm3d");
  assert.equal(merged.enabled, true);
  assert.equal(merged.alwaysOnTop, false);
  assert.equal(merged.modeSettings.live2d.scale, 1.5);
  assert.deepEqual(merged.modeSettings.vrm3d, source.modeSettings.vrm3d);
  assert.deepEqual(
    merged.modeSettings.desktopPet,
    source.modeSettings.desktopPet,
  );
  assert.equal(merged.bubbles.fontSize, 18);
});

test("avatar-authoritative switches preserve canonical preferences and quantize only the legacy projection", () => {
  const storage = new FailingStorage();
  const canonical = {
    ...structuredClone(defaultAiAvatarSettings), enabled: true, alwaysOnTop: false,
    selectedMode: "vrm3d" as const,
    bubbles: { ...defaultAiAvatarSettings.bubbles, fontSize: 22 },
    modeSettings: { ...defaultAiAvatarSettings.modeSettings,
      live2d: { ...defaultAiAvatarSettings.modeSettings.live2d, scale: 1.75 },
      vrm3d: { ...defaultAiAvatarSettings.modeSettings.vrm3d, scale: 1.25 },
      desktopPet: { ...defaultAiAvatarSettings.modeSettings.desktopPet, scale: 1.5, roamDesktop: false } },
  };
  const legacy = { ...defaultLive2dSettings, scale: 0.5, bubbleFontSize: 10 };
  const events: Event[] = [], previousDispatch = Object.getOwnPropertyDescriptor(globalThis, "dispatchEvent");
  Object.defineProperty(globalThis, "dispatchEvent", { configurable: true,
    value: (event: Event) => { events.push(event); return true; } });
  try {
    const committed = commitAiAvatarAndLive2dSettings(PERSON_ID, canonical, legacy, storage, "avatar");
    assert.deepEqual(committed.payload.settings, canonical);
    assert.equal(committed.live2dSettings.scale, 2);
    assert.equal(committed.live2dSettings.bubbleFontSize, 22);
    assert.equal(committed.live2dSettings.enabled, false);
    assert.deepEqual(JSON.parse(storage.getItem(aiAvatarSettingsStorageKey(PERSON_ID)) ?? "{}"), canonical);
    assert.deepEqual(events.map((event) => event.type), [AI_AVATAR_SETTINGS_EVENT, LIVE2D_SETTINGS_EVENT]);
    assert.deepEqual((events[0] as CustomEvent).detail, committed.payload);
    assert.deepEqual((events[1] as CustomEvent).detail, { personId: PERSON_ID, settings: committed.live2dSettings });
    const before = [...storage.values];
    storage.failOnWrite = storage.writes + 2;
    events.length = 0;
    assert.throws(() => commitAiAvatarAndLive2dSettings(PERSON_ID, { ...canonical, enabled: false }, legacy, storage, "avatar"), /storage\.write_failed/u);
    assert.deepEqual([...storage.values], before);
    assert.deepEqual(events, []);
  } finally {
    if (previousDispatch === undefined) Reflect.deleteProperty(globalThis, "dispatchEvent");
    else Object.defineProperty(globalThis, "dispatchEvent", previousDispatch);
  }
});

test("combined AI and Live2D persistence rolls both keys back on failure", () => {
  const storage = new FailingStorage();
  const avatarKey = aiAvatarSettingsStorageKey(PERSON_ID);
  const live2dKey = live2dSettingsStorageKey(PERSON_ID);
  storage.values.set(avatarKey, "previous-avatar");
  storage.values.set(live2dKey, "previous-live2d");
  storage.failOnWrite = 2;

  assert.throws(
    () =>
      commitAiAvatarAndLive2dSettings(
        PERSON_ID,
        {
          ...defaultAiAvatarSettings,
          enabled: true,
          modeSettings: {
            ...defaultAiAvatarSettings.modeSettings,
            live2d: {
              ...defaultAiAvatarSettings.modeSettings.live2d,
              useGpu: true,
            },
          },
        },
        { ...managedLive2dSettings, enabled: true },
        storage,
      ),
    /storage\.write_failed/,
  );
  assert.equal(storage.getItem(avatarKey), "previous-avatar");
  assert.equal(storage.getItem(live2dKey), "previous-live2d");
});

test("combined persistence reports a rollback failure explicitly", () => {
  const storage = new FailingStorage();
  const avatarKey = aiAvatarSettingsStorageKey(PERSON_ID);
  const live2dKey = live2dSettingsStorageKey(PERSON_ID);
  storage.values.set(avatarKey, "previous-avatar");
  storage.values.set(live2dKey, "previous-live2d");
  storage.failOnWrites.add(2);
  storage.failOnWrites.add(3);

  assert.throws(
    () =>
      commitAiAvatarAndLive2dSettings(
        PERSON_ID,
        {
          ...defaultAiAvatarSettings,
          enabled: true,
          modeSettings: {
            ...defaultAiAvatarSettings.modeSettings,
            live2d: {
              ...defaultAiAvatarSettings.modeSettings.live2d,
              useGpu: true,
            },
          },
        },
        { ...managedLive2dSettings, enabled: true },
        storage,
      ),
    /ai_avatar\.compatibility_rollback_failed/,
  );
});

test("native bubble and settings updates publish draft state without persistence", () => {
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
    const change = publishLive2dSettingsDraft(PERSON_ID, {
      bubbleFontSize: 19,
    });
    assert.equal(change.settings.bubbleFontSize, 19);
    assert.deepEqual(change.changedKeys, ["bubbleFontSize"]);
    assert.equal(events.length, 1);
    assert.equal(events[0]?.type, LIVE2D_SETTINGS_DRAFT_EVENT);
    assert.deepEqual((events[0] as CustomEvent).detail, change);
  } finally {
    if (previousDispatch === undefined) {
      Reflect.deleteProperty(globalThis, "dispatchEvent");
    } else {
      Object.defineProperty(globalThis, "dispatchEvent", previousDispatch);
    }
  }
});

test("bubble layout preview restores committed geometry before save", async () => {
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
  const committedReply = { x: 10, y: 20, width: 420, height: 220 };
  const committedStatus = { x: 30, y: 40, width: 300, height: 76 };
  const draftReply = { x: 500, y: 600, width: 520, height: 260 };
  const draftStatus = { x: 700, y: 800, width: 360, height: 96 };
  const restored: Live2dSettings[] = [];
  try {
    const result = await publishLive2dBubbleLayoutDraftAndRestore(
      PERSON_ID,
      { reply: draftReply, status: draftStatus },
      {
        ...defaultAiAvatarSettings,
        enabled: true,
        modeSettings: {
          ...defaultAiAvatarSettings.modeSettings,
          live2d: {
            ...defaultAiAvatarSettings.modeSettings.live2d,
            useGpu: true,
          },
        },
        bubbles: {
          ...defaultAiAvatarSettings.bubbles,
          replyGeometry: committedReply,
          statusGeometry: committedStatus,
        },
      },
      {
        ...defaultLive2dSettings,
        enabled: true,
        replyBubbleGeometry: committedReply,
        statusBubbleGeometry: committedStatus,
      },
      async (settings) => {
        restored.push(settings);
      },
    );
    assert.deepEqual(result.replyBubbleGeometry, committedReply);
    assert.deepEqual(result.statusBubbleGeometry, committedStatus);
    assert.deepEqual(restored[0]?.replyBubbleGeometry, committedReply);
    assert.deepEqual(restored[0]?.statusBubbleGeometry, committedStatus);
    const change = (events[0] as CustomEvent).detail;
    assert.deepEqual(change.settings.replyBubbleGeometry, draftReply);
    assert.deepEqual(change.settings.statusBubbleGeometry, draftStatus);
  } finally {
    if (previousDispatch === undefined) {
      Reflect.deleteProperty(globalThis, "dispatchEvent");
    } else {
      Object.defineProperty(globalThis, "dispatchEvent", previousDispatch);
    }
  }
});

test("a stale Live2D close cannot disable another avatar mode", () => {
  assert.equal(
    shouldDisableAiAvatarOnLive2dClose({
      ...defaultAiAvatarSettings,
      enabled: true,
      selectedMode: "live2d",
    }),
    true,
  );
  assert.equal(
    shouldDisableAiAvatarOnLive2dClose({
      ...defaultAiAvatarSettings,
      enabled: true,
      selectedMode: "vrm3d",
    }),
    false,
  );
  assert.equal(
    shouldDisableAiAvatarOnLive2dClose({
      ...defaultAiAvatarSettings,
      enabled: true,
      selectedMode: "desktopPet",
    }),
    false,
  );
});
