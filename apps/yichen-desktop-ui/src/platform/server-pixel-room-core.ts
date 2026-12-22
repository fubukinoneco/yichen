import type { PixelRoomActivityProjection } from "../modules/pixel-room/contracts.js";
import type { WorldImageBackend } from "../modules/pixel-room/world-assets-core.js";
import {
  CHARACTER_ACTION_IDS,
  type CharacterActionId,
  type CharacterDefinition,
  type Direction,
  type GridPoint,
  type Pose,
  parseWorld,
  type World,
  type WorldMember,
} from "../modules/pixel-room/world-model.js";
import type { WorldRoomPersistence } from "../modules/pixel-room/world-ports.js";
import { RemoteMutationKeyLease } from "./remote-mutation-key-lease.js";
import { readGuestConversationActors } from "./guest-conversation-actors.js";
import {
  SERVER_PIXEL_ROOM_CONTENT_ID,
  type ServerPixelRoomAppearancePort,
  type ServerPixelRoomMediaFactory,
  type ServerPixelRoomMapWritePort,
  type ServerPixelRoomResourceInvoke,
  type ServerPixelRoomRuntimePorts,
} from "./server-pixel-room-runtime-port.js";
import { ServerPixelRoomMapWriter } from "./server-pixel-room-map-writer.js";
import { PersonalPixelProjectionRenderer, parsePersonalPixelProjection } from "./personal-pixel-source-projection.js";

export const PIXEL_ROOM_WORLD_READ_ACTION = "pixel_room.world_read";
export const PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION =
  "pixel_room.world_presence_list";
export const PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION =
  "pixel_room.world_presence_update";
export const SERVER_WORLD_MAX_BYTES = 2 * 1024 * 1024;
export const SERVER_WORLD_FRAGMENT_BYTES = 32 * 1024;
const WORLD_SAFE_FRAGMENT_BYTES = 24 * 1024;
// biome-ignore lint/suspicious/noControlCharactersInRegex: Presence labels intentionally reject C0 and C1 control characters.
const UNSAFE_LABEL_CONTROLS = /[\u0000-\u001f\u007f-\u009f]/;

type Channel = "draft" | "published";
export type PublishedRoomSource = Readonly<{
  ownerPersonId: string;
  personalWorkspaceId: string;
  ownerMemberId: string;
  frameworkActorId: string | null;
}>;
type ReadRange = Readonly<{
  revision: number;
  sourceRevision: number;
  sourceChannel: Channel;
  fragment: string;
  nextByteOffset: number | null;
  totalByteLength: number;
  memberId: string;
  displayName: string;
  role: WorldMember["role"];
  source: PublishedRoomSource;
}>;

export type ServerWorldActorPresence = Readonly<{
  id: string;
  memberId: string | null;
  displayName: string;
  ownerLabel: string;
  mapId: string;
  position: GridPoint;
  pose: Pose;
  direction?: Direction;
  action?: CharacterActionId;
  statusText: string;
  furnitureInstanceId: string | null;
  usePointId: string | null;
  updatedAtUnixMs: number;
  expiresAtUnixMs: number | null;
  appearanceVersion?: string;
  characterDefinition?: CharacterDefinition;
}>;
export type ServerWorldPresenceInput = Readonly<{
  actorKind: "member" | "beichen";
  beichenPlacementIntent?: "initial" | "command" | "status";
  mapId: string;
  position: GridPoint;
  pose: Pose;
  direction?: Direction;
  action?: CharacterActionId;
  statusText: string;
  furnitureInstanceId: string | null;
  usePointId: string | null;
}>;
export type ServerWorldPresenceSnapshot = Readonly<{
  actors: ReadonlyArray<ServerWorldActorPresence>;
  activity: PixelRoomActivityProjection | null;
  worldRevision: number;
  serverNowUnixMs?: number;
  serverUtcOffsetMinutes?: number;
}>;

export class ServerWorldRuntimeError extends Error {
  constructor(
    readonly code: string,
    options?: ErrorOptions,
  ) {
    super(code, options);
    this.name = "ServerWorldRuntimeError";
  }
}

export class ServerWorldRuntimeCore {
  readonly workspaceId: string;
  readonly persistence: WorldRoomPersistence;
  readonly assetBackend: WorldImageBackend;
  readonly #ports: ServerPixelRoomRuntimePorts;
  #member: WorldMember | null = null;
  #memberDisplayName = "";
  #disposed = false;
  #generation = 0;
  #bootstrap: World | null = null;
  #lastWorld: World | null = null;
  #source: PublishedRoomSource | null = null;
  readonly #viewId = randomKey();
  readonly #publishedKinds = new Set<ServerWorldPresenceInput["actorKind"]>();
  readonly #pendingPresence = new Set<Promise<void>>();
  readonly #presenceIntents = new Map<
    ServerWorldPresenceInput["actorKind"],
    number
  >();
  readonly #presenceCleanup = new Map<
    ServerWorldPresenceInput["actorKind"],
    Promise<void>
  >();
  #presenceClosed = false;
  #closingPresence: Promise<void> | null = null;
  #presenceSnapshot: ServerWorldPresenceSnapshot | null = null;
  #guestPublicAuthors: Record<string, string> = {};
  #guestAuthorsRefreshAt = 0;
  #assetTail: Promise<void> = Promise.resolve();
  #appearances: ServerPixelRoomAppearancePort;
  readonly #resumeMedia: () => void;
  #mediaSuspended = false;
  #displayGeneration = 0;
  #personalRenderer: PersonalPixelProjectionRenderer | null;
  #personalPublicAuthors: Readonly<Record<string, string>> = {};
  #publicConversationIds: readonly string[] = [];
  #publicDirectoryRead = false;
  readonly #mapWriter: ServerPixelRoomMapWriter | null;

  constructor(
    workspaceId: string,
    ports: ServerPixelRoomRuntimePorts,
    mediaFactory: ServerPixelRoomMediaFactory,
    mapWrite?: ServerPixelRoomMapWritePort,
  ) {
    if (!/^[a-f0-9]{32}$/.test(workspaceId))
      throw new ServerWorldRuntimeError("pixel_room.workspace_invalid");
    this.workspaceId = workspaceId;
    this.#ports = ports;
    const writer = mapWrite === undefined ? null : new ServerPixelRoomMapWriter(mapWrite,
      (signal) => this.#readWorld("published", signal), () => this.#member,
      (signal) => this.#assertActive(signal), splitWorldBytes);
    this.#mapWriter = writer;
    const save: WorldRoomPersistence["save"] = async (world, expectedRevision, signal, onCommitted) => {
      this.#assertActive(signal);
      if (writer === null) throw new ServerWorldRuntimeError("pixel_room.published_projection_read_only");
      if (this.#lastWorld === null) throw invalidPayload();
      return writer.save(world, this.#lastWorld, expectedRevision, signal, onCommitted);
    };
    this.persistence = Object.freeze({
      load: async (signal: AbortSignal) => {
        this.#assertActive(signal);
        const bootstrap = this.#bootstrap;
        this.#bootstrap = null;
        return bootstrap ?? this.#readWorld("published", signal);
      },
      save,
      ...(writer === null ? {} : { saveShared: save, saveIsPublished: true as const }),
      refresh: (world: World, signal: AbortSignal) =>
        this.refreshWorld(world, signal),
    });
    const invoke: ServerPixelRoomResourceInvoke = async (request) => {
      this.#assertActive();
      const generation = this.#generation;
      const result = await this.#ports.resource.invoke({
        workspace_id: this.workspaceId,
        content_id: SERVER_PIXEL_ROOM_CONTENT_ID,
        operation: request.operation,
        effect: request.capability === "read" ? "read_only" : "mutation",
        ...(request.idempotencyKey === undefined
          ? {}
          : { idempotency_key: request.idempotencyKey }),
        arguments: request.arguments,
      });
      this.#assertGeneration(generation);
      if (
        result.content_id !== SERVER_PIXEL_ROOM_CONTENT_ID ||
        result.operation !== request.operation ||
        !isRecord(result.data)
      )
        throw invalidPayload();
      return result.data;
    };
    let media = mediaFactory(workspaceId, invoke);
    this.#appearances = media.appearances;
    this.#personalRenderer = media.personalAppearances === undefined ? null : new PersonalPixelProjectionRenderer(media.personalAppearances);
    this.#resumeMedia = () => {
      if (!this.#mediaSuspended) return;
      media = mediaFactory(workspaceId, invoke);
      this.#appearances = media.appearances;
      this.#personalRenderer = media.personalAppearances === undefined ? null : new PersonalPixelProjectionRenderer(media.personalAppearances);
      this.#mediaSuspended = false;
    };
    this.assetBackend = Object.freeze({
      save: async () => {
        throw new ServerWorldRuntimeError(
          "pixel_room.published_projection_read_only",
        );
      },
      load: (assetRef: string, signal: AbortSignal) => {
        const displayMedia = media;
        const displayGeneration = this.#displayGeneration;
        const result = this.#assetTail.then(async () => {
          this.#assertDisplay(displayGeneration, signal);
          const lease = await (displayMedia.appearances.hasAsset(assetRef)
            ? displayMedia.appearances.open(assetRef, signal)
            : displayMedia.personalAppearances?.hasAsset(assetRef)
              ? displayMedia.personalAppearances.open(assetRef, signal)
            : displayMedia.openImage(assetRef, signal));
          try {
            this.#assertDisplay(displayGeneration, signal);
            return lease;
          } catch (error) {
            lease.release();
            throw error;
          }
        });
        this.#assetTail = result.then(
          () => undefined,
          () => undefined,
        );
        return result;
      },
    });
  }

  get member(): WorldMember | null {
    return this.#member;
  }
  get source(): PublishedRoomSource | null {
    return this.#source;
  }
  get ownerId(): string {
    if (this.#source === null) throw invalidPayload();
    return this.#source.ownerPersonId;
  }
  get memberDisplayName(): string {
    return this.#memberDisplayName;
  }
  get presenceSnapshot(): ServerWorldPresenceSnapshot | null {
    return this.#presenceSnapshot;
  }
  hasAppearanceAsset(assetRef: string): boolean {
    return this.#appearances.hasAsset(assetRef) || this.#personalRenderer?.appearances.hasAsset(assetRef) === true;
  }
  appearanceAssetIds(): Iterable<string> {
    return [...this.#appearances.assetIds(), ...(this.#personalRenderer?.appearances.assetIds() ?? [])];
  }

  publicAuthors(): Readonly<Record<string, string>> {
    const source = this.#source;
    if (source === null) return {};
    const authors: Record<string, string> = {
      ...this.#guestPublicAuthors,
      ...this.#personalPublicAuthors,
      owner: source.ownerMemberId,
      ...(source.frameworkActorId === null ? {} : { beichen: source.frameworkActorId }),
    };
    // Server presence validates the member binding. Companion actors keep their separate AI author.
    for (const actor of this.#presenceSnapshot?.actors ?? []) {
      if (actor.memberId !== null && actor.id === `member:${actor.memberId}`)
        authors[actor.id] = actor.memberId;
    }
    return authors;
  }
  publicConversationIds(): readonly string[] { return this.#publicConversationIds; }

  async loadPublishedSource(signal: AbortSignal): Promise<
    Readonly<{
      source: PublishedRoomSource;
      member: WorldMember;
      displayName: string;
    }>
  > {
    const data = await this.#invoke(
      PIXEL_ROOM_WORLD_READ_ACTION,
      {
        channel: "published",
        byte_offset: 0,
        max_bytes: 1,
        expected_revision: null,
        expected_source_revision: null,
      },
      signal,
    );
    const range = parseRange(data.range);
    if (
      range.sourceChannel !== "published" ||
      range.revision !== range.sourceRevision ||
      (this.#source !== null && !sameSource(this.#source, range.source))
    )
      throw invalidPayload();
    this.#source = range.source;
    this.#member = { memberId: range.memberId, role: range.role,
      roomScope: { publishedWorkspaceId: this.workspaceId, memberId: range.memberId } };
    this.#memberDisplayName = range.displayName;
    return {
      source: range.source,
      member: this.#member,
      displayName: range.displayName,
    };
  }

  async readPresence(
    signal: AbortSignal,
  ): Promise<ServerWorldPresenceSnapshot> {
    const requestStarted = Date.now();
    const displayGeneration = this.#displayGeneration;
    const appearances = this.#appearances;
    this.#assertDisplay(displayGeneration, signal);
    const data = await this.#invoke(
      PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
      {},
      signal,
    );
    this.#assertDisplay(displayGeneration, signal);
    if (this.#source === null) throw invalidPayload();
    const parsed = parsePresenceSnapshot(
      data.snapshot,
      this.#member,
      this.#source,
    );
    if (
      parsed.actors.some((actor) => actor.id.startsWith("beichen:")) &&
      Date.now() >= this.#guestAuthorsRefreshAt
    ) {
      try {
        const guests = await readGuestConversationActors(
          this.#ports.capability,
          this.workspaceId,
        );
        this.#assertDisplay(displayGeneration, signal);
        this.#guestPublicAuthors = Object.fromEntries(
          guests
            .filter((actor) => actor.enabled)
            .map((actor) => [
              `beichen:${actor.owner_member_id}`,
              actor.actor_id,
            ]),
        );
      } catch {
        this.#assertDisplay(displayGeneration, signal);
        // Older peers have no guest relay metadata; never substitute a human author.
        this.#guestPublicAuthors = {};
      }
      this.#guestAuthorsRefreshAt = Date.now() + 30_000;
    }
    const versions = new Map<string, string>();
    for (const actor of parsed.actors) {
      if (actor.appearanceVersion !== undefined)
        versions.set(
          actor.memberId ?? this.#source.ownerMemberId,
          actor.appearanceVersion,
        );
    }
    appearances.retain(versions);
    const actors: ServerWorldActorPresence[] = [];
    for (const actor of parsed.actors) {
      if (actor.appearanceVersion === undefined) {
        actors.push(actor);
        continue;
      }
      try {
        const characterDefinition = await appearances.character(
          actor.memberId ?? this.#source.ownerMemberId,
          actor.appearanceVersion,
          signal,
        );
        this.#assertDisplay(displayGeneration, signal);
        actors.push({ ...actor, characterDefinition });
      } catch {
        this.#assertDisplay(displayGeneration, signal);
        actors.push(actor);
      }
    }
    this.#personalPublicAuthors = {};
    if (data.personal_sources !== undefined && this.#personalRenderer !== null) {
      const personal = parsePersonalPixelProjection(data.personal_sources, this.#source.ownerPersonId, this.#source.personalWorkspaceId);
      if (personal.worldRevision !== parsed.worldRevision) throw invalidPayload();
      const projected = await this.#personalRenderer.project(personal, requestStarted, signal);
      this.#assertDisplay(displayGeneration, signal);
      for (const actor of projected) actors.push({ ...actor, furnitureInstanceId: actor.furnitureInstanceId ?? null, usePointId: actor.usePointId ?? null });
      const visible = new Set(projected.map((row) => row.id));
      this.#personalPublicAuthors = Object.fromEntries(personal.rows.filter((row) => visible.has(row.id)).map((row) => [row.id, row.actorId]));
    } else this.#personalRenderer?.clear();
    const readConversationThreads = this.#ports.conversationThreads;
    if (readConversationThreads !== undefined && !this.#publicDirectoryRead) {
      try {
        // Original typed thread metadata is the public-kind evidence. Do not
        // fetch message history or use a preview as a live scene bubble.
        let snapshot: number | undefined; let beforeEvent: number | undefined; let beforeThread: string | undefined;
        for (let index = 0; index < 64; index += 1) {
          const page = await readConversationThreads(this.workspaceId, { limit: 64,
            ...(snapshot === undefined ? {} : { snapshotWorkspaceEventSequence: snapshot }),
            ...(beforeEvent === undefined ? {} : { beforeWorkspaceEventSequence: beforeEvent }),
            ...(beforeThread === undefined ? {} : { beforeThreadId: beforeThread }) });
          this.#assertDisplay(displayGeneration, signal);
          this.#publicConversationIds = page.threads.filter((thread) => thread.kind === "public_room").map((thread) => thread.thread_id);
          if (this.#publicConversationIds.length > 0 || page.next_before_workspace_event_sequence === null || page.next_before_thread_id === null) break;
          if (beforeEvent === page.next_before_workspace_event_sequence && beforeThread === page.next_before_thread_id) throw invalidPayload();
          snapshot = page.snapshot_workspace_event_sequence; beforeEvent = page.next_before_workspace_event_sequence; beforeThread = page.next_before_thread_id;
          if (index === 63) throw invalidPayload();
        }
        this.#publicDirectoryRead = true;
      } catch { this.#assertDisplay(displayGeneration, signal); this.#publicConversationIds = []; }
    }
    const snapshot = { ...parsed, actors };
    this.#presenceSnapshot = snapshot;
    return snapshot;
  }

  async updatePresence(
    input: ServerWorldPresenceInput,
    signal: AbortSignal,
  ): Promise<void> {
    this.#assertActive(signal);
    if (this.#presenceClosed)
      throw new ServerWorldRuntimeError("pixel_room.disposed");
    const intent = (this.#presenceIntents.get(input.actorKind) ?? 0) + 1;
    this.#presenceIntents.set(input.actorKind, intent);
    const cleanup = this.#presenceCleanup.get(input.actorKind);
    if (cleanup) {
      await waitWithAbort(cleanup, signal);
      this.#assertActive(signal);
      if (this.#presenceClosed)
        throw new ServerWorldRuntimeError("pixel_room.disposed");
      if (this.#presenceIntents.get(input.actorKind) !== intent)
        throw new ServerWorldRuntimeError("pixel_room.presence_superseded");
    }
    this.#publishedKinds.add(input.actorKind);
    const mutationId = randomKey();
    const data = await this.#invoke(
      PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
      {
        mutation_id: mutationId,
        actor_kind: input.actorKind,
        ...(input.beichenPlacementIntent === undefined
          ? {}
          : { beichen_placement_intent: input.beichenPlacementIntent }),
        view_id: this.#viewId,
        presence: {
          map_id: input.mapId,
          position: input.position,
          pose: input.pose,
          ...(input.direction === undefined
            ? {}
            : { direction: input.direction }),
          ...(input.action === undefined ? {} : { action: input.action }),
          status_text: input.statusText,
          furniture_instance_id: input.furnitureInstanceId,
          use_point_id: input.usePointId,
          ttl_ms: 600_000,
        },
      },
      signal,
      mutationId,
    );
    if (requiredRecord(data.result).accepted !== true)
      throw new ServerWorldRuntimeError("pixel_room.presence_superseded");
  }

  async closePresence(signal: AbortSignal): Promise<void> {
    if (this.#closingPresence !== null) return this.#closingPresence;
    this.#presenceClosed = true;
    const kinds = [...this.#publishedKinds];
    const inFlight = [...this.#pendingPresence];
    this.#publishedKinds.clear();
    const pending: Promise<unknown>[] = kinds.map((actorKind) =>
      this.#releasePresence(actorKind, signal),
    );
    if (inFlight.length > 0) {
      pending.push(
        (async () => {
          await Promise.allSettled(inFlight);
          const cleanupSignal = new AbortController().signal;
          await Promise.allSettled(
            kinds.map((actorKind) =>
              this.#releasePresence(actorKind, cleanupSignal),
            ),
          );
        })(),
      );
    }
    this.#closingPresence = Promise.allSettled(pending).then(() => undefined);
    return this.#closingPresence;
  }

  async resumePresence(signal: AbortSignal): Promise<void> {
    this.#assertActive(signal);
    if (this.#closingPresence !== null)
      await waitWithAbort(this.#closingPresence, signal);
    this.#assertActive(signal);
    this.#closingPresence = null;
    this.#presenceClosed = false;
    this.#resumeMedia();
  }

  /** Retained map drafts and accepted saves outlive their display media. */
  suspendDisplayMedia(): void {
    if (this.#disposed || this.#mediaSuspended) return;
    this.#mediaSuspended = true;
    this.#displayGeneration += 1;
    this.#presenceSnapshot = null;
    this.#appearances.clear();
    this.#personalRenderer?.clear();
  }

  async refreshWorld(current: World, signal: AbortSignal): Promise<World> {
    const data = await this.#invoke(
      PIXEL_ROOM_WORLD_READ_ACTION,
      {
        channel: "published",
        byte_offset: 0,
        max_bytes: 1,
        expected_revision: null,
        expected_source_revision: null,
      },
      signal,
    );
    const range = parseRange(data.range);
    if (this.#source === null || !sameSource(this.#source, range.source))
      throw new ServerWorldRuntimeError("pixel_room.source_conflict");
    if (range.revision === current.revision) return current;
    return this.#readWorld("published", signal, range);
  }

  async loadSnapshot(signal: AbortSignal): Promise<
    Readonly<{
      world: World;
      member: WorldMember;
      displayName: string;
      source: PublishedRoomSource;
    }>
  > {
    const world = await this.#readWorld("published", signal);
    this.#bootstrap = world;
    if (this.#member === null || this.#source === null) throw invalidPayload();
    return {
      world,
      member: this.#member,
      displayName: this.#memberDisplayName,
      source: this.#source,
    };
  }

  retireConflictedMapIntent(signal: AbortSignal): void {
    this.#assertActive(signal);
    if (this.#mapWriter === null) throw new ServerWorldRuntimeError("pixel_room.published_projection_read_only");
    this.#mapWriter.retireConflictedIntent();
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#generation += 1;
    this.#bootstrap = null;
    this.#lastWorld = null;
    this.#source = null;
    this.#appearances.clear();
    this.#personalRenderer?.clear();
    this.#presenceSnapshot = null;
    this.#publishedKinds.clear();
  }

  async #readWorld(
    channel: Channel,
    signal: AbortSignal,
    firstRange?: ReadRange,
  ): Promise<World> {
    this.#assertActive(signal);
    const generation = this.#generation;
    const fragments: string[] = [];
    let offset = 0;
    let revision: number | null = null;
    let sourceRevision: number | null = null;
    let sourceChannel: Channel | null = null;
    let totalByteLength: number | null = null;
    let source: PublishedRoomSource | null = null;
    let memberId: string | null = null;
    for (let part = 0; part < 128; part += 1) {
      const range: ReadRange =
        part === 0 && firstRange !== undefined
          ? firstRange
          : parseRange(
              (
                await this.#invoke(
                  PIXEL_ROOM_WORLD_READ_ACTION,
                  {
                    channel,
                    byte_offset: offset,
                    max_bytes: SERVER_WORLD_FRAGMENT_BYTES,
                    expected_revision: revision,
                    expected_source_revision: sourceRevision,
                  },
                  signal,
                )
              ).range,
            );
      this.#assertGeneration(generation, signal);
      if (
        (revision !== null && revision !== range.revision) ||
        (sourceRevision !== null && sourceRevision !== range.sourceRevision) ||
        (sourceChannel !== null && sourceChannel !== range.sourceChannel) ||
        (totalByteLength !== null &&
          totalByteLength !== range.totalByteLength) ||
        (memberId !== null && memberId !== range.memberId) ||
        (source !== null && !sameSource(source, range.source))
      )
        throw new ServerWorldRuntimeError("pixel_room.revision_conflict");
      revision = range.revision;
      sourceRevision = range.sourceRevision;
      sourceChannel = range.sourceChannel;
      totalByteLength = range.totalByteLength;
      source = range.source;
      memberId = range.memberId;
      const bytes = new TextEncoder().encode(range.fragment).byteLength;
      if (
        bytes === 0 ||
        bytes > SERVER_WORLD_FRAGMENT_BYTES ||
        offset + bytes > range.totalByteLength ||
        (range.nextByteOffset !== null &&
          range.nextByteOffset !== offset + bytes)
      )
        throw invalidPayload();
      fragments.push(range.fragment);
      offset += bytes;
      if (range.nextByteOffset === null) {
        if (offset !== range.totalByteLength) throw invalidPayload();
        let decoded: unknown;
        try {
          decoded = JSON.parse(fragments.join("")) as unknown;
        } catch (cause) {
          throw new ServerWorldRuntimeError("pixel_room.world_invalid", {
            cause,
          });
        }
        const parsed = parseWorld(decoded);
        if (
          parsed.ownerId !== source.ownerPersonId ||
          parsed.revision !== sourceRevision ||
          (channel === "published" && range.sourceChannel !== "published")
        )
          throw invalidPayload();
        const world =
          parsed.revision === range.revision
            ? parsed
            : { ...parsed, revision: range.revision };
        if (this.#source !== null && !sameSource(this.#source, source))
          throw new ServerWorldRuntimeError("pixel_room.source_conflict");
        if (this.#member !== null && this.#member.memberId !== range.memberId)
          throw new ServerWorldRuntimeError("remote.request_context_changed");
        this.#member = { memberId: range.memberId, role: range.role,
          roomScope: { publishedWorkspaceId: this.workspaceId, memberId: range.memberId } };
        this.#memberDisplayName = range.displayName;
        this.#source = source;
        this.#lastWorld = world;
        return world;
      }
    }
    throw new ServerWorldRuntimeError("pixel_room.world_too_large");
  }

  async #invoke(
    action: string,
    args: Record<string, unknown>,
    signal: AbortSignal,
    mutationId?: string,
  ): Promise<Record<string, unknown>> {
    this.#assertActive(signal);
    const generation = this.#generation;
    const pending = this.#dispatch(action, args, mutationId);
    if (
      action === PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION &&
      args.presence != null
    ) {
      const actorKind =
        args.actor_kind as ServerWorldPresenceInput["actorKind"];
      const intent = this.#presenceIntents.get(actorKind);
      const claim =
        isRecord(args.presence) &&
        typeof args.presence.furniture_instance_id === "string" &&
        typeof args.presence.use_point_id === "string";
      const settled = pending.then(
        async (result) => {
          if (
            claim &&
            result.content_id === SERVER_PIXEL_ROOM_CONTENT_ID &&
            result.action === PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION &&
            isRecord(result.data) &&
            isRecord(result.data.result) &&
            result.data.result.accepted === true
          )
            await this.#compensateAbortedClaim(actorKind, intent, signal);
        },
        () => undefined,
      );
      this.#pendingPresence.add(settled);
      void settled.then(() => this.#pendingPresence.delete(settled));
    }
    const result = await waitWithAbort(pending, signal);
    this.#assertGeneration(generation, signal);
    if (
      result.content_id !== SERVER_PIXEL_ROOM_CONTENT_ID ||
      result.action !== action ||
      !isRecord(result.data)
    )
      throw invalidPayload();
    return result.data;
  }

  async #compensateAbortedClaim(
    actorKind: ServerWorldPresenceInput["actorKind"],
    intent: number | undefined,
    signal: AbortSignal,
  ): Promise<void> {
    if (
      !signal.aborted ||
      this.#presenceClosed ||
      intent === undefined ||
      this.#presenceIntents.get(actorKind) !== intent
    )
      return;
    let finish: () => void = () => undefined;
    const cleanup = new Promise<void>((resolve) => {
      finish = resolve;
    });
    // The next intent must dispatch after this temporary release has settled.
    this.#presenceCleanup.set(actorKind, cleanup);
    try {
      await this.#releasePresence(actorKind, new AbortController().signal);
    } catch {
      // Offline cleanup keeps the existing server TTL as its bounded fallback.
    } finally {
      if (this.#presenceCleanup.get(actorKind) === cleanup)
        this.#presenceCleanup.delete(actorKind);
      finish();
    }
  }

  async #releasePresence(
    actorKind: ServerWorldPresenceInput["actorKind"],
    signal: AbortSignal,
  ): Promise<unknown> {
    const mutationId = randomKey();
    // A queued native mutation can commit after its view has aborted or disposed.
    return waitWithAbort(
      this.#dispatch(
        PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
        {
          mutation_id: mutationId,
          actor_kind: actorKind,
          view_id: this.#viewId,
          presence: null,
        },
        mutationId,
      ),
      signal,
    );
  }

  #dispatch(
    action: string,
    args: Record<string, unknown>,
    mutationId?: string,
  ): ReturnType<ServerPixelRoomRuntimePorts["capability"]["invoke"]> {
    return this.#ports.capability.invoke({
      workspace_id: this.workspaceId,
      content_id: SERVER_PIXEL_ROOM_CONTENT_ID,
      action,
      effect: mutationId === undefined ? "read_only" : "mutation",
      ...(mutationId === undefined ? {} : { idempotency_key: mutationId }),
      arguments: args,
    });
  }

  #assertActive(signal?: AbortSignal): void {
    if (this.#disposed)
      throw new ServerWorldRuntimeError("pixel_room.disposed");
    if (signal?.aborted)
      throw new ServerWorldRuntimeError("pixel_room.aborted");
  }
  #assertGeneration(generation: number, signal?: AbortSignal): void {
    this.#assertActive(signal);
    if (generation !== this.#generation)
      throw new ServerWorldRuntimeError("pixel_room.stale_response");
  }
  #assertDisplay(generation: number, signal?: AbortSignal): void {
    this.#assertActive(signal);
    if (this.#mediaSuspended || generation !== this.#displayGeneration)
      throw new ServerWorldRuntimeError("pixel_room.stale_response");
  }
}

export function splitWorldBytes(
  bytes: Uint8Array,
  maximumBytes = WORLD_SAFE_FRAGMENT_BYTES,
): ReadonlyArray<string> {
  if (maximumBytes < 4 || maximumBytes > SERVER_WORLD_FRAGMENT_BYTES)
    throw invalidPayload();
  const fragments: string[] = [];
  const decoder = new TextDecoder("utf-8", { fatal: true });
  for (let offset = 0; offset < bytes.length; ) {
    let end = Math.min(offset + maximumBytes, bytes.length);
    while (end < bytes.length && (bytes[end]! & 0xc0) === 0x80) end -= 1;
    if (end === offset) throw invalidPayload();
    fragments.push(decoder.decode(bytes.subarray(offset, end)));
    offset = end;
  }
  if (fragments.length > 128)
    throw new ServerWorldRuntimeError("pixel_room.world_too_large");
  return fragments;
}
function parseRange(value: unknown): ReadRange {
  const range = requiredRecord(value);
  if (
    !safeInteger(range.revision) ||
    !safeInteger(range.source_revision) ||
    !(
      range.source_channel === "draft" || range.source_channel === "published"
    ) ||
    typeof range.fragment !== "string" ||
    !safeInteger(range.total_byte_length) ||
    range.total_byte_length > SERVER_WORLD_MAX_BYTES ||
    !(range.next_byte_offset === null || safeInteger(range.next_byte_offset)) ||
    typeof range.current_member_id !== "string" ||
    !/^[a-f0-9]{32}$/.test(range.current_member_id) ||
    typeof range.current_member_display_name !== "string"
  )
    throw invalidPayload();
  const role: WorldMember["role"] =
    range.role_kind === "core_administrator" ||
    range.role_kind === "administrator"
      ? "admin"
      : "member";
  if (
    !["core_administrator", "administrator", "member", "custom"].includes(
      range.role_kind as string,
    )
  )
    throw invalidPayload();
  return {
    revision: range.revision,
    sourceRevision: range.source_revision,
    sourceChannel: range.source_channel,
    fragment: range.fragment,
    nextByteOffset: range.next_byte_offset,
    totalByteLength: range.total_byte_length,
    memberId: range.current_member_id,
    displayName: range.current_member_display_name,
    role,
    source: parsePublishedSource(range.published_source),
  };
}
function parsePresenceSnapshot(
  value: unknown,
  member: WorldMember | null,
  source: PublishedRoomSource,
): ServerWorldPresenceSnapshot {
  const snapshot = requiredRecord(value);
  if (
    !Array.isArray(snapshot.actors) ||
    snapshot.actors.length > 64 ||
    !safeInteger(snapshot.world_revision) ||
    !hexId(snapshot.current_member_id) ||
    (member !== null && member.memberId !== snapshot.current_member_id)
  )
    throw invalidPayload();
  if (
    snapshot.server_now_unix_ms != null &&
    (!safeInteger(snapshot.server_now_unix_ms) ||
      snapshot.server_now_unix_ms === 0)
  )
    throw invalidPayload();
  if (
    snapshot.server_utc_offset_minutes != null &&
    (typeof snapshot.server_utc_offset_minutes !== "number" ||
      !Number.isSafeInteger(snapshot.server_utc_offset_minutes) ||
      Math.abs(snapshot.server_utc_offset_minutes) > 840)
  )
    throw invalidPayload();
  const ids = new Set<string>();
  const actors = snapshot.actors.map(
    (value: unknown): ServerWorldActorPresence => {
      const actor = requiredRecord(value);
      const position = requiredRecord(actor.position);
      if (
        typeof actor.actor_id !== "string" ||
        ids.has(actor.actor_id) ||
        !(actor.member_id === null || hexId(actor.member_id)) ||
        !boundedText(actor.display_name, 128, false) ||
        !boundedText(actor.owner_label, 128, false) ||
        !identifierText(actor.map_id) ||
        !safeInteger(position.column) ||
        !safeInteger(position.row) ||
        position.column >= 64 ||
        position.row >= 64 ||
        !["standing", "walking", "sitting", "lying"].includes(
          actor.pose as string,
        ) ||
        !boundedText(actor.status_text, 80, true) ||
        !(
          actor.furniture_instance_id === null ||
          identifierText(actor.furniture_instance_id)
        ) ||
        !(actor.use_point_id === null || identifierText(actor.use_point_id)) ||
        (actor.furniture_instance_id === null) !==
          (actor.use_point_id === null) ||
        !safeInteger(actor.updated_at_unix_ms) ||
        !(
          actor.expires_at_unix_ms === null ||
          safeInteger(actor.expires_at_unix_ms)
        )
      )
        throw invalidPayload();
      if (
        actor.member_id === null
          ? actor.actor_id !== "beichen" || actor.expires_at_unix_ms !== null
          : actor.member_id === source.ownerMemberId
            ? actor.actor_id !== "owner"
            : ![
                `member:${actor.member_id}`,
                `beichen:${actor.member_id}`,
              ].includes(actor.actor_id)
      )
        throw invalidPayload();
      if (
        actor.direction !== undefined &&
        actor.direction !== null &&
        !["down", "left", "up", "right"].includes(actor.direction as string)
      )
        throw invalidPayload();
      if (
        actor.action !== undefined &&
        actor.action !== null &&
        !CHARACTER_ACTION_IDS.includes(actor.action as CharacterActionId)
      )
        throw invalidPayload();
      if (
        actor.appearance_version != null &&
        (typeof actor.appearance_version !== "string" ||
          !/^[a-f0-9]{64}$/.test(actor.appearance_version) ||
          (actor.actor_id !== "beichen" &&
            !actor.actor_id.startsWith("beichen:")))
      )
        throw invalidPayload();
      ids.add(actor.actor_id);
      return {
        id: actor.actor_id,
        memberId: actor.member_id as string | null,
        displayName: actor.display_name,
        ownerLabel: actor.owner_label,
        mapId: actor.map_id,
        position: { column: position.column, row: position.row },
        pose: actor.pose as Pose,
        ...(actor.direction == null
          ? {}
          : { direction: actor.direction as Direction }),
        ...(actor.action == null
          ? {}
          : { action: actor.action as CharacterActionId }),
        statusText: actor.status_text,
        furnitureInstanceId: actor.furniture_instance_id as string | null,
        usePointId: actor.use_point_id as string | null,
        updatedAtUnixMs: actor.updated_at_unix_ms,
        expiresAtUnixMs: actor.expires_at_unix_ms as number | null,
        ...(actor.appearance_version == null
          ? {}
          : { appearanceVersion: actor.appearance_version as string }),
      };
    },
  );
  const activityValue = snapshot.server_beichen_activity;
  const text = snapshot.server_beichen_status_text;
  const updated = snapshot.server_beichen_updated_at_unix_ms;
  let activity: PixelRoomActivityProjection | null = null;
  if (!(activityValue === null && text === null && updated === null)) {
    if (
      !["idle", "moving", "status", "furniture"].includes(
        activityValue as string,
      ) ||
      !boundedText(text, 80, true) ||
      !safeInteger(updated)
    )
      throw invalidPayload();
    activity = {
      updatedAtUnixMs: updated,
      user: null,
      beichen: {
        state: activityValue === "idle" ? "idle" : "active",
        statusText: text || null,
      },
    };
  }
  return {
    actors,
    activity,
    worldRevision: snapshot.world_revision,
    ...(snapshot.server_now_unix_ms == null
      ? {}
      : { serverNowUnixMs: snapshot.server_now_unix_ms as number }),
    ...(snapshot.server_utc_offset_minutes == null
      ? {}
      : {
          serverUtcOffsetMinutes: snapshot.server_utc_offset_minutes as number,
        }),
  };
}
function hexId(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{32}$/.test(value);
}
function identifierText(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/.test(value);
}
function boundedText(
  value: unknown,
  max: number,
  empty: boolean,
): value is string {
  return (
    typeof value === "string" &&
    (empty || value.trim().length > 0) &&
    Array.from(value).length <= max &&
    !UNSAFE_LABEL_CONTROLS.test(value)
  );
}
function parsePublishedSource(value: unknown): PublishedRoomSource {
  const source = requiredRecord(value);
  if (
    typeof source.owner_person_id !== "string" ||
    !/^[a-f0-9]{64}$/.test(source.owner_person_id) ||
    !hexId(source.personal_workspace_id) ||
    !hexId(source.owner_member_id) ||
    !(source.framework_actor_id === null || hexId(source.framework_actor_id))
  )
    throw invalidPayload();
  return {
    ownerPersonId: source.owner_person_id,
    personalWorkspaceId: source.personal_workspace_id,
    ownerMemberId: source.owner_member_id,
    frameworkActorId: source.framework_actor_id,
  };
}
function sameSource(
  left: PublishedRoomSource,
  right: PublishedRoomSource,
): boolean {
  return (
    left.ownerPersonId === right.ownerPersonId &&
    left.personalWorkspaceId === right.personalWorkspaceId &&
    left.ownerMemberId === right.ownerMemberId &&
    left.frameworkActorId === right.frameworkActorId
  );
}
function safeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function requiredRecord(value: unknown): Record<string, unknown> {
  if (!isRecord(value)) throw invalidPayload();
  return value;
}
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function invalidPayload(): ServerWorldRuntimeError {
  return new ServerWorldRuntimeError("pixel_room.invalid_payload");
}
function randomKey(): string {
  return new RemoteMutationKeyLease().keyFor("world-transfer");
}
function waitWithAbort<T>(
  pending: Promise<T>,
  signal: AbortSignal,
): Promise<T> {
  if (signal.aborted)
    return Promise.reject(new ServerWorldRuntimeError("pixel_room.aborted"));
  return new Promise((resolve, reject) => {
    const abort = (): void =>
      reject(new ServerWorldRuntimeError("pixel_room.aborted"));
    signal.addEventListener("abort", abort, { once: true });
    pending
      .then(resolve, reject)
      .finally(() => signal.removeEventListener("abort", abort));
  });
}
