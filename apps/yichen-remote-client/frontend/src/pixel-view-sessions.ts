import { SessionPixelRoomViews as PixelRoomViews } from "../../../yichen-desktop-ui/src/platform/session-pixel-room-views.js";
import { createPixelRoomRuntime, type PixelRoomNativePort } from "./pixel-room-port.js";
import { selectionKey } from "./session-mutations.js";
import type { Selection } from "./native.js";

export type { PixelViewLease, PixelViewSnapshot, PixelViewStatus } from "../../../yichen-desktop-ui/src/platform/session-pixel-room-views.js";

/** The independent client retains its original broker and source-selection fence. */
export class SessionPixelRoomViews extends PixelRoomViews<Selection> {
  constructor(broker?: PixelRoomNativePort) {
    super((selection) => createPixelRoomRuntime(selection, broker), selectionKey);
  }
}
