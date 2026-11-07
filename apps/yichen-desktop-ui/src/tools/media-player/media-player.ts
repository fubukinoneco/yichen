import { createPictureInPicturePort } from "./picture-in-picture.js";

export const MEDIA_PLAYER_MAX_SOURCE_BYTES = 33_554_432;
export const MEDIA_PLAYER_DEFAULT_LOAD_TIMEOUT_MS = 30_000;
export const MEDIA_PLAYER_MAX_LOAD_TIMEOUT_MS = 120_000;
export const MEDIA_PLAYER_MAX_CONCURRENT_LOADS = 1;
export const MEDIA_PLAYER_MAX_TIME_SECONDS = 4_294_967_295;

export type MediaPlayerStatus =
  | "idle"
  | "loading"
  | "ready"
  | "playing"
  | "paused"
  | "ended"
  | "error"
  | "disposed";

export type MediaPlayerErrorCode =
  | "codec_unsupported"
  | "decode_failed"
  | "disposed"
  | "invalid_seek"
  | "invalid_source"
  | "invalid_volume"
  | "load_replaced"
  | "load_timeout"
  | "play_rejected"
  | "source_aborted"
  | "source_too_large"
  | "source_unavailable"
  | "unsupported_environment";

export class MediaPlayerToolError extends Error {
  readonly code: MediaPlayerErrorCode;
  readonly cause: unknown;

  constructor(code: MediaPlayerErrorCode, message: string, cause?: unknown) {
    super(message);
    this.name = "MediaPlayerToolError";
    this.code = code;
    this.cause = cause;
  }
}

export type MediaPlayerSource =
  | Readonly<{
      kind: "bytes";
      bytes: Uint8Array;
      displayName?: string;
      mimeType: string;
    }>
  | Readonly<{
      kind: "reference";
      sourceId: string;
      url: string;
      displayName: string;
      mimeType: string;
      sizeBytes: number;
    }>;

export type MediaPlayerSnapshot = Readonly<{
  status: MediaPlayerStatus;
  currentTime: number;
  duration: number | null;
  volume: number;
  muted: boolean;
  ended: boolean;
  error: MediaPlayerToolError | null;
}>;

export type MediaPlayerListener = (snapshot: MediaPlayerSnapshot) => void;

export type MediaPlayerCreateOptions = Readonly<{
  loadTimeoutMs?: number;
  preload?: "none" | "metadata" | "auto";
}>;

export type MediaPlayerLoadOptions = Readonly<{ readiness?: "metadata" | "playable" }>;

export type MediaPlayerHandle = Readonly<{
  currentTime: number;
  duration: number | null;
  ended: boolean;
  error: MediaPlayerToolError | null;
  load(source: MediaPlayerSource, options?: MediaPlayerLoadOptions): Promise<void>;
  presentation?: import("./picture-in-picture.js").PictureInPicturePort;
  play(): Promise<void>;
  pause(): void;
  seek(seconds: number): void;
  setVolume(volume: number): void;
  setMuted(muted: boolean): void;
  snapshot(): MediaPlayerSnapshot;
  subscribe(listener: MediaPlayerListener): () => void;
  dispose(): void;
}>;

type ActiveLoad = {
  generation: number;
  readiness: "metadata" | "playable";
  reject: (error: MediaPlayerToolError) => void;
  resolve: () => void;
};

const MEDIA_MIME_PATTERN = /^(?:audio|video)\/[A-Za-z0-9!#$&^_.+-]{1,96}$/u;
const MANAGED_MEDIA_URL_PATTERN =
  /^(?:http:\/\/yichen-media\.localhost|yichen-media:\/\/localhost)\/[A-Za-z0-9._:-]{1,128}$/u;

function toolError(
  code: MediaPlayerErrorCode,
  message: string,
  cause?: unknown,
): MediaPlayerToolError {
  return new MediaPlayerToolError(code, message, cause);
}

function finiteNonNegative(value: number): number {
  return Number.isFinite(value) && value >= 0
    ? Math.min(value, MEDIA_PLAYER_MAX_TIME_SECONDS)
    : 0;
}

function readableDuration(value: number): number | null {
  return Number.isFinite(value) && value >= 0
    ? Math.min(value, MEDIA_PLAYER_MAX_TIME_SECONDS)
    : null;
}

function validateDisplayName(displayName: unknown): void {
  if (displayName === undefined) return;
  if (typeof displayName !== "string") {
    throw toolError(
      "invalid_source",
      "Media display names must contain 1 to 256 characters.",
    );
  }
  const codePointLength = Array.from(displayName).length;
  if (
    codePointLength === 0 ||
    codePointLength > 256 ||
    !/\S/u.test(displayName)
  ) {
    throw toolError(
      "invalid_source",
      "Media display names must contain 1 to 256 characters.",
    );
  }
}

function validateMimeType(mimeType: unknown): asserts mimeType is string {
  if (
    typeof mimeType !== "string" ||
    mimeType.length > 128 ||
    !MEDIA_MIME_PATTERN.test(mimeType)
  ) {
    throw toolError(
      "invalid_source",
      "Media sources must declare a bounded audio or video MIME type.",
    );
  }
}

function validateSourceSize(size: number): void {
  if (!Number.isSafeInteger(size) || size <= 0) {
    throw toolError("invalid_source", "Media sources must not be empty.");
  }
  if (size > MEDIA_PLAYER_MAX_SOURCE_BYTES) {
    throw toolError(
      "source_too_large",
      `Media sources may not exceed ${MEDIA_PLAYER_MAX_SOURCE_BYTES} bytes.`,
    );
  }
}

function sourceBlob(source: MediaPlayerSource): Blob {
  if (
    source === null ||
    typeof source !== "object" ||
    source.kind !== "bytes" ||
    !(source.bytes instanceof Uint8Array) ||
    !(source.bytes.buffer instanceof ArrayBuffer)
  ) {
    throw toolError(
      "invalid_source",
      "Media source bytes must be a Uint8Array.",
    );
  }
  validateDisplayName(source.displayName);
  validateMimeType(source.mimeType);
  validateSourceSize(source.bytes.byteLength);
  // Blob snapshots the view. Avoid a redundant full-size Uint8Array copy first.
  return new Blob([source.bytes as Uint8Array<ArrayBuffer>], {
    type: source.mimeType,
  });
}

function validateReferenceSource(
  source: Extract<MediaPlayerSource, { kind: "reference" }>,
): void {
  validateDisplayName(source.displayName);
  validateMimeType(source.mimeType);
  if (
    !/^[A-Za-z0-9._:-]{1,128}$/u.test(source.sourceId) ||
    !MANAGED_MEDIA_URL_PATTERN.test(source.url) ||
    !source.url.endsWith(`/${source.sourceId}`) ||
    !Number.isSafeInteger(source.sizeBytes) ||
    source.sizeBytes <= 0
  ) {
    throw toolError(
      "invalid_source",
      "Managed media references must use one valid expiring host source.",
    );
  }
}

function mediaElementFailure(element: HTMLMediaElement): MediaPlayerToolError {
  switch (element.error?.code) {
    case 1:
      return toolError("source_aborted", "Media loading was aborted.");
    case 3:
      return toolError(
        "decode_failed",
        "The media source could not be decoded.",
      );
    case 4:
      return toolError(
        "codec_unsupported",
        "The media source or codec is not supported.",
      );
    default:
      return toolError(
        "source_unavailable",
        "The media source is unavailable.",
      );
  }
}

function defaultAudioElement(): HTMLMediaElement {
  if (typeof document === "undefined") {
    throw toolError(
      "unsupported_environment",
      "Creating a media player requires a browser document or an explicit media element.",
    );
  }
  return document.createElement("audio");
}

class BrowserMediaPlayer implements MediaPlayerHandle {
  readonly #element: HTMLMediaElement;

  private readonly loadTimeoutMs: number;
  private readonly listeners = new Set<MediaPlayerListener>();
  private sourceListeners: Array<readonly [string, EventListener]> = [];
  private activeLoad: ActiveLoad | null = null;
  private loadTimer: ReturnType<typeof setTimeout> | null = null;
  private objectUrl: string | null = null;
  private sourceAssigned = false;
  private generation = 0;
  private playGeneration = 0;
  private disposed = false;
  private status: MediaPlayerStatus = "idle";
  private currentError: MediaPlayerToolError | null = null;
  readonly presentation: import("./picture-in-picture.js").PictureInPicturePort;
  private readonly disposePresentation: () => void;
  private readonly invalidatePresentation: () => void;
  private loadRequestGeneration = 0;

  constructor(element: HTMLMediaElement, options: MediaPlayerCreateOptions) {
    this.#element = element;
    const timeout =
      options.loadTimeoutMs ?? MEDIA_PLAYER_DEFAULT_LOAD_TIMEOUT_MS;
    if (
      !Number.isSafeInteger(timeout) ||
      timeout <= 0 ||
      timeout > MEDIA_PLAYER_MAX_LOAD_TIMEOUT_MS
    ) {
      throw toolError(
        "invalid_source",
        `loadTimeoutMs must be between 1 and ${MEDIA_PLAYER_MAX_LOAD_TIMEOUT_MS}.`,
      );
    }
    this.loadTimeoutMs = timeout;
    this.#element.preload = options.preload ?? "metadata";
    const presentation = createPictureInPicturePort(element, () => this.emit());
    this.presentation = presentation.port;
    this.disposePresentation = presentation.dispose;
    this.invalidatePresentation = presentation.sourceChanged;
  }

  get currentTime(): number {
    return finiteNonNegative(this.#element.currentTime);
  }

  get duration(): number | null {
    return readableDuration(this.#element.duration);
  }

  get ended(): boolean {
    return this.status === "ended" || this.#element.ended;
  }

  get error(): MediaPlayerToolError | null {
    return this.currentError;
  }

  load(source: MediaPlayerSource, options?: MediaPlayerLoadOptions): Promise<void> {
    this.assertUsable();
    const request = ++this.loadRequestGeneration;
    this.invalidatePresentation();
    const activate = () => {
      this.assertUsable();
      if (request !== this.loadRequestGeneration) throw toolError("load_replaced", "A newer media source replaced this load.");
      return this.loadAssignedSource(source, options);
    };
    // Exit only this element's PiP; a different instance owns its own window.
    if (this.presentation.snapshot().active) return this.presentation.exit().then(activate);
    return activate();
  }

  private loadAssignedSource(source: MediaPlayerSource, options?: MediaPlayerLoadOptions): Promise<void> {
    this.releaseSource(
      toolError("load_replaced", "A newer media source replaced this load."),
    );
    const generation = ++this.generation;
    if (source === null || typeof source !== "object") {
      const failure = toolError(
        "invalid_source",
        "The media source must be a controlled byte buffer or managed reference.",
      );
      this.failUnassignedSource(failure);
      throw failure;
    }
    let sourceUrl: string;
    if (source.kind === "reference") {
      try {
        validateReferenceSource(source);
        sourceUrl = source.url;
      } catch (cause) {
        const failure =
          cause instanceof MediaPlayerToolError
            ? cause
            : toolError(
                "invalid_source",
                "The media source could not be prepared.",
                cause,
              );
        this.failUnassignedSource(failure);
        throw failure;
      }
    } else {
      const urlApi = globalThis.URL;
      if (
        typeof urlApi?.createObjectURL !== "function" ||
        typeof urlApi.revokeObjectURL !== "function"
      ) {
        const failure = toolError(
          "unsupported_environment",
          "This browser cannot create a controlled media source URL.",
        );
        this.failUnassignedSource(failure);
        throw failure;
      }
      let blob: Blob;
      try {
        blob = sourceBlob(source);
      } catch (cause) {
        const failure =
          cause instanceof MediaPlayerToolError
            ? cause
            : toolError(
                "invalid_source",
                "The media source could not be prepared.",
                cause,
              );
        this.failUnassignedSource(failure);
        throw failure;
      }
      try {
        sourceUrl = urlApi.createObjectURL(blob);
        this.objectUrl = sourceUrl;
      } catch (cause) {
        const failure = toolError(
          "source_unavailable",
          "The browser could not retain the media source.",
          cause,
        );
        this.failSource(failure, generation);
        return Promise.reject(failure);
      }
    }
    this.status = "loading";
    this.currentError = null;
    this.emit();

    return new Promise<void>((resolve, reject) => {
      this.activeLoad = { generation, readiness: options?.readiness ?? "metadata", reject, resolve };
      this.attachSourceListeners(generation);
      this.loadTimer = setTimeout(() => {
        this.failSource(
          toolError("load_timeout", "Media metadata loading timed out."),
          generation,
        );
      }, this.loadTimeoutMs);

      try {
        this.#element.src = sourceUrl;
        this.sourceAssigned = true;
        this.#element.load();
      } catch (cause) {
        this.failSource(
          toolError(
            "source_unavailable",
            "The browser could not load the media source.",
            cause,
          ),
          generation,
        );
      }
    });
  }

  async play(): Promise<void> {
    this.assertUsable();
    this.assertSourceAssigned();
    const sourceGeneration = this.generation;
    const playGeneration = ++this.playGeneration;
    this.currentError = null;
    const retryStatus: MediaPlayerStatus =
      this.status === "ready" ? "ready" : "paused";
    try {
      await this.#element.play();
      if (!this.isCurrentPlay(sourceGeneration, playGeneration)) return;
      this.status = this.#element.ended ? "ended" : "playing";
      this.emit();
    } catch (cause) {
      if (!this.isCurrentPlay(sourceGeneration, playGeneration)) return;
      const failure = toolError(
        "play_rejected",
        "The browser rejected media playback.",
        cause,
      );
      this.status = retryStatus;
      this.currentError = failure;
      this.emit();
      throw failure;
    }
  }

  pause(): void {
    this.assertUsable();
    if (!this.sourceAssigned) return;
    this.playGeneration += 1;
    this.#element.pause();
    if (this.status !== "ended") this.status = "paused";
    this.emit();
  }

  seek(seconds: number): void {
    this.assertUsable();
    this.assertSourceAssigned();
    if (
      !Number.isFinite(seconds) ||
      seconds < 0 ||
      seconds > MEDIA_PLAYER_MAX_TIME_SECONDS
    ) {
      throw toolError(
        "invalid_seek",
        `Seek positions must be between 0 and ${MEDIA_PLAYER_MAX_TIME_SECONDS} seconds.`,
      );
    }
    const duration = this.duration;
    const target = duration === null ? seconds : Math.min(seconds, duration);
    try {
      this.#element.currentTime = target;
      if (this.status === "ended") this.status = "paused";
      this.currentError = null;
      this.emit();
    } catch (cause) {
      throw toolError(
        "invalid_seek",
        "The media element rejected the seek position.",
        cause,
      );
    }
  }

  setVolume(volume: number): void {
    this.assertUsable();
    if (!Number.isFinite(volume) || volume < 0 || volume > 1) {
      throw toolError("invalid_volume", "Volume must be between 0 and 1.");
    }
    this.#element.volume = volume;
    this.emit();
  }

  setMuted(muted: boolean): void {
    this.assertUsable();
    this.#element.muted = muted;
    this.emit();
  }

  snapshot(): MediaPlayerSnapshot {
    return Object.freeze({
      status: this.status,
      currentTime: this.currentTime,
      duration: this.duration,
      volume:
        Number.isFinite(this.#element.volume) && this.#element.volume >= 0
          ? Math.min(this.#element.volume, 1)
          : 1,
      muted: this.#element.muted,
      ended: this.ended,
      error: this.currentError,
    });
  }

  subscribe(listener: MediaPlayerListener): () => void {
    this.assertUsable();
    this.listeners.add(listener);
    let subscribed = true;
    try {
      listener(this.snapshot());
    } catch {
      subscribed = false;
      this.listeners.delete(listener);
    }
    return () => {
      if (!subscribed) return;
      subscribed = false;
      this.listeners.delete(listener);
    };
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.loadRequestGeneration += 1;
    this.disposePresentation();
    this.playGeneration += 1;
    this.cancelActiveLoad(
      toolError("disposed", "The media player was disposed during loading."),
    );
    this.detachSourceListeners();
    this.clearLoadTimer();
    this.releaseElementSource();
    this.status = "disposed";
    this.currentError = null;
    this.emit();
    this.listeners.clear();
  }

  private assertUsable(): void {
    if (this.disposed) {
      throw toolError("disposed", "The media player has been disposed.");
    }
  }

  private assertSourceAssigned(): void {
    if (!this.sourceAssigned) {
      throw toolError("invalid_source", "Load a media source before playback.");
    }
  }

  private attachSourceListeners(generation: number): void {
    const on = (name: string, listener: EventListener): void => {
      this.#element.addEventListener(name, listener);
      this.sourceListeners.push([name, listener]);
    };
    const current = (): boolean =>
      !this.disposed && generation === this.generation;

    on("loadedmetadata", () => {
      if (!current()) return;
      this.status = "ready";
      this.currentError = null;
      if (this.activeLoad?.readiness !== "playable" || this.#element.readyState >= 3) this.finishActiveLoad(generation);
      this.emit();
    });
    on("canplay", () => {
      if (!current()) return;
      if (this.status === "loading") this.status = "ready";
      this.finishActiveLoad(generation);
      this.emit();
    });
    on("durationchange", () => {
      if (current()) this.emit();
    });
    on("timeupdate", () => {
      if (current()) this.emit();
    });
    on("playing", () => {
      if (!current()) return;
      this.status = "playing";
      this.emit();
    });
    on("pause", () => {
      if (!current() || this.status === "loading" || this.status === "ended") {
        return;
      }
      this.status = "paused";
      this.emit();
    });
    on("ended", () => {
      if (!current()) return;
      this.status = "ended";
      this.emit();
    });
    on("volumechange", () => {
      if (current()) this.emit();
    });
    on("error", () => {
      if (current())
        this.failSource(mediaElementFailure(this.#element), generation);
    });
    on("abort", () => {
      if (current()) {
        this.failSource(
          toolError("source_aborted", "Media loading was aborted."),
          generation,
        );
      }
    });
  }

  private failSource(failure: MediaPlayerToolError, generation: number): void {
    if (this.disposed || generation !== this.generation) return;
    if (this.activeLoad?.generation === generation) {
      const { reject } = this.activeLoad;
      this.activeLoad = null;
      this.clearLoadTimer();
      reject(failure);
    }
    this.detachSourceListeners();
    this.releaseElementSource();
    this.status = "error";
    this.currentError = failure;
    this.emit();
  }

  private failUnassignedSource(failure: MediaPlayerToolError): void {
    this.status = "error";
    this.currentError = failure;
    this.emit();
  }

  private finishActiveLoad(generation: number): void {
    if (this.activeLoad?.generation !== generation) return;
    const { resolve } = this.activeLoad;
    this.activeLoad = null;
    this.clearLoadTimer();
    resolve();
  }

  private releaseSource(replacementFailure: MediaPlayerToolError): void {
    this.playGeneration += 1;
    this.cancelActiveLoad(replacementFailure);
    this.detachSourceListeners();
    this.clearLoadTimer();
    this.releaseElementSource();
  }

  private cancelActiveLoad(failure: MediaPlayerToolError): void {
    if (this.activeLoad === null) return;
    const { reject } = this.activeLoad;
    this.activeLoad = null;
    reject(failure);
  }

  private detachSourceListeners(): void {
    for (const [name, listener] of this.sourceListeners) {
      this.#element.removeEventListener(name, listener);
    }
    this.sourceListeners = [];
  }

  private clearLoadTimer(): void {
    if (this.loadTimer === null) return;
    clearTimeout(this.loadTimer);
    this.loadTimer = null;
  }

  private releaseElementSource(): void {
    if (this.sourceAssigned) {
      try {
        this.#element.pause();
      } catch {
        // Release must remain best effort and idempotent for browser teardown.
      }
      this.#element.removeAttribute("src");
      try {
        this.#element.load();
      } catch {
        // The object URL is still revoked below when a detached element rejects load().
      }
      this.sourceAssigned = false;
    }
    if (this.objectUrl !== null) {
      globalThis.URL.revokeObjectURL(this.objectUrl);
      this.objectUrl = null;
    }
  }

  private isCurrentPlay(
    sourceGeneration: number,
    playGeneration: number,
  ): boolean {
    return (
      !this.disposed &&
      this.sourceAssigned &&
      sourceGeneration === this.generation &&
      playGeneration === this.playGeneration
    );
  }

  private emit(): void {
    const snapshot = this.snapshot();
    for (const listener of this.listeners) {
      try {
        listener(snapshot);
      } catch {
        // Subscriber failures must not break media lifecycle cleanup.
      }
    }
  }
}

export function createMediaPlayer(
  options: MediaPlayerCreateOptions = {},
): MediaPlayerHandle {
  return new BrowserMediaPlayer(defaultAudioElement(), options);
}

export function createMediaPlayerForElement(
  element: HTMLMediaElement,
  options: MediaPlayerCreateOptions = {},
): MediaPlayerHandle {
  return new BrowserMediaPlayer(element, options);
}
