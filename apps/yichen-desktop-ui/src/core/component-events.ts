import type {
  ComponentViewBinding,
  EventEnvelope,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { WindowAction } from "../windows/window-state.js";

export const COMPONENT_VIEW_ACTIVATED_EVENT = "component.view_activated";
export const COMPONENT_VIEW_RELEASED_EVENT = "component.view_released";

export function windowActionFromComponentEvent(
  event: EventEnvelope<ComponentViewBinding>,
): WindowAction {
  if (
    event.event === COMPONENT_VIEW_ACTIVATED_EVENT &&
    event.payload.state === "active"
  ) {
    return {
      type: "window.component_projection_materialized",
      desktopId: event.payload.logical_desktop_id,
      binding: event.payload,
    };
  }
  if (
    event.event === COMPONENT_VIEW_RELEASED_EVENT &&
    event.payload.state === "released"
  ) {
    return { type: "window.close", windowId: event.payload.binding_id };
  }
  throw new Error("Component view event and binding state do not match.");
}
