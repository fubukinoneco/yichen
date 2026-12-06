import {
  createMediaPlayerForElement,
  type MediaPlayerCreateOptions,
  type MediaPlayerHandle,
  type MediaPlayerSnapshot,
  type MediaPlayerSource,
  type MediaPlayerStatus,
  type MediaPlayerLoadOptions,
} from "./media-player.js";
import type { PictureInPicturePort, PictureInPictureSnapshot } from "./picture-in-picture.js";

export type MediaSource = MediaPlayerSource;
export interface MediaSnapshot {
  status: MediaPlayerStatus;
  currentTime: number;
  duration: number | null;
  volume: number;
  muted: boolean;
  rate: number;
  picture: "unknown" | "present" | "absent";
  width: number;
  height: number;
  error: string | null;
  pictureInPicture?: Readonly<PictureInPictureSnapshot>;
}
export interface MediaPort {
  load(source: MediaSource, options?: MediaPlayerLoadOptions): Promise<void>;
  presentation?: PictureInPicturePort | undefined;
  play(): Promise<void>;
  pause(): void;
  seek(seconds: number): void;
  setVolume(volume: number): void;
  setMuted(muted: boolean): void;
  setRate(rate: number): void;
  snapshot(): MediaSnapshot;
  subscribe(listener: (snapshot: MediaSnapshot) => void): () => void;
  attach(target: HTMLElement | null, visible: boolean): void;
  dispose(): void;
}

const SAFE_FAILURES: Readonly<Record<string, string>> = Object.freeze({
  codec_unsupported: "当前浏览器不支持此媒体格式或编码。",
  decode_failed: "媒体解码失败，请尝试其他文件。",
  disposed: "此播放器已关闭。",
  invalid_seek: "播放位置无效。",
  invalid_source: "媒体来源无效。",
  invalid_volume: "音量必须在 0 到 1 之间。",
  invalid_rate: "播放速度必须在 0.5 到 2 倍之间，且受到浏览器支持。",
  load_replaced: "已切换到新的媒体来源。",
  load_timeout: "读取媒体信息超时，请重试。",
  play_rejected: "浏览器暂未允许播放，请再次点击播放。",
  source_aborted: "媒体加载已中断。",
  source_too_large: "此文件超过现有媒体工具的字节来源大小限制。",
  source_unavailable: "媒体来源暂不可用。",
  unsupported_environment: "当前环境无法创建浏览器视频播放器。",
  presentation_unavailable: "暂时无法显示媒体画面。",
  projection_document_mismatch: "此视图不在播放器所属窗口中，请通过宿主切换媒体投影。",
});

export class MultimediaMediaError extends Error {
  readonly code: string;
  constructor(code: string) {
    const safeCode = Object.hasOwn(SAFE_FAILURES, code) ? code : "source_unavailable";
    super(SAFE_FAILURES[safeCode]);
    this.name = "MultimediaMediaError";
    this.code = safeCode;
  }
}

export function safeMultimediaMediaError(cause: unknown): MultimediaMediaError {
  if (cause instanceof MultimediaMediaError) return cause;
  const code = cause !== null && typeof cause === "object" && "code" in cause
    ? (cause as { code?: unknown }).code : null;
  return new MultimediaMediaError(typeof code === "string" ? code : "source_unavailable");
}

export interface MultimediaMediaPortOptions extends MediaPlayerCreateOptions {
  element?: HTMLVideoElement;
  document?: Document;
  parking?: HTMLElement;
}

function initialElement(options: MultimediaMediaPortOptions): HTMLVideoElement {
  const element = options.element ?? (options.document ?? globalThis.document)?.createElement("video");
  if (element === undefined || element.tagName.toLowerCase() !== "video") {
    throw new MultimediaMediaError("unsupported_environment");
  }
  return element;
}

class PersistentMediaPort implements MediaPort {
  private readonly element: HTMLVideoElement;
  private readonly core: MediaPlayerHandle;
  private readonly parking: HTMLElement;
  private readonly ownsParking: boolean;
  private readonly listeners = new Set<(snapshot: MediaSnapshot) => void>();
  private readonly unsubscribeCore: () => void;
  private state!: MediaPlayerSnapshot;
  private generation = 0;
  private disposed = false;
  private metadataReady = false;
  private picture: MediaSnapshot["picture"] = "unknown";
  private width = 0;
  private height = 0;
  private rate = 1;
  readonly presentation: PictureInPicturePort | undefined;

  constructor(options: MultimediaMediaPortOptions) {
    this.element = initialElement(options);
    const doc = options.document ?? this.element.ownerDocument;
    if (this.element.ownerDocument !== undefined && (
      (options.document !== undefined && options.document !== this.element.ownerDocument) ||
      (options.parking !== undefined && options.parking.ownerDocument !== this.element.ownerDocument)
    )) throw new MultimediaMediaError("projection_document_mismatch");
    if (options.parking === undefined && doc === undefined) {
      throw new MultimediaMediaError("unsupported_environment");
    }
    this.parking = options.parking ?? doc.createElement("div");
    this.ownsParking = options.parking === undefined;
    if (this.ownsParking) {
      this.parking.hidden = true;
      this.parking.setAttribute("aria-hidden", "true");
      this.parking.setAttribute("data-multimedia-parking", "");
    }
    this.element.controls = false;
    this.element.autoplay = false;
    this.element.playsInline = true;
    this.element.tabIndex = -1;
    this.element.style.position = "absolute";
    this.element.style.inset = "0";
    this.element.style.width = "100%";
    this.element.style.height = "100%";
    this.element.style.objectFit = "contain";
    this.element.style.minWidth = "0";
    this.element.style.minHeight = "0";
    this.element.defaultPlaybackRate = 1;
    this.element.playbackRate = 1;
    if ("preservesPitch" in this.element) {
      try { this.element.preservesPitch = true; } catch { /* Pitch preservation is browser-dependent. */ }
    }
    this.core = createMediaPlayerForElement(this.element, {
      preload: options.preload ?? "metadata",
      ...(options.loadTimeoutMs === undefined ? {} : { loadTimeoutMs: options.loadTimeoutMs }),
    });
    this.presentation = this.core.presentation;
    this.state = this.core.snapshot();
    if (this.ownsParking) (doc.body ?? doc.documentElement).appendChild(this.parking);
    this.unsubscribeCore = this.core.subscribe((snapshot) => {
      this.state = snapshot;
      if (snapshot.status === "ready") this.metadataReady = true;
      if (this.metadataReady && ["ready", "playing", "paused", "ended"].includes(snapshot.status)) {
        this.readPicture();
      } else if (["idle", "loading", "error", "disposed"].includes(snapshot.status)) {
        this.metadataReady = false;
        this.resetPicture();
      }
      this.emit();
    });
    this.element.addEventListener("resize", this.onResize);
    this.element.addEventListener("ratechange", this.onRateChange);
    this.attach(null, false);
  }

  async load(source: MediaSource, options?: MediaPlayerLoadOptions): Promise<void> {
    this.assertUsable();
    const generation = ++this.generation;
    this.metadataReady = false;
    this.resetPicture();
    try {
      await this.core.load(source, options);
      if (this.disposed || generation !== this.generation) return;
      this.applyRate(this.rate);
      this.readPicture();
      this.emit();
    } catch (cause) {
      throw safeMultimediaMediaError(cause);
    }
  }

  async play(): Promise<void> {
    this.assertUsable();
    try { await this.core.play(); } catch (cause) { throw safeMultimediaMediaError(cause); }
  }

  pause(): void { this.invoke(() => this.core.pause()); }
  seek(seconds: number): void { this.invoke(() => this.core.seek(seconds)); }
  setVolume(volume: number): void { this.invoke(() => this.core.setVolume(volume)); }
  setMuted(muted: boolean): void { this.invoke(() => this.core.setMuted(muted)); }

  setRate(rate: number): void {
    this.assertUsable();
    if (!Number.isFinite(rate) || rate < 0.5 || rate > 2) {
      throw new MultimediaMediaError("invalid_rate");
    }
    this.applyRate(rate);
    this.emit();
  }

  snapshot(): MediaSnapshot {
    const live = this.core.snapshot();
    return Object.freeze({
      status: this.disposed ? "disposed" : live.status,
      currentTime: live.currentTime,
      duration: live.duration,
      volume: live.volume,
      muted: live.muted,
      rate: this.rate,
      picture: this.picture,
      width: this.width,
      height: this.height,
      error: live.error === null ? null : safeMultimediaMediaError(live.error).message,
      ...(this.presentation ? { pictureInPicture: this.presentation.snapshot() } : {}),
    });
  }

  subscribe(listener: (snapshot: MediaSnapshot) => void): () => void {
    this.assertUsable();
    this.listeners.add(listener);
    try { listener(this.snapshot()); } catch { this.listeners.delete(listener); }
    return () => { this.listeners.delete(listener); };
  }

  attach(target: HTMLElement | null, visible: boolean): void {
    this.assertUsable();
    if (target !== null && this.element.ownerDocument !== undefined &&
      target.ownerDocument !== this.element.ownerDocument) {
      throw new MultimediaMediaError("projection_document_mismatch");
    }
    try {
      const parent = target ?? this.parking;
      if (this.element.parentNode !== parent) parent.appendChild(this.element);
      const show = target !== null && visible;
      this.element.hidden = !show;
      this.element.style.display = show ? "block" : "none";
      this.element.setAttribute("aria-hidden", show ? "false" : "true");
    } catch { throw new MultimediaMediaError("presentation_unavailable"); }
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.generation += 1;
    this.unsubscribeCore();
    this.element.removeEventListener("resize", this.onResize);
    this.element.removeEventListener("ratechange", this.onRateChange);
    this.core.dispose();
    this.state = this.core.snapshot();
    this.metadataReady = false;
    this.resetPicture();
    this.element.remove();
    if (this.ownsParking) this.parking.remove();
    this.emit();
    this.listeners.clear();
  }

  private readonly onResize = (): void => {
    if (this.disposed || !this.metadataReady || !["ready", "playing", "paused", "ended"].includes(this.state.status)) return;
    this.readPicture();
    this.emit();
  };

  private readonly onRateChange = (): void => {
    if (this.disposed) return;
    // load() may temporarily restore a browser default; the owned rate is reapplied on completion.
    this.emit();
  };

  private applyRate(rate: number): void {
    const previous = this.rate;
    try {
      this.element.playbackRate = rate;
      const actual = this.element.playbackRate;
      if (!Number.isFinite(actual) || actual < 0.5 || actual > 2) throw new Error("invalid_rate");
      this.element.defaultPlaybackRate = actual;
      this.rate = actual;
    } catch {
      try { this.element.playbackRate = previous; this.element.defaultPlaybackRate = previous; } catch { /* Preserve cleanup after browser failure. */ }
      throw new MultimediaMediaError("invalid_rate");
    }
  }

  private readPicture(): void {
    const width = this.element.videoWidth;
    const height = this.element.videoHeight;
    this.width = Number.isFinite(width) && width > 0 ? Math.round(width) : 0;
    this.height = Number.isFinite(height) && height > 0 ? Math.round(height) : 0;
    this.picture = this.width > 0 && this.height > 0 ? "present" : "absent";
  }

  private resetPicture(): void { this.picture = "unknown"; this.width = 0; this.height = 0; }
  private assertUsable(): void { if (this.disposed) throw new MultimediaMediaError("disposed"); }
  private invoke(action: () => void): void {
    this.assertUsable();
    try { action(); } catch (cause) { throw safeMultimediaMediaError(cause); }
  }
  private emit(): void {
    const snapshot = this.snapshot();
    for (const listener of this.listeners) {
      try { listener(snapshot); } catch { /* One observer cannot interrupt media cleanup. */ }
    }
  }
}

export function createMultimediaMediaPort(options: MultimediaMediaPortOptions = {}): MediaPort {
  return new PersistentMediaPort(options);
}

export const createPersistentMediaPlayer = createMultimediaMediaPort;
