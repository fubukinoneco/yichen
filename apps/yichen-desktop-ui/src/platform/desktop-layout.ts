import type {
  DesktopLayoutInstanceKind,
  DesktopLayoutInstanceProjectionRemoveRequest,
  DesktopLayoutSaveRequest,
  DesktopLayoutSnapshot,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

const LOAD_COMMAND = "desktop.layout_load";
const SAVE_COMMAND = "desktop.layout_save";
const REMOVE_INSTANCE_PROJECTION_COMMAND =
  "desktop.layout_remove_instance_projection";

type LayoutCommandInvoker = typeof invokeDesktopCommand;
type DesktopSurface = Pick<DesktopLayoutSnapshot, "host_window" | "ui_scale">;

export function createDesktopLayoutRuntime(
  invokeCommand: LayoutCommandInvoker = invokeDesktopCommand,
  now: () => number = Date.now,
) {
  let ownerId: string | null = null;
  let ownerEpoch = 0;
  const remoteLayouts = new Map<string, DesktopLayoutSnapshot>();
  const personalSurfaces = new Map<string, DesktopSurface>();
  const remoteKey = (desktopId: string) => `${ownerId}\u0000${desktopId}`;
  const isRemote = (desktopId: string) =>
    /^desktop\.workspace_[0-9a-f]{16}$/.test(desktopId);
  const requireCurrentOwner = (epoch: number) => {
    if (epoch !== ownerEpoch) {
      throw new DesktopRuntimeError(
        "desktop.layout_context_changed",
        "session-layout",
      );
    }
  };
  const remember = (snapshot: DesktopLayoutSnapshot) => {
    if (ownerId === null) return;
    if (isRemote(snapshot.desktop_id)) {
      remoteLayouts.set(
        remoteKey(snapshot.desktop_id),
        structuredClone(snapshot),
      );
    } else if (snapshot.desktop_id === "desktop.personal") {
      personalSurfaces.set(ownerId, {
        host_window: { ...snapshot.host_window },
        ui_scale: snapshot.ui_scale,
      });
    }
  };

  async function load(
    desktopId = "desktop.personal",
  ): Promise<DesktopLayoutSnapshot> {
    const epoch = ownerEpoch;
    if (!isRemote(desktopId)) {
      const snapshot = await invokeCommand<
        { desktop_id: string },
        DesktopLayoutSnapshot
      >("desktop_layout_load", LOAD_COMMAND, { desktop_id: desktopId });
      requireCurrentOwner(epoch);
      remember(snapshot);
      return snapshot;
    }
    if (ownerId === null) {
      throw new DesktopRuntimeError(
        "identity.authentication_required",
        "session-layout",
      );
    }
    let surface = personalSurfaces.get(ownerId);
    if (surface === undefined) {
      const personal = await load("desktop.personal");
      requireCurrentOwner(epoch);
      surface = {
        host_window: personal.host_window,
        ui_scale: personal.ui_scale,
      };
    }
    const key = remoteKey(desktopId);
    const snapshot = remoteLayouts.get(key) ?? {
      contract_version: 2,
      desktop_id: desktopId,
      revision: 0,
      saved_at_unix_ms: null,
      active_desktop_id: "desktop.main",
      desktops: [
        {
          desktop_id: "desktop.main",
          name: "Desktop 1",
          layout_strategy: "overlap" as const,
          windows: [],
          active_window_id: null,
        },
      ],
      ...surface,
    };
    // Remote windows are session-local; the native window surface belongs to
    // the local personal workspace, including after that surface is resized.
    const current = structuredClone({ ...snapshot, ...surface });
    remoteLayouts.set(key, current);
    return structuredClone(current);
  }

  return {
    bindOwner(personId: string | null, renewSession = false): void {
      if (ownerId === personId && !renewSession) return;
      ownerId = personId;
      ownerEpoch += 1;
    },

    remember,
    load,

    discardRemoteLayout(desktopId: string): void {
      if (!isRemote(desktopId)) return;
      ownerEpoch += 1;
      remoteLayouts.delete(remoteKey(desktopId));
    },

    async save(
      snapshot: DesktopLayoutSnapshot,
    ): Promise<DesktopLayoutSnapshot> {
      const epoch = ownerEpoch;
      if (isRemote(snapshot.desktop_id)) {
        if (ownerId === null) {
          throw new DesktopRuntimeError(
            "identity.authentication_required",
            "session-layout",
          );
        }
        const current = remoteLayouts.get(remoteKey(snapshot.desktop_id));
        if (current !== undefined && current.revision > snapshot.revision) {
          throw new DesktopRuntimeError(
            "desktop.layout_revision_conflict",
            "session-layout",
          );
        }
        const saved = {
          ...structuredClone(snapshot),
          revision: snapshot.revision + 1,
          saved_at_unix_ms: now(),
        };
        remember(saved);
        return saved;
      }
      const request: DesktopLayoutSaveRequest = {
        precondition: {
          target_type: "desktop.layout",
          target_id: snapshot.desktop_id,
          expected_revision: snapshot.revision,
        },
        snapshot,
      };
      const saved = await invokeCommand<
        DesktopLayoutSaveRequest,
        DesktopLayoutSnapshot
      >("desktop_layout_save", SAVE_COMMAND, request);
      requireCurrentOwner(epoch);
      remember(saved);
      return saved;
    },

    async removeInstanceProjection(
      desktopId: string,
      instanceKind: DesktopLayoutInstanceKind,
      targetId: string,
    ): Promise<DesktopLayoutSnapshot> {
      const epoch = ownerEpoch;
      if (isRemote(desktopId)) {
        const current = await load(desktopId);
        requireCurrentOwner(epoch);
        const desktops = current.desktops.map((desktop) => {
          const windows = desktop.windows.filter(
            (window) =>
              window.kind !== instanceKind || window.target_id !== targetId,
          );
          return {
            ...desktop,
            windows,
            active_window_id: windows.some(
              (window) => window.window_id === desktop.active_window_id,
            )
              ? desktop.active_window_id
              : null,
          };
        });
        return this.save({ ...current, desktops });
      }
      const request: DesktopLayoutInstanceProjectionRemoveRequest = {
        desktop_id: desktopId,
        instance_kind: instanceKind,
        target_id: targetId,
      };
      const saved = await invokeCommand<
        DesktopLayoutInstanceProjectionRemoveRequest,
        DesktopLayoutSnapshot
      >(
        "desktop_layout_remove_instance_projection",
        REMOVE_INSTANCE_PROJECTION_COMMAND,
        request,
      );
      requireCurrentOwner(epoch);
      remember(saved);
      return saved;
    },
  };
}

export const desktopLayout = createDesktopLayoutRuntime();

export function desktopLayoutIdForWorkspace(
  workspaceId: string,
  localPersonal: boolean,
): string {
  if (localPersonal) return "desktop.personal";
  const bytes = new TextEncoder().encode(workspaceId);
  let hash = 0xcbf29ce484222325n;
  for (const byte of bytes) {
    hash ^= BigInt(byte);
    hash = BigInt.asUintN(64, hash * 0x100000001b3n);
  }
  return `desktop.workspace_${hash.toString(16).padStart(16, "0")}`;
}
