import { subscribeConversationLive } from "../../platform/conversation-live-runtime.js";
import { StandardGuidanceHelpButton } from "../../components/guidance/standard-guidance-help-button.js";
import { desktopRoomSessionComposition } from "./use-room-session.js";
import { WorldSceneViewCore, type WorldRoomPresentationPorts, type WorldSceneCoreProps } from "./world-scene-view-core.js";

export const desktopWorldRoomPresentationPorts: WorldRoomPresentationPorts = Object.freeze({
  session: desktopRoomSessionComposition,
  subscribeLive: subscribeConversationLive,
  characterGuide: <StandardGuidanceHelpButton className="pixel-tools-icon-button"
    guideId="yichen.framework.operating_guide" purpose="pixel_character" title="角色制作指南" />,
});

export function WorldSceneView(props: Omit<WorldSceneCoreProps, "presentationPorts">) {
  return <WorldSceneViewCore {...props} presentationPorts={desktopWorldRoomPresentationPorts} />;
}
