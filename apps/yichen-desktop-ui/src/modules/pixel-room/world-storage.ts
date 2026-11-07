import {
  assertValidWorld,
  collectAssetRefs,
  createDefaultWorld,
  parseWorld,
  type World,
} from "./world-model.js";

export type WorldStorage = Pick<Storage, "getItem" | "setItem"> & Partial<Pick<Storage, "removeItem" | "length" | "key">>;
export type WorldStorageChannel = "draft" | "published";
export type WorldLoadResult = Readonly<{
  world: World;
  source: "stored" | "default";
}>;
export type WorldSaveResult = Readonly<{ world: World; changed: boolean }>;
export type WorldSaveOptions = Readonly<{
  expectedRevision: number;
  storage?: WorldStorage | null;
}>;
type WorldEnvelope = Readonly<{ schema_version: 3; owner_id: string; world: World }>;

// Keep the owner-scoped keys stable; the envelope, not the key, identifies the format.
const STORAGE_PREFIX = "yichen.pixel_room.world.v2";
const RETIRED_DOCUMENT_PREFIX = "yichen.pixel_room.document.v1";
const RETIRED_IMPORT_PREFIX = "yichen.pixel_room.native_migration.v1";
const MAX_STORED_CHARS = 2_097_152;
// biome-ignore lint/suspicious/noControlCharactersInRegex: Storage owner keys must reject control characters.
const UNSAFE_OWNER_CONTROLS = /[\u0000-\u001f\u007f]/;

export class WorldStorageError extends Error {
  constructor(readonly code: "unavailable" | "corrupt" | "future_version" | "owner_mismatch" | "write_failed" | "too_large", options?: ErrorOptions) {
    super(`pixel_room.storage_${code}`, options);
    this.name = "WorldStorageError";
  }
}

export class WorldRevisionConflictError extends Error {
  constructor(readonly expectedRevision: number, readonly actualRevision: number) {
    super(`pixel_room.revision_conflict: expected ${expectedRevision}, actual ${actualRevision}`);
    this.name = "WorldRevisionConflictError";
  }
}

export function worldStorageKey(ownerId: string, channel: WorldStorageChannel = "draft"): string {
  assertOwner(ownerId);
  return `${STORAGE_PREFIX}:${channel}:${encodeURIComponent(ownerId)}`;
}

export function loadWorld(ownerId: string, storage: WorldStorage | null = browserStorage()): World {
  return loadWorldRecord(ownerId, storage).world;
}

export function loadWorldRecord(ownerId: string, storage: WorldStorage | null = browserStorage()): WorldLoadResult {
  assertOwner(ownerId);
  if (storage === null) throw new WorldStorageError("unavailable");
  discardRetiredWorldStorage(ownerId, storage);
  const stored = readWorldEnvelope(ownerId, "draft", storage);
  if (stored !== null) return { world: stored, source: "stored" };
  return { world: createDefaultWorld(ownerId), source: "default" };
}

export function loadPublishedWorld(ownerId: string, storage: WorldStorage | null = browserStorage()): World | null {
  assertOwner(ownerId);
  if (storage === null) throw new WorldStorageError("unavailable");
  discardRetiredWorldStorage(ownerId, storage);
  return readWorldEnvelope(ownerId, "published", storage);
}

export function saveWorld(ownerId: string, world: World, options: WorldSaveOptions): WorldSaveResult {
  const storage = options.storage === undefined ? browserStorage() : options.storage;
  if (storage === null) throw new WorldStorageError("unavailable");
  assertOwner(ownerId);
  assertOwnerMatches(ownerId, world);
  assertValidWorld(world);
  const current = loadWorldRecord(ownerId, storage).world;
  if (options.expectedRevision !== current.revision) throw new WorldRevisionConflictError(options.expectedRevision, current.revision);
  if (samePersistentWorld(world, current)) return { world: current, changed: false };
  const saved = { ...world, revision: current.revision + 1 };
  writeWorldEnvelope(ownerId, "draft", saved, storage);
  return { world: saved, changed: true };
}

export function publishWorld(ownerId: string, world: World, options: WorldSaveOptions): WorldSaveResult {
  const storage = options.storage === undefined ? browserStorage() : options.storage;
  if (storage === null) throw new WorldStorageError("unavailable");
  assertOwner(ownerId);
  assertOwnerMatches(ownerId, world);
  assertValidWorld(world, true);
  discardRetiredWorldStorage(ownerId, storage);
  const current = readWorldEnvelope(ownerId, "published", storage);
  const currentRevision = current?.revision ?? 0;
  if (options.expectedRevision !== currentRevision) throw new WorldRevisionConflictError(options.expectedRevision, currentRevision);
  if (current !== null && samePersistentWorld(world, current)) return { world: current, changed: false };
  const saved = { ...world, revision: currentRevision + 1 };
  writeWorldEnvelope(ownerId, "published", saved, storage);
  return { world: saved, changed: true };
}

export function saveSharedWorld(ownerId: string, world: World, options: WorldSaveOptions): WorldSaveResult {
  const storage = options.storage === undefined ? browserStorage() : options.storage;
  if (storage === null) throw new WorldStorageError("unavailable");
  assertOwner(ownerId);
  assertOwnerMatches(ownerId, world);
  assertValidWorld(world, true);
  discardRetiredWorldStorage(ownerId, storage);
  const published = readWorldEnvelope(ownerId, "published", storage);
  const publishedRevision = published?.revision ?? 0;
  if (options.expectedRevision !== publishedRevision) throw new WorldRevisionConflictError(options.expectedRevision, publishedRevision);
  const draft = readWorldEnvelope(ownerId, "draft", storage)
    ?? (published === null ? loadWorldRecord(ownerId, storage).world : { ...published, revision: 0 });
  const sharedDraft = mergeSharedFields(ownerId, draft, world);
  assertValidWorld(sharedDraft);
  if (!samePersistentWorld(sharedDraft, draft)) encodeWorldEnvelope(ownerId, { ...sharedDraft, revision: draft.revision + 1 });
  if (published === null || !samePersistentWorld(world, published)) encodeWorldEnvelope(ownerId, { ...world, revision: publishedRevision + 1 });
  // Keep the draft recoverable before publication; Storage has no cross-record transaction.
  const savedDraft = saveWorld(ownerId, sharedDraft, { expectedRevision: draft.revision, storage });
  const savedPublished = publishWorld(ownerId, world, { ...options, storage });
  return { ...savedPublished, changed: savedDraft.changed || savedPublished.changed };
}

// GC must fail closed if either live channel cannot be read safely.
export function loadWorldAssetReferences(ownerId: string, storage: WorldStorage | null = browserStorage()): ReadonlySet<string> | null {
  if (storage === null) return null;
  try {
    discardRetiredWorldStorage(ownerId, storage);
    const refs = new Set<string>();
    for (const channel of ["draft", "published"] as const) {
      const world = readWorldEnvelope(ownerId, channel, storage);
      if (world !== null) for (const ref of collectAssetRefs(world)) refs.add(ref);
    }
    return refs;
  } catch { return null; }
}

function samePersistentWorld(left: World, right: World): boolean {
  return JSON.stringify({ ...left, revision: 0 }) === JSON.stringify({ ...right, revision: 0 });
}

function mergeSharedFields(ownerId: string, draft: World, shared: World): World {
  const sharedMaps = new Map(shared.maps.map((map) => [map.id, map]));
  return {
    ...draft,
    avatars: mergeOwnedEntries(ownerId, draft.avatars, shared.avatars),
    ...(draft.characterDefinitions === undefined && shared.characterDefinitions === undefined
      ? {}
      : { characterDefinitions: mergeOwnedEntries(ownerId, draft.characterDefinitions ?? [], shared.characterDefinitions ?? []) }),
    maps: draft.maps.map((map) => {
      const sharedMap = sharedMaps.get(map.id);
      if (sharedMap === undefined) return map;
      const instances = new Map(sharedMap.furniture.map((instance) => [instance.id, instance]));
      return { ...map, furniture: map.furniture.map((instance) => {
        const current = instances.get(instance.id);
        return current === undefined ? instance : { ...instance, content: current.content, currentContentId: current.currentContentId, switchedBy: current.switchedBy };
      }) };
    }),
  };
}

function mergeOwnedEntries<T extends Readonly<{ id: string; ownerId: string }>>(ownerId: string, current: ReadonlyArray<T>, shared: ReadonlyArray<T>): ReadonlyArray<T> {
  const incoming = new Map(shared.filter((entry) => entry.ownerId === ownerId).map((entry) => [entry.id, entry]));
  const existing = new Map(current.map((entry) => [entry.id, entry]));
  const merged: T[] = [];
  for (const entry of current) {
    if (entry.ownerId !== ownerId) {
      if (incoming.has(entry.id)) throw new WorldStorageError("owner_mismatch");
      merged.push(entry);
    } else {
      const replacement = incoming.get(entry.id);
      if (replacement !== undefined) merged.push(replacement);
    }
  }
  for (const entry of incoming.values()) if (!existing.has(entry.id)) merged.push(entry);
  return merged;
}

function writeWorldEnvelope(ownerId: string, channel: WorldStorageChannel, world: World, storage: WorldStorage): void {
  const encoded = encodeWorldEnvelope(ownerId, world);
  try { storage.setItem(worldStorageKey(ownerId, channel), encoded); }
  catch (cause) { throw new WorldStorageError("write_failed", { cause }); }
}

function encodeWorldEnvelope(ownerId: string, world: World): string {
  const envelope: WorldEnvelope = { schema_version: 3, owner_id: ownerId, world };
  const encoded = JSON.stringify(envelope);
  if (encoded.length > MAX_STORED_CHARS) throw new WorldStorageError("too_large");
  return encoded;
}

function readWorldEnvelope(ownerId: string, channel: WorldStorageChannel, storage: WorldStorage): World | null {
  const raw = readStorage(storage, worldStorageKey(ownerId, channel));
  if (raw === null) return null;
  if (raw.length > MAX_STORED_CHARS) throw new WorldStorageError("too_large");
  let parsed: unknown;
  try { parsed = JSON.parse(raw) as unknown; }
  catch (cause) { throw new WorldStorageError("corrupt", { cause }); }
  if (!isRecord(parsed)) throw new WorldStorageError("corrupt");
  if (typeof parsed.schema_version === "number" && parsed.schema_version > 3) throw new WorldStorageError("future_version");
  if (isRecord(parsed.world) && typeof parsed.world.schemaVersion === "number" && parsed.world.schemaVersion > 3) throw new WorldStorageError("future_version");
  if (parsed.schema_version !== 3) throw new WorldStorageError("corrupt");
  if (parsed.owner_id !== ownerId) throw new WorldStorageError("owner_mismatch");
  let world: World;
  try { world = parseWorld(parsed.world); }
  catch (cause) { throw new WorldStorageError("corrupt", { cause }); }
  assertOwnerMatches(ownerId, world);
  return world;
}

/** Retires only this owner's old pixel-room records, never current or future worlds. */
export function discardRetiredWorldStorage(ownerId: string, storage: WorldStorage | null = browserStorage()): void {
  assertOwner(ownerId);
  if (storage === null) throw new WorldStorageError("unavailable");
  const retired = new Set<string>();
  for (const channel of ["draft", "published"] as const) {
    const key = worldStorageKey(ownerId, channel);
    const raw = readStorage(storage, key);
    if (raw === null) continue;
    const envelope = storageRecord(raw);
    const version = envelope.schema_version;
    const worldVersion = isRecord(envelope.world) ? envelope.world.schemaVersion : undefined;
    if ((typeof version === "number" && version > 3) || (typeof worldVersion === "number" && worldVersion > 3)) throw new WorldStorageError("future_version");
    if (envelope.owner_id !== ownerId) throw new WorldStorageError("owner_mismatch");
    if ((version === 1 || version === 2) && (worldVersion === 1 || worldVersion === 2)) retired.add(key);
    else if (version !== 3 || worldVersion !== 3) throw new WorldStorageError("corrupt");
  }
  const documentKey = `${RETIRED_DOCUMENT_PREFIX}:${encodeURIComponent(ownerId)}`;
  const documentRaw = readStorage(storage, documentKey);
  if (documentRaw !== null) {
    const document = storageRecord(documentRaw);
    if (typeof document.schema_version === "number" && document.schema_version > 1) throw new WorldStorageError("future_version");
    if (document.schema_version !== 1) throw new WorldStorageError("corrupt");
    retired.add(documentKey);
  }
  const importPrefix = `${RETIRED_IMPORT_PREFIX}:${encodeURIComponent(ownerId)}:`;
  if (storage.key !== undefined && typeof storage.length === "number") {
    // Inspect key names only; never read another module's or another owner's values.
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key?.startsWith(importPrefix)) {
        const raw = readStorage(storage, key);
        if (raw === null) continue;
        const marker = storageRecord(raw);
        if (typeof marker.schemaVersion === "number" && marker.schemaVersion > 1) throw new WorldStorageError("future_version");
        if (marker.schemaVersion !== 1) throw new WorldStorageError("corrupt");
        retired.add(key);
      }
    }
  }
  if (retired.size === 0) return;
  if (storage.removeItem === undefined) throw new WorldStorageError("unavailable");
  try { for (const key of retired) storage.removeItem(key); }
  catch (cause) { throw new WorldStorageError("write_failed", { cause }); }
}

function storageRecord(raw: string): Record<string, unknown> {
  let value: unknown;
  try { value = JSON.parse(raw) as unknown; }
  catch (cause) { throw new WorldStorageError("corrupt", { cause }); }
  if (!isRecord(value)) throw new WorldStorageError("corrupt");
  return value;
}

function readStorage(storage: WorldStorage, key: string): string | null {
  try { return storage.getItem(key); }
  catch (cause) { throw new WorldStorageError("unavailable", { cause }); }
}
function assertOwnerMatches(ownerId: string, world: World): void {
  if (world.ownerId !== ownerId) throw new WorldStorageError("owner_mismatch");
}
function assertOwner(ownerId: string): void {
  if (typeof ownerId !== "string" || ownerId.trim().length === 0 || Array.from(ownerId).length > 256 || UNSAFE_OWNER_CONTROLS.test(ownerId)) throw new Error("pixel_room.invalid_owner");
}
function browserStorage(): WorldStorage | null {
  try { return typeof localStorage === "undefined" ? null : localStorage; }
  catch { return null; }
}
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
