import type { ServerConversationPresenceDraft } from "../../../../.tmp/yichen-contracts/index.js";

import { RemoteMutationKeyLease } from "./remote-capability-runtime.js";
import {
  type ServerConversationRuntimePort,
  serverConversationRuntime,
} from "./server-conversation-runtime.js";

const HEARTBEAT_MS = 45_000;
const ONLINE_TTL_MS = 60_000;
const MAX_ACTIVITY_HOLD_MS = 5 * 60_000;

type PresenceState = {
  workspaceId: string;
  onlineOwners: number;
  activities: Map<number, ActivityProjection | null>;
  timer: ReturnType<typeof globalThis.setInterval> | null;
  lease: RemoteMutationKeyLease;
  revision: number;
  publishing: boolean;
  unsubscribe: (() => void) | null;
};

type ActivityProjection = Readonly<{
  presence: ServerConversationPresenceDraft;
  expiresAt: number;
  sequence: number;
}>;

export type ServerPresenceActivityLease = Readonly<{
  publish: (presence: ServerConversationPresenceDraft, holdMs?: number) => void;
  clear: () => void;
  release: () => void;
}>;

const LEGACY_ACTIVITY_OWNER = 0;

type PresenceCoordinatorContext = {
  states: Map<string, PresenceState>;
  runtime: ServerConversationRuntimePort;
  activityOwnerSequence: number;
  activityProjectionSequence: number;
};

function stateFor(
  context: PresenceCoordinatorContext,
  workspaceId: string,
): PresenceState {
  const existing = context.states.get(workspaceId);
  if (existing !== undefined) return existing;
  const created: PresenceState = {
    workspaceId,
    onlineOwners: 0,
    activities: new Map(),
    timer: null,
    lease: new RemoteMutationKeyLease(),
    revision: 0,
    publishing: false,
    unsubscribe: null,
  };
  context.states.set(workspaceId, created);
  created.unsubscribe =
    context.runtime.connectionState?.subscribe(workspaceId, () => {
      if (context.runtime.connectionState?.isPaused(workspaceId)) {
        stopTimer(created);
      } else {
        created.revision += 1;
        ensureTimer(context, created);
        void publishLatest(context, created);
      }
    }) ?? null;
  return created;
}

function desiredPresence(
  state: PresenceState,
): ServerConversationPresenceDraft | null {
  const now = Date.now();
  let latest: ActivityProjection | null = null;
  for (const [ownerId, projection] of state.activities) {
    if (projection === null) continue;
    if (projection.expiresAt <= now) {
      if (ownerId === LEGACY_ACTIVITY_OWNER) {
        state.activities.delete(ownerId);
      } else {
        state.activities.set(ownerId, null);
      }
      continue;
    }
    if (latest === null || projection.sequence > latest.sequence) {
      latest = projection;
    }
  }
  if (latest !== null) return latest.presence;
  return state.onlineOwners > 0
    ? {
        state: "available",
        status_text: "在线",
        pixel_room: null,
        ttl_ms: ONLINE_TTL_MS,
      }
    : null;
}

function ensureTimer(
  context: PresenceCoordinatorContext,
  state: PresenceState,
): void {
  if (
    state.timer !== null ||
    context.runtime.connectionState?.isPaused(state.workspaceId)
  )
    return;
  state.timer = globalThis.setInterval(() => {
    state.revision += 1;
    void publishLatest(context, state);
  }, HEARTBEAT_MS);
}

function stopTimer(state: PresenceState): void {
  if (state.timer === null) return;
  globalThis.clearInterval(state.timer);
  state.timer = null;
}

async function publishLatest(
  context: PresenceCoordinatorContext,
  state: PresenceState,
): Promise<void> {
  if (state.publishing) return;
  if (context.runtime.connectionState?.isPaused(state.workspaceId)) {
    stopTimer(state);
    if (state.onlineOwners === 0 && state.activities.size === 0) {
      state.unsubscribe?.();
      context.states.delete(state.workspaceId);
    }
    return;
  }
  state.publishing = true;
  try {
    while (true) {
      if (context.runtime.connectionState?.isPaused(state.workspaceId)) return;
      const revision = state.revision;
      const presence = desiredPresence(state);
      try {
        await context.runtime.updatePresence(
          state.workspaceId,
          presence,
          state.lease,
        );
      } catch {
        // Keep the mutation lease. A transport timeout may happen after the
        // server commits, so the next heartbeat must reuse the same key.
      }
      if (revision === state.revision) {
        if (presence === null) {
          stopTimer(state);
          if (state.onlineOwners === 0 && state.activities.size === 0) {
            state.unsubscribe?.();
            context.states.delete(state.workspaceId);
          }
        }
        return;
      }
    }
  } finally {
    state.publishing = false;
    if (
      context.runtime.connectionState?.isPaused(state.workspaceId) &&
      state.onlineOwners === 0 &&
      state.activities.size === 0
    ) {
      state.unsubscribe?.();
      context.states.delete(state.workspaceId);
    }
  }
}

export interface ServerPresenceCoordinatorPort {
  acquireOnline(workspaceId: string): () => void;
  publishActivity(
    workspaceId: string,
    presence: ServerConversationPresenceDraft,
    holdMs?: number,
  ): void;
  clearActivity(workspaceId: string): void;
  acquireActivity(workspaceId: string): ServerPresenceActivityLease;
}

export function createServerPresenceCoordinator(
  runtime: ServerConversationRuntimePort,
): ServerPresenceCoordinatorPort {
  const context: PresenceCoordinatorContext = {
    states: new Map(),
    runtime,
    activityOwnerSequence: 0,
    activityProjectionSequence: 0,
  };
  return {
    acquireOnline(workspaceId: string): () => void {
      const state = stateFor(context, workspaceId);
      state.onlineOwners += 1;
      state.revision += 1;
      ensureTimer(context, state);
      void publishLatest(context, state);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        state.onlineOwners = Math.max(0, state.onlineOwners - 1);
        state.revision += 1;
        void publishLatest(context, state);
      };
    },

    publishActivity(
      workspaceId: string,
      presence: ServerConversationPresenceDraft,
      holdMs = 120_000,
    ): void {
      const state = stateFor(context, workspaceId);
      setActivity(context, state, LEGACY_ACTIVITY_OWNER, presence, holdMs);
      state.revision += 1;
      ensureTimer(context, state);
      void publishLatest(context, state);
    },

    clearActivity(workspaceId: string): void {
      const state = context.states.get(workspaceId);
      if (state === undefined || !state.activities.has(LEGACY_ACTIVITY_OWNER)) {
        return;
      }
      state.activities.delete(LEGACY_ACTIVITY_OWNER);
      state.revision += 1;
      void publishLatest(context, state);
    },

    acquireActivity(workspaceId: string): ServerPresenceActivityLease {
      const state = stateFor(context, workspaceId);
      context.activityOwnerSequence += 1;
      const ownerId = context.activityOwnerSequence;
      state.activities.set(ownerId, null);
      let released = false;
      const update = (
        presence: ServerConversationPresenceDraft | null,
        holdMs = 120_000,
      ): void => {
        if (released) return;
        if (presence === null) {
          state.activities.set(ownerId, null);
        } else {
          setActivity(context, state, ownerId, presence, holdMs);
          ensureTimer(context, state);
        }
        state.revision += 1;
        void publishLatest(context, state);
      };
      return {
        publish: (presence, holdMs) => update(presence, holdMs),
        clear: () => update(null),
        release: () => {
          if (released) return;
          released = true;
          state.activities.delete(ownerId);
          state.revision += 1;
          void publishLatest(context, state);
        },
      };
    },
  };
}

export const serverPresenceCoordinator = createServerPresenceCoordinator(
  serverConversationRuntime,
);

function setActivity(
  context: PresenceCoordinatorContext,
  state: PresenceState,
  ownerId: number,
  presence: ServerConversationPresenceDraft,
  holdMs: number,
): void {
  context.activityProjectionSequence += 1;
  state.activities.set(ownerId, {
    presence,
    expiresAt:
      Date.now() + Math.min(MAX_ACTIVITY_HOLD_MS, Math.max(1_000, holdMs)),
    sequence: context.activityProjectionSequence,
  });
}
