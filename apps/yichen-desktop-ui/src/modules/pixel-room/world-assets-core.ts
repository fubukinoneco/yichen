import { PIXEL_ROOM_IMAGE_MAX_BYTES } from "./runtime-contracts.js";
import type {
  PixelRoomAssetMetadata,
  PixelRoomEphemeralAssetLease,
} from "./runtime-contracts.js";
import type { WorldRoomMode } from "./world-ports.js";

export const WORLD_IMAGE_MAX_DIMENSION = 4_096;
export const WORLD_IMAGE_MAX_PIXELS = 16_777_216;

export type WorldImageMetadata = PixelRoomAssetMetadata &
  Readonly<{
    width: number;
    height: number;
  }>;

export type WorldSavedImage = WorldImageMetadata &
  Readonly<{
    /** Call only after the reference was confirmed in the persistent document. */
    commit(): Promise<void>;
    /** Releases retention only. It never deletes a potentially committed image. */
    release(): void;
  }>;

export type WorldOpenedImage = WorldImageMetadata &
  Readonly<{
    url: string;
    release(): void;
  }>;

export type WorldImageBackend = Readonly<{
  save(
    request: Readonly<{
      bytes: Uint8Array;
      displayName: string;
      mimeType: string;
    }>,
    signal: AbortSignal,
  ): Promise<
    Readonly<{
      asset: PixelRoomAssetMetadata;
      commit?: () => Promise<void>;
      release(): void;
    }>
  >;
  load(
    assetRef: string,
    signal: AbortSignal,
  ): Promise<PixelRoomEphemeralAssetLease | null>;
}>;

export type WorldImageDecoder = (
  blob: Blob,
  signal: AbortSignal,
  flattenAnimation: boolean,
) => Promise<Readonly<{ width: number; height: number; staticImage?: Blob }>>;

export type WorldObjectUrlPort = Readonly<{
  createObjectURL(blob: Blob): string;
  revokeObjectURL(url: string): void;
}>;

export type WorldAssetPortOptions = Readonly<{
  mode?: WorldRoomMode;
  /** Remote modes must provide an owner-scoped host backend; never fall back locally. */
  backend?: WorldImageBackend;
  decoder?: WorldImageDecoder;
  objectUrls?: WorldObjectUrlPort;
}>;

export type WorldAssetPort = Readonly<{
  importImage(
    blob: Blob,
    displayName: string,
    signal?: AbortSignal,
  ): Promise<WorldSavedImage>;
  open(
    assetRef: string,
    signal?: AbortSignal,
  ): Promise<WorldOpenedImage | null>;
  dispose(): void;
  snapshot(): Readonly<{
    disposed: boolean;
    activeRequests: number;
    objectUrls: number;
    imageLeases: number;
    pendingAttachments: number;
    failures: number;
  }>;
}>;

export class WorldImageImportError extends Error {
  readonly code:
    | "asset_empty"
    | "asset_too_large"
    | "unsupported_image"
    | "invalid_dimensions"
    | "decode_failed";

  constructor(code: WorldImageImportError["code"], message: string) {
    super(message);
    this.name = "WorldImageImportError";
    this.code = code;
  }
}

export class WorldAssetUnavailableError extends Error {
  readonly code = "pixel_room.asset_host_unavailable";

  constructor() {
    super("The owner workspace has not supplied a pixel room image backend.");
    this.name = "WorldAssetUnavailableError";
  }
}

/** Decode inline material locally; importImage still validates the actual image bytes. */
export function decodeWorldImageDataUrl(source: string): Blob {
  if (source.length > Math.ceil(PIXEL_ROOM_IMAGE_MAX_BYTES / 3) * 4 + 32) {
    throw new WorldImageImportError("asset_too_large", "图片超过导入大小限制");
  }
  const match = /^data:(image\/(?:png|webp|jpeg));base64,([A-Za-z0-9+/]*={0,2})$/.exec(source);
  if (!match) {
    throw new WorldImageImportError("unsupported_image", "只接受 PNG、WebP 或 JPEG 图片");
  }
  let bytes: Uint8Array<ArrayBuffer>;
  try {
    bytes = Uint8Array.from(atob(match[2]!), (character) => character.charCodeAt(0));
  } catch {
    throw new WorldImageImportError("unsupported_image", "图片编码无效");
  }
  if (bytes.length === 0) {
    throw new WorldImageImportError("asset_empty", "图片内容为空");
  }
  if (bytes.length > PIXEL_ROOM_IMAGE_MAX_BYTES) {
    throw new WorldImageImportError("asset_too_large", "图片超过导入大小限制");
  }
  return new Blob([bytes], { type: match[1]! });
}

type ImageFormat = Readonly<{
  mimeType: "image/png" | "image/jpeg" | "image/webp" | "image/gif";
  extensions: ReadonlyArray<string>;
  width: number;
  height: number;
  animated: boolean;
}>;
type CachedImage = {
  metadata: WorldImageMetadata;
  url: string;
  references: number;
  release: () => void;
};

const defaultObjectUrls: WorldObjectUrlPort = {
  createObjectURL: (blob) => URL.createObjectURL(blob),
  revokeObjectURL: (url) => URL.revokeObjectURL(url),
};

/** The host supplies bytes; this view owns only decoding and temporary image leases. */
export function createWorldAssetPortCore(
  options: WorldAssetPortOptions = {},
): WorldAssetPort {
  const backend = options.backend ?? null;
  const decoder = options.decoder ?? decodeWorldImage;
  const objectUrls = options.objectUrls ?? defaultObjectUrls;
  const requests = new Set<AbortController>();
  const attachments = new Set<() => void>();
  const images = new Map<string, CachedImage>();
  let disposed = false;
  let failures = 0;

  function safelyRelease(release: () => void): void {
    try {
      release();
    } catch {
      failures += 1;
    }
  }

  async function run<T>(
    signal: AbortSignal | undefined,
    operation: (signal: AbortSignal, storage: WorldImageBackend) => Promise<T>,
  ): Promise<T> {
    if (backend === null) throw new WorldAssetUnavailableError();
    if (disposed) throw abortError();
    throwIfAborted(signal);
    const controller = new AbortController();
    const abort = () => controller.abort();
    signal?.addEventListener("abort", abort, { once: true });
    requests.add(controller);
    try {
      return await operation(controller.signal, backend);
    } finally {
      requests.delete(controller);
      signal?.removeEventListener("abort", abort);
    }
  }

  function openLease(record: CachedImage): WorldOpenedImage {
    record.references += 1;
    let released = false;
    return {
      ...record.metadata,
      url: record.url,
      release: () => {
        if (released) return;
        released = true;
        record.references -= 1;
        if (record.references > 0) return;
        if (images.get(record.metadata.assetRef) === record)
          images.delete(record.metadata.assetRef);
        safelyRelease(record.release);
      },
    };
  }

  return {
    async importImage(blob, displayName, signal) {
      return run(signal, async (ownedSignal, storage) => {
        validateByteSize(blob.size);
        const originalBytes = new Uint8Array(
          await abortable(blob.arrayBuffer(), ownedSignal),
        );
        const format = inspectWorldImageBytes(originalBytes);
        validateDescriptor(displayName, blob.type, format);
        const decoded = await abortable(
          decoder(blob, ownedSignal, format.animated),
          ownedSignal,
        );
        validateDimensions(decoded.width, decoded.height);
        const staticBlob = decoded.staticImage ?? blob;
        if (format.animated && decoded.staticImage === undefined) {
          throw new WorldImageImportError(
            "decode_failed",
            "An animated import must be reduced to one static image before storage.",
          );
        }
        validateByteSize(staticBlob.size);
        const bytes =
          staticBlob === blob
            ? originalBytes
            : new Uint8Array(
                await abortable(staticBlob.arrayBuffer(), ownedSignal),
              );
        const mimeType = staticBlob === blob ? format.mimeType : "image/png";
        const storedName =
          staticBlob === blob
            ? displayName.trim()
            : `${displayName.trim().replace(/\.[^.]+$/u, "")}.png`;
        throwIfAborted(ownedSignal);
        const saved = await abortable(
          storage.save(
            { bytes, displayName: storedName, mimeType },
            ownedSignal,
          ),
          ownedSignal,
          (late) => late.release(),
        );
        let released = false;
        let committed = false;
        const release = () => {
          if (released) return;
          released = true;
          attachments.delete(release);
          safelyRelease(saved.release);
        };
        attachments.add(release);
        if (disposed || ownedSignal.aborted) {
          release();
          throw abortError();
        }
        return {
          ...saved.asset,
          width: decoded.width,
          height: decoded.height,
          async commit() {
            if (committed) return;
            if (released) throw abortError();
            await saved.commit?.();
            committed = true;
            release();
          },
          release,
        };
      });
    },
    async open(assetRef, signal) {
      return run(signal, async (ownedSignal, storage) => {
        const cached = images.get(assetRef);
        if (cached !== undefined) return openLease(cached);
        const loaded = await abortable(
          storage.load(assetRef, ownedSignal),
          ownedSignal,
          (late) => late?.release(),
        );
        if (loaded === null) return null;
        try {
          if (loaded.asset.kind !== "image") return null;
          validateByteSize(loaded.asset.bytes.byteLength);
          const format = inspectWorldImageBytes(loaded.asset.bytes);
          const blob = new Blob(
            [loaded.asset.bytes as Uint8Array<ArrayBuffer>],
            { type: format.mimeType },
          );
          const decoded = await abortable(
            decoder(blob, ownedSignal, format.animated),
            ownedSignal,
          );
          validateDimensions(decoded.width, decoded.height);
          if (format.animated && decoded.staticImage === undefined) {
            throw new WorldImageImportError(
              "decode_failed",
              "The animated source could not provide a static first image.",
            );
          }
          throwIfAborted(ownedSignal);
          // Another simultaneous open may already have established the shared image.
          const existing = images.get(assetRef);
          if (existing !== undefined) return openLease(existing);
          const url = objectUrls.createObjectURL(decoded.staticImage ?? blob);
          let revoked = false;
          const record: CachedImage = {
            metadata: imageMetadata(
              loaded.asset,
              decoded.width,
              decoded.height,
            ),
            url,
            references: 0,
            release: () => {
              if (revoked) return;
              revoked = true;
              objectUrls.revokeObjectURL(url);
            },
          };
          images.set(assetRef, record);
          return openLease(record);
        } finally {
          safelyRelease(loaded.release);
        }
      });
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      for (const controller of requests) controller.abort();
      requests.clear();
      for (const release of [...attachments]) release();
      for (const image of images.values()) safelyRelease(image.release);
      images.clear();
    },
    snapshot() {
      return {
        disposed,
        activeRequests: requests.size,
        objectUrls: images.size,
        imageLeases: [...images.values()].reduce(
          (total, image) => total + image.references,
          0,
        ),
        pendingAttachments: attachments.size,
        failures,
      };
    },
  };
}

function imageMetadata(
  asset: PixelRoomAssetMetadata,
  width: number,
  height: number,
): WorldImageMetadata {
  return {
    assetRef: asset.assetRef,
    kind: "image",
    mimeType: asset.mimeType,
    displayName: asset.displayName,
    sizeBytes: asset.sizeBytes,
    width,
    height,
  };
}

/** Signature and dimensions are checked before the browser allocates decoded pixels. */
export function inspectWorldImageBytes(bytes: Uint8Array): ImageFormat {
  validateByteSize(bytes.byteLength);
  let result: ImageFormat | null = null;
  if (
    bytes.length >= 33 &&
    matches(bytes, 0, [137, 80, 78, 71, 13, 10, 26, 10]) &&
    fourCC(bytes, 12) === "IHDR"
  ) {
    if (uint32(bytes, 8) !== 13) throw unsupportedImage();
    let animated = false;
    let offset = 8;
    while (offset + 12 <= bytes.length) {
      const length = uint32(bytes, offset);
      if (offset + length + 12 > bytes.length) throw unsupportedImage();
      if (fourCC(bytes, offset + 4) === "acTL") animated = true;
      offset += length + 12;
    }
    result = {
      mimeType: "image/png",
      extensions: ["png"],
      width: uint32(bytes, 16),
      height: uint32(bytes, 20),
      animated,
    };
  } else if (
    bytes.length >= 13 &&
    fourCC(bytes, 0) === "GIF8" &&
    (bytes[4] === 55 || bytes[4] === 57) &&
    bytes[5] === 97
  ) {
    result = {
      mimeType: "image/gif",
      extensions: ["gif"],
      width: uint16LE(bytes, 6),
      height: uint16LE(bytes, 8),
      animated: true,
    };
  } else if (bytes.length >= 4 && bytes[0] === 255 && bytes[1] === 216) {
    let offset = 2;
    while (offset + 3 < bytes.length) {
      if (bytes[offset] !== 255) throw unsupportedImage();
      while (bytes[offset] === 255) offset += 1;
      const marker = bytes[offset];
      offset += 1;
      if (marker === undefined || marker === 217 || marker === 218) break;
      if (marker === 1 || (marker >= 208 && marker <= 215)) continue;
      const length = ((bytes[offset] ?? 0) << 8) | (bytes[offset + 1] ?? 0);
      if (length < 2 || offset + length > bytes.length)
        throw unsupportedImage();
      if (
        [
          192, 193, 194, 195, 197, 198, 199, 201, 202, 203, 205, 206, 207,
        ].includes(marker)
      ) {
        if (length < 8) throw unsupportedImage();
        result = {
          mimeType: "image/jpeg",
          extensions: ["jpg", "jpeg"],
          width: ((bytes[offset + 5] ?? 0) << 8) | (bytes[offset + 6] ?? 0),
          height: ((bytes[offset + 3] ?? 0) << 8) | (bytes[offset + 4] ?? 0),
          animated: false,
        };
        break;
      }
      offset += length;
    }
  } else if (
    bytes.length >= 20 &&
    fourCC(bytes, 0) === "RIFF" &&
    fourCC(bytes, 8) === "WEBP"
  ) {
    if (uint32LE(bytes, 4) + 8 > bytes.length) throw unsupportedImage();
    let offset = 12;
    let width = 0;
    let height = 0;
    let animated = false;
    while (offset + 8 <= bytes.length) {
      const tag = fourCC(bytes, offset);
      const length = uint32LE(bytes, offset + 4);
      const start = offset + 8;
      if (start + length > bytes.length) throw unsupportedImage();
      if (tag === "VP8X" && length >= 10) {
        animated = ((bytes[start] ?? 0) & 2) !== 0;
        width = uint24LE(bytes, start + 4) + 1;
        height = uint24LE(bytes, start + 7) + 1;
      } else if (
        tag === "VP8 " &&
        length >= 10 &&
        matches(bytes, start + 3, [157, 1, 42])
      ) {
        width ||= uint16LE(bytes, start + 6) & 16_383;
        height ||= uint16LE(bytes, start + 8) & 16_383;
      } else if (tag === "VP8L" && length >= 5 && bytes[start] === 47) {
        const packed = uint32LE(bytes, start + 1);
        width ||= (packed & 16_383) + 1;
        height ||= ((packed >>> 14) & 16_383) + 1;
      } else if (tag === "ANIM" || tag === "ANMF") {
        animated = true;
      }
      offset = start + length + (length % 2);
    }
    result = {
      mimeType: "image/webp",
      extensions: ["webp"],
      width,
      height,
      animated,
    };
  }
  if (result === null) throw unsupportedImage();
  validateDimensions(result.width, result.height);
  return result;
}

async function decodeWorldImage(
  blob: Blob,
  signal: AbortSignal,
  flattenAnimation: boolean,
): Promise<Readonly<{ width: number; height: number; staticImage?: Blob }>> {
  throwIfAborted(signal);
  if (typeof globalThis.createImageBitmap === "function") {
    let bitmap: ImageBitmap;
    try {
      bitmap = await abortable(
        globalThis.createImageBitmap(blob),
        signal,
        (late) => late.close(),
      );
    } catch (error) {
      if (signal.aborted) throw error;
      throw new WorldImageImportError(
        "decode_failed",
        "The image could not be decoded.",
      );
    }
    try {
      validateDimensions(bitmap.width, bitmap.height);
      const staticImage = flattenAnimation
        ? await rasterizeFirstImage(bitmap, bitmap.width, bitmap.height, signal)
        : undefined;
      return {
        width: bitmap.width,
        height: bitmap.height,
        ...(staticImage === undefined ? {} : { staticImage }),
      };
    } finally {
      bitmap.close();
    }
  }
  if (typeof document === "undefined")
    throw new WorldImageImportError(
      "decode_failed",
      "This environment cannot decode images.",
    );
  const url = URL.createObjectURL(blob);
  const image = document.createElement("img");
  image.src = url;
  try {
    await abortable(image.decode(), signal);
    validateDimensions(image.naturalWidth, image.naturalHeight);
    const staticImage = flattenAnimation
      ? await rasterizeFirstImage(
          image,
          image.naturalWidth,
          image.naturalHeight,
          signal,
        )
      : undefined;
    return {
      width: image.naturalWidth,
      height: image.naturalHeight,
      ...(staticImage === undefined ? {} : { staticImage }),
    };
  } finally {
    image.removeAttribute("src");
    URL.revokeObjectURL(url);
  }
}

async function rasterizeFirstImage(
  source: CanvasImageSource,
  width: number,
  height: number,
  signal: AbortSignal,
): Promise<Blob> {
  throwIfAborted(signal);
  if (typeof OffscreenCanvas !== "undefined") {
    const canvas = new OffscreenCanvas(width, height);
    const context = canvas.getContext("2d");
    if (context === null)
      throw new WorldImageImportError(
        "decode_failed",
        "A static image could not be created.",
      );
    context.drawImage(source, 0, 0);
    return abortable(canvas.convertToBlob({ type: "image/png" }), signal);
  }
  if (typeof document === "undefined")
    throw new WorldImageImportError(
      "decode_failed",
      "A static image could not be created.",
    );
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (context === null)
    throw new WorldImageImportError(
      "decode_failed",
      "A static image could not be created.",
    );
  context.drawImage(source, 0, 0);
  return abortable(
    new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((result) => {
        if (result === null)
          reject(
            new WorldImageImportError(
              "decode_failed",
              "A static image could not be encoded.",
            ),
          );
        else resolve(result);
      }, "image/png");
    }),
    signal,
  );
}

function validateDescriptor(
  displayName: string,
  mimeType: string,
  format: ImageFormat,
): void {
  const name = displayName.trim();
  const extension = name.slice(name.lastIndexOf(".") + 1).toLowerCase();
  const forbiddenName =
    name.includes("/") ||
    name.includes("\\") ||
    [...name].some((character) => {
      const code = character.codePointAt(0) ?? 0;
      return code < 32 || code === 127;
    });
  if (
    !name ||
    name.length > 256 ||
    forbiddenName ||
    !format.extensions.includes(extension)
  ) {
    throw new WorldImageImportError(
      "unsupported_image",
      "The image name must match its PNG, JPEG, WebP or GIF format.",
    );
  }
  if (mimeType !== "" && mimeType.trim().toLowerCase() !== format.mimeType) {
    throw new WorldImageImportError(
      "unsupported_image",
      "The image MIME type does not match its bytes.",
    );
  }
}

function validateDimensions(width: number, height: number): void {
  if (
    !Number.isSafeInteger(width) ||
    !Number.isSafeInteger(height) ||
    width < 1 ||
    height < 1 ||
    width > WORLD_IMAGE_MAX_DIMENSION ||
    height > WORLD_IMAGE_MAX_DIMENSION ||
    width * height > WORLD_IMAGE_MAX_PIXELS
  ) {
    throw new WorldImageImportError(
      "invalid_dimensions",
      "Pixel room images must fit within 4096 by 4096 decoded pixels.",
    );
  }
}

function validateByteSize(sizeBytes: number): void {
  if (!Number.isSafeInteger(sizeBytes) || sizeBytes < 1)
    throw new WorldImageImportError("asset_empty", "The image is empty.");
  if (sizeBytes > PIXEL_ROOM_IMAGE_MAX_BYTES)
    throw new WorldImageImportError(
      "asset_too_large",
      "Pixel room images may not exceed 16 MiB.",
    );
}

function unsupportedImage(): WorldImageImportError {
  return new WorldImageImportError(
    "unsupported_image",
    "The bytes are not a supported PNG, JPEG, WebP or GIF image.",
  );
}

function abortError(): DOMException {
  return new DOMException(
    "The pixel room image operation was cancelled.",
    "AbortError",
  );
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) throw abortError();
}

function abortable<T>(
  promise: Promise<T>,
  signal: AbortSignal,
  onLateResult?: (value: T) => void,
): Promise<T> {
  const discard = (value: T) => {
    try {
      onLateResult?.(value);
    } catch {
      // Late cleanup must not create an unhandled rejection after view disposal.
    }
  };
  if (signal.aborted) {
    void promise.then(discard, () => undefined);
    return Promise.reject(abortError());
  }
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    const abort = () => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", abort);
      reject(abortError());
    };
    signal.addEventListener("abort", abort, { once: true });
    void promise.then(
      (value) => {
        if (settled) {
          discard(value);
          return;
        }
        settled = true;
        signal.removeEventListener("abort", abort);
        resolve(value);
      },
      (error: unknown) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", abort);
        reject(error);
      },
    );
  });
}

function matches(
  bytes: Uint8Array,
  offset: number,
  signature: ReadonlyArray<number>,
): boolean {
  return signature.every((byte, index) => bytes[offset + index] === byte);
}

function fourCC(bytes: Uint8Array, offset: number): string {
  return String.fromCharCode(
    bytes[offset] ?? 0,
    bytes[offset + 1] ?? 0,
    bytes[offset + 2] ?? 0,
    bytes[offset + 3] ?? 0,
  );
}

function uint32(bytes: Uint8Array, offset: number): number {
  return (
    (bytes[offset] ?? 0) * 16_777_216 +
    ((bytes[offset + 1] ?? 0) << 16) +
    ((bytes[offset + 2] ?? 0) << 8) +
    (bytes[offset + 3] ?? 0)
  );
}

function uint32LE(bytes: Uint8Array, offset: number): number {
  return (
    (bytes[offset] ?? 0) +
    ((bytes[offset + 1] ?? 0) << 8) +
    ((bytes[offset + 2] ?? 0) << 16) +
    (bytes[offset + 3] ?? 0) * 16_777_216
  );
}

function uint24LE(bytes: Uint8Array, offset: number): number {
  return (
    (bytes[offset] ?? 0) +
    ((bytes[offset + 1] ?? 0) << 8) +
    ((bytes[offset + 2] ?? 0) << 16)
  );
}

function uint16LE(bytes: Uint8Array, offset: number): number {
  return (bytes[offset] ?? 0) + ((bytes[offset + 1] ?? 0) << 8);
}
