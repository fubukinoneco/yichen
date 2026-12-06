import type {
  PixelRoomAssetKind,
  PixelRoomAssetPort,
  PixelRoomAttachmentSelectionLease,
  PixelRoomEphemeralAssetLease,
} from "../modules/pixel-room/runtime-contracts.js";
import { requireStandardFilePickerTool } from "../tools/standard-tools/system-file-picker.js";
import { DesktopRuntimeError } from "./ipc-client.js";
import type {
  ServerPixelRoomResourceInvoke,
  ServerPixelRoomResourceInvokeRequest,
} from "./server-pixel-room-runtime-port.js";
export type {
  ServerPixelRoomResourceInvoke,
  ServerPixelRoomResourceInvokeRequest,
} from "./server-pixel-room-runtime-port.js";

export const PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION =
  "pixel_room.asset.upload.begin";
export const PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION =
  "pixel_room.asset.upload.chunk";
export const PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION =
  "pixel_room.asset.upload.commit";
export const PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION =
  "pixel_room.asset.upload.abort";
export const PIXEL_ROOM_ASSET_DESCRIBE_OPERATION = "pixel_room.asset.describe";
export const PIXEL_ROOM_ASSET_READ_RANGE_OPERATION =
  "pixel_room.asset.read_range";
export const PIXEL_ROOM_ASSET_DELETE_OPERATION = "pixel_room.asset.delete";

const UPLOAD_CHUNK_BYTES = 45 * 1024;
const READ_RANGE_BYTES = 64 * 1024;
const IMAGE_MAX_BYTES = 16 * 1024 * 1024;
const MEDIA_MAX_BYTES = 32 * 1024 * 1024;
// The server's resource window is 60 seconds. A single legal media transfer
// can cross that window, so each individual invoke may wait through one full
// window plus a small scheduling allowance. AbortSignal still lets the caller
// cancel the wait immediately.
const MAX_RATE_LIMIT_WAIT_MS = 65_000;
const MAX_RATE_LIMIT_RETRIES = 4;

export type ServerPixelRoomFilePickerPort = Readonly<{
  select: ReturnType<typeof requireStandardFilePickerTool>["select"];
  readFile: ReturnType<typeof requireStandardFilePickerTool>["readFile"];
  releaseReferences: ReturnType<
    typeof requireStandardFilePickerTool
  >["releaseReferences"];
}>;

export function createServerPixelRoomAssetPort(
  invoke: ServerPixelRoomResourceInvoke,
  filePicker: ServerPixelRoomFilePickerPort = requireStandardFilePickerTool(),
): PixelRoomAssetPort {
  return Object.freeze({
    open: (source, expectedKind, signal) => {
      if (source.kind !== "server_resource") {
        return Promise.reject(
          assetError(
            "pixel_room.asset_source_invalid",
            "Server pixel room media must use a server resource.",
          ),
        );
      }
      return openServerPixelRoomAsset(
        invoke,
        source.reference,
        expectedKind,
        signal,
      );
    },
    selectForAttachment: (kind, options = {}) =>
      selectServerPixelRoomAsset(
        invoke,
        filePicker,
        kind,
        options.title,
        options.signal,
      ),
  });
}

export async function openServerPixelRoomAsset(
  invoke: ServerPixelRoomResourceInvoke,
  assetId: string,
  expectedKind: PixelRoomAssetKind,
  signal?: AbortSignal,
): Promise<PixelRoomEphemeralAssetLease> {
  requireLowerHex(assetId, 32, "asset id");
  throwIfAborted(signal);
  const describe = await invokeWithRateLimit(
    invoke,
    {
      operation: PIXEL_ROOM_ASSET_DESCRIBE_OPERATION,
      capability: "read",
      arguments: { asset_id: assetId },
    },
    signal,
  );
  throwIfAborted(signal);
  expectKeys(describe, ["asset"], "asset description envelope");
  const metadata = parseAssetMetadata(describe.asset);
  if (
    metadata.assetId !== assetId ||
    metadata.kind !== expectedKind ||
    metadata.state !== "ready"
  ) {
    throw assetError(
      "pixel_room.asset_type_mismatch",
      "Server pixel room media does not match the requested content.",
    );
  }
  const maximum = assetByteLimit(expectedKind);
  if (metadata.byteLength > maximum) {
    throw assetError(
      "pixel_room.asset_too_large",
      "Server pixel room media exceeds the in-memory limit.",
    );
  }

  const bytes = new Uint8Array(metadata.byteLength);
  let offset = 0;
  try {
    while (offset < bytes.byteLength) {
      throwIfAborted(signal);
      const payload = await invokeWithRateLimit(
        invoke,
        {
          operation: PIXEL_ROOM_ASSET_READ_RANGE_OPERATION,
          capability: "read",
          arguments: {
            asset_id: assetId,
            byte_offset: offset,
            max_bytes: Math.min(READ_RANGE_BYTES, bytes.byteLength - offset),
          },
        },
        signal,
      );
      throwIfAborted(signal);
      expectKeys(payload, ["range"], "asset range envelope");
      const range = parseAssetRange(payload.range);
      if (range.assetId !== assetId || range.byteOffset !== offset) {
        throw invalidAssetPayload("Server asset range cursor does not match.");
      }
      const chunk = decodeBase64Url(range.bytesBase64);
      if (
        chunk.byteLength === 0 ||
        range.nextByteOffset !== offset + chunk.byteLength ||
        range.nextByteOffset > bytes.byteLength ||
        range.eof !== (range.nextByteOffset === bytes.byteLength)
      ) {
        chunk.fill(0);
        throw invalidAssetPayload("Server asset range length is invalid.");
      }
      bytes.set(chunk, offset);
      chunk.fill(0);
      offset = range.nextByteOffset;
    }
    const digest = await sha256Hex(bytes);
    throwIfAborted(signal);
    if (digest !== metadata.sha256) {
      throw assetError(
        "pixel_room.asset_integrity_failed",
        "Server pixel room media failed its integrity check.",
      );
    }
  } catch (error) {
    bytes.fill(0);
    throw error;
  }

  let released = false;
  return {
    asset: {
      assetRef: metadata.assetId,
      kind: metadata.kind,
      mimeType: metadata.mimeType,
      displayName: metadata.displayName,
      sizeBytes: metadata.byteLength,
      bytes,
    },
    release: () => {
      if (released) return;
      released = true;
      bytes.fill(0);
    },
  };
}

async function selectServerPixelRoomAsset(
  invoke: ServerPixelRoomResourceInvoke,
  filePicker: ServerPixelRoomFilePickerPort,
  kind: PixelRoomAssetKind,
  title: string | undefined,
  signal: AbortSignal | undefined,
): Promise<PixelRoomAttachmentSelectionLease | null> {
  throwIfAborted(signal);
  const selection = await filePicker.select({
    request_id: `pixel-room-server-${secureHex(16)}`,
    mode: "files",
    multiple: false,
    recursive: false,
    title: title ?? null,
    filters: [assetFilter(kind)],
    purpose: `pixel_room.server_asset.${kind}`,
  });
  const references = selection.items.map((item) => item.item_ref);
  let bytes: Uint8Array | null = null;
  try {
    throwIfAborted(signal);
    if (selection.status === "cancelled") return null;
    const item = selection.items[0];
    if (
      selection.status !== "selected" ||
      selection.items.length !== 1 ||
      item?.kind !== "file"
    ) {
      throw assetError(
        "pixel_room.file_selection_invalid",
        "The standard file picker did not return one readable file.",
      );
    }
    const descriptor = assetDescriptor(kind, item.display_name);
    bytes = await filePicker.readFile(item.item_ref, {
      maxBytes: assetByteLimit(kind),
      ...(signal === undefined ? {} : { signal }),
    });
    throwIfAborted(signal);
    if (bytes.byteLength === 0 || bytes.byteLength > assetByteLimit(kind)) {
      throw assetError(
        "pixel_room.asset_too_large",
        "The selected server pixel room media has an invalid size.",
      );
    }
    return await uploadServerPixelRoomAsset(
      invoke,
      {
        kind,
        mimeType: descriptor.mimeType,
        displayName: descriptor.displayName,
        bytes,
      },
      signal,
    );
  } finally {
    bytes?.fill(0);
    if (references.length > 0) {
      await filePicker.releaseReferences(references).catch(() => undefined);
    }
  }
}

export async function uploadServerPixelRoomAsset(
  invoke: ServerPixelRoomResourceInvoke,
  input: Readonly<{
    kind: PixelRoomAssetKind;
    mimeType: string;
    displayName: string;
    bytes: Uint8Array;
    purpose?: "content" | "material";
  }>,
  signal?: AbortSignal,
): Promise<PixelRoomAttachmentSelectionLease> {
  const descriptor = assetDescriptor(
    input.kind,
    input.displayName,
    input.mimeType,
  );
  if (
    input.bytes.byteLength === 0 ||
    input.bytes.byteLength > assetByteLimit(input.kind)
  ) {
    throw assetError(
      "pixel_room.asset_too_large",
      "The selected server pixel room media has an invalid size.",
    );
  }
  throwIfAborted(signal);
  const digest = await sha256Hex(input.bytes);
  throwIfAborted(signal);
  let uploadId: string | null = null;
  let createdAssetId: string | null = null;
  let committedAssetId: string | null = null;
  try {
    const begin = await invokeMutation(
      invoke,
      PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION,
      {
        purpose: input.purpose ?? "content",
        asset_kind: input.kind,
        mime_type: descriptor.mimeType,
        display_name: descriptor.displayName,
        byte_length: input.bytes.byteLength,
        sha256: digest,
      },
      signal,
    );
    throwIfAborted(signal);
    expectKeys(begin, ["upload_session"], "asset upload begin envelope");
    const upload = parseUploadSession(begin.upload_session);
    uploadId = upload.uploadId;
    createdAssetId = upload.asset.assetId;
    if (
      upload.receivedByteLength !== 0 ||
      upload.asset.kind !== input.kind ||
      upload.asset.mimeType !== descriptor.mimeType ||
      upload.asset.displayName !== descriptor.displayName ||
      upload.asset.byteLength !== input.bytes.byteLength ||
      upload.asset.sha256 !== digest ||
      upload.asset.state !== "pending"
    ) {
      throw invalidAssetPayload("Server asset upload session does not match.");
    }

    for (
      let offset = 0, chunkIndex = 0;
      offset < input.bytes.byteLength;
      offset += UPLOAD_CHUNK_BYTES, chunkIndex += 1
    ) {
      throwIfAborted(signal);
      const chunk = input.bytes.subarray(
        offset,
        Math.min(offset + UPLOAD_CHUNK_BYTES, input.bytes.byteLength),
      );
      const chunkDigest = await sha256Hex(chunk);
      throwIfAborted(signal);
      const payload = await invokeMutation(
        invoke,
        PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION,
        {
          upload_id: uploadId,
          chunk_index: chunkIndex,
          byte_offset: offset,
          chunk_base64: encodeBase64Url(chunk),
          chunk_sha256: chunkDigest,
        },
        signal,
      );
      throwIfAborted(signal);
      expectKeys(payload, ["progress"], "asset upload chunk envelope");
      const progress = parseUploadProgress(payload.progress);
      const expectedReceived = Math.min(
        offset + UPLOAD_CHUNK_BYTES,
        input.bytes.byteLength,
      );
      if (
        progress.uploadId !== uploadId ||
        progress.receivedByteLength !== expectedReceived ||
        progress.expectedByteLength !== input.bytes.byteLength
      ) {
        throw invalidAssetPayload("Server asset upload progress is invalid.");
      }
    }

    const commit = await invokeMutation(
      invoke,
      PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION,
      { upload_id: uploadId },
      signal,
    );
    throwIfAborted(signal);
    expectKeys(commit, ["asset"], "asset upload commit envelope");
    const asset = parseAssetMetadata(commit.asset);
    if (
      asset.kind !== input.kind ||
      asset.mimeType !== descriptor.mimeType ||
      asset.displayName !== descriptor.displayName ||
      asset.byteLength !== input.bytes.byteLength ||
      asset.sha256 !== digest ||
      asset.state !== "ready"
    ) {
      throw invalidAssetPayload("Committed server asset does not match.");
    }
    committedAssetId = asset.assetId;
    return createAttachmentLease(invoke, asset);
  } catch (error) {
    if (committedAssetId !== null) {
      await deleteAsset(invoke, committedAssetId).catch(() => undefined);
    } else {
      if (uploadId !== null) {
        await abortUpload(invoke, uploadId).catch(() => undefined);
      }
      if (createdAssetId !== null) {
        await deleteAsset(invoke, createdAssetId).catch(() => undefined);
      }
    }
    throw error;
  }
}

function createAttachmentLease(
  invoke: ServerPixelRoomResourceInvoke,
  asset: AssetMetadata,
): PixelRoomAttachmentSelectionLease {
  let adopted = false;
  let deleted = false;
  let deletePromise: Promise<void> | null = null;
  return {
    asset: {
      assetRef: asset.assetId,
      kind: asset.kind,
      mimeType: asset.mimeType,
      displayName: asset.displayName,
      sizeBytes: asset.byteLength,
    },
    adopt: async () => {
      if (deleted) {
        throw assetError(
          "pixel_room.asset_deleted",
          "The uploaded server asset has already been discarded.",
        );
      }
      adopted = true;
    },
    abort: async () => {
      if (adopted || deleted) return;
      deletePromise ??= deleteAsset(invoke, asset.assetId).then(() => {
        deleted = true;
      });
      await deletePromise;
    },
    release: () => undefined,
  };
}

async function abortUpload(
  invoke: ServerPixelRoomResourceInvoke,
  uploadId: string,
): Promise<void> {
  const payload = await invokeMutation(
    invoke,
    PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION,
    { upload_id: uploadId },
  );
  expectKeys(payload, ["progress"], "asset upload abort envelope");
  const progress = parseUploadProgress(payload.progress);
  if (progress.uploadId !== uploadId) {
    throw invalidAssetPayload("Aborted upload id does not match.");
  }
}

async function deleteAsset(
  invoke: ServerPixelRoomResourceInvoke,
  assetId: string,
): Promise<void> {
  const payload = await invokeMutation(
    invoke,
    PIXEL_ROOM_ASSET_DELETE_OPERATION,
    { asset_id: assetId },
  );
  expectKeys(payload, ["asset"], "asset delete envelope");
  const asset = parseAssetMetadata(payload.asset);
  if (asset.assetId !== assetId || asset.state !== "removed") {
    throw invalidAssetPayload("Deleted asset response does not match.");
  }
}

export async function deleteServerPixelRoomAsset(
  invoke: ServerPixelRoomResourceInvoke,
  assetId: string,
): Promise<void> {
  requireLowerHex(assetId, 32, "asset id");
  await deleteAsset(invoke, assetId);
}

export { invokeWithRateLimit as invokeServerPixelRoomResourceWithRateLimit };

async function invokeWithRateLimit(
  invoke: ServerPixelRoomResourceInvoke,
  request: ServerPixelRoomResourceInvokeRequest,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  let waitedMs = 0;
  for (let attempt = 0; ; attempt += 1) {
    throwIfAborted(signal);
    try {
      const result = await invoke(request);
      throwIfAborted(signal);
      return result;
    } catch (error) {
      const delayMs = resourceRetryDelayMs(error);
      if (
        delayMs === null ||
        attempt >= MAX_RATE_LIMIT_RETRIES ||
        waitedMs + delayMs > MAX_RATE_LIMIT_WAIT_MS
      ) {
        throw error;
      }
      await abortableDelay(delayMs, signal);
      waitedMs += delayMs;
    }
  }
}

function resourceRetryDelayMs(error: unknown): number | null {
  if (
    error instanceof DesktopRuntimeError &&
    error.code === "remote.resource_rate_limited"
  ) {
    if (error.retryAfterMs !== null) return error.retryAfterMs;
    return error.retryAfterUnixMs === null
      ? null
      : Math.max(0, error.retryAfterUnixMs - Date.now());
  }
  if (!(error instanceof Error) || !("code" in error)) return null;
  if (error.code !== "remote.resource_rate_limited") return null;
  if (
    "retryAfterMs" in error &&
    Number.isSafeInteger(error.retryAfterMs) &&
    Number(error.retryAfterMs) >= 0
  ) {
    return Number(error.retryAfterMs);
  }
  if (
    "retryAfterUnixMs" in error &&
    Number.isSafeInteger(error.retryAfterUnixMs) &&
    Number(error.retryAfterUnixMs) > 0
  ) {
    return Math.max(0, Number(error.retryAfterUnixMs) - Date.now());
  }
  return null;
}

function abortableDelay(
  delayMs: number,
  signal: AbortSignal | undefined,
): Promise<void> {
  throwIfAborted(signal);
  if (delayMs <= 0) {
    return Promise.resolve();
  }
  return new Promise((resolve, reject) => {
    const abort = () => {
      globalThis.clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      reject(
        assetError("aborted", "Server pixel room media operation was aborted."),
      );
    };
    const timer = globalThis.setTimeout(() => {
      signal?.removeEventListener("abort", abort);
      resolve();
    }, delayMs);
    signal?.addEventListener("abort", abort, { once: true });
  });
}

async function invokeMutation(
  invoke: ServerPixelRoomResourceInvoke,
  operation: string,
  argumentsValue: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const mutationId = secureHex(16);
  return invokeWithRateLimit(
    invoke,
    {
      operation,
      capability: "write",
      idempotencyKey: mutationId,
      arguments: { mutation_id: mutationId, ...argumentsValue },
    },
    signal,
  );
}

type AssetMetadata = Readonly<{
  assetId: string;
  ownerMemberId: string;
  purpose: "content" | "material";
  kind: PixelRoomAssetKind;
  mimeType: string;
  displayName: string;
  byteLength: number;
  sha256: string;
  state: "pending" | "ready" | "removed";
  createdAtUnixMs: number;
  updatedAtUnixMs: number;
}>;

function parseAssetMetadata(value: unknown): AssetMetadata {
  const asset = requiredRecord(value, "asset metadata");
  expectKeys(
    asset,
    [
      "asset_id",
      "owner_member_id",
      "purpose",
      "asset_kind",
      "mime_type",
      "display_name",
      "byte_length",
      "sha256",
      "state",
      "created_at_unix_ms",
      "updated_at_unix_ms",
    ],
    "asset metadata",
  );
  const kind = parseAssetKind(asset.asset_kind);
  const purpose = asset.purpose;
  const state = asset.state;
  if (purpose !== "content" && purpose !== "material") {
    throw invalidAssetPayload("Server asset purpose is invalid.");
  }
  if (state !== "pending" && state !== "ready" && state !== "removed") {
    throw invalidAssetPayload("Server asset state is invalid.");
  }
  const byteLength = positiveInteger(asset.byte_length, "asset byte length");
  const createdAtUnixMs = positiveInteger(
    asset.created_at_unix_ms,
    "asset creation time",
  );
  const updatedAtUnixMs = positiveInteger(
    asset.updated_at_unix_ms,
    "asset update time",
  );
  if (updatedAtUnixMs < createdAtUnixMs || byteLength > assetByteLimit(kind)) {
    throw invalidAssetPayload("Server asset metadata bounds are invalid.");
  }
  return {
    assetId: requireLowerHex(asset.asset_id, 32, "asset id"),
    ownerMemberId: requireLowerHex(asset.owner_member_id, 32, "asset owner id"),
    purpose,
    kind,
    mimeType: requireMimeType(asset.mime_type, kind),
    displayName: requireDisplayName(asset.display_name),
    byteLength,
    sha256: requireLowerHex(asset.sha256, 64, "asset digest"),
    state,
    createdAtUnixMs,
    updatedAtUnixMs,
  };
}

function parseUploadSession(value: unknown) {
  const session = requiredRecord(value, "asset upload session");
  expectKeys(
    session,
    ["upload_id", "asset", "received_byte_length", "expires_at_unix_ms"],
    "asset upload session",
  );
  const asset = parseAssetMetadata(session.asset);
  const receivedByteLength = nonNegativeInteger(
    session.received_byte_length,
    "received byte length",
  );
  const expiresAtUnixMs = positiveInteger(
    session.expires_at_unix_ms,
    "upload expiry",
  );
  if (
    receivedByteLength > asset.byteLength ||
    expiresAtUnixMs <= asset.createdAtUnixMs
  ) {
    throw invalidAssetPayload(
      "Server asset upload session bounds are invalid.",
    );
  }
  return {
    uploadId: requireLowerHex(session.upload_id, 32, "upload id"),
    asset,
    receivedByteLength,
    expiresAtUnixMs,
  };
}

function parseUploadProgress(value: unknown) {
  const progress = requiredRecord(value, "asset upload progress");
  expectKeys(
    progress,
    ["upload_id", "received_byte_length", "expected_byte_length"],
    "asset upload progress",
  );
  const receivedByteLength = nonNegativeInteger(
    progress.received_byte_length,
    "received byte length",
  );
  const expectedByteLength = positiveInteger(
    progress.expected_byte_length,
    "expected byte length",
  );
  if (receivedByteLength > expectedByteLength) {
    throw invalidAssetPayload("Server asset upload progress exceeds its size.");
  }
  return {
    uploadId: requireLowerHex(progress.upload_id, 32, "upload id"),
    receivedByteLength,
    expectedByteLength,
  };
}

function parseAssetRange(value: unknown) {
  const range = requiredRecord(value, "asset range");
  expectKeys(
    range,
    ["asset_id", "byte_offset", "bytes_base64", "next_byte_offset", "eof"],
    "asset range",
  );
  if (
    typeof range.bytes_base64 !== "string" ||
    typeof range.eof !== "boolean"
  ) {
    throw invalidAssetPayload("Server asset range encoding is invalid.");
  }
  const byteOffset = nonNegativeInteger(range.byte_offset, "asset byte offset");
  const nextByteOffset = nonNegativeInteger(
    range.next_byte_offset,
    "next asset byte offset",
  );
  if (nextByteOffset < byteOffset) {
    throw invalidAssetPayload("Server asset range cursor moved backwards.");
  }
  return {
    assetId: requireLowerHex(range.asset_id, 32, "asset id"),
    byteOffset,
    bytesBase64: range.bytes_base64,
    nextByteOffset,
    eof: range.eof,
  };
}

function assetDescriptor(
  kind: PixelRoomAssetKind,
  displayNameValue: string,
  suppliedMimeType?: string,
) {
  const displayName = requireDisplayName(displayNameValue);
  const separator = displayName.lastIndexOf(".");
  const extension =
    separator > 0 && separator < displayName.length - 1
      ? displayName.slice(separator + 1).toLowerCase()
      : "";
  const mimeType = ASSET_MIME_TYPES[kind][extension];
  if (
    mimeType === undefined ||
    (suppliedMimeType !== undefined && suppliedMimeType !== mimeType)
  ) {
    throw assetError(
      "pixel_room.asset_type_unsupported",
      `The selected .${extension || "unknown"} file is not supported for ${kind}.`,
    );
  }
  return { displayName, mimeType };
}

const ASSET_MIME_TYPES: Readonly<
  Record<PixelRoomAssetKind, Readonly<Record<string, string>>>
> = Object.freeze({
  image: Object.freeze({
    gif: "image/gif",
    jpeg: "image/jpeg",
    jpg: "image/jpeg",
    png: "image/png",
    webp: "image/webp",
  }),
  audio: Object.freeze({
    m4a: "audio/mp4",
    mp3: "audio/mpeg",
    oga: "audio/ogg",
    ogg: "audio/ogg",
    wav: "audio/wav",
  }),
  video: Object.freeze({
    mov: "video/quicktime",
    mp4: "video/mp4",
    webm: "video/webm",
  }),
});

function assetFilter(kind: PixelRoomAssetKind) {
  return {
    name: kind === "image" ? "Images" : kind === "audio" ? "Audio" : "Video",
    extensions: Object.keys(ASSET_MIME_TYPES[kind]).sort(),
  };
}

function parseAssetKind(value: unknown): PixelRoomAssetKind {
  if (value === "image" || value === "audio" || value === "video") return value;
  throw invalidAssetPayload("Server asset kind is invalid.");
}

function requireMimeType(value: unknown, kind: PixelRoomAssetKind): string {
  if (
    typeof value !== "string" ||
    !Object.values(ASSET_MIME_TYPES[kind]).includes(value)
  ) {
    throw invalidAssetPayload("Server asset MIME type is invalid.");
  }
  return value;
}

function requireDisplayName(value: unknown): string {
  if (
    typeof value !== "string" ||
    value.trim().length === 0 ||
    Array.from(value).length > 128 ||
    value.includes("/") ||
    value.includes("\\") ||
    Array.from(value).some(isControl)
  ) {
    throw invalidAssetPayload("Server asset display name is invalid.");
  }
  return value;
}

function assetByteLimit(kind: PixelRoomAssetKind): number {
  return kind === "image" ? IMAGE_MAX_BYTES : MEDIA_MAX_BYTES;
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    throw assetError(
      "pixel_room.crypto_unavailable",
      "Secure hashing is unavailable for server pixel room media.",
    );
  }
  const owned = new Uint8Array(bytes.byteLength);
  owned.set(bytes);
  try {
    const digest = new Uint8Array(await subtle.digest("SHA-256", owned));
    return Array.from(digest, (byte) =>
      byte.toString(16).padStart(2, "0"),
    ).join("");
  } finally {
    owned.fill(0);
  }
}

function encodeBase64Url(bytes: Uint8Array): string {
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 8_192) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 8_192));
  }
  return globalThis
    .btoa(binary)
    .replace(/\+/gu, "-")
    .replace(/\//gu, "_")
    .replace(/=+$/gu, "");
}

function decodeBase64Url(value: string): Uint8Array {
  if (
    value.length > Math.ceil((READ_RANGE_BYTES * 4) / 3) ||
    value.length % 4 === 1 ||
    !/^[A-Za-z0-9_-]*$/u.test(value)
  ) {
    throw invalidAssetPayload("Server asset range is not unpadded base64url.");
  }
  const standard = value.replace(/-/gu, "+").replace(/_/gu, "/");
  const padded = standard.padEnd(Math.ceil(standard.length / 4) * 4, "=");
  let binary: string;
  try {
    binary = globalThis.atob(padded);
  } catch {
    throw invalidAssetPayload("Server asset range could not be decoded.");
  }
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

function secureHex(byteLength: number): string {
  const crypto = globalThis.crypto;
  if (crypto === undefined) {
    throw assetError(
      "pixel_room.crypto_unavailable",
      "Secure randomness is unavailable for server pixel room media.",
    );
  }
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const bytes = crypto.getRandomValues(new Uint8Array(byteLength));
    if (bytes.some((byte) => byte !== 0)) {
      return Array.from(bytes, (byte) =>
        byte.toString(16).padStart(2, "0"),
      ).join("");
    }
  }
  throw assetError(
    "pixel_room.crypto_unavailable",
    "Secure randomness returned an invalid server asset key.",
  );
}

function requireLowerHex(
  value: unknown,
  length: number,
  label: string,
): string {
  if (
    typeof value !== "string" ||
    value.length !== length ||
    !/^[0-9a-f]+$/u.test(value) ||
    /^0+$/u.test(value)
  ) {
    throw invalidAssetPayload(`Server ${label} is invalid.`);
  }
  return value;
}

function positiveInteger(value: unknown, label: string): number {
  if (!Number.isSafeInteger(value) || Number(value) <= 0) {
    throw invalidAssetPayload(`Server ${label} is invalid.`);
  }
  return Number(value);
}

function nonNegativeInteger(value: unknown, label: string): number {
  if (!Number.isSafeInteger(value) || Number(value) < 0) {
    throw invalidAssetPayload(`Server ${label} is invalid.`);
  }
  return Number(value);
}

function requiredRecord(
  value: unknown,
  label: string,
): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw invalidAssetPayload(`Server ${label} is invalid.`);
  }
  return value as Record<string, unknown>;
}

function expectKeys(
  value: Record<string, unknown>,
  keys: ReadonlyArray<string>,
  label: string,
): void {
  const expected = new Set(keys);
  if (
    Object.keys(value).length !== keys.length ||
    keys.some((key) => !(key in value)) ||
    Object.keys(value).some((key) => !expected.has(key))
  ) {
    throw invalidAssetPayload(`Server ${label} fields are invalid.`);
  }
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) {
    throw assetError(
      "aborted",
      "Server pixel room media operation was aborted.",
    );
  }
}

function isControl(value: string): boolean {
  const code = value.codePointAt(0) ?? 0;
  return code <= 0x1f || (code >= 0x7f && code <= 0x9f);
}

function invalidAssetPayload(message: string): ServerPixelRoomAssetError {
  return assetError("invalid_payload", message);
}

function assetError(code: string, message: string): ServerPixelRoomAssetError {
  return new ServerPixelRoomAssetError(code, message);
}

export class ServerPixelRoomAssetError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "ServerPixelRoomAssetError";
    this.code = code;
  }
}
