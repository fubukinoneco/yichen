import {
  assertValidWorld,
  createDefaultWorld,
  type CharacterDefinition,
} from "../../../yichen-desktop-ui/src/modules/pixel-room/world-model.js";
import type { PixelRoomEphemeralAssetLease } from "../../../yichen-desktop-ui/src/modules/pixel-room/runtime-contracts.js";
import type { ServerPixelRoomMediaFactory } from "../../../yichen-desktop-ui/src/platform/server-pixel-room-runtime-port.js";
import type { Selection } from "./native.js";

const PART_BYTES = 16 * 1024;
const MANIFEST_MAX_BYTES = 512 * 1024;
const IMAGE_MAX_BYTES = 1_400_000;

export type PixelAppearanceAssetRequest = Readonly<{
  member_id: string;
  content_version: string;
  asset_id: string;
}>;

/** Only native view/metadata/cache commands; no arbitrary resource or file read. */
export type PixelNativeMediaBridge = Readonly<{
  pixelAppearanceOpenView(selection: Selection): Promise<unknown>;
  pixelAppearanceDescribe(selection: Selection, viewId: string, memberId: string): Promise<unknown>;
  pixelAppearanceManifestPart(selection: Selection, viewId: string, memberId: string, version: string, offset: number): Promise<unknown>;
  pixelAppearanceOpen(selection: Selection, viewId: string, request: PixelAppearanceAssetRequest): Promise<unknown>;
  pixelAppearanceRelease(selection: Selection, viewId: string, leaseId: string): Promise<unknown>;
  pixelAppearanceClose(selection: Selection, viewId: string): Promise<unknown>;
}>;

export type PixelManagedImageReader = (url: string, expectedBytes: number, signal: AbortSignal) => Promise<Uint8Array>;

type Asset = Readonly<{ id: string; digest: string; bytes: number; name: string }>;
type Binding = Readonly<{ memberId: string; version: string; asset: Asset }>;
type NativeImage = Readonly<{
  leaseId: string;
  url: string;
  receiveResourcesDraining: boolean | null;
}>;

export function createPixelNativeMediaPort(
  selected: Selection,
  bridge: PixelNativeMediaBridge,
  readImage: PixelManagedImageReader = readManagedImage,
): ReturnType<ServerPixelRoomMediaFactory> {
  const selection = Object.freeze({ ...selected });
  return {
    appearances: new NativePixelAppearance(selection, bridge, readImage),
    // World/furniture/content assets have a different original source contract.
    openImage: () => Promise.reject(new Error("pixel_room.canonical_world_image_unavailable")),
  };
}

class NativePixelAppearance {
  readonly #characters = new Map<string, CharacterDefinition>();
  readonly #assets = new Map<string, Binding>();
  readonly #leases = new Map<string, { bytes: Uint8Array; release(): void; binding: Binding }>();
  #versions: ReadonlyMap<string, string> | undefined;
  #view: Promise<string> | undefined;
  #closed = false;

  constructor(
    readonly selection: Selection,
    readonly bridge: PixelNativeMediaBridge,
    readonly readImage: PixelManagedImageReader,
  ) {}

  hasAsset(id: string): boolean { return !this.#closed && this.#assets.has(id); }
  assetIds(): Iterable<string> { return this.#assets.keys(); }

  clear(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.#characters.clear();
    this.#assets.clear();
    for (const lease of this.#leases.values()) lease.release();
    this.#leases.clear();
    if (this.#view !== undefined) {
      void this.#view.then(viewId => this.bridge.pixelAppearanceClose(this.selection, viewId)).catch(() => {});
    }
  }

  retain(versions: ReadonlyMap<string, string>): void {
    this.#versions = new Map(versions);
    for (const key of this.#characters.keys()) {
      const member = key.slice(0, 32);
      if (key !== `${member}:${versions.get(member)}`) this.#characters.delete(key);
    }
    for (const [id, binding] of this.#assets) {
      if (versions.get(binding.memberId) !== binding.version) this.#assets.delete(id);
    }
    for (const lease of this.#leases.values()) {
      if (versions.get(lease.binding.memberId) !== lease.binding.version) lease.release();
    }
  }

  async #viewId(): Promise<string> {
    this.#assertActive();
    if (this.#view === undefined) {
      const opening = this.bridge.pixelAppearanceOpenView(this.selection).then(async value => {
        const row = record(value);
        const viewId = textHex(row.view_id, 32);
        if (this.#closed) {
          await this.bridge.pixelAppearanceClose(this.selection, viewId);
          throw disposed();
        }
        return viewId;
      });
      this.#view = opening;
      // A rejected display registration has no accepted transfer to replace.
      // Permit the next explicit refresh to try; never automatically replay it.
      void opening.catch(() => { if (this.#view === opening) this.#view = undefined; });
    }
    const viewId = await this.#view;
    this.#assertActive();
    return viewId;
  }

  #assertActive(signal?: AbortSignal): void {
    signal?.throwIfAborted();
    if (this.#closed) throw disposed();
  }

  #assertVersion(memberId: string, version: string, signal: AbortSignal): void {
    this.#assertActive(signal);
    if (this.#versions !== undefined && this.#versions.get(memberId) !== version) throw invalid();
  }

  async character(memberId: string, version: string, signal: AbortSignal): Promise<CharacterDefinition> {
    textHex(memberId, 32);
    textHex(version, 64);
    this.#assertVersion(memberId, version, signal);
    const viewId = await this.#viewId();
    const describe = record(await this.bridge.pixelAppearanceDescribe(this.selection, viewId, memberId));
    this.#assertVersion(memberId, version, signal);
    const person = textHex(describe.person_id, 64);
    if (describe.member_id !== memberId || describe.content_version !== version ||
        !integer(describe.total_byte_length) || describe.total_byte_length < 1 ||
        describe.total_byte_length > MANIFEST_MAX_BYTES) throw invalid();
    const key = `${memberId}:${version}`;
    const cached = this.#characters.get(key);
    // A rendering descriptor is never a positive cache of current readability.
    if (cached !== undefined && cached.ownerId === person) return cached;
    let offset = 0;
    const fragments: string[] = [];
    do {
      this.#assertVersion(memberId, version, signal);
      const part = record(await this.bridge.pixelAppearanceManifestPart(this.selection, viewId, memberId, version, offset));
      this.#assertVersion(memberId, version, signal);
      if (part.member_id !== memberId || part.person_id !== person || part.content_version !== version ||
          part.total_byte_length !== describe.total_byte_length || part.byte_offset !== offset ||
          typeof part.fragment !== "string" || typeof part.eof !== "boolean" || part.cached !== false) throw invalid();
      const length = new TextEncoder().encode(part.fragment).byteLength;
      if (length < 1 || length > PART_BYTES || part.next_byte_offset !== offset + length ||
          offset + length > describe.total_byte_length || part.eof !== (offset + length === describe.total_byte_length) ||
          !part.eof && length < PART_BYTES - 3) throw invalid();
      fragments.push(part.fragment);
      offset += length;
      if (part.eof) break;
    } while (true);
    const document = record(JSON.parse(fragments.join("")));
    const character = verifiedCharacter(document.character, person);
    const assets = manifestAssets(document.assets, memberId);
    const replacements = new Map<string, string>();
    for (const id of assets.keys()) {
      const namespace = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(
        `appearance:${this.selection.workspace_id}:${memberId}:${version}:${id}`,
      ));
      replacements.set(id, Array.from(new Uint8Array(namespace), byte => byte.toString(16).padStart(2, "0")).join("").slice(0, 32));
    }
    const rendered = remapCharacter(character, memberId, version, replacements);
    this.#assertVersion(memberId, version, signal);
    for (const [id, binding] of this.#assets) {
      if (binding.memberId === memberId) this.#assets.delete(id);
    }
    for (const [id, asset] of assets) this.#assets.set(replacements.get(id)!, { memberId, version, asset });
    for (const oldKey of this.#characters.keys()) {
      if (oldKey.startsWith(`${memberId}:`)) this.#characters.delete(oldKey);
    }
    this.#characters.set(key, rendered);
    return rendered;
  }

  async open(id: string, signal: AbortSignal): Promise<PixelRoomEphemeralAssetLease> {
    this.#assertActive(signal);
    const binding = this.#assets.get(id);
    if (binding === undefined) throw invalid();
    const { memberId, version, asset } = binding;
    this.#assertVersion(memberId, version, signal);
    const viewId = await this.#viewId();
    let nativeImage: NativeImage | undefined;
    let bytes: Uint8Array | undefined;
    let raw: unknown;
    try {
      raw = await this.bridge.pixelAppearanceOpen(this.selection, viewId, {
        member_id: memberId, content_version: version, asset_id: asset.id,
      });
      nativeImage = qualifyImage(raw, viewId, binding);
      this.#assertVersion(memberId, version, signal);
      if (this.#assets.get(id) !== binding || this.#leases.has(nativeImage.leaseId)) throw invalid();
      bytes = await this.readImage(nativeImage.url, asset.bytes, signal);
      this.#assertVersion(memberId, version, signal);
      if (!(bytes instanceof Uint8Array) || bytes.byteLength !== asset.bytes || this.#assets.get(id) !== binding) throw invalid();
      const heldBytes = bytes;
      const leaseId = nativeImage.leaseId;
      let released = false;
      const release = () => {
        if (released) return;
        released = true;
        heldBytes.fill(0);
        this.#leases.delete(leaseId);
        void this.bridge.pixelAppearanceRelease(this.selection, viewId, leaseId).catch(() => {});
      };
      this.#leases.set(leaseId, { bytes: heldBytes, binding, release });
      return {
        asset: { assetRef: id, kind: "image", mimeType: "image/png", displayName: asset.name,
          sizeBytes: heldBytes.byteLength, bytes: heldBytes },
        release,
      };
    } catch (error) {
      bytes?.fill(0);
      // Release only a syntactically exact capability returned for our own view.
      const row = raw !== null && typeof raw === "object" && !Array.isArray(raw) ? raw as Record<string, unknown> : undefined;
      if (row?.view_id === viewId && typeof row.lease_id === "string" && /^[a-f0-9]{32}$/.test(row.lease_id)) {
        void this.bridge.pixelAppearanceRelease(this.selection, viewId, row.lease_id).catch(() => {});
      }
      throw error;
    }
  }
}

function verifiedCharacter(value: unknown, person: string): CharacterDefinition {
  const character = record(value) as unknown as CharacterDefinition;
  if (character.ownerId !== person) throw invalid();
  assertValidWorld({ ...createDefaultWorld(person), characterDefinitions: [character] });
  function images(value: unknown): void {
    if (value === null || typeof value !== "object") return;
    if (Array.isArray(value)) { value.forEach(images); return; }
    const image = value as Record<string, unknown>;
    if ("kind" in image && (image.kind !== "asset" || typeof image.width !== "number" ||
        typeof image.height !== "number" || image.width > 512 || image.height > 512)) throw invalid();
    Object.values(image).forEach(images);
  }
  images(character);
  return character;
}

function manifestAssets(value: unknown, memberId: string): ReadonlyMap<string, Asset> {
  if (!Array.isArray(value) || value.length > 512) throw invalid();
  const assets = new Map<string, Asset>();
  let total = 0;
  for (const item of value) {
    const row = record(item);
    const id = textHex(row.asset_id, 32);
    const digest = textHex(row.sha256, 64);
    if (assets.has(id) || row.owner_member_id !== memberId || row.asset_kind !== "image" ||
        row.mime_type !== "image/png" || row.state !== "ready" || !integer(row.byte_length) ||
        row.byte_length < 1 || row.byte_length > IMAGE_MAX_BYTES || typeof row.display_name !== "string" ||
        row.display_name.length > 128 || /[/\\\u0000-\u001f]/.test(row.display_name)) throw invalid();
    total += row.byte_length;
    assets.set(id, { id, digest, bytes: row.byte_length, name: row.display_name });
  }
  if (total > 12 * 1024 * 1024) throw invalid();
  return assets;
}

function remapCharacter(character: CharacterDefinition, memberId: string, version: string, replacements: ReadonlyMap<string, string>): CharacterDefinition {
  const rendered = structuredClone(character);
  const seen = new Set<string>();
  function images(value: unknown): void {
    if (value === null || typeof value !== "object") return;
    if (Array.isArray(value)) { value.forEach(images); return; }
    const image = value as Record<string, unknown>;
    if ("kind" in image) {
      if (image.kind !== "asset" || typeof image.assetRef !== "string") throw invalid();
      const ref = replacements.get(image.assetRef);
      if (ref === undefined) throw invalid();
      seen.add(image.assetRef);
      image.assetRef = ref;
    }
    Object.values(image).forEach(images);
  }
  images(rendered);
  if (seen.size !== replacements.size) throw invalid();
  return { ...rendered, id: `appearance:${memberId}:${version.slice(0, 32)}` };
}

function qualifyImage(value: unknown, viewId: string, binding: Binding): NativeImage {
  const row = record(value);
  const leaseId = textHex(row.lease_id, 32);
  if (row.view_id !== viewId || row.member_id !== binding.memberId || row.content_version !== binding.version ||
      row.asset_id !== binding.asset.id || row.mime_type !== "image/png" || row.size_bytes !== binding.asset.bytes ||
      row.sha256 !== binding.asset.digest || typeof row.url !== "string" ||
      !(row.receive_resources_draining === null || typeof row.receive_resources_draining === "boolean")) throw invalid();
  const path = `/pixel/${viewId}/${leaseId}`;
  if (row.url !== `http://yichen-media.localhost${path}` && row.url !== `yichen-media://localhost${path}`) throw invalid();
  return { leaseId, url: row.url, receiveResourcesDraining: row.receive_resources_draining };
}

async function readManagedImage(url: string, expectedBytes: number, signal: AbortSignal): Promise<Uint8Array> {
  if (!integer(expectedBytes) || expectedBytes < 1 || expectedBytes > IMAGE_MAX_BYTES) throw invalid();
  const response = await fetch(url, { signal, credentials: "omit", cache: "no-store", redirect: "error" });
  if (!response.ok || response.status !== 200 || response.headers.get("Content-Type")?.split(";")[0] !== "image/png" ||
      response.headers.get("Content-Length") !== String(expectedBytes) || response.body === null) throw invalid();
  const bytes = new Uint8Array(expectedBytes);
  const reader = response.body.getReader();
  let offset = 0;
  try {
    while (true) {
      signal.throwIfAborted();
      const part = await reader.read();
      if (part.done) break;
      if (offset + part.value.byteLength > bytes.byteLength) throw invalid();
      bytes.set(part.value, offset);
      offset += part.value.byteLength;
    }
    signal.throwIfAborted();
    if (offset !== bytes.byteLength) throw invalid();
    return bytes;
  } catch (error) {
    bytes.fill(0);
    await reader.cancel().catch(() => {});
    throw error;
  } finally {
    reader.releaseLock();
  }
}

function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw invalid();
  return value as Record<string, unknown>;
}
function integer(value: unknown): value is number { return typeof value === "number" && Number.isSafeInteger(value) && value >= 0; }
function textHex(value: unknown, length: number): string {
  if (typeof value !== "string" || value.length !== length || !/^[a-f0-9]+$/.test(value)) throw invalid();
  return value;
}
function invalid(): Error { return new Error("pixel_room.appearance_invalid_source_payload"); }
function disposed(): Error { return new Error("pixel_room.disposed"); }
