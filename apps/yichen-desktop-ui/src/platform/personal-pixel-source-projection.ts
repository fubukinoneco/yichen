import type { PdiHostSourceRefV1, PdiSoftwareSourceRefV1, PdiSourceConnectionObservationV1 } from "../../../../.tmp/yichen-contracts/index.js";
import type { WorldRoomActorPresence, WorldRoomPresenceUpdate } from "../modules/pixel-room/world-ports.js";
import { parsePixelBeichenPosition } from "./pixel-beichen-position.js";
import { PersonalPixelAiAppearance, personalPixelSourceKey, softwareSource, digest } from "./personal-pixel-ai-appearance.js";
import { observation, rosterConnectionState, sourceRef } from "./workspace-roster-runtime.js";

export type PersonalPixelSourceRow = Readonly<{
  id: string; actorId: string; source: PdiSoftwareSourceRefV1; name: string; workspaceName: string | null;
  connection: PdiSourceConnectionObservationV1 | null; visible: boolean; presence: WorldRoomPresenceUpdate;
  revision: number; updated: number; appearanceVersion: string | null;
}>;
export type PersonalPixelProjection = Readonly<{
  host: PdiHostSourceRefV1; worldRevision: number; sourceNow: number; rows: readonly PersonalPixelSourceRow[];
}>;
export function parsePersonalPixelProjection(value: unknown, ownerId: string, workspaceId: string): PersonalPixelProjection {
  const page = record(value); const host = sourceRef(page.host_source_ref);
  if (page.version !== 1 || host.person_id !== ownerId || host.source_workspace_id !== workspaceId || !integer(page.world_revision)
    || !integer(page.source_now_unix_ms) || page.source_now_unix_ms === 0 || !Array.isArray(page.actors) || page.actors.length > 32 * 4 + 1) throw invalid();
  const ids = new Set<string>(); const sources = new Set<string>();
  const rows = page.actors.map((value): PersonalPixelSourceRow => {
    const row = record(value); const source = softwareSource(row.source_ref);
    if (source.person_id !== host.person_id || source.device_id === host.device_id && source.source_workspace_id === host.source_workspace_id
      || typeof row.id !== "string" || !/^beichen:pdi-[a-f0-9]{64}$/.test(row.id) || ids.has(row.id)
      || typeof row.actor_id !== "string" || !/^[a-f0-9]{32}$/.test(row.actor_id) || !label(row.display_name)
      || !(row.workspace_display_name === null || label(row.workspace_display_name)) || typeof row.visible !== "boolean"
      || !integer(row.position_revision) || !integer(row.updated_at_unix_ms) || !(row.appearance_version === null
        || typeof row.appearance_version === "string" && /^[a-f0-9]{64}$/.test(row.appearance_version))) throw invalid();
    const key = personalPixelSourceKey(host, source); if (sources.has(key)) throw invalid(); sources.add(key); ids.add(row.id);
    const connection = observation(row.connection);
    if (connection !== null && connection.source_now_unix_ms !== page.source_now_unix_ms) throw invalid();
    if (row.visible && connection?.connection_state !== "connected") throw invalid();
    const position = parsePixelBeichenPosition({ source_owner_id: ownerId, workspace_id: workspaceId, presence: row.presence,
      updated_at_unix_ms: row.updated_at_unix_ms }, ownerId, workspaceId);
    if (position.presence.statusText !== "" || (row.position_revision === 0) !== (row.updated_at_unix_ms === 0)) throw invalid();
    return { id: row.id, actorId: row.actor_id, source, name: row.display_name, workspaceName: row.workspace_display_name,
      connection, visible: row.visible, presence: position.presence, revision: row.position_revision, updated: row.updated_at_unix_ms, appearanceVersion: row.appearance_version };
  });
  return { host, worldRevision: page.world_revision, sourceNow: page.source_now_unix_ms, rows };
}
/** The existing view cadence drives reads; this has no timer or connection authority. */
export class PersonalPixelProjectionRenderer {
  readonly #deadlines = new Map<string, { contact: number; deadline: number }>();
  constructor(readonly appearances: PersonalPixelAiAppearance) {}
  clear(): void { this.#deadlines.clear(); this.appearances.clear(); }
  async project(snapshot: PersonalPixelProjection, requestStarted: number, signal: AbortSignal): Promise<readonly WorldRoomActorPresence[]> {
    const versions = new Map<string, string>(); const actors: WorldRoomActorPresence[] = []; const current = new Set<string>();
    for (const row of snapshot.rows) {
      const key = personalPixelSourceKey(snapshot.host, row.source); current.add(key);
      if (row.appearanceVersion !== null) versions.set(key, row.appearanceVersion);
      const expected = `beichen:pdi-${await digest(new TextEncoder().encode(JSON.stringify([
        "personal-pixel-source.v1", sourceRef(snapshot.host), softwareSource(row.source), row.actorId,
      ])))}`;
      if (row.id !== expected) throw invalid();
      const state = rosterConnectionState(row.connection, key, this.#deadlines, requestStarted, Date.now());
      if (!row.visible || state !== "connected" || row.appearanceVersion === null) continue;
      try {
        const characterDefinition = await this.appearances.character(snapshot.host, row.source, row.appearanceVersion, signal);
        signal.throwIfAborted();
        actors.push({ id: row.id, memberId: null, displayName: row.name, ownerLabel: row.workspaceName ?? row.name,
          ...row.presence, updatedAtUnixMs: row.updated, expiresAtUnixMs: this.#deadlines.get(key)?.deadline ?? null,
          appearanceVersion: row.appearanceVersion, characterDefinition });
      } catch (cause) { signal.throwIfAborted(); if (cause instanceof Error && cause.name === "AbortError") throw cause; }
    }
    for (const key of this.#deadlines.keys()) if (!current.has(key)) this.#deadlines.delete(key);
    this.appearances.retain(versions); return actors;
  }
}
function integer(value: unknown): value is number { return Number.isSafeInteger(value) && Number(value) >= 0; }
function record(value: unknown): Record<string, unknown> { if (value === null || typeof value !== "object" || Array.isArray(value)) throw invalid(); return value as Record<string, unknown>; }
function label(value: unknown): value is string { return typeof value === "string" && value.trim().length > 0 && Array.from(value).length <= 128 && !/\p{Cc}/u.test(value); }
function invalid(): Error { return new Error("pixel_room.source_projection_invalid"); }
