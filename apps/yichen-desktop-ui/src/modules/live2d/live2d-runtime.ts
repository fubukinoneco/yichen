import type {
  Live2dActivityCue,
  Live2dMotionGroup,
  Live2dMotionPort,
  Live2dSettings,
} from "./contracts.js";
import { live2dModelFitMultiplier, live2dRenderProfile } from "./layout.js";
import {
  HIYORI_MOTION_GROUPS,
  INSTALLED_HIYORI_MODEL_ID,
  isInstalledHiyoriEntry,
  legacyHiyoriMotionFile,
  resolveLive2dRuntimeModel,
} from "./model-catalog.js";
import { requireLive2dHardwareWebGlRendererIdentity } from "./webgl-renderer-identity.js";

const RENDERER_PATH = "live2d/mochi2d/mochi2d.min.js";
const FIXED_MOUTH_HOLD_MS = 1_200;
const FIXED_MOUTH_PREVIEW_MS = 500;
const MIB = 1024 * 1024;

// The pinned upstream browser bundle is served locally; this is the narrow
// subset of its 0.24 API used by the desktop renderer.
type MochiMotionGroup = Readonly<{
  group: string;
  entries: readonly Readonly<{ file: string }>[];
}>;
type MochiModel = Readonly<{
  canvas: { left: number; right: number; top: number; bottom: number };
  runtime: {
    settings: { motions: readonly MochiMotionGroup[] };
    preloadGroup(group: string): Promise<void>;
    setLiveLipSync(
      input: { next(dt: number): number } | null,
      mix: (level: number, current: number, id: string) => number,
    ): boolean;
  };
  startMotion(
    group: string,
    index: number,
    options: { priority: number; sound: boolean },
  ): Promise<object | false>;
  stopMotions(): void;
  stopLooking(): void;
  setEffect(name: "idle" | "look", on: boolean): void;
}>;
type MochiView = Readonly<{
  load(
    path: string,
    options: {
      files: { maxFileBytes: number; maxTotalBytes: number };
      textures: { maxSide: number; maxPixels: number; maxTotalPixels: number };
    },
  ): Promise<MochiModel>;
  advance(seconds: number): void;
  dispose(): void;
  setView(options: { zoom: number; x: number; y: number }): void;
  lookAt(clientX: number, clientY: number): void;
  hitTest(clientX: number, clientY: number): {
    areas: readonly unknown[];
    drawable: string | null;
  } | null;
}>;
type MochiModule = Readonly<{
  MOCHI2D_VERSION: string;
  MochiView: new (
    canvas: HTMLCanvasElement,
    options: {
      autoStart: false;
      autoResize: false;
      antialias: false;
      background: "transparent";
      look: "off";
      fit: 1;
    },
  ) => MochiView;
}>;

export const LIVE2D_EXPLICIT_MOTION_PRIORITY = 3;

export type Live2dCueMotion = Readonly<{
  group: Live2dMotionGroup;
  index: number;
  priority: number;
}>;

export type Live2dMotionPlayer = Readonly<{
  motion(group: Live2dMotionGroup, index: number, priority: number): Promise<boolean>;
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
  return player !== null && motion !== null && supportedGroups.has(motion.group)
    ? player.motion(motion.group, motion.index, motion.priority)
    : false;
}

export function resolveLive2dPackageMotion(
  groups: readonly MochiMotionGroup[],
  installedHiyori: boolean,
  group: Live2dMotionGroup,
  index: number,
): Readonly<{ group: string; index: number }> | null {
  if (!Number.isSafeInteger(index) || index < 0) return null;
  if (!installedHiyori) {
    return groups.find((entry) => entry.group === group)?.entries[index]
      ? { group, index }
      : null;
  }
  // The optional official download groups motions differently. Match each old
  // saved binding against the new manifest's actual file rather than its index.
  const oldFile = legacyHiyoriMotionFile(group, index);
  if (oldFile === null) return null;
  for (const candidate of groups) {
    const mapped = candidate.entries.findIndex(
      ({ file }) => file.split("/").at(-1)?.toLowerCase() === oldFile,
    );
    if (mapped >= 0) return { group: candidate.group, index: mapped };
  }
  return null;
}

export function resolveLive2dFixedMouthTarget(
  settings: Pick<Live2dSettings, "textLipSync" | "lipSyncStrength"> | null,
  previewUntilMs: number,
  replyUntilMs: number,
  nowMs: number,
): number | null {
  if (
    settings === null ||
    !settings.textLipSync ||
    !Number.isFinite(nowMs) ||
    nowMs >= Math.max(previewUntilMs, replyUntilMs)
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
  private readonly onFatalError: NonNullable<Live2dRuntimeOptions["onFatalError"]>;
  private view: MochiView | null = null;
  private gl: WebGL2RenderingContext | null = null;
  private canvas: HTMLCanvasElement | null = null;
  private model: MochiModel | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private removeCanvasListeners: (() => void) | null = null;
  private generation = 0;
  private fatalGeneration = -1;
  private motionRevision = 0;
  private settings: Live2dSettings | null = null;
  private installedHiyori = false;
  private mouthLevel = 0;
  private fixedMouthPreviewUntil = 0;
  private fixedMouthReplyUntil = 0;
  private lastReplyMotionAt = -Infinity;
  private presentationActive = true;
  private frame: number | null = null;
  private previousFrameAt: number | null = null;
  private nextFrameAt = 0;
  private maxFps = 20;
  private fitModel = () => {};

  constructor(options: Live2dRuntimeOptions = {}) {
    this.onFatalError = options.onFatalError ?? (() => undefined);
  }

  async mount(host: HTMLElement, settings: Live2dSettings): Promise<void> {
    this.destroy();
    const generation = this.generation;
    this.settings = settings;
    const runtimeModel = resolveLive2dRuntimeModel(settings.modelId, settings.runtimeModelPath);
    this.installedHiyori = runtimeModel.modelId === INSTALLED_HIYORI_MODEL_ID &&
      isInstalledHiyoriEntry(new URL(runtimeModel.modelPath).pathname);

    const assetUrl = new URL(RENDERER_PATH, document.baseURI).href;
    const mochi = (await import(assetUrl)) as MochiModule;
    if (generation !== this.generation) return;
    if (mochi.MOCHI2D_VERSION !== "0.24.1") {
      throw new Error("live2d.renderer_version_mismatch");
    }

    const canvas = document.createElement("canvas");
    canvas.setAttribute("aria-hidden", "true");
    this.canvas = canvas;
    host.appendChild(canvas);
    try {
      const gl = canvas.getContext("webgl2", {
        alpha: true,
        antialias: false,
        powerPreference: "low-power",
        premultipliedAlpha: true,
        preserveDrawingBuffer: false,
      });
      this.gl = gl;
      requireLive2dHardwareWebGlRendererIdentity(gl);
      const view = new mochi.MochiView(canvas, {
        autoStart: false, autoResize: false, antialias: false,
        background: "transparent", look: "off", fit: 1,
      });
      this.view = view;
      const lost = () => this.reportFatal(new Error("live2d.webgl_context_lost"), generation);
      const move = (event: PointerEvent) => {
        if (this.settings?.pointerTracking) view.lookAt(event.clientX, event.clientY);
      };
      const leave = () => this.model?.stopLooking();
      canvas.addEventListener("webglcontextlost", lost);
      canvas.addEventListener("pointermove", move);
      canvas.addEventListener("pointerleave", leave);
      this.removeCanvasListeners = () => {
        canvas.removeEventListener("webglcontextlost", lost);
        canvas.removeEventListener("pointermove", move);
        canvas.removeEventListener("pointerleave", leave);
      };

      const model = await view.load(runtimeModel.modelPath, {
        files: { maxFileBytes: 64 * MIB, maxTotalBytes: 192 * MIB },
        textures: { maxSide: 4_096, maxPixels: 16 * MIB, maxTotalPixels: 32 * MIB },
      });
      if (generation !== this.generation) return;
      if (this.fatalGeneration === generation) throw new Error("live2d.runtime_lost");
      this.model = model;
      model.runtime.setLiveLipSync(
        { next: () => this.mouthLevel },
        (level, current) => level > 0.01 ? level : current,
      );
      this.fitModel = () => {
        const width = Math.max(1, host.clientWidth);
        const height = Math.max(1, host.clientHeight);
        const { resolution, maxFps } = live2dRenderProfile(
          this.settings?.quality ?? settings.quality,
          window.devicePixelRatio,
          width,
          height,
        );
        this.maxFps = maxFps;
        const physicalWidth = Math.max(1, Math.floor(width * resolution));
        const physicalHeight = Math.max(1, Math.floor(height * resolution));
        if (canvas.width !== physicalWidth) canvas.width = physicalWidth;
        if (canvas.height !== physicalHeight) canvas.height = physicalHeight;
        const zoom = live2dModelFitMultiplier(this.settings?.scale ?? settings.scale, width, height);
        const naturalHeight = model.canvas.top - model.canvas.bottom;
        const fittedPixelsPerUnit = Math.min(
          canvas.width / (model.canvas.right - model.canvas.left),
          canvas.height / naturalHeight,
        ) * zoom;
        const y = naturalHeight / 2 - canvas.height / (2 * fittedPixelsPerUnit);
        view.setView({ zoom, x: 0, y });
      };
      this.resizeObserver = new ResizeObserver(this.fitModel);
      this.resizeObserver.observe(host);
      this.applySettings(this.settings ?? settings);
      if (!this.settings?.idleMotion) model.stopMotions();
      // A ready handshake requires an actual rendered model frame.
      if (!this.renderOnce()) throw new Error("live2d.initial_frame_failed");
      this.setPresentationActive(this.presentationActive);
    } catch (error) {
      if (generation !== this.generation) return;
      this.destroy();
      throw error;
    }
  }

  renderOnce(): boolean {
    return this.renderFrame(0);
  }

  /** Parks visual work without destroying the module-owned model or settings. */
  setPresentationActive(active: boolean): void {
    this.presentationActive = active;
    if (active) this.scheduleFrame();
    else this.cancelFrame();
  }

  private scheduleFrame(): void {
    if (
      !this.presentationActive || this.model === null || this.frame !== null ||
      this.generation === this.fatalGeneration
    ) return;
    this.frame = requestAnimationFrame((now) => {
      this.frame = null;
      const previous = this.previousFrameAt;
      if (previous === null || now + 0.5 >= this.nextFrameAt) {
        const seconds = previous === null ? 0 : Math.min(0.1, (now - previous) / 1000);
        const interval = 1000 / this.maxFps;
        this.previousFrameAt = now;
        this.nextFrameAt = previous === null
          ? now + interval
          : Math.max(now - interval, this.nextFrameAt) + interval;
        this.renderFrame(seconds);
      }
      this.scheduleFrame();
    });
  }

  private cancelFrame(): void {
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.frame = null;
    this.previousFrameAt = null;
  }

  private renderFrame(seconds: number): boolean {
    if (this.view === null || this.model === null || this.generation === this.fatalGeneration) {
      return false;
    }
    try {
      if (this.gl?.isContextLost() !== false) throw new Error("live2d.webgl_context_lost");
      const target = resolveLive2dFixedMouthTarget(
        this.settings, this.fixedMouthPreviewUntil, this.fixedMouthReplyUntil, performance.now(),
      ) ?? 0;
      this.mouthLevel += (target - this.mouthLevel) * 0.32;
      if (target === 0 && this.mouthLevel <= 0.01) this.mouthLevel = 0;
      this.view.advance(seconds);
      return true;
    } catch (error) {
      this.reportFatal(error, this.generation);
      return false;
    }
  }

  applySettings(settings: Live2dSettings): void {
    const previous = this.settings;
    if (previous !== null && (previous.runtimeSessionOwner !== settings.runtimeSessionOwner
      || previous.runtimeGeneration !== settings.runtimeGeneration)) this.fixedMouthPreviewUntil = 0;
    this.settings = settings;
    const model = this.model;
    if (model !== null) {
      model.setEffect("idle", settings.idleMotion);
      model.setEffect("look", settings.pointerTracking);
      if (previous?.idleMotion && !settings.idleMotion) {
        this.motionRevision += 1;
        model.stopMotions();
      }
    }
    this.fitModel();
  }

  async play(group: Live2dMotionGroup, index = 0): Promise<void> {
    const model = this.model;
    if (model === null) return;
    const motion = resolveLive2dPackageMotion(model.runtime.settings.motions, this.installedHiyori, group, index);
    if (motion === null) return;
    const revision = ++this.motionRevision;
    await model.runtime.preloadGroup(motion.group);
    if (this.model !== model || revision !== this.motionRevision) return;
    await model.startMotion(motion.group, motion.index, {
      priority: LIVE2D_EXPLICIT_MOTION_PRIORITY,
      sound: false,
    });
  }

  async performCue(cue: Live2dActivityCue, text = ""): Promise<void> {
    const settings = this.settings;
    if (settings === null) return;
    void text;
    const motion = resolveLive2dCueMotion(settings, cue);
    if (motion !== null) await this.play(motion.group, motion.index);
  }

  async clearActivityCue(): Promise<void> {
    this.motionRevision += 1;
    this.model?.stopMotions();
  }

  isModelHit(clientX: number, clientY: number): boolean {
    const bounds = this.canvas?.getBoundingClientRect();
    if (
      bounds === undefined || bounds.width <= 0 || bounds.height <= 0 ||
      clientX < bounds.left || clientX > bounds.right ||
      clientY < bounds.top || clientY > bounds.bottom
    ) return false;
    const hit = this.view?.hitTest(clientX, clientY);
    return hit != null && (hit.areas.length > 0 || hit.drawable !== null);
  }

  async respond(text: string, animate = true): Promise<void> {
    const settings = this.settings;
    if (settings === null) return;
    const now = performance.now();
    if (settings.textLipSync) this.fixedMouthReplyUntil = now + FIXED_MOUTH_HOLD_MS;
    if (animate && now - this.lastReplyMotionAt > 1_800) {
      this.lastReplyMotionAt = now;
      await this.performCue("reply", text);
    }
  }

  setFixedMouth(open: boolean): void {
    this.fixedMouthPreviewUntil = open ? performance.now() + FIXED_MOUTH_PREVIEW_MS : 0;
  }

  reset(): void {
    this.fixedMouthPreviewUntil = 0;
    this.fixedMouthReplyUntil = 0;
  }

  destroy(): void {
    this.generation += 1;
    this.motionRevision += 1;
    this.cancelFrame();
    this.resizeObserver?.disconnect();
    this.removeCanvasListeners?.();
    this.view?.dispose();
    this.gl?.getExtension("WEBGL_lose_context")?.loseContext();
    this.canvas?.remove();
    this.resizeObserver = null;
    this.removeCanvasListeners = null;
    this.view = null;
    this.gl = null;
    this.canvas = null;
    this.model = null;
    this.settings = null;
    this.fitModel = () => {};
    this.lastReplyMotionAt = -Infinity;
    this.mouthLevel = 0;
    this.reset();
  }

  private reportFatal(error: unknown, generation: number): void {
    if (generation !== this.generation || this.fatalGeneration === generation || this.settings === null) {
      return;
    }
    this.fatalGeneration = generation;
    this.cancelFrame();
    this.onFatalError(error, {
      sessionOwner: this.settings.runtimeSessionOwner ?? "",
      generation: this.settings.runtimeGeneration,
    });
  }
}
