import { useInsertionEffect } from "react";

import browserWindowCss from "../components/browser/browser-window-view.css?inline";
import chatBrowserCss from "../components/browser/chat-browser-workspace.css?inline";
import { installComponentStyleSheet } from "../components/component-style-loader.js";
import remoteForumCss from "../components/forum/remote-forum-view.css?inline";
import resourceManagerCss from "../components/resources/resource-manager-view.css?inline";
import resourcePipelineCss from "../components/resources/resource-pipeline-view.css?inline";
import serverControlCss from "../components/server/server-control-view.css?inline";
import serverFirewallCss from "../components/server/server-network-firewall-view.css?inline";
import serverNetworkCss from "../components/server/server-network-view.css?inline";
import capabilityRegistryCss from "../components/settings/capability-registry-view.css?inline";
import visualCustomizationCss from "../components/settings/visual-customization-settings.css?inline";
import workspaceManagementCss from "../components/workspaces/workspace-management-view.css?inline";
import conversationCss from "../modules/conversation/conversation-surface.css?inline";
import designWindowCss from "../modules/conversation/design/design-window.css?inline";
import designCanvasCss from "../modules/conversation/design/design-canvas.css?inline";
import designChatCss from "../modules/conversation/design/design-chat.css?inline";
import designSettingsCss from "../modules/conversation/design/design-settings.css?inline";
import designVideoCss from "../modules/conversation/design/design-video.css?inline";
import pixelRoomWorkspaceCss from "../modules/pixel-room/pixel-room-workspace-surface.css?inline";
import settingsFoundationCss from "../../../../core/beichen_hub/native_ui/settings-foundation.css?inline";

const STYLE_SHEETS = Object.freeze([
  ["yichen.authenticated.settings-foundation.v1", settingsFoundationCss],
  ["yichen.authenticated.browser.v1", browserWindowCss],
  ["yichen.authenticated.chat-browser.v1", chatBrowserCss],
  ["yichen.authenticated.forum.v1", remoteForumCss],
  ["yichen.authenticated.resource-manager.v1", resourceManagerCss],
  ["yichen.authenticated.resource-pipeline.v1", resourcePipelineCss],
  ["yichen.authenticated.server-control.v1", serverControlCss],
  ["yichen.authenticated.server-firewall.v1", serverFirewallCss],
  ["yichen.authenticated.server-network.v1", serverNetworkCss],
  ["yichen.authenticated.capability-registry.v1", capabilityRegistryCss],
  ["yichen.authenticated.visual-customization.v1", visualCustomizationCss],
  ["yichen.authenticated.workspace-management.v1", workspaceManagementCss],
  ["yichen.authenticated.conversation.v1", conversationCss],
  ["yichen.authenticated.design-window.v1", designWindowCss],
  ["yichen.authenticated.design-canvas.v1", designCanvasCss],
  ["yichen.authenticated.design-chat.v1", designChatCss],
  ["yichen.authenticated.design-settings.v1", designSettingsCss],
  ["yichen.authenticated.design-video.v1", designVideoCss],
  ["yichen.authenticated.pixel-room-workspace.v1", pixelRoomWorkspaceCss],
] as const);

export function useAuthenticatedDesktopStyleSheet(): void {
  useInsertionEffect(() => {
    const removers = STYLE_SHEETS.map(([styleId, cssText]) =>
      installComponentStyleSheet(styleId, cssText),
    );
    return () => {
      for (const remove of removers.reverse()) remove();
    };
  }, []);
}
