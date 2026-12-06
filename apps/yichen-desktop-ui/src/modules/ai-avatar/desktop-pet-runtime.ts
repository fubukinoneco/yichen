import type { AiAvatarDesktopPetSettings } from "./contracts.js";
import { reportDesktopPetError } from "./desktop-pet-diagnostics.js";
import {
  DesktopPetMotionEngine,
  type DesktopPetPoint,
  type DesktopPetVelocity,
  type DesktopPetWindowEnvironment,
} from "./desktop-pet-engine.js";
import {
  CODEX_PET_ATLAS_HEIGHT,
  CODEX_PET_ATLAS_WIDTH,
  CODEX_PET_CELL_HEIGHT,
  CODEX_PET_CELL_WIDTH,
  CODEX_PET_WEBP_SPRITESHEET_FILE,
  type DesktopPetActionCue,
  resolveDesktopPetAction,
} from "./desktop-pet-pack.js";
import {
  type DesktopPetFrameRateTier,
  resolveDesktopPetFrameIntervalMs,
} from "./performance-policy.js";

export const DEFAULT_DESKTOP_PET_PACK_BASE_URL =
  "desktop-pet/xiaochen/default/" as const;

const ENVIRONMENT_REFRESH_MS = 1_000;
const DRAG_SAMPLE_INTERVAL_MS = 80;
const MAX_DRAG_SAMPLES = 8;
const MAX_CONSECUTIVE_MOVE_FAILURES = 3;
const ACTIVE_DESKTOP_PET_CUES: ReadonlySet<DesktopPetActionCue> = new Set([
  "wait",
  "review",
  "roam-left",
  "roam-right",
]);

export type DesktopPetWindowPort = Readonly<{
  captureEnvironment: () => Promise<DesktopPetWindowEnvironment>;
  capturePosition?: () => Promise<DesktopPetPoint>;
  moveTo: (position: DesktopPetPoint) => Promise<void>;
  startNativeDrag: () => Promise<void>;
}>;

export type DesktopPetDragSample = Readonly<{
  at: number;
  position: DesktopPetPoint;
}>;

export function resolveDesktopPetReleaseVelocity(
  samples: readonly DesktopPetDragSample[],
): DesktopPetVelocity {
  const valid = samples
    .filter(
      (sample) =>
        Number.isFinite(sample.at) &&
        Number.isFinite(sample.position.x) &&
        Number.isFinite(sample.position.y),
    )
    .slice(-MAX_DRAG_SAMPLES);
  const end = valid.at(-1);
  if (end === undefined) return { x: 0, y: 0 };
  const start =
    [...valid]
      .reverse()
      .find(
        (sample) =>
          sample !== end &&
          end.at - sample.at >= 40 &&
          end.at - sample.at <= 400,
      ) ??
    valid[0] ??
    end;
  const seconds = Math.max(0.04, (end.at - start.at) / 1_000);
  return {
    x: (end.position.x - start.position.x) / seconds,
    y: (end.position.y - start.position.y) / seconds,
  };
}

export type DesktopPetRuntimeDiagnostics = Readonly<{
  mounted: boolean;
  presentationActive: boolean;
  timerActive: boolean;
  movePending: boolean;
  dragPending: boolean;
  renderedFrames: number;
  moveRequests: number;
  droppedMoveRequests: number;
  consecutiveMoveFailures: number;
}>;

export type DesktopPetInputBounds = Readonly<{
  x: number;
  y: number;
  width: number;
  height: number;
}>;

export type DesktopPetRuntimeOptions = Readonly<{
  packBaseUrl?: string;
  random?: () => number;
  now?: () => number;
  onError?: (error: unknown) => void;
  onRuntimeLost?: (error: unknown) => void;
  onInputBoundsChanged?: () => void;
}>;

export function desktopPetFrameRateTier(
  cue: DesktopPetActionCue,
): DesktopPetFrameRateTier {
  if (cue === "idle") return "idle";
  return ACTIVE_DESKTOP_PET_CUES.has(cue) ? "active" : "interactive";
}

export function resolveDesktopPetTickIntervalMs(
  cue: DesktopPetActionCue,
): number {
  return resolveDesktopPetFrameIntervalMs(desktopPetFrameRateTier(cue));
}

export function resolveDesktopPetRenderColumn(
  cue: DesktopPetActionCue,
  animatedColumnIndex: number,
  fixedMouthAnimation: boolean,
): number {
  const action = resolveDesktopPetAction(cue);
  if (fixedMouthAnimation && action?.mouthMode === "fixed-open") {
    return Math.min(1, action.usedColumns - 1);
  }
  return animatedColumnIndex;
}

export function normalizeDesktopPetRuntimeScale(scale: number): number {
  return Number.isFinite(scale) ? Math.max(0.5, Math.min(2.25, scale)) : 1;
}

export function resolveDesktopPetOpaqueBounds(
  pixels: Uint8ClampedArray,
  width: number,
  height: number,
): DesktopPetInputBounds | null {
  if (
    !Number.isSafeInteger(width) ||
    !Number.isSafeInteger(height) ||
    width <= 0 ||
    height <= 0 ||
    pixels.length < width * height * 4
  ) {
    return null;
  }
  let left = width;
  let top = height;
  let right = -1;
  let bottom = -1;
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      if ((pixels[(y * width + x) * 4 + 3] ?? 0) <= 8) continue;
      left = Math.min(left, x);
      top = Math.min(top, y);
      right = Math.max(right, x);
      bottom = Math.max(bottom, y);
    }
  }
  return right < left || bottom < top
    ? null
    : {
        x: left,
        y: top,
        width: right - left + 1,
        height: bottom - top + 1,
      };
}

function assetUrl(relativePath: string): string {
  return new URL(relativePath, document.baseURI).href;
}

function abortedError(): Error {
  return new Error("desktop_pet.runtime_aborted");
}

function signalPromise(signal: AbortSignal): Promise<never> {
  return new Promise((_, reject) => {
    if (signal.aborted) {
      reject(abortedError());
      return;
    }
    signal.addEventListener("abort", () => reject(abortedError()), {
      once: true,
    });
  });
}

async function loadImage(
  url: string,
  signal: AbortSignal,
): Promise<HTMLImageElement> {
  const image = new Image();
  image.decoding = "async";
  image.crossOrigin = "anonymous";
  let removeListeners = () => undefined;
  const loaded = new Promise<void>((resolve, reject) => {
    const onLoad = () => resolve();
    const onError = () =>
      reject(new Error("desktop_pet.spritesheet_load_failed"));
    image.addEventListener("load", onLoad, { once: true });
    image.addEventListener("error", onError, { once: true });
    removeListeners = () => {
      image.removeEventListener("load", onLoad);
      image.removeEventListener("error", onError);
    };
  });
  image.src = url;
  try {
    await Promise.race([
      image.decode().catch((decodeError: unknown) => {
        reportDesktopPetError("spritesheet-decode-fallback", decodeError);
        return loaded;
      }),
      signalPromise(signal),
    ]);
  } catch (error) {
    image.src = "";
    throw error;
  } finally {
    removeListeners();
  }
  if (
    image.naturalWidth !== CODEX_PET_ATLAS_WIDTH ||
    image.naturalHeight !== CODEX_PET_ATLAS_HEIGHT
  ) {
    image.src = "";
    throw new Error("desktop_pet.spritesheet_dimensions_invalid");
  }
  return image;
}

async function loadSpritesheet(
  packBaseUrl: string,
  signal: AbortSignal,
): Promise<HTMLImageElement> {
  const baseUrl = assetUrl(
    packBaseUrl.endsWith("/") ? packBaseUrl : `${packBaseUrl}/`,
  );
  return loadImage(
    new URL(CODEX_PET_WEBP_SPRITESHEET_FILE, baseUrl).href,
    signal,
  );
}

export class DesktopPetRuntime {
  readonly #windowPort: DesktopPetWindowPort;
  readonly #packBaseUrl: string;
  readonly #random: () => number;
  readonly #now: () => number;
  readonly #onError: (error: unknown) => void;
  readonly #onRuntimeLost: (error: unknown) => void;
  readonly #onInputBoundsChanged: () => void;
  #generation = 0;
  #canvas: HTMLCanvasElement | null = null;
  #context: CanvasRenderingContext2D | null = null;
  #image: HTMLImageElement | null = null;
  #engine: DesktopPetMotionEngine | null = null;
  #settings: AiAvatarDesktopPetSettings | null = null;
  #abortController: AbortController | null = null;
  #timer: ReturnType<typeof setTimeout> | null = null;
  #environment: DesktopPetWindowEnvironment | null = null;
  #environmentRefreshAt = 0;
  #environmentPending = false;
  #movePending = false;
  #dragPending = false;
  #dragSampleTimer: ReturnType<typeof setInterval> | null = null;
  #presentationActive = true;
  #renderedFrameKey = "";
  #renderedFrames = 0;
  #moveRequests = 0;
  #droppedMoveRequests = 0;
  #consecutiveMoveFailures = 0;
  #consecutiveEnvironmentFailures = 0;
  #lastCue: DesktopPetActionCue = "idle";
  #inputBounds: DesktopPetInputBounds | null = null;
  #inputBoundsReadFailed = false;
  #pointerDown = (event: PointerEvent) => {
    if (
      event.button !== 0 ||
      this.#settings?.mouseGrab !== true ||
      !this.isModelHit(event.clientX, event.clientY)
    ) {
      return;
    }
    event.preventDefault();
    this.#startNativeDrag();
  };

  constructor(
    windowPort: DesktopPetWindowPort,
    options: DesktopPetRuntimeOptions = {},
  ) {
    this.#windowPort = windowPort;
    this.#packBaseUrl =
      options.packBaseUrl ?? DEFAULT_DESKTOP_PET_PACK_BASE_URL;
    this.#random = options.random ?? Math.random;
    this.#now = options.now ?? (() => performance.now());
    this.#onError =
      options.onError ?? ((error) => reportDesktopPetError("runtime", error));
    this.#onRuntimeLost =
      options.onRuntimeLost ??
      ((error) => reportDesktopPetError("runtime-fatal", error));
    this.#onInputBoundsChanged =
      options.onInputBoundsChanged ?? (() => undefined);
  }

  async mount(
    host: HTMLElement,
    settings: AiAvatarDesktopPetSettings,
  ): Promise<void> {
    this.destroy();
    const generation = ++this.#generation;
    const abortController = new AbortController();
    this.#abortController = abortController;
    this.#settings = settings;
    this.#engine = new DesktopPetMotionEngine(settings, this.#random);
    this.#presentationActive = true;
    this.#lastCue = "idle";
    this.#inputBoundsReadFailed = false;
    this.#consecutiveEnvironmentFailures = 0;

    const canvas = document.createElement("canvas");
    canvas.width = CODEX_PET_CELL_WIDTH;
    canvas.height = CODEX_PET_CELL_HEIGHT;
    canvas.className = "desktop-pet-canvas";
    canvas.setAttribute("aria-label", "小辰桌宠");
    canvas.setAttribute("role", "img");
    canvas.addEventListener("pointerdown", this.#pointerDown);
    const context = canvas.getContext("2d", {
      alpha: true,
      desynchronized: true,
    });
    if (context === null) {
      canvas.removeEventListener("pointerdown", this.#pointerDown);
      throw new Error("desktop_pet.canvas_unavailable");
    }
    context.imageSmoothingEnabled = true;
    host.replaceChildren(canvas);
    this.#canvas = canvas;
    this.#context = context;
    this.#applyCanvasScale(settings.scale);

    try {
      const [image, environment] = await Promise.all([
        loadSpritesheet(this.#packBaseUrl, abortController.signal),
        this.#windowPort.captureEnvironment(),
      ]);
      if (
        generation !== this.#generation ||
        abortController.signal.aborted ||
        this.#canvas !== canvas
      ) {
        image.src = "";
        throw abortedError();
      }
      this.#image = image;
      this.#environment = environment;
      this.#environmentRefreshAt = this.#now() + ENVIRONMENT_REFRESH_MS;
      this.#renderFrame("idle", 0, 0);
      this.#schedule(generation);
    } catch (error) {
      if (generation === this.#generation) this.destroy();
      throw error;
    }
  }

  applySettings(settings: AiAvatarDesktopPetSettings): void {
    this.#settings = settings;
    this.#engine?.applySettings(settings);
    this.#applyCanvasScale(settings.scale);
  }

  perform(cue: DesktopPetActionCue): void {
    this.#engine?.perform(cue, this.#now());
    this.#lastCue = cue;
    this.#reschedule();
  }

  clearAction(): void {
    this.#engine?.clearAction(this.#now());
    this.#lastCue = "idle";
    this.#reschedule();
  }

  setPresentationActive(active: boolean): void {
    this.#presentationActive = active;
    if (!active) {
      this.#clearTimer();
      return;
    }
    if (this.#timer === null && this.#engine !== null) {
      this.#schedule(this.#generation);
    }
  }

  isModelHit(clientX: number, clientY: number): boolean {
    const canvas = this.#canvas;
    const context = this.#context;
    if (canvas === null || context === null) return false;
    const bounds = canvas.getBoundingClientRect();
    if (
      bounds.width <= 0 ||
      bounds.height <= 0 ||
      clientX < bounds.left ||
      clientX >= bounds.right ||
      clientY < bounds.top ||
      clientY >= bounds.bottom
    ) {
      return false;
    }
    const x = Math.min(
      canvas.width - 1,
      Math.max(
        0,
        Math.floor(((clientX - bounds.left) / bounds.width) * canvas.width),
      ),
    );
    const y = Math.min(
      canvas.height - 1,
      Math.max(
        0,
        Math.floor(((clientY - bounds.top) / bounds.height) * canvas.height),
      ),
    );
    try {
      return (context.getImageData(x, y, 1, 1).data[3] ?? 0) > 8;
    } catch {
      return true;
    }
  }

  diagnostics(): DesktopPetRuntimeDiagnostics {
    return {
      mounted: this.#engine !== null,
      presentationActive: this.#presentationActive,
      timerActive: this.#timer !== null,
      movePending: this.#movePending,
      dragPending: this.#dragPending,
      renderedFrames: this.#renderedFrames,
      moveRequests: this.#moveRequests,
      droppedMoveRequests: this.#droppedMoveRequests,
      consecutiveMoveFailures: this.#consecutiveMoveFailures,
    };
  }

  inputBounds(): DesktopPetInputBounds | null {
    return this.#inputBounds;
  }

  forceStop(): void {
    this.destroy();
  }

  destroy(): void {
    this.#generation += 1;
    this.#abortController?.abort(new Error("ai_avatar.runtime_disposed"));
    this.#abortController = null;
    this.#clearTimer();
    const canvas = this.#canvas;
    canvas?.removeEventListener("pointerdown", this.#pointerDown);
    canvas?.remove();
    if (canvas !== null) {
      canvas.width = 1;
      canvas.height = 1;
    }
    if (this.#image !== null) this.#image.src = "";
    this.#canvas = null;
    this.#context = null;
    this.#image = null;
    this.#engine = null;
    this.#settings = null;
    this.#environment = null;
    this.#environmentPending = false;
    this.#movePending = false;
    this.#dragPending = false;
    this.#clearDragSampleTimer();
    this.#presentationActive = false;
    this.#renderedFrameKey = "";
    this.#consecutiveMoveFailures = 0;
    this.#lastCue = "idle";
    this.#setInputBounds(null);
    this.#inputBoundsReadFailed = false;
  }

  #schedule(generation: number): void {
    if (
      generation !== this.#generation ||
      !this.#presentationActive ||
      this.#image === null ||
      this.#environment === null ||
      this.#timer !== null
    ) {
      return;
    }
    this.#timer = setTimeout(() => {
      this.#timer = null;
      try {
        this.#tick(generation);
      } catch (error) {
        if (generation !== this.#generation) return;
        this.forceStop();
        this.#onRuntimeLost(error);
      }
    }, resolveDesktopPetTickIntervalMs(this.#lastCue));
  }

  #tick(generation: number): void {
    if (
      generation !== this.#generation ||
      !this.#presentationActive ||
      this.#engine === null
    ) {
      return;
    }
    const now = this.#now();
    const environment = this.#environment;
    if (environment !== null) {
      const step = this.#engine.step(now, environment);
      this.#lastCue = step.frame.cue;
      this.#renderFrame(
        step.frame.cue,
        step.frame.rowIndex,
        step.frame.columnIndex,
      );
      if (step.moveTo !== null) this.#requestMove(step.moveTo, generation);
    }
    if (now >= this.#environmentRefreshAt) {
      this.#refreshEnvironment(generation);
    }
    this.#schedule(generation);
  }

  #requestMove(position: DesktopPetPoint, generation: number): void {
    if (this.#movePending || this.#dragPending) {
      this.#droppedMoveRequests += 1;
      return;
    }
    if (this.#consecutiveMoveFailures >= MAX_CONSECUTIVE_MOVE_FAILURES) return;
    this.#movePending = true;
    this.#moveRequests += 1;
    void this.#windowPort
      .moveTo(position)
      .then(() => {
        if (generation !== this.#generation) return;
        this.#consecutiveMoveFailures = 0;
        if (this.#environment !== null) {
          this.#environment = { ...this.#environment, position };
        }
      })
      .catch((error: unknown) => {
        if (generation !== this.#generation) return;
        this.#consecutiveMoveFailures += 1;
        if (this.#consecutiveMoveFailures === MAX_CONSECUTIVE_MOVE_FAILURES) {
          this.#onError(error);
          this.forceStop();
          this.#onRuntimeLost(error);
        }
      })
      .finally(() => {
        if (generation === this.#generation) this.#movePending = false;
      });
  }

  #refreshEnvironment(generation: number): void {
    if (this.#environmentPending || this.#dragPending) return;
    this.#environmentPending = true;
    this.#environmentRefreshAt = this.#now() + ENVIRONMENT_REFRESH_MS;
    void this.#windowPort
      .captureEnvironment()
      .then((environment) => {
        if (generation !== this.#generation) return;
        this.#consecutiveEnvironmentFailures = 0;
        this.#environment = environment;
      })
      .catch((error: unknown) => {
        if (generation !== this.#generation) return;
        this.#consecutiveEnvironmentFailures += 1;
        this.#onError(error);
        if (
          this.#consecutiveEnvironmentFailures === MAX_CONSECUTIVE_MOVE_FAILURES
        ) {
          this.forceStop();
          this.#onRuntimeLost(error);
        }
      })
      .finally(() => {
        if (generation === this.#generation) this.#environmentPending = false;
      });
  }

  #startNativeDrag(): void {
    if (
      this.#dragPending ||
      this.#settings?.mouseGrab !== true ||
      this.#engine === null
    ) {
      return;
    }
    const generation = this.#generation;
    this.#dragPending = true;
    const samples: DesktopPetDragSample[] = [];
    const appendSample = (position: DesktopPetPoint) => {
      samples.push({ at: this.#now(), position });
      if (samples.length > MAX_DRAG_SAMPLES) samples.shift();
    };
    const initialPosition = this.#environment?.position;
    if (initialPosition !== undefined) appendSample(initialPosition);
    let samplePending = false;
    const capturePosition = this.#windowPort.capturePosition;
    if (capturePosition !== undefined) {
      this.#dragSampleTimer = setInterval(() => {
        if (samplePending || generation !== this.#generation) return;
        samplePending = true;
        void capturePosition()
          .then((position) => {
            if (generation === this.#generation) appendSample(position);
          })
          .catch(() => undefined)
          .finally(() => {
            samplePending = false;
          });
      }, DRAG_SAMPLE_INTERVAL_MS);
    }
    this.#engine.beginGrab(this.#now());
    this.#lastCue = "grab";
    this.#reschedule();
    void this.#windowPort
      .startNativeDrag()
      .then(() => {
        this.#clearDragSampleTimer();
        if (generation !== this.#generation || this.#engine === null) {
          return null;
        }
        return this.#windowPort.captureEnvironment();
      })
      .then((environment) => {
        if (
          environment === null ||
          generation !== this.#generation ||
          this.#engine === null
        ) {
          return;
        }
        appendSample(environment.position);
        this.#environment = environment;
        this.#engine.endGrab(
          this.#now(),
          resolveDesktopPetReleaseVelocity(samples),
        );
        this.#lastCue =
          this.#settings?.throwOnRelease === true ? "throw" : "recover";
        this.#reschedule();
      })
      .catch((error: unknown) => {
        this.#clearDragSampleTimer();
        if (generation !== this.#generation || this.#engine === null) return;
        this.#engine.endGrab(this.#now(), { x: 0, y: 0 }, false);
        this.#lastCue = "recover";
        this.#reschedule();
        this.#onError(error);
      })
      .finally(() => {
        this.#clearDragSampleTimer();
        if (generation === this.#generation) this.#dragPending = false;
      });
  }

  #clearDragSampleTimer(): void {
    if (this.#dragSampleTimer !== null) {
      clearInterval(this.#dragSampleTimer);
      this.#dragSampleTimer = null;
    }
  }

  #renderFrame(
    cue: DesktopPetActionCue,
    rowIndex: number,
    columnIndex: number,
  ): void {
    const renderColumnIndex = resolveDesktopPetRenderColumn(
      cue,
      columnIndex,
      this.#settings?.fixedMouthAnimation === true,
    );
    const key = `${cue}:${rowIndex}:${renderColumnIndex}`;
    if (key === this.#renderedFrameKey) return;
    const context = this.#context;
    const image = this.#image;
    if (context === null || image === null) return;
    context.clearRect(0, 0, CODEX_PET_CELL_WIDTH, CODEX_PET_CELL_HEIGHT);
    context.drawImage(
      image,
      renderColumnIndex * CODEX_PET_CELL_WIDTH,
      rowIndex * CODEX_PET_CELL_HEIGHT,
      CODEX_PET_CELL_WIDTH,
      CODEX_PET_CELL_HEIGHT,
      0,
      0,
      CODEX_PET_CELL_WIDTH,
      CODEX_PET_CELL_HEIGHT,
    );
    let inputBounds: DesktopPetInputBounds | null = null;
    try {
      inputBounds = resolveDesktopPetOpaqueBounds(
        context.getImageData(0, 0, CODEX_PET_CELL_WIDTH, CODEX_PET_CELL_HEIGHT)
          .data,
        CODEX_PET_CELL_WIDTH,
        CODEX_PET_CELL_HEIGHT,
      );
    } catch (error) {
      if (!this.#inputBoundsReadFailed) this.#onError(error);
      this.#inputBoundsReadFailed = true;
      inputBounds = {
        x: 0,
        y: 0,
        width: CODEX_PET_CELL_WIDTH,
        height: CODEX_PET_CELL_HEIGHT,
      };
    }
    this.#setInputBounds(inputBounds);
    this.#canvas?.setAttribute("data-action", cue);
    this.#renderedFrameKey = key;
    this.#renderedFrames += 1;
  }

  #applyCanvasScale(scale: number): void {
    const canvas = this.#canvas;
    if (canvas === null) return;
    const normalizedScale = normalizeDesktopPetRuntimeScale(scale);
    canvas.style.width = `${CODEX_PET_CELL_WIDTH * normalizedScale}px`;
    canvas.style.height = `${CODEX_PET_CELL_HEIGHT * normalizedScale}px`;
  }

  #clearTimer(): void {
    if (this.#timer !== null) {
      clearTimeout(this.#timer);
      this.#timer = null;
    }
  }

  #reschedule(): void {
    if (!this.#presentationActive || this.#engine === null) return;
    this.#clearTimer();
    this.#schedule(this.#generation);
  }

  #setInputBounds(bounds: DesktopPetInputBounds | null): void {
    const previous = this.#inputBounds;
    if (
      previous?.x === bounds?.x &&
      previous?.y === bounds?.y &&
      previous?.width === bounds?.width &&
      previous?.height === bounds?.height
    ) {
      return;
    }
    this.#inputBounds = bounds;
    this.#onInputBoundsChanged();
  }
}
