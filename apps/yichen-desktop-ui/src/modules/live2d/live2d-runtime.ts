import type { Application as PixiApplication } from "pixi.js";
import type {
  Live2DModel as Live2DModelType,
  MotionPriority,
} from "pixi-live2d-display/cubism4";
import { resolveHiyoriMotion } from "./action-catalog.js";
import type {
  Live2dActivityCue,
  Live2dMotionGroup,
  Live2dMotionPort,
  Live2dSettings,
} from "./contracts.js";
import { live2dModelFitMultiplier, live2dRenderProfile } from "./layout.js";
import {
  HIYORI_MOTION_GROUPS,
  resolveLive2dRuntimeModel,
} from "./model-catalog.js";
import { requireLive2dHardwareWebGlRendererIdentity } from "./webgl-renderer-identity.js";

declare global {
  interface Window {
    PIXI?: typeof import("pixi.js");
  }
}

type CubismParameterModel = {
  setParameterValueById(id: string, value: number, weight?: number): void;
};

type CubismInternalModel = {
  coreModel: CubismParameterModel;
  motionManager: {
    stopAllMotions(): void;
    state: {
      setReservedIdle(
        group: string | undefined,
        index: number | undefined,
      ): void;
    };
  };
  on(event: "beforeModelUpdate", handler: () => void): void;
  off(event: "beforeModelUpdate", handler: () => void): void;
};

type CubismCoreModel = {
  drawables: { renderOrders?: Int32Array };
  renderOrders?: Int32Array;
  offscreens?: { count: number };
  release(): void;
};

type CubismCoreRuntime = {
  Model: {
    fromMoc(moc: unknown): CubismCoreModel | null;
  };
};

const CORE_PATH = "live2d/vendor/live2dcubismcore.min.js";
let coreLoadPromise: Promise<void> | null = null;
let uniformSyncInstalled = false;
let cubism5CoreCompatibilityInstalled = false;

export function adaptCubism5CoreModelForPixi(
  model: CubismCoreModel,
): CubismCoreModel {
  if (model.drawables.renderOrders !== undefined) return model;
  if ((model.offscreens?.count ?? 0) > 0) {
    model.release();
    throw new Error("live2d.cubism_offscreen_rendering_unsupported");
  }
  if (model.renderOrders === undefined) {
    model.release();
    throw new Error("live2d.cubism_render_orders_missing");
  }
  Object.defineProperty(model.drawables, "renderOrders", {
    configurable: true,
    enumerable: true,
    value: model.renderOrders,
  });
  return model;
}

/**
 * Hiyori's bundled motions all loop. Explicit activity changes therefore use
 * FORCE so a thinking loop cannot reserve the player and block tool/reply cues.
 */
export const LIVE2D_EXPLICIT_MOTION_PRIORITY = 3 as MotionPriority;

export type Live2dCueMotion = Readonly<{
  group: Live2dMotionGroup;
  index: number;
  priority: MotionPriority;
}>;

export type Live2dMotionPlayer = Readonly<{
  motion(
    group: Live2dMotionGroup,
    index: number,
    priority: MotionPriority,
  ): Promise<boolean>;
}>;

const ALL_LIVE2D_MOTION_GROUPS: ReadonlySet<Live2dMotionGroup> = new Set(
  HIYORI_MOTION_GROUPS,
);

export function resolveLive2dCueMotion(
  settings: Live2dSettings,
  cue: Live2dActivityCue,
): Live2dCueMotion | null {
  const binding = settings.activityBindings[cue];
  if (
    binding.motionGroup === "none" ||
    (cue === "reply" && !settings.replyMotion)
  ) {
    return null;
  }
  return {
    group: binding.motionGroup,
    index: binding.motionIndex,
    priority: LIVE2D_EXPLICIT_MOTION_PRIORITY,
  };
}

export async function playLive2dCueMotion(
  player: Live2dMotionPlayer | null,
  settings: Live2dSettings,
  cue: Live2dActivityCue,
  supportedGroups: ReadonlySet<Live2dMotionGroup> = ALL_LIVE2D_MOTION_GROUPS,
): Promise<boolean> {
  const motion = resolveLive2dCueMotion(settings, cue);
  if (
    player === null ||
    motion === null ||
    !supportedGroups.has(motion.group)
  ) {
    return false;
  }
  await player.motion(motion.group, motion.index, motion.priority);
  return true;
}

function assetUrl(relativePath: string): string {
  return new URL(relativePath, document.baseURI).href;
}

const FIXED_MOUTH_HOLD_MS = 1_200;

export function resolveLive2dFixedMouthTarget(
  settings: Pick<Live2dSettings, "textLipSync" | "lipSyncStrength"> | null,
  manuallyOpen: boolean,
  openUntilMs: number,
  nowMs: number,
): number | null {
  if (
    settings === null ||
    !settings.textLipSync ||
    !Number.isFinite(nowMs) ||
    (!manuallyOpen && nowMs >= openUntilMs)
  ) {
    return null;
  }
  return Math.max(0, Math.min(1, settings.lipSyncStrength));
}

export type Live2dRuntimeIdentity = Readonly<{
  sessionOwner: string;
  generation: number;
}>;

export type Live2dRuntimeOptions = Readonly<{
  onFatalError?: (error: unknown, identity: Live2dRuntimeIdentity) => void;
}>;

export class Live2dRuntime implements Live2dMotionPort {
  private readonly onFatalError: (
    error: unknown,
    identity: Live2dRuntimeIdentity,
  ) => void;
  private app: PixiApplication | null = null;
  private canvas: HTMLCanvasElement | null = null;
  private contextLostHandler: ((event: Event) => void) | null = null;
  private fatalGeneration = 0;
  private model: Live2DModelType | null = null;
  private internalModel: CubismInternalModel | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private generation = 0;
  private settings: Live2dSettings | null = null;
  private motionGroups: ReadonlySet<Live2dMotionGroup> = new Set();
  private mouthLevel = 0;
  private fixedMouthOpen = false;
  private fixedMouthUntil = 0;
  private actionResetTimer: number | null = null;
  private actionGeneration = 0;
  private lastReplyMotionAt = 0;
  private presentationActive = true;
  private applyParameters = () => undefined;
  private fitModel: () => void = () => undefined;

  constructor(options: Live2dRuntimeOptions = {}) {
    this.onFatalError = options.onFatalError ?? (() => undefined);
  }

  async mount(host: HTMLElement, settings: Live2dSettings): Promise<void> {
    this.destroy();
    const generation = ++this.generation;
    this.settings = settings;
    const runtimeModel = resolveLive2dRuntimeModel(
      settings.modelId,
      settings.runtimeModelPath,
    );
    this.motionGroups = new Set(runtimeModel.motionGroups);
    const pixi = await import("pixi.js");
    const { install: installCspSafeUniformSync } = await import(
      "@pixi/unsafe-eval"
    );
    if (!uniformSyncInstalled) {
      installCspSafeUniformSync({ ShaderSystem: pixi.ShaderSystem });
      uniformSyncInstalled = true;
    }
    window.PIXI = pixi;
    await loadCore();
    if (generation !== this.generation) return;

    const { Live2DModel } = await import("pixi-live2d-display/cubism4");
    const initialWidth = Math.max(1, host.clientWidth);
    const initialHeight = Math.max(1, host.clientHeight);
    const profile = live2dRenderProfile(
      settings.quality,
      window.devicePixelRatio,
      initialWidth,
      initialHeight,
    );
    const app = new pixi.Application({
      width: initialWidth,
      height: initialHeight,
      backgroundAlpha: 0,
      antialias: false,
      autoStart: false,
      autoDensity: false,
      resolution: profile.resolution,
      powerPreference: "low-power",
      preserveDrawingBuffer: false,
      sharedTicker: false,
    });
    app.ticker.maxFPS = profile.maxFps;
    const canvas = app.view as HTMLCanvasElement;
    canvas.setAttribute("aria-hidden", "true");
    // Own the Pixi application before model loading so cleanup can stop its
    // ticker and release WebGL even while the model promise is pending.
    this.app = app;
    try {
      requireLive2dHardwareWebGlRendererIdentity(
        (
          app.renderer as unknown as {
            gl?: WebGLRenderingContext | WebGL2RenderingContext;
          }
        ).gl,
      );
    } catch (error) {
      if (this.app === app) this.destroy();
      throw error;
    }
    host.appendChild(canvas);
    const contextLostHandler = (event: Event) => {
      event.preventDefault();
      this.reportFatal(
        new Error("live2d.webgl_context_lost"),
        generation,
        settings,
      );
    };
    canvas.addEventListener("webglcontextlost", contextLostHandler);
    this.canvas = canvas;
    this.contextLostHandler = contextLostHandler;

    let model: Live2DModelType;
    try {
      const idleMotionGroup =
        settings.idleMotion && this.motionGroups.has("Idle")
          ? "Idle"
          : "__YichenIdleDisabled";
      model = await Live2DModel.from(assetUrl(runtimeModel.modelPath), {
        autoInteract: settings.pointerTracking,
        autoUpdate: false,
        idleMotionGroup,
      });
    } catch (error) {
      if (this.app === app) this.destroy();
      throw error;
    }
    if (generation !== this.generation) {
      // A newer mount may be loading the same cached textures. Destroy only
      // this stale display tree; the active runtime owns shared asset cleanup.
      model.destroy({ children: true, texture: false, baseTexture: false });
      return;
    }
    if (this.fatalGeneration === generation) {
      model.destroy({ children: true, texture: true, baseTexture: true });
      if (this.app === app) this.destroy();
      throw new Error("live2d.runtime_lost");
    }

    this.model = model;

    const naturalWidth = model.width;
    const naturalHeight = model.height;
    const fit = () => {
      if (this.app !== app || this.model !== model) return;
      if (host.clientWidth === 0 || host.clientHeight === 0) return;
      const scale =
        Math.min(
          host.clientWidth / naturalWidth,
          host.clientHeight / naturalHeight,
        ) *
        live2dModelFitMultiplier(
          this.settings?.scale ?? settings.scale,
          host.clientWidth,
          host.clientHeight,
        );
      model.scale.set(scale);
      model.anchor.set(0.5, 1);
      model.position.set(host.clientWidth / 2, host.clientHeight);
    };

    const syncViewport = () => {
      if (this.app !== app || this.model !== model) return;
      const width = Math.max(1, host.clientWidth);
      const height = Math.max(1, host.clientHeight);
      const nextProfile = live2dRenderProfile(
        this.settings?.quality ?? settings.quality,
        window.devicePixelRatio,
        width,
        height,
      );
      app.ticker.maxFPS = nextProfile.maxFps;
      if (Math.abs(app.renderer.resolution - nextProfile.resolution) > 0.001) {
        app.renderer.resolution = nextProfile.resolution;
      }
      app.renderer.resize(width, height);
      fit();
    };

    const internalModel = model.internalModel as unknown as CubismInternalModel;
    if (!settings.idleMotion || !this.motionGroups.has("Idle")) {
      // pixi-live2d-display requests its idle group on every update when none
      // is reserved. Keep a sentinel reservation to avoid a rejected promise
      // allocation every frame while idle animation is disabled.
      internalModel.motionManager.state.setReservedIdle(
        "__YichenIdleDisabled",
        0,
      );
    }
    this.applyParameters = () => {
      if (this.mouthLevel > 0.01) {
        internalModel.coreModel.setParameterValueById(
          "ParamMouthOpenY",
          this.mouthLevel,
          1,
        );
      }
    };
    internalModel.on("beforeModelUpdate", this.applyParameters);
    app.ticker.remove(app.render, app);
    app.ticker.add(() => {
      try {
        const now = performance.now();
        const target =
          resolveLive2dFixedMouthTarget(
            this.settings,
            this.fixedMouthOpen,
            this.fixedMouthUntil,
            now,
          ) ?? 0;
        this.mouthLevel += (target - this.mouthLevel) * 0.32;
        if (target === 0 && this.mouthLevel <= 0.01) this.mouthLevel = 0;
        model.update(app.ticker.elapsedMS);
        app.render();
      } catch (error) {
        this.reportFatal(error, generation, settings);
      }
    });
    app.stage.addChild(model);
    const resizeObserver = new ResizeObserver(syncViewport);
    resizeObserver.observe(host);
    syncViewport();

    this.internalModel = internalModel;
    this.resizeObserver = resizeObserver;
    this.fitModel = syncViewport;
    const currentSettings = this.settings ?? settings;
    model.autoInteract = currentSettings.pointerTracking;
    // A successful mount means one real model frame reached the renderer.
    // This makes the coordinator's ready handshake stronger than "assets loaded".
    if (!this.renderOnce()) {
      throw new Error("live2d.initial_frame_failed");
    }
    this.setPresentationActive(this.presentationActive);
  }

  renderOnce(): boolean {
    if (this.app === null || this.model === null) return false;
    try {
      this.model.update(0);
      this.app.render();
      return true;
    } catch (error) {
      const settings = this.settings;
      if (settings !== null) {
        this.reportFatal(error, this.generation, settings);
      }
      return false;
    }
  }

  /** Parks visual work without destroying the module-owned model or settings. */
  setPresentationActive(active: boolean): void {
    this.presentationActive = active;
    if (active) this.app?.ticker.start();
    else this.app?.ticker.stop();
  }

  applySettings(settings: Live2dSettings): void {
    this.settings = settings;
    if (this.model !== null) {
      this.model.autoInteract = settings.pointerTracking;
    }
    this.fitModel();
  }

  async play(group: Live2dMotionGroup, index?: number): Promise<void> {
    const model = this.model;
    const resolvedIndex = index ?? 0;
    const action = resolveHiyoriMotion(group, resolvedIndex);
    if (model === null || action === null || !this.motionGroups.has(group)) {
      return;
    }
    this.cancelActionReset();
    const actionGeneration = ++this.actionGeneration;
    this.actionResetTimer = window.setTimeout(() => {
      this.actionResetTimer = null;
      if (actionGeneration !== this.actionGeneration || this.model !== model) {
        return;
      }
      if (this.settings?.idleMotion) {
        void model
          .motion("Idle", 0, LIVE2D_EXPLICIT_MOTION_PRIORITY)
          .catch((error: unknown) => {
            console.error("[YICHEN-LIVE2D-ACTION-RESET-FAILED]", error);
          });
      } else {
        this.internalModel?.motionManager.stopAllMotions();
      }
    }, action.durationMs);
    try {
      await model.motion(group, resolvedIndex, LIVE2D_EXPLICIT_MOTION_PRIORITY);
    } catch (error) {
      if (actionGeneration === this.actionGeneration) {
        this.cancelActionReset();
      }
      throw error;
    }
  }

  async performCue(cue: Live2dActivityCue, text = ""): Promise<void> {
    const settings = this.settings;
    if (settings === null) return;
    void text;
    const motion = resolveLive2dCueMotion(settings, cue);
    if (motion !== null) await this.play(motion.group, motion.index);
  }

  async clearActivityCue(): Promise<void> {
    if (this.settings?.idleMotion) await this.play("Idle", 0);
    else {
      this.cancelActionReset();
      this.internalModel?.motionManager.stopAllMotions();
    }
  }

  /** Uses declared hit-area drawable bounds, not opacity or polygon hit-testing. */
  isModelHit(clientX: number, clientY: number): boolean {
    const app = this.app;
    const model = this.model;
    if (app === null || model === null) return false;
    const canvas = app.view as HTMLCanvasElement;
    const bounds = canvas.getBoundingClientRect();
    if (
      bounds.width <= 0 ||
      bounds.height <= 0 ||
      clientX < bounds.left ||
      clientX > bounds.right ||
      clientY < bounds.top ||
      clientY > bounds.bottom
    ) {
      return false;
    }
    const x =
      ((clientX - bounds.left) / bounds.width) * app.renderer.screen.width;
    const y =
      ((clientY - bounds.top) / bounds.height) * app.renderer.screen.height;
    return model.hitTest(x, y).length > 0;
  }

  async respond(text: string, animate = true): Promise<void> {
    const settings = this.settings;
    if (settings === null) return;
    const now = performance.now();
    if (settings.textLipSync) {
      this.fixedMouthUntil = now + FIXED_MOUTH_HOLD_MS;
    }
    if (animate) {
      if (now - this.lastReplyMotionAt > 1_800) {
        this.lastReplyMotionAt = now;
        await this.performCue("reply", text);
      }
    }
  }

  setFixedMouth(open: boolean): void {
    this.fixedMouthOpen = open;
  }

  reset(): void {
    this.fixedMouthOpen = false;
    this.fixedMouthUntil = 0;
  }

  destroy(): void {
    if (this.canvas !== null && this.contextLostHandler !== null) {
      this.canvas.removeEventListener(
        "webglcontextlost",
        this.contextLostHandler,
      );
    }
    this.canvas = null;
    this.contextLostHandler = null;
    this.generation += 1;
    this.cancelActionReset();
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    if (this.internalModel !== null) {
      this.internalModel.off("beforeModelUpdate", this.applyParameters);
    }
    const app = this.app;
    const model = this.model;
    if (app !== null && model !== null) app.stage.removeChild(model);
    model?.destroy({ children: true, texture: true, baseTexture: true });
    const gl = (app?.renderer as unknown as { gl?: WebGLRenderingContext })?.gl;
    app?.ticker.stop();
    app?.destroy(true, { children: true, texture: true, baseTexture: true });
    gl?.getExtension("WEBGL_lose_context")?.loseContext();
    this.model = null;
    this.app = null;
    this.internalModel = null;
    this.settings = null;
    this.motionGroups = new Set();
    this.fitModel = () => undefined;
    this.applyParameters = () => undefined;
    this.lastReplyMotionAt = 0;
    this.mouthLevel = 0;
    this.reset();
  }

  private reportFatal(
    error: unknown,
    generation: number,
    settings: Live2dSettings,
  ): void {
    if (generation !== this.generation || this.fatalGeneration === generation) {
      return;
    }
    this.fatalGeneration = generation;
    this.app?.ticker.stop();
    this.onFatalError(error, {
      sessionOwner: settings.runtimeSessionOwner ?? "",
      generation: settings.runtimeGeneration,
    });
  }

  private cancelActionReset(): void {
    this.actionGeneration += 1;
    if (this.actionResetTimer !== null) {
      clearTimeout(this.actionResetTimer);
      this.actionResetTimer = null;
    }
  }
}

async function loadCore(): Promise<void> {
  const target = window as unknown as { Live2DCubismCore?: CubismCoreRuntime };
  if (target.Live2DCubismCore === undefined) {
    coreLoadPromise ??= new Promise<void>((resolve, reject) => {
      const existing = document.querySelector<HTMLScriptElement>(
        "script[data-yichen-live2d-core]",
      );
      const script = existing ?? document.createElement("script");
      const loaded = () => resolve();
      const failed = () => {
        coreLoadPromise = null;
        script.remove();
        reject(new Error("live2d.cubism_core_load_failed"));
      };
      script.addEventListener("load", loaded, { once: true });
      script.addEventListener("error", failed, { once: true });
      if (existing === null) {
        script.dataset.yichenLive2dCore = "true";
        script.src = assetUrl(CORE_PATH);
        document.head.appendChild(script);
      }
    });
    await coreLoadPromise;
  }
  installCubism5CoreCompatibility(target.Live2DCubismCore);
}

function installCubism5CoreCompatibility(
  core: CubismCoreRuntime | undefined,
): void {
  if (core === undefined || cubism5CoreCompatibilityInstalled) return;
  const originalFromMoc = core.Model.fromMoc;
  core.Model.fromMoc = function fromMoc(moc: unknown) {
    const model = originalFromMoc.call(core.Model, moc);
    return model === null ? null : adaptCubism5CoreModelForPixi(model);
  };
  cubism5CoreCompatibilityInstalled = true;
}
