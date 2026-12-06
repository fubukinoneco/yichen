import type {
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type {
  PixelRoomActivityProjection,
  PixelRoomActorActivity,
} from "../modules/pixel-room/contracts.js";
import type {
  PixelRoomAssetMetadata,
  PixelRoomEphemeralAssetLease,
} from "../modules/pixel-room/runtime-contracts.js";
import type { WorldImageBackend } from "../modules/pixel-room/world-assets.js";
import {
  assertValidWorld,
  parseWorld,
  type World,
  type WorldMember,
} from "../modules/pixel-room/world-model.js";
import type { WorldRoomPersistence } from "../modules/pixel-room/world-ports.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import {
  type PixelAiAvatarSnapshot,
  parsePixelAiAvatarSnapshot,
} from "./pixel-ai-avatar-runtime.js";
import { beichenPositionArguments, parsePixelBeichenPosition, type PixelBeichenPositionSnapshot } from "./pixel-beichen-position.js";
import type { WorldRoomPresenceUpdate } from "../modules/pixel-room/world-ports.js";
import { PersonalPixelAiAppearance, samePixelSource } from "./personal-pixel-ai-appearance.js";
import { PersonalPixelProjectionRenderer, parsePersonalPixelProjection, type PersonalPixelProjection } from "./personal-pixel-source-projection.js";
import {
  type RemoteCapabilityCommandInvoker,
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "./remote-capability-runtime.js";
import {
  SERVER_WORLD_FRAGMENT_BYTES,
  SERVER_WORLD_MAX_BYTES,
  splitWorldBytes,
} from "./server-pixel-room-world-runtime.js";

export const PERSONAL_PIXEL_ROOM_CONTENT_ID = "system.pixel_room";
export const PERSONAL_PIXEL_ROOM_SOURCE_ACTION = "pixel_room.source";
export const PERSONAL_IMAGE_PART_BYTES = 16 * 1024;
export const PERSONAL_IMAGE_MAX_BYTES = 16 * 1024 * 1024;

export type PersonalWorldRuntimeOptions = Readonly<{
  mode: "personal" | "trusted_device";
  capability?: WorkspaceCapabilityRuntimePort;
  invokeCommand?: RemoteCapabilityCommandInvoker;
}>;
export type PersonalWorldSource = Readonly<{
  ownerId: string;
  workspaceId: string;
  displayName: string;
  hasWorld: boolean;
}>;

type Channel = "draft" | "published";
type SaveMode = "draft" | "publish" | "shared";
type PendingWrite = {
  mode: SaveMode;
  encoded: string;
  expectedRevision: number;
  expectedSourceRevision: number | null;
  uploadId: string;
  fragments: ReadonlyArray<string>;
  totalBytes: number;
  keys: ReadonlyArray<string>;
  partIndex: number;
};

export class PersonalWorldRuntimeError extends Error {
  constructor(
    readonly code: string,
    options?: ErrorOptions,
  ) {
    super(code, options);
    this.name = "PersonalWorldRuntimeError";
  }
}

/** Both A and its trusted entry use A's native storage; no browser fallback exists. */
export class PersonalWorldRuntime {
  readonly workspaceId: string;
  readonly mode: PersonalWorldRuntimeOptions["mode"];
  readonly persistence: WorldRoomPersistence;
  readonly assetBackend: WorldImageBackend;
  readonly #invokePort: WorkspaceCapabilityRuntimePort["invoke"];
  readonly #cache = new Map<
    Channel,
    Readonly<{ world: World; semantic: string; sourceRevision: number; sourceChannel: Channel }>
  >();
  #source: PersonalWorldSource | null = null;
  #bootstrap: World | null = null;
  #pendingWrite: PendingWrite | null = null;
  #writing = false;
  #disposed = false;
  #generation = 0;
  readonly #personalRenderer: PersonalPixelProjectionRenderer;
  #personalProjection: PersonalPixelProjection | null = null;

  constructor(workspaceId: string, options: PersonalWorldRuntimeOptions) {
    this.workspaceId = workspaceId;
    this.mode = options.mode;
    const localInvoke = options.invokeCommand ?? invokeDesktopCommand;
    this.#personalRenderer = new PersonalPixelProjectionRenderer(new PersonalPixelAiAppearance(async (action, arguments_, signal) => {
      this.#assertActive(signal);
      const result = await waitWithAbort(localInvoke<WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult>(
        "personal_pixel_room_invoke", "personal.pixel_room.invoke", { workspace_id: this.workspaceId, content_id: PERSONAL_PIXEL_ROOM_CONTENT_ID,
          action, effect: "read_only", arguments: arguments_ }), signal);
      this.#assertActive(signal);
      if (result.content_id !== PERSONAL_PIXEL_ROOM_CONTENT_ID || result.action !== action) throw invalidPayload();
      return record(result.data);
    }));
    const capability = options.capability;
    this.#invokePort =
      options.mode === "trusted_device"
        ? capability === undefined
          ? async () => {
              throw new PersonalWorldRuntimeError(
                "pixel_room.source_unavailable",
              );
            }
          : (request) => capability.invoke(request)
        : (request) =>
            localInvoke<
              WorkspaceRemoteCapabilityInvokeRequest,
              WorkspaceRemoteCapabilityInvokeResult
            >(
              "personal_pixel_room_invoke",
              "personal.pixel_room.invoke",
              request,
            );
    this.persistence = Object.freeze({
      load: async (signal: AbortSignal) => {
        this.#assertActive(signal);
        const bootstrap = this.#bootstrap;
        this.#bootstrap = null;
        return bootstrap ?? this.#readWorld("published", signal);
      },
      loadDraft: (signal: AbortSignal) => this.#readWorld("draft", signal),
      save: (world: World, expectedRevision: number, signal: AbortSignal) =>
        this.#writeWorld(world, expectedRevision, "draft", signal),
      publish: (world: World, expectedRevision: number, signal: AbortSignal) =>
        this.#writeWorld(world, expectedRevision, "publish", signal),
      saveShared: (
        world: World,
        expectedRevision: number,
        signal: AbortSignal,
      ) => this.#writeWorld(world, expectedRevision, "shared", signal),
      refresh: (world: World, signal: AbortSignal) =>
        this.refreshWorld(world, signal),
    });
    this.assetBackend = Object.freeze({
      save: (request, signal) => this.#saveImage(request, signal),
      load: (assetRef, signal) => this.#personalRenderer.appearances.hasAsset(assetRef)
        ? this.#personalRenderer.appearances.open(assetRef, signal) : this.#loadImage(assetRef, signal),
    });
  }

  get source(): PersonalWorldSource | null {
    return this.#source;
  }

  async loadSource(signal: AbortSignal): Promise<PersonalWorldSource> {
    this.#assertActive(signal);
    if (this.#source !== null) return this.#source;
    const data = await this.#invoke(
      PERSONAL_PIXEL_ROOM_SOURCE_ACTION,
      {},
      signal,
    );
    if (
      data.workspace_id !== this.workspaceId ||
      typeof data.source_owner_id !== "string" ||
      !/^[a-f0-9]{64}$/.test(data.source_owner_id) ||
      !visibleName(data.source_owner_display_name) ||
      typeof data.has_world !== "boolean"
    )
      throw invalidPayload();
    this.#source = {
      ownerId: data.source_owner_id,
      workspaceId: this.workspaceId,
      displayName: data.source_owner_display_name,
      hasWorld: data.has_world,
    };
    return this.#source;
  }

  async loadSnapshot(
    signal: AbortSignal,
  ): Promise<
    Readonly<{ world: World; member: WorldMember; source: PersonalWorldSource }>
  > {
    const source = await this.loadSource(signal);
    const world = await this.#readWorld("published", signal);
    this.#bootstrap = world;
    return {
      world,
      member: { memberId: source.ownerId, role: "owner", ...(this.mode === "personal" ? { nativeCore: true as const } : {}) },
      source,
    };
  }

  async refreshWorld(current: World, signal: AbortSignal): Promise<World> {
    const source = await this.loadSource(signal);
    if (current.ownerId !== source.ownerId)
      throw new PersonalWorldRuntimeError("pixel_room.owner_mismatch");
    const data = await this.#invoke(
      "pixel_room.world_read",
      {
        channel: "published",
        byte_offset: 0,
        max_bytes: 4,
        expected_revision: null,
        expected_source_revision: null,
      },
      signal,
    );
    const range = record(data.range);
    if (
      range.source_owner_id !== source.ownerId ||
      !safeInteger(range.revision)
    )
      throw invalidPayload();
    return range.revision === current.revision
      ? current
      : this.#readWorld("published", signal);
  }

  async readActivity(
    signal: AbortSignal,
  ): Promise<PixelRoomActivityProjection | null> {
    await this.loadSource(signal);
    const data = await this.#invoke("pixel_room.activity", {}, signal);
    if (data.projection === null) return null;
    const projection = record(data.projection);
    if (!safeInteger(projection.updatedAtUnixMs)) throw invalidPayload();
    return {
      updatedAtUnixMs: projection.updatedAtUnixMs,
      user: parseActivity(projection.user),
      beichen: parseActivity(projection.beichen),
    };
  }

  async readAiAvatar(signal: AbortSignal): Promise<PixelAiAvatarSnapshot> {
    const source = await this.loadSource(signal);
    const data = await this.#invoke("pixel_room.ai_avatar_read", {}, signal);
    return parsePixelAiAvatarSnapshot(data, source.ownerId, this.workspaceId);
  }

  async readBeichenPosition(signal: AbortSignal): Promise<PixelBeichenPositionSnapshot> {
    const source = await this.loadSource(signal);
    const data = await this.#invoke("pixel_room.beichen_position_read", {}, signal);
    return parsePixelBeichenPosition(data.position, source.ownerId, this.workspaceId);
  }

  async commandBeichenPosition(input: WorldRoomPresenceUpdate, signal: AbortSignal): Promise<PixelBeichenPositionSnapshot> {
    const source = await this.loadSource(signal);
    const key = mutationKey();
    const data = await this.#invoke("pixel_room.beichen_position_command", {
      mutation_id: key, presence: beichenPositionArguments(input),
    }, signal, key);
    return parsePixelBeichenPosition(data.position, source.ownerId, this.workspaceId);
  }

  async readPersonalSources(signal: AbortSignal) {
    const source = await this.loadSource(signal); const started = Date.now();
    const data = await this.#invoke("pixel_room.personal_sources", {}, signal);
    const snapshot = parsePersonalPixelProjection(data, source.ownerId, this.workspaceId);
    const actors = await this.#personalRenderer.project(snapshot, started, signal);
    this.#assertActive(signal); this.#personalProjection = snapshot;
    const visible = new Set(actors.map((actor) => actor.id));
    return { actors, publicAuthors: Object.fromEntries(snapshot.rows.filter((row) => visible.has(row.id)).map((row) => [row.id, row.actorId])),
      managedActors: this.mode === "personal" ? snapshot.rows.filter((row) => visible.has(row.id)).map((row) => ({ id: row.id,
        label: row.workspaceName === null ? row.name : `${row.name} (${row.workspaceName})` })) : [] };
  }
  personalSourceHost() { return this.#personalProjection?.host; }

  async commandPersonalSourcePosition(actorId: string, input: WorldRoomPresenceUpdate, signal: AbortSignal): Promise<void> {
    if (this.mode !== "personal") throw new PersonalWorldRuntimeError("pixel_room.local_owner_required");
    const snapshot = this.#personalProjection; const row = snapshot?.rows.find((row) => row.id === actorId && row.visible);
    if (snapshot === null || row === undefined) throw new PersonalWorldRuntimeError("pixel_room.source_unavailable");
    const key = mutationKey();
    const data = await this.#invoke("pixel_room.personal_beichen_position_command", { mutation_id: key, source_ref: row.source,
      expected_position_revision: row.revision, expected_world_revision: snapshot.worldRevision, presence: beichenPositionArguments(input) }, signal, key);
    if (!samePixelSource(data.source_ref, row.source) || data.actor_id !== row.actorId || data.position_revision !== row.revision + 1) throw invalidPayload();
    const parsed = parsePixelBeichenPosition({ source_owner_id: snapshot.host.person_id, workspace_id: this.workspaceId,
      presence: data.presence, updated_at_unix_ms: data.updated_at_unix_ms }, snapshot.host.person_id, this.workspaceId);
    if (JSON.stringify(beichenPositionArguments(parsed.presence)) !== JSON.stringify(beichenPositionArguments(input))) throw invalidPayload();
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#generation += 1;
    this.#source = null;
    this.#bootstrap = null;
    this.#pendingWrite = null;
    this.#cache.clear();
    this.#personalProjection = null;
    this.#personalRenderer.clear();
  }

  async #saveImage(
    input: Readonly<{
      bytes: Uint8Array;
      displayName: string;
      mimeType: string;
    }>,
    signal: AbortSignal,
  ): Promise<Readonly<{ asset: PixelRoomAssetMetadata; release(): void }>> {
    await this.loadSource(signal);
    if (
      input.bytes.byteLength < 1 ||
      input.bytes.byteLength > PERSONAL_IMAGE_MAX_BYTES
    )
      throw new PersonalWorldRuntimeError("pixel_room.asset_too_large");
    const digest = await globalThis.crypto.subtle.digest(
      "SHA-256",
      input.bytes as Uint8Array<ArrayBuffer>,
    );
    this.#assertActive(signal);
    const sha256 = Array.from(new Uint8Array(digest), (byte) =>
      byte.toString(16).padStart(2, "0"),
    ).join("");
    let uploadId: string | null = null;
    try {
      const beginKey = mutationKey();
      const begin = await this.#invoke(
        "pixel_room.image_upload_begin",
        {
          mutation_id: beginKey,
          mime_type: input.mimeType,
          display_name: input.displayName,
          total_byte_length: input.bytes.byteLength,
          sha256,
        },
        signal,
        beginKey,
      );
      uploadId = lowerHexId(begin.upload_id);
      const assetId = lowerHexId(begin.asset_id);
      for (
        let offset = 0, index = 0;
        offset < input.bytes.byteLength;
        offset += PERSONAL_IMAGE_PART_BYTES, index += 1
      ) {
        const key = mutationKey();
        const data = await this.#invoke(
          "pixel_room.image_upload_part",
          {
            mutation_id: key,
            upload_id: uploadId,
            part_index: index,
            bytes_base64: encodeBase64Url(
              input.bytes.subarray(offset, offset + PERSONAL_IMAGE_PART_BYTES),
            ),
          },
          signal,
          key,
        );
        if (data.received_parts !== index + 1) throw invalidPayload();
      }
      const finishKey = mutationKey();
      const finish = await this.#invoke(
        "pixel_room.image_upload_finish",
        { mutation_id: finishKey, upload_id: uploadId },
        signal,
        finishKey,
      );
      const asset = parseImageMetadata(finish.asset);
      if (
        asset.assetRef !== assetId ||
        asset.sizeBytes !== input.bytes.byteLength ||
        asset.displayName !== input.displayName ||
        asset.mimeType !== input.mimeType
      )
        throw invalidPayload();
      return { asset, release: () => undefined };
    } catch (cause) {
      if (uploadId !== null && !this.#disposed) {
        const key = mutationKey();
        const request: WorkspaceRemoteCapabilityInvokeRequest = {
          workspace_id: this.workspaceId,
          content_id: PERSONAL_PIXEL_ROOM_CONTENT_ID,
          action: "pixel_room.image_upload_abort",
          effect: "mutation",
          idempotency_key: key,
          arguments: { mutation_id: key, upload_id: uploadId },
        };
        // Cleanup owns only this upload; never wait on the source before closing a view.
        void this.#invokePort(request).catch(() => undefined);
      }
      throw cause;
    }
  }

  async #loadImage(
    assetRef: string,
    signal: AbortSignal,
  ): Promise<PixelRoomEphemeralAssetLease | null> {
    await this.loadSource(signal);
    lowerHexId(assetRef);
    let bytes: Uint8Array | null = null;
    let metadata: PixelRoomAssetMetadata | null = null;
    let offset = 0;
    try {
      for (
        let index = 0;
        index < PERSONAL_IMAGE_MAX_BYTES / PERSONAL_IMAGE_PART_BYTES;
        index += 1
      ) {
        const data = await this.#invoke(
          "pixel_room.image_read",
          {
            asset_id: assetRef,
            byte_offset: offset,
            max_bytes: PERSONAL_IMAGE_PART_BYTES,
          },
          signal,
        );
        const asset = parseImageMetadata(data.asset);
        if (
          asset.assetRef !== assetRef ||
          (metadata !== null &&
            (metadata.sizeBytes !== asset.sizeBytes ||
              metadata.mimeType !== asset.mimeType))
        )
          throw invalidPayload();
        if (bytes === null) {
          bytes = new Uint8Array(asset.sizeBytes);
          metadata = asset;
        }
        const chunk = decodeBase64Url(data.bytes_base64);
        try {
          if (
            chunk.byteLength === 0 ||
            offset + chunk.byteLength > bytes.byteLength ||
            data.next_byte_offset !==
              (offset + chunk.byteLength === bytes.byteLength
                ? null
                : offset + chunk.byteLength)
          )
            throw invalidPayload();
          bytes.set(chunk, offset);
          offset += chunk.byteLength;
        } finally {
          chunk.fill(0);
        }
        if (data.next_byte_offset === null) {
          const ownedBytes = bytes;
          return {
            asset: { ...asset, bytes: ownedBytes },
            release: () => ownedBytes.fill(0),
          };
        }
      }
      throw invalidPayload();
    } catch (cause) {
      bytes?.fill(0);
      if (
        cause instanceof Error &&
        "code" in cause &&
        cause.code === "pixel_room.asset_not_found"
      )
        return null;
      throw cause;
    }
  }

  async #readWorld(channel: Channel, signal: AbortSignal): Promise<World> {
    const source = await this.loadSource(signal);
    const fragments: string[] = [];
    let offset = 0;
    let revision: number | null = null;
    let sourceRevision: number | null = null;
    let sourceChannel: Channel | null = null;
    let totalBytes: number | null = null;
    for (let part = 0; part < 128; part += 1) {
      const data = await this.#invoke(
        "pixel_room.world_read",
        {
          channel,
          byte_offset: offset,
          max_bytes: SERVER_WORLD_FRAGMENT_BYTES,
          expected_revision: revision,
          expected_source_revision: sourceRevision,
        },
        signal,
      );
      const range = record(data.range);
      if (
        range.source_owner_id !== source.ownerId ||
        !safeInteger(range.revision) ||
        !safeInteger(range.source_revision) ||
        !(
          range.source_channel === "draft" ||
          range.source_channel === "published"
        ) ||
        typeof range.fragment !== "string" ||
        !safeInteger(range.total_byte_length) ||
        range.total_byte_length > SERVER_WORLD_MAX_BYTES ||
        !(
          range.next_byte_offset === null || safeInteger(range.next_byte_offset)
        )
      )
        throw invalidPayload();
      if (
        (revision !== null && revision !== range.revision) ||
        (sourceRevision !== null && sourceRevision !== range.source_revision) ||
        (sourceChannel !== null && sourceChannel !== range.source_channel) ||
        (totalBytes !== null && totalBytes !== range.total_byte_length)
      )
        throw new PersonalWorldRuntimeError("pixel_room.revision_conflict");
      revision = range.revision;
      sourceRevision = range.source_revision;
      sourceChannel = range.source_channel;
      totalBytes = range.total_byte_length;
      const bytes = new TextEncoder().encode(range.fragment).byteLength;
      if (
        bytes === 0 ||
        bytes > SERVER_WORLD_FRAGMENT_BYTES ||
        offset + bytes > totalBytes ||
        (range.next_byte_offset !== null &&
          range.next_byte_offset !== offset + bytes)
      )
        throw invalidPayload();
      fragments.push(range.fragment);
      offset += bytes;
      if (range.next_byte_offset === null) {
        if (offset !== totalBytes) throw invalidPayload();
        let decoded: unknown;
        try {
          decoded = JSON.parse(fragments.join("")) as unknown;
        } catch (cause) {
          throw new PersonalWorldRuntimeError("pixel_room.world_invalid", {
            cause,
          });
        }
        const world = parseWorld(decoded);
        if (
          world.ownerId !== source.ownerId ||
          world.revision !== sourceRevision ||
          (sourceChannel !== channel &&
            !(
              channel === "draft" &&
              sourceChannel === "published" &&
              revision === 0
            ))
        )
          throw invalidPayload();
        const channelWorld =
          world.revision === revision ? world : { ...world, revision };
        this.#cache.set(channel, {
          world: channelWorld,
          semantic: semanticWorld(channelWorld),
          sourceRevision,
          sourceChannel,
        });
        return channelWorld;
      }
    }
    throw new PersonalWorldRuntimeError("pixel_room.world_too_large");
  }

  async #writeWorld(
    world: World,
    expectedRevision: number,
    mode: SaveMode,
    signal: AbortSignal,
  ): Promise<World> {
    if (this.#writing)
      throw new PersonalWorldRuntimeError("pixel_room.write_busy");
    this.#writing = true;
    try {
      const source = await this.loadSource(signal);
      if (world.ownerId !== source.ownerId)
        throw new PersonalWorldRuntimeError("pixel_room.owner_mismatch");
      assertValidWorld(world, mode !== "draft");
      const channel: Channel = mode === "draft" ? "draft" : "published";
      const semantic = semanticWorld(world);
      const cached = this.#cache.get(channel);
      if (
        cached?.world.revision === expectedRevision &&
        cached.semantic === semantic
      )
        return cached.world;
      const encoded = JSON.stringify(world);
      let pending = this.#pendingWrite;
      if (
        pending === null ||
        pending.mode !== mode ||
        pending.expectedRevision !== expectedRevision ||
        pending.encoded !== encoded
      ) {
        const bytes = new TextEncoder().encode(encoded);
        if (bytes.byteLength > SERVER_WORLD_MAX_BYTES)
          throw new PersonalWorldRuntimeError("pixel_room.world_too_large");
        const fragments = splitWorldBytes(bytes);
        pending = {
          mode,
          encoded,
          expectedRevision,
          expectedSourceRevision: mode === "draft" && cached?.sourceChannel === "published"
            && cached.world.revision === expectedRevision ? cached.sourceRevision : null,
          fragments,
          uploadId: mutationKey(),
          totalBytes: bytes.byteLength,
          keys: fragments.map(() => mutationKey()),
          partIndex: 0,
        };
        this.#pendingWrite = pending;
      }
      for (
        ;
        pending.partIndex < pending.fragments.length;
        pending.partIndex += 1
      ) {
        const index = pending.partIndex;
        const key = pending.keys[index];
        const fragment = pending.fragments[index];
        if (key === undefined || fragment === undefined) throw invalidPayload();
        const data = await this.#invoke(
          "pixel_room.world_write_part",
          {
            mutation_id: key,
            upload_id: pending.uploadId,
            mode,
            expected_revision: expectedRevision,
            expected_source_revision: pending.expectedSourceRevision,
            part_index: index,
            part_count: pending.fragments.length,
            total_byte_length: pending.totalBytes,
            fragment,
          },
          signal,
          key,
        );
        const progress = record(data.progress);
        if (
          progress.upload_id !== pending.uploadId ||
          progress.received_parts !== index + 1 ||
          typeof progress.committed !== "boolean" ||
          typeof progress.changed !== "boolean"
        )
          throw invalidPayload();
        if (progress.committed) {
          if (
            index + 1 !== pending.fragments.length ||
            !safeInteger(progress.revision) ||
            progress.revision !== expectedRevision + (progress.changed ? 1 : 0)
          )
            throw invalidPayload();
          // Publication can preserve newer member edits that were not in the candidate.
          // Keep the original final-part intent until current owner readback succeeds.
          const saved = mode === "draft" ? { ...world, revision: progress.revision }
            : await this.#readWorld("published", signal);
          if (saved.revision < progress.revision) throw invalidPayload();
          this.#cache.set(channel, { world: saved, semantic: semanticWorld(saved),
            sourceRevision: saved.revision, sourceChannel: channel });
          this.#source = { ...source, hasWorld: true };
          this.#pendingWrite = null;
          return saved;
        }
      }
      throw invalidPayload();
    } finally {
      this.#writing = false;
    }
  }

  async #invoke(
    action: string,
    args: Record<string, unknown>,
    signal: AbortSignal,
    key?: string,
  ): Promise<Record<string, unknown>> {
    this.#assertActive(signal);
    const generation = this.#generation;
    const request: WorkspaceRemoteCapabilityInvokeRequest = {
      workspace_id: this.workspaceId,
      content_id: PERSONAL_PIXEL_ROOM_CONTENT_ID,
      action,
      effect: key === undefined ? "read_only" : "mutation",
      ...(key === undefined ? {} : { idempotency_key: key }),
      arguments: args,
    };
    const result = await waitWithAbort(this.#invokePort(request), signal);
    this.#assertActive(signal);
    if (generation !== this.#generation)
      throw new PersonalWorldRuntimeError("pixel_room.stale_response");
    if (
      result.content_id !== PERSONAL_PIXEL_ROOM_CONTENT_ID ||
      result.action !== action
    )
      throw invalidPayload();
    return record(result.data);
  }

  #assertActive(signal?: AbortSignal): void {
    if (this.#disposed)
      throw new PersonalWorldRuntimeError("pixel_room.disposed");
    signal?.throwIfAborted();
  }
}

export function createPersonalWorldRuntime(
  workspaceId: string,
  options: PersonalWorldRuntimeOptions,
): PersonalWorldRuntime {
  return new PersonalWorldRuntime(workspaceId, options);
}

function semanticWorld(world: World): string {
  return JSON.stringify({ ...world, revision: 0 });
}
function mutationKey(): string {
  return new RemoteMutationKeyLease().keyFor("personal-room-write");
}
function safeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value))
    throw invalidPayload();
  return value as Record<string, unknown>;
}
function invalidPayload(): PersonalWorldRuntimeError {
  return new PersonalWorldRuntimeError("pixel_room.invalid_source_payload");
}

function lowerHexId(value: unknown): string {
  if (
    typeof value !== "string" ||
    !/^[a-f0-9]{32}$/.test(value) ||
    /^0+$/.test(value)
  )
    throw invalidPayload();
  return value;
}

function visibleName(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    value.length <= 256 &&
    !hasControlCharacters(value)
  );
}

function parseImageMetadata(value: unknown): PixelRoomAssetMetadata {
  const asset = record(value);
  const assetRef = lowerHexId(asset.assetRef);
  if (
    asset.kind !== "image" ||
    !visibleName(asset.displayName) ||
    /[/\\]/.test(asset.displayName) ||
    !["image/png", "image/jpeg", "image/webp", "image/gif"].includes(
      String(asset.mimeType),
    ) ||
    !safeInteger(asset.sizeBytes) ||
    asset.sizeBytes < 1 ||
    asset.sizeBytes > PERSONAL_IMAGE_MAX_BYTES
  )
    throw invalidPayload();
  return {
    assetRef,
    kind: "image",
    mimeType: asset.mimeType as string,
    displayName: asset.displayName,
    sizeBytes: asset.sizeBytes,
  };
}

function parseActivity(value: unknown): PixelRoomActorActivity | null {
  if (value === null) return null;
  const activity = record(value);
  if (
    ![
      "idle",
      "active",
      "focusing",
      "thinking",
      "working",
      "speaking",
      "away",
      "failed",
    ].includes(String(activity.state)) ||
    !(
      activity.statusText === null ||
      (typeof activity.statusText === "string" &&
        activity.statusText.length <= 80 &&
        !hasControlCharacters(activity.statusText))
    )
  )
    throw invalidPayload();
  return {
    state: activity.state as PixelRoomActorActivity["state"],
    statusText: activity.statusText as string | null,
  };
}

function encodeBase64Url(bytes: Uint8Array): string {
  let binary = "";
  for (let offset = 0; offset < bytes.byteLength; offset += 8192)
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  return globalThis
    .btoa(binary)
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "");
}

function hasControlCharacters(value: string): boolean {
  return Array.from(value).some((character) => {
    const code = character.charCodeAt(0);
    return code < 32 || code === 127;
  });
}

function decodeBase64Url(value: unknown): Uint8Array {
  if (
    typeof value !== "string" ||
    value.length > Math.ceil((PERSONAL_IMAGE_PART_BYTES * 4) / 3) ||
    value.length % 4 === 1 ||
    !/^[A-Za-z0-9_-]*$/.test(value)
  )
    throw invalidPayload();
  let binary: string;
  try {
    binary = globalThis.atob(value.replace(/-/g, "+").replace(/_/g, "/"));
  } catch {
    throw invalidPayload();
  }
  return Uint8Array.from(binary, (character) => character.charCodeAt(0));
}

function waitWithAbort<T>(
  pending: Promise<T>,
  signal: AbortSignal,
): Promise<T> {
  if (signal.aborted) return Promise.reject(signal.reason);
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    const finish = (operation: () => void): void => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", abort);
      operation();
    };
    const abort = () => finish(() => reject(signal.reason));
    signal.addEventListener("abort", abort, { once: true });
    void pending.then(
      (value) => finish(() => resolve(value)),
      (cause: unknown) => finish(() => reject(cause)),
    );
  });
}
