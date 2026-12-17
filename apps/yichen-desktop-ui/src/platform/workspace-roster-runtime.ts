import { DesktopRuntimeError } from "../core/desktop-runtime-error.js";
import { createCompletionDrivenPoller } from "./completion-driven-poller.js";
import type {
  PdiPersonalRosterV1,
  PdiSourceConnectionObservationV1,
  ServerConversationRosterPage,
} from "../../../../.tmp/yichen-contracts/index.js";

export type WorkspaceRosterSource = Readonly<{
  kind: "personal" | "server";
  workspaceId: string;
  localHost: boolean;
}>;
export type WorkspaceRosterRow = Readonly<{
  key: string;
  label: string;
  personalActor?: Readonly<{
    actor_id: string;
    source_device_id: string;
    source_workspace_id: string;
    accepting: boolean;
  }>;
  assistants: readonly Readonly<{ name: string; accepting: boolean }>[];
  state:
    | "connected"
    | "disconnected"
    | "unknown"
    | "revoked"
    | "suspended"
    | "removed";
  self: boolean;
  software: boolean;
}>;
export type WorkspaceRosterSnapshot = Readonly<{
  loading: boolean;
  rows: readonly WorkspaceRosterRow[];
  error: string | null;
  coverage: "known_history" | "current_projection";
}>;
export interface WorkspaceRosterRuntime {
  snapshot(source: WorkspaceRosterSource): WorkspaceRosterSnapshot;
  subscribe(source: WorkspaceRosterSource, listener: () => void): () => void;
  refresh(source: WorkspaceRosterSource): Promise<void>;
}
type Readers = Readonly<{
  personal(workspaceId: string): Promise<PdiPersonalRosterV1>;
  subscribeLocalPersonalHosting?(workspaceId: string, listener: () => void): () => void;
  server(
    workspaceId: string,
    localHost: boolean,
    after: string | null,
  ): Promise<ServerConversationRosterPage>;
}>;
type ContactDeadline = Readonly<{ contact: number; deadline: number }>;

const invalid = (): never => {
  throw new Error("Invalid workspace roster");
};
const object = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : invalid();
const text = (value: unknown, max = 512): string =>
  typeof value === "string" && value.length > 0 && value.length <= max
    ? value
    : invalid();
const flag = (value: unknown): boolean =>
  typeof value === "boolean" ? value : invalid();
const displayName = (value: unknown): string =>
  typeof value === "string" &&
  value.trim().length > 0 &&
  Array.from(value).length <= 128 &&
  !/\p{Cc}/u.test(value)
    ? value
    : invalid();
const stamp = (value: unknown): number =>
  Number.isSafeInteger(value) && Number(value) > 0 ? Number(value) : invalid();
const hex = (value: unknown, length: number): string =>
  typeof value === "string" &&
  value.length === length &&
  /^[0-9a-f]+$/u.test(value)
    ? value
    : invalid();
export function sourceRef(value: unknown) {
  const source = object(value);
  return {
    person_id: hex(source.person_id, 64),
    device_id: hex(source.device_id, 32),
    source_workspace_id: text(source.source_workspace_id),
  };
}
export function observation(value: unknown): PdiSourceConnectionObservationV1 | null {
  if (value === null) return null;
  const row = object(value);
  const last = stamp(row.last_authenticated_contact_at_unix_ms);
  const until = stamp(row.connected_until_unix_ms);
  const now = stamp(row.source_now_unix_ms);
  const state = row.connection_state;
  if (state !== "connected" && state !== "disconnected") return invalid();
  if (
    until - last !== 1_200_000 ||
    now < last ||
    (state === "connected") !== (now <= until)
  )
    invalid();
  return {
    last_authenticated_contact_at_unix_ms: last,
    connected_until_unix_ms: until,
    source_now_unix_ms: now,
    connection_state: state,
  };
}
export function parsePersonalRoster(
  value: unknown,
  workspaceId: string,
): PdiPersonalRosterV1 {
  const page = object(value);
  const host = sourceRef(page.host_source_ref);
  if (
    page.version !== 1 ||
    host.source_workspace_id !== workspaceId ||
    (page.audience !== "owner_history" &&
      page.audience !== "current_projection") ||
    page.history_coverage !== "unknown" ||
    !Array.isArray(page.entries) ||
    page.entries.length > 129
  )
    invalid();
  const seen = new Set<string>();
  const entries = (page.entries as unknown[]).map((value) => {
    const row = object(value);
    const source = sourceRef(row.source_ref);
    const key = JSON.stringify(source);
    if (
      seen.has(key) ||
      source.person_id !== host.person_id ||
      !["authorized", "revoked", "unknown"].includes(
        String(row.authorization),
      ) ||
      (page.audience === "current_projection" &&
        row.authorization !== "authorized")
    )
      invalid();
    seen.add(key);
    const isHost =
      source.person_id === host.person_id &&
      source.device_id === host.device_id &&
      source.source_workspace_id === host.source_workspace_id;
    if (flag(row.is_current_host) !== isHost) invalid();
    const connection = observation(row.connection);
    if (row.authorization !== "authorized" && connection !== null) invalid();
    const ai = row.beichen === null ? null : object(row.beichen);
    return {
      source_ref: source,
      device_name:
        row.device_name === null ? null : displayName(row.device_name),
      workspace_display_name:
        row.workspace_display_name === null
          ? null
          : displayName(row.workspace_display_name),
      is_current_host: isHost,
      authorization: row.authorization as "authorized" | "revoked" | "unknown",
      connection,
      beichen:
        ai === null
          ? null
          : {
              actor_id: hex(ai.actor_id, 32),
              display_name: displayName(ai.display_name),
              profile_revision: text(ai.profile_revision, 256),
              accepting: flag(ai.accepting),
            },
    };
  });
  return {
    version: 1,
    host_source_ref: host,
    audience: page.audience as PdiPersonalRosterV1["audience"],
    history_coverage: "unknown",
    source_now_unix_ms: stamp(page.source_now_unix_ms),
    entries,
  };
}

export function parseServerRoster(
  value: unknown,
  workspaceId: string,
): ServerConversationRosterPage {
  const page = object(value);
  if (
    page.version !== 1 ||
    page.workspace_id !== workspaceId ||
    (page.audience !== "owner_history" &&
      page.audience !== "current_projection") ||
    !Array.isArray(page.entries) ||
    page.entries.length > 100
  )
    invalid();
  let previous = "";
  const entries = (page.entries as unknown[]).map((value) => {
    const row = object(value);
    const id = hex(row.actor_id, 32);
    if (id <= previous) invalid();
    previous = id;
    const source = object(row.source);
    let typed: ServerConversationRosterPage["entries"][number]["source"];
    switch (source.kind) {
      case "member":
        if (
          hex(source.member_id, 32) !== id ||
          !["active", "suspended", "removed"].includes(String(source.status)) ||
          (page.audience === "current_projection" && source.status !== "active")
        )
          invalid();
        typed = {
          kind: "member",
          member_id: id,
          status: source.status as "active" | "suspended" | "removed",
        };
        break;
      case "guest_ai":
        typed = {
          kind: "guest_ai",
          owner_member_id: hex(source.owner_member_id, 32),
          source_workspace_id: hex(source.source_workspace_id, 32),
          enabled: flag(source.enabled),
        };
        break;
      case "native_software": {
        const ref = object(source.source_ref);
        if (ref.software_id !== "beichen") invalid();
        typed = {
          kind: "native_software",
          source_ref: { ...sourceRef(ref), software_id: "beichen" },
          accepting: flag(source.accepting),
          profile_revision: text(source.profile_revision, 256),
        };
        break;
      }
      case "host_framework":
        typed = {
          kind: "host_framework",
          enabled: flag(source.enabled),
          profile_revision: text(source.profile_revision, 256),
        };
        break;
      default:
        return invalid();
    }
    const self = flag(row.is_self);
    if (
      typed.kind !== "member" &&
      (self ||
        (page.audience === "current_projection" &&
          !(typed.kind === "native_software"
            ? typed.accepting
            : typed.enabled)))
    )
      invalid();
    return {
      actor_id: id,
      display_name: displayName(row.display_name),
      is_self: self,
      connection: observation(row.connection),
      source: typed,
    };
  });
  const next =
    page.next_after_actor_id === null
      ? null
      : hex(page.next_after_actor_id, 32);
  if (next !== null && next !== entries.at(-1)?.actor_id) invalid();
  return {
    version: 1,
    server_id: hex(page.server_id, 32),
    workspace_id: workspaceId,
    audience: page.audience as ServerConversationRosterPage["audience"],
    source_now_unix_ms: stamp(page.source_now_unix_ms),
    entries,
    next_after_actor_id: next,
  };
}

/** A display deadline only. Re-reading the same source observation cannot renew it. */
export function rosterConnectionState(
  observation: PdiSourceConnectionObservationV1 | null,
  key: string,
  deadlines: Map<string, ContactDeadline>,
  requestStarted: number,
  now: number,
): WorkspaceRosterRow["state"] {
  if (observation === null) return "unknown";
  const previous = deadlines.get(key);
  const remaining = Math.max(
    0,
    observation.connected_until_unix_ms - observation.source_now_unix_ms,
  );
  const contact = observation.last_authenticated_contact_at_unix_ms;
  const next = requestStarted + remaining;
  const deadline =
    previous === undefined || contact > previous.contact
      ? next
      : Math.min(previous.deadline, next);
  deadlines.set(key, {
    contact: Math.max(contact, previous?.contact ?? 0),
    deadline,
  });
  return observation.connection_state === "connected" && now <= deadline
    ? "connected"
    : "disconnected";
}

export function personalRosterRows(
  page: PdiPersonalRosterV1,
  connection: (
    key: string,
    observation: PdiSourceConnectionObservationV1 | null,
  ) => WorkspaceRosterRow["state"],
): WorkspaceRosterRow[] {
  return page.entries.map((entry) => {
    const key = JSON.stringify([page.host_source_ref, entry.source_ref]);
    return {
      key,
      label:
        entry.device_name ?? entry.workspace_display_name ?? "设备名称未知",
      ...(entry.authorization === "authorized" && entry.beichen !== null
        ? { personalActor: {
            actor_id: entry.beichen.actor_id,
            source_device_id: entry.source_ref.device_id,
            source_workspace_id: entry.source_ref.source_workspace_id,
            accepting: entry.beichen.accepting,
          } }
        : {}),
      assistants:
        entry.beichen === null
          ? []
          : [
              {
                name: entry.beichen.display_name,
                accepting: entry.beichen.accepting,
              },
            ],
      state:
        entry.authorization === "revoked"
          ? "revoked"
          : entry.authorization === "unknown"
            ? "unknown"
            : connection(key, entry.connection),
      self: entry.is_current_host,
      software: false,
    };
  });
}

export function serverRosterRows(
  pages: readonly ServerConversationRosterPage[],
  connection: (
    key: string,
    observation: PdiSourceConnectionObservationV1 | null,
  ) => WorkspaceRosterRow["state"],
): WorkspaceRosterRow[] {
  const entries = pages.flatMap((page) => page.entries);
  const members = new Set(
    entries
      .filter((entry) => entry.source.kind === "member")
      .map((entry) => entry.actor_id),
  );
  const assistantsByMember = new Map<
    string,
    { name: string; accepting: boolean }[]
  >();
  for (const entry of entries) {
    if (entry.source.kind !== "guest_ai") continue;
    const list = assistantsByMember.get(entry.source.owner_member_id) ?? [];
    list.push({ name: entry.display_name, accepting: entry.source.enabled });
    assistantsByMember.set(entry.source.owner_member_id, list);
  }
  return entries.flatMap((entry) => {
    if (
      entry.source.kind === "guest_ai" &&
      members.has(entry.source.owner_member_id)
    )
      return [];
    const key = JSON.stringify([
      pages[0]?.server_id,
      pages[0]?.workspace_id,
      entry.actor_id,
    ]);
    const source = entry.source;
    const assistants =
      source.kind === "member"
        ? (assistantsByMember.get(source.member_id) ?? [])
        : [
            {
              name: entry.display_name,
              accepting:
                source.kind === "native_software"
                  ? source.accepting
                  : source.enabled,
            },
          ];
    return [
      {
        key,
        label: entry.display_name,
        assistants,
        state:
          source.kind === "member" && source.status !== "active"
            ? source.status
            : connection(key, entry.connection),
        self: entry.is_self,
        software: source.kind !== "member",
      },
    ];
  });
}

/** One reader and snapshot per authenticated bundle/source, shared by all three views. */
export function createWorkspaceRosterRuntime(
  readers: Readers,
  clock = () => performance.now(),
): WorkspaceRosterRuntime {
  const scopes = new Map<string, ReturnType<typeof createScope>>();
  const createScope = (source: WorkspaceRosterSource) => {
    const localPersonal = source.kind === "personal" && source.localHost;
    const listeners = new Set<() => void>();
    const deadlines = new Map<string, ContactDeadline>();
    let generation = 0;
    let hostingRevision = 0;
    let hostingRequired = false;
    let notifyPolling: (() => void) | undefined;
    let flight: Promise<void> | null = null;
    let expiryTimer: ReturnType<typeof setTimeout> | undefined;
    let snapshot: WorkspaceRosterSnapshot = {
      loading: true,
      rows: [],
      error: null,
      coverage: source.localHost ? "known_history" : "current_projection",
    };
    const emit = () => {
      for (const listener of listeners) listener();
    };
    const setHostingRequired = (required: boolean) => {
      if (hostingRequired === required) return;
      hostingRequired = required;
      notifyPolling?.();
    };
    const expire = () => {
      clearTimeout(expiryTimer);
      expiryTimer = undefined;
      const now = clock();
      let changed = false;
      let next = Number.POSITIVE_INFINITY;
      const rows = snapshot.rows.map((row) => {
        const deadline = deadlines.get(row.key)?.deadline;
        if (row.state !== "connected" || deadline === undefined) return row;
        if (now > deadline) {
          changed = true;
          return { ...row, state: "disconnected" as const };
        }
        next = Math.min(next, deadline);
        return row;
      });
      if (changed) {
        snapshot = { ...snapshot, rows };
        emit();
      }
      // Display expiry never sends a keepalive or another roster read.
      if (listeners.size > 0 && Number.isFinite(next))
        expiryTimer = setTimeout(expire, Math.max(1, next - now + 1));
    };
    const refresh = (): Promise<void> => {
      if (flight !== null) return flight;
      const ticket = generation;
      const hostingAtRead = hostingRevision;
      const started = clock();
      const work = async () => {
        try {
          const connection = (
            key: string,
            observation: PdiSourceConnectionObservationV1 | null,
          ) =>
            rosterConnectionState(
              observation,
              key,
              deadlines,
              started,
              clock(),
            );
          let rows: WorkspaceRosterRow[];
          let coverage: WorkspaceRosterSnapshot["coverage"];
          if (source.kind === "personal") {
            const page = await readers.personal(source.workspaceId);
            if (
              page.host_source_ref.source_workspace_id !== source.workspaceId ||
              (!source.localHost && page.audience !== "current_projection")
            )
              throw new Error("roster source changed");
            if (ticket !== generation) return;
            rows = personalRosterRows(page, connection);
            coverage =
              page.audience === "owner_history"
                ? "known_history"
                : "current_projection";
          } else {
            const pages: ServerConversationRosterPage[] = [];
            const ids = new Set<string>();
            let after: string | null = null;
            do {
              const page = await readers.server(
                source.workspaceId,
                source.localHost,
                after,
              );
              if (ticket !== generation) return;
              if (
                page.workspace_id !== source.workspaceId ||
                (!source.localHost && page.audience !== "current_projection") ||
                (pages[0] !== undefined &&
                  (page.server_id !== pages[0].server_id ||
                    page.audience !== pages[0].audience)) ||
                pages.length >= 32
              )
                throw new Error("roster source or coverage changed");
              for (const row of page.entries) {
                if (
                  ids.has(row.actor_id) ||
                  (after !== null && row.actor_id <= after)
                )
                  throw new Error("invalid roster cursor");
                ids.add(row.actor_id);
              }
              pages.push(page);
              after = page.next_after_actor_id;
              if (after !== null && after !== page.entries.at(-1)?.actor_id)
                throw new Error("invalid roster cursor");
            } while (after !== null);
            rows = serverRosterRows(pages, connection);
            coverage =
              pages[0]?.audience === "owner_history"
                ? "known_history"
                : "current_projection";
          }
          if (ticket !== generation) return;
          const liveKeys = new Set(rows.map((row) => row.key));
          for (const key of deadlines.keys())
            if (!liveKeys.has(key)) deadlines.delete(key);
          snapshot = { rows, coverage, loading: false, error: null };
          setHostingRequired(false);
        } catch (cause) {
          if (ticket !== generation) return;
          // An inactive listener alone does not preclude reading owner history.
          setHostingRequired(
            localPersonal && hostingAtRead === hostingRevision &&
            cause instanceof DesktopRuntimeError && cause.code === "personal.hosting_required",
          );
          snapshot = {
            ...snapshot,
            rows: [],
            loading: false,
            error: "成员名单暂不可用",
          };
        }
        emit();
        expire();
      };
      const pending = work().finally(() => {
        if (flight === pending) flight = null;
      });
      flight = pending;
      return pending;
    };
    const poller = createCompletionDrivenPoller(refresh, 8_000, undefined, localPersonal ? {
      enabled: () => !hostingRequired,
      subscribe(listener) {
        notifyPolling = listener;
        const releaseHosting = readers.subscribeLocalPersonalHosting?.(source.workspaceId, () => {
          hostingRevision += 1;
          setHostingRequired(false);
        });
        return () => {
          notifyPolling = undefined;
          releaseHosting?.();
        };
      },
    } : undefined);
    return {
      snapshot: () => snapshot,
      refresh,
      subscribe(listener: () => void) {
        listeners.add(listener);
        if (listeners.size === 1) {
          expire();
          hostingRequired = false;
          poller.start();
        }
        return () => {
          listeners.delete(listener);
          if (listeners.size === 0) {
            poller.stop();
            clearTimeout(expiryTimer);
            expiryTimer = undefined;
            generation += 1;
          }
        };
      },
    };
  };
  const scope = (source: WorkspaceRosterSource) => {
    const key = JSON.stringify([
      source.kind,
      source.workspaceId,
      source.localHost,
    ]);
    let result = scopes.get(key);
    if (result === undefined) {
      result = createScope(source);
      scopes.set(key, result);
    }
    return result;
  };
  return {
    snapshot: (source) => scope(source).snapshot(),
    refresh: (source) => scope(source).refresh(),
    subscribe: (source, listener) => scope(source).subscribe(listener),
  };
}
