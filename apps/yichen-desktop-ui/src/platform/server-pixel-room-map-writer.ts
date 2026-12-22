import {
  canEditMap,
  collectAssetRefs,
  parseWorld,
  validateWorld,
  type FurnitureDefinition,
  type RoomMap,
  type World,
  type WorldMember,
} from "../modules/pixel-room/world-model.js";
import type { WorldMapSaveProgress } from "../modules/pixel-room/world-ports.js";
import { RemoteMutationKeyLease } from "./remote-mutation-key-lease.js";
import type {
  ServerPixelRoomMapWritePart,
  ServerPixelRoomMapWritePort,
  ServerPixelRoomMapWriteProgress,
} from "./server-pixel-room-runtime-port.js";

type Edit = Readonly<{ before: RoomMap; after: RoomMap }>;
type Upload = {
  parts: ReadonlyArray<ServerPixelRoomMapWritePart>;
  next: number;
  committedRevision: number | null;
  uncertainPart: number | null;
};
type Pending = {
  original: World;
  draft: World;
  actual: World;
  edits: ReadonlyArray<Edit>;
  saved: string[];
  index: number;
  upload: Upload | null;
};

export class ServerMapSaveError extends Error {
  constructor(readonly code: string) { super(code); this.name = "ServerMapSaveError"; }
}

export function isConfirmedMapSaveConflict(code: unknown): code is "remote.idempotency_conflict" | "pixel_room.revision_conflict" {
  return code === "remote.idempotency_conflict" || code === "pixel_room.revision_conflict";
}

/** A bounded sequence of original single-map intents, never a whole-world mutation. */
export class ServerPixelRoomMapWriter {
  #pending: Pending | null = null;
  #working = false;
  #conflict: ServerMapSaveError | null = null;

  constructor(
    readonly port: ServerPixelRoomMapWritePort,
    readonly read: (signal: AbortSignal) => Promise<World>,
    readonly member: () => WorldMember | null,
    readonly assertCurrent: (signal: AbortSignal) => void,
    readonly split: (bytes: Uint8Array) => ReadonlyArray<string>,
  ) {}

  retireConflictedIntent(): void {
    if (this.#working || this.#conflict === null) throw new ServerMapSaveError("pixel_room.save_busy");
    this.#pending = null;
    this.#conflict = null;
  }

  async save(world: World, baseline: World, expectedRevision: number, signal: AbortSignal,
    onCommitted?: (progress: WorldMapSaveProgress) => void): Promise<World> {
    this.assertCurrent(signal);
    if (this.#working) throw new ServerMapSaveError("pixel_room.save_busy");
    if (this.#conflict !== null) throw this.#conflict;
    const candidate = clone(world);
    let pending = this.#pending;
    if (pending !== null) {
      if (!sameIntent(candidate, pending.original) && !sameIntent(candidate, pending.draft))
        throw new ServerMapSaveError("pixel_room.original_save_pending");
    } else {
      if (baseline.revision !== expectedRevision) {
        this.#conflict = new ServerMapSaveError("pixel_room.revision_conflict");
        throw this.#conflict;
      }
      const member = this.member();
      if (member === null || member.roomScope === undefined || member.nativeCore === true)
        throw new ServerMapSaveError("pixel_room.member_scope_unavailable");
      const edits = plan(baseline, candidate, member);
      if (edits.length === 0) return baseline;
      pending = { original: candidate, draft: candidate, actual: clone(baseline), edits, saved: [], index: 0, upload: null };
      this.#pending = pending;
    }
    this.#working = true;
    try {
      if (pending.saved.length > 0)
        onCommitted?.({ committedWorld: pending.actual, pendingWorld: pending.draft, savedMapIds: [...pending.saved] });
      while (pending.index < pending.edits.length) {
        this.assertCurrent(signal);
        const edit = pending.edits[pending.index]!;
        if (pending.upload === null) {
          const current = pending.actual.maps.find((map) => map.id === edit.before.id);
          if (!same(current, edit.before)) throw new ServerMapSaveError("pixel_room.revision_conflict");
          const patch = patchFor(pending.actual, pending.original, edit.after);
          pending.upload = createUpload(edit.after.id, pending.actual.revision, patch, this.split);
        }
        const upload = pending.upload;
        while (upload.next < upload.parts.length) {
          this.assertCurrent(signal);
          const part = upload.parts[upload.next]!;
          let response: ServerPixelRoomMapWriteProgress;
          try {
            response = await this.port.writePart(part, signal);
            validateProgress(part, response);
          }
          catch (cause) {
            const code = typeof cause === "object" && cause !== null && "code" in cause ? cause.code : cause;
            // A later rejection cannot prove a prior uncertain delivery never committed (receipts expire).
            if (upload.uncertainPart !== upload.next && isConfirmedMapSaveConflict(code)) throw new ServerMapSaveError(code);
            upload.uncertainPart = upload.next;
            throw new ServerMapSaveError("remote.mutation_outcome_unknown");
          }
          // Keep the receipt even when the view is cancelled after the physical request settles.
          upload.uncertainPart = null;
          upload.next += 1;
          if (response.committed) upload.committedRevision = response.revision;
        }
        this.assertCurrent(signal);
        if (upload.committedRevision === null) throw new ServerMapSaveError("remote.mutation_outcome_unknown");
        let actual: World;
        try {
          actual = await this.read(signal);
          this.assertCurrent(signal);
          if (actual.ownerId !== pending.actual.ownerId || actual.id !== pending.actual.id
            || actual.revision < upload.committedRevision) throw new Error("invalid readback");
        } catch {
          // This upload is already committed: a later retry reads it back and never sends it again.
          throw new ServerMapSaveError("remote.mutation_outcome_unknown");
        }
        pending.actual = actual;
        pending.saved.push(edit.after.id);
        pending.index += 1;
        pending.upload = null;
        pending.draft = remainingDraft(pending);
        onCommitted?.({ committedWorld: actual, pendingWorld: pending.draft, savedMapIds: [...pending.saved] });
      }
      this.#pending = null;
      return pending.actual;
    } catch (error) {
      if (error instanceof ServerMapSaveError && isConfirmedMapSaveConflict(error.code)) this.#conflict = error;
      throw error;
    } finally {
      this.#working = false;
    }
  }
}

function clone(world: World): World { return parseWorld(structuredClone(world)); }
function same(a: unknown, b: unknown): boolean { return JSON.stringify(a) === JSON.stringify(b); }
function sameIntent(a: World, b: World): boolean { return same({ ...a, revision: 0 }, { ...b, revision: 0 }); }
function root(world: World) {
  const { revision: _revision, maps: _maps, tileDefinitions: _tiles, furnitureDefinitions: _furniture, ...rest } = world;
  return rest;
}
function key(definition: FurnitureDefinition): string { return `${definition.id}:${definition.version}`; }
function references(map: RoomMap) {
  return { tiles: new Set(map.tiles.map((tile) => tile.definitionId)),
    furniture: new Set(map.furniture.map((item) => `${item.definitionId}:${item.definitionVersion}`)) };
}

function plan(base: World, candidate: World, member: WorldMember): ReadonlyArray<Edit> {
  if (!validateWorld(candidate, { forPublish: true }).valid || new TextEncoder().encode(JSON.stringify(candidate)).length > 2 * 1024 * 1024)
    throw new ServerMapSaveError("pixel_room.world_invalid");
  if (!same(root(base), root(candidate)) || base.maps.length !== candidate.maps.length)
    throw new ServerMapSaveError("pixel_room.map_identity_changed");
  const edits: Edit[] = [];
  for (const previous of base.maps) {
    const next = candidate.maps.find((map) => map.id === previous.id);
    if (next === undefined || !same(next.ownership, previous.ownership)) throw new ServerMapSaveError("pixel_room.map_identity_changed");
    if (same(previous, next)) continue;
    if (!canEditMap(previous, member)) throw new ServerMapSaveError("pixel_room.map_edit_denied");
    edits.push({ before: previous, after: next });
  }
  validateDefinitions(base.tileDefinitions, candidate.tileDefinitions, (item) => item.id,
    new Set(edits.flatMap((edit) => [...references(edit.after).tiles])));
  validateDefinitions(base.furnitureDefinitions, candidate.furnitureDefinitions, key,
    new Set(edits.flatMap((edit) => [...references(edit.after).furniture])));
  const assets = collectAssetRefs(base);
  if ([...collectAssetRefs(candidate)].some((asset) => !assets.has(asset)))
    throw new ServerMapSaveError("pixel_room.canonical_media_unavailable");
  return edits;
}

function validateDefinitions<T>(base: ReadonlyArray<T>, next: ReadonlyArray<T>, keyOf: (item: T) => string, refs: ReadonlySet<string>) {
  const originals = new Map(base.map((item) => [keyOf(item), item]));
  const candidates = new Map(next.map((item) => [keyOf(item), item]));
  for (const [id, previous] of originals) if (!same(previous, candidates.get(id)))
    throw new ServerMapSaveError("pixel_room.definition_conflict");
  for (const id of candidates.keys()) if (!originals.has(id) && !refs.has(id))
    throw new ServerMapSaveError("pixel_room.definition_unreferenced");
}

function patchFor(actual: World, desired: World, map: RoomMap) {
  const refs = references(map);
  const tiles = new Map(actual.tileDefinitions.map((item) => [item.id, item]));
  const furniture = new Map(actual.furnitureDefinitions.map((item) => [key(item), item]));
  const addedTiles = desired.tileDefinitions.filter((item) => refs.tiles.has(item.id) && !tiles.has(item.id));
  const addedFurniture = desired.furnitureDefinitions.filter((item) => refs.furniture.has(key(item)) && !furniture.has(key(item)));
  for (const item of desired.tileDefinitions) if (refs.tiles.has(item.id) && tiles.has(item.id) && !same(tiles.get(item.id), item))
    throw new ServerMapSaveError("pixel_room.definition_conflict");
  for (const item of desired.furnitureDefinitions) if (refs.furniture.has(key(item)) && furniture.has(key(item)) && !same(furniture.get(key(item)), item))
    throw new ServerMapSaveError("pixel_room.definition_conflict");
  return { map, added_tile_definitions: addedTiles, added_furniture_definitions: addedFurniture };
}

function remainingDraft(pending: Pending): World {
  const remaining = new Map(pending.edits.slice(pending.index).map((edit) => [edit.after.id, edit.after]));
  const tiles = new Map(pending.actual.tileDefinitions.map((item) => [item.id, item]));
  const furniture = new Map(pending.actual.furnitureDefinitions.map((item) => [key(item), item]));
  for (const map of remaining.values()) {
    const refs = references(map);
    for (const item of pending.original.tileDefinitions) if (refs.tiles.has(item.id) && !tiles.has(item.id)) tiles.set(item.id, item);
    for (const item of pending.original.furnitureDefinitions) if (refs.furniture.has(key(item)) && !furniture.has(key(item))) furniture.set(key(item), item);
  }
  return { ...pending.actual, maps: pending.actual.maps.map((map) => remaining.get(map.id) ?? map),
    tileDefinitions: [...tiles.values()], furnitureDefinitions: [...furniture.values()] };
}

function createUpload(mapId: string, revision: number, patch: unknown, split: (bytes: Uint8Array) => ReadonlyArray<string>): Upload {
  const encoded = JSON.stringify(patch);
  const bytes = new TextEncoder().encode(encoded);
  if (bytes.length === 0 || bytes.length > 2 * 1024 * 1024) throw new ServerMapSaveError("pixel_room.world_too_large");
  const fragments = split(bytes);
  if (fragments.length > 128) throw new ServerMapSaveError("pixel_room.world_too_large");
  const upload = new RemoteMutationKeyLease().keyFor("map-upload");
  return { next: 0, committedRevision: null, uncertainPart: null, parts: fragments.map((fragment, index) => ({
    mutation_id: new RemoteMutationKeyLease().keyFor("map-part"), upload_id: upload, map_id: mapId,
    expected_revision: revision, part_index: index, part_count: fragments.length, total_byte_length: bytes.length, fragment,
  })) };
}

function validateProgress(part: ServerPixelRoomMapWritePart, result: ServerPixelRoomMapWriteProgress) {
  if (result.upload_id !== part.upload_id || result.received_parts !== part.part_index + 1
    || result.committed !== (result.received_parts === part.part_count) || typeof result.changed !== "boolean"
    || !Number.isSafeInteger(result.revision) || result.revision !== part.expected_revision + Number(result.changed)
    || (!result.committed && result.changed)) throw new ServerMapSaveError("remote.mutation_outcome_unknown");
}
