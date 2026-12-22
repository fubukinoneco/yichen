import { SessionPixelRoomViews as PixelRoomViews } from "../../../yichen-desktop-ui/src/platform/session-pixel-room-views.js";
import { createPixelRoomRuntime, type PixelRoomNativePort } from "./pixel-room-port.js";
import { selectionKey } from "./session-mutations.js";
import { native, selection, type Selection } from "./native.js";

export type { PixelViewLease, PixelViewSnapshot, PixelViewStatus } from "../../../yichen-desktop-ui/src/platform/session-pixel-room-views.js";

/** The independent client retains its original broker and source-selection fence. */
export class SessionPixelRoomViews extends PixelRoomViews<Selection> {
  constructor(broker?: PixelRoomNativePort, snapshot = native.snapshot) {
    super((selected, access) => createPixelRoomRuntime(selected, broker, native, access), selectionKey,
      async (selected, signal) => {
        signal.throwIfAborted();
        const current = await snapshot();
        signal.throwIfAborted();
        if (!current.identity || !current.sources.some((source) => source.status === "connected"
          && source.pixel_room_available && selectionKey(selection(current, source)) === selectionKey(selected)))
          throw "remote.request_context_changed";
      }, (cause) => cause === "client.offline");
  }
}
