import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  executeHiyoriFixedAction,
  HIYORI_FIXED_ACTIONS,
  resolveHiyoriMotion,
} from "../src/modules/live2d/action-catalog.js";
import { resolveLive2dActivityStatus } from "../src/modules/live2d/activity-status.js";
import { resizeLive2dBubbleGeometry } from "../src/modules/live2d/bubble-geometry.js";
import {
  live2dWindowNeedsFullInputRegion,
  resolveLive2dWindowInputRegion,
} from "../src/modules/live2d/input-region.js";
import {
  effectiveLive2dViewportScale,
  LIVE2D_MAX_SCALE,
  LIVE2D_RENDER_PIXEL_BUDGET,
  LIVE2D_SCALE_STEP,
  live2dModelFitMultiplier,
  live2dRenderProfile,
} from "../src/modules/live2d/layout.js";
import { Live2dSettingsPanel } from "../src/modules/live2d/live2d-panel.js";
import {
  adaptCubism5CoreModelForPixi,
  LIVE2D_EXPLICIT_MOTION_PRIORITY,
  playLive2dCueMotion,
  resolveLive2dFixedMouthTarget,
} from "../src/modules/live2d/live2d-runtime.js";
import {
  DEFAULT_LIVE2D_MODEL_ID,
  findLive2dModel,
  HIYORI_MOTION_GROUP_COUNTS,
  HIYORI_MOTION_GROUPS,
  LIVE2D_CORE_MAX_MOC_VERSION,
  LIVE2D_MODEL_CATALOG,
  normalizeLive2dModelId,
  resolveLive2dRuntimeModel,
} from "../src/modules/live2d/model-catalog.js";
import {
  acceptLive2dControlMessage,
  clearLive2dProjectedReply,
  emptyLive2dControlCursor,
  emptyLive2dProjection,
  projectLive2dControl,
} from "../src/modules/live2d/projection-state.js";
import {
  isLive2dReplyContinuation,
  isLive2dReplyFromCurrentRun,
  LIVE2D_REPLY_FLUSH_MS,
} from "../src/modules/live2d/reply-coalescing.js";
import {
  defaultLive2dActivityBindings,
  defaultLive2dSettings,
  live2dSettingsStorageKey,
  loadLive2dSettings,
  normalizeLive2dActivityBindings,
  normalizeLive2dBubbleGeometry,
  normalizeLive2dSettings,
} from "../src/modules/live2d/settings.js";

const LIVE2D_PERSON_A = "a".repeat(64);
const LIVE2D_PERSON_B = "b".repeat(64);

test("Live2D settings reject corrupt persisted values and remain low-power", () => {
  assert.deepEqual(
    normalizeLive2dSettings({
      quality: "ultra",
      scale: 99,
      bubbleDurationMs: -1,
      lipSyncStrength: Number.NaN,
      expression: "missing",
    }),
    {
      ...defaultLive2dSettings,
      scale: 4,
      bubbleDurationMs: 120_000,
    },
  );
  assert.equal(defaultLive2dSettings.enabled, false);
  assert.equal(defaultLive2dSettings.modelId, "hiyori");
  assert.equal(
    normalizeLive2dSettings({ modelId: "hiyori" }).modelId,
    "hiyori",
  );
  assert.equal(
    normalizeLive2dSettings({ modelId: "unknown" }).modelId,
    "hiyori",
  );
  assert.equal(defaultLive2dSettings.quality, "low");
  assert.equal(defaultLive2dSettings.replyBubbleGeometry, null);
  assert.equal(defaultLive2dSettings.statusBubbleGeometry, null);
  assert.equal(defaultLive2dSettings.bubbleOpacity, 0.92);
  assert.equal(LIVE2D_MAX_SCALE, 4);
  assert.equal(LIVE2D_SCALE_STEP, 0.5);
  assert.equal(normalizeLive2dSettings({ scale: 1.26 }).scale, 1.5);
  assert.equal(
    normalizeLive2dSettings({ bubbleOpacity: -1 }).bubbleOpacity,
    0.2,
  );
  assert.equal(
    normalizeLive2dSettings({ bubbleFontStyle: "missing" }).bubbleFontStyle,
    "system",
  );
});

test("Live2D catalog exposes only Hiyori and all official motion groups", () => {
  assert.equal(DEFAULT_LIVE2D_MODEL_ID, "hiyori");
  assert.deepEqual(
    LIVE2D_MODEL_CATALOG.filter((model) => model.selectable).map(
      (model) => model.id,
    ),
    ["hiyori"],
  );
  const hiyori = findLive2dModel("hiyori");
  assert.equal(hiyori?.selectable, true);
  assert.equal(hiyori?.mocVersion, 3);
  assert.equal(hiyori?.modelPath, "live2d/vendor/hiyori/Hiyori.model3.json");
  assert.deepEqual(hiyori?.motionGroups, HIYORI_MOTION_GROUPS);
  assert.equal(
    Object.values(HIYORI_MOTION_GROUP_COUNTS).reduce(
      (total, count) => total + count,
      0,
    ),
    10,
  );
  assert.ok((hiyori?.mocVersion ?? 0) <= LIVE2D_CORE_MAX_MOC_VERSION);
  assert.equal(hiyori?.unavailableReason, null);
  assert.equal(normalizeLive2dModelId("unknown"), "hiyori");
  assert.equal(resolveLive2dRuntimeModel("unknown").id, "hiyori");
});

test("Live2D adapts Cubism 5.3 render orders for the bundled Pixi framework", () => {
  const renderOrders = Int32Array.from([1, 0]);
  const model = {
    drawables: {},
    renderOrders,
    offscreens: { count: 0 },
    release() {
      assert.fail("compatible model must not be released");
    },
  };
  assert.equal(
    adaptCubism5CoreModelForPixi(model).drawables.renderOrders,
    renderOrders,
  );

  let released = false;
  assert.throws(
    () =>
      adaptCubism5CoreModelForPixi({
        drawables: {},
        renderOrders,
        offscreens: { count: 1 },
        release() {
          released = true;
        },
      }),
    /live2d\.cubism_offscreen_rendering_unsupported/u,
  );
  assert.equal(released, true);
});

test("Live2D settings render Hiyori as the sole bundled model", () => {
  const markup = renderToStaticMarkup(
    createElement(Live2dSettingsPanel, { personId: LIVE2D_PERSON_A }),
  );
  assert.match(
    markup,
    /<option value="hiyori" selected="">桃濑日和<\/option>/u,
  );
  assert.equal((markup.match(/<option value="hiyori"/gu) ?? []).length, 1);
  assert.doesNotMatch(markup, /<option value="hiyori"[^>]*disabled/u);
});

test("global legacy Live2D settings are marked once without identity import", () => {
  const legacyKey = "yichen.live2d.settings.v7";
  const markerKey = "yichen.live2d.settings.legacy-global-observed.v1";
  const legacyBytes = JSON.stringify({
    ...defaultLive2dSettings,
    enabled: true,
    quality: "high",
    scale: 2,
  });
  const values = new Map<string, string>([[legacyKey, legacyBytes]]);
  let markerWrites = 0;
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (key === markerKey) markerWrites += 1;
      values.set(key, value);
    },
    removeItem: (key: string) => values.delete(key),
    clear: () => values.clear(),
    key: (index: number) => [...values.keys()][index] ?? null,
    get length() {
      return values.size;
    },
  } satisfies Storage;
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    assert.deepEqual(
      loadLive2dSettings(LIVE2D_PERSON_A, storage),
      defaultLive2dSettings,
    );
    assert.deepEqual(
      loadLive2dSettings(LIVE2D_PERSON_B, storage),
      defaultLive2dSettings,
    );
    assert.equal(storage.getItem(legacyKey), legacyBytes);
    assert.equal(
      storage.getItem(live2dSettingsStorageKey(LIVE2D_PERSON_A)),
      null,
    );
    assert.equal(
      storage.getItem(live2dSettingsStorageKey(LIVE2D_PERSON_B)),
      null,
    );
    assert.equal(markerWrites, 1);
    assert.deepEqual(JSON.parse(storage.getItem(markerKey) ?? "{}"), {
      schemaVersion: 1,
      disposition: "not_imported",
      sourceKey: legacyKey,
    });
  } finally {
    if (previous === undefined)
      delete (globalThis as { localStorage?: Storage }).localStorage;
    else Object.defineProperty(globalThis, "localStorage", previous);
  }
});

test("Live2D legacy marker failure retries without claiming migration", () => {
  const legacyKey = "yichen.live2d.settings.v8";
  const markerKey = "yichen.live2d.settings.legacy-global-observed.v1";
  const legacyBytes = '{"enabled":true,"quality":"high"}';
  const values = new Map<string, string>([[legacyKey, legacyBytes]]);
  let markerAttempts = 0;
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (key === markerKey) {
        markerAttempts += 1;
        throw new Error("storage unavailable");
      }
      values.set(key, value);
    },
    removeItem: (key: string) => values.delete(key),
  };

  assert.deepEqual(
    loadLive2dSettings(LIVE2D_PERSON_A, storage),
    defaultLive2dSettings,
  );
  assert.deepEqual(
    loadLive2dSettings(LIVE2D_PERSON_A, storage),
    defaultLive2dSettings,
  );
  assert.equal(markerAttempts, 2);
  assert.equal(storage.getItem(markerKey), null);
  assert.equal(storage.getItem(legacyKey), legacyBytes);
  assert.equal(
    storage.getItem(live2dSettingsStorageKey(LIVE2D_PERSON_A)),
    null,
  );
});

test("current person-scoped Live2D settings bypass legacy observation", () => {
  const markerKey = "yichen.live2d.settings.legacy-global-observed.v1";
  const current = {
    ...defaultLive2dSettings,
    enabled: true,
    quality: "high" as const,
  };
  const values = new Map<string, string>([
    ["yichen.live2d.settings.v8", '{"enabled":false}'],
    [live2dSettingsStorageKey(LIVE2D_PERSON_A), JSON.stringify(current)],
  ]);
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };

  assert.deepEqual(loadLive2dSettings(LIVE2D_PERSON_A, storage), current);
  assert.equal(storage.getItem(markerKey), null);
});

test("person-scoped Live2D v9 official Hiyori motions remain unchanged", () => {
  const legacy = {
    ...defaultLive2dSettings,
    enabled: true,
    activityBindings: {
      processing: {
        motionGroup: "Idle",
        motionIndex: 0,
        expression: "neutral",
      },
      thinking: {
        motionGroup: "Idle",
        motionIndex: 5,
        expression: "focused",
      },
      tool: {
        motionGroup: "Idle",
        motionIndex: 7,
        expression: "focused",
      },
      reply: {
        motionGroup: "TapBody",
        motionIndex: 0,
        expression: "auto",
      },
    },
  };
  const legacyKey = `yichen.live2d.settings.v9:${encodeURIComponent(
    LIVE2D_PERSON_A,
  )}`;
  const values = new Map<string, string>([[legacyKey, JSON.stringify(legacy)]]);
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };

  assert.deepEqual(loadLive2dSettings(LIVE2D_PERSON_A, storage), {
    ...defaultLive2dSettings,
    enabled: true,
    activityBindings: legacy.activityBindings,
  });
  assert.equal(
    storage.getItem(live2dSettingsStorageKey(LIVE2D_PERSON_A)),
    null,
  );
});

test("person-scoped Live2D v10 aliases migrate back to the official groups", () => {
  const legacy = {
    ...defaultLive2dSettings,
    activityBindings: {
      processing: {
        motionGroup: "Idle",
        motionIndex: 2,
        expression: "neutral",
      },
      thinking: {
        motionGroup: "Flick",
        motionIndex: 0,
        expression: "focused",
      },
      tool: {
        motionGroup: "Tap",
        motionIndex: 1,
        expression: "focused",
      },
      reply: {
        motionGroup: "FlickDown",
        motionIndex: 0,
        expression: "auto",
      },
    },
  };
  const legacyKey = `yichen.live2d.settings.v10:${encodeURIComponent(
    LIVE2D_PERSON_A,
  )}`;
  const values = new Map<string, string>([[legacyKey, JSON.stringify(legacy)]]);
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };

  assert.deepEqual(
    loadLive2dSettings(LIVE2D_PERSON_A, storage).activityBindings,
    {
      processing: {
        motionGroup: "Idle",
        motionIndex: 3,
        expression: "none",
      },
      thinking: {
        motionGroup: "Idle",
        motionIndex: 2,
        expression: "none",
      },
      tool: {
        motionGroup: "Idle",
        motionIndex: 6,
        expression: "none",
      },
      reply: {
        motionGroup: "TapBody",
        motionIndex: 0,
        expression: "none",
      },
    },
  );
});

test("Live2D detached bubble geometry supports the complete desktop", () => {
  assert.deepEqual(
    normalizeLive2dBubbleGeometry({
      x: -1_920,
      y: 140,
      width: 520,
      height: 260,
    }),
    { x: -1_920, y: 140, width: 520, height: 260 },
  );
  assert.deepEqual(
    normalizeLive2dBubbleGeometry({
      x: 200_000,
      y: -200_000,
      width: 8,
      height: 9,
    }),
    { x: 100_000, y: -100_000, width: 180, height: 64 },
  );
  assert.equal(normalizeLive2dBubbleGeometry({ x: 0, y: 0 }), null);
});

test("Live2D reply bubble resizing preserves the opposite edge", () => {
  const original = { x: 200, y: 120, width: 420, height: 220 };
  assert.deepEqual(resizeLive2dBubbleGeometry(original, "northWest", 30, 20), {
    x: 230,
    y: 140,
    width: 390,
    height: 200,
  });
  assert.deepEqual(resizeLive2dBubbleGeometry(original, "southEast", 80, 40), {
    x: 200,
    y: 120,
    width: 500,
    height: 260,
  });
  assert.deepEqual(resizeLive2dBubbleGeometry(original, "west", 1_000, 0), {
    x: 400,
    y: 120,
    width: 220,
    height: 220,
  });
});

test("Live2D activity mappings are constrained to bundled Hiyori capabilities", () => {
  assert.deepEqual(
    normalizeLive2dActivityBindings({
      processing: {
        motionGroup: "unknown",
        motionIndex: 99,
        expression: "missing",
      },
      thinking: {
        motionGroup: "Idle",
        motionIndex: 99,
        expression: "focused",
      },
      tool: {
        motionGroup: "Tap",
        motionIndex: 4,
        expression: "none",
      },
      reply: {
        motionGroup: "none",
        motionIndex: 7,
        expression: "auto",
      },
    }),
    {
      processing: defaultLive2dActivityBindings.processing,
      thinking: { motionGroup: "Idle", motionIndex: 8, expression: "focused" },
      tool: defaultLive2dActivityBindings.tool,
      reply: { motionGroup: "none", motionIndex: 0, expression: "auto" },
    },
  );
});

test("Live2D reply and transient status projections remain independent", () => {
  const withReply = projectLive2dControl(emptyLive2dProjection, {
    kind: "reply",
    text: "这条回复需要保留",
    animate: true,
  });
  const withStatus = projectLive2dControl(withReply, {
    kind: "status",
    phase: "thinking",
    text: "正在思考",
  });
  const statusCleared = projectLive2dControl(withStatus, {
    kind: "status",
    phase: null,
    text: null,
  });
  assert.equal(statusCleared.reply, "这条回复需要保留");
  assert.equal(statusCleared.status, null);
  assert.deepEqual(clearLive2dProjectedReply(withStatus), {
    reply: "",
    status: { phase: "thinking", text: "正在思考" },
  });
  assert.equal(defaultLive2dSettings.bubbleDurationMs, 120_000);
});

test("Live2D drops stale ready replays without coupling reply and status lanes", () => {
  let cursor = emptyLive2dControlCursor;
  let projection = emptyLive2dProjection;
  const current = acceptLive2dControlMessage(cursor, {
    sequence: 2,
    control: { kind: "reply", text: "current reply", animate: true },
  });
  cursor = current.cursor;
  if (current.control === null) throw new Error("current reply was rejected");
  projection = projectLive2dControl(projection, current.control);

  const staleReplay = acceptLive2dControlMessage(cursor, {
    sequence: 1,
    control: { kind: "reply", text: "stale replay", animate: true },
  });
  assert.equal(staleReplay.control, null);
  assert.equal(projection.reply, "current reply");

  const statusFirst = acceptLive2dControlMessage(emptyLive2dControlCursor, {
    sequence: 20,
    control: { kind: "status", phase: "tool", text: "calling tool" },
  });
  const olderReplyOnIndependentLane = acceptLive2dControlMessage(
    statusFirst.cursor,
    {
      sequence: 3,
      control: { kind: "reply", text: "reply remains valid", animate: false },
    },
  );
  assert.notEqual(olderReplyOnIndependentLane.control, null);
  assert.deepEqual(olderReplyOnIndependentLane.cursor, {
    reply: 3,
    status: 20,
  });
});

test("Live2D thinking, tool and reply cues interrupt consecutive Hiyori loops", async () => {
  const calls: Array<readonly [string, number, number]> = [];
  const player = {
    async motion(group: string, index: number, priority: number) {
      calls.push([group, index, priority]);
      return true;
    },
  };
  for (const cue of ["thinking", "tool", "reply"] as const) {
    assert.equal(
      await playLive2dCueMotion(player, defaultLive2dSettings, cue),
      true,
    );
  }
  assert.equal(LIVE2D_EXPLICIT_MOTION_PRIORITY, 3);
  assert.deepEqual(calls, [
    ["Idle", 2, LIVE2D_EXPLICIT_MOTION_PRIORITY],
    ["Idle", 6, LIVE2D_EXPLICIT_MOTION_PRIORITY],
    ["TapBody", 0, LIVE2D_EXPLICIT_MOTION_PRIORITY],
  ]);
});

test("fixed mouth is inactive by absence and never acts as audio lip sync", () => {
  const settings = {
    textLipSync: true,
    lipSyncStrength: 0.72,
  };
  assert.equal(resolveLive2dFixedMouthTarget(settings, false, 0, 100), null);
  assert.equal(resolveLive2dFixedMouthTarget(settings, false, 200, 100), 0.72);
  assert.equal(resolveLive2dFixedMouthTarget(settings, true, 0, 100), 0.72);
  assert.equal(
    resolveLive2dFixedMouthTarget(
      { ...settings, textLipSync: false },
      true,
      200,
      100,
    ),
    null,
  );
});

test("Hiyori fixed actions cover every official motion exactly once", async () => {
  assert.equal(HIYORI_FIXED_ACTIONS.length, 10);
  assert.equal(
    new Set(HIYORI_FIXED_ACTIONS.map((entry) => entry.file)).size,
    10,
  );
  assert.equal(
    new Set(HIYORI_FIXED_ACTIONS.map((entry) => entry.action)).size,
    10,
  );
  for (const entry of HIYORI_FIXED_ACTIONS) {
    assert.equal(resolveHiyoriMotion(entry.group, entry.index), entry);
    assert.ok(entry.durationMs >= 1_600);
    assert.ok(entry.durationMs <= 8_570);
  }
  const published: unknown[] = [];
  assert.equal(
    await executeHiyoriFixedAction("live2d.hiyori_m04", (control) => {
      published.push(control);
    }),
    true,
  );
  assert.deepEqual(published, [{ kind: "motion", group: "TapBody", index: 0 }]);
  assert.equal(
    await executeHiyoriFixedAction("live2d.expression_happy", () => {
      throw new Error("unknown action must not publish");
    }),
    false,
  );
});

test("Live2D scaling follows the actual bounded viewport without oversized rendering", () => {
  assert.equal(effectiveLive2dViewportScale(3, 1320, 1920), 3);
  assert.equal(live2dModelFitMultiplier(3, 1320, 1920), 1);
  assert.equal(effectiveLive2dViewportScale(4, 1467, 2133), 2133 / 640);
  assert.equal(live2dModelFitMultiplier(0.5, 440, 640), 0.5);
  assert.equal(effectiveLive2dViewportScale(4, 100, 100), 100 / 640);
});

test("Live2D render quality caps backing pixels as the window grows", () => {
  const high = live2dRenderProfile("high", 2, 1760, 2560);
  assert.equal(high.maxFps, 45);
  assert.ok(high.resolution < 1);
  assert.ok(
    1760 * 2560 * high.resolution ** 2 <= LIVE2D_RENDER_PIXEL_BUDGET.high + 1,
  );

  const low = live2dRenderProfile("low", 2, 440, 640);
  assert.deepEqual(low, { resolution: 1, maxFps: 20 });
});

test("Live2D input region is full only while overlay controls need it", () => {
  assert.equal(live2dWindowNeedsFullInputRegion("loading", false, false), true);
  assert.equal(live2dWindowNeedsFullInputRegion("failed", false, false), true);
  assert.equal(live2dWindowNeedsFullInputRegion("ready", true, false), true);
  assert.equal(live2dWindowNeedsFullInputRegion("ready", false, true), true);
  assert.equal(live2dWindowNeedsFullInputRegion("ready", false, false), false);

  const full = resolveLive2dWindowInputRegion(true);
  assert.deepEqual(full.visible_rects, [
    { x: 0, y: 0, width: 440, height: 640 },
  ]);
});

test("Live2D fatal model load failures request coordinator shutdown", () => {
  const source = readFileSync(
    resolve("apps/yichen-desktop-ui/src/modules/live2d/live2d-overlay.tsx"),
    "utf8",
  );
  assert.match(
    source,
    /fatalCloseRequested\.current = true;[\s\S]*live2dRuntimeIdentity\(settingsRef\.current\);[\s\S]*requestAiAvatarWindowClose\(identity\)/u,
  );
});

test("Live2D model envelope preserves the body while releasing transparent corners", () => {
  const region = resolveLive2dWindowInputRegion(false);
  assert.equal(region.surface_width, 440);
  assert.equal(region.surface_height, 640);
  assert.ok(region.visible_rects.length > 1);
  assert.ok(region.visible_rects.length <= 16);
  for (const rect of region.visible_rects) {
    assert.ok(rect.width > 0 && rect.height > 0);
    assert.ok(rect.x + rect.width <= region.surface_width);
    assert.ok(rect.y + rect.height <= region.surface_height);
  }

  const contains = (x: number, y: number) =>
    region.visible_rects.some(
      (rect) =>
        x >= rect.x &&
        x < rect.x + rect.width &&
        y >= rect.y &&
        y < rect.y + rect.height,
    );
  assert.equal(contains(220, 320), true);
  assert.equal(contains(220, 630), true);
  assert.equal(contains(0, 0), false);
  assert.equal(contains(439, 0), false);
  assert.equal(contains(0, 639), false);
  assert.equal(contains(439, 639), false);
});

test("Live2D activity status prioritizes running thinking and tool progress", () => {
  assert.deepEqual(
    resolveLive2dActivityStatus({
      activeRequestId: "request-1",
      statusText: null,
      progressItems: [
        {
          kind: "thinking",
          state: "running",
          label: "正在思考",
          detail: null,
        },
        {
          kind: "tool_call",
          state: "running",
          label: "正在调用工具",
          detail: "sd.generate",
        },
      ],
    }),
    { phase: "tool", text: "正在调用工具 · sd.generate" },
  );
  assert.deepEqual(
    resolveLive2dActivityStatus({
      activeRequestId: "request-2",
      statusText: "正在准备回复",
      progressItems: [],
    }),
    { phase: "processing", text: "正在准备回复" },
  );
  assert.equal(
    resolveLive2dActivityStatus({
      activeRequestId: null,
      statusText: "已完成",
      progressItems: [],
    }),
    null,
  );
});

test("Live2D streaming reply deltas use 180ms IPC coalescing", () => {
  assert.equal(isLive2dReplyContinuation("你", "你好"), true);
  assert.equal(isLive2dReplyContinuation("你好", "新的回复"), false);
  assert.equal(isLive2dReplyContinuation("", "第一段"), false);
  assert.equal(LIVE2D_REPLY_FLUSH_MS, 180);
  assert.equal(
    isLive2dReplyFromCurrentRun("request-2", "request-2", null),
    true,
  );
  assert.equal(
    isLive2dReplyFromCurrentRun("request-2", null, "request-2"),
    true,
  );
  assert.equal(
    isLive2dReplyFromCurrentRun("history-1", null, "request-2"),
    false,
  );
});

test("Live2D bundled Hiyori manifest references complete local assets", () => {
  const modelPath = resolve(
    "apps/yichen-desktop-ui/public/live2d/vendor/hiyori/Hiyori.model3.json",
  );
  const model = JSON.parse(readFileSync(modelPath, "utf8")) as {
    FileReferences: {
      Moc: string;
      Textures: string[];
      Physics: string;
      Pose: string;
      Motions: Record<string, Array<{ File: string }>>;
    };
    Groups: Array<{ Name: string; Ids: string[] }>;
    HitAreas: Array<{ Id: string; Name: string }>;
  };
  const base = dirname(modelPath);
  const referenced = [
    model.FileReferences.Moc,
    model.FileReferences.Physics,
    model.FileReferences.Pose,
    ...model.FileReferences.Textures,
    ...Object.values(model.FileReferences.Motions).flatMap((motions) =>
      motions.map((motion) => motion.File),
    ),
  ];
  for (const relativePath of referenced) {
    assert.equal(existsSync(resolve(base, relativePath)), true, relativePath);
  }
  assert.equal(
    model.Groups.some(
      (group) =>
        group.Name === "LipSync" && group.Ids.includes("ParamMouthOpenY"),
    ),
    true,
  );
  assert.deepEqual(
    Object.fromEntries(
      Object.entries(model.FileReferences.Motions).map(([group, motions]) => [
        group,
        motions.map((motion) => motion.File),
      ]),
    ),
    {
      Idle: [
        "motions/Hiyori_m01.motion3.json",
        "motions/Hiyori_m02.motion3.json",
        "motions/Hiyori_m03.motion3.json",
        "motions/Hiyori_m05.motion3.json",
        "motions/Hiyori_m06.motion3.json",
        "motions/Hiyori_m07.motion3.json",
        "motions/Hiyori_m08.motion3.json",
        "motions/Hiyori_m09.motion3.json",
        "motions/Hiyori_m10.motion3.json",
      ],
      TapBody: ["motions/Hiyori_m04.motion3.json"],
    },
  );
  assert.equal("Expressions" in model.FileReferences, false);
  assert.deepEqual(model.HitAreas, [{ Id: "HitArea", Name: "Body" }]);

  const displayInfo = JSON.parse(
    readFileSync(resolve(base, "Hiyori.cdi3.json"), "utf8"),
  ) as { Parameters: Array<{ Id: string }> };
  const parameterIds = new Set(displayInfo.Parameters.map((item) => item.Id));
  for (const parameterId of ["ParamMouthOpenY"]) {
    assert.equal(parameterIds.has(parameterId), true, parameterId);
  }
});

test("Live2D distributable keeps the required sample and MIT notices", () => {
  const publicRoot = resolve("apps/yichen-desktop-ui/public/live2d");
  const notices = readFileSync(
    resolve(publicRoot, "THIRD_PARTY_NOTICES.md"),
    "utf8",
  );
  assert.match(
    notices,
    /This content uses sample data owned and copyrighted by Live2D Inc\./u,
  );
  for (const relativePath of [
    "licenses/pixi-live2d-display-MIT.txt",
    "licenses/pixi.js-MIT.txt",
  ]) {
    const license = readFileSync(resolve(publicRoot, relativePath), "utf8");
    assert.match(license, /Permission is hereby granted, free of charge/u);
    assert.match(
      license,
      /The above copyright notice and this permission notice shall be included/u,
    );
  }

  const panel = readFileSync(
    resolve("apps/yichen-desktop-ui/src/modules/ai-avatar/ai-avatar-panel.tsx"),
    "utf8",
  );
  assert.match(
    panel,
    /This content uses sample data owned and copyrighted by Live2D/u,
  );
});
