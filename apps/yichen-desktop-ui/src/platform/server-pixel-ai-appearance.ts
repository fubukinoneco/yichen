import type { CharacterDefinition } from "../modules/pixel-room/world-model.js";
import type { PixelRoomEphemeralAssetLease } from "../modules/pixel-room/runtime-contracts.js";
import { parsePixelAiAvatarSnapshot } from "./pixel-ai-avatar-runtime.js";
import {
  invokeServerPixelRoomResourceWithRateLimit,
  type ServerPixelRoomResourceInvoke,
} from "./server-pixel-room-assets.js";

export const APPEARANCE_MANIFEST_READ = "pixel_room.appearance.manifest.read";
export const APPEARANCE_ASSET_READ = "pixel_room.appearance.asset.read";
const PART_BYTES = 16 * 1024;
const MANIFEST_MAX_BYTES = 512 * 1024;
type Asset = Readonly<{
  id: string;
  digest: string;
  bytes: number;
  name: string;
}>;
type Binding = Readonly<{ memberId: string; version: string; asset: Asset }>;

/** Native persistence handles cache bytes; this view retains only authenticated rendering descriptors. */
export class ServerPixelAiAppearance {
  readonly #characters = new Map<string, CharacterDefinition>();
  readonly #assets = new Map<string, Binding>();
  constructor(
    readonly workspaceId: string,
    readonly invoke: ServerPixelRoomResourceInvoke,
  ) {}

  hasAsset(id: string): boolean {
    return this.#assets.has(id);
  }
  assetIds(): Iterable<string> {
    return this.#assets.keys();
  }
  clear(): void {
    this.#characters.clear();
    this.#assets.clear();
  }
  retain(versions: ReadonlyMap<string, string>): void {
    for (const key of this.#characters.keys()) {
      const member = key.slice(0, 32);
      if (key !== `${member}:${versions.get(member)}`)
        this.#characters.delete(key);
    }
    for (const [id, binding] of this.#assets) {
      if (versions.get(binding.memberId) !== binding.version)
        this.#assets.delete(id);
    }
  }

  async character(
    memberId: string,
    version: string,
    signal: AbortSignal,
  ): Promise<CharacterDefinition> {
    hex(memberId, 32);
    hex(version, 64);
    const key = `${memberId}:${version}`;
    const cached = this.#characters.get(key);
    if (cached !== undefined) return cached;
    let offset = 0;
    let total: number | undefined;
    let person: string | undefined;
    const fragments: string[] = [];
    do {
      signal.throwIfAborted();
      const data = await invokeServerPixelRoomResourceWithRateLimit(
        this.invoke,
        {
          operation: APPEARANCE_MANIFEST_READ,
          capability: "read",
          arguments: {
            member_id: memberId,
            content_version: version,
            byte_offset: offset,
            max_bytes: PART_BYTES,
          },
        },
        signal,
      );
      signal.throwIfAborted();
      if (
        data.member_id !== memberId ||
        data.content_version !== version ||
        data.byte_offset !== offset ||
        typeof data.person_id !== "string" ||
        !/^[a-f0-9]{64}$/.test(data.person_id) ||
        (person !== undefined && person !== data.person_id) ||
        !integer(data.total_byte_length) ||
        data.total_byte_length < 1 ||
        data.total_byte_length > MANIFEST_MAX_BYTES ||
        (total !== undefined && total !== data.total_byte_length) ||
        typeof data.fragment !== "string" ||
        typeof data.eof !== "boolean"
      )
        throw invalid();
      const length = new TextEncoder().encode(data.fragment).byteLength;
      if (
        length < 1 ||
        length > PART_BYTES ||
        data.next_byte_offset !== offset + length ||
        data.next_byte_offset > data.total_byte_length ||
        data.eof !== (data.next_byte_offset === data.total_byte_length)
      )
        throw invalid();
      person = data.person_id;
      total = data.total_byte_length;
      fragments.push(data.fragment);
      offset += length;
      if (data.eof) break;
    } while (true);
    const document = record(JSON.parse(fragments.join("")));
    const character = parsePixelAiAvatarSnapshot(
      {
        source_owner_id: person,
        workspace_id: this.workspaceId,
        content_version: version,
        character_definition: document.character,
        default_selected: false,
      },
      person,
      this.workspaceId,
    ).character;
    if (!Array.isArray(document.assets) || document.assets.length > 512)
      throw invalid();
    const assets = new Map<string, Asset>();
    let byteLength = 0;
    for (const item of document.assets) {
      const asset = record(item);
      if (
        typeof asset.asset_id !== "string" ||
        !/^[a-f0-9]{32}$/.test(asset.asset_id) ||
        assets.has(asset.asset_id) ||
        asset.owner_member_id !== memberId ||
        asset.asset_kind !== "image" ||
        asset.mime_type !== "image/png" ||
        asset.state !== "ready" ||
        typeof asset.sha256 !== "string" ||
        !/^[a-f0-9]{64}$/.test(asset.sha256) ||
        !integer(asset.byte_length) ||
        asset.byte_length < 1 ||
        asset.byte_length > 1_400_000 ||
        typeof asset.display_name !== "string" ||
        asset.display_name.length > 128 ||
        /[/\\\u0000-\u001f]/.test(asset.display_name)
      )
        throw invalid();
      byteLength += asset.byte_length;
      assets.set(asset.asset_id, {
        id: asset.asset_id,
        digest: asset.sha256,
        bytes: asset.byte_length,
        name: asset.display_name,
      });
    }
    if (byteLength > 12 * 1024 * 1024) throw invalid();
    const next = structuredClone(character);
    const replacements = new Map<string, string>();
    const seen = new Set<string>();
    for (const id of assets.keys()) {
      const namespace = await crypto.subtle.digest(
        "SHA-256",
        new TextEncoder().encode(
          `appearance:${this.workspaceId}:${memberId}:${version}:${id}`,
        ),
      );
      replacements.set(
        id,
        Array.from(new Uint8Array(namespace), (byte) =>
          byte.toString(16).padStart(2, "0"),
        )
          .join("")
          .slice(0, 32),
      );
    }
    function images(value: unknown): void {
      if (value === null || typeof value !== "object") return;
      if (Array.isArray(value)) {
        value.forEach(images);
        return;
      }
      const image = value as Record<string, unknown>;
      if ("kind" in image) {
        if (image.kind !== "asset" || typeof image.assetRef !== "string")
          throw invalid();
        const mapped = replacements.get(image.assetRef);
        if (mapped === undefined) throw invalid();
        seen.add(image.assetRef);
        image.assetRef = mapped;
      }
      Object.values(image).forEach(images);
    }
    images(next);
    if (seen.size !== assets.size) throw invalid();
    const rendered = {
      ...next,
      id: `appearance:${memberId}:${version.slice(0, 32)}`,
    };
    signal.throwIfAborted();
    for (const [id, binding] of this.#assets)
      if (binding.memberId === memberId && binding.version !== version)
        this.#assets.delete(id);
    for (const [id, asset] of assets)
      this.#assets.set(replacements.get(id)!, { memberId, version, asset });
    // A view can hold the preceding frame while a new version is being installed.
    for (const oldKey of this.#characters.keys())
      if (oldKey.startsWith(`${memberId}:`)) this.#characters.delete(oldKey);
    this.#characters.set(key, rendered);
    return rendered;
  }

  async open(
    id: string,
    signal: AbortSignal,
  ): Promise<PixelRoomEphemeralAssetLease> {
    const binding = this.#assets.get(id);
    if (binding === undefined) throw invalid();
    const { asset, memberId, version } = binding;
    const bytes = new Uint8Array(asset.bytes);
    try {
      let offset = 0;
      while (offset < bytes.length) {
        signal.throwIfAborted();
        const data = await invokeServerPixelRoomResourceWithRateLimit(
          this.invoke,
          {
            operation: APPEARANCE_ASSET_READ,
            capability: "read",
            arguments: {
              member_id: memberId,
              content_version: version,
              asset_id: asset.id,
              byte_offset: offset,
              max_bytes: Math.min(PART_BYTES, bytes.length - offset),
            },
          },
          signal,
        );
        signal.throwIfAborted();
        if (
          data.member_id !== memberId ||
          data.content_version !== version ||
          data.asset_id !== asset.id ||
          data.sha256 !== asset.digest ||
          data.byte_length !== asset.bytes
        )
          throw invalid();
        const range = record(data.range);
        if (
          range.asset_id !== asset.id ||
          range.byte_offset !== offset ||
          typeof range.bytes_base64 !== "string" ||
          !/^[A-Za-z0-9_-]*$/.test(range.bytes_base64) ||
          range.bytes_base64.length > Math.ceil((PART_BYTES * 4) / 3) ||
          range.bytes_base64.length % 4 === 1
        )
          throw invalid();
        const raw = atob(
          range.bytes_base64.replaceAll("-", "+").replaceAll("_", "/"),
        );
        const chunk = Uint8Array.from(raw, (ch) => ch.charCodeAt(0));
        if (
          chunk.length === 0 ||
          chunk.length > PART_BYTES ||
          range.next_byte_offset !== offset + chunk.length ||
          range.next_byte_offset > bytes.length ||
          range.eof !== (range.next_byte_offset === bytes.length)
        )
          throw invalid();
        bytes.set(chunk, offset);
        offset += chunk.length;
      }
      const digest = Array.from(
        new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)),
        (byte) => byte.toString(16).padStart(2, "0"),
      ).join("");
      signal.throwIfAborted();
      if (digest !== asset.digest) throw invalid();
      return {
        asset: {
          assetRef: id,
          kind: "image",
          mimeType: "image/png",
          displayName: asset.name,
          sizeBytes: bytes.length,
          bytes,
        },
        release: () => bytes.fill(0),
      };
    } catch (error) {
      bytes.fill(0);
      throw error;
    }
  }
}
function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value))
    throw invalid();
  return value as Record<string, unknown>;
}
function integer(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function hex(value: string, length: number): void {
  if (value.length !== length || !/^[a-f0-9]+$/.test(value)) throw invalid();
}
function invalid(): Error {
  return new Error("pixel_room.appearance_invalid_source_payload");
}
