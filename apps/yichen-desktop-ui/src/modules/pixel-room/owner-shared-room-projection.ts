import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type { AuthenticatedServerRuntimeBundle } from "../../platform/authenticated-server-runtime-bundle.js";
import { createCompletionDrivenPoller } from "../../platform/completion-driven-poller.js";
import type { PersonalWorldSource, PersonalWorldRuntime } from "../../platform/personal-pixel-room-world-runtime.js";
import {
  createPersonalDeviceProjectionPorts,
  readPersonalDeviceProjectionSource,
} from "../../platform/personal-device-projection-runtime.js";
import {
  createServerWorldRuntime,
  type ServerWorldRuntime,
} from "../../platform/server-pixel-room-world-runtime.js";
import type {
  WorldRoomActorPresence,
  WorldRoomHostPorts,
  WorldRoomPresenceUpdate,
} from "./world-ports.js";
import { WorldRoomSession } from "./world-session.js";
import type { WorldImageBackend } from "./world-assets.js";

export const SHARED_ROOM_VISUAL_REFRESH_MS = 5_000;
const POSITION_LEASE_REFRESH_MS = 60_000;

type SharedProjection = Readonly<{
  workspaceId: string;
  actors: ReadonlyArray<WorldRoomActorPresence>;
  publicAuthors: Readonly<Record<string, string>>;
  publicAuthorsByWorkspace: Readonly<Record<string, Readonly<Record<string, string>>>>;
  publicConversationIds: Readonly<Record<string, readonly string[]>>;
  managedActors: readonly Readonly<{ id: string; label: string }>[];
  serverAvailable: boolean;
}>;

/** Adds remote scene data; never replaces the native owner's world, editor or activity authority. */
export function useOwnerSharedRoomProjection(
  mode: "personal" | "trusted_device",
  source: PersonalWorldSource,
  runtimes: AuthenticatedServerRuntimeBundle,
  nativeAssets: WorldImageBackend,
  personalRuntime: PersonalWorldRuntime,
): Readonly<{
  projection: SharedProjection | null;
  updatePresence: NonNullable<WorldRoomHostPorts["updatePresence"]>;
  assetBackend: WorldImageBackend;
}> {
  const [projection, setProjection] = useState<SharedProjection | null>(null);
  const current = useRef<ServerWorldRuntime | null>(null);
  const position = useRef<WorldRoomPresenceUpdate | null>(null);
  const lastPositionUpdate = useRef(0);
  const appearanceRefs = useRef(new Set<string>());
  const assetBackend = useMemo<WorldImageBackend>(
    () => ({
      save: nativeAssets.save,
      load: (assetRef, signal) => {
        if (!appearanceRefs.current.has(assetRef))
          return nativeAssets.load(assetRef, signal);
        const runtime = current.current;
        if (runtime === null || !runtime.hasAppearanceAsset(assetRef))
          return Promise.resolve(null);
        return runtime.assetBackend.load(assetRef, signal);
      },
    }),
    [nativeAssets],
  );
  const updatePresence = useCallback<
    NonNullable<WorldRoomHostPorts["updatePresence"]>
  >(
    async (input, signal) => {
      if (mode === "trusted_device") return;
      position.current = input;
      const runtime = current.current;
      if (runtime === null) return;
      await runtime.updatePresence({ ...input, actorKind: "member" }, signal);
      lastPositionUpdate.current = Date.now();
    },
    [mode],
  );

  useEffect(() => {
    const session = new WorldRoomSession({
      mode: "personal",
      ownerId: source.ownerId,
    });
    appearanceRefs.current.clear();
    let active = true;
    let sourceWorkspace: string | null = null;
    let nextPageRead = 0;
    let nextPublicRead = 0;
    let personalPublicIds: readonly string[] = [];
    let personalBaseAuthors: Readonly<Record<string, string>> = {};
    const release = () => {
      const runtime = current.current;
      current.current = null;
      sourceWorkspace = null;
      if (runtime !== null) {
        if (mode === "personal") {
          void runtime
            .closePresence(new AbortController().signal)
            .catch(() => undefined);
        }
        runtime.dispose();
      }
    };
    const refresh = async () => {
      let personal: Awaited<ReturnType<PersonalWorldRuntime["readPersonalSources"]>> = { actors: [], publicAuthors: {}, managedActors: [] };
      const publish = (workspaceId = source.workspaceId, actors: readonly WorldRoomActorPresence[] = [],
        publicAuthors: Readonly<Record<string, string>> = {}, serverIds: readonly string[] = [], serverAvailable = false) => {
        if (!active || session.disposed) return;
        const combined = new Map(actors.map((actor) => [actor.id, actor]));
        for (const actor of personal.actors) combined.set(actor.id, actor);
        const next: SharedProjection = { workspaceId, actors: [...combined.values()], publicAuthors: { ...publicAuthors, ...personal.publicAuthors },
          publicAuthorsByWorkspace: { [source.workspaceId]: { ...personalBaseAuthors, ...personal.publicAuthors },
            ...(workspaceId === source.workspaceId ? {} : { [workspaceId]: publicAuthors }) },
          publicConversationIds: { [source.workspaceId]: personalPublicIds, ...(workspaceId === source.workspaceId ? {} : { [workspaceId]: serverIds }) },
          managedActors: personal.managedActors, serverAvailable };
        setProjection((previous) => JSON.stringify(previous) === JSON.stringify(next) ? previous : next);
      };
      try {
        try {
          personal = await session.request("personal-sources", (signal) => personalRuntime.readPersonalSources(signal)) ?? personal;
        } catch { if (!active || session.disposed) return; }
        if (Date.now() >= nextPublicRead) {
          nextPublicRead = Date.now() + 30_000;
          try {
            const publicContext = await session.request("personal-public-directory", async (signal) => {
              const [directory, author] = await Promise.all([runtimes.personalConversation.directory(source.workspaceId), runtimes.personalConversation.author(source.workspaceId)]);
              signal.throwIfAborted(); return { directory, author };
            });
            personalPublicIds = publicContext === undefined ? [] : [publicContext.directory.public_conversation_id];
            const host = personalRuntime.personalSourceHost();
            const hostAi = publicContext?.directory.contacts.find((contact) => host !== undefined && contact.source_device_id === host.device_id
              && contact.source_workspace_id === host.source_workspace_id);
            personalBaseAuthors = { ...(publicContext?.author.actor_kind === "human" ? { owner: publicContext.author.actor_id } : {}),
              ...(hostAi === undefined ? {} : { beichen: hostAi.actor_id }) };
          } catch { personalPublicIds = []; personalBaseAuthors = {}; }
        }
        if (Date.now() >= nextPageRead) {
          const page =
            mode === "trusted_device"
              ? (
                  await readPersonalDeviceProjectionSource(
                    runtimes.remoteCapability,
                    source.workspaceId,
                    source.ownerId,
                  )
                ).page
              : await runtimes.localServerCapability.page();
          nextPageRead = Date.now() + 15_000;
          if (!active || session.disposed) return;
          const available =
            page?.kind === "server" &&
            page.fixed_modules.some(
              (module) =>
                module.module_id === "server.pixel_room" &&
                module.kind === "pixel_room" &&
                module.availability === "available" &&
                module.service_mode === "workspace_service",
            );
          if (!available || page === null) {
            release();
            publish();
            return;
          }
          if (sourceWorkspace !== page.workspace_id) {
            release();
            const runtime = createServerWorldRuntime(
              page.workspace_id,
              mode === "trusted_device"
                ? createPersonalDeviceProjectionPorts(
                    runtimes.remoteCapability,
                    source.workspaceId,
                    page.workspace_id,
                  ).pixelRoom
                : runtimes.localServerPixelRoom,
            );
            let identity:
              | Awaited<ReturnType<ServerWorldRuntime["loadPublishedSource"]>>
              | undefined;
            try {
              identity = await session.request("shared-source", (signal) =>
                runtime.loadPublishedSource(signal),
              );
            } catch (error) {
              runtime.dispose();
              throw error;
            }
            if (!active || identity === undefined) {
              runtime.dispose();
              return;
            }
            if (
              identity.source.ownerPersonId !== source.ownerId ||
              identity.source.personalWorkspaceId !== source.workspaceId
            ) {
              runtime.dispose();
              throw new Error("pixel_room.source_owner_mismatch");
            }
            current.current = runtime;
            sourceWorkspace = page.workspace_id;
          }
        }
        const runtime = current.current;
        if (runtime === null) { publish(); return; }
        const snapshot = await session.request("shared-presence", (signal) =>
          runtime.readPresence(signal),
        );
        if (!active || snapshot === undefined || runtime.source === null)
          return;
        for (const ref of runtime.appearanceAssetIds())
          appearanceRefs.current.add(ref);
        publish(runtime.workspaceId, snapshot.actors, runtime.publicAuthors(), runtime.publicConversationIds(), true);
        const currentPosition = position.current;
        if (
          mode === "personal" &&
          currentPosition !== null &&
          Date.now() - lastPositionUpdate.current >= POSITION_LEASE_REFRESH_MS
        ) {
          await session.request("shared-position", (signal) =>
            runtime.updatePresence(
              { ...currentPosition, actorKind: "member" },
              signal,
            ),
          );
          lastPositionUpdate.current = Date.now();
        }
      } catch {
        if (active) {
          release();
          publish();
        }
      }
    };
    const poller = createCompletionDrivenPoller(
      refresh,
      SHARED_ROOM_VISUAL_REFRESH_MS,
      undefined,
      {
        enabled: () => !globalThis.document?.hidden,
        subscribe: (listener) => {
          globalThis.document?.addEventListener("visibilitychange", listener);
          return () =>
            globalThis.document?.removeEventListener(
              "visibilitychange",
              listener,
            );
        },
      },
    );
    poller.start();
    return () => {
      active = false;
      poller.stop();
      session.dispose();
      release();
    };
  }, [
    mode,
    source.ownerId,
    source.workspaceId,
    runtimes.localServerCapability,
    runtimes.localServerPixelRoom,
    runtimes.remoteCapability,
    runtimes.personalConversation,
    personalRuntime,
  ]);

  return { projection, updatePresence, assetBackend };
}
