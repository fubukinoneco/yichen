import { ServerWorldRuntimeCore } from "../../../yichen-desktop-ui/src/platform/server-pixel-room-core.js";
import type { PixelViewAccess } from "../../../yichen-desktop-ui/src/platform/session-pixel-room-views.js";
import type { ServerPixelRoomMapWriteProgress, ServerPixelRoomRuntimePorts } from "../../../yichen-desktop-ui/src/platform/server-pixel-room-runtime-port.js";
import type { WorkspaceRemoteCapabilityInvokeResult } from "../../../../.tmp/yichen-contracts/index.js";
import { native, type PixelRoomMutation, type PixelRoomRead, type Selection } from "./native.js";
import { nativeResultField } from "./native-result.js";
import { createPixelNativeMediaPort, type PixelNativeMediaBridge } from "./pixel-native-media-port.js";

export type PixelRoomNativePort = Readonly<{
  pixelRoomRead(selection: Selection, read: PixelRoomRead): Promise<WorkspaceRemoteCapabilityInvokeResult>;
  pixelRoomMutate(selection: Selection, mutation: PixelRoomMutation): Promise<WorkspaceRemoteCapabilityInvokeResult>;
}>;

const INVALID = "client.pixel_room_arguments_invalid";
function exact(args: Record<string, unknown>, names: ReadonlyArray<string>) {
  if (Object.keys(args).some((name) => !names.includes(name))) throw INVALID;
}
function integer(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw INVALID;
  return value;
}
function optionalInteger(value: unknown): number | null { return value == null ? null : integer(value); }
function intent(value: unknown): string { if (typeof value !== "string" || !/^[a-f0-9]{32}$/.test(value)) throw INVALID; return value; }

/** This bridge exposes only the native broker's fixed projection commands, not arbitrary invoke. */
export function createPixelRoomRuntime(selected: Selection, broker: PixelRoomNativePort = native,
  media: PixelNativeMediaBridge = native, access: PixelViewAccess = "edit"): ServerWorldRuntimeCore {
  const selection = Object.freeze({ ...selected });
  const capability: ServerPixelRoomRuntimePorts["capability"] = {
    async invoke(request) {
      if (request.workspace_id !== selection.workspace_id) throw "remote.request_context_changed";
      if (request.content_id !== "server.pixel_room") throw "remote.capability_forbidden";
      if (typeof request.arguments !== "object" || request.arguments === null || Array.isArray(request.arguments)) throw INVALID;
      const args = request.arguments as Record<string, unknown>;
      if (request.effect === "read_only" && request.idempotency_key == null) {
        if (request.action === "pixel_room.world_read") {
          exact(args, ["channel", "byte_offset", "max_bytes", "expected_revision", "expected_source_revision"]);
          if (args.channel !== "published") throw "remote.capability_forbidden";
          return broker.pixelRoomRead(selection, { kind: "world", byte_offset: integer(args.byte_offset), max_bytes: integer(args.max_bytes),
            expected_revision: optionalInteger(args.expected_revision), expected_source_revision: optionalInteger(args.expected_source_revision) });
        }
        if (request.action === "pixel_room.world_presence_list") {
          exact(args, []);
          return broker.pixelRoomRead(selection, { kind: "presences" });
        }
      }
      if (access === "edit" && request.effect === "mutation" && request.action === "pixel_room.world_presence_update") {
        exact(args, ["mutation_id", "view_id", "actor_kind", "presence", "beichen_placement_intent"]);
        if (args.actor_kind !== "member" || args.beichen_placement_intent != null) throw "remote.capability_forbidden";
        const mutation = intent(args.mutation_id);
        if (mutation !== request.idempotency_key) throw INVALID;
        return broker.pixelRoomMutate(selection, { kind: "presence", mutation_id: mutation, view_id: intent(args.view_id),
          presence: args.presence as Extract<PixelRoomMutation, { kind: "presence" }>["presence"] });
      }
      throw "remote.capability_forbidden";
    },
  };
  const unavailable = () => Promise.reject("pixel_room.canonical_media_unavailable");
  return new ServerWorldRuntimeCore(selection.workspace_id, {
    runtimeKey: `${selection.scope_epoch}:${selection.workspace_id}:${selection.source_revision}`,
    capability,
    resource: { invoke: unavailable },
  }, () => createPixelNativeMediaPort(selection, media), access !== "edit" ? undefined : {
    async writePart(part, signal) {
      signal.throwIfAborted();
      const result = await broker.pixelRoomMutate(selection, { kind: "map_part", part });
      return nativeResultField<ServerPixelRoomMapWriteProgress>(result, "server.pixel_room", "pixel_room.map_write_part", "progress");
    },
  });
}
