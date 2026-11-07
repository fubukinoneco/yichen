import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import {
  type AiAvatarCommitPayload,
  type AiAvatarRuntimeOperationContext,
  CODEX_PET_ATLAS_HEIGHT,
  CODEX_PET_ATLAS_WIDTH,
  createDesktopPetRendererAdapter,
  createDesktopPetSurfaceState,
  DesktopPetMotionEngine,
  type DesktopPetRendererHostPort,
  DesktopPetRuntime,
  type DesktopPetSurfaceState,
  type DesktopPetWindowEnvironment,
  type DesktopPetWindowPort,
  defaultAiAvatarSettings,
  desktopPetManagedPackBaseUrl,
  desktopPetSurfaceRuntimeKey,
  desktopPetWindowSettings,
  normalizeDesktopPetRuntimeScale,
  normalizeDesktopPetSurfaceAction,
  normalizeDesktopPetSurfaceState,
  readDesktopPetSurfaceIntent,
  resolveDesktopPetActiveWorkArea,
  resolveDesktopPetFrame,
  resolveDesktopPetOpaqueBounds,
  resolveDesktopPetReleaseVelocity,
  resolveDesktopPetRenderColumn,
  resolveDesktopPetSurfaceState,
  resolveDesktopPetTickIntervalMs,
  selectDesktopPetSurfaceState,
  shouldAcceptDesktopPetSurfaceAction,
  writeDesktopPetSurfaceIntent,
} from "../src/modules/ai-avatar/index.js";
import type { Live2dSettings } from "../src/modules/live2d/contracts.js";
import {
  normalizeDesktopPetVisibleWindows,
  normalizeDesktopPetWorkAreas,
} from "../src/platform/desktop-pet-window-port.js";

const PERSON_ID = "a".repeat(64);
const SESSION_OWNER = "browser:desktop-pet-test";
const DESKTOP_PET_PAYLOAD: AiAvatarCommitPayload = {
  schemaVersion: 1,
  personId: PERSON_ID,
  settings: {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "desktopPet",
  },
  runtime: {
    effectiveMode: "desktop_pet",
    backend: {
      requestedBackend: "cpu",
      effectiveBackend: "cpu",
      supportsHardwareGpu: false,
      fallbackReason: null,
    },
  },
};

function context(
  generation: number,
  controller = new AbortController(),
): AiAvatarRuntimeOperationContext {
  return {
    generation,
    runtime: DESKTOP_PET_PAYLOAD.runtime,
    lifetimeSignal: controller.signal,
    operationSignal: controller.signal,
    isCurrent: () => !controller.signal.aborted,
  };
}

function environment(
  x: number,
  y = 360,
  visibleWindows: DesktopPetWindowEnvironment["visibleWindows"] = [],
): DesktopPetWindowEnvironment {
  return {
    position: { x, y },
    size: { width: 200, height: 240 },
    workArea: { x: -200, y: 0, width: 1_200, height: 600 },
    visibleWindows,
  };
}

test("Codex v2 frame timing stays inside each canonical row", () => {
  assert.deepEqual(resolveDesktopPetFrame("idle", 0), {
    cue: "idle",
    rowIndex: 0,
    columnIndex: 0,
  });
  assert.equal(resolveDesktopPetFrame("idle", 279).columnIndex, 0);
  assert.equal(resolveDesktopPetFrame("idle", 280).columnIndex, 1);
  assert.equal(resolveDesktopPetFrame("wave", 9_999).columnIndex, 3);
  assert.equal(resolveDesktopPetFrame("roam-right", 1_000).rowIndex, 1);
  assert.equal(resolveDesktopPetFrame("roam-left", 1_000).rowIndex, 2);
  assert.equal(resolveDesktopPetFrame("speaking", 1_000).rowIndex, 3);
});

test("fixed-mouth speaking holds the package's open-mouth frame", () => {
  assert.equal(resolveDesktopPetRenderColumn("speaking", 0, true), 1);
  assert.equal(resolveDesktopPetRenderColumn("speaking", 3, true), 1);
  assert.equal(resolveDesktopPetRenderColumn("reply", 2, true), 1);
  assert.equal(resolveDesktopPetRenderColumn("speaking", 3, false), 3);
  assert.equal(resolveDesktopPetRenderColumn("wave", 0, true), 0);
  assert.equal(resolveDesktopPetRenderColumn("wave", 3, true), 3);
});

test("runtime scheduling applies the 8/12/20 Hz desktop-pet tiers", () => {
  assert.equal(resolveDesktopPetTickIntervalMs("idle"), 125);
  assert.equal(resolveDesktopPetTickIntervalMs("roam-left"), 1000 / 12);
  assert.equal(resolveDesktopPetTickIntervalMs("wait"), 1000 / 12);
  assert.equal(resolveDesktopPetTickIntervalMs("speaking"), 50);
  assert.equal(resolveDesktopPetTickIntervalMs("grab"), 50);
  assert.equal(normalizeDesktopPetRuntimeScale(4), 2.25);
  assert.equal(normalizeDesktopPetRuntimeScale(0.1), 0.5);
});

test("force stop clears a pending native drag and stale completion cannot touch a remount", {
  concurrency: false,
}, async () => {
  const descriptors = new Map(
    ["document", "Image", "fetch"].map((key) => [
      key,
      Object.getOwnPropertyDescriptor(globalThis, key),
    ]),
  );
  const canvases: Array<{
    width: number;
    height: number;
    removed: boolean;
    pointerDown: ((event: PointerEvent) => void) | null;
  }> = [];
  let resolveDrag: (() => void) | null = null;
  const pendingDrag = new Promise<void>((resolve) => {
    resolveDrag = resolve;
  });
  let captureCount = 0;
  const manifest = await readFile(
    path.resolve(
      process.cwd(),
      "assets/ai-avatar/desktop-pet/xiaochen/default/pet.json",
    ),
    "utf8",
  );

  class FakeImage {
    decoding = "async";
    crossOrigin: string | null = null;
    naturalWidth = CODEX_PET_ATLAS_WIDTH;
    naturalHeight = CODEX_PET_ATLAS_HEIGHT;
    src = "";

    addEventListener(): void {}
    removeEventListener(): void {}
    async decode(): Promise<void> {}
  }

  const fakeDocument = {
    baseURI: "http://127.0.0.1/",
    createElement: () => {
      const listeners = new Map<string, (event: PointerEvent) => void>();
      const canvas = {
        width: 1,
        height: 1,
        className: "",
        removed: false,
        pointerDown: null as ((event: PointerEvent) => void) | null,
        style: {} as Record<string, string>,
        setAttribute: () => undefined,
        addEventListener: (
          type: string,
          listener: (event: PointerEvent) => void,
        ) => {
          listeners.set(type, listener);
          if (type === "pointerdown") canvas.pointerDown = listener;
        },
        removeEventListener: (type: string) => {
          listeners.delete(type);
          if (type === "pointerdown") canvas.pointerDown = null;
        },
        remove: () => {
          canvas.removed = true;
        },
        getBoundingClientRect: () => ({
          left: 0,
          top: 0,
          right: canvas.width,
          bottom: canvas.height,
          width: canvas.width,
          height: canvas.height,
        }),
        getContext: () => ({
          imageSmoothingEnabled: true,
          clearRect: () => undefined,
          drawImage: () => undefined,
          getImageData: (
            _x: number,
            _y: number,
            width: number,
            height: number,
          ) => {
            const data = new Uint8ClampedArray(width * height * 4);
            for (let index = 3; index < data.length; index += 4) {
              data[index] = 255;
            }
            return { data };
          },
        }),
      };
      canvases.push(canvas);
      return canvas;
    },
  };
  const setGlobal = (key: string, value: unknown) => {
    Object.defineProperty(globalThis, key, {
      configurable: true,
      writable: true,
      value,
    });
  };
  setGlobal("document", fakeDocument);
  setGlobal("Image", FakeImage);
  setGlobal("fetch", async () => ({
    ok: true,
    text: async () => manifest,
  }));

  const environmentValue: DesktopPetWindowEnvironment = {
    position: { x: 120, y: 220 },
    size: { width: 200, height: 240 },
    workArea: { x: 0, y: 0, width: 1_920, height: 1_040 },
    workAreas: [{ x: 0, y: 0, width: 1_920, height: 1_040 }],
    visibleWindows: [],
  };
  const port: DesktopPetWindowPort = {
    captureEnvironment: async () => {
      captureCount += 1;
      return environmentValue;
    },
    capturePosition: async () => environmentValue.position,
    moveTo: async () => undefined,
    startNativeDrag: () => pendingDrag,
  };
  const runtime = new DesktopPetRuntime(port, {
    random: () => 0.5,
    now: () => 1_000,
  });
  const settings = {
    ...defaultAiAvatarSettings.modeSettings.desktopPet,
    mouseGrab: true,
  };
  const host = {
    replaceChildren: () => undefined,
  } as unknown as HTMLElement;

  try {
    await runtime.mount(host, settings);
    const firstCanvas = canvases[0];
    assert.ok(firstCanvas?.pointerDown);
    firstCanvas.pointerDown?.({
      button: 0,
      clientX: 1,
      clientY: 1,
      preventDefault: () => undefined,
    } as PointerEvent);
    assert.equal(runtime.diagnostics().dragPending, true);

    runtime.forceStop();
    assert.deepEqual(runtime.diagnostics(), {
      mounted: false,
      presentationActive: false,
      timerActive: false,
      movePending: false,
      dragPending: false,
      renderedFrames: 1,
      moveRequests: 0,
      droppedMoveRequests: 0,
      consecutiveMoveFailures: 0,
    });
    assert.equal(firstCanvas.removed, true);
    assert.equal(firstCanvas.width, 1);
    assert.equal(firstCanvas.height, 1);

    await runtime.mount(host, settings);
    assert.equal(runtime.diagnostics().mounted, true);
    assert.equal(captureCount, 2);
    (resolveDrag as (() => void) | null)?.();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    assert.equal(captureCount, 2);
    assert.equal(runtime.diagnostics().mounted, true);
    assert.equal(runtime.diagnostics().dragPending, false);
  } finally {
    (resolveDrag as (() => void) | null)?.();
    runtime.forceStop();
    for (const [key, descriptor] of descriptors) {
      if (descriptor === undefined) {
        Reflect.deleteProperty(globalThis, key);
      } else {
        Object.defineProperty(globalThis, key, descriptor);
      }
    }
  }
});

test("transparent pixels are excluded from the native desktop-pet input bounds", () => {
  const pixels = new Uint8ClampedArray(4 * 4 * 4);
  pixels[(1 * 4 + 2) * 4 + 3] = 255;
  pixels[(2 * 4 + 3) * 4 + 3] = 9;
  assert.deepEqual(resolveDesktopPetOpaqueBounds(pixels, 4, 4), {
    x: 2,
    y: 1,
    width: 2,
    height: 2,
  });
  pixels.fill(0);
  assert.equal(resolveDesktopPetOpaqueBounds(pixels, 4, 4), null);
});

test("autonomous movement roams the full work area and climbs only screen edges", () => {
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.5,
  );
  let current = environment(0);
  engine.step(1_000, current);
  const roaming = engine.step(1_100, current);
  assert.equal(roaming.frame.cue, "roam-right");
  assert.ok((roaming.moveTo?.x ?? 0) > current.position.x);

  current = { ...current, position: { x: 800, y: 360 } };
  const edge = engine.step(1_200, current);
  assert.equal(edge.locomotion, "climbing");
  assert.equal(edge.frame.cue, "climb-window");
  assert.deepEqual(edge.moveTo, { x: 800, y: 360 });

  let step = edge;
  for (let now = 1_300; now <= 3_000; now += 100) {
    if (step.moveTo !== null) {
      current = { ...current, position: step.moveTo };
    }
    step = engine.step(now, current);
  }
  assert.ok(["climbing", "descending", "ground"].includes(step.locomotion));
  assert.ok((step.moveTo?.x ?? current.position.x) >= -200);
  assert.ok((step.moveTo?.x ?? current.position.x) <= 800);
  assert.ok((step.moveTo?.y ?? current.position.y) >= 0);
  assert.ok((step.moveTo?.y ?? current.position.y) <= 360);
});

test("roaming climbs a bounded visible top-level window edge", () => {
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.5,
  );
  const desktop = environment(17, 360, [
    { x: 220, y: 100, width: 500, height: 500 },
  ]);
  engine.step(1_000, desktop);
  const edge = engine.step(1_100, desktop);
  assert.equal(edge.locomotion, "climbing");
  assert.equal(edge.frame.cue, "climb-window");
  assert.deepEqual(edge.moveTo, { x: 20, y: 360 });
  const climbing = engine.step(1_200, {
    ...desktop,
    position: edge.moveTo ?? desktop.position,
  });
  assert.ok((climbing.moveTo?.y ?? 360) < 360);
  assert.equal(climbing.moveTo?.x, 20);
});

test("roaming crosses an adjacent negative-coordinate monitor without using a bounding-box gap", () => {
  const left = { x: -1_000, y: 0, width: 1_000, height: 600 };
  const right = { x: 0, y: 0, width: 1_000, height: 600 };
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.5,
  );
  const desktop: DesktopPetWindowEnvironment = {
    position: { x: -104, y: 360 },
    size: { width: 200, height: 240 },
    workArea: left,
    workAreas: [left, right],
    visibleWindows: [],
  };
  engine.step(1_000, desktop);
  const crossing = engine.step(1_100, desktop);
  assert.equal(crossing.frame.cue, "roam-right");
  assert.ok((crossing.moveTo?.x ?? -104) > -100);
  assert.deepEqual(
    resolveDesktopPetActiveWorkArea(
      crossing.moveTo ?? desktop.position,
      desktop.size,
      left,
      desktop.workAreas ?? [],
    ),
    right,
  );
});

test("roaming never crosses a physical gap between monitor work areas", () => {
  const left = { x: 0, y: 0, width: 1_000, height: 600 };
  const separated = { x: 1_200, y: 0, width: 1_000, height: 600 };
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.5,
  );
  const desktop: DesktopPetWindowEnvironment = {
    position: { x: 800, y: 360 },
    size: { width: 200, height: 240 },
    workArea: left,
    workAreas: [left, separated],
    visibleWindows: [],
  };
  engine.step(1_000, desktop);
  const edge = engine.step(1_100, desktop);
  assert.equal(edge.locomotion, "climbing");
  assert.equal(edge.moveTo?.x, 800);
  assert.ok((edge.moveTo?.y ?? 360) < 360);
  assert.deepEqual(
    resolveDesktopPetActiveWorkArea(
      edge.moveTo ?? desktop.position,
      desktop.size,
      left,
      desktop.workAreas ?? [],
    ),
    left,
  );
});

test("native visible-window payloads are capped and hostile rectangles are dropped", () => {
  const candidates = Array.from({ length: 30 }, (_, index) => ({
    x: index * 100,
    y: 20,
    width: 640,
    height: 480,
  }));
  candidates.unshift({ x: 0, y: 0, width: 1, height: 1 });
  const normalized = normalizeDesktopPetVisibleWindows(candidates);
  assert.equal(normalized.length, 23);
  assert.deepEqual(normalized[0], {
    x: 0,
    y: 20,
    width: 640,
    height: 480,
  });
  assert.deepEqual(
    normalizeDesktopPetWorkAreas([
      { x: -1_920, y: 0, width: 1_920, height: 1_040 },
      { x: 0, y: 0, width: 1_920, height: 1_040 },
      { x: 0, y: 0, width: 1_920, height: 1_040 },
      { x: Number.NaN, y: 0, width: 1_920, height: 1_040 },
    ]),
    [
      { x: -1_920, y: 0, width: 1_920, height: 1_040 },
      { x: 0, y: 0, width: 1_920, height: 1_040 },
    ],
  );
});

test("mouse grab suspends autonomous moves and release uses throw then recovery", () => {
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.5,
  );
  const desktop = environment(100, 100);
  engine.step(1_000, desktop);
  engine.beginGrab(1_100);
  const held = engine.step(1_200, desktop);
  assert.equal(held.locomotion, "grabbed");
  assert.equal(held.frame.cue, "grab");
  assert.equal(held.moveTo, null);

  engine.endGrab(1_300, { x: 600, y: -240 });
  const released = engine.step(1_350, desktop);
  assert.equal(released.locomotion, "descending");
  assert.equal(released.frame.cue, "throw");
  assert.ok((released.moveTo?.x ?? desktop.position.x) > desktop.position.x);
  assert.ok((released.moveTo?.y ?? desktop.position.y) < desktop.position.y);
  assert.deepEqual(
    resolveDesktopPetReleaseVelocity([
      { at: 1_000, position: { x: 100, y: 100 } },
      { at: 1_080, position: { x: 140, y: 84 } },
    ]),
    { x: 500, y: -200 },
  );
});

test("long-running simulation remains bounded without accumulating state", () => {
  const engine = new DesktopPetMotionEngine(
    defaultAiAvatarSettings.modeSettings.desktopPet,
    () => 0.25,
  );
  let current = environment(0);
  let now = 1_000;
  for (let index = 0; index < 100_000; index += 1) {
    now += 50;
    const step = engine.step(now, current);
    if (step.moveTo !== null) {
      assert.ok(Number.isFinite(step.moveTo.x));
      assert.ok(Number.isFinite(step.moveTo.y));
      assert.ok(step.moveTo.x >= -200 && step.moveTo.x <= 800);
      assert.ok(step.moveTo.y >= 0 && step.moveTo.y <= 360);
      current = { ...current, position: step.moveTo };
    }
    assert.ok(step.frame.rowIndex >= 0 && step.frame.rowIndex <= 8);
    assert.ok(step.frame.columnIndex >= 0 && step.frame.columnIndex <= 7);
  }
});

test("surface state accepts the built-in CPU xiaochen contract", () => {
  const state = createDesktopPetSurfaceState(
    DESKTOP_PET_PAYLOAD,
    12,
    SESSION_OWNER,
  );
  assert.equal(state.modelId, "xiaochen");
  assert.equal(state.packBaseUrl, "desktop-pet/xiaochen/default/");
  assert.equal(normalizeDesktopPetSurfaceState(state)?.generation, 12);
  assert.equal(
    normalizeDesktopPetSurfaceState({ ...state, modelId: "../payload" }),
    null,
  );
  assert.equal(
    normalizeDesktopPetSurfaceState({
      ...state,
      packBaseUrl: "https://example.test/pet/",
    }),
    null,
  );
  assert.deepEqual(
    normalizeDesktopPetSurfaceAction({
      sessionOwner: SESSION_OWNER,
      generation: 12,
      sequence: 1,
      cue: "jump",
    }),
    {
      sessionOwner: SESSION_OWNER,
      generation: 12,
      sequence: 1,
      cue: "jump",
    },
  );
  assert.equal(
    normalizeDesktopPetSurfaceAction({
      sessionOwner: SESSION_OWNER,
      generation: 12,
      sequence: 2,
      cue: "execute-command",
    }),
    null,
  );
  assert.equal(
    normalizeDesktopPetSurfaceAction({
      sessionOwner: SESSION_OWNER,
      sequence: 1,
      cue: "jump",
    }),
    null,
  );
  assert.throws(
    () =>
      createDesktopPetSurfaceState(
        {
          ...DESKTOP_PET_PAYLOAD,
          runtime: {
            ...DESKTOP_PET_PAYLOAD.runtime,
            backend: {
              requestedBackend: "gpu",
              effectiveBackend: "gpu",
              supportsHardwareGpu: true,
              fallbackReason: null,
            },
          },
        },
        1,
        SESSION_OWNER,
      ),
    /desktop_pet.runtime_selection_invalid/,
  );
});

test("managed Codex v2 pets resolve only through the controlled avatar protocol", async () => {
  const modelId = "managed.custom-pet";
  const payload: AiAvatarCommitPayload = {
    ...DESKTOP_PET_PAYLOAD,
    settings: {
      ...DESKTOP_PET_PAYLOAD.settings,
      modeSettings: {
        ...DESKTOP_PET_PAYLOAD.settings.modeSettings,
        desktopPet: {
          ...DESKTOP_PET_PAYLOAD.settings.modeSettings.desktopPet,
          modelId,
        },
      },
    },
  };
  const resource = {
    schemaVersion: 1,
    mode: "desktopPet",
    id: "custom-pet",
    format: "codex-pet-v2",
    entryFile: "pet.json",
    entryUrl:
      "http://yichen-avatar.localhost/desktop%2Dpet/custom%2Dpet/pet%2Ejson",
  } as const;
  const state = await resolveDesktopPetSurfaceState(payload, 13, true, {
    sessionOwner: "native:42",
    resolveRuntimeResource: async () => resource,
  });
  assert.equal(state.modelId, modelId);
  assert.equal(
    state.packBaseUrl,
    "http://yichen-avatar.localhost/desktop%2Dpet/custom%2Dpet/",
  );
  assert.deepEqual(normalizeDesktopPetSurfaceState(state), state);
  assert.equal(
    normalizeDesktopPetSurfaceState({
      ...state,
      packBaseUrl: "https://example.test/custom-pet/",
    }),
    null,
  );
  assert.equal(
    normalizeDesktopPetSurfaceState({
      ...state,
      packBaseUrl:
        "http://yichen-avatar.localhost/desktop%2Dpet/other/pet%2Ejson",
    }),
    null,
  );
  assert.throws(
    () =>
      desktopPetManagedPackBaseUrl(modelId, {
        ...resource,
        entryUrl: "file:///private/custom-pet/pet.json",
      }),
    /desktop_pet.managed_resource_invalid/,
  );
});

test("a new lifecycle owner supersedes stale generations and resets actions", () => {
  const oldState = createDesktopPetSurfaceState(
    DESKTOP_PET_PAYLOAD,
    800,
    "native:41",
  );
  const sameOwnerOlder = createDesktopPetSurfaceState(
    DESKTOP_PET_PAYLOAD,
    1,
    "native:41",
  );
  const reloadedMain = createDesktopPetSurfaceState(
    DESKTOP_PET_PAYLOAD,
    1,
    "native:42",
  );
  assert.equal(
    selectDesktopPetSurfaceState(oldState, sameOwnerOlder),
    oldState,
  );
  assert.equal(
    selectDesktopPetSurfaceState(oldState, reloadedMain),
    reloadedMain,
  );
  assert.equal(
    shouldAcceptDesktopPetSurfaceAction(
      reloadedMain,
      { sessionOwner: "native:41", generation: 800, sequence: 900 },
      {
        sessionOwner: "native:42",
        generation: 1,
        sequence: 1,
        cue: "wave",
      },
    ),
    true,
  );
  assert.equal(
    shouldAcceptDesktopPetSurfaceAction(
      reloadedMain,
      { sessionOwner: "native:42", generation: 1, sequence: 1 },
      {
        sessionOwner: "native:42",
        generation: 1,
        sequence: 1,
        cue: "wave",
      },
    ),
    false,
  );
  assert.equal(
    shouldAcceptDesktopPetSurfaceAction(
      reloadedMain,
      { sessionOwner: "native:42", generation: 1, sequence: 0 },
      {
        sessionOwner: "native:42",
        generation: 800,
        sequence: 901,
        cue: "wave",
      },
    ),
    false,
  );
  assert.notEqual(
    desktopPetSurfaceRuntimeKey(reloadedMain),
    desktopPetSurfaceRuntimeKey({
      ...reloadedMain,
      generation: reloadedMain.generation + 1,
    }),
  );
});

test("short-lived surface intent prevents Live2D startup flash and expires closed", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };
  const state = createDesktopPetSurfaceState(
    DESKTOP_PET_PAYLOAD,
    4,
    SESSION_OWNER,
  );
  writeDesktopPetSurfaceIntent(state, storage, 1_000);
  assert.deepEqual(readDesktopPetSurfaceIntent(storage, 1_001), state);
  assert.equal(readDesktopPetSurfaceIntent(storage, 31_001), null);
  assert.equal(values.size, 0);
});

test("renderer adapter uses the shared transparent host and normal close path", async () => {
  const events: string[] = [];
  let ready: (() => void) | null = null;
  let status:
    | ((value: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const host: DesktopPetRendererHostPort = {
    openWindow: async (settings: Live2dSettings) => {
      events.push(`open:${settings.enabled}:${settings.scale}`);
    },
    closeWindow: async () => {
      events.push("close");
    },
    publishSurfaceState: async (state: DesktopPetSurfaceState) => {
      events.push(`surface:${state.generation}:${state.active}`);
      if (state.active && state.generation === 1) {
        status?.({
          status: "ready",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async (handler) => {
      ready = handler;
      events.push("listen-ready");
      return () => events.push("unlisten-ready");
    },
    listenOverlayStatus: async (handler) => {
      status = handler;
      return () => {
        status = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  await adapter.start(DESKTOP_PET_PAYLOAD, context(1));
  assert.equal(typeof ready, "function");
  (ready as (() => void) | null)?.();
  await Promise.resolve();
  await adapter.update(DESKTOP_PET_PAYLOAD, context(2));
  await adapter.stop(context(3));
  await adapter.release(context(3));
  assert.deepEqual(events, [
    "listen-ready",
    "open:true:1",
    "surface:1:true",
    "surface:1:true",
    "open:true:1",
    "surface:2:true",
    "surface:3:false",
    "unlisten-ready",
    "close",
  ]);
  const settings = desktopPetWindowSettings(DESKTOP_PET_PAYLOAD);
  assert.equal(settings.alwaysOnTop, true);
  assert.equal(settings.modelId, "hiyori");
  assert.equal(settings.scale, 1);
});

test("desktop-pet first-frame listener is installed before open and a scoped failure rejects start", async () => {
  let listenerInstalled = false;
  let status:
    | ((value: {
        status: "ready" | "failed";
        message?: string;
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  let publishedGeneration = 0;
  const adapter = createDesktopPetRendererAdapter({
    openWindow: async () => {
      assert.equal(listenerInstalled, true);
    },
    closeWindow: async () => undefined,
    publishSurfaceState: async (state) => {
      publishedGeneration = state.generation;
      if (state.active) {
        status?.({
          status: "failed",
          message: "desktop_pet.first_frame_failed",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async (handler) => {
      listenerInstalled = true;
      status = handler;
      return () => {
        status = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  });
  await assert.rejects(
    adapter.start(DESKTOP_PET_PAYLOAD, context(1)),
    /desktop_pet.first_frame_failed/,
  );
  assert.equal(publishedGeneration, 1);
});

test("force stop is idempotent and closes again after a late window creation", async () => {
  const events: string[] = [];
  let resolveOpen: (() => void) | null = null;
  const open = new Promise<void>((resolve) => {
    resolveOpen = resolve;
  });
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => {
      events.push("open-start");
      await open;
      events.push("open-finished");
    },
    closeWindow: async () => {
      events.push("close");
    },
    publishSurfaceState: async () => {
      events.push("surface");
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async () => () => undefined,
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  const startAbort = new AbortController();
  const start = adapter.start(DESKTOP_PET_PAYLOAD, context(1, startAbort));
  await Promise.resolve();
  startAbort.abort();
  await assert.rejects(start, /desktop_pet.runtime_aborted/);
  const firstForceStop = adapter.forceStop(context(2));
  await Promise.resolve();
  (resolveOpen as (() => void) | null)?.();
  await open;
  await firstForceStop;
  await adapter.forceStop(context(3));
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.ok(events.filter((event) => event === "close").length >= 3);
  assert.ok(events.lastIndexOf("close") > events.indexOf("open-finished"));
  assert.equal(events.includes("surface"), false);
});

test("force stop publishes inactive before waiting for native window destruction", async () => {
  const events: string[] = [];
  let releaseClose: (() => void) | null = null;
  const closeGate = new Promise<void>((resolve) => {
    releaseClose = resolve;
  });
  let status:
    | ((value: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const host: DesktopPetRendererHostPort = {
    openWindow: async (settings) => {
      assert.equal(typeof settings.runtimeSessionOwner, "string");
      assert.equal(settings.runtimeGeneration, 1);
      events.push("open");
    },
    closeWindow: async () => {
      events.push("close-start");
      await closeGate;
      events.push("close-finished");
    },
    publishSurfaceState: async (state) => {
      events.push(`surface:${state.active}`);
      if (state.active) {
        status?.({
          status: "ready",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async (handler) => {
      status = handler;
      return () => {
        status = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  await adapter.start(DESKTOP_PET_PAYLOAD, context(1));

  const stopping = adapter.forceStop(context(2));
  while (!events.includes("close-start")) await Promise.resolve();
  assert.ok(
    events.indexOf("surface:false") < events.indexOf("close-start"),
    events.join(","),
  );
  assert.equal(events.includes("close-finished"), false);
  (releaseClose as (() => void) | null)?.();
  await stopping;
  assert.equal(events.filter((event) => event === "close-finished").length, 2);
});

test("a stale open repairs the current generation instead of closing its window", async () => {
  const events: string[] = [];
  let openCount = 0;
  let resolveFirstOpen: (() => void) | null = null;
  let resolveFirstOpenStarted: (() => void) | null = null;
  const firstOpen = new Promise<void>((resolve) => {
    resolveFirstOpen = resolve;
  });
  const firstOpenStarted = new Promise<void>((resolve) => {
    resolveFirstOpenStarted = resolve;
  });
  let status:
    | ((value: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => {
      openCount += 1;
      events.push(`open:${openCount}`);
      if (openCount === 1) {
        (resolveFirstOpenStarted as (() => void) | null)?.();
        await firstOpen;
      }
    },
    closeWindow: async () => {
      events.push("close");
    },
    publishSurfaceState: async (state) => {
      events.push(`surface:${state.generation}`);
      if (state.active) {
        status?.({
          status: "ready",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async (handler) => {
      status = handler;
      return () => {
        status = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  const staleAbort = new AbortController();
  const staleStart = adapter.start(DESKTOP_PET_PAYLOAD, context(1, staleAbort));
  await firstOpenStarted;
  staleAbort.abort();
  await assert.rejects(staleStart, /desktop_pet.runtime_aborted/);
  await adapter.start(DESKTOP_PET_PAYLOAD, context(2));
  (resolveFirstOpen as (() => void) | null)?.();
  await firstOpen;
  await new Promise<void>((resolve) => setTimeout(resolve, 0));

  assert.equal(events.includes("close"), false);
  assert.ok(openCount >= 3);
  assert.ok(events.filter((event) => event === "surface:2").length >= 2);
});

test("force stop also closes a window created after an aborted update", async () => {
  const events: string[] = [];
  let updateOpen = false;
  let resolveUpdateOpen: (() => void) | null = null;
  const pendingUpdateOpen = new Promise<void>((resolve) => {
    resolveUpdateOpen = resolve;
  });
  let status:
    | ((value: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => {
      if (!updateOpen) {
        events.push("open-start");
        return;
      }
      events.push("update-open-start");
      await pendingUpdateOpen;
      events.push("update-open-finished");
    },
    closeWindow: async () => {
      events.push("close");
    },
    publishSurfaceState: async (state) => {
      events.push(`surface:${state.generation}`);
      if (state.active) {
        status?.({
          status: "ready",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async (handler) => {
      status = handler;
      return () => {
        status = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  await adapter.start(DESKTOP_PET_PAYLOAD, context(1));
  updateOpen = true;
  const updateAbort = new AbortController();
  const update = adapter.update(DESKTOP_PET_PAYLOAD, context(2, updateAbort));
  await Promise.resolve();
  updateAbort.abort();
  await assert.rejects(update, /desktop_pet.runtime_aborted/);
  const forceStop = adapter.forceStop(context(3));
  await Promise.resolve();
  (resolveUpdateOpen as (() => void) | null)?.();
  await pendingUpdateOpen;
  await forceStop;
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.ok(
    events.lastIndexOf("close") > events.indexOf("update-open-finished"),
  );
});

test("force stop fails closed while an old native open remains unresolved", async () => {
  let resolveOpen: (() => void) | null = null;
  const pendingOpen = new Promise<void>((resolve) => {
    resolveOpen = resolve;
  });
  const events: string[] = [];
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => {
      events.push("open-start");
      await pendingOpen;
      events.push("open-finished");
    },
    closeWindow: async () => {
      events.push("close");
    },
    publishSurfaceState: async () => {
      events.push("surface");
    },
    listenWindowReady: async () => () => undefined,
    listenOverlayStatus: async () => () => undefined,
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host);
  const startAbort = new AbortController();
  const start = adapter.start(DESKTOP_PET_PAYLOAD, context(1, startAbort));
  while (!events.includes("open-start")) await Promise.resolve();
  startAbort.abort();
  await assert.rejects(start, /desktop_pet.runtime_aborted/);

  const forceAbort = new AbortController();
  const forceStop = adapter.forceStop(context(2, forceAbort));
  await Promise.resolve();
  forceAbort.abort();
  await assert.rejects(forceStop, /desktop_pet.force_close_pending_open/);
  assert.equal(events.includes("open-finished"), false);

  (resolveOpen as (() => void) | null)?.();
  await pendingOpen;
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.ok(events.lastIndexOf("close") > events.indexOf("open-finished"));
});

test("public runtime package stays byte-identical to the canonical asset", async () => {
  const repositoryRoot = path.resolve(process.cwd());
  for (const fileName of ["pet.json", "spritesheet.webp"]) {
    const [canonical, runtime] = await Promise.all([
      readFile(
        path.join(
          repositoryRoot,
          "assets/ai-avatar/desktop-pet/xiaochen/default",
          fileName,
        ),
      ),
      readFile(
        path.join(
          repositoryRoot,
          "apps/yichen-desktop-ui/public/desktop-pet/xiaochen/default",
          fileName,
        ),
      ),
    ]);
    assert.deepEqual(runtime, canonical);
  }
});

test("isolated model window uses a generation-scoped native movement command", async () => {
  const repositoryRoot = path.resolve(process.cwd());
  const capability = JSON.parse(
    await readFile(
      path.join(
        repositoryRoot,
        "apps/yichen-desktop/src-tauri/capabilities/live2d.json",
      ),
      "utf8",
    ),
  ) as { windows: string[]; permissions: string[] };
  assert.ok(capability.windows.includes("live2d"));
  for (const permission of [
    "core:window:allow-available-monitors",
    "core:window:allow-current-monitor",
    "core:window:allow-outer-position",
    "core:window:allow-outer-size",
  ]) {
    assert.ok(capability.permissions.includes(permission), permission);
  }
  assert.equal(
    capability.permissions.includes("core:window:allow-set-position"),
    false,
  );
  assert.equal(
    capability.permissions.includes("core:window:allow-close"),
    false,
  );
  assert.equal(
    capability.permissions.includes("core:window:allow-set-size"),
    false,
  );
  const [portSource, nativeSource, mainSource] = await Promise.all([
    readFile(
      path.join(
        repositoryRoot,
        "apps/yichen-desktop-ui/src/platform/desktop-pet-window-port.ts",
      ),
      "utf8",
    ),
    readFile(
      path.join(repositoryRoot, "apps/yichen-desktop/src-tauri/src/live2d.rs"),
      "utf8",
    ),
    readFile(
      path.join(repositoryRoot, "apps/yichen-desktop/src-tauri/src/main.rs"),
      "utf8",
    ),
  ]);
  assert.match(portSource, /invoke\("live2d_window_set_position"/);
  assert.match(portSource, /sessionOwner:\s*identity\.sessionOwner/);
  assert.match(portSource, /runtimeGeneration:\s*identity\.generation/);
  assert.doesNotMatch(portSource, /currentWindow\.setPosition/);
  assert.match(nativeSource, /ensure_surface_runtime_current/);
  assert.match(nativeSource, /pub async fn live2d_window_set_position/);
  assert.match(nativeSource, /pub async fn live2d_window_set_input_region/);
  assert.match(
    nativeSource,
    /ensure_surface_runtime_current\(&session_owner,\s*runtime_generation\)/,
  );
  assert.match(mainSource, /live2d::live2d_window_set_position/);
});

test("production desktop entrypoint mounts the avatar surface and Live2D host owns the pet adapter", async () => {
  const repositoryRoot = path.resolve(process.cwd());
  const [mainSource, live2dHostSource, overlaySource, surfaceRootSource] =
    await Promise.all([
      readFile(
        path.join(repositoryRoot, "apps/yichen-desktop-ui/src/main.tsx"),
        "utf8",
      ),
      readFile(
        path.join(
          repositoryRoot,
          "apps/yichen-desktop-ui/src/modules/live2d/live2d-host.tsx",
        ),
        "utf8",
      ),
      readFile(
        path.join(
          repositoryRoot,
          "apps/yichen-desktop-ui/src/modules/ai-avatar/desktop-pet-overlay.tsx",
        ),
        "utf8",
      ),
      readFile(
        path.join(
          repositoryRoot,
          "apps/yichen-desktop-ui/src/modules/ai-avatar/ai-avatar-surface-root.tsx",
        ),
        "utf8",
      ),
    ]);
  assert.match(mainSource, /<AiAvatarSurfaceRoot\s*\/>/);
  assert.match(
    live2dHostSource,
    /desktop_pet:\s*createDesktopPetRendererAdapter\(/,
  );
  assert.match(
    live2dHostSource,
    /coordinator\.apply\(runtimeRequest\(payload\)\)/,
  );
  assert.match(live2dHostSource, /coordinator\.forceDisable\(payload\)/);
  assert.match(live2dHostSource, /DESKTOP_PET_SPEECH_GRACE_MS\s*=\s*650/);
  assert.match(mainSource, /AiAvatarSurfaceRoot/);
  assert.match(overlaySource, /addEventListener\("visibilitychange"/);
  assert.match(overlaySource, /instance\.forceStop\(\)/);
  assert.match(overlaySource, /state\.generation/);
  assert.match(overlaySource, /state\.sessionOwner/);
  assert.match(overlaySource, /instance\.forceStop\(\)/);
  assert.match(surfaceRootSource, /const closeDesktopPet = useCallback\(/);
  assert.match(
    surfaceRootSource,
    /unlisten = remove;[\s\S]{0,500}void announceLive2dReady\(\)/,
  );
  assert.match(
    surfaceRootSource,
    /key=\{desktopPetSurfaceRuntimeKey\(desktopPet\)\}/,
  );
});
