import { subscribeConversationLive } from "../../platform/conversation-live-runtime.js";
import { desktopRoomSessionComposition } from "./use-room-session.js";
import { WorldSceneViewCore, type WorldRoomPresentationPorts, type WorldSceneCoreProps } from "./world-scene-view-core.js";

export const desktopWorldRoomPresentationPorts: WorldRoomPresentationPorts = Object.freeze({
  session: desktopRoomSessionComposition,
  subscribeLive: subscribeConversationLive,
});

export function WorldSceneView(props: Omit<WorldSceneCoreProps, "presentationPorts">) {
  return <WorldSceneViewCore {...props} presentationPorts={desktopWorldRoomPresentationPorts} />;
}
