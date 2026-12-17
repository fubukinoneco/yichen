import type { InteractiveSession } from "./interactive-conversation-runtime.js";
import { designScope, designTarget } from "./interactive-design-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const designVideoMaxBytes = 16 * 1024 * 1024;
const chunkLimit = 1024 * 1024;
const maxCount = 8;
const reference = /^att_[0-9a-f]{32}$/u;

export type DesignMaterial = Readonly<{
  ref: string;
  name: string;
  mime_type: "video/mp4" | "image/png";
  size_bytes: number;
  source_url?: string;
}>;
type Invoke = (nativeName: string, protocol: string, request: unknown) => Promise<unknown>;
const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

function invalid(): never {
  throw new DesktopRuntimeError("conversation.framework.design_material_unavailable", "");
}

// The host has already verified this provenance. Neither display nor export navigates to it.
export function isDesignPublicSource(value: unknown): value is string {
  if (typeof value !== "string" || value.length > 4096 || !/^https:\/\/[^\s\\?#\p{Cc}\p{Cf}]+$/u.test(value)) return false;
  try {
    const url = new URL(value);
    return !!url.hostname && !url.username && !url.password && !url.port;
  } catch { return false; }
}

function readMetadata(value: unknown): DesignMaterial {
  if (!isObject(value) || typeof value.ref !== "string" || !reference.test(value.ref) ||
      typeof value.name !== "string" || !value.name.trim() || /[\\/\p{Cc}]/u.test(value.name) ||
      (value.mime_type !== "video/mp4" && value.mime_type !== "image/png") || typeof value.size_bytes !== "number" ||
      !Number.isSafeInteger(value.size_bytes) || value.size_bytes < 16 || value.size_bytes > designVideoMaxBytes) invalid();
  if (value.mime_type === "image/png" && (value.size_bytes > 8 * 1024 * 1024 || !value.source_url)) invalid();
  const source = value.source_url;
  if (source != null && !isDesignPublicSource(source)) invalid();
  return { ref: value.ref, name: value.name, mime_type: value.mime_type, size_bytes: value.size_bytes,
    ...(source ? { source_url: source } : {}) };
}

// The native picker alone supplies a file. There is no path or URL input on this port.
export function createDesignMaterials(session: InteractiveSession, invoke: Invoke = invokeDesktopCommand) {
  const scope = designScope(designTarget(session));
  const send = (action: "select" | "list" | "remove" | "read", extra?: object) =>
    invoke("conversation_framework_design_materials_" + action, "conversation.framework.design.materials." + action,
      { ...scope, ...extra });

  return {
    async list() {
      const value = await send("list");
      if (!isObject(value) || !Array.isArray(value.materials) || value.materials.length > maxCount) invalid();
      const items = value.materials.map(readMetadata);
      if (new Set(items.map(item => item.ref)).size !== items.length) invalid();
      return items;
    },
    async select() {
      const value = await send("select");
      if (!isObject(value)) invalid();
      if (value.status === "cancelled" && value.material === null) return null;
      if (value.status !== "selected") invalid();
      const material = readMetadata(value.material);
      if (material.mime_type !== "video/mp4" || material.source_url) invalid();
      return material;
    },
    async remove(ref: string) {
      if (!reference.test(ref)) invalid();
      const value = await send("remove", { ref });
      if (!isObject(value) || value.removed !== true || value.ref !== ref) invalid();
    },
    // Playback and all three portable formats use one verified read. Stop on a change of scope or bytes.
    async read(ref: string, signal?: AbortSignal) {
      if (!reference.test(ref)) invalid();
      let result: DesignMaterial | undefined;
      let digest: string | undefined;
      let bytes: Uint8Array<ArrayBuffer> | undefined;
      for (let offset = 0; !bytes || offset < bytes.length; offset += chunkLimit) {
        signal?.throwIfAborted();
        const data = await send("read", { ref, offset });
        signal?.throwIfAborted();
        if (!isObject(data) || data.offset !== offset || typeof data.sha256 !== "string" ||
            !/^[0-9a-f]{64}$/u.test(data.sha256) || typeof data.bytes_base64 !== "string") invalid();
        const meta = readMetadata(data);
        if (meta.ref !== ref || (result && (meta.name !== result.name || meta.size_bytes !== result.size_bytes ||
            meta.source_url !== result.source_url || meta.mime_type !== result.mime_type ||
            digest !== data.sha256))) invalid();
        result ??= meta;
        bytes ??= new Uint8Array(meta.size_bytes);
        digest ??= data.sha256;
        const length = Math.min(bytes.length - offset, chunkLimit);
        if (data.bytes_base64.length !== Math.ceil(length / 3) * 4) invalid();
        const part = atob(data.bytes_base64);
        if (part.length !== length) invalid();
        for (let i = 0; i < length; i++) bytes[offset + i] = part.charCodeAt(i);
      }
      if (!result || !bytes || !digest) invalid();
      const verified = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
      signal?.throwIfAborted();
      if (Array.from(verified, value => value.toString(16).padStart(2, "0")).join("") !== digest) invalid();
      return { ...result, bytes };
    },
  };
}

export type DesignMaterialsPort = ReturnType<typeof createDesignMaterials>;
