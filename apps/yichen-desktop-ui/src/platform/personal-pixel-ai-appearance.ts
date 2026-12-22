import type { PdiHostSourceRefV1, PdiSoftwareSourceRefV1 } from "../../../../.tmp/yichen-contracts/index.js";
import type { CharacterDefinition } from "../modules/pixel-room/world-model.js";
import type { PixelRoomEphemeralAssetLease } from "../modules/pixel-room/runtime-contracts.js";
import { parsePixelAiAvatarSnapshot } from "./pixel-ai-avatar-snapshot.js";
import { sourceRef } from "./workspace-roster-runtime.js";

export const PERSONAL_APPEARANCE_DESCRIBE = "pixel_room.personal_appearance.describe";
export const PERSONAL_APPEARANCE_MANIFEST_READ = "pixel_room.personal_appearance.manifest.read";
export const PERSONAL_APPEARANCE_ASSET_READ = "pixel_room.personal_appearance.asset.read";
const PART_BYTES = 16 * 1024;
type Asset = Readonly<{ asset_id: string; sha256: string; byte_length: number; mime_type: "image/png" }>;
type Binding = Readonly<{ host: PdiHostSourceRefV1; source: PdiSoftwareSourceRefV1; version: string; asset: Asset }>;
export type PersonalAppearanceRead = (operation: string, args: Record<string, unknown>, signal: AbortSignal) => Promise<Record<string, unknown>>;
export function personalPixelSourceKey(host: PdiHostSourceRefV1, source: PdiSoftwareSourceRefV1): string {
  return JSON.stringify([sourceRef(host), softwareSource(source)]);
}
export function softwareSource(value: unknown): PdiSoftwareSourceRefV1 {
  const row = record(value);
  if (row.software_id !== "beichen" || Object.keys(row).length !== 4) throw invalid();
  return { ...sourceRef(row), software_id: "beichen" };
}
export function samePixelSource(left: unknown, right: PdiSoftwareSourceRefV1): boolean {
  return JSON.stringify(softwareSource(left)) === JSON.stringify(right);
}

/** Render descriptors only. Native captures authorize every cache/byte read. */
export class PersonalPixelAiAppearance {
  readonly #characters = new Map<string, CharacterDefinition>();
  readonly #assets = new Map<string, Binding>();
  readonly #knownAliases = new Set<string>();
  constructor(readonly read: PersonalAppearanceRead) {}
  hasAsset(id: string): boolean { return this.#knownAliases.has(id); }
  assetIds(): Iterable<string> { return this.#knownAliases.keys(); }
  clear(): void { this.#characters.clear(); this.#assets.clear(); this.#knownAliases.clear(); }
  retain(versions: ReadonlyMap<string, string>): void {
    for (const key of this.#characters.keys()) {
      const [source, version] = JSON.parse(key) as [string, string];
      if (versions.get(source) !== version) this.#characters.delete(key);
    }
    for (const [id, binding] of this.#assets)
      if (versions.get(personalPixelSourceKey(binding.host, binding.source)) !== binding.version) this.#assets.delete(id);
  }
  async character(host: PdiHostSourceRefV1, source: PdiSoftwareSourceRefV1, version: string, signal: AbortSignal): Promise<CharacterDefinition> {
    hex(version, 64);
    const key = JSON.stringify([personalPixelSourceKey(host, source), version]);
    const cached = this.#characters.get(key);
    if (cached !== undefined) return cached;
    const describe = await this.read(PERSONAL_APPEARANCE_DESCRIBE, { source_ref: source }, signal);
    if (!samePixelSource(describe.source_ref, source) || describe.content_version !== version || describe.selection_revision !== version
      || !integer(describe.total_byte_length) || describe.total_byte_length < 1 || describe.total_byte_length > 512 * 1024
      || (describe.host_source_ref !== undefined && JSON.stringify(sourceRef(describe.host_source_ref)) !== JSON.stringify(sourceRef(host)))) throw invalid();
    const total = describe.total_byte_length;
    const fragments: string[] = [];
    let offset = 0;
    while (offset < total) {
      signal.throwIfAborted();
      const data = await this.read(PERSONAL_APPEARANCE_MANIFEST_READ, { source_ref: source, content_version: version,
        byte_offset: offset, max_bytes: PART_BYTES, known_version: null }, signal);
      if (!samePixelSource(data.source_ref, source) || data.content_version !== version || data.selection_revision !== version
        || data.total_byte_length !== total || data.byte_offset !== offset || data.cached !== false || typeof data.fragment !== "string") throw invalid();
      const bytes = new TextEncoder().encode(data.fragment).length;
      if (bytes < 1 || bytes > PART_BYTES || data.next_byte_offset !== offset + bytes || offset + bytes > total
        || data.eof !== (offset + bytes === total)) throw invalid();
      fragments.push(data.fragment); offset += bytes;
    }
    const document = record(JSON.parse(fragments.join("")));
    if (Object.keys(document).length !== 2 || !Array.isArray(document.assets) || document.assets.length > 512) throw invalid();
    // Native uses the one original serde/canonical algorithm, including 1.0
    // and -0.0. JavaScript must not invent a second content-version oracle.
    const character = parsePixelAiAvatarSnapshot({ source_owner_id: source.person_id, workspace_id: host.source_workspace_id,
      content_version: version, character_definition: document.character, default_selected: false }, source.person_id, host.source_workspace_id).character;
    const assets = new Map<string, Asset>(); let bytes = 0;
    for (const value of document.assets) {
      const row = record(value);
      if (Object.keys(row).length !== 4 || typeof row.asset_id !== "string" || typeof row.sha256 !== "string"
        || !integer(row.byte_length) || row.byte_length < 1 || row.byte_length > 1_400_000 || row.mime_type !== "image/png") throw invalid();
      hex(row.asset_id, 32); hex(row.sha256, 64);
      if (assets.has(row.asset_id)) throw invalid();
      assets.set(row.asset_id, { asset_id: row.asset_id, sha256: row.sha256, byte_length: row.byte_length, mime_type: "image/png" }); bytes += row.byte_length;
    }
    if (bytes > 12 * 1024 * 1024) throw invalid();
    const replacements = new Map<string, string>();
    for (const id of assets.keys()) replacements.set(id, (await digest(new TextEncoder().encode(JSON.stringify([
      "personal-pixel-asset.v1", sourceRef(host), softwareSource(source), version, id,
    ])))).slice(0, 32));
    const rendered = structuredClone(character); const seen = new Set<string>();
    function mapImages(value: unknown): void {
      if (value === null || typeof value !== "object") return;
      if (Array.isArray(value)) { value.forEach(mapImages); return; }
      const row = value as Record<string, unknown>;
      if ("kind" in row) {
        if (row.kind !== "asset" || typeof row.assetRef !== "string") throw invalid();
        const mapped = replacements.get(row.assetRef); if (mapped === undefined) throw invalid();
        seen.add(row.assetRef); row.assetRef = mapped;
      }
      Object.values(row).forEach(mapImages);
    }
    mapImages(rendered); if (seen.size !== assets.size) throw invalid();
    signal.throwIfAborted();
    for (const [id, asset] of assets) {
      const alias = replacements.get(id)!; const previous = this.#assets.get(alias);
      const binding = { host, source, version, asset };
      if (previous !== undefined && JSON.stringify(previous) !== JSON.stringify(binding)) throw invalid();
      if (!this.#knownAliases.has(alias) && this.#knownAliases.size >= 131_072) throw invalid();
      this.#knownAliases.add(alias);
      this.#assets.set(alias, binding);
    }
    const result = { ...rendered, id: `personal-appearance:${await digest(new TextEncoder().encode(key))}` };
    this.#characters.set(key, result); return result;
  }
  async open(id: string, signal: AbortSignal): Promise<PixelRoomEphemeralAssetLease> {
    const binding = this.#assets.get(id); if (binding === undefined) throw invalid();
    const { source, version, asset } = binding;
    const bytes = new Uint8Array(asset.byte_length);
    try {
      let offset = 0;
      while (offset < bytes.length) {
        signal.throwIfAborted();
        const data = await this.read(PERSONAL_APPEARANCE_ASSET_READ, { source_ref: source, content_version: version,
          asset_id: asset.asset_id, byte_offset: offset, max_bytes: Math.min(PART_BYTES, bytes.length - offset), known_sha256: null }, signal);
        if (!samePixelSource(data.source_ref, source) || data.content_version !== version || data.asset_id !== asset.asset_id
          || data.sha256 !== asset.sha256 || data.byte_length !== bytes.length || data.cached !== false) throw invalid();
        const range = record(data.range);
        if (range.asset_id !== asset.asset_id || range.byte_offset !== offset || typeof range.bytes_base64 !== "string"
          || !/^[A-Za-z0-9_-]*$/.test(range.bytes_base64) || range.bytes_base64.length > Math.ceil(PART_BYTES * 4 / 3)
          || range.bytes_base64.length % 4 === 1) throw invalid();
        const chunk = Uint8Array.from(atob(range.bytes_base64.replaceAll("-", "+").replaceAll("_", "/")), (ch) => ch.charCodeAt(0));
        if (chunk.length === 0 || chunk.length > PART_BYTES || range.next_byte_offset !== offset + chunk.length
          || offset + chunk.length > bytes.length || range.eof !== (offset + chunk.length === bytes.length)) throw invalid();
        bytes.set(chunk, offset); offset += chunk.length;
      }
      if (await digest(bytes) !== asset.sha256) throw invalid(); signal.throwIfAborted();
      return { asset: { assetRef: id, kind: "image", mimeType: "image/png", displayName: `${asset.asset_id}.png`, sizeBytes: bytes.length, bytes },
        release: () => bytes.fill(0) };
    } catch (cause) { bytes.fill(0); throw cause; }
  }
}
export async function digest(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), (byte) => byte.toString(16).padStart(2, "0")).join("");
}
function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw invalid(); return value as Record<string, unknown>;
}
function integer(value: unknown): value is number { return Number.isSafeInteger(value) && Number(value) >= 0; }
function hex(value: string, length: number): void { if (value.length !== length || !/^[a-f0-9]+$/.test(value)) throw invalid(); }
function invalid(): Error { return new Error("pixel_room.appearance_invalid_source_payload"); }
