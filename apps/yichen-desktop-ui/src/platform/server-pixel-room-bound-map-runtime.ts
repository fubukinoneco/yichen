import type { WorkspacePixelRoomMapBinding } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";
import type { WorkspacePixelRoomMapBindingReadRequest } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBindingReadRequest.js";
import type { WorkspacePixelRoomMapWriteRequest } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapWriteRequest.js";
import type { WorkspaceRemoteCapabilityInvokeResult } from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { ServerPixelRoomBoundMapPort, ServerPixelRoomMapWriteProgress } from "./server-pixel-room-runtime-port.js";

type Invoke = typeof invokeDesktopCommand;

export function createServerPixelRoomBoundMapRuntime(invoke: Invoke = invokeDesktopCommand): ServerPixelRoomBoundMapPort {
  return Object.freeze({
    async capture(workspaceId, signal) {
      signal.throwIfAborted();
      let binding: WorkspacePixelRoomMapBinding | null;
      try {
        binding = await invoke<WorkspacePixelRoomMapBindingReadRequest, WorkspacePixelRoomMapBinding | null>(
          "workspace_pixel_room_map_binding_read", "workspace.pixel_room.map_binding_read", { workspace_id: workspaceId });
      } catch (error) {
        // An older native binary is still a published reader, never an unguarded writer.
        if (error instanceof DesktopRuntimeError && ["desktop.unknown_command", "desktop.unsupported_command",
          "Command workspace_pixel_room_map_binding_read not found"].includes(error.code)) return null;
        throw error;
      }
      signal.throwIfAborted();
      if (binding !== null && (binding.schema_version !== 1 || binding.publication.schema_version !== 1
        || binding.publication.published_workspace_id !== workspaceId)) throw new Error("pixel_room.map_binding_invalid");
      return binding;
    },
    async writePart(binding, part, signal) {
      signal.throwIfAborted();
      const result = await invoke<WorkspacePixelRoomMapWriteRequest, WorkspaceRemoteCapabilityInvokeResult>(
        "workspace_pixel_room_map_write_part", "workspace.pixel_room.map_write_part",
        { binding, part: { ...part, expected_binding: binding.publication } });
      // Do not discard a valid receipt merely because the display closed during the physical send.
      const data = result.data;
      if (result.content_id !== "server.pixel_room" || result.action !== "pixel_room.map_write_part"
        || typeof data !== "object" || data === null || Array.isArray(data))
        throw new Error("remote.mutation_outcome_unknown");
      const progress = (data as Record<string, unknown>).progress;
      if (typeof progress !== "object" || progress === null || Array.isArray(progress)) throw new Error("remote.mutation_outcome_unknown");
      return progress as ServerPixelRoomMapWriteProgress;
    },
  });
}
