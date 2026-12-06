import { remoteCapabilityRuntime } from "./remote-capability-runtime.js";
import { remoteWorkspaceResourceRuntime } from "./workspace-resource-runtime.js";
import { createServerPixelRoomRuntimePorts } from "./server-pixel-room-runtime-port.js";
import { createServerPixelRoomBoundMapRuntime } from "./server-pixel-room-bound-map-runtime.js";

export {
  createServerPixelRoomRuntimePorts,
  SERVER_PIXEL_ROOM_CONTENT_ID,
  type ServerPixelRoomRuntimePorts,
} from "./server-pixel-room-runtime-port.js";

export const remoteServerPixelRoomRuntimePorts =
  createServerPixelRoomRuntimePorts(
    "remote",
    remoteCapabilityRuntime,
    remoteWorkspaceResourceRuntime,
    createServerPixelRoomBoundMapRuntime(),
  );
